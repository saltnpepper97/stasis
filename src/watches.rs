//! Follows what runs on this computer, as far as the settings have a use for
//! it, and works out what that holds off.

use std::future::pending;

use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;

use crate::config::Settings;
use crate::manager::{Blocks, Event, Holder, Source};
use crate::pattern;
use crate::sources::media::{self, Sound, Stream};
use crate::sources::windows;

#[derive(Default)]
pub struct Watches {
    /// The apps with a window open.
    windows: Watch<Vec<String>>,
    media: Watch<Vec<Stream>>,
}

impl Watches {
    /// Starts and stops to listen, so that only what the settings need can wake
    /// Stasis up.
    pub fn follow(&mut self, settings: &Settings) {
        let (keep_awake, no_suspend) = (&settings.keep_awake, &settings.no_suspend);
        let apps = !keep_awake.apps.is_empty() || !no_suspend.apps.is_empty();
        self.windows.follow(apps, windows::watch);
        let media = keep_awake.media || !no_suspend.media.is_empty();
        self.media.follow(media, media::watch);
    }

    /// Waits for news, and says what about.
    pub async fn changed(&mut self) -> Source {
        tokio::select! {
            () = self.windows.changed() => Source::Window,
            () = self.media.changed() => Source::Media,
        }
    }

    /// Everything that these sources hold off with some settings.
    pub fn all(&self, settings: &Settings) -> [Event; 2] {
        [Source::Window, Source::Media].map(|source| self.held(source, settings))
    }

    /// What one source holds off.
    pub fn held(&self, source: Source, settings: &Settings) -> Event {
        let mut holders = Vec::new();
        let found: Vec<_> = match source {
            Source::Window => {
                let apps = self.windows.now.iter();
                apps.filter_map(|app| window(app, settings)).collect()
            }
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
    fn follow<F>(&mut self, is_needed: bool, watch: impl FnOnce(UnboundedSender<T>) -> F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        if !is_needed {
            if let Some((task, _)) = self.task.take() {
                task.abort();
            }
            self.now = T::default();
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
