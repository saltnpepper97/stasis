//! Follows what runs on this computer, as far as the settings have a use for
//! it, and works out what that holds off.

use std::future::pending;
use std::time::Duration;

use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;

use crate::config::Settings;
use crate::game::{self, Game};
use crate::manager::{Blocks, Event, Holder, Source};
use crate::pattern;
use crate::sources::media::{self, Sound, Stream};
use crate::sources::{gamepad, games, windows};

#[derive(Default)]
pub struct Watches {
    /// The apps with a window open.
    windows: Watch<Option<Vec<String>>>,
    games: Watch<Vec<Game>>,
    scan: Option<mpsc::Sender<()>>,
    extra: Option<Vec<String>>,
    games_changed: bool,
    media: Watch<Vec<Stream>>,
    gamepad: Watch<Option<gamepad::Input>>,
    delay: tokio::sync::watch::Sender<Duration>,
}

impl Watches {
    /// Starts and stops to listen, so that only what the settings need can wake
    /// Stasis up.
    pub fn follow(&mut self, settings: &Settings, shortest: Option<Duration>) {
        let (keep_awake, no_suspend) = (&settings.keep_awake, &settings.no_suspend);
        let apps = !keep_awake.apps.is_empty() || !no_suspend.apps.is_empty();
        self.windows
            .follow(apps || keep_awake.games, windows::watch);
        let extra = keep_awake.games.then(|| keep_awake.extra_games.clone());
        if extra != self.extra {
            self.extra = extra;
            self.follow_games();
        }
        let media = keep_awake.media || !no_suspend.media.is_empty();
        self.media.follow(media, media::watch);
        // Read queued input well before even the earliest warning.
        let rest = gamepad::MAX_REST;
        self.delay
            .send_replace(shortest.map_or(rest, |wait| rest.min(wait / 2)));
        self.gamepad.follow(keep_awake.gamepad, |news| {
            gamepad::watch(news, self.delay.subscribe())
        });
    }

    fn follow_games(&mut self) {
        self.games.stop();
        self.scan = None;
        if let Some(extra) = &self.extra
            && self.windows.now.is_some()
        {
            let (scan, news) = mpsc::channel(1);
            self.games
                .follow(true, |sender| games::watch(news, sender, extra.clone()));
            self.scan = Some(scan);
            self.look();
        }
    }

    fn look(&self) {
        if let Some(scan) = &self.scan {
            // One look covers all the windows that opened together.
            let _ = scan.try_send(());
        }
    }

    /// Waits for news, and says what it means with some settings.
    pub async fn changed(&mut self, settings: &Settings) -> Event {
        if std::mem::take(&mut self.games_changed) {
            return self.held(Source::Game, settings);
        }
        tokio::select! {
            () = self.windows.changed() => {
                if self.extra.is_some() {
                    if self.windows.now.is_none() || self.scan.is_none() {
                        self.follow_games();
                    } else {
                        self.look();
                    }
                    self.games_changed = true;
                }
                self.held(Source::Window, settings)
            }
            () = self.games.changed() => self.held(Source::Game, settings),
            () = self.media.changed() => self.held(Source::Media, settings),
            () = self.gamepad.changed() => self.input().unwrap(),
        }
    }

    fn input(&self) -> Option<Event> {
        self.gamepad.now.map(|input| Event::Used {
            at: input.at,
            until: input.until,
        })
    }

    /// A held control still counts after changing profiles.
    pub fn all(&self, settings: &Settings) -> Vec<Event> {
        let mut events = vec![
            self.held(Source::Window, settings),
            self.held(Source::Media, settings),
            self.held(Source::Game, settings),
        ];
        events.extend(self.input());
        events
    }

    fn playing(&self, settings: &Settings) -> Vec<Holder> {
        let extra = &settings.keep_awake.extra_games;
        let windows = self
            .windows
            .now
            .iter()
            .flatten()
            .filter_map(|app| game::window(app, extra));
        // Prefer the game's own name to its window id. Ignoring its folder
        // must also rule out a second process or a window with the same id.
        let mut found = self.games.now.clone();
        found.extend(windows);
        let mut holders = Vec::new();
        for (i, game) in found.iter().enumerate() {
            if found[..i].iter().any(|other| game.same(other))
                || found[i..]
                    .iter()
                    .any(|other| game.same(other) && other.matches(&settings.ignore.games))
            {
                continue;
            }
            holders.push(Holder::new(&game.name, game.launcher, Blocks::Everything));
        }
        holders
    }

    /// What one source holds off.
    pub fn held(&self, source: Source, settings: &Settings) -> Event {
        let mut holders = Vec::new();
        let found: Vec<_> = match source {
            Source::Window => {
                let apps = self.windows.now.iter().flatten();
                apps.filter_map(|app| window(app, settings)).collect()
            }
            Source::Game if settings.keep_awake.games => self.playing(settings),
            Source::Media => {
                let streams = self.media.now.iter();
                streams
                    .filter_map(|stream| sound(stream, settings))
                    .collect()
            }
            // The others report by themselves.
            _ => Vec::new(),
        };
        for holder in found {
            // One app can play several things.
            if !holders.contains(&holder) {
                holders.push(holder);
            }
        }
        Event::Holds { source, holders }
    }
}

/// In both lists, everything wins.
fn window(app: &str, settings: &Settings) -> Option<Holder> {
    let fits = |patterns: &[String]| pattern::any(patterns, &[app]);
    let blocks = if fits(&settings.keep_awake.apps) {
        Blocks::Everything
    } else if fits(&settings.no_suspend.apps) {
        Blocks::Suspend
    } else {
        return None;
    };
    Some(Holder::new(app, "", blocks))
}

/// Unlike with apps, `no-suspend` wins, as `keep-awake` has no list for media.
fn sound(stream: &Stream, settings: &Settings) -> Option<Holder> {
    let ignore = &settings.ignore;
    if pattern::any(&ignore.media, &stream.names) || ignore.remote_media && stream.is_remote {
        return None;
    }
    let blocks = if pattern::any(&settings.no_suspend.media, &stream.names) {
        Blocks::Suspend
    } else if settings.keep_awake.media {
        Blocks::Everything
    } else {
        return None;
    };
    let reason = match stream.sound {
        Sound::Playing => "",
        Sound::Microphone => "using the microphone",
    };
    Some(Holder::new(&stream.name, reason, blocks))
}

struct Watch<T> {
    /// The one that listens, and what it says.
    task: Option<(JoinHandle<()>, UnboundedReceiver<T>)>,
    now: T,
}

impl<T: Default> Default for Watch<T> {
    fn default() -> Self {
        Self {
            task: None,
            now: T::default(),
        }
    }
}

impl<T: Default> Watch<T> {
    fn stop(&mut self) {
        if let Some((task, _)) = self.task.take() {
            task.abort();
        }
        self.now = T::default();
    }

    fn follow<F>(&mut self, is_needed: bool, watch: impl FnOnce(UnboundedSender<T>) -> F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        if !is_needed {
            self.stop();
        } else if self
            .task
            .as_ref()
            .is_none_or(|(task, _)| task.is_finished())
        {
            // With its own channel, nothing from an earlier one comes in late.
            let (news, heard) = mpsc::unbounded_channel();
            self.task = Some((tokio::spawn(watch(news)), heard));
            self.now = T::default();
        }
    }

    async fn changed(&mut self) {
        if let Some((_, heard)) = &mut self.task
            && let Some(now) = heard.recv().await
        {
            self.now = now;
            return;
        }
        // Nothing more comes, until the settings start another one.
        pending().await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::config::{Config, Mode};

    fn settings(change: impl FnOnce(&mut Settings)) -> Settings {
        let config = Config::only_lock(Duration::from_secs(1), None);
        // The copy that Stasis saves is the easiest way to get one to change.
        let text = serde_json::to_string(config.settings(&Mode::default())).unwrap();
        let mut settings = serde_json::from_str(&text).unwrap();
        change(&mut settings);
        settings
    }

    fn stream(name: &str, is_remote: bool) -> Stream {
        Stream {
            name: name.into(),
            names: vec![name.into()],
            sound: Sound::Playing,
            is_remote,
        }
    }

    #[test]
    fn each_app_counts_once_and_other_devices_not_at_all() {
        let mut watches = Watches::default();
        watches.media.now = vec![
            stream("mpv", false),
            stream("mpv", false),
            stream("AirPlay", true),
        ];
        let names = |settings: &Settings| match watches.held(Source::Media, settings) {
            Event::Holds { holders, .. } => holders.into_iter().filter_map(|h| h.name).collect(),
            _ => Vec::new(),
        };
        assert_eq!(names(&settings(|_| {})), ["mpv"]);
        let remote = settings(|settings| settings.ignore.remote_media = false);
        assert_eq!(names(&remote), ["mpv", "AirPlay"]);
    }

    #[tokio::test]
    async fn a_gamepad_reports_input_and_forgets_it_when_switched_off() {
        let mut watches = Watches::default();
        let at = std::time::Instant::now();
        let until = Some(at + Duration::from_secs(120));
        watches.gamepad.follow(true, |news| async move {
            news.send(Some(gamepad::Input { at, until })).unwrap();
            pending().await
        });
        let on = settings(|s| {
            s.keep_awake.media = false;
            s.keep_awake.games = false;
        });
        let wait = Duration::from_secs(1);
        watches.follow(&on, Some(wait));
        assert_eq!(*watches.delay.borrow(), wait / 2);
        let input = Event::Used { at, until };
        let heard = tokio::time::timeout(wait, watches.changed(&on))
            .await
            .unwrap();
        assert_eq!(heard, input);
        assert!(watches.all(&on).contains(&input));

        let off = settings(|s| {
            s.keep_awake.games = false;
            s.keep_awake.media = false;
            s.keep_awake.gamepad = false;
        });
        watches.follow(&off, None);
        assert!(!watches.all(&off).contains(&input));
        assert!(watches.gamepad.task.is_none());
    }

    #[test]
    fn nothing_old_is_left_when_it_stops_listening() {
        let mut watch = Watch {
            now: vec![1],
            ..Watch::default()
        };
        watch.follow(false, |_| pending());
        assert!(watch.now.is_empty());
    }

    #[tokio::test]
    async fn a_new_start_forgets_what_the_last_one_said() {
        let mut watch = Watch::default();
        let ends = |news: UnboundedSender<Vec<i32>>| async move {
            let _ = news.send(vec![1]);
        };
        watch.follow(true, ends);
        watch.changed().await;
        while !watch.task.as_ref().unwrap().0.is_finished() {
            tokio::task::yield_now().await;
        }
        watch.follow(true, |_| pending());
        assert!(watch.now.is_empty());
    }
}
