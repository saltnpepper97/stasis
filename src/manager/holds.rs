//! What other programs say keeps the computer awake.

use std::time::Instant;

use serde::{Deserialize, Serialize};

/// Where Stasis heard about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// The compositor stops the countdown by itself, and says nothing about the
    /// app that asked for it.
    Compositor,
    /// It asked Stasis itself, or the desktop.
    App,
    Logind,
    /// It has a window open, and is in the config.
    Window,
    /// It plays something, or uses the microphone.
    Media,
    Lid,
    Game,
}

impl Source {
    /// Whether it is about programs that ask, which the config can ignore. The
    /// others have settings of their own.
    pub fn asks(self) -> bool {
        matches!(self, Self::Compositor | Self::App | Self::Logind)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Blocks {
    #[default]
    Everything,
    Suspend,
}

/// A program that wants the computer to stay awake, as far as it is known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Holder {
    pub name: Option<String>,
    pub reason: Option<String>,
    pub blocks: Blocks,
}

impl Holder {
    /// Programs can send any text. The start is enough to recognise it.
    pub fn new(name: &str, reason: &str, blocks: Blocks) -> Self {
        let text = |text: &str| (!text.is_empty()).then(|| text.chars().take(200).collect());
        Self {
            name: text(name),
            reason: text(reason),
            blocks,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    pub source: Source,
    pub holder: Holder,
    /// Since when Stasis knows of it.
    pub since: Instant,
}

impl Hold {
    /// Whether Stasis has to stop the clock for it.
    pub fn stops_clock(&self) -> bool {
        self.holder.blocks == Blocks::Everything && self.source != Source::Compositor
    }
}

/// Each source always sends its full list, so nothing can be left behind.
pub fn replace(holds: &mut Vec<Hold>, source: Source, holders: Vec<Holder>, now: Instant) {
    let mut old: Vec<_> = holds.extract_if(.., |hold| hold.source == source).collect();
    holds.extend(holders.into_iter().map(|holder| {
        let known = old.iter().position(|hold| hold.holder == holder);
        known.map(|place| old.remove(place)).unwrap_or(Hold {
            source,
            holder,
            since: now,
        })
    }));
    // The same list again must not look like news.
    holds.sort_by_key(|hold| hold.source);
}
