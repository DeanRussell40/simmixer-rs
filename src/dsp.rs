//! Signal processing used inside the audio thread. Nothing here allocates
//! after construction.

pub const RATE: f64 = 48000.0;

// ---------------------------------------------------------------------------
// EQ: the same 10 RBJ peaking sections SimMixer uses (EQ_FREQS, Q 1.41),
// run in f64 direct form II transposed.
// ---------------------------------------------------------------------------

pub const EQ_FREQS: [f64; 10] = [32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
const EQ_Q: f64 = 1.41;

#[derive(Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

fn peaking(f0: f64, gain_db: f64) -> Biquad {
    let a = 10f64.powf(gain_db / 40.0);
    let w0 = 2.0 * std::f64::consts::PI * f0 / RATE;
    let al = w0.sin() / (2.0 * EQ_Q);
    let c = w0.cos();
    let a0 = 1.0 + al / a;
    Biquad {
        b0: (1.0 + al * a) / a0,
        b1: -2.0 * c / a0,
        b2: (1.0 - al * a) / a0,
        a1: -2.0 * c / a0,
        a2: (1.0 - al / a) / a0,
    }
}

impl Biquad {
    fn mag_at(&self, f: f64) -> f64 {
        let w = 2.0 * std::f64::consts::PI * f / RATE;
        let (c1, s1) = (w.cos(), -w.sin());
        let (c2, s2) = ((2.0 * w).cos(), -(2.0 * w).sin());
        let nr = self.b0 + self.b1 * c1 + self.b2 * c2;
        let ni = self.b1 * s1 + self.b2 * s2;
        let dr = 1.0 + self.a1 * c1 + self.a2 * c2;
        let di = self.a1 * s1 + self.a2 * s2;
        ((nr * nr + ni * ni) / (dr * dr + di * di)).sqrt()
    }
}

pub struct Eq {
    secs: Vec<Biquad>,
    z: Vec<[f64; 4]>, // per section: z1,z2 for L then R
    pre: f64,
    pub active: bool,
}

impl Eq {
    pub fn new(gains: &[f64; 10], headroom: bool) -> Eq {
        let active = gains.iter().any(|g| g.abs() > 1e-9);
        let secs: Vec<Biquad> = EQ_FREQS.iter().zip(gains).map(|(f, g)| peaking(*f, *g)).collect();
        let mut pre = 1.0;
        if active && headroom {
            // loudest point of the combined curve, 400 log-spaced points 20 Hz..20 kHz
            let mut peak_db = f64::MIN;
            for i in 0..400 {
                let f = 20.0 * (1000f64).powf(i as f64 / 399.0);
                let m: f64 = secs.iter().map(|s| s.mag_at(f)).product();
                peak_db = peak_db.max(20.0 * m.log10());
            }
            pre = 10f64.powf(-peak_db.max(0.0) / 20.0);
        }
        Eq { z: vec![[0.0; 4]; secs.len()], secs, pre, active }
    }

    #[inline]
    pub fn process(&mut self, buf: &mut [[f32; 2]]) {
        if !self.active {
            return;
        }
        for fr in buf.iter_mut() {
            let mut l = fr[0] as f64;
            let mut r = fr[1] as f64;
            for (s, z) in self.secs.iter().zip(self.z.iter_mut()) {
                let yl = s.b0 * l + z[0];
                z[0] = s.b1 * l - s.a1 * yl + z[1];
                z[1] = s.b2 * l - s.a2 * yl;
                l = yl;
                let yr = s.b0 * r + z[2];
                z[2] = s.b1 * r - s.a1 * yr + z[3];
                z[3] = s.b2 * r - s.a2 * yr;
                r = yr;
            }
            fr[0] = (l * self.pre) as f32;
            fr[1] = (r * self.pre) as f32;
        }
    }
}

// ---------------------------------------------------------------------------
// Fractional resampler: 32-tap Kaiser-windowed sinc, 512 phases, linear
// interpolation between phases. Ratio stays within a few hundred ppm of 1,
// so this is effectively a high-quality variable fractional delay.
// ---------------------------------------------------------------------------

pub const TAPS: usize = 32;
const PHASES: usize = 512;

pub struct SincTable {
    t: Vec<f32>, // (PHASES + 1) * TAPS
}

fn bessel_i0(x: f64) -> f64 {
    let mut s = 1.0;
    let mut term = 1.0;
    let q = x * x / 4.0;
    for k in 1..50 {
        term *= q / (k as f64 * k as f64);
        s += term;
        if term < 1e-12 * s {
            break;
        }
    }
    s
}

impl SincTable {
    pub fn new() -> SincTable {
        let beta = 9.0;
        let cutoff = 0.94; // of Nyquist; passband flat to ~21 kHz at 48 kHz
        let mut t = vec![0.0f32; (PHASES + 1) * TAPS];
        let half = (TAPS / 2) as f64;
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            let mut sum = 0.0;
            let mut row = [0.0f64; TAPS];
            for k in 0..TAPS {
                // tap k sits at input offset (k - half + 1) relative to idx; we
                // want the value at idx + frac
                let x = k as f64 - (half - 1.0) - frac;
                let sinc = if x.abs() < 1e-12 { 1.0 } else {
                    let a = std::f64::consts::PI * x * cutoff;
                    a.sin() / a
                };
                let r = x / (half + 0.5);
                let w = if r.abs() >= 1.0 { 0.0 } else { bessel_i0(beta * (1.0 - r * r).sqrt()) / bessel_i0(beta) };
                row[k] = sinc * w * cutoff;
                sum += row[k];
            }
            for k in 0..TAPS {
                t[p * TAPS + k] = (row[k] / sum) as f32; // unity DC gain
            }
        }
        SincTable { t }
    }
}

/// Pulls from a ring through the sinc interpolator at a controllable ratio.
pub struct Resampler {
    hist: Vec<[f32; 2]>,
    len: usize,  // valid frames in hist
    pos: f64,    // read position (frames) into hist, of tap 0's base
    pub ratio: f64,
}

pub const HIST: usize = 16384;

impl Resampler {
    pub fn new() -> Resampler {
        Resampler { hist: vec![[0.0; 2]; HIST], len: 0, pos: 0.0, ratio: 1.0 }
    }

    /// Frames buffered here that have not been played yet.
    pub fn held(&self) -> f64 {
        (self.len as f64 - self.pos - (TAPS / 2) as f64).max(0.0)
    }

    /// Frames from the read position on.
    pub fn unplayed(&self) -> usize {
        self.len.saturating_sub(self.pos as usize)
    }

    /// How many of those come before the first one louder than `floor`.
    pub fn quiet_frames(&self, floor: f32) -> usize {
        let from = (self.pos as usize).min(self.len);
        self.hist[from..self.len].iter().take_while(|f| f[0].abs().max(f[1].abs()) <= floor).count()
    }

    pub fn clear(&mut self) {
        self.len = 0;
        self.pos = 0.0;
    }

    /// Room to append.
    pub fn space(&self) -> usize {
        HIST - self.len
    }

    pub fn append(&mut self, frames: &[[f32; 2]]) {
        let n = frames.len().min(self.space());
        self.hist[self.len..self.len + n].copy_from_slice(&frames[..n]);
        self.len += n;
    }

    /// Input frames needed to produce n outputs at the current ratio.
    pub fn need(&self, n: usize) -> usize {
        (self.pos + n as f64 * self.ratio).ceil() as usize + TAPS + 1
    }

    /// Drop `k` input frames (used for an occasional catch-up), with the
    /// caller crossfading around it.
    pub fn skip(&mut self, k: f64) {
        self.pos += k;
    }

    pub fn valid(&self) -> usize {
        self.len
    }

    /// Produce out.len() frames. Caller guarantees valid() >= need(n).
    pub fn run_into(&mut self, tab: &SincTable, out: &mut [[f32; 2]]) {
        for o in out.iter_mut() {
            let i = self.pos as usize;
            let frac = self.pos - i as f64;
            let pf = frac * PHASES as f64;
            let p = pf as usize;
            let w = (pf - p as f64) as f32;
            let r0 = &tab.t[p * TAPS..p * TAPS + TAPS];
            let r1 = &tab.t[(p + 1) * TAPS..(p + 1) * TAPS + TAPS];
            let src = &self.hist[i..i + TAPS];
            let (mut l, mut r) = (0.0f32, 0.0f32);
            for k in 0..TAPS {
                let c = r0[k] + (r1[k] - r0[k]) * w;
                l += src[k][0] * c;
                r += src[k][1] * c;
            }
            *o = [l, r];
            self.pos += self.ratio;
        }
        // compact: keep everything from the current integer position on
        let keep_from = self.pos as usize;
        if keep_from > HIST / 2 {
            self.hist.copy_within(keep_from..self.len, 0);
            self.len -= keep_from;
            self.pos -= keep_from as f64;
        }
    }
}

// ---------------------------------------------------------------------------
// Look-ahead limiter: min-filter of the needed gain over L samples, then a
// box filter of the same length, signal delayed by L. The gain is always at
// or below what each peak needs by the time that peak comes out. Release is
// a one-pole (150 ms) on the way back up.
// ---------------------------------------------------------------------------

pub const LOOKAHEAD: usize = 72; // 1.5 ms

pub struct Limiter {
    ceiling: f32,
    delay: Vec<[f32; 2]>,
    need: Vec<f32>,
    minq: Vec<f32>,
    box_sum: f64,
    i: usize,
    g: f32,
    rel: f32,
    pub active_frames: u64,
    pub clamped: u64,
}

impl Limiter {
    pub fn new(ceiling_db: f64) -> Limiter {
        Limiter {
            ceiling: 10f64.powf(ceiling_db / 20.0) as f32,
            delay: vec![[0.0; 2]; LOOKAHEAD],
            need: vec![1.0; LOOKAHEAD],
            minq: vec![1.0; LOOKAHEAD],
            box_sum: LOOKAHEAD as f64,
            i: 0,
            g: 1.0,
            rel: 1.0 - (-1.0 / (0.15 * RATE)).exp() as f32,
            active_frames: 0,
            clamped: 0,
        }
    }

    #[inline]
    pub fn process(&mut self, buf: &mut [[f32; 2]]) {
        for fr in buf.iter_mut() {
            let peak = fr[0].abs().max(fr[1].abs());
            let need = if peak > self.ceiling { self.ceiling / peak } else { 1.0 };
            let i = self.i;
            self.need[i] = need;
            // min over the last L needs (L is small; a plain scan is cheap)
            let mut m = 1.0f32;
            for &x in self.need.iter() {
                if x < m {
                    m = x;
                }
            }
            self.box_sum += (m - self.minq[i]) as f64;
            self.minq[i] = m;
            let target = (self.box_sum / LOOKAHEAD as f64) as f32;
            if target < self.g {
                self.g = target;
            } else {
                self.g += (target - self.g) * self.rel;
            }
            let out = self.delay[i];
            self.delay[i] = *fr;
            self.i = (i + 1) % LOOKAHEAD;
            let mut l = out[0] * self.g;
            let mut r = out[1] * self.g;
            if self.g < 0.999 {
                self.active_frames += 1;
            }
            if l.abs() > 1.0 || r.abs() > 1.0 {
                self.clamped += 1;
                l = l.clamp(-1.0, 1.0);
                r = r.clamp(-1.0, 1.0);
            }
            *fr = [l, r];
        }
    }
}

/// One-pole gain smoother, per sample (~10 ms).
pub struct GainSmoother {
    pub cur: f32,
    coef: f32,
}

impl GainSmoother {
    pub fn new(start: f32) -> GainSmoother {
        GainSmoother { cur: start, coef: 1.0 - (-1.0 / (0.010 * RATE)).exp() as f32 }
    }
    #[inline]
    pub fn apply_add(&mut self, target: f32, src: &[[f32; 2]], dst: &mut [[f32; 2]]) {
        for (s, d) in src.iter().zip(dst.iter_mut()) {
            self.cur += (target - self.cur) * self.coef;
            d[0] += s[0] * self.cur;
            d[1] += s[1] * self.cur;
        }
    }
}
