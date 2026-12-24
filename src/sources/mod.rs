//! Report what happens outside Stasis as events, and decide nothing.

pub mod apps;
pub mod bus;
pub(crate) mod gamepad;
mod hyprland;
pub mod idle;
pub mod inhibitors;
pub mod logind;
pub mod media;
pub(crate) mod screens;
pub mod upower;
mod wayland;
pub mod windows;
