//! Battery level of the Logitech G733, asked for through its USB receiver
//! (HID++ 2.0 on the receiver's vendor interface), so no G HUB is needed.
//!
//! Kept away from the audio: its own background-priority thread, no lock
//! shared with an audio thread, one tiny question a minute (more often only on
//! the charging cable), and the receiver is closed again in between. Off unless
//! simmixer.json has `"battery": true`: it is suspected, not proven, of slowing
//! the headset's audio in 0.2.11.
//!
//! The headset only knows its battery's voltage, so the percentage is an
//! estimate and is shown in steps of 5.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{Owned, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::HumanInterfaceDevice::*;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::IO::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Battery {
    /// percent, rounded to 5
    Level(u8),
    /// on the cable; the voltage says nothing about the level then
    Charging,
    HeadsetOff,
}

impl Battery {
    pub fn json(self) -> serde_json::Value {
        match self {
            Battery::Level(p) => serde_json::json!({"state": "level", "percent": p}),
            Battery::Charging => serde_json::json!({"state": "charging"}),
            Battery::HeadsetOff => serde_json::json!({"state": "off"}),
        }
    }
}

/// None until the first answer, and while there is nothing to show.
pub type Shared = Arc<Mutex<Option<Battery>>>;

/// Between questions. This is also how long the window can go on showing the
/// old state, so it is short on the cable: pulling it out should bring the
/// percentage back at once.
const EVERY: Duration = Duration::from_secs(60);
const EVERY_ON_CABLE: Duration = Duration::from_secs(10);
/// An unchanged battery goes in the log this often.
const LOG_EVERY: Duration = Duration::from_secs(300);
/// Let the audio streams open in peace first.
const FIRST: Duration = Duration::from_secs(20);
const ANSWER_WITHIN: Duration = Duration::from_millis(1500);

/// The G733's receivers, as they appear in a Windows device path.
const RECEIVERS: [&str; 3] = ["vid_046d&pid_0ab5", "vid_046d&pid_0afe", "vid_046d&pid_0b1f"];

pub fn is_g733(device_name: &str) -> bool {
    device_name.to_lowercase().contains("g733")
}

// ---- the protocol ----------------------------------------------------------

const REPORT_LEN: usize = 20;
const LONG_REPORT: u8 = 0x11;
const HEADSET: u8 = 0xff;
const ERROR: u8 = 0xff;
/// Marks answers to our own questions; 0 is for the headset's announcements.
const OUR_ID: u8 = 0x0d;
/// Feature 0 finds the others: "what is the index of feature ...?"
const ROOT: u8 = 0x00;
const FEATURE_BATTERY_VOLTAGE: u16 = 0x1f20;

/// Asks function 0 of a feature, the only one needed here. It only reads.
fn question(feature: u8, params: &[u8]) -> [u8; REPORT_LEN] {
    let mut r = [0; REPORT_LEN];
    r[..4].copy_from_slice(&[LONG_REPORT, HEADSET, feature, OUR_ID]);
    r[4..4 + params.len()].copy_from_slice(params);
    r
}

#[derive(Debug, PartialEq)]
enum Reply {
    Data([u8; 3]),
    /// the receiver answers this way for a headset that is switched off
    Refused(u8),
}

/// The reply to our question, or None for anything else the receiver says.
fn reply(report: &[u8], feature: u8) -> Option<Reply> {
    match *report {
        [LONG_REPORT, HEADSET, ERROR, f, OUR_ID, code, ..] if f == feature => Some(Reply::Refused(code)),
        [LONG_REPORT, HEADSET, f, OUR_ID, a, b, c, ..] if f == feature => Some(Reply::Data([a, b, c])),
        _ => None,
    }
}

/// A resting lithium cell, millivolts to percent. Published G733 figures
/// differ by up to 15 points in the lower half; this stays on the low side.
const CURVE: [(f32, f32); 9] = [
    (3500.0, 0.0),
    (3670.0, 5.0),
    (3740.0, 20.0),
    (3780.0, 35.0),
    (3820.0, 50.0),
    (3870.0, 60.0),
    (3950.0, 70.0),
    (4050.0, 85.0),
    (4170.0, 100.0),
];

fn percent(mv: u16) -> u8 {
    let mv = (mv as f32).clamp(CURVE[0].0, CURVE[CURVE.len() - 1].0);
    let i = CURVE.iter().skip(1).position(|p| mv <= p.0).unwrap_or(CURVE.len() - 2);
    let ((v0, p0), (v1, p1)) = (CURVE[i], CURVE[i + 1]);
    let p = p0 + (p1 - p0) * (mv - v0) / (v1 - v0);
    ((p / 5.0).round() * 5.0) as u8
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Reading {
    mv: u16,
    /// as sent, for the log
    status: u8,
    battery: Battery,
}

impl Reading {
    const OFF: Reading = Reading { mv: 0, status: 0, battery: Battery::HeadsetOff };
}

fn next_question(now: Option<Battery>) -> Duration {
    if now == Some(Battery::Charging) { EVERY_ON_CABLE } else { EVERY }
}

/// Voltage (big endian) and a status byte. Seen on the G733: 0x01 off the
/// cable. Bit 1 is set on the cable.
fn decode(d: [u8; 3]) -> Reading {
    let mv = u16::from_be_bytes([d[0], d[1]]);
    let b = if d[2] & 0x02 != 0 {
        Battery::Charging
    } else if mv < 3000 {
        Battery::HeadsetOff
    } else {
        Battery::Level(percent(mv))
    };
    Reading { mv, status: d[2], battery: b }
}

// ---- the receiver ----------------------------------------------------------

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Paths of the receiver's HID interfaces. Goes by name only: no other
/// device is ever opened.
fn receiver_paths() -> Vec<String> {
    unsafe {
        let guid = HidD_GetHidGuid();
        let mut len = 0u32;
        if CM_Get_Device_Interface_List_SizeW(&mut len, &guid, PCWSTR::null(), CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS || len == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        if CM_Get_Device_Interface_ListW(&guid, PCWSTR::null(), &mut buf, CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS {
            return Vec::new();
        }
        buf.split(|c| *c == 0)
            .map(String::from_utf16_lossy)
            .filter(|p| {
                let p = p.to_lowercase();
                RECEIVERS.iter().any(|r| p.contains(r))
            })
            .collect()
    }
}

fn open(path: &str, access: u32) -> windows::core::Result<Owned<HANDLE>> {
    let p = wide(path);
    unsafe {
        CreateFileW(PCWSTR(p.as_ptr()), access, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, None)
            .map(|h| Owned::new(h))
    }
}

/// Is this the interface that takes HID++ questions? Opened without read or
/// write access, just to look at its description.
fn takes_questions(path: &str) -> bool {
    let Ok(h) = open(path, 0) else { return false };
    unsafe {
        let mut pre = PHIDP_PREPARSED_DATA::default();
        if !HidD_GetPreparsedData(*h, &mut pre).as_bool() {
            return false;
        }
        let mut caps = HIDP_CAPS::default();
        let ok = HidP_GetCaps(pre, &mut caps) == HIDP_STATUS_SUCCESS;
        let _ = HidD_FreePreparsedData(pre);
        ok && caps.UsagePage == 0xff43
            && caps.InputReportByteLength as usize == REPORT_LEN
            && caps.OutputReportByteLength as usize == REPORT_LEN
    }
}

/// Finish an overlapped read or write, or cancel it when time runs out. The
/// buffer is Windows' until this returns.
unsafe fn finish(h: HANDLE, started: windows::core::Result<()>, ov: &OVERLAPPED, wait: Duration) -> Result<usize, String> {
    if let Err(e) = started {
        if e.code() != ERROR_IO_PENDING.to_hresult() {
            return Err(e.message());
        }
    }
    let mut n = 0u32;
    match GetOverlappedResultEx(h, ov, &mut n, wait.as_millis() as u32, false) {
        Ok(()) => Ok(n as usize),
        Err(e) => {
            let _ = CancelIoEx(h, Some(ov));
            let _ = GetOverlappedResult(h, ov, &mut n, true);
            Err(if e.code() == WIN32_ERROR(WAIT_TIMEOUT.0).to_hresult() { "no answer".into() } else { e.message() })
        }
    }
}

fn ask(h: HANDLE, feature: u8, params: &[u8]) -> Result<Reply, String> {
    let until = Instant::now() + ANSWER_WITHIN;
    let left = || until.saturating_duration_since(Instant::now());
    unsafe {
        let event = Owned::new(CreateEventW(None, true, false, None).map_err(|e| e.message())?);
        let q = question(feature, params);
        let mut ov = OVERLAPPED { hEvent: *event, ..Default::default() };
        let started = WriteFile(h, Some(&q), None, Some(&mut ov));
        finish(h, started, &ov, left())?;
        while !left().is_zero() {
            let mut buf = [0u8; REPORT_LEN];
            let mut ov = OVERLAPPED { hEvent: *event, ..Default::default() };
            let started = ReadFile(h, Some(&mut buf), None, Some(&mut ov));
            let n = finish(h, started, &ov, left())?;
            if let Some(r) = reply(&buf[..n], feature) {
                return Ok(r);
            }
        }
    }
    Err("no answer".into())
}

/// What is worth remembering between readings, so each one is a single
/// question.
#[derive(Default)]
struct Receiver {
    path: Option<String>,
    feature: Option<u8>,
}

impl Receiver {
    fn read(&mut self) -> Result<Reading, String> {
        let r = self.try_read();
        if r.is_err() {
            *self = Receiver::default();
        }
        r
    }

    fn try_read(&mut self) -> Result<Reading, String> {
        if self.path.is_none() {
            self.path = receiver_paths().into_iter().find(|p| takes_questions(p));
        }
        let path = self.path.as_ref().ok_or("receiver not found")?;
        let h = open(path, GENERIC_READ.0 | GENERIC_WRITE.0).map_err(|e| e.message())?;
        let feature = match self.feature {
            Some(f) => f,
            None => match ask(*h, ROOT, &FEATURE_BATTERY_VOLTAGE.to_be_bytes())? {
                Reply::Refused(_) => return Ok(Reading::OFF),
                Reply::Data([0, ..]) => return Err("this headset doesn't report its battery".into()),
                Reply::Data([f, ..]) => *self.feature.insert(f),
            },
        };
        match ask(*h, feature, &[])? {
            Reply::Refused(_) => {
                self.feature = None;
                Ok(Reading::OFF)
            }
            Reply::Data(d) => Ok(decode(d)),
        }
    }
}

/// `in_use`: the G733 is the output or the mic. Changing either restarts the
/// engine, so it can't change while this runs.
pub fn battery_thread(in_use: bool, on: Arc<AtomicBool>, shown: Shared, stop: Arc<AtomicBool>, log: impl Fn(&str)) {
    if !in_use {
        return;
    }
    unsafe {
        // the process runs at high priority for the audio; this must not
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
    // SIMMIXER_BATTERY_EVERY (seconds) lets a test ask far more often than
    // normal, to show up any effect on the audio
    let test_every = std::env::var("SIMMIXER_BATTERY_EVERY").ok().and_then(|v| v.parse().ok()).map(Duration::from_secs);
    let mut receiver = Receiver::default();
    let mut due = Instant::now() + FIRST;
    let mut misses = 0;
    let mut last_error = String::new();
    let mut logged: Option<(Reading, Instant)> = None;
    while !stop.load(Relaxed) {
        std::thread::sleep(Duration::from_secs(1));
        if !on.load(Relaxed) {
            *shown.lock().unwrap() = None;
            due = Instant::now();
            continue;
        }
        if Instant::now() < due {
            continue;
        }
        let t = Instant::now();
        let before = *shown.lock().unwrap();
        let now = match receiver.read() {
            Ok(r) => {
                misses = 0;
                last_error.clear();
                let news = logged.is_none_or(|(l, at)| {
                    (l.battery, l.status) != (r.battery, r.status) || (r != Reading::OFF && at.elapsed() >= LOG_EVERY)
                });
                if news {
                    log(&format!("battery   {:?}, {} mV, status 0x{:02x}, asked in {:.0} ms", r.battery, r.mv, r.status, t.elapsed().as_secs_f64() * 1000.0));
                    logged = Some((r, t));
                }
                Some(r.battery)
            }
            Err(e) => {
                misses += 1;
                if e != last_error {
                    log(&format!("battery   {e}"));
                    last_error = e;
                }
                // one missed answer is no reason to drop the figure
                if misses < 2 { before } else { None }
            }
        };
        *shown.lock().unwrap() = now;
        due = Instant::now() + test_every.unwrap_or(next_question(now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(start: &[u8]) -> [u8; REPORT_LEN] {
        let mut r = [0; REPORT_LEN];
        r[..start.len()].copy_from_slice(start);
        r
    }

    #[test]
    fn asks_for_the_battery_feature() {
        assert_eq!(question(ROOT, &FEATURE_BATTERY_VOLTAGE.to_be_bytes()), report(&[0x11, 0xff, 0x00, 0x0d, 0x1f, 0x20]));
        assert_eq!(question(8, &[]), report(&[0x11, 0xff, 0x08, 0x0d]));
    }

    #[test]
    fn only_our_own_answers_count() {
        assert_eq!(reply(&report(&[0x11, 0xff, 8, 0x0d, 0x0e, 0xd8, 1]), 8), Some(Reply::Data([0x0e, 0xd8, 1])));
        assert_eq!(reply(&report(&[0x11, 0xff, 0xff, 8, 0x0d, 5]), 8), Some(Reply::Refused(5)));
        // an announcement, another program's answer, another feature, a stub
        assert_eq!(reply(&report(&[0x11, 0xff, 8, 0x00, 0x0e, 0xd8, 1]), 8), None);
        assert_eq!(reply(&report(&[0x11, 0xff, 8, 0x0a, 0x0e, 0xd8, 1]), 8), None);
        assert_eq!(reply(&report(&[0x11, 0xff, 4, 0x0d]), 8), None);
        assert_eq!(reply(&[0x11, 0xff], 8), None);
    }

    #[test]
    fn reads_level_cable_and_off() {
        assert_eq!(decode([0x0e, 0xec, 0x01]), Reading { mv: 3820, status: 1, battery: Battery::Level(50) });
        // Dean's headset, just off the charger
        assert_eq!(decode([0x10, 0x3d, 0x01]).battery, Battery::Level(100));
        assert_eq!(decode([0x10, 0x04, 0x03]).battery, Battery::Charging);
        assert_eq!(decode([0x10, 0x68, 0x07]).battery, Battery::Charging);
        assert_eq!(decode([0, 0, 0]).battery, Battery::HeadsetOff);
    }

    #[test]
    fn unplugging_shows_within_seconds() {
        assert!(next_question(Some(Battery::Charging)) <= Duration::from_secs(10));
        for other in [None, Some(Battery::HeadsetOff), Some(Battery::Level(50))] {
            assert_eq!(next_question(other), EVERY);
        }
    }

    #[test]
    fn percent_stays_in_range_and_never_rises_as_voltage_falls() {
        assert_eq!((percent(0), percent(3500), percent(4170), percent(u16::MAX)), (0, 0, 100, 100));
        for mv in 3400..4300 {
            assert!(percent(mv) <= percent(mv + 1));
            assert_eq!(percent(mv) % 5, 0);
        }
    }

    #[test]
    fn knows_the_headset_from_the_speakers() {
        assert!(is_g733("Speakers (G733 Gaming Headset)"));
        assert!(!is_g733("Speakers (Logitech G560 Gaming Speaker)"));
    }
}
