// These panic once nobody reads the output any more.
#![warn(clippy::print_stderr, clippy::print_stdout)]

#[macro_use]
mod log;

pub mod cli;
pub mod commands;
pub mod config;
pub mod daemon;
mod first;
mod game;
pub mod manager;
mod notify;
mod pattern;
pub mod protocol;
mod saved;
pub mod socket;
pub mod sources;
pub mod step;
mod text;
mod watches;
