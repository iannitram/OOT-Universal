// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Cross-platform Player-1 controller selection and duplicate physical/virtual gamepad
//! suppression (for example DS4Windows or Steam Input virtual XInput paired with a raw
//! DualShock/DualSense HID device).
//!
//! Adapted from `iannitram/universal-libs` (`pad_choice.rs`) at commit
//! `b9766eba18fad132cf24f34225b66f62abd141dc` (`MIT`). See
//! `crates/platform-support/licenses/universal-libs-MIT.txt`.

/// One open controller's sample: the host's non-zero identifier, its button bitmask
/// (bits 62 and 63 are reserved for triggers and ignored), and trigger axes `0..=32767`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pad {
    /// Non-zero host-assigned controller identifier.
    pub id: u32,
    /// Button bitmask excluding trigger bits 62 and 63.
    pub buttons: u64,
    /// Left analog trigger value (`0..=32767`).
    pub left_trigger: i32,
    /// Right analog trigger value (`0..=32767`).
    pub right_trigger: i32,
}

const TOGETHER_MS: u64 = 50;
const BUSY_MS: u64 = 2000;
const TRIGGER_DOWN: i32 = 12_000;
const TRIGGER_UP: i32 = 6_000;
const LEFT_TRIGGER: u64 = 1 << 62;
const RIGHT_TRIGGER: u64 = 1 << 63;
const TRIGGERS: u64 = LEFT_TRIGGER | RIGHT_TRIGGER;

#[derive(Clone, Copy, Default)]
struct Known {
    id: u32,
    down: u64,
    pressed: u64,
    changed: u64,
    any: bool,
    waits: bool,
    since: u64,
    together: i32,
}

/// Selects the active Player-1 controller across OS-enumerated pads while suppressing
/// silent receivers and duplicate virtual+physical copies of the same device.
#[derive(Default)]
pub struct PadChoice {
    known: Vec<Known>,
    used: u32,
}

impl PadChoice {
    /// Creates an empty [`PadChoice`] state machine with no known controllers.
    pub const fn new() -> Self {
        Self {
            known: Vec::new(),
            used: 0,
        }
    }

    /// Evaluates one sample of open controllers in host order at timestamp `now_ms` and
    /// returns the active Player-1 controller id (`0` when no controller is connected).
    pub fn choose(&mut self, pads: &[Pad], now_ms: u64) -> u32 {
        let mut known: Vec<Known> = Vec::with_capacity(pads.len());
        for p in pads {
            let old = self.known.iter().find(|k| k.id == p.id).copied();
            let mut k = old.unwrap_or_default();
            let mut down = p.buttons & !TRIGGERS;
            let left = if k.down & LEFT_TRIGGER != 0 {
                TRIGGER_UP
            } else {
                TRIGGER_DOWN
            };
            let right = if k.down & RIGHT_TRIGGER != 0 {
                TRIGGER_UP
            } else {
                TRIGGER_DOWN
            };
            if p.left_trigger > left {
                down |= LEFT_TRIGGER;
            }
            if p.right_trigger > right {
                down |= RIGHT_TRIGGER;
            }
            if old.is_none() {
                k.id = p.id;
            } else if down != k.down {
                k.changed = now_ms;
                let pressed = down & !k.down;
                if pressed != 0 {
                    k.pressed = now_ms;
                    k.any = true;
                }
                if pressed & !TRIGGERS != 0 && !k.waits {
                    k.waits = true;
                    k.since = now_ms;
                }
            }
            k.down = down;
            known.push(k);
        }
        self.known = known;

        let Some(used_index) = self.known.iter().position(|k| k.id == self.used) else {
            self.used = self.known.first().map(|k| k.id).unwrap_or(0);
            for k in &mut self.known {
                k.waits = false;
                k.together = 0;
            }
            return self.used;
        };
        self.known[used_index].waits = false;
        for i in 0..self.known.len() {
            if !self.known[i].waits {
                continue;
            }
            let used = self.known[used_index];
            let since = self.known[i].since;
            if used.any
                && used.pressed.wrapping_add(TOGETHER_MS) >= since
                && used.pressed <= since.wrapping_add(TOGETHER_MS)
            {
                self.known[i].waits = false;
                self.known[i].together = (self.known[i].together + 1).min(5);
                if i < used_index {
                    return self.use_next(used_index, i);
                }
            } else if now_ms.wrapping_sub(since) > TOGETHER_MS {
                self.known[i].waits = false;
                let busy =
                    (used.down & !TRIGGERS) != 0 && now_ms.wrapping_sub(used.changed) < BUSY_MS;
                if busy {
                    continue;
                }
                if self.known[i].together > 0 {
                    self.known[i].together -= 1;
                } else {
                    return self.use_next(used_index, i);
                }
            }
        }
        self.used
    }

    /// Switches the active controller slot from `used_index` to `next_index`.
    fn use_next(&mut self, used_index: usize, next_index: usize) -> u32 {
        self.known[used_index].together = self.known[next_index].together;
        self.known[next_index].together = 0;
        for k in &mut self.known {
            k.waits = false;
        }
        self.used = self.known[next_index].id;
        self.used
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u64 = 1;
    const B: u64 = 2;

    fn pad(id: u32) -> Pad {
        Pad {
            id,
            ..Pad::default()
        }
    }

    struct Host {
        choice: PadChoice,
        pads: Vec<Pad>,
        ms: u64,
        used: u32,
        changes: i32,
    }

    impl Host {
        fn new() -> Self {
            Self {
                choice: PadChoice::new(),
                pads: Vec::new(),
                ms: 1000,
                used: 0,
                changes: 0,
            }
        }

        fn pad(&mut self, id: u32) -> &mut Pad {
            self.pads
                .iter_mut()
                .find(|p| p.id == id)
                .expect("pad exists")
        }

        fn run(&mut self, time: u64) {
            let end = self.ms + time;
            while self.ms < end {
                let now = self.choice.choose(&self.pads, self.ms);
                if self.used != 0 && now != self.used {
                    self.changes += 1;
                }
                self.used = now;
                self.ms += 2;
            }
        }

        fn tap_with(&mut self, id: u32, button: u64, time: u64) {
            self.pad(id).buttons |= button;
            self.run(time);
            self.pad(id).buttons &= !button;
            self.run(200);
        }

        fn tap_both(&mut self, first: u32, second: u32, late: u64) {
            self.pad(first).buttons |= A;
            self.run(late);
            self.pad(second).buttons |= A;
            self.run(80);
            self.pad(first).buttons &= !A;
            self.run(late);
            self.pad(second).buttons &= !A;
            self.run(100);
        }
    }

    #[test]
    fn silent_first_yields_to_active_pad_and_single_pad_selects_immediately() {
        let mut h = Host::new();
        h.run(10);
        assert_eq!(h.used, 0);
        h.pads = vec![pad(1), pad(2)];
        h.run(100);
        assert_eq!(h.used, 1);
        h.pad(2).buttons = A;
        h.run(40);
        assert_eq!(h.used, 1);
        h.run(20);
        assert_eq!(h.used, 2);
        h.pad(2).buttons = 0;
        h.run(100);
        h.tap_with(1, B, 80);
        assert_eq!(h.used, 1);
    }

    #[test]
    fn duplicate_physical_and_virtual_copies_stay_locked_to_first_pad() {
        let mut h = Host::new();
        h.pads = vec![pad(1), pad(2)];
        h.run(100);
        for _ in 0..10 {
            h.tap_both(2, 1, 10);
        }
        assert_eq!(h.used, 1);
        assert_eq!(h.changes, 0);

        // Occasional unmapped button press on the copy is suppressed.
        h.tap_with(2, B, 80);
        assert_eq!(h.used, 1);
        assert_eq!(h.changes, 0);
    }

    #[test]
    fn trigger_bits_in_button_mask_are_ignored_and_busy_pad_is_protected() {
        let mut h = Host::new();
        h.pads = vec![pad(1), pad(2)];
        h.run(100);
        h.pad(1).buttons = B;
        h.run(500);
        h.tap_with(2, A, 80);
        assert_eq!(h.used, 1);

        // Setting only reserved bits 62/63 never fakes a button press.
        let mut t = Host::new();
        t.pads = vec![pad(1), pad(2)];
        t.run(100);
        t.pad(2).buttons = A;
        t.run(6);
        t.pad(1).buttons = TRIGGERS;
        t.run(100);
        assert_eq!(t.used, 2);
    }
}
