// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted from MagicBeanDev/Longshot commit 7fb87115b2963d8733b975080c78a45c937ae0f1
// (PR #4205, `deck_haptics.rs`, author `HumanBean`).
// Struct layout notice: `ID_TRIGGER_HAPTIC_CMD` / `MsgTriggerHaptic` from SDL
// `steam/controller_structs.h` (`zlib` license, Copyright (c) 2020 Valve Corporation;
// retained in `crates/platform-support/licenses/valve-steamcontroller-Zlib.txt`).

//! Steam Deck trackpad dual-actuator haptic tone report encoder (`0xEA`) and
//! dual-pad auto-silence state machine.
//!
//! Pure-Rust module with zero external crates and zero unsafe code. Reports are
//! 64-byte unnumbered HID feature reports: `0xEA`, length `8`, pad (`0` left,
//! `1` right), command (`3`: tone), intensity (`0`: user's), gain (`i8` dB,
//! strictly clamped `<= 0`; `-128` / `0x80` silence), frequency (`u16` Hz,
//! clamped `100.0..=1000.0`), and duration (`u16` ms).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Steam Deck USB vendor ID.
pub const STEAM_DECK_VID: u16 = 0x28de;
/// Steam Deck USB product ID.
pub const STEAM_DECK_PID: u16 = 0x1205;
/// Length in bytes of an unnumbered Steam Deck HID feature report.
pub const FEATURE_BYTES: usize = 64;
/// Maximum HID input report size read while probing for a Deck state stream.
pub const REPORT_MAX: usize = 64;
/// Byte length of a Steam Deck input state report (version 1, type 9).
pub const DECK_REPORT_BYTES: usize = 64;

/// `ID_TRIGGER_HAPTIC_CMD`.
const HAPTIC_CMD: u8 = 0xEA;
/// Payload length: pad, command, intensity, gain, frequency (2), duration (2).
const HAPTIC_LEN: u8 = 8;
/// `HAPTIC_TYPE_TONE`.
const TONE: u8 = 3;
/// How long a tone plays unless sent again (ms).
pub const TONE_MS: u16 = 150;
/// How often an active tone is re-sent (ms).
pub const RESEND_MS: u64 = 60;
/// How long the game's last vibration values stay valid (ms).
pub const STALE_MS: u64 = 200;
/// Worst-case silence bound after the game stops sending updates (ms).
pub const MAX_AUTO_SILENCE_MS: u64 = STALE_MS + TONE_MS as u64;
/// Quietest gain played (dB); quieter values map to silence.
pub const GAIN_MIN_DB: i8 = -30;
/// Lowest tone frequency (Hz).
pub const FREQ_MIN: f32 = 100.0;
/// Highest tone frequency (Hz).
pub const FREQ_MAX: f32 = 1000.0;
/// Default low-band frequency (Hz) when omitted or invalid.
const FREQ_LOW: f32 = 160.0;
/// Default high-band frequency (Hz) when omitted or invalid.
const FREQ_HIGH: f32 = 320.0;
/// Maximum allowed strength percentage.
pub const PERCENT_MAX: u32 = 200;
/// Maximum probe reads per candidate HID node.
const PROBE_READS: u32 = 40;
/// Minimum interval between HID node scans after a miss or refusal (ms).
const RESCAN_COOLDOWN_MS: u64 = 2000;

/// Returns `true` when `(vendor, product)` identifies the built-in Steam Deck controller.
#[must_use]
pub fn is_steam_deck_usb(vendor: u16, product: u16) -> bool {
    vendor == STEAM_DECK_VID && product == STEAM_DECK_PID
}

/// Returns `true` when `pkt` looks like a Steam Deck input state report (v1, type 9).
#[must_use]
pub fn is_deck_state_report(pkt: &[u8]) -> bool {
    pkt.len() >= DECK_REPORT_BYTES
        && pkt.first() == Some(&1)
        && pkt.get(2) == Some(&9)
        && pkt.get(3).is_some_and(|&len| usize::from(len) >= 4)
}

/// Metadata describing an enumerated HID node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// Platform device node identifier (e.g. `hidraw` path).
    pub path: String,
    /// USB vendor ID.
    pub vendor: u16,
    /// USB product ID.
    pub product: u16,
    /// Optional unique hardware identifier.
    pub uniq: String,
}

/// Result of a non-blocking HID input report read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read {
    /// Read `n` bytes into the caller's buffer.
    Got(usize),
    /// No report available yet.
    Empty,
    /// Device disconnected or unrecoverable read error.
    Gone,
}

/// Minimal HID transport trait used by [`Writer`] and [`Background`].
pub trait Hid {
    /// Opened device handle type.
    type Dev;

    /// Lists currently attached HID nodes.
    fn nodes(&self) -> Vec<Node>;
    /// Opens `path`, requesting write access for feature reports when `writable` is `true`.
    fn open(&self, path: &str, writable: bool) -> Option<Self::Dev>;
    /// Attempts to read one input report into `buf`.
    fn read(&self, dev: &mut Self::Dev, buf: &mut [u8]) -> Read;
    /// Sends an unnumbered feature report buffer.
    fn set_feature(&self, dev: &mut Self::Dev, buf: &[u8]) -> bool;
    /// Reads a feature report into `buf`, returning its byte count on success.
    fn get_feature(&self, dev: &mut Self::Dev, buf: &mut [u8]) -> Option<usize>;
    /// Closes an opened device handle.
    fn close(&self, dev: Self::Dev);
}

/// One trackpad actuator's tone: gain in dB (strictly `<= 0`) and frequency in Hz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tone {
    /// dB in `[GAIN_MIN_DB, 0]`.
    pub gain_db: i8,
    /// Hz in `[FREQ_MIN, FREQ_MAX]`.
    pub freq: u16,
}

/// Game vibration target: left/right `[amp_low, freq_low, amp_high, freq_high]`
/// plus overall strength percentage (`0..=PERCENT_MAX`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Target {
    /// Left (`[0]`) and right (`[1]`) vibration bands.
    pub sides: [[f32; 4]; 2],
    /// Strength percentage (`100` is native game strength, capped at [`PERCENT_MAX`]).
    pub percent: u32,
}

impl Target {
    /// Parses 32 little-endian bytes (eight `f32` values) and clamps `percent`.
    /// Returns `None` if `data.len() != 32`.
    #[must_use]
    pub fn parse(data: &[u8], percent: u32) -> Option<Self> {
        if data.len() != 32 {
            return None;
        }
        let mut sides = [[0f32; 4]; 2];
        for (k, &bytes) in data.as_chunks::<4>().0.iter().enumerate() {
            sides[k / 4][k % 4] = f32::from_le_bytes(bytes);
        }
        Some(Self {
            sides,
            percent: percent.min(PERCENT_MAX),
        })
    }
}

/// Perceptual amplitude lift matching Longshot's `hd_rumble_felt_amp`.
fn felt(a: f32) -> f32 {
    if a.is_nan() || a < 0.0039 {
        return 0.0;
    }
    let a = a.min(1.0);
    ((a + a.powf(0.35)) * 0.5).min(1.0)
}

/// Clamps a band frequency to `[FREQ_MIN, FREQ_MAX]`, falling back to `otherwise`.
fn clamp_freq(hz: f32, otherwise: f32) -> u16 {
    let hz = if hz.is_finite() && hz > 0.0 {
        hz
    } else {
        otherwise
    };
    hz.clamp(FREQ_MIN, FREQ_MAX).round() as u16
}

/// Converts one side's vibration bands and strength percent to a [`Tone`],
/// returning `None` for silence.
#[must_use]
pub fn tone(v: [f32; 4], percent: u32) -> Option<Tone> {
    let scale = percent.min(PERCENT_MAX) as f32 / 100.0;
    let low = felt(v[0]) * scale;
    let high = felt(v[2]) * scale;
    let level = low.hypot(high).min(1.0);
    if level.is_nan() || level <= 0.0 {
        return None;
    }
    let db = (20.0 * level.log10()).round();
    if db < f32::from(GAIN_MIN_DB) {
        return None;
    }
    let freq = if high > low {
        clamp_freq(v[3], FREQ_HIGH)
    } else {
        clamp_freq(v[1], FREQ_LOW)
    };
    Some(Tone {
        gain_db: db.min(0.0) as i8,
        freq,
    })
}

/// Encodes the 64-byte unnumbered `0xEA` HID feature report for one pad
/// (`0` left, `1` right). Gain is strictly clamped `<= 0 dB` (`0x80` = silence).
#[must_use]
pub fn report(pad: u8, tone: Option<Tone>) -> [u8; FEATURE_BYTES] {
    let mut b = [0u8; FEATURE_BYTES];
    b[1] = HAPTIC_CMD;
    b[2] = HAPTIC_LEN;
    b[3] = pad;
    b[4] = TONE;
    match tone {
        Some(t) => {
            b[6] = t.gain_db.min(0) as u8;
            b[7..9].copy_from_slice(&t.freq.to_le_bytes());
            b[9..11].copy_from_slice(&TONE_MS.to_le_bytes());
        }
        None => {
            b[6] = 0x80;
            b[10] = 0x80;
        }
    }
    b
}

/// Dual-pad haptic report writer and auto-silence state machine.
pub struct Writer<H: Hid> {
    hid: H,
    dev: Option<H::Dev>,
    looked_ms: Option<u64>,
    sent: [Option<(Option<Tone>, u64)>; 2],
    target: Option<(Target, u64)>,
}

impl<H: Hid> Writer<H> {
    /// Creates a new writer holding no open HID node.
    #[must_use]
    pub fn new(hid: H) -> Self {
        Self {
            hid,
            dev: None,
            looked_ms: None,
            sent: [None; 2],
            target: None,
        }
    }

    /// Returns `true` while a confirmed Steam Deck node is open.
    #[must_use]
    pub fn found(&self) -> bool {
        self.dev.is_some()
    }

    /// Stores the game's latest vibration target arriving at `now_ms`.
    pub fn set(&mut self, target: Target, now_ms: u64) {
        self.target = Some((target, now_ms));
    }

    fn find(&mut self, now_ms: u64, wait: &mut dyn FnMut()) {
        if self.dev.is_some()
            || self
                .looked_ms
                .is_some_and(|t| now_ms.saturating_sub(t) < RESCAN_COOLDOWN_MS)
        {
            return;
        }
        self.looked_ms = Some(now_ms);
        for n in self.hid.nodes() {
            if !is_steam_deck_usb(n.vendor, n.product) {
                continue;
            }
            let Some(mut dev) = self.hid.open(&n.path, true) else {
                continue;
            };
            let mut pkt = [0u8; REPORT_MAX];
            let mut streams = false;
            for _ in 0..PROBE_READS {
                match self.hid.read(&mut dev, &mut pkt) {
                    Read::Got(k)
                        if k > 0
                            && pkt
                                .get(..k.min(REPORT_MAX))
                                .is_some_and(is_deck_state_report) =>
                    {
                        streams = true;
                        break;
                    }
                    Read::Gone => break,
                    _ => wait(),
                }
            }
            if streams && (0..2u8).all(|pad| self.hid.set_feature(&mut dev, &report(pad, None))) {
                self.dev = Some(dev);
                self.sent = [Some((None, now_ms)); 2];
                return;
            }
            self.hid.close(dev);
        }
    }

    /// Advances the writer one step, reading `clock` after any node probe so
    /// values that aged during discovery are not played.
    ///
    /// Returns `true` if at least one pad currently has an active tone.
    pub fn step(&mut self, clock: &mut dyn FnMut() -> u64, wait: &mut dyn FnMut()) -> bool {
        if self.dev.is_none() {
            if self.target.is_some() {
                self.find(clock(), wait);
            }
            if self.dev.is_none() {
                return false;
            }
        }
        let now_ms = clock();
        let fresh = self
            .target
            .filter(|(_, at)| now_ms.saturating_sub(*at) <= STALE_MS);
        let mut playing = false;
        for pad in 0..2u8 {
            let idx = usize::from(pad);
            let want = fresh.and_then(|(t, _)| tone(t.sides[idx], t.percent));
            let due = match self.sent[idx] {
                None => want.is_some(),
                Some((sent, at)) => {
                    sent != want || (want.is_some() && now_ms.saturating_sub(at) >= RESEND_MS)
                }
            };
            if due {
                let ok = self
                    .dev
                    .as_mut()
                    .is_some_and(|d| self.hid.set_feature(d, &report(pad, want)));
                if !ok {
                    self.drop_dev();
                    return false;
                }
                self.sent[idx] = Some((want, now_ms));
            }
            playing |= want.is_some();
        }
        playing
    }

    /// Silences both pads if a tone was last sent. If either stop report is
    /// refused, releases the node so the next scan re-confirms it.
    pub fn silence(&mut self) {
        self.target = None;
        let mut refused = false;
        if let Some(d) = self.dev.as_mut() {
            for pad in 0..2u8 {
                let idx = usize::from(pad);
                if self.sent[idx].is_some_and(|(t, _)| t.is_some())
                    && !self.hid.set_feature(d, &report(pad, None))
                {
                    refused = true;
                }
                self.sent[idx] = Some((None, 0));
            }
        }
        if refused {
            self.drop_dev();
        }
    }

    fn drop_dev(&mut self) {
        if let Some(d) = self.dev.take() {
            self.hid.close(d);
        }
        self.sent = [None; 2];
    }
}

impl<H: Hid> Drop for Writer<H> {
    fn drop(&mut self) {
        self.silence();
        self.drop_dev();
    }
}

struct Shared {
    target: Option<(Target, Instant)>,
    news: bool,
    found: bool,
    hush_asked: u64,
    hush_done: u64,
    quit: bool,
}

type Pair = (Mutex<Shared>, Condvar);

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs a [`Writer`] on a dedicated background thread started on first use.
pub struct Background<H: Hid + Send + 'static>
where
    H::Dev: Send,
{
    shared: Arc<Pair>,
    hid: Mutex<Option<H>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl<H: Hid + Send + 'static> Background<H>
where
    H::Dev: Send,
{
    /// Creates a background runner over `hid` without spawning its thread yet.
    #[must_use]
    pub fn new(hid: H) -> Self {
        let shared = Shared {
            target: None,
            news: false,
            found: false,
            hush_asked: 0,
            hush_done: 0,
            quit: false,
        };
        Self {
            shared: Arc::new((Mutex::new(shared), Condvar::new())),
            hid: Mutex::new(Some(hid)),
            thread: Mutex::new(None),
        }
    }

    /// Stores `target` for the background thread and returns whether a Deck node
    /// has already been confirmed.
    pub fn set(&self, target: Target) -> bool {
        let found = {
            let mut s = guard(&self.shared.0);
            s.target = Some((target, Instant::now()));
            s.news = true;
            self.shared.1.notify_all();
            s.found
        };
        self.start();
        found
    }

    /// Requests silence on both pads and waits up to `wait` for completion.
    pub fn hush(&self, wait: Duration) {
        if guard(&self.thread).is_none() {
            return;
        }
        let deadline = Instant::now() + wait;
        let mut s = guard(&self.shared.0);
        s.target = None;
        s.news = false;
        s.hush_asked = s.hush_asked.saturating_add(1);
        let asked = s.hush_asked;
        self.shared.1.notify_all();
        while s.hush_done < asked && !s.quit {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            s = self
                .shared
                .1
                .wait_timeout(s, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn start(&self) {
        let Some(hid) = guard(&self.hid).take() else {
            return;
        };
        let shared = Arc::clone(&self.shared);
        if let Ok(handle) = thread::Builder::new()
            .name("pads-deck-haptics".into())
            .spawn(move || Self::run(Writer::new(hid), &shared))
        {
            *guard(&self.thread) = Some(handle);
        }
    }

    fn run(mut w: Writer<H>, shared: &Pair) {
        let began = Instant::now();
        let mut now_ms = || u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
        let (lock, cv) = shared;
        let mut s = guard(lock);
        loop {
            if s.quit {
                drop(s);
                w.silence();
                return;
            }
            let hush = (s.hush_done < s.hush_asked).then_some(s.hush_asked);
            let news = std::mem::take(&mut s.news).then_some(s.target).flatten();
            drop(s);
            if hush.is_some() {
                w.silence();
            }
            if let Some((t, at)) = news {
                let at = u64::try_from(at.saturating_duration_since(began).as_millis())
                    .unwrap_or(u64::MAX);
                w.set(t, at);
            }
            let playing = w.step(&mut now_ms, &mut || thread::sleep(Duration::from_millis(5)));
            s = guard(lock);
            s.found = w.found();
            if let Some(asked) = hush {
                s.hush_done = s.hush_done.max(asked);
                cv.notify_all();
            }
            if s.quit || s.news || s.hush_done < s.hush_asked {
                continue;
            }
            s = if playing {
                cv.wait_timeout(s, Duration::from_millis(20))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            } else {
                cv.wait(s).unwrap_or_else(PoisonError::into_inner)
            };
        }
    }
}

impl<H: Hid + Send + 'static> Drop for Background<H>
where
    H::Dev: Send,
{
    fn drop(&mut self) {
        guard(&self.shared.0).quit = true;
        self.shared.1.notify_all();
        if let Some(t) = guard(&self.thread).take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn state() -> Vec<u8> {
        let mut p = vec![0u8; DECK_REPORT_BYTES];
        p[0] = 1;
        p[2] = 9;
        p[3] = DECK_REPORT_BYTES as u8;
        p
    }

    #[derive(Default)]
    struct Log {
        opened: Vec<String>,
        closed: usize,
        sent: Vec<Vec<u8>>,
        refuse: bool,
    }

    #[derive(Clone, Default)]
    struct Fake {
        log: Rc<RefCell<Log>>,
        none: bool,
    }

    impl Hid for Fake {
        type Dev = String;

        fn nodes(&self) -> Vec<Node> {
            if self.none {
                return vec![];
            }
            let node = |path: &str, vendor, product| Node {
                path: path.into(),
                vendor,
                product,
                uniq: String::new(),
            };
            vec![
                node("hid-xbox", 0x045e, 0x0b12),
                node("hid-deck-mouse", STEAM_DECK_VID, STEAM_DECK_PID),
                node("hid-deck-ctrl", STEAM_DECK_VID, STEAM_DECK_PID),
                node("hid-deck-kbd", STEAM_DECK_VID, STEAM_DECK_PID),
            ]
        }

        fn open(&self, path: &str, writable: bool) -> Option<String> {
            assert!(writable);
            self.log.borrow_mut().opened.push(path.into());
            Some(path.into())
        }

        fn read(&self, dev: &mut String, buf: &mut [u8]) -> Read {
            if dev == "hid-deck-ctrl" {
                let p = state();
                buf[..p.len()].copy_from_slice(&p);
                Read::Got(p.len())
            } else {
                Read::Empty
            }
        }

        fn set_feature(&self, dev: &mut String, buf: &[u8]) -> bool {
            assert_eq!(dev, "hid-deck-ctrl");
            let mut l = self.log.borrow_mut();
            l.sent.push(buf.to_vec());
            !l.refuse
        }

        fn get_feature(&self, _: &mut String, _: &mut [u8]) -> Option<usize> {
            None
        }

        fn close(&self, _: String) {
            self.log.borrow_mut().closed += 1;
        }
    }

    fn target(v: [f32; 4], percent: u32) -> Target {
        Target {
            sides: [v, v],
            percent,
        }
    }

    fn decode(r: &[u8]) -> (u8, u8, u16, u16) {
        assert_eq!(
            (r.len(), r[0], r[1], r[2], r[4], r[5]),
            (FEATURE_BYTES, 0, 0xEA, 8, 3, 0)
        );
        (
            r[3],
            r[6],
            u16::from_le_bytes([r[7], r[8]]),
            u16::from_le_bytes([r[9], r[10]]),
        )
    }

    fn at(ms: u64) -> impl FnMut() -> u64 {
        move || ms
    }

    #[test]
    fn steam_deck_ids_and_silence_bound() {
        assert!(is_steam_deck_usb(0x28de, 0x1205));
        assert!(!is_steam_deck_usb(0x045e, 0x0b12));
        const {
            assert!(MAX_AUTO_SILENCE_MS <= 350);
        }
    }

    #[test]
    fn game_bands_convert_to_clamped_tones() {
        assert_eq!(tone([0.0, 160.0, 0.0, 320.0], 100), None);
        assert_eq!(tone([0.002, 160.0, 0.001, 320.0], 100), None);
        assert_eq!(
            tone([0.06, 55.0, 0.0, 320.0], 100),
            Some(Tone {
                gain_db: -13,
                freq: 100
            })
        );
        let t = tone([0.02, 130.0, 0.1, 280.0], 100).unwrap();
        assert_eq!(t.freq, 280);
        let high = tone([0.0, 130.0, 0.1, 280.0], 100).unwrap();
        assert!(t.gain_db > high.gain_db && t.gain_db < 0);

        assert_eq!(tone([1.0, 160.0, 1.0, 320.0], 200).unwrap().gain_db, 0);
        assert_eq!(tone([2.0, 160.0, 0.0, 320.0], 100).unwrap().gain_db, 0);
        let full = tone([0.2, 160.0, 0.0, 320.0], 100).unwrap().gain_db;
        assert_eq!(
            tone([0.2, 160.0, 0.0, 320.0], 50).unwrap().gain_db,
            full - 6
        );
        assert_eq!(tone([0.2, 160.0, 0.0, 320.0], 0), None);
        assert_eq!(tone([0.3, 0.0, 0.0, 0.0], 100).unwrap().freq, 160);
        assert_eq!(tone([0.0, 0.0, 0.3, f32::NAN], 100).unwrap().freq, 320);
        assert_eq!(tone([0.3, 5000.0, 0.0, 0.0], 100).unwrap().freq, 1000);
        assert_eq!(tone([f32::NAN, 160.0, f32::NAN, 320.0], 100), None);
        assert_eq!(
            tone([f32::INFINITY, 160.0, 0.0, 320.0], 100)
                .unwrap()
                .gain_db,
            0
        );
    }

    #[test]
    fn report_bytes_clamp_gain_and_encode_silence() {
        let r = report(
            1,
            Some(Tone {
                gain_db: -12,
                freq: 300,
            }),
        );
        assert_eq!(decode(&r), (1, (-12i8) as u8, 300, TONE_MS));
        assert!(r[11..].iter().all(|&b| b == 0));
        let s = report(0, None);
        assert_eq!((s[3], s[6], s[10]), (0, 0x80, 0x80));
        assert_eq!(
            report(
                0,
                Some(Tone {
                    gain_db: 5,
                    freq: 160
                })
            )[6],
            0
        );
    }

    #[test]
    fn target_parse_handles_valid_and_invalid_lengths() {
        let mut b = Vec::new();
        for v in [0.5f32, 160.0, 0.25, 320.0, 0.0, 41.0, 1.0, 1253.0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        let t = Target::parse(&b, 150).unwrap();
        assert_eq!(
            t.sides,
            [[0.5, 160.0, 0.25, 320.0], [0.0, 41.0, 1.0, 1253.0]]
        );
        assert_eq!(t.percent, 150);
        assert_eq!(Target::parse(&b, 900).unwrap().percent, PERCENT_MAX);
        assert!(Target::parse(&b[..28], 100).is_none());
        assert!(Target::parse(&[0; 36], 100).is_none());
    }

    #[test]
    fn writer_discovers_resends_updates_and_auto_silences() {
        let fake = Fake::default();
        let log = Rc::clone(&fake.log);
        let mut w = Writer::new(fake);
        let mut wait = || {};
        assert!(!w.step(&mut at(0), &mut wait) && log.borrow().opened.is_empty());

        w.set(target([0.3, 160.0, 0.0, 320.0], 100), 0);
        assert!(w.step(&mut at(0), &mut wait));
        assert!(w.found());
        assert_eq!(log.borrow().opened, ["hid-deck-mouse", "hid-deck-ctrl"]);
        assert_eq!(log.borrow().closed, 1);

        let sent = |l: &Rc<RefCell<Log>>| {
            l.borrow()
                .sent
                .iter()
                .map(|r| decode(r))
                .collect::<Vec<_>>()
        };
        let g = tone([0.3, 160.0, 0.0, 320.0], 100).unwrap().gain_db as u8;
        assert_eq!(
            sent(&log),
            [
                (0, 0x80, 0, 0x8000),
                (1, 0x80, 0, 0x8000),
                (0, g, 160, TONE_MS),
                (1, g, 160, TONE_MS),
            ]
        );

        log.borrow_mut().sent.clear();
        w.set(target([0.3, 160.0, 0.0, 320.0], 100), 30);
        assert!(w.step(&mut at(30), &mut wait));
        assert!(log.borrow().sent.is_empty());

        w.set(target([0.3, 160.0, 0.0, 320.0], 100), RESEND_MS);
        w.step(&mut at(RESEND_MS), &mut wait);
        assert_eq!(log.borrow().sent.len(), 2);

        w.set(
            Target {
                sides: [[0.3, 160.0, 0.0, 320.0], [0.0, 160.0, 0.6, 250.0]],
                percent: 100,
            },
            70,
        );
        w.step(&mut at(70), &mut wait);
        let s = sent(&log);
        assert_eq!(s.len(), 3);
        assert_eq!((s[2].0, s[2].2), (1, 250));

        log.borrow_mut().sent.clear();
        assert!(!w.step(&mut at(70 + STALE_MS + 1), &mut wait));
        assert_eq!(sent(&log), [(0, 0x80, 0, 0x8000), (1, 0x80, 0, 0x8000)]);
        assert!(!w.step(&mut at(1000), &mut wait));
        assert_eq!(log.borrow().sent.len(), 2);
    }

    #[test]
    fn refused_node_and_aged_values_and_stop_handling() {
        let fake = Fake::default();
        let log = Rc::clone(&fake.log);
        log.borrow_mut().refuse = true;
        let mut w = Writer::new(fake);
        w.set(target([0.5, 160.0, 0.0, 320.0], 100), 0);
        assert!(!w.step(&mut at(0), &mut || {}) && !w.found());
        assert_eq!(log.borrow().closed, log.borrow().opened.len());

        // Aged during probe: only confirmation silence is sent.
        let fake = Fake::default();
        let log = Rc::clone(&fake.log);
        let mut w = Writer::new(fake);
        w.set(target([0.5, 160.0, 0.0, 320.0], 100), 0);
        let mut reads = [0, STALE_MS + 1].into_iter();
        assert!(!w.step(&mut || reads.next().unwrap_or(1000), &mut || {}));
        assert!(w.found());
        assert!(log.borrow().sent.iter().all(|r| r[6] == 0x80));

        // Refused stop drops the node.
        log.borrow_mut().sent.clear();
        w.set(target([0.5, 160.0, 0.0, 320.0], 100), 1000);
        assert!(w.step(&mut at(1000), &mut || {}) && w.found());
        log.borrow_mut().sent.clear();
        log.borrow_mut().refuse = true;
        w.silence();
        assert!(!w.found());
        assert_eq!(log.borrow().sent.iter().filter(|r| r[6] == 0x80).count(), 2);
    }

    #[test]
    fn background_thread_plays_hushes_and_restarts() {
        #[derive(Clone, Default)]
        struct SendFake(Arc<Mutex<Vec<Vec<u8>>>>);

        impl Hid for SendFake {
            type Dev = ();
            fn nodes(&self) -> Vec<Node> {
                vec![Node {
                    path: "hid-deck-ctrl".into(),
                    vendor: STEAM_DECK_VID,
                    product: STEAM_DECK_PID,
                    uniq: String::new(),
                }]
            }
            fn open(&self, _: &str, _: bool) -> Option<()> {
                Some(())
            }
            fn read(&self, _: &mut (), buf: &mut [u8]) -> Read {
                let p = state();
                buf[..p.len()].copy_from_slice(&p);
                Read::Got(p.len())
            }
            fn set_feature(&self, _: &mut (), buf: &[u8]) -> bool {
                self.0.lock().unwrap().push(buf.to_vec());
                true
            }
            fn get_feature(&self, _: &mut (), _: &mut [u8]) -> Option<usize> {
                None
            }
            fn close(&self, _: ()) {}
        }

        let fake = SendFake::default();
        let sent = Arc::clone(&fake.0);
        let bg = Background::new(fake);
        let t = target([0.4, 160.0, 0.0, 320.0], 100);
        let mut found = bg.set(t);
        for _ in 0..200 {
            if found {
                break;
            }
            thread::sleep(Duration::from_millis(5));
            found = bg.set(t);
        }
        assert!(found);

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !sent.lock().unwrap().iter().any(|r| r[6] != 0x80) {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(sent.lock().unwrap().iter().any(|r| r[6] != 0x80));

        bg.hush(Duration::from_secs(2));
        assert_eq!(sent.lock().unwrap().last().map(|r| r[6]), Some(0x80));

        sent.lock().unwrap().clear();
        bg.set(t);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !sent.lock().unwrap().iter().any(|r| r[6] != 0x80) {
            bg.set(t);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(sent.lock().unwrap().iter().any(|r| r[6] != 0x80));
    }
}
