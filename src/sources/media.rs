//! Hears from PipeWire or PulseAudio which apps play something or use the
//! microphone, through their own tools.

use std::collections::HashMap;
use std::future::pending;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::{Instant, sleep, sleep_until, timeout};

/// Something that an app plays or records right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    pub name: String,
    /// Everything that it goes by, for patterns in the config.
    pub names: Vec<String>,
    pub sound: Sound,
    /// Whether it comes from another device.
    pub is_remote: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    Playing,
    Microphone,
}

/// How long to wait before the first new attempt. Each one after that waits
/// twice as long.
const FIRST_WAIT: Duration = Duration::from_secs(1);
/// After this long without success, there is no point in asking for ever.
const LAST_WAIT: Duration = Duration::from_secs(64);

/// Sends what sounds now on every change. While the sound server is gone, that
/// is nothing.
pub async fn watch(streams: UnboundedSender<Vec<Stream>>) {
    let mut wait = FIRST_WAIT;
    loop {
        let started = Instant::now();
        let mut last = Vec::new();
        let mut tell = |now: Vec<Stream>| {
            // Most news is about volume and the like.
            if now != last {
                last.clone_from(&now);
                // The receiver is only gone when Stasis stops listening.
                let _ = streams.send(now);
            }
        };
        // PipeWire can also be there only for video, but never says that it is
        // PulseAudio itself.
        let pulse = pulse(&mut tell).await;
        let pipewire = pipewire(&mut tell).await;
        tell(Vec::new());
        if started.elapsed() > LAST_WAIT {
            wait = FIRST_WAIT;
        }
        if wait > LAST_WAIT {
            log!(
                Warn,
                "media: can't tell what plays, so it doesn't keep the computer awake. PipeWire: \
                 {pipewire}. PulseAudio: {pulse}"
            );
            return;
        }
        sleep(wait).await;
        wait *= 2;
    }
}

/// Follows PipeWire until something goes wrong, and returns what.
async fn pipewire(tell: &mut impl FnMut(Vec<Stream>)) -> String {
    let (_program, mut output) = match start("pw-dump", &["--monitor", "--no-colors"]) {
        Ok(started) => started,
        Err(error) => return error,
    };
    let mut objects = HashMap::new();
    let mut pending = Vec::new();
    loop {
        pending.reserve(PIPE);
        match output.read_buf(&mut pending).await {
            Ok(0) => return "pw-dump stopped".into(),
            Ok(_) => {}
            Err(error) => return format!("pw-dump: {error}"),
        }
        // Only the end of a whole list is at the start of a line. The output comes
        // in small pieces, so wait for more of them before looking again.
        if !pending.ends_with(b"\n]\n") {
            if pending.len() > MOST_BYTES {
                return "pw-dump says too much".into();
            }
            sleep(REST).await;
            continue;
        }
        match take_changes(&mut pending, &mut objects) {
            Ok(true) => tell(pipewire_streams(&objects)),
            Ok(false) => {}
            Err(error) => return format!("pw-dump: {error}"),
        }
    }
}

/// How much waits in a pipe at most.
const PIPE: usize = 64 * 1024;

/// Hardly noticeable, but long enough for `pw-dump` to write a lot.
const REST: Duration = Duration::from_millis(10);

/// Far more than a computer with hundreds of streams needs.
const MOST_BYTES: usize = 16 * 1024 * 1024;

/// Reads all complete lists of changed objects, and leaves the rest. Says
/// whether that can matter.
fn take_changes(
    pending: &mut Vec<u8>,
    objects: &mut HashMap<u64, Value>,
) -> serde_json::Result<bool> {
    let mut matters = false;
    let mut lists = serde_json::Deserializer::from_slice(pending).into_iter::<Vec<Value>>();
    let mut used = 0;
    while let Some(list) = lists.next() {
        let list = match list {
            Ok(list) => list,
            Err(error) if error.is_eof() => break,
            Err(error) => return Err(error),
        };
        used = lists.byte_offset();
        for object in list {
            let Some(id) = object["id"].as_u64() else {
                continue;
            };
            // Without details, it is gone. Only these two kinds matter.
            let kind = object["type"].as_str().unwrap_or_default();
            if object["info"].is_object() && (kind.ends_with(":Client") || kind.ends_with(":Node"))
            {
                objects.insert(id, object);
                matters = true;
            } else {
                matters |= objects.remove(&id).is_some();
            }
        }
    }
    pending.drain(..used);
    Ok(matters)
}

fn pipewire_streams(objects: &HashMap<u64, Value>) -> Vec<Stream> {
    let mut nodes: Vec<_> = objects.iter().collect();
    // Always in the same order, so that a change is a real one.
    nodes.sort_by_key(|(id, _)| **id);
    let streams = nodes.into_iter().filter_map(|(_, node)| {
        let info = &node["info"];
        let sound = match info["props"]["media.class"].as_str()? {
            "Stream/Output/Audio" => Sound::Playing,
            "Stream/Input/Audio" => Sound::Microphone,
            _ => return None,
        };
        let settings = info["params"]["Props"].as_array();
        let is_muted = settings.into_iter().flatten().any(|settings| {
            ["mute", "softMute"]
                .iter()
                .any(|key| settings[*key] == true)
                || is_silent(settings["channelVolumes"].as_array().into_iter().flatten())
        });
        if info["state"] != "running" || is_muted || is_yes(&info["props"]["pulse.corked"]) {
            return None;
        }
        // Some apps only say who they are on their connection.
        let client = info["props"]["client.id"].as_u64();
        let client = client.and_then(|id| objects.get(&id));
        let client = client.map_or(&Value::Null, |client| &client["info"]["props"]);
        stream(sound, &[&info["props"], client])
    });
    streams.collect()
}

/// Follows PulseAudio until something goes wrong, and returns what.
async fn pulse(tell: &mut impl FnMut(Vec<Stream>)) -> String {
    let error = async {
        // PipeWire answers here, too, but with a longer name.
        let server = ask_pulse(&["info"]).await?;
        if server["server_name"] != "pulseaudio" {
            return Err("it isn't what plays sound here".into());
        }
        let (_program, output) = start("pactl", &["subscribe"])?;
        let mut lines = BufReader::new(output).lines();
        tell(pulse_streams().await?);
        // It takes a moment to listen. Looking counts as news too, so once there
        // is any, nothing can be missed.
        let mut looks_blindly = 10;
        let mut look = Some(Instant::now() + Duration::from_secs(1));
        loop {
            let time = async {
                match look {
                    Some(time) => sleep_until(time).await,
                    None => pending().await,
                }
            };
            tokio::select! {
                line = lines.next_line() => {
                    let line = line.map_err(|error| format!("pactl: {error}"))?;
                    let line = line.ok_or("pactl stopped")?;
                    looks_blindly = 0;
                    // Changes come in groups, such as while the volume moves.
                    if line.contains("sink-input") || line.contains("source-output") {
                        look.get_or_insert(Instant::now() + Duration::from_millis(200));
                    }
                }
                () = time => {
                    look = (looks_blindly > 0).then(|| Instant::now() + Duration::from_secs(1));
                    looks_blindly = u32::saturating_sub(looks_blindly, 1);
                    tell(pulse_streams().await?);
                }
            }
        }
    };
    let error: Result<std::convert::Infallible, String> = error.await;
    let Err(error) = error;
    error
}

async fn pulse_streams() -> Result<Vec<Stream>, String> {
    let mut streams = Vec::new();
    for (kind, sound) in [
        ("sink-inputs", Sound::Playing),
        ("source-outputs", Sound::Microphone),
    ] {
        let list = ask_pulse(&["list", kind]).await?;
        let list = list.as_array().ok_or("pactl gave no list")?;
        streams.extend(list.iter().filter_map(|entry| pulse_stream(sound, entry)));
    }
    Ok(streams)
}

fn pulse_stream(sound: Sound, entry: &Value) -> Option<Stream> {
    let volumes = entry["volume"].as_object().into_iter().flatten();
    let is_silent = is_silent(volumes.map(|(_, volume)| &volume["value"]));
    // Without a clear answer, nothing sounds.
    if entry["corked"] != false || entry["mute"] != false || is_silent {
        return None;
    }
    stream(sound, &[&entry["properties"]])
}

async fn ask_pulse(args: &[&str]) -> Result<Value, String> {
    let mut command = Command::new("pactl");
    let command = command.arg("--format=json").args(args).env("LC_ALL", "C");
    let output = timeout(Duration::from_secs(5), command.kill_on_drop(true).output());
    let output = output.await.map_err(|_| "pactl took too long")?;
    let output = output.map_err(|error| format!("pactl: {error}"))?;
    if !output.status.success() {
        return Err("pactl found no sound server".into());
    }
    serde_json::from_slice(&output.stdout).map_err(|error| format!("pactl: {error}"))
}

/// Starts a program that goes away with what this returns.
fn start(program: &str, args: &[&str]) -> Result<(Child, ChildStdout), String> {
    let mut child = Command::new(program)
        .args(args)
        // The words to look for are the English ones.
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("{program}: {error}"))?;
    let output = child.stdout.take().ok_or("there is no output")?;
    Ok((child, output))
}

/// Whether every channel is turned down all the way. No channels say nothing.
fn is_silent<'a>(volumes: impl Iterator<Item = &'a Value>) -> bool {
    let mut volumes = volumes.peekable();
    volumes.peek().is_some() && volumes.all(|volume| volume.as_f64() == Some(0.0))
}

fn is_yes(value: &Value) -> bool {
    *value == true || *value == "true" || *value == "yes"
}

/// Speech for blind people, which comes and goes all day.
const SPEECH: &[&str] = &[
    "speech-dispatcher",
    "speech dispatcher",
    "sd_dummy",
    "speechd",
    "espeak",
    "festival",
    "flite",
    "piper",
    "rhvoice",
    "orca",
    "screen reader",
    "accessibility",
];

/// Short sounds that nobody listens to for long.
const SIGNALS: &[&str] = &[
    "event sound",
    "notification",
    "system sound",
    "alert",
    "bell",
    "beep",
    "libcanberra",
    "xdg-desktop-portal",
    "wireplumber",
];

/// These ask by themselves while a video plays, and also play advertisements.
const BROWSERS: &[&str] = &[
    "firefox",
    "chromium",
    "google-chrome",
    "chrome",
    "brave",
    "vivaldi",
    "microsoft-edge",
    "msedge",
    "opera",
    "tor browser",
    "zen browser",
    "zen-browser",
    "waterfox",
    "librewolf",
];

/// These count as games, or not at all.
const GAMES: &[&str] = &[
    "steam",
    "gamescope",
    "lutris",
    "heroic",
    "prismlauncher",
    "minecraft",
    "wine",
    "proton",
    "retroarch",
    "dolphin-emu",
    "pcsx2",
    "rpcs3",
    "citra",
    "yuzu",
    "ryujinx",
];

const REMOTE: &[&str] = &[
    "spotify connect",
    "chromecast",
    "airplay",
    "raop",
    "dlna",
    "upnp",
    "snapcast",
    "shairport",
    "network stream",
    "http://",
    "https://",
    "rtsp://",
    "rtmp://",
    "mms://",
    "icy://",
];

/// Whether a text has one of these at the start of a word, in lower case. So
/// "Campbell" is no bell.
fn mentions(text: &str, words: &[&str]) -> bool {
    words.iter().any(|word| {
        text.match_indices(word).any(|(place, _)| {
            let before = text[..place].chars().next_back();
            before.is_none_or(|before| !before.is_alphanumeric())
        })
    })
}

/// What counts as a hold, if anything. The first properties come first.
fn stream(sound: Sound, properties: &[&Value]) -> Option<Stream> {
    let get = |key: &str| {
        let mut found = properties.iter().filter_map(|of| of[key].as_str());
        found.find(|text| !text.trim().is_empty())
    };
    let role = get("media.role").unwrap_or_default().to_lowercase();
    if ["event", "notification", "a11y"].contains(&role.as_str()) {
        return None;
    }
    let who = [
        "application.name",
        "app.name",
        "application.process.binary",
        "application.process.executable",
        "application.id",
        "pipewire.access.portal.app_id",
        "application.icon_name",
        "node.name",
        "node.description",
    ];
    let mut names: Vec<_> = who.iter().filter_map(|key| get(key)).collect();
    let name = names.first()?.trim().to_owned();
    let identity = names.join("\n").to_lowercase();
    let is_browser = mentions(&identity, BROWSERS);
    let counts = match sound {
        Sound::Playing => {
            ![SPEECH, SIGNALS, GAMES]
                .iter()
                .any(|words| mentions(&identity, words))
                && !is_browser
        }
        // A call. Other programs may record all day, such as an equalizer.
        Sound::Microphone => {
            is_browser
                && !properties
                    .iter()
                    .any(|of| is_yes(&of["stream.capture.sink"]))
        }
    };
    // The title can be private, so it is only for patterns.
    names.extend(get("media.name"));
    names.dedup();
    counts.then(|| Stream {
        name,
        names: names.into_iter().map(Into::into).collect(),
        sound,
        is_remote: mentions(&identity, REMOTE),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: u64, class: &str, state: &str, app: &str) -> Value {
        json!({"id": id, "type": "PipeWire:Interface:Node", "info": {
            "state": state,
            "props": {"media.class": class, "application.name": app},
            "params": {"Props": [{"volume": 1.0}, {"mute": false, "softMute": false}]},
        }})
    }

    fn playing(app: &str) -> Value {
        node(5, "Stream/Output/Audio", "running", app)
    }

    fn found(objects: &[Value]) -> Vec<String> {
        let mut pending = serde_json::to_vec(objects).unwrap();
        let mut known = HashMap::new();
        take_changes(&mut pending, &mut known).unwrap();
        let streams = pipewire_streams(&known);
        streams.into_iter().map(|stream| stream.name).collect()
    }

    #[test]
    fn only_what_can_be_heard_counts() {
        assert_eq!(found(&[playing("VLC")]), ["VLC"]);
        let mut muted = playing("VLC");
        muted["info"]["params"]["Props"][1]["softMute"] = json!(true);
        let mut muted_app = playing("VLC");
        muted_app["info"]["params"]["Props"][1]["mute"] = json!(true);
        let mut quiet = playing("VLC");
        quiet["info"]["params"]["Props"][0]["channelVolumes"] = json!([0.0, 0.0]);
        let mut paused = playing("VLC");
        paused["info"]["props"]["pulse.corked"] = json!("true");
        let mut sound = playing("VLC");
        sound["info"]["props"]["media.role"] = json!("Event");
        let idle = node(5, "Stream/Output/Audio", "idle", "VLC");
        let sink = node(5, "Audio/Sink", "running", "VLC");
        let records = node(5, "Stream/Input/Audio", "running", "VLC");
        for silent in [muted, muted_app, quiet, paused, sound, idle, sink, records] {
            assert_eq!(found(std::slice::from_ref(&silent)), [""; 0], "{silent}");
        }
    }

    #[test]
    fn some_apps_never_count() {
        for (app, counts) in [
            ("Firefox", false),
            ("Google Chrome", false),
            ("speech-dispatcher-dummy", false),
            ("Steam", false),
            ("wine64-preloader", false),
            ("Glen Campbell Player", true),
            ("Spotify", true),
        ] {
            assert_eq!(!found(&[playing(app)]).is_empty(), counts, "{app}");
        }
        // Only a browser is in a call. Others may listen all day.
        let microphone = |app| found(&[node(5, "Stream/Input/Audio", "running", app)]);
        assert_eq!(microphone("Firefox"), ["Firefox"]);
        assert_eq!(microphone("easyeffects"), [""; 0]);
        // A tab that records what plays has nothing to do with it either.
        let mut monitor = node(5, "Stream/Input/Audio", "running", "Firefox");
        monitor["info"]["props"]["stream.capture.sink"] = json!("true");
        assert_eq!(found(&[monitor]), [""; 0]);
        // The name can be about the page, and the program says what it is.
        let mut page = playing("A page");
        page["info"]["props"]["application.process.executable"] = json!("/usr/bin/firefox");
        assert_eq!(found(&[page]), [""; 0]);
    }

    #[test]
    fn only_what_pulseaudio_plays_out_loud_counts() {
        let input = |corked, mute, volume| {
            let volume = json!({"front-left": {"value": volume}, "front-right": {"value": 0}});
            let properties = json!({"application.name": "mpv"});
            json!({"corked": corked, "mute": mute, "volume": volume, "properties": properties})
        };
        let counts = |input| pulse_stream(Sound::Playing, &input).is_some();
        assert!(counts(input(false, false, 100)));
        assert!(!counts(input(true, false, 100)));
        assert!(!counts(input(false, true, 100)));
        assert!(!counts(input(false, false, 0)));
    }

    #[test]
    fn an_app_can_say_who_it_is_on_its_connection() {
        let mut stream = playing("");
        stream["info"]["props"]["client.id"] = json!(12);
        let props = json!({"application.name": "Firefox"});
        let client = json!({"id": 12, "type": "PipeWire:Interface:Client",
            "info": {"props": props}});
        assert_eq!(
            found(&[client.clone(), stream.clone()]),
            [""; 0],
            "it's a browser"
        );
        let mut client = client;
        client["info"]["props"]["application.name"] = json!("mpv");
        assert_eq!(found(&[client, stream]), ["mpv"]);
    }

    #[test]
    fn sound_from_another_device_is_known() {
        let mut known = HashMap::from([(5, playing("Spotify Connect"))]);
        assert!(pipewire_streams(&known)[0].is_remote);
        // The address of a film isn't where it plays.
        let mut film = playing("mpv");
        film["info"]["props"]["media.name"] = json!("https://example.org/film");
        known.insert(5, film);
        let film = &pipewire_streams(&known)[0];
        assert!(!film.is_remote);
        assert_eq!(film.names, ["mpv", "https://example.org/film"]);
    }

    #[test]
    fn changes_can_come_in_pieces() {
        let lists = [
            json!([playing("a ] \" b"), {"id": 6, "type": "PipeWire:Interface:Metadata"}]),
            json!([{"id": 5, "info": null}]),
        ];
        let all = format!("{}\n{}\n", lists[0], lists[1]);
        let (mut pending, mut objects) = (Vec::new(), HashMap::new());
        let mut most = 0;
        for byte in all.bytes() {
            pending.push(byte);
            take_changes(&mut pending, &mut objects).unwrap();
            most = most.max(objects.len());
        }
        assert_eq!((most, objects.len()), (1, 0));
        assert!(pending.iter().all(u8::is_ascii_whitespace));
        assert!(take_changes(&mut b"nonsense".to_vec(), &mut objects).is_err());
    }
}
