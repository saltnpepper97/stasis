//! Reads `stasis.kugi`.

use std::path::PathBuf;
use std::time::Duration;

use kugi::{Code, Data, Item, Label, Span, Style, Table};
use serde::{Deserialize, Deserializer, Serialize, de::Error};

pub use crate::log::Level;
use crate::step::StepName;
use crate::text::show_steps;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// What applies without a profile.
    main: Plan,
    /// What applies with each profile, main settings included.
    profiles: Vec<(String, Plan)>,
    /// Problems that didn't stop the config from loading.
    #[serde(skip)]
    pub warnings: Vec<String>,
}

impl Config {
    /// Settings that lock the screen and do nothing else. Without a locker, they
    /// do nothing at all.
    pub fn only_lock(at: Duration, locker: Option<&str>) -> Self {
        let settings = || Settings {
            steps: locker
                .map(|locker| StepConfig {
                    name: StepName::Lock,
                    at,
                    run: Some(locker.into()),
                    resume: None,
                    enabled: true,
                    warn: None,
                })
                .into_iter()
                .collect(),
            sleep: Sleep {
                lock_first: true,
                before: None,
                after: None,
            },
            lid: Lid::default(),
            keep_awake: KeepAwake::default(),
            no_suspend: NoSuspend::default(),
            ignore: Ignore::default(),
            run_on: RunOn::default(),
            log: Level::default(),
            notifications: Notifications::default(),
        };
        Self {
            main: Plan {
                ac: settings(),
                battery: settings(),
            },
            profiles: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// The settings to use now. Without a profile, or if it doesn't exist, the
    /// main ones.
    pub fn settings(&self, mode: &Mode) -> &Settings {
        let mut profiles = self.profiles.iter();
        let found = profiles.find(|(name, _)| Some(name) == mode.profile.as_ref());
        let plan = found.map_or(&self.main, |(_, plan)| plan);
        match mode.power {
            Some(Power::Battery) => &plan.battery,
            Some(Power::Ac) | None => &plan.ac,
        }
    }

    /// Whether it does nothing at all, with or without a profile.
    pub fn is_empty(&self) -> bool {
        let mut plans = self.profiles.iter().map(|(_, plan)| plan);
        self.main.is_empty() && plans.all(Plan::is_empty)
    }

    pub fn has_profile(&self, name: &str) -> bool {
        self.profiles().any(|profile| profile == name)
    }

    pub fn profiles(&self) -> impl Iterator<Item = &str> {
        self.profiles.iter().map(|(name, _)| name.as_str())
    }
}

/// What decides which settings apply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mode {
    pub profile: Option<String>,
    /// `None` until something says.
    pub power: Option<Power>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Power {
    Ac,
    Battery,
}

/// The settings for each power source.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    ac: Settings,
    battery: Settings,
}

impl Plan {
    fn is_empty(&self) -> bool {
        self.ac.steps.is_empty() && self.battery.steps.is_empty()
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// In file order.
    pub steps: Vec<StepConfig>,
    pub sleep: Sleep,
    /// Copies from before this setting don't have it, nor the next ones.
    #[serde(default)]
    pub keep_awake: KeepAwake,
    #[serde(default)]
    pub no_suspend: NoSuspend,
    #[serde(default)]
    pub ignore: Ignore,
    #[serde(default)]
    pub notifications: Notifications,
    #[serde(default)]
    pub log: Level,
    #[serde(default)]
    pub run_on: RunOn,
    #[serde(default)]
    pub lid: Lid,
}

impl Settings {
    /// The steps that run by themselves in one line, in that order.
    pub fn order(&self) -> String {
        let mut steps: Vec<_> = self.steps.iter().filter(|step| step.enabled).collect();
        steps.sort_by_key(|step| step.at);
        show_steps(steps.iter().map(|step| (step.name.as_str(), step.at)))
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notifications {
    /// Whether to say when a timed pause ends.
    pub resume: bool,
    pub icon: String,
}

impl Default for Notifications {
    fn default() -> Self {
        Self {
            resume: true,
            icon: "stasis".into(),
        }
    }
}

/// What stops the countdown.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeepAwake {
    /// Whether other programs can ask for it.
    pub inhibitors: bool,
    /// Patterns for the ids of apps that do so while they have a window open.
    #[serde(default)]
    pub apps: Vec<String>,
    /// Whether an app that plays something does so.
    #[serde(default = "yes")]
    pub media: bool,
    /// Whether using a controller counts as input.
    #[serde(default = "yes")]
    pub gamepad: bool,
    #[serde(default = "yes")]
    pub games: bool,
    #[serde(default)]
    pub extra_games: Vec<String>,
}

/// What older copies mean without a setting.
fn yes() -> bool {
    true
}

impl Default for KeepAwake {
    fn default() -> Self {
        Self {
            inhibitors: true,
            apps: Vec::new(),
            media: true,
            gamepad: true,
            games: true,
            extra_games: Vec::new(),
        }
    }
}

/// What holds off only `suspend`.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoSuspend {
    /// The same as for `KeepAwake`.
    pub apps: Vec<String>,
    /// Patterns for what plays.
    #[serde(default)]
    pub media: Vec<String>,
}

/// What never keeps the computer awake.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ignore {
    /// Patterns for what plays.
    pub media: Vec<String>,
    /// Whether that goes for all sound from other devices.
    pub remote_media: bool,
    #[serde(default)]
    pub games: Vec<String>,
}

impl Default for Ignore {
    fn default() -> Self {
        Self {
            media: Vec::new(),
            remote_media: true,
            games: Vec::new(),
        }
    }
}

/// Commands for startup and changes of power source.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunOn {
    pub start: Option<String>,
    pub ac: Option<String>,
    pub battery: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lid {
    pub on_close: Option<String>,
    pub on_open: Option<String>,
    pub when_closed: WhenClosed,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WhenClosed {
    #[default]
    Pause,
    Run,
}

/// What to do around any sleep, whoever started it.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sleep {
    pub lock_first: bool,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepConfig {
    pub name: StepName,
    pub at: Duration,
    /// `screen-off` and `suspend` can run without a command.
    pub run: Option<String>,
    pub resume: Option<String>,
    /// Whether it runs by itself.
    pub enabled: bool,
    pub warn: Option<Warn>,
}

/// A notification before a step.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Warn {
    pub before: Duration,
    pub message: String,
    pub icon: Option<String>,
}

/// Settings as written, in the file itself or in a profile. Later layers
/// change only what they mention.
#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields, default)]
struct Layer {
    lock: Option<Block>,
    screen_off: Option<Block>,
    suspend: Option<Block>,
    step: Vec<(String, Block)>,
    sleep: SleepBlock,
    run_on: RunOnBlock,
    lid: LidBlock,
    keep_awake: KeepAwakeBlock,
    no_suspend: NoSuspendBlock,
    ignore: IgnoreBlock,
    notifications: NotificationsBlock,
    #[serde(deserialize_with = "level")]
    log: Option<Level>,
    /// Only in the file itself, as is `profile`.
    on_battery: Option<Box<Layer>>,
    profile: Vec<(String, Layer)>,
    /// Only in a profile.
    inherit: Option<bool>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Block {
    #[serde(deserialize_with = "some_time")]
    at: Option<Duration>,
    #[serde(deserialize_with = "command")]
    run: Option<String>,
    #[serde(deserialize_with = "command")]
    resume: Option<String>,
    enabled: Option<bool>,
    warn: Option<WarnBlock>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct WarnBlock {
    #[serde(deserialize_with = "some_time")]
    before: Option<Duration>,
    message: Option<String>,
    icon: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RunOnBlock {
    #[serde(deserialize_with = "command")]
    start: Option<String>,
    #[serde(deserialize_with = "command")]
    ac: Option<String>,
    #[serde(deserialize_with = "command")]
    battery: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields, default)]
struct LidBlock {
    #[serde(deserialize_with = "command")]
    on_close: Option<String>,
    #[serde(deserialize_with = "command")]
    on_open: Option<String>,
    #[serde(deserialize_with = "when_closed")]
    when_closed: Option<WhenClosed>,
}

fn when_closed<'de, D: Deserializer<'de>>(value: D) -> Result<Option<WhenClosed>, D::Error> {
    match String::deserialize(value).as_deref() {
        Ok("pause") => Ok(Some(WhenClosed::Pause)),
        Ok("run") => Ok(Some(WhenClosed::Run)),
        _ => Err(D::Error::custom(r#"when-closed must be "pause" or "run""#)),
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields, default)]
struct SleepBlock {
    lock_first: Option<bool>,
    #[serde(deserialize_with = "command")]
    before: Option<String>,
    #[serde(deserialize_with = "command")]
    after: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields, default)]
struct KeepAwakeBlock {
    inhibitors: Option<bool>,
    #[serde(deserialize_with = "patterns")]
    apps: Option<Vec<String>>,
    media: Option<bool>,
    gamepad: Option<bool>,
    games: Option<bool>,
    #[serde(deserialize_with = "patterns")]
    extra_games: Option<Vec<String>>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct NoSuspendBlock {
    #[serde(deserialize_with = "patterns")]
    apps: Option<Vec<String>>,
    #[serde(deserialize_with = "patterns")]
    media: Option<Vec<String>>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields, default)]
struct IgnoreBlock {
    #[serde(deserialize_with = "patterns")]
    media: Option<Vec<String>>,
    remote_media: Option<bool>,
    #[serde(deserialize_with = "patterns")]
    games: Option<Vec<String>>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct NotificationsBlock {
    resume: Option<bool>,
    icon: Option<String>,
}

/// A step as one layer has it, and where that is.
#[derive(Clone)]
struct Written {
    name: StepName,
    place: Span,
    /// The last layer that changed it, for mistakes that only show together.
    changed: Span,
    block: Block,
}

impl Written {
    /// Changes what a later layer mentions.
    fn change(&mut self, later: Written) {
        let Block {
            at,
            run,
            resume,
            enabled,
            warn,
        } = later.block;
        self.changed = later.place;
        let block = &mut self.block;
        block.at = at.or(block.at);
        block.run = run.or(block.run.take());
        block.resume = resume.or(block.resume.take());
        block.enabled = enabled.or(block.enabled);
        if let Some(later) = warn {
            let warn = block.warn.get_or_insert_default();
            warn.before = later.before.or(warn.before);
            warn.message = later.message.or(warn.message.take());
            warn.icon = later.icon.or(warn.icon.take());
        }
    }

    fn finish(self) -> Result<StepConfig, kugi::Error> {
        let Self {
            name,
            changed: place,
            block,
            ..
        } = self;
        let missing = |setting: &str, example: &str| {
            let key = setting.split(' ').next().unwrap_or_default();
            mistake(format!("{name} needs {setting}"), place)
                .with_hint(format!("add something like {key} {example}"))
        };
        let at = block.at.ok_or_else(|| missing("at", "5m"))?;
        let works_alone = match name {
            // With only resume, it isn't clear who turns the screen off.
            StepName::ScreenOff => block.resume.is_none(),
            StepName::Suspend => true,
            _ => false,
        };
        if block.run.is_none() && !works_alone {
            return Err(missing("run", "\"a command\""));
        }
        let warn = match block.warn {
            Some(WarnBlock {
                before,
                message,
                icon,
            }) => {
                let before = before.ok_or_else(|| missing("before in warn", "10s"))?;
                if before >= at {
                    let message = format!("{name} has a warning that would come too early");
                    let hint = "make before in warn shorter than at";
                    return Err(mistake(message, place).with_hint(hint));
                }
                let message =
                    message.ok_or_else(|| missing("message in warn", "\"Locking soon\""))?;
                Some(Warn {
                    before,
                    message,
                    icon,
                })
            }
            None => None,
        };
        Ok(StepConfig {
            name,
            at,
            run: block.run,
            resume: block.resume,
            enabled: block.enabled.unwrap_or(true),
            warn,
        })
    }
}

/// Names that a custom step can't have. Stasis wouldn't treat it as the real
/// lock, for one.
const RESERVED: [StepName; 3] = [StepName::Lock, StepName::ScreenOff, StepName::Suspend];

/// What `stasis profile` calls the main settings.
pub const NO_PROFILE: &str = "none";

fn reserved(name: &str, place: Span) -> kugi::Error {
    let message = format!("the name \"{name}\" is reserved for the built-in step");
    let hint = format!("write {name} {{ … }} without step, or change the name");
    mistake(message, place).with_hint(hint)
}

fn mistake(message: impl Into<String>, place: Span) -> kugi::Error {
    kugi::Error::new(Code::BadValue, message, Label::new(place))
}

/// Reads a time that has to be more than zero.
fn some_time<'de, D: Deserializer<'de>>(value: D) -> Result<Option<Duration>, D::Error> {
    let time = Duration::deserialize(value)?;
    if time.is_zero() {
        return Err(D::Error::custom("the time must be more than zero"));
    }
    Ok(Some(time))
}

/// Kugi reads an enum without quotes, but log takes text.
fn level<'de, D: Deserializer<'de>>(value: D) -> Result<Option<Level>, D::Error> {
    use serde::de::IntoDeserializer;

    let text = String::deserialize(value)?;
    Level::deserialize(text.into_deserializer()).map(Some)
}

/// Reads patterns for names.
fn command<'de, D: Deserializer<'de>>(value: D) -> Result<Option<String>, D::Error> {
    let command = Option::<String>::deserialize(value)?;
    if command.as_ref().is_some_and(|text| text.trim().is_empty()) {
        return Err(D::Error::custom("a command can't be empty"));
    }
    Ok(command)
}

fn patterns<'de, D: Deserializer<'de>>(value: D) -> Result<Option<Vec<String>>, D::Error> {
    let patterns = Vec::<String>::deserialize(value)?;
    if patterns.iter().any(|pattern| pattern.trim().is_empty()) {
        return Err(D::Error::custom("a name can't be empty"));
    }
    Ok(Some(patterns))
}

pub fn load(path: &str) -> Result<Config, kugi::LoadError> {
    let loaded = kugi::load_file(path)?;
    let file: Layer = loaded.deserialize()?;
    let (main, profiles) =
        resolve(file, &loaded.config.settings).map_err(|error| kugi::LoadError {
            error,
            sources: loaded.sources.clone(),
        })?;
    let show = |warning: &kugi::Error| {
        let report = warning.report(&loaded.sources, Style::Plain);
        report.trim_end().to_owned()
    };
    Ok(Config {
        main,
        profiles,
        warnings: loaded.warnings.iter().map(show).collect(),
    })
}

type Profiles = Vec<(String, Plan)>;

/// Works out the settings for every profile and power source, so that a mistake
/// in any of them shows on loading.
fn resolve(mut file: Layer, table: &Table) -> Result<(Plan, Profiles), kugi::Error> {
    refuse(table, "inherit", "inherit only works in a profile")?;
    let on_battery = file.on_battery.take();
    let profiles = std::mem::take(&mut file.profile);
    let ac = Draft::read(file, table)?;
    let mut battery = ac.clone();
    if let Some(layer) = on_battery
        && let Some(Data::Block(table)) = table.get("on-battery").map(|item| &item.data)
    {
        refuse(table, "inherit", "inherit only works in a profile")?;
        refuse(table, "profile", "a profile can't be inside on-battery")?;
        refuse(table, "on-battery", "on-battery can't be inside itself")?;
        battery.change(Draft::read(*layer, table)?);
    }

    // The main settings come first, so a mistake in them isn't blamed on a
    // profile.
    let main = plan(ac.clone(), battery.clone())?;

    let mut resolved = Vec::new();
    for ((name, layer), (_, item)) in profiles.into_iter().zip(labeled(table, "profile")?) {
        if name.is_empty() {
            return Err(unnamed("profile", item.origin));
        }
        if name == NO_PROFILE {
            let message = format!("a profile can't be called \"{NO_PROFILE}\"");
            let hint = format!("stasis profile {NO_PROFILE} goes back to the main settings");
            return Err(mistake(message, item.origin).with_hint(hint));
        }
        let Data::Block(table) = &item.data else {
            continue;
        };
        refuse(table, "profile", "a profile can't be inside another one")?;
        refuse(table, "on-battery", "on-battery can't be inside a profile")?;
        let (mut ac, mut battery) = match layer.inherit {
            Some(false) => Default::default(),
            _ => (ac.clone(), battery.clone()),
        };
        let profile = Draft::read(layer, table)?;
        ac.change(profile.clone());
        battery.change(profile);
        resolved.push((name, plan(ac, battery)?));
    }
    Ok((main, resolved))
}

fn plan(ac: Draft, battery: Draft) -> Result<Plan, kugi::Error> {
    Ok(Plan {
        ac: ac.finish()?,
        battery: battery.finish()?,
    })
}

/// Makes a setting in the wrong place a mistake.
fn refuse(table: &Table, key: &str, message: &str) -> Result<(), kugi::Error> {
    match table.get(key) {
        Some(item) => Err(mistake(message, item.origin)),
        None => Ok(()),
    }
}

/// Settings that later layers can still change.
#[derive(Clone, Default)]
struct Draft {
    steps: Vec<Written>,
    sleep: SleepBlock,
    run_on: RunOnBlock,
    lid: LidBlock,
    keep_awake: KeepAwakeBlock,
    no_suspend: NoSuspendBlock,
    ignore: IgnoreBlock,
    notifications: NotificationsBlock,
    log: Option<Level>,
}

impl Draft {
    fn read(layer: Layer, table: &Table) -> Result<Self, kugi::Error> {
        Ok(Self {
            sleep: layer.sleep.clone(),
            lid: layer.lid.clone(),
            keep_awake: layer.keep_awake.clone(),
            no_suspend: layer.no_suspend.clone(),
            ignore: layer.ignore.clone(),
            log: layer.log,
            run_on: layer.run_on.clone(),
            notifications: layer.notifications.clone(),
            steps: written(layer, table)?,
        })
    }

    /// Changes what a later layer mentions.
    fn change(&mut self, later: Draft) {
        self.log = later.log.or(self.log);
        let run = &mut self.run_on;
        run.start = later.run_on.start.or(run.start.take());
        run.ac = later.run_on.ac.or(run.ac.take());
        run.battery = later.run_on.battery.or(run.battery.take());
        let lid = &mut self.lid;
        lid.on_close = later.lid.on_close.or(lid.on_close.take());
        lid.on_open = later.lid.on_open.or(lid.on_open.take());
        lid.when_closed = later.lid.when_closed.or(lid.when_closed);
        let sleep = &mut self.sleep;
        sleep.lock_first = later.sleep.lock_first.or(sleep.lock_first);
        sleep.before = later.sleep.before.or(sleep.before.take());
        sleep.after = later.sleep.after.or(sleep.after.take());
        let (old, later_on) = (&mut self.keep_awake, later.keep_awake);
        old.inhibitors = later_on.inhibitors.or(old.inhibitors);
        old.apps = later_on.apps.or(old.apps.take());
        old.media = later_on.media.or(old.media);
        old.gamepad = later_on.gamepad.or(old.gamepad);
        old.games = later_on.games.or(old.games);
        old.extra_games = later_on.extra_games.or(old.extra_games.take());
        let (old, later_on) = (&mut self.no_suspend, later.no_suspend);
        old.apps = later_on.apps.or(old.apps.take());
        old.media = later_on.media.or(old.media.take());
        let (old, later_on) = (&mut self.ignore, later.ignore);
        old.media = later_on.media.or(old.media.take());
        old.remote_media = later_on.remote_media.or(old.remote_media);
        old.games = later_on.games.or(old.games.take());
        let (old, later_on) = (&mut self.notifications, later.notifications);
        old.resume = later_on.resume.or(old.resume);
        old.icon = later_on.icon.or(old.icon.take());
        for step in later.steps {
            match self.steps.iter_mut().find(|old| old.name == step.name) {
                Some(old) => old.change(step),
                None => self.steps.push(step),
            }
        }
    }

    fn finish(self) -> Result<Settings, kugi::Error> {
        let steps = self.steps.into_iter().map(Written::finish);
        let usual = Notifications::default();
        Ok(Settings {
            steps: steps.collect::<Result<_, _>>()?,
            sleep: Sleep {
                lock_first: self.sleep.lock_first.unwrap_or(true),
                before: self.sleep.before,
                after: self.sleep.after,
            },
            lid: Lid {
                on_close: self.lid.on_close,
                on_open: self.lid.on_open,
                when_closed: self.lid.when_closed.unwrap_or_default(),
            },
            keep_awake: KeepAwake {
                inhibitors: self.keep_awake.inhibitors.unwrap_or(true),
                apps: self.keep_awake.apps.unwrap_or_default(),
                media: self.keep_awake.media.unwrap_or(true),
                gamepad: self.keep_awake.gamepad.unwrap_or(true),
                games: self.keep_awake.games.unwrap_or(true),
                extra_games: self.keep_awake.extra_games.unwrap_or_default(),
            },
            no_suspend: NoSuspend {
                apps: self.no_suspend.apps.unwrap_or_default(),
                media: self.no_suspend.media.unwrap_or_default(),
            },
            ignore: Ignore {
                media: self.ignore.media.unwrap_or_default(),
                remote_media: self.ignore.remote_media.unwrap_or(true),
                games: self.ignore.games.unwrap_or_default(),
            },
            log: self.log.unwrap_or_default(),
            run_on: RunOn {
                start: self.run_on.start,
                ac: self.run_on.ac,
                battery: self.run_on.battery,
            },
            notifications: Notifications {
                resume: self.notifications.resume.unwrap_or(usual.resume),
                icon: self.notifications.icon.unwrap_or(usual.icon),
            },
        })
    }
}

/// The steps of one layer. Those at the same time run in file order, with
/// includes in place.
fn written(mut layer: Layer, table: &Table) -> Result<Vec<Written>, kugi::Error> {
    let mut built_in = Vec::new();
    for (key, item) in table.iter() {
        let (name, block) = match key {
            "lock" => (StepName::Lock, layer.lock.take()),
            "screen-off" => (StepName::ScreenOff, layer.screen_off.take()),
            "suspend" => (StepName::Suspend, layer.suspend.take()),
            _ => continue,
        };
        built_in.extend(block.map(|block| Written {
            name,
            place: item.origin,
            changed: item.origin,
            block,
        }));
    }
    let mut named = Vec::new();
    // Both lists hold the same steps in the same order.
    for ((name, block), (_, item)) in layer.step.into_iter().zip(labeled(table, "step")?) {
        if RESERVED.iter().any(|step| step.as_str() == name) {
            return Err(reserved(&name, item.origin));
        }
        named.push(Written {
            name: StepName::Custom(name),
            place: item.origin,
            changed: item.origin,
            block,
        });
    }

    // Kugi keeps named steps together, so each of the two lists is in order,
    // but nothing says how they mix. Within a file, the place does. Between
    // files, the one that Kugi came across first is the best guess.
    let mut files = Vec::new();
    for (key, item) in table.iter() {
        files.push(item.origin.file);
        if key == "step" {
            files.extend(named.iter().map(|step| step.place.file));
        }
    }
    let comes_first = |a: &Written, b: &Written| {
        let (a, b) = (a.place, b.place);
        if a.file == b.file {
            return a.start < b.start;
        }
        files.iter().find(|file| [a.file, b.file].contains(file)) == Some(&a.file)
    };
    let mut steps = Vec::new();
    let mut named = named.into_iter().peekable();
    for step in built_in {
        while let Some(earlier) = named.next_if(|named| comes_first(named, &step)) {
            steps.push(earlier);
        }
        steps.push(step);
    }
    steps.extend(named);
    Ok(steps)
}

/// The entries of a key that takes a name, such as `step "dim"`.
fn labeled<'a>(table: &'a Table, key: &str) -> Result<Vec<(&'a str, &'a Item)>, kugi::Error> {
    let Some(item) = table.get(key) else {
        return Ok(Vec::new());
    };
    match &item.data {
        Data::Labeled(entries) => Ok(entries.iter().collect()),
        _ => Err(unnamed(key, item.origin)),
    }
}

fn unnamed(key: &str, place: Span) -> kugi::Error {
    let hint = format!("write it in quotes, like {key} \"name\" {{ … }}");
    mistake(format!("{key} needs a name"), place).with_hint(hint)
}

/// The config that Stasis uses, if there is one.
pub fn find() -> Result<String, String> {
    let path = path()?;
    // Any other problem, such as a folder that can't be read, shows on loading.
    if matches!(path.try_exists(), Ok(false)) {
        let place = path.display();
        return Err(if path.is_symlink() {
            format!("{place} is a link to a file that isn't there")
        } else {
            format!("there is no config at {place}. examples/stasis.kugi shows how to write one")
        });
    }
    let path = path.into_os_string().into_string();
    path.map_err(|_| "the config path isn't valid UTF-8".into())
}

/// Where the config lives.
pub fn path() -> Result<PathBuf, &'static str> {
    Ok(folder("XDG_CONFIG_HOME", ".config")?.join("stasis.kugi"))
}

/// Stasis's own folder in one of the usual places: the one the variable names,
/// or else the one in the home folder.
pub fn folder(variable: &str, in_home: &str) -> Result<PathBuf, &'static str> {
    let folder = std::env::var_os(variable)
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(in_home)))
        .ok_or("couldn't find your home folder")?;
    Ok(folder.join("stasis"))
}
