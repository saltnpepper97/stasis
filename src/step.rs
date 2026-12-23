//! The steps that run while nobody uses the computer.

use std::fmt;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepName {
    Lock,
    ScreenOff,
    Suspend,
    Custom(String),
}

impl fmt::Display for StepName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lock => f.write_str("lock"),
            Self::ScreenOff => f.write_str("screen-off"),
            Self::Suspend => f.write_str("suspend"),
            Self::Custom(name) => write!(f, "step \"{name}\""),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub name: StepName,
    /// How long after the last input the step runs.
    pub at: Duration,
}
