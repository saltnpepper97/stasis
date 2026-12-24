//! Which devices and movements count as input.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use evdev::{AbsInfo, AbsoluteAxisCode, EventSummary, InputEvent, KeyCode};

const WINDOW: Duration = Duration::from_secs(120);

fn button(code: KeyCode) -> bool {
    matches!(code.0, 0x120..=0x13f | 0x220..=0x223 | 0x2c0..=0x2e7)
}

/// Only joystick and gamepad buttons identify a controller. Linux writes
/// native words with the highest one first.
pub(super) fn controller_capabilities(bitmap: &str) -> bool {
    let bits = usize::BITS as usize;
    let Some(word) = bitmap.split_whitespace().rev().nth(0x120 / bits) else {
        return false;
    };
    usize::from_str_radix(word, 16).is_ok_and(|keys| keys >> (0x120 % bits) != 0)
}

#[derive(Default)]
pub(super) struct Controls {
    buttons: HashMap<KeyCode, Instant>,
    axes: HashMap<AbsoluteAxisCode, Axis>,
}

impl Controls {
    pub(super) fn new(axes: impl Iterator<Item = (AbsoluteAxisCode, AbsInfo)>) -> Self {
        let axes = axes.filter_map(|(code, info)| Some((code, Axis::new(code, info)?)));
        Self {
            axes: axes.collect(),
            ..Self::default()
        }
    }

    pub(super) fn until(&self) -> Option<Instant> {
        let motion = self.axes.values().filter_map(|axis| axis.last_motion);
        motion
            .chain(self.buttons.values().copied())
            .max()
            .map(|at| at + WINDOW)
    }

    /// A button can already be down when plugged in. After an overrun,
    /// keep the original time of any button still down.
    pub(super) fn pressed(&mut self, keys: impl Iterator<Item = KeyCode>, now: Instant) -> bool {
        let mut changed = false;
        let mut down = HashMap::new();
        for key in keys.filter(|key| button(*key)) {
            let at = self.buttons.remove(&key).unwrap_or_else(|| {
                changed = true;
                now
            });
            down.insert(key, at);
        }
        changed |= !self.buttons.is_empty();
        self.buttons = down;
        changed
    }

    pub(super) fn update(&mut self, event: InputEvent, now: Instant) -> bool {
        match event.destructure() {
            EventSummary::Key(_, code, 0) if button(code) => self.buttons.remove(&code).is_some(),
            EventSummary::Key(_, code, 1) if button(code) && !self.buttons.contains_key(&code) => {
                self.buttons.insert(code, now);
                true
            }
            EventSummary::AbsoluteAxis(_, code, value) => self
                .axes
                .get_mut(&code)
                .is_some_and(|axis| axis.update(value, now)),
            _ => false,
        }
    }
}

struct Axis {
    reference: i64,
    threshold: i64,
    last_motion: Option<Instant>,
}

impl Axis {
    fn new(code: AbsoluteAxisCode, info: AbsInfo) -> Option<Self> {
        use AbsoluteAxisCode as A;
        if !matches!(
            code,
            A::ABS_X
                | A::ABS_Y
                | A::ABS_Z
                | A::ABS_RX
                | A::ABS_RY
                | A::ABS_RZ
                | A::ABS_WHEEL
                | A::ABS_GAS
                | A::ABS_BRAKE
                | A::ABS_THROTTLE
                | A::ABS_HAT0X
                | A::ABS_HAT0Y
                | A::ABS_HAT1X
                | A::ABS_HAT1Y
                | A::ABS_HAT2X
                | A::ABS_HAT2Y
                | A::ABS_HAT3X
                | A::ABS_HAT3Y
        ) {
            return None;
        }
        let span = i64::from(info.maximum()) - i64::from(info.minimum());
        (span > 0).then(|| Self {
            // No axis is sure to be at rest when plugged in.
            reference: info.value().into(),
            threshold: (span * 15 / 200)
                .max(info.flat().into())
                .max(info.fuzz().into()),
            last_motion: None,
        })
    }

    fn update(&mut self, value: i32, now: Instant) -> bool {
        let value = i64::from(value);
        if (value - self.reference).abs() <= self.threshold {
            // Keep the reference so slow movement adds up.
            return false;
        }
        self.reference = value;
        self.last_motion = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use evdev::{AbsoluteAxisEvent, KeyEvent};

    impl Axis {
        fn active(&self, now: Instant) -> bool {
            self.last_motion.is_some_and(|at| now < at + WINDOW)
        }
    }

    impl Controls {
        fn active(&self, now: Instant) -> bool {
            self.until().is_some_and(|until| now < until)
        }
    }

    #[test]
    fn reconnecting_finds_a_held_button_but_a_repeat_cannot_extend_it() {
        let mut controls = Controls::default();
        let now = Instant::now();
        let down = || [KeyCode::KEY_A, KeyCode::BTN_SOUTH].into_iter();
        assert!(controls.pressed(down(), now));
        assert!(controls.active(now));
        assert!(!controls.pressed(down(), now + WINDOW));
        assert!(!controls.active(now + WINDOW));
        assert!(controls.pressed(std::iter::empty(), now + WINDOW));
        assert_eq!(controls.until(), None);
    }

    #[test]
    fn axis_motion_accumulates_but_jitter_cannot_renew_the_window() {
        let now = Instant::now();
        let mut axis =
            Axis::new(AbsoluteAxisCode::ABS_Z, AbsInfo::new(128, 0, 255, 0, 15, 0)).unwrap();
        for value in [127, 129, 133, 138, 143, 147] {
            assert!(!axis.update(value, now));
            assert!(!axis.active(now));
        }
        assert!(axis.update(148, now));
        assert!(axis.active(now));
        let before_expiry = now + WINDOW - Duration::from_millis(250);
        for value in [148, 149, 147, 150, 148] {
            assert!(!axis.update(value, before_expiry));
        }
        assert!(axis.active(before_expiry));
        assert!(!axis.active(now + WINDOW));
        // Returning toward the starting position counts as motion too, without
        // treating that position as a guaranteed neutral for this controller.
        let after_expiry = now + WINDOW + Duration::from_millis(250);
        assert!(axis.update(128, after_expiry));
        assert!(axis.active(after_expiry));
    }

    #[test]
    fn reported_layout_and_other_axis_positions_are_quiet_until_motion() {
        let now = Instant::now();
        let mut controls = Controls::default();
        // Issue #107: Z/RZ are sticks, GAS/BRAKE are triggers. No layout
        // inference or device-specific mapping is needed for these positions.
        for (code, value) in [
            (AbsoluteAxisCode::ABS_X, 128),
            (AbsoluteAxisCode::ABS_Y, 127),
            (AbsoluteAxisCode::ABS_Z, 128),
            (AbsoluteAxisCode::ABS_RZ, 127),
            (AbsoluteAxisCode::ABS_GAS, 0),
            (AbsoluteAxisCode::ABS_BRAKE, 0),
        ] {
            controls.axes.insert(
                code,
                Axis::new(code, AbsInfo::new(value, 0, 255, 0, 15, 0)).unwrap(),
            );
            assert!(!controls.update(*AbsoluteAxisEvent::new(code, value), now));
        }
        assert!(!controls.active(now));
        assert!(!controls.active(now + WINDOW));

        for code in [AbsoluteAxisCode::ABS_RX, AbsoluteAxisCode::ABS_Z] {
            for (minimum, maximum) in [(0, 255), (-32768, 32767)] {
                for value in [minimum, (minimum + maximum) / 2, maximum] {
                    let axis =
                        Axis::new(code, AbsInfo::new(value, minimum, maximum, 0, 0, 0)).unwrap();
                    assert!(!axis.active(now));
                }
            }
        }
    }

    #[test]
    fn trigger_held_at_attachment_and_released_cannot_stay_active_forever() {
        let now = Instant::now();
        for (minimum, maximum) in [(0, 255), (-32768, 32767)] {
            let mut axis = Axis::new(
                AbsoluteAxisCode::ABS_Z,
                AbsInfo::new(maximum, minimum, maximum, 0, 0, 0),
            )
            .unwrap();
            assert!(!axis.active(now));
            assert!(!axis.update(maximum, now));
            assert!(axis.update(minimum, now));
            assert!(axis.active(now));
            assert!(!axis.update(minimum, now + WINDOW));
            assert!(!axis.active(now + WINDOW));
        }
    }

    #[test]
    fn driver_deadzone_and_sensors_are_respected() {
        let now = Instant::now();
        for (fuzz, flat) in [(0, 40), (40, 0)] {
            let mut axis = Axis::new(
                AbsoluteAxisCode::ABS_X,
                AbsInfo::new(0, -100, 100, fuzz, flat, 0),
            )
            .unwrap();
            assert!(!axis.update(40, now));
            assert!(axis.update(41, now));
        }
        assert!(
            Axis::new(
                AbsoluteAxisCode::ABS_MISC,
                AbsInfo::new(50, 0, 100, 0, 0, 0)
            )
            .is_none()
        );
        assert!(Axis::new(AbsoluteAxisCode::ABS_X, AbsInfo::new(0, 0, 0, 0, 0, 0)).is_none());
        let mut wide = Axis::new(
            AbsoluteAxisCode::ABS_X,
            AbsInfo::new(i32::MIN, i32::MIN, i32::MAX, 0, 0, 0),
        )
        .unwrap();
        assert!(wide.update(i32::MAX, now));
    }

    #[test]
    fn buttons_and_the_direction_pad_both_time_out() {
        let now = Instant::now();
        let expired = now + WINDOW;
        let mut controls = Controls::default();
        controls.axes.insert(
            AbsoluteAxisCode::ABS_HAT0X,
            Axis::new(AbsoluteAxisCode::ABS_HAT0X, AbsInfo::new(0, -1, 1, 0, 0, 0)).unwrap(),
        );
        assert!(!controls.active(now));
        assert!(!controls.update(*KeyEvent::new(KeyCode::KEY_A, 1), now));
        assert!(controls.update(*KeyEvent::new(KeyCode::BTN_SOUTH, 1), now));
        assert!(!controls.active(expired));
        assert!(!controls.update(*KeyEvent::new(KeyCode::BTN_SOUTH, 2), expired));
        assert!(controls.update(*KeyEvent::new(KeyCode::BTN_SOUTH, 0), expired));
        assert!(!controls.active(expired));
        assert!(controls.update(
            *AbsoluteAxisEvent::new(AbsoluteAxisCode::ABS_HAT0X, -1),
            now
        ));
        assert!(controls.active(now));
        assert!(!controls.active(expired));
        assert!(controls.update(
            *AbsoluteAxisEvent::new(AbsoluteAxisCode::ABS_HAT0X, 0),
            expired
        ));
        assert!(controls.active(expired));
        assert!(!controls.active(expired + WINDOW));
    }

    #[test]
    fn discovery_distinguishes_controller_buttons_from_other_devices() {
        let bitmap = |code: usize| {
            let word = code / usize::BITS as usize;
            let mut words = vec![0usize; word + 1];
            words[word] = 1 << (code % usize::BITS as usize);
            words
                .iter()
                .rev()
                .map(|word| format!("{word:x}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert!(controller_capabilities(&bitmap(
            KeyCode::BTN_SOUTH.0 as usize
        )));
        assert!(controller_capabilities(&bitmap(
            KeyCode::BTN_TRIGGER.0 as usize
        )));
        assert!(!controller_capabilities(&bitmap(
            KeyCode::BTN_LEFT.0 as usize
        )));
        assert!(!controller_capabilities(&bitmap(KeyCode::KEY_A.0 as usize)));
        assert!(!controller_capabilities("invalid"));
    }
}
