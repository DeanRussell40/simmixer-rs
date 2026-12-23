//! Applying a changed simmixer.json without restarting: EQ, boost and mic
//! settings go to the audio threads through lock-free mailboxes. Anything
//! that changes which devices are open needs a restart instead.

use crate::config::{Config, MicCfg};
use crate::dsp::Eq;
use crate::engine::ChanStats;
use crate::knobs::gain_for;
use rtrb::{Consumer, Producer};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

pub struct MicUpdate {
    pub cfg: Box<MicCfg>,
    pub eq: Box<Eq>,
}

pub struct Live {
    /// per knob: send a new EQ, and collect replaced ones to free them here
    pub eq: HashMap<u32, (Producer<Box<Eq>>, Consumer<Box<Eq>>)>,
    pub mic: Option<(Producer<MicUpdate>, Consumer<MicUpdate>)>,
    pub boost: Arc<AtomicU64>,
    pub by_knob: HashMap<u32, Arc<ChanStats>>,
    pub percents: Arc<Mutex<HashMap<u32, i32>>>,
    pub names: Arc<Mutex<HashMap<u32, String>>>,
    pub popups: Arc<std::sync::atomic::AtomicBool>,
    pub battery: Arc<std::sync::atomic::AtomicBool>,
}

/// Fields that decide which devices/streams are open.
fn device_key(c: &Config) -> String {
    let chans: Vec<String> = c
        .channels
        .iter()
        .map(|ch| format!("{}|{}|{}", ch.knob, ch.source, ch.direct))
        .collect();
    format!(
        "{}#{}#{:?}#{}#{:?}#{}|{}|{}|{}",
        c.speakers,
        chans.join(";"),
        c.knob_port,
        c.exclusive_out,
        c.period_ms,
        c.mic.on,
        c.mic.source,
        c.mic.out,
        c.mic.nr_mode
    )
}

pub enum Outcome {
    Applied(Vec<String>),
    NeedsRestart,
}

impl Live {
    pub fn apply(&mut self, old: &Config, new: &Config) -> Outcome {
        if device_key(old) != device_key(new) {
            return Outcome::NeedsRestart;
        }
        // free EQs the audio threads have finished with
        for (_, (_, ret)) in self.eq.iter_mut() {
            while ret.pop().is_ok() {}
        }
        if let Some((_, ret)) = self.mic.as_mut() {
            while ret.pop().is_ok() {}
        }
        let mut done = Vec::new();
        for (o, n) in old.channels.iter().zip(&new.channels) {
            if o.eq_gains != n.eq_gains || o.eq_headroom != n.eq_headroom {
                if let Some((tx, _)) = self.eq.get_mut(&n.knob) {
                    if tx.push(Box::new(Eq::new(&n.eq_gains, n.eq_headroom))).is_ok() {
                        done.push(format!("EQ {}", n.name));
                    }
                }
            }
            if o.name != n.name {
                self.names.lock().unwrap().insert(n.knob, n.name.clone());
                done.push(format!("name {}", n.name));
            }
        }
        if (old.boost - new.boost).abs() > 1e-9 {
            self.boost.store(new.boost.to_bits(), Relaxed);
            let pc = self.percents.lock().unwrap();
            for (k, st) in &self.by_knob {
                if let Some(p) = pc.get(k) {
                    st.gain_bits.store(gain_for(*p, new.boost).to_bits(), Relaxed);
                }
            }
            done.push(format!("boost {}", new.boost));
        }
        if old.popups != new.popups {
            self.popups.store(new.popups, Relaxed);
            done.push("popups".into());
        }
        if old.battery != new.battery {
            self.battery.store(new.battery, Relaxed);
            done.push(format!("battery {}", if new.battery { "on" } else { "off" }));
        }
        if mic_changed(&old.mic, &new.mic) {
            if let Some((tx, _)) = self.mic.as_mut() {
                let gains = if new.mic.eq_on { new.mic.eq_gains } else { [0.0; 10] };
                let eq = Box::new(Eq::new(&gains, new.mic.eq_headroom));
                if tx.push(MicUpdate { cfg: Box::new(new.mic.clone()), eq }).is_ok() {
                    done.push("mic".into());
                }
            }
        }
        Outcome::Applied(done)
    }
}

fn mic_changed(a: &MicCfg, b: &MicCfg) -> bool {
    a.hpf != b.hpf
        || a.nr_mix != b.nr_mix
        || a.gate_on != b.gate_on
        || a.gate_db != b.gate_db
        || a.gain_db != b.gain_db
        || a.limiter != b.limiter
        || a.leveller != b.leveller
        || a.bypass != b.bypass
        || a.eq_on != b.eq_on
        || a.eq_gains != b.eq_gains
        || a.eq_headroom != b.eq_headroom
}
