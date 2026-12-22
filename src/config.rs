//! Reads `stasis.kugi`.

use std::time::Duration;

use serde::Deserialize;

use crate::clock::StepName;

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    pub steps: Vec<StepConfig>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct StepConfig {
    pub name: StepName,
    pub at: Duration,
    pub run: String,
    pub resume: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct File {
    lock: Option<Block>,
    screen_off: Option<Block>,
    suspend: Option<Block>,
    #[serde(default)]
    step: Vec<(String, Block)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Block {
    at: Duration,
    run: String,
    resume: Option<String>,
}

impl Block {
    fn named(self, name: StepName) -> StepConfig {
        StepConfig {
            name,
            at: self.at,
            run: self.run,
            resume: self.resume,
        }
    }
}

pub fn load(path: &str) -> Result<Config, kugi::LoadError> {
    let loaded = kugi::load_file(path)?;
    let mut file: File = loaded.deserialize()?;
    let mut steps = Vec::new();
    // Steps at the same time run in file order, so follow the file here.
    for (key, _) in loaded.config.settings.iter() {
        match key {
            "lock" => steps.extend(file.lock.take().map(|b| b.named(StepName::Lock))),
            "screen-off" => {
                steps.extend(file.screen_off.take().map(|b| b.named(StepName::ScreenOff)));
            }
            "suspend" => steps.extend(file.suspend.take().map(|b| b.named(StepName::Suspend))),
            "step" => steps.extend(
                file.step
                    .drain(..)
                    .map(|(name, b)| b.named(StepName::Custom(name))),
            ),
            _ => {}
        }
    }
    Ok(Config { steps })
}
