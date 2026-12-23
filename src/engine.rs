//! Per-channel cushion control and the mix, run inside the render thread.

use crate::dsp::{Eq, GainSmoother, Limiter, Resampler, HIST, RATE};
use rtrb::Consumer;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

/// Counters shared with the stats/log thread. Written with Relaxed atomics
/// only, so the audio threads never wait on anything.
#[derive(Default)]
pub struct ChanStats {
    pub frames_in: AtomicU64,
    pub packets: AtomicU64,
    pub worst_gap_us: AtomicU64,
    pub late_20ms: AtomicU64,
    pub overflow: AtomicU64,
    pub starves: AtomicU64,
    /// gaps while the channel was silent (inaudible, not adapted to)
    pub silent_starves: AtomicU64,
    pub ratio_ppm: AtomicI64,
    pub fill_sum: AtomicU64, // frames, summed per render block
    pub fill_n: AtomicU64,
    pub fill_min: AtomicU64,
    pub margin_frames: AtomicU64,
    pub fast_trims: AtomicU64,
    pub silent_blocks: AtomicU64,
    /// knob gain target (f32 bits), written by the knob thread
    pub gain_bits: AtomicU32,
    pub peak_bits: AtomicU32,
    /// latest block's peak after the knob gain, for the live meter
    pub level_bits: AtomicU32,
}

impl ChanStats {
    pub fn new(gain: f32) -> ChanStats {
        let s = ChanStats::default();
        s.gain_bits.store(gain.to_bits(), Relaxed);
        s.fill_min.store(u64::MAX, Relaxed);
        s
    }
}

#[derive(PartialEq)]
enum State {
    Priming,
    Running,
}

const WINDOW: usize = 24000; // 0.5 s of output frames per control step
// The VB-Cables deliver in ~20 ms lumps; measured margins settle at 14-17 ms,
// so start there instead of growing to it through audible dropouts.
const MARGIN_START_MS: f64 = 16.0;
const MARGIN_MIN_MS: f64 = 6.0;
const MARGIN_MAX_MS: f64 = 40.0;
const PPM_STEADY: f64 = 500.0;
const PPM_FAST: f64 = 10000.0; // 1 %, only while more than 10 ms too full
/// Below this a channel counts as silent.
const QUIET: f32 = 0.0015;
/// An unused cable delivers slower than real time and drains the cushion. This
/// far under the margin, a silent channel waits for it to refill.
const REST_BELOW_MS: f64 = 3.0;
const LUMP_MAX_MS: f64 = 20.0;
/// Only a gap in sound that has lasted this long says the margin is too small.
const SETTLED: u64 = 48000;

/// Mailboxes for changing a channel's EQ while it plays. New EQs arrive from
/// the settings window; replaced ones go back to be freed off the audio
/// thread.
pub struct EqMail {
    pub incoming: Consumer<Box<Eq>>,
    pub retired: rtrb::Producer<Box<Eq>>,
}

const XFADE: usize = 960; // 20 ms crossfade between old and new EQ

pub struct ChannelDsp {
    pub stats: Arc<ChanStats>,
    cons: Consumer<[f32; 2]>,
    rs: Resampler,
    eq: Box<Eq>,
    eq_mail: Option<EqMail>,
    eq_next: Option<Box<Eq>>,
    eq_retiring: Option<Box<Eq>>,
    xfade: usize,
    scratch2: Vec<[f32; 2]>,
    gain: GainSmoother,
    state: State,
    margin: f64, // frames
    win_min: f64,
    win_n: usize,
    integ: f64,
    clean_frames: u64,
    fade_in: usize,
    recent_peak: f32,
    sounding: u64, // frames since the channel was last silent
    dry: usize,    // frames rendered since input last arrived
    lump: f64,     // longest recent `dry`
    scratch: Vec<[f32; 2]>,
    xfer: Vec<[f32; 2]>,
}

impl ChannelDsp {
    pub fn new(stats: Arc<ChanStats>, cons: Consumer<[f32; 2]>, eq: Eq, max_block: usize) -> ChannelDsp {
        let g = f32::from_bits(stats.gain_bits.load(Relaxed));
        ChannelDsp {
            stats,
            cons,
            rs: Resampler::new(),
            eq: Box::new(eq),
            eq_mail: None,
            eq_next: None,
            eq_retiring: None,
            xfade: 0,
            scratch2: vec![[0.0; 2]; max_block],
            gain: GainSmoother::new(g),
            state: State::Priming,
            margin: MARGIN_START_MS * RATE / 1000.0,
            win_min: f64::MAX,
            win_n: 0,
            integ: 0.0,
            clean_frames: 0,
            fade_in: 0,
            recent_peak: 0.0,
            sounding: 0,
            dry: 0,
            lump: 0.0,
            scratch: vec![[0.0; 2]; max_block],
            xfer: vec![[0.0; 2]; HIST],
        }
    }

    pub fn with_eq_mail(mut self, m: EqMail) -> ChannelDsp {
        self.eq_mail = Some(m);
        self
    }

    /// EQ the block, crossfading to a newly arrived EQ if there is one.
    fn run_eq(&mut self, out: &mut [[f32; 2]]) {
        // hand back an EQ we finished with earlier, if the return box was full
        if let (Some(old), Some(m)) = (self.eq_retiring.take(), self.eq_mail.as_mut()) {
            if let Err(rtrb::PushError::Full(o)) = m.retired.push(old) {
                self.eq_retiring = Some(o);
            }
        }
        if self.eq_next.is_none() && self.eq_retiring.is_none() {
            if let Some(m) = self.eq_mail.as_mut() {
                if let Ok(e) = m.incoming.pop() {
                    self.eq_next = Some(e);
                    self.xfade = 0;
                }
            }
        }
        let Some(next) = self.eq_next.as_mut() else {
            self.eq.process(out);
            return;
        };
        let n = out.len();
        let b = &mut self.scratch2[..n];
        b.copy_from_slice(out);
        self.eq.process(out);
        next.process(b);
        for (k, (o, nb)) in out.iter_mut().zip(b.iter()).enumerate() {
            let w = ((self.xfade + k) as f32 / XFADE as f32).min(1.0);
            o[0] += (nb[0] - o[0]) * w;
            o[1] += (nb[1] - o[1]) * w;
        }
        self.xfade += n;
        if self.xfade >= XFADE {
            let new = self.eq_next.take().unwrap();
            let old = std::mem::replace(&mut self.eq, new);
            self.eq_retiring = Some(old);
        }
    }

    fn pull_ring(&mut self, block: usize) {
        let want = self.cons.slots().min(self.rs.space());
        if want == 0 {
            self.dry += block;
            return;
        }
        self.lump = (self.lump * 0.9999).max((self.dry as f64).min(LUMP_MAX_MS * RATE / 1000.0));
        self.dry = 0;
        if let Ok(chunk) = self.cons.read_chunk(want) {
            let (a, b) = chunk.as_slices();
            let n = a.len() + b.len();
            self.xfer[..a.len()].copy_from_slice(a);
            self.xfer[a.len()..n].copy_from_slice(b);
            chunk.commit_all();
            self.rs.append(&self.xfer[..n]);
        }
    }

    fn fill(&self) -> f64 {
        self.rs.held() + self.cons.slots() as f64
    }

    /// Follow whether the channel is carrying sound (~0.5 s memory).
    fn heard(&mut self, pk: f32, n: usize) {
        self.recent_peak = pk.max(self.recent_peak * 0.99);
        self.sounding = if self.recent_peak > QUIET { self.sounding + n as u64 } else { 0 };
    }

    /// Render n frames of this channel and add them (with gain) into mix.
    pub fn render_add(&mut self, mix: &mut [[f32; 2]], period: usize) {
        let n = mix.len();
        self.pull_ring(n);
        let st = self.stats.clone();

        // Refill in the silence, so the next sound doesn't meet an empty cushion.
        if self.state == State::Running
            && self.fill() < self.margin - REST_BELOW_MS * RATE / 1000.0
            && self.rs.quiet_frames(QUIET) == self.rs.unplayed()
        {
            self.state = State::Priming;
            self.integ = 0.0;
        }
        if self.state == State::Priming {
            // start with enough to be at the margin when the next lump is due,
            // less any silence beyond that
            let over = self.fill() - (self.margin + self.lump + period as f64);
            if over >= 0.0 {
                self.rs.skip(over.min(self.rs.quiet_frames(QUIET).saturating_sub(256) as f64));
                self.state = State::Running;
                self.fade_in = 256;
                self.rs.ratio = 1.0;
                self.win_min = f64::MAX;
                self.win_n = 0;
            } else {
                self.heard(0.0, n);
                st.silent_blocks.fetch_add(1, Relaxed);
                return;
            }
        }

        let mut scratch = std::mem::take(&mut self.scratch);
        let out = &mut scratch[..n];
        if self.rs.need(n) > self.rs_len() {
            // starve: play what we have, fade it to silence, re-prime
            let mut m = 0;
            while m < n && self.rs.need(m + 1) <= self.rs_len() {
                m += 1;
            }
            self.rs.run_into(&crate::TABLE, &mut out[..m]);
            for (k, fr) in out[..m].iter_mut().enumerate() {
                let g = 1.0 - (k as f32 + 1.0) / (m as f32 + 1.0);
                fr[0] *= g;
                fr[1] *= g;
            }
            for fr in out[m..].iter_mut() {
                *fr = [0.0; 2];
            }
            self.rs.clear();
            self.state = State::Priming;
            self.integ = 0.0;
            // A gap on a channel that was silent can't be heard (CABLE-C
            // delivers late now and then while idle). Count it separately
            // and don't make the channel slower because of it, nor for a gap
            // just after sound starts.
            if self.recent_peak > QUIET {
                if self.sounding >= SETTLED {
                    self.clean_frames = 0;
                    self.margin = (self.margin + 2.0 * RATE / 1000.0).min(MARGIN_MAX_MS * RATE / 1000.0);
                }
                st.starves.fetch_add(1, Relaxed);
            } else {
                st.silent_starves.fetch_add(1, Relaxed);
            }
        } else {
            self.rs.run_into(&crate::TABLE, out);
            if self.fade_in > 0 {
                let total = 256.0;
                for fr in out.iter_mut() {
                    if self.fade_in == 0 {
                        break;
                    }
                    let g = 1.0 - self.fade_in as f32 / total;
                    fr[0] *= g;
                    fr[1] *= g;
                    self.fade_in -= 1;
                }
            }
            self.control(n);
        }

        self.run_eq(out);
        let mut pk = 0.0f32;
        for fr in out.iter() {
            pk = pk.max(fr[0].abs()).max(fr[1].abs());
        }
        self.heard(pk, n);
        let prev = f32::from_bits(st.peak_bits.load(Relaxed));
        if pk > prev {
            st.peak_bits.store(pk.to_bits(), Relaxed);
        }
        let target = f32::from_bits(st.gain_bits.load(Relaxed));
        st.level_bits.store((pk * target).to_bits(), Relaxed);
        self.gain.apply_add(target, out, mix);
        self.scratch = scratch;
    }

    fn rs_len(&self) -> usize {
        self.rs.valid()
    }

    /// PI control of the low-water mark of the cushion.
    fn control(&mut self, n: usize) {
        let st = self.stats.clone();
        let f = self.fill();
        st.fill_sum.fetch_add(f as u64, Relaxed);
        st.fill_n.fetch_add(1, Relaxed);
        if (f as u64) < st.fill_min.load(Relaxed) {
            st.fill_min.store(f as u64, Relaxed);
        }
        if f < self.win_min {
            self.win_min = f;
        }
        self.win_n += n;
        self.clean_frames += n as u64;
        if self.win_n < WINDOW {
            return;
        }
        let err = self.win_min - self.margin; // frames above the safety margin
        let fast = err > 10.0 * RATE / 1000.0;
        self.integ = (self.integ + 0.5 * err).clamp(-300.0, 300.0);
        let cap = if fast { PPM_FAST } else { PPM_STEADY };
        let ppm = if fast { (5.0 * err).min(cap) } else { (5.0 * err + self.integ).clamp(-cap, cap) };
        if fast {
            st.fast_trims.fetch_add(1, Relaxed);
        }
        self.rs.ratio = 1.0 + ppm * 1e-6;
        st.ratio_ppm.store(ppm as i64, Relaxed);
        // after two clean minutes, try a slightly smaller margin
        if self.clean_frames > 120 * 48000 {
            self.margin = (self.margin - 0.5 * RATE / 1000.0).max(MARGIN_MIN_MS * RATE / 1000.0);
            self.clean_frames = 0;
        }
        st.margin_frames.store(self.margin as u64, Relaxed);
        self.win_min = f64::MAX;
        self.win_n = 0;
    }
}

/// The whole mix: every channel, then the limiter.
pub struct Mixer {
    pub chans: Vec<ChannelDsp>,
    pub limiter: Limiter,
    mix: Vec<[f32; 2]>,
}

impl Mixer {
    pub fn new(chans: Vec<ChannelDsp>, max_block: usize) -> Mixer {
        Mixer { chans, limiter: Limiter::new(-1.0), mix: vec![[0.0; 2]; max_block] }
    }

    pub fn render(&mut self, n: usize, period: usize) -> &[[f32; 2]] {
        let mix = &mut self.mix[..n];
        for fr in mix.iter_mut() {
            *fr = [0.0; 2];
        }
        for c in self.chans.iter_mut() {
            c.render_add(mix, period);
        }
        self.limiter.process(mix);
        &self.mix[..n]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: usize = 144;

    /// A VB-Cable as measured: 20 ms lumps, and only ~43000 frames a second
    /// while no app plays into it. `sound(frame)` says when one does; lumps
    /// for which `lost` is true never arrive. Returns the peak of each block.
    fn play(secs: usize, sound: impl Fn(usize) -> bool, lost: impl Fn(usize) -> bool) -> (Arc<ChanStats>, Vec<f32>) {
        let st = Arc::new(ChanStats::new(1.0));
        let (mut prod, cons) = rtrb::RingBuffer::<[f32; 2]>::new(HIST);
        let mut ch = ChannelDsp::new(st.clone(), cons, Eq::new(&[0.0; 10], false), 4800);
        let (mut heard, mut next, mut lump) = (Vec::new(), 0, 0);
        for b in 0..secs * 48000 / BLOCK {
            while next <= b * BLOCK {
                let on = sound(next);
                if !lost(lump) {
                    for i in 0..960 {
                        let v = if on { 0.1 * ((next + i) as f32 * 0.2).sin() } else { 0.0 };
                        let _ = prod.push([v, v]);
                    }
                }
                lump += 1;
                next += if on { 960 } else { 1072 };
            }
            let mut mix = [[0.0f32; 2]; BLOCK];
            ch.render_add(&mut mix, BLOCK);
            heard.push(mix.iter().fold(0.0f32, |m, f| m.max(f[0].abs())));
        }
        (st, heard)
    }

    fn margin_ms(st: &ChanStats) -> f64 {
        st.margin_frames.load(Relaxed) as f64 / 48.0
    }

    #[test]
    fn sound_that_comes_and_goes_has_no_dropouts() {
        // 0.8 s of sound after gaps of 0.3 to 2.2 s
        let on = |f: usize| {
            let (mut t, mut k) = (48000 * 2, 0);
            while t + 38400 <= f {
                t += 38400 + 14400 + (k * 7919) % 91200;
                k += 1;
            }
            f >= t
        };
        let (st, _) = play(110, on, |_| false);
        assert_eq!(st.starves.load(Relaxed), 0);
        assert!(margin_ms(&st) <= MARGIN_START_MS, "margin {}", margin_ms(&st));
    }

    #[test]
    fn late_input_in_steady_sound_still_raises_the_margin() {
        let (st, _) = play(20, |_| true, |l| l > 250 && l % 200 == 0);
        assert!(st.starves.load(Relaxed) > 0);
        assert!(margin_ms(&st) > MARGIN_START_MS, "margin {}", margin_ms(&st));
    }

    #[test]
    fn a_whole_burst_gets_through() {
        let on = |f: usize| (48000 * 5..48000 * 6).contains(&f);
        let (_, heard) = play(8, on, |_| false);
        let frames = heard.iter().filter(|p| **p > 0.05).count() * BLOCK;
        assert!((47000..49500).contains(&frames), "{frames} frames heard");
    }
}
