//! The lock signal, where the compositor offers it.

use wayland_client;

mod __interfaces {
    wayland_scanner::generate_interfaces!("protocols/hyprland-lock-notify-v1.xml");
}
use __interfaces::*;
wayland_scanner::generate_client_code!("protocols/hyprland-lock-notify-v1.xml");
