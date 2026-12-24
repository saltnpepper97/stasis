//! The steps that run while nobody uses the computer.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepName {
    Lock,
    ScreenOff,
    Suspend,
    Custom(String),
}

impl StepName {
    /// The name alone, as other programs see it.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Lock => "lock",
            Self::ScreenOff => "screen-off",
            Self::Suspend => "suspend",
            Self::Custom(name) => name,
        }
    }
}

impl fmt::Display for StepName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Custom(name) => write!(f, "step \"{name}\""),
            built_in => f.write_str(built_in.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub name: StepName,
    /// How long after the last input the step runs.
    pub at: Duration,
    /// Whether it runs by itself. If not, it can still be asked for, and the
    /// screen still locks before sleep.
    pub enabled: bool,
    /// How long before it to warn the user, if at all.
    pub warn: Option<Duration>,
}
