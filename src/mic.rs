//! Mic clean-up, ported from simmixer.pyw's MicProcessor._chain. Runs on
//! 10 ms (480-sample) chunks like the Python version:
//! high-pass 80 Hz -> RNNoise -> EQ -> gate -> leveller -> gain -> limiter.

use crate::config::MicCfg;
use crate::dsp::{Eq, RATE};
use nnnoiseless::DenoiseState;
use std::time::Duration;

pub const CHUNK: usize = 480;

/// 2nd-order Butterworth high-pass (same as scipy butter(2, 80, 'highpass')).
struct Hpf {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Hpf {
    fn new(f0: f64) -> Hpf {
        let w0 = 2.0 * std::f64::consts::PI * f0 / RATE;
        let al = w0.sin() / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
        let c = w0.cos();
        let a0 = 1.0 + al;
        Hpf {
            b0: (1.0 + c) / 2.0 / a0,
            b1: -(1.0 + c) / a0,
            b2: (1.0 + c) / 2.0 / a0,
            a1: -2.0 * c / a0,
            a2: (1.0 - al) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }
    fn run(&mut self, x: &mut [f32]) {
        for v in x.iter_mut() {
            let i = *v as f64;
            let y = self.b0 * i + self.z1;
            self.z1 = self.b1 * i - self.a1 * y + self.z2;
            self.z2 = self.b2 * i - self.a2 * y;
            *v = y as f32;
        }
    }
}

/// Gentle voice compressor (Leveller in simmixer.pyw).
struct Leveller {
    env_db: f64,
    gain: f64,
}

impl Leveller {
    const THRESH_DB: f64 = -22.0;
    const RATIO: f64 = 2.5;
    const KNEE_DB: f64 = 8.0;
    const ATTACK: f64 = 0.010;
    const RELEASE: f64 = 0.220;
    const MAKEUP_DB: f64 = 3.0;

    fn process(&mut self, x: &mut [f32], open_frac: f64) {
        let n = x.len();
        let rms = (x.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / n as f64).sqrt() + 1e-9;
        let lvl = 20.0 * rms.log10();
        let dt = n as f64 / RATE;
        let tau = if lvl > self.env_db { Self::ATTACK } else { Self::RELEASE };
        self.env_db += (lvl - self.env_db) * (1.0 - (-dt / tau).exp());
        let over = self.env_db - Self::THRESH_DB;
        let k = Self::KNEE_DB;
        let slope = 1.0 - 1.0 / Self::RATIO;
        let gr = if over <= -k / 2.0 {
            0.0
        } else if over >= k / 2.0 {
            over * slope
        } else {
            slope * (over + k / 2.0).powi(2) / (2.0 * k)
        };
        let new = 10f64.powf((-gr + Self::MAKEUP_DB * open_frac.clamp(0.0, 1.0)) / 20.0);
        ramp(x, self.gain, new);
        self.gain = new;
    }
}

fn ramp(x: &mut [f32], from: f64, to: f64) {
    let n = x.len();
    if (to - from).abs() < 1e-4 {
        for v in x.iter_mut() {
            *v = (*v as f64 * to) as f32;
        }
        return;
    }
    // np.linspace(from, to, n): first sample gets `from`, last gets `to`
    for (i, v) in x.iter_mut().enumerate() {
        let g = if n > 1 { from + (to - from) * i as f64 / (n - 1) as f64 } else { to };
        *v = (*v as f64 * g) as f32;
    }
}

pub struct MicChain {
    cfg: Box<MicCfg>,
    hpf: Hpf,
    nr: Option<Box<DenoiseState<'static>>>,
    dry: [[f32; CHUNK]; 2], // RNNoise output trails its input by two frames
    eq: Box<Eq>,
    eq_buf: Vec<[f32; 2]>,
    gate_gain: f64,
    gate_open: bool,
    hold: i32,
    lev: Leveller,
    lim_gain: f64,
    pub level_in: f32,
    pub level_out: f32,
}

impl MicChain {
    pub fn new(cfg: &MicCfg) -> MicChain {
        let nr = if cfg.nr_mode == "neural" { Some(DenoiseState::new()) } else { None };
        let gains = if cfg.eq_on { cfg.eq_gains } else { [0.0; 10] };
        MicChain {
            cfg: Box::new(cfg.clone()),
            hpf: Hpf::new(80.0),
            nr,
            dry: [[0.0; CHUNK]; 2],
            eq: Box::new(Eq::new(&gains, cfg.eq_headroom)),
            eq_buf: vec![[0.0; 2]; CHUNK],
            gate_gain: 1.0,
            gate_open: true,
            hold: 0,
            lev: Leveller { env_db: -90.0, gain: 1.0 },
            lim_gain: 1.0,
            level_in: 0.0,
            level_out: 0.0,
        }
    }

    /// Take new settings (built off the audio thread); returns the old ones
    /// so they can be freed elsewhere.
    pub fn swap(&mut self, cfg: Box<MicCfg>, eq: Box<Eq>) -> (Box<MicCfg>, Box<Eq>) {
        let old_cfg = std::mem::replace(&mut self.cfg, cfg);
        let old_eq = std::mem::replace(&mut self.eq, eq);
        (old_cfg, old_eq)
    }

    /// One 480-sample chunk, in place.
    pub fn process(&mut self, x: &mut [f32; CHUNK]) {
        self.level_in = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let c = &self.cfg;
        if !c.bypass {
            if c.hpf {
                self.hpf.run(x);
            }
            if let Some(nr) = self.nr.as_mut() {
                let mix = (c.nr_mix / 100.0).clamp(0.0, 1.0) as f32;
                let mut inp = [0.0f32; CHUNK];
                let mut out = [0.0f32; CHUNK];
                for (d, s) in inp.iter_mut().zip(x.iter()) {
                    *d = *s * 32768.0;
                }
                nr.process_frame(&mut out, &inp);
                let dry = self.dry[0];
                self.dry[0] = self.dry[1];
                self.dry[1] = *x;
                for i in 0..CHUNK {
                    let wet = out[i] / 32768.0;
                    x[i] = if mix >= 0.999 { wet } else { wet * mix + dry[i] * (1.0 - mix) };
                }
            }
            if self.eq.active {
                for (b, v) in self.eq_buf.iter_mut().zip(x.iter()) {
                    *b = [*v, *v];
                }
                self.eq.process(&mut self.eq_buf);
                for (v, b) in x.iter_mut().zip(self.eq_buf.iter()) {
                    *v = b[0];
                }
            }
            let frames = CHUNK as f64;
            // gate: closes to -30 dB (0.03), not silence; 150 ms hold
            let mut target = 1.0;
            if c.gate_on {
                let rms = (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / frames).sqrt() + 1e-9;
                let db = 20.0 * rms.log10();
                let thr = c.gate_db;
                if db > thr || (self.gate_open && db > thr - 4.0) {
                    self.hold = (0.15 * RATE / frames) as i32;
                    self.gate_open = true;
                } else if self.hold > 0 {
                    self.hold -= 1;
                } else {
                    self.gate_open = false;
                }
                target = if self.gate_open { 1.0 } else { 0.03 };
            }
            let cur = self.gate_gain;
            let lim = frames / (0.15 * RATE);
            let new = cur + (target - cur).clamp(-lim, 1.0);
            ramp(x, cur, new);
            self.gate_gain = new;
            if c.leveller {
                self.lev.process(x, (self.gate_gain - 0.03) / 0.97);
            }
            let gain = 10f64.powf(c.gain_db / 20.0) as f32;
            for v in x.iter_mut() {
                *v *= gain;
            }
            if c.limiter {
                let peak = x.iter().fold(0.0f32, |m, v| m.max(v.abs())) as f64 + 1e-9;
                let g_new = if peak * self.lim_gain > 0.89 {
                    (0.89 / peak).min(1.0)
                } else {
                    (self.lim_gain + frames / (0.3 * RATE)).min(1.0)
                };
                ramp(x, self.lim_gain, g_new);
                self.lim_gain = g_new;
            }
        }
        for v in x.iter_mut() {
            *v = v.clamp(-0.98, 0.98);
        }
        self.level_out = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    }
}

/// Spots a mic that sends nothing at all (muted, boom loose, headset off).
/// The G733 gates to exact zeros whenever nobody talks, so silence is normal
/// for minutes at a time in a race: warn after a minute if nothing has been
/// heard since start, but only after five once the mic has worked. Only time
/// with an app recording the mic counts, so an unused headset never warns.
#[derive(Default)]
pub struct SilenceWatch {
    heard: bool,
    quiet: Duration,
}

impl SilenceWatch {
    /// About 3 steps of 16-bit audio: only true digital silence is below it.
    pub const FLOOR: f32 = 1e-4;
    const NEVER_HEARD: Duration = Duration::from_secs(60);
    const WENT_QUIET: Duration = Duration::from_secs(300);

    /// `sound`: anything above FLOOR since the last call, `dt` ago; `in_use`:
    /// an app is recording the cleaned mic. Returns whether to warn; any
    /// sound clears it at once.
    pub fn tick(&mut self, sound: bool, in_use: bool, dt: Duration) -> bool {
        if sound {
            self.heard = true;
            self.quiet = Duration::ZERO;
        } else if in_use {
            self.quiet += dt;
        }
        in_use && self.quiet >= if self.heard { Self::WENT_QUIET } else { Self::NEVER_HEARD }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> MicCfg {
        MicCfg {
            on: true,
            source: String::new(),
            out: String::new(),
            hpf: true,
            nr_mode: "neural".into(),
            nr_mix: 100.0,
            gate_on: true,
            gate_db: -64.0,
            gain_db: 6.0,
            limiter: true,
            leveller: true,
            bypass: false,
            eq_on: true,
            eq_gains: [0.0, 0.0, 3.0, 2.0, 0.0, 1.0, 2.0, 1.0, -2.0, -4.0],
            eq_headroom: false,
        }
    }

    #[test]
    fn silence_stays_quiet_and_loud_is_limited() {
        let mut m = MicChain::new(&cfg());
        let mut x = [0.0f32; CHUNK];
        for _ in 0..50 {
            m.process(&mut x);
        }
        assert!(m.level_out < 1e-3);
        // a loud 300 Hz tone must come out bounded by the limiter / clip
        let mut ph = 0.0f64;
        let mut worst = 0.0f32;
        for _ in 0..100 {
            for v in x.iter_mut() {
                *v = (0.9 * ph.sin()) as f32;
                ph += 2.0 * std::f64::consts::PI * 300.0 / RATE;
            }
            m.process(&mut x);
            worst = worst.max(m.level_out);
        }
        assert!(worst <= 0.98 + 1e-6);
    }

    #[test]
    fn silent_mic_warns_but_pauses_do_not() {
        let s = Duration::from_secs(1);
        let run = |w: &mut SilenceWatch, n: u32| (0..n).map(|_| w.tick(false, true, s)).last().unwrap();
        let mut w = SilenceWatch::default();
        assert!((0..9999).all(|_| !w.tick(false, false, s))); // nobody is using the mic
        assert!(!run(&mut w, 59));
        assert!(run(&mut w, 1)); // never heard: a minute
        assert!(!w.tick(false, false, s)); // the app let go
        assert!(w.tick(false, true, s));
        assert!(!w.tick(true, true, s)); // one word clears it
        assert!(!run(&mut w, 299)); // a long quiet stint is normal
        assert!(run(&mut w, 1));
        assert!(!w.tick(true, true, s));
    }

    #[test]
    fn hpf_kills_dc() {
        let mut h = Hpf::new(80.0);
        let mut x = [1.0f32; 48000];
        h.run(&mut x);
        assert!(x[47999].abs() < 1e-3);
    }
}
