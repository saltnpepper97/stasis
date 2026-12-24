//! Reads `stasis.kugi`.

use std::path::PathBuf;
use std::time::Duration;

use kugi::{Code, Data, Item, Label, Span, Style};
use serde::{Deserialize, Deserializer, de::Error};

use crate::step::StepName;
use crate::text::show_steps;

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    /// In file order.
    pub steps: Vec<StepConfig>,
    pub sleep: Sleep,
    /// Problems that didn't stop the config from loading.
    pub warnings: Vec<String>,
}

impl Config {
    /// The steps that run by themselves in one line, in that order.
    pub fn order(&self) -> String {
        let mut steps: Vec<_> = self.steps.iter().filter(|step| step.enabled).collect();
        steps.sort_by_key(|step| step.at);
        show_steps(steps.iter().map(|step| (step.name.as_str(), step.at)))
    }
}

/// What to do around any sleep, whoever started it.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields, default)]
pub struct Sleep {
    pub lock_first: bool,
    pub before: Option<String>,
    pub after: Option<String>,
}

impl Default for Sleep {
    fn default() -> Self {
        Self {
            lock_first: true,
            before: None,
            after: None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct StepConfig {
    pub name: StepName,
    pub at: Duration,
    /// Only `suspend` can go without, and then logind suspends the computer.
    pub run: Option<String>,
    pub resume: Option<String>,
    /// Whether it runs by itself.
    pub enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct File {
    lock: Option<Block>,
    screen_off: Option<Block>,
    suspend: Option<Block<Option<String>>>,
    #[serde(default)]
    step: Vec<(String, Block)>,
    #[serde(default)]
    sleep: Sleep,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Block<R = String> {
    #[serde(deserialize_with = "some_time")]
    at: Duration,
    run: R,
    resume: Option<String>,
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

impl<R: Into<Option<String>>> Block<R> {
    fn named(self, name: StepName) -> StepConfig {
        StepConfig {
            name,
            at: self.at,
            run: self.run.into(),
            resume: self.resume,
            enabled: self.enabled,
        }
    }
}

/// Names that a custom step can't have. Stasis wouldn't treat it as the real
/// lock, for one.
const RESERVED: [StepName; 3] = [StepName::Lock, StepName::ScreenOff, StepName::Suspend];

fn reserved(name: &str, place: Span) -> kugi::Error {
    let message = format!("the name \"{name}\" is reserved for the built-in step");
    kugi::Error::new(Code::BadValue, message, Label::new(place)).with_hint(format!(
        "write {name} {{ … }} without step, or change the name"
    ))
}

/// Reads a time that has to be more than zero.
fn some_time<'de, D: Deserializer<'de>>(value: D) -> Result<Duration, D::Error> {
    let time = Duration::deserialize(value)?;
    if time.is_zero() {
        return Err(D::Error::custom("the time must be more than zero"));
    }
    Ok(time)
}

pub fn load(path: &str) -> Result<Config, kugi::LoadError> {
    let loaded = kugi::load_file(path)?;
    let mut file: File = loaded.deserialize()?;
    // Steps at the same time run in file order. Kugi keeps named steps
    // together, so the order comes from where each one was written.
    let mut steps = Vec::new();
    let mut files = Vec::new();
    let mut add = |item: &Item, step: StepConfig| {
        let from = item.origin.file;
        let file = files.iter().position(|f| *f == from).unwrap_or_else(|| {
            files.push(from);
            files.len() - 1
        });
        steps.push(((file, item.origin.start), step));
    };
    for (key, item) in loaded.config.settings.iter() {
        let built_in = match key {
            "lock" => file.lock.take().map(|b| b.named(StepName::Lock)),
            "screen-off" => file.screen_off.take().map(|b| b.named(StepName::ScreenOff)),
            "suspend" => file.suspend.take().map(|b| b.named(StepName::Suspend)),
            _ => None,
        };
        if let Some(step) = built_in {
            add(item, step);
        }
        if let ("step", Data::Labeled(items)) = (key, &item.data) {
            // Both lists hold the same steps in the same order.
            for ((_, item), (name, block)) in items.iter().zip(file.step.drain(..)) {
                if RESERVED.iter().any(|step| step.as_str() == name) {
                    return Err(kugi::LoadError {
                        error: reserved(&name, item.origin),
                        sources: loaded.sources.clone(),
                    });
                }
                add(item, block.named(StepName::Custom(name)));
            }
        }
    }
    steps.sort_by_key(|(place, _)| *place);
    Ok(Config {
        steps: steps.into_iter().map(|(_, step)| step).collect(),
        sleep: file.sleep,
        warnings: loaded
            .warnings
            .iter()
            .map(|warning| {
                let report = warning.report(&loaded.sources, Style::Plain);
                report.trim_end().to_owned()
            })
            .collect(),
    })
}

/// The config that Stasis uses, if there is one.
pub fn find() -> Result<String, String> {
    let path = path()?;
    // Any other problem, such as a folder that can't be read, shows on loading.
    if matches!(path.try_exists(), Ok(false)) {
        return Err(format!(
            "there is no config at {}. Copy examples/stasis.kugi there to start",
            path.display()
        ));
    }
    let path = path.into_os_string().into_string();
    path.map_err(|_| "the config path isn't valid UTF-8".into())
}

/// Where the config lives.
fn path() -> Result<PathBuf, &'static str> {
    let folder = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".config")))
        .ok_or("couldn't find your home folder")?;
    Ok(folder.join("stasis/stasis.kugi"))
}
