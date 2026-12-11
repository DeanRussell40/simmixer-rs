//! The VolumeMaster knob board on a COM port. Same protocol and filtering as
//! simmixer.pyw's Knobs thread: lines "value@knob", 9600 baud, DTR/RTS on,
//! the board only sends when a value changes (steps of 2, wobbles one step).

use crate::engine::ChanStats;
use regex::bytes::Regex;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BAUD: u32 = 9600;
const POT_WAKE: i32 = 4;
const POT_REVERSE: i32 = 4;
const POT_LATCH: f64 = 0.6;

pub fn gain_for(pct: i32, boost: f64) -> f32 {
    let p = pct.clamp(0, 100) as f64 / 100.0;
    (p * p * boost) as f32
}

pub fn knob_thread(
    port: String,
    by_knob: HashMap<u32, Arc<ChanStats>>,
    boost: Arc<std::sync::atomic::AtomicU64>,
    status: Arc<Mutex<String>>,
    percents: Arc<Mutex<HashMap<u32, i32>>>,
    last_change: Arc<Mutex<Option<(u32, Instant)>>>,
) {
    let line_re = Regex::new(r"^\s*(\d{1,3})@([1-9])\s*$").unwrap();
    let mut applied: HashMap<u32, i32> = HashMap::new();
    let mut moving: HashMap<u32, Instant> = HashMap::new();
    let mut pending: HashMap<u32, i32> = HashMap::new();
    loop {
        let sp = serialport::new(&port, BAUD).timeout(Duration::from_secs(2)).open();
        let mut sp = match sp {
            Ok(p) => p,
            Err(e) => {
                *status.lock().unwrap() = format!("{port}: {e}");
                // short retry: after a settings restart the old copy is
                // still letting go of the port for a moment
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
        };
        let _ = sp.write_data_terminal_ready(true);
        let _ = sp.write_request_to_send(true);
        std::thread::sleep(Duration::from_millis(200));
        let _ = sp.clear(serialport::ClearBuffer::Input);
        *status.lock().unwrap() = format!("connected on {port}");
        let mut rd = BufReader::new(sp);
        let mut line = Vec::new();
        loop {
            line.clear();
            match rd.read_until(b'\n', &mut line) {
                Ok(0) => continue,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => continue,
                Err(e) => {
                    *status.lock().unwrap() = format!("{port} lost: {e}");
                    break;
                }
            }
            let raw: &[u8] = {
                let mut s = &line[..];
                while let [rest @ .., b'\r' | b'\n'] = s {
                    s = rest;
                }
                s
            };
            let Some(m) = line_re.captures(raw) else { continue };
            let value: i32 = std::str::from_utf8(&m[1]).unwrap().parse().unwrap_or(0);
            let knob: u32 = std::str::from_utf8(&m[2]).unwrap().parse().unwrap_or(0);
            let Some(st) = by_knob.get(&knob) else { continue };
            let now = Instant::now();
            let set = |v: i32| {
                let b = f64::from_bits(boost.load(Relaxed));
                st.gain_bits.store(gain_for(v, b).to_bits(), Relaxed);
                percents.lock().unwrap().insert(knob, v);
            };
            let Some(&prev) = applied.get(&knob) else {
                applied.insert(knob, value);
                set(value);
                continue;
            };
            let diff = value - prev;
            if diff == 0 {
                continue;
            }
            let d = if diff > 0 { 1 } else { -1 };
            let ok = if moving.get(&knob).is_some_and(|t| now < *t) {
                d == *pending.get(&knob).unwrap_or(&0) || diff.abs() >= POT_REVERSE
            } else {
                diff.abs() >= POT_WAKE
            };
            if !ok {
                continue;
            }
            pending.insert(knob, d);
            moving.insert(knob, now + Duration::from_secs_f64(POT_LATCH));
            let new = value.clamp(0, 100);
            if new == prev {
                continue;
            }
            applied.insert(knob, new);
            set(new);
            // a real turn (not the first reading or wobble): show the popup
            *last_change.lock().unwrap() = Some((knob, now));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}
