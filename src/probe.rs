//! Cable delay probe (test builds, off unless "cable_probe": true).
//!
//! Measures how long sound spends inside a VB-Cable: from the moment Windows
//! hands it to the cable's playing end (what iRacing plays into) to the moment
//! it comes out of the recording end (what the mixer reads). Windows' capture
//! timestamps can't show this (stamped as blocks leave the cable, and ~20 ms
//! late on the playing end's loopback). So we record both ends (a loopback
//! copy of the playing end, and a second, separate recording of the recording
//! end), time each block by when it could be read, and find the delay
//! between the two by cross-correlation.
//!
//! It runs on its own normal-priority thread with its own streams and never
//! touches the mixer's audio path. What it reports is the time from Windows
//! taking the sound at the playing end to the mixer being able to read it,
//! plus about 1.5 ms (how soon a loopback copy can be read).

use crate::wasapi::{com_init, find_device, make_fmt, qpc_secs, SampleKind};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::CLSCTX_ALL;

/// Rate the two copies are kept at (48 kHz averaged in fours).
pub const R: f64 = 12000.0;
const RING: usize = 4 * 12000; // 4 s
const WIN: usize = 6000; // 0.5 s compared per try
pub const MAX_LAG: usize = 1800; // up to 150 ms inside the cable
const MIN_RMS: f64 = 1e-3; // about -60 dBFS: below that there is nothing to compare
const MIN_SCORE: f64 = 0.6;

/// One end of the cable, kept by absolute time: slot i holds the sound at
/// time i / R seconds on the QPC clock, or nothing if that slot is stale.
struct TimeRing {
    val: Vec<f32>,
    at: Vec<i64>,
    newest: i64,
    // partial slot being averaged
    cur: i64,
    sum: f32,
    cnt: u32,
}

impl TimeRing {
    fn new() -> TimeRing {
        TimeRing { val: vec![0.0; RING], at: vec![i64::MIN; RING], newest: i64::MIN, cur: i64::MIN, sum: 0.0, cnt: 0 }
    }

    fn flush(&mut self) {
        if self.cnt > 0 && self.cur != i64::MIN {
            let k = self.cur.rem_euclid(RING as i64) as usize;
            self.val[k] = self.sum / self.cnt as f32;
            self.at[k] = self.cur;
            self.newest = self.newest.max(self.cur);
        }
        self.sum = 0.0;
        self.cnt = 0;
    }

    /// Add a block whose first frame was at `t0` seconds (QPC clock).
    fn push(&mut self, t0: f64, mono: impl Iterator<Item = f32>) {
        for (k, v) in mono.enumerate() {
            let slot = ((t0 + k as f64 / 48000.0) * R).floor() as i64;
            if slot != self.cur {
                self.flush();
                self.cur = slot;
            }
            self.sum += v;
            self.cnt += 1;
        }
    }

    /// Slots [from, from + n). Timing by arrival jitters by a slot or two
    /// between blocks, so a few missing slots are filled from the one before;
    /// false if more than 2 % are missing.
    fn get(&self, from: i64, n: usize, out: &mut Vec<f32>) -> bool {
        out.clear();
        let mut missing = 0;
        let mut prev = 0.0;
        for i in from..from + n as i64 {
            let k = i.rem_euclid(RING as i64) as usize;
            if self.at[k] == i {
                prev = self.val[k];
            } else {
                missing += 1;
            }
            out.push(prev);
        }
        missing * 50 <= n
    }
}

/// Find L (in slots) where `rec[i]` best matches `play[i + MAX_LAG - L]`,
/// i.e. sound recorded at time t entered the cable at t - L. `play` must be
/// `rec.len() + max_lag` long and start max_lag slots earlier. Returns the
/// lag (with sub-slot refinement) and the normalised correlation.
pub fn find_lag(rec: &[f32], play: &[f32], max_lag: usize) -> Option<(f64, f64)> {
    let n = rec.len();
    if play.len() != n + max_lag || n == 0 {
        return None;
    }
    let er: f64 = rec.iter().map(|&x| (x as f64) * (x as f64)).sum();
    if (er / n as f64).sqrt() < MIN_RMS {
        return None;
    }
    let mut scores = vec![0.0f64; max_lag + 1];
    for (l, sc) in scores.iter_mut().enumerate() {
        let off = max_lag - l;
        let p = &play[off..off + n];
        let mut xy = 0.0f64;
        let mut ep = 0.0f64;
        for (a, b) in rec.iter().zip(p.iter()) {
            xy += (*a as f64) * (*b as f64);
            ep += (*b as f64) * (*b as f64);
        }
        *sc = if ep > 0.0 { xy / (er * ep).sqrt() } else { 0.0 };
    }
    let (best, &s) = scores.iter().enumerate().max_by(|a, b| a.1.partial_cmp(b.1).unwrap())?;
    let mut lag = best as f64;
    if best > 0 && best < max_lag {
        let (a, b, c) = (scores[best - 1], s, scores[best + 1]);
        let d = a - 2.0 * b + c;
        if d.abs() > 1e-12 {
            lag += 0.5 * (a - c) / d;
        }
    }
    Some((lag, s))
}

pub struct Summary {
    pub delays_ms: Vec<f64>,
    pub quiet: u32,
    pub unclear: u32,
    pub gaps: u32,
}

impl Summary {
    pub fn line(&mut self, name: &str) -> String {
        let n = self.delays_ms.len();
        let s = if n == 0 {
            format!("probe     {name}: no reading (quiet {}, unclear {}, gaps {})", self.quiet, self.unclear, self.gaps)
        } else {
            self.delays_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
            format!(
                "probe     {name}: inside cable median {:.1} ms (min {:.1}, max {:.1}, n {}; quiet {}, unclear {}, gaps {})",
                self.delays_ms[n / 2],
                self.delays_ms[0],
                self.delays_ms[n - 1],
                n,
                self.quiet,
                self.unclear,
                self.gaps
            )
        };
        *self = Summary { delays_ms: Vec::new(), quiet: 0, unclear: 0, gaps: 0 };
        s
    }
}

/// Probe one cable: `rec_name` is the recording end the mixer reads,
/// `play_name` its playing end. Calls `log` with a summary every 30 s.
pub fn run(rec_name: String, play_name: String, label: String, stop: Arc<AtomicBool>, log: impl Fn(&str)) {
    com_init();
    loop {
        if stop.load(Relaxed) {
            return;
        }
        if let Err(e) = probe(&rec_name, &play_name, &label, &stop, &log) {
            log(&format!("probe     {label}: error {e}"));
            std::thread::sleep(std::time::Duration::from_secs(10));
        }
    }
}

unsafe fn open(name: &str, render: bool) -> windows::core::Result<(IAudioClient, IAudioCaptureClient, String)> {
    let (dev, fname) = find_device(name, render)?;
    let c: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
    let want = make_fmt(2, SampleKind::F32);
    let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if render {
        flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
    }
    c.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &want as *const _ as *const WAVEFORMATEX, None)?;
    let cap: IAudioCaptureClient = c.GetService()?;
    Ok((c, cap, fname))
}

/// Read every waiting block. Windows' own stamps can't be used here: on a
/// cable's playing end they run ~20 ms late (measured 12-24). So each block
/// is timed by when it could be read: its last frame arrived "now", and
/// earlier blocks still waiting arrived before it.
unsafe fn drain(cap: &IAudioCaptureClient, ring: &mut TimeRing, blocks: &mut Vec<(Vec<f32>, bool)>) -> windows::core::Result<()> {
    blocks.clear();
    loop {
        if cap.GetNextPacketSize()? == 0 {
            break;
        }
        let mut data: *mut u8 = std::ptr::null_mut();
        let (mut n, mut flags) = (0u32, 0u32);
        cap.GetBuffer(&mut data, &mut n, &mut flags, None, None)?;
        let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
        let f = data as *const f32;
        let v: Vec<f32> =
            (0..n as usize).map(|k| if silent { 0.0 } else { 0.5 * (*f.add(2 * k) + *f.add(2 * k + 1)) }).collect();
        cap.ReleaseBuffer(n)?;
        blocks.push((v, silent));
    }
    let now = qpc_secs();
    let total: usize = blocks.iter().map(|b| b.0.len()).sum();
    let mut t = now - total as f64 / 48000.0;
    for (v, _) in blocks.iter() {
        // never step backwards over what the ring already holds
        let t0 = t.max((ring.cur + 1) as f64 / R);
        ring.push(t0, v.iter().copied());
        t += v.len() as f64 / 48000.0;
    }
    ring.flush();
    Ok(())
}

fn probe(
    rec_name: &str,
    play_name: &str,
    label: &str,
    stop: &AtomicBool,
    log: &impl Fn(&str),
) -> windows::core::Result<()> {
    unsafe {
        let (rc, rcap, rf) = open(rec_name, false)?;
        let (pc, pcap, pf) = open(play_name, true)?;
        rc.Start()?;
        pc.Start()?;
        log(&format!("probe     {label}: comparing '{pf}' (played in) with '{rf}' (recorded out)"));
        let (mut rr, mut pr) = (TimeRing::new(), TimeRing::new());
        let mut sum = Summary { delays_ms: Vec::new(), quiet: 0, unclear: 0, gaps: 0 };
        let (mut a, mut b) = (Vec::with_capacity(WIN), Vec::with_capacity(WIN + MAX_LAG));
        let mut blk = Vec::new();
        let mut last_try = std::time::Instant::now();
        let mut last_log = std::time::Instant::now();
        while !stop.load(Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(2));
            drain(&rcap, &mut rr, &mut blk)?;
            drain(&pcap, &mut pr, &mut blk)?;
            if last_try.elapsed().as_millis() >= 1000 {
                last_try = std::time::Instant::now();
                // compare the newest half second both copies have, leaving 20 ms
                let end = rr.newest.min(pr.newest) - (R / 50.0) as i64;
                let from = end - WIN as i64;
                if rr.get(from, WIN, &mut a) && pr.get(from - MAX_LAG as i64, WIN + MAX_LAG, &mut b) {
                    match find_lag(&a, &b, MAX_LAG) {
                        Some((lag, s)) if s >= MIN_SCORE => sum.delays_ms.push(lag / R * 1000.0),
                        Some(_) => sum.unclear += 1,
                        None => sum.quiet += 1,
                    }
                } else {
                    sum.gaps += 1;
                }
            }
            if last_log.elapsed().as_secs() >= 30 {
                last_log = std::time::Instant::now();
                log(&sum.line(label));
            }
        }
        let _ = rc.Stop();
        let _ = pc.Stop();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, seed: u32) -> Vec<f32> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x as f32 / u32::MAX as f32 - 0.5) * 0.2
            })
            .collect()
    }

    #[test]
    fn finds_a_known_delay() {
        // play copy runs from t = -MAX_LAG; the recording is the play copy
        // delayed by 420 slots (35 ms)
        let src = noise(WIN + MAX_LAG, 7);
        let d = 420;
        let rec: Vec<f32> = (0..WIN).map(|i| src[i + MAX_LAG - d]).collect();
        let (lag, s) = find_lag(&rec, &src, MAX_LAG).unwrap();
        assert!((lag - d as f64).abs() < 0.5, "lag {lag}");
        assert!(s > 0.99);
    }

    #[test]
    fn silence_gives_no_reading() {
        let rec = vec![0.0; WIN];
        let play = vec![0.0; WIN + MAX_LAG];
        assert!(find_lag(&rec, &play, MAX_LAG).is_none());
    }

    #[test]
    fn ring_keeps_time_and_spots_gaps() {
        let mut r = TimeRing::new();
        r.push(1.0, std::iter::repeat(0.5).take(480)); // 10 ms at 48k = 120 slots
        r.flush();
        let mut out = Vec::new();
        assert!(r.get(12000, 119, &mut out));
        assert!(out.iter().all(|&v| (v - 0.5).abs() < 1e-6));
        assert!(!r.get(12000 + 200, 10, &mut out));
        // one missing slot in 120 is tolerated
        assert!(r.get(12001, 120, &mut out));
    }
}
