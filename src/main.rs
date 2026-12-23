//! simmixer-engine: native low-latency replacement for SimMixer's audio path.
//! Reads simmixer.json (never writes it). Run it with SimMixer closed.
//!   simmixer-engine.exe [--tap]
//! Log: %USERPROFILE%\simmixer_engine.log (every 30 s)

#![windows_subsystem = "windows"]

mod autostart;
mod battery;
mod config;
mod dsp;
mod engine;
mod glass;
mod knobs;
mod live;
mod mic;
mod settings;
mod ui;
mod updater;
mod volumes;
mod wasapi;
mod watchdog;

use engine::{ChanStats, ChannelDsp, Mixer};
use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use wasapi::{CaptureInfo, RenderInfo, RenderStats, Tap, TAP_BLOCKS, TAP_FRAMES};

pub static TABLE: LazyLock<dsp::SincTable> = LazyLock::new(dsp::SincTable::new);
const MAX_BLOCK: usize = 4800;

fn log_line(path: &std::path::Path, s: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{}  {}", now_hms(), s);
    }
}

fn now_hms() -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let t = unsafe { GetLocalTime() };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}

fn main() {
    if std::env::args().any(|a| a == "--settings") {
        settings::run();
        return;
    }
    let tap_on = std::env::args().any(|a| a == "--tap");
    let windows_start = std::env::args().any(|a| a == autostart::FLAG);
    autostart::upgrade();
    let cfg = match config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config: {e}");
            std::process::exit(1);
        }
    };
    let log = config::home().join("simmixer_engine.log");
    unsafe {
        use windows::Win32::System::Threading::*;
        let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
    }
    LazyLock::force(&TABLE);
    log_line(&log, &format!("start     simmixer-engine {} speakers='{}' boost={} channels={}{}",
        env!("CARGO_PKG_VERSION"), cfg.speakers, cfg.boost, cfg.channels.len(),
        if cfg.duck_on { " (ducking in json is ON but not implemented yet)" } else { "" }));

    let stop = Arc::new(AtomicBool::new(false));
    let mut dsps = Vec::new();
    let mut names = Vec::new();
    let mut stats = Vec::new();
    let mut cinfo = Vec::new();
    let mut by_knob = HashMap::new();
    let mut eq_mail = HashMap::new();
    for c in cfg.channels.iter().filter(|c| !c.direct && !c.source.is_empty()) {
        let st = Arc::new(ChanStats::new(knobs::gain_for(50, cfg.boost)));
        let (prod, cons) = rtrb::RingBuffer::<[f32; 2]>::new(dsp::HIST);
        let info = Arc::new(Mutex::new(CaptureInfo { mode: "starting".into(), period_ms: 0.0 }));
        {
            let (src, st2, info2, stop2) = (c.source.clone(), st.clone(), info.clone(), stop.clone());
            std::thread::Builder::new()
                .name(format!("cap {}", c.name))
                .spawn(move || wasapi::capture_thread(src, prod, st2, info2, stop2))
                .unwrap();
        }
        let (eq_tx, eq_rx) = rtrb::RingBuffer::<Box<dsp::Eq>>::new(4);
        let (ret_tx, ret_rx) = rtrb::RingBuffer::<Box<dsp::Eq>>::new(8);
        eq_mail.insert(c.knob, (eq_tx, ret_rx));
        dsps.push(
            ChannelDsp::new(st.clone(), cons, dsp::Eq::new(&c.eq_gains, c.eq_headroom), MAX_BLOCK)
                .with_eq_mail(engine::EqMail { incoming: eq_rx, retired: ret_tx }),
        );
        names.push(c.name.clone());
        by_knob.insert(c.knob, st.clone());
        stats.push(st);
        cinfo.push(info);
    }
    let mixer = Mixer::new(dsps, MAX_BLOCK);

    // keep each cable fed with silence: its playing end ("... Input") gets a
    // quiet stream of zeros from us, mixed by Windows under iRacing's own
    // sound, so the cable never stops and restarts between bursts of chat
    if cfg.keep_fed {
        let mut fed_info = Vec::new();
        for c in cfg.channels.iter().filter(|c| !c.direct && c.source.to_uppercase().contains("CABLE")) {
            let play_end = wasapi::partner_render(&c.source).unwrap_or_else(|| c.source.replace("Output", "Input"));
            let info = Arc::new(Mutex::new(RenderInfo { mode: "starting".into() }));
            let fill = Box::new(|out: &mut [[f32; 2]]| {
                for fr in out.iter_mut() {
                    *fr = [0.0; 2];
                }
            });
            let (dev, i2, s2) = (play_end.clone(), info.clone(), stop.clone());
            std::thread::Builder::new()
                .name(format!("feed {}", c.name))
                .spawn(move || wasapi::simple_render_thread(dev, fill, i2, s2))
                .unwrap();
            fed_info.push((c.name.clone(), play_end, info));
        }
        let l2 = log.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(4));
            for (n, dev, i) in &fed_info {
                log_line(&l2, &format!("opened    silence feed {n} -> '{dev}': {}", i.lock().unwrap().mode));
            }
        });
    } else {
        log_line(&log, "feed      cables not fed (keep_cables_fed false)");
    }

    // mic clean-up: G733 mic -> chain -> CABLE-D Input
    let mic_info = Arc::new(Mutex::new(RenderInfo { mode: "off".into() }));
    let mic_levels = Arc::new(Mutex::new((0.0f32, 0.0f32)));
    let mic_heard = Arc::new(AtomicBool::new(false));
    let mic_on = cfg.mic.on && !cfg.mic.source.is_empty();
    // the end of the cable that iRacing, Discord and co. record from
    let mic_listen = cfg.mic.out.replace("Input", "Output");
    let mut mic_mail = None;
    if mic_on {
        let (mtx, mut mrx) = rtrb::RingBuffer::<live::MicUpdate>::new(4);
        let (mut rtx, rrx) = rtrb::RingBuffer::<live::MicUpdate>::new(8);
        mic_mail = Some((mtx, rrx));
        let mut mic_retiring: Option<live::MicUpdate> = None;
        let st = Arc::new(ChanStats::new(1.0));
        let (prod, cons) = rtrb::RingBuffer::<[f32; 2]>::new(dsp::HIST);
        let info = Arc::new(Mutex::new(CaptureInfo { mode: "starting".into(), period_ms: 0.0 }));
        {
            let (src, st2, info2, stop2) = (cfg.mic.source.clone(), st.clone(), info.clone(), stop.clone());
            std::thread::Builder::new()
                .name("cap mic".into())
                .spawn(move || wasapi::capture_thread(src, prod, st2, info2, stop2))
                .unwrap();
        }
        let mut cush = ChannelDsp::new(st.clone(), cons, dsp::Eq::new(&[0.0; 10], false), mic::CHUNK);
        let mut chain = mic::MicChain::new(&cfg.mic);
        let mut fifo: std::collections::VecDeque<f32> = std::collections::VecDeque::with_capacity(20000);
        let mut tmp = vec![[0.0f32; 2]; mic::CHUNK];
        let levels = mic_levels.clone();
        let heard = mic_heard.clone();
        let fill = Box::new(move |out: &mut [[f32; 2]]| {
            // new mic settings from the settings window; old ones go back
            if let Some(old) = mic_retiring.take() {
                if let Err(rtrb::PushError::Full(o)) = rtx.push(old) {
                    mic_retiring = Some(o);
                }
            }
            if mic_retiring.is_none() {
                if let Ok(u) = mrx.pop() {
                    let (c, e) = chain.swap(u.cfg, u.eq);
                    mic_retiring = Some(live::MicUpdate { cfg: c, eq: e });
                }
            }
            while fifo.len() < out.len() {
                for fr in tmp.iter_mut() {
                    *fr = [0.0; 2];
                }
                cush.render_add(&mut tmp, mic::CHUNK);
                let mut x = [0.0f32; mic::CHUNK];
                for (v, fr) in x.iter_mut().zip(tmp.iter()) {
                    *v = 0.5 * (fr[0] + fr[1]);
                }
                chain.process(&mut x);
                if chain.level_in > mic::SilenceWatch::FLOOR {
                    heard.store(true, Relaxed);
                }
                fifo.extend(x.iter());
            }
            for fr in out.iter_mut() {
                let v = fifo.pop_front().unwrap_or(0.0);
                *fr = [v, v];
            }
            if let Ok(mut l) = levels.try_lock() {
                *l = (chain.level_in, chain.level_out);
            }
        });
        let (dev, i2, s2) = (cfg.mic.out.clone(), mic_info.clone(), stop.clone());
        std::thread::Builder::new()
            .name("mic out".into())
            .spawn(move || wasapi::simple_render_thread(dev, fill, i2, s2))
            .unwrap();
        names.push("Mic".into());
        stats.push(st);
        cinfo.push(info);
    }
    let rst = Arc::new(RenderStats::default());
    let rinfo = Arc::new(Mutex::new(RenderInfo { mode: "starting".into() }));
    let tap = if tap_on {
        Some(Arc::new(Mutex::new(Tap {
            buf: vec![0.0; TAP_FRAMES],
            blocks: vec![(0, 0.0); TAP_BLOCKS],
            pos: Default::default(),
            nblocks: Default::default(),
        })))
    } else {
        None
    };
    {
        let (spk, per, ex, r2, i2, t2, s2) =
            (cfg.speakers.clone(), cfg.period_ms, cfg.exclusive_out, rst.clone(), rinfo.clone(), tap.clone(), stop.clone());
        std::thread::Builder::new()
            .name("render".into())
            .spawn(move || wasapi::render_thread(spk, per, ex, mixer, r2, i2, t2, s2))
            .unwrap();
    }
    let kstatus = Arc::new(Mutex::new(String::from("no knob port in json")));
    let percents = Arc::new(Mutex::new(HashMap::new()));
    let last_change = Arc::new(Mutex::new(None));
    let boost = Arc::new(std::sync::atomic::AtomicU64::new(cfg.boost.to_bits()));
    let live = live::Live {
        eq: eq_mail,
        mic: mic_mail,
        boost: boost.clone(),
        by_knob: by_knob.clone(),
        percents: percents.clone(),
        names: Arc::new(Mutex::new(cfg.channels.iter().filter(|c| !c.direct).map(|c| (c.knob, c.name.clone())).collect())),
        popups: Arc::new(AtomicBool::new(cfg.popups)),
        battery: Arc::new(AtomicBool::new(cfg.battery)),
    };
    if let Some(port) = cfg.knob_port.clone() {
        let (ks, pc, lc, boost) = (kstatus.clone(), percents.clone(), last_change.clone(), boost.clone());
        std::thread::Builder::new()
            .name("knobs".into())
            .spawn(move || knobs::knob_thread(port, by_knob, boost, ks, pc, lc))
            .unwrap();
    }
    if let Some(t) = tap.clone() {
        std::thread::spawn(move || tap_server(t));
    }
    let vstatus = Arc::new(Mutex::new(String::from("checking default output")));
    {
        let (spk, vs, s2) = (cfg.speakers.clone(), vstatus.clone(), stop.clone());
        std::thread::Builder::new()
            .name("volumes".into())
            .spawn(move || volumes::volume_thread(spk, vs, s2))
            .unwrap();
    }

    let headset_battery = battery::Shared::default();
    {
        let in_use = battery::is_g733(&cfg.speakers) || (mic_on && battery::is_g733(&cfg.mic.source));
        let (on, shown, s2, l2) = (live.battery.clone(), headset_battery.clone(), stop.clone(), log.clone());
        std::thread::Builder::new()
            .name("battery".into())
            .spawn(move || battery::battery_thread(in_use, on, shown, s2, move |m| log_line(&l2, m)))
            .unwrap();
    }

    let ui_state = Arc::new(ui::UiState {
        names: live.names.clone(),
        percents: percents.clone(),
        last_change,
        popups: live.popups.clone(),
        status: vstatus.clone(),
        battery: headset_battery.clone(),
        log_path: log.clone(),
        restart: {
            let (s2, l2) = (stop.clone(), log.clone());
            Box::new(move || {
                log_line(&l2, "update    restarting into the installed version");
                restart_self(&s2)
            })
        },
    });
    {
        // live state for the settings window, four times a second
        let st = StatusSources {
            names: live.names.clone(),
            levels: live.by_knob.clone(),
            percents: percents.clone(),
            rinfo: rinfo.clone(),
            vstatus: vstatus.clone(),
            cinfo: names.iter().cloned().zip(cinfo.iter().cloned()).collect(),
            mic_levels: mic_levels.clone(),
            mic_heard: mic_on.then(|| mic_heard.clone()),
            mic_listen,
            rst: rst.clone(),
            battery: headset_battery,
            log: log.clone(),
        };
        std::thread::Builder::new().name("status".into()).spawn(move || status_loop(st)).unwrap();
    }
    if windows_start && !tap_on {
        let (s2, l2) = (stop.clone(), log.clone());
        std::thread::Builder::new()
            .name("updater".into())
            .spawn(move || updater::update_at_start(move |m| log_line(&l2, m), move || restart_self(&s2)))
            .unwrap();
    }
    {
        let (s2, l2) = (stop.clone(), log.clone());
        std::thread::Builder::new()
            .name("json watch".into())
            .spawn(move || watch_config(s2, l2, cfg, live))
            .unwrap();
    }
    std::thread::Builder::new()
        .name("stats".into())
        .spawn(move || stats_loop(log, names, cinfo, stats, rst, rinfo, kstatus, percents, mic_info, mic_levels, vstatus))
        .unwrap();
    ui::run(ui_state);
}

/// Stop the audio, start a fresh copy of the (possibly just updated) exe,
/// and let the UI remove the tray icon and exit. About half a second of
/// silence.
fn restart_self(stop: &AtomicBool) {
    stop.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(400));
    let args: Vec<String> = std::env::args().skip(1).filter(|a| a != autostart::FLAG).collect();
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).args(args).spawn();
    }
    ui::request_quit();
}

struct StatusSources {
    names: Arc<Mutex<HashMap<u32, String>>>,
    levels: HashMap<u32, Arc<ChanStats>>,
    percents: Arc<Mutex<HashMap<u32, i32>>>,
    rinfo: Arc<Mutex<RenderInfo>>,
    vstatus: Arc<Mutex<String>>,
    cinfo: Vec<(String, Arc<Mutex<CaptureInfo>>)>,
    mic_levels: Arc<Mutex<(f32, f32)>>,
    /// set by the mic thread when it hears anything; None when the mic is off
    mic_heard: Option<Arc<AtomicBool>>,
    mic_listen: String,
    rst: Arc<RenderStats>,
    battery: battery::Shared,
    log: std::path::PathBuf,
}

/// %USERPROFILE%\simmixer_engine_status.json for the settings window: knob
/// percents, live levels (peak-hold with decay), output mode, and the first
/// problem worth showing (or "Everything's working").
fn status_loop(s: StatusSources) {
    let path = config::home().join("simmixer_engine_status.json");
    let tmp = path.with_extension("json.tmp");
    let mut hold: HashMap<u32, f32> = HashMap::new();
    let mut last_starves: HashMap<u32, u64> = HashMap::new();
    let mut recent_starve_until = std::time::Instant::now();
    let started = std::time::Instant::now();
    let mut mic_watch = mic::SilenceWatch::default();
    let mut mic_silent = false;
    let mut mic_in_use = false;
    let mut ticks = 0u32;
    let mut repairs = [0u64; 3];
    wasapi::com_init();
    const TICK: Duration = Duration::from_millis(250);
    loop {
        std::thread::sleep(TICK);
        let names = s.names.lock().unwrap().clone();
        let pc = s.percents.lock().unwrap().clone();
        let mut chans = Vec::new();
        let mut keys: Vec<_> = names.keys().copied().collect();
        keys.sort();
        for k in keys {
            let (lvl, starves) = match s.levels.get(&k) {
                Some(st) => (f32::from_bits(st.level_bits.swap(0, Relaxed)), st.starves.load(Relaxed)),
                None => (0.0, 0),
            };
            let h = hold.entry(k).or_insert(0.0);
            *h = lvl.max(*h * 0.7);
            // the first seconds are buffers filling, not dropouts worth showing;
            // and a gap on a silent channel (idle chat cable) is inaudible, so
            // only warn if the channel had sound (as simmixer.pyw's SILENT_AFTER)
            let audible = *h > 0.003;
            if started.elapsed() > Duration::from_secs(15) && audible && starves > *last_starves.get(&k).unwrap_or(&starves) {
                recent_starve_until = std::time::Instant::now() + Duration::from_secs(10);
            }
            last_starves.insert(k, starves);
            chans.push(serde_json::json!({
                "knob": k, "name": names[&k], "percent": pc.get(&k),
                "level_db": if *h > 1e-5 { (20.0 * h.log10()).max(-60.0) } else { -60.0 },
                "starves": starves,
                "silent_starves": s.levels.get(&k).map(|st| st.silent_starves.load(Relaxed)).unwrap_or(0),
            }));
        }
        let mode = s.rinfo.lock().unwrap().mode.clone();
        let vol = s.vstatus.lock().unwrap().clone();
        let mut problem: Option<String> = None;
        if mode.starts_with("error") || mode == "starting" {
            problem = Some(format!("Headset: {mode}"));
        }
        for (n, i) in &s.cinfo {
            let m = i.lock().unwrap().mode.clone();
            if problem.is_none() && m.starts_with("error") {
                problem = Some(format!("{n}: {m}"));
            }
        }
        if problem.is_none() && vol.starts_with("WARNING") {
            problem = Some(vol.trim_start_matches("WARNING ").to_string());
        }
        if problem.is_none() && std::time::Instant::now() < recent_starve_until {
            problem = Some("A channel just ran short of audio (dropout)".into());
        }
        if let Some(h) = &s.mic_heard {
            if ticks % 8 == 0 {
                mic_in_use = wasapi::recorded_by_others(&s.mic_listen).unwrap_or(false);
            }
            ticks = ticks.wrapping_add(1);
            let silent = mic_watch.tick(h.swap(false, Relaxed), mic_in_use, TICK);
            if silent != mic_silent {
                mic_silent = silent;
                log_line(&s.log, if silent {
                    "mic       WARNING an app is using the mic but it sends no sound at all - muted, unplugged or headset off?"
                } else {
                    "mic       silent-mic warning cleared"
                });
            }
            if problem.is_none() && silent {
                problem = Some("Your mic is silent - check its mute button".into());
            }
        }
        let r = [&s.rst.topped_up, &s.rst.restarted, &s.rst.reopened].map(|c| c.load(Relaxed));
        for (i, what) in ["wrote the missing buffer", "restarted it", "reopened the device"].iter().enumerate() {
            if r[i] > repairs[i] {
                log_line(&s.log, &format!("output    slowed down; {what} ({} times so far)", r[i]));
            }
        }
        repairs = r;
        let (mi, mo) = *s.mic_levels.lock().unwrap();
        let battery = *s.battery.lock().unwrap();
        let v = serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "pid": std::process::id(),
            "time": wasapi::qpc_secs(),
            "ok": problem.is_none(),
            "status": problem.unwrap_or_else(|| "Everything's working".into()),
            "output": mode,
            "period_ms": s.rst.period_us.load(Relaxed) as f64 / 1000.0,
            "channels": chans,
            "mic": {"in": mi, "out": mo, "on": s.mic_heard.is_some(), "silent": mic_silent},
            "volumes": vol,
            "battery": battery.map(battery::Battery::json),
        });
        if std::fs::write(&tmp, v.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// When simmixer.json changes (and parses), restart the whole engine with the
/// new settings: stop the audio threads, start a fresh copy of ourselves,
/// then let the UI remove the tray icon and exit. Audio gap ~0.5 s, like
/// pressing Apply in the Python app.
fn watch_config(stop: Arc<AtomicBool>, log: std::path::PathBuf, mut current: config::Config, mut live: live::Live) {
    let path = config::home().join("simmixer.json");
    let mtime = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut seen = mtime(&path);
    loop {
        std::thread::sleep(Duration::from_millis(150));
        let now = mtime(&path);
        if now == seen || now.is_none() {
            continue;
        }
        seen = now;
        // never act on a half-written file
        std::thread::sleep(Duration::from_millis(60));
        let new = match config::load() {
            Ok(c) => c,
            Err(e) => {
                log_line(&log, &format!("config    simmixer.json changed but can't be read ({e}); keeping current settings"));
                continue;
            }
        };
        match live.apply(&current, &new) {
            live::Outcome::Applied(what) => {
                if !what.is_empty() {
                    log_line(&log, &format!("config    applied live: {}", what.join(", ")));
                }
                current = new;
                continue;
            }
            live::Outcome::NeedsRestart => {}
        }
        log_line(&log, "config    devices changed in simmixer.json - restarting with the new settings");
        restart_self(&stop);
        return;
    }
}

#[allow(clippy::too_many_arguments)]
fn stats_loop(
    log: std::path::PathBuf,
    names: Vec<String>,
    cinfo: Vec<Arc<Mutex<CaptureInfo>>>,
    stats: Vec<Arc<ChanStats>>,
    rst: Arc<RenderStats>,
    rinfo: Arc<Mutex<RenderInfo>>,
    kstatus: Arc<Mutex<String>>,
    percents: Arc<Mutex<HashMap<u32, i32>>>,
    mic_info: Arc<Mutex<RenderInfo>>,
    mic_levels: Arc<Mutex<(f32, f32)>>,
    vstatus: Arc<Mutex<String>>,
) {
    // opening report, then stats every 30 s
    std::thread::sleep(Duration::from_secs(3));
    log_line(&log, &format!("opened    output {}", rinfo.lock().unwrap().mode));
    for (n, i) in names.iter().zip(&cinfo) {
        let i = i.lock().unwrap();
        log_line(&log, &format!("opened    capture {n}: {} period {:.2} ms", i.mode, i.period_ms));
    }
    log_line(&log, &format!("knobs     {}", kstatus.lock().unwrap()));
    log_line(&log, &format!("opened    mic out {}", mic_info.lock().unwrap().mode));
    let mut prev: Vec<[u64; 7]> = vec![[0; 7]; stats.len()];
    let mut rprev = [0u64; 5];
    let mut t_prev = wasapi::qpc_secs();
    loop {
        std::thread::sleep(Duration::from_secs(30));
        let t = wasapi::qpc_secs();
        let dt = t - t_prev;
        t_prev = t;
        let mut parts = Vec::new();
        for (i, st) in stats.iter().enumerate() {
            let cur = [
                st.frames_in.load(Relaxed),
                st.packets.load(Relaxed),
                st.starves.load(Relaxed),
                st.overflow.load(Relaxed),
                st.late_20ms.load(Relaxed),
                st.fast_trims.load(Relaxed),
                st.silent_blocks.load(Relaxed),
            ];
            let d: Vec<u64> = cur.iter().zip(prev[i].iter()).map(|(a, b)| a - b).collect();
            prev[i] = cur;
            let fs = st.fill_sum.swap(0, Relaxed) as f64;
            let fnn = st.fill_n.swap(0, Relaxed).max(1) as f64;
            let fmin = st.fill_min.swap(u64::MAX, Relaxed);
            let worst = st.worst_gap_us.swap(0, Relaxed);
            let pk = f32::from_bits(st.peak_bits.swap(0, Relaxed));
            parts.push(format!(
                "{}: {:.0} frames/s in, worst gap {:.1} ms, late>20ms {}, starves {} (+{} silent), overflow {}, ratio {:+} ppm, cushion avg {:.1} ms min {} ms, margin {:.1} ms, fast trims {}, peak {:.2}",
                names[i], d[0] as f64 / dt, worst as f64 / 1000.0, d[4], d[2], st.silent_starves.load(Relaxed), d[3],
                st.ratio_ppm.load(Relaxed), fs / fnn / 48.0,
                if fmin == u64::MAX { "-".to_string() } else { format!("{:.1}", fmin as f64 / 48.0) },
                st.margin_frames.load(Relaxed) as f64 / 48.0, d[5], pk
            ));
        }
        log_line(&log, &format!("feed      {}", parts.join(" | ")));
        let rc = [
            rst.callbacks.load(Relaxed),
            rst.over_half.load(Relaxed),
            rst.late_events.load(Relaxed),
            rst.limiter_frames.load(Relaxed),
            rst.clamped.load(Relaxed),
        ];
        let d: Vec<u64> = rc.iter().zip(rprev.iter()).map(|(a, b)| a - b).collect();
        rprev = rc;
        let worst = rst.worst_us.swap(0, Relaxed);
        log_line(&log, &format!(
            "output    {} callbacks, worst {:.2} ms of {:.2} ms period, over half {}, late events {}, limiter {:.1} ms active, clamped {} | {}",
            d[0], worst as f64 / 1000.0, rst.period_us.load(Relaxed) as f64 / 1000.0, d[1], d[2],
            d[3] as f64 / 48.0, d[4], rinfo.lock().unwrap().mode
        ));
        let pc = percents.lock().unwrap();
        log_line(&log, &format!("knobs     {} {:?}", kstatus.lock().unwrap(), *pc));
        let (li, lo) = *mic_levels.lock().unwrap();
        log_line(&log, &format!("mic       {} | peak in {:.3} out {:.3}", mic_info.lock().unwrap().mode, li, lo));
        log_line(&log, &format!("volumes   {}", vstatus.lock().unwrap()));
    }
}

/// Test hook: when tap_req.txt appears, write the last N seconds of output
/// (left channel) and the per-block DAC times to tap_engine.bin.
fn tap_server(tap: Arc<Mutex<Tap>>) {
    let dir = config::home().join("Downloads").join("simmixer_tests");
    let req = dir.join("tap_req.txt");
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let Ok(s) = std::fs::read_to_string(&req) else { continue };
        let _ = std::fs::remove_file(&req);
        let secs: f64 = s.trim().parse().unwrap_or(60.0);
        let (x, start, blocks) = {
            let t = tap.lock().unwrap();
            let end = t.pos.load(Relaxed) as usize;
            let n = ((secs * 48000.0) as usize).min(end).min(TAP_FRAMES - 48000);
            let start = end - n;
            let x: Vec<f32> = (start..end).map(|i| t.buf[i % TAP_FRAMES]).collect();
            let nb = t.nblocks.load(Relaxed) as usize;
            let first = nb.saturating_sub(TAP_BLOCKS - 10);
            let b: Vec<(u64, f64)> = (first..nb)
                .map(|i| t.blocks[i % TAP_BLOCKS])
                .filter(|b| b.0 as usize + 4800 >= start)
                .collect();
            (x, start, b)
        };
        let mut out = Vec::with_capacity(24 + x.len() * 4 + blocks.len() * 16);
        out.extend_from_slice(&(start as u64).to_le_bytes());
        out.extend_from_slice(&(x.len() as u64).to_le_bytes());
        out.extend_from_slice(&(blocks.len() as u64).to_le_bytes());
        for v in &x {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for (p, d) in &blocks {
            out.extend_from_slice(&(*p as f64).to_le_bytes());
            out.extend_from_slice(&d.to_le_bytes());
        }
        let tmp = dir.join("tap_engine.tmp");
        if std::fs::write(&tmp, &out).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join("tap_engine.bin"));
        }
    }
}
