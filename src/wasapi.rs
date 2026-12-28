//! WASAPI plumbing: find endpoints by name, event-driven capture and render.

use crate::engine::{ChanStats, Mixer};
use crate::watchdog::{OwnQueue, Repair, Tick, Watchdog};
use rtrb::Producer;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use windows::core::{Interface, GUID, HSTRING};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::*;

pub const RATE: u32 = 48000;
const SUB_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUB_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const E_NOT_ALIGNED: i32 = 0x88890019u32 as i32;

pub fn qpc_secs() -> f64 {
    let mut c = 0i64;
    let mut f = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    c as f64 / f as f64
}

pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

/// Run the calling thread under MMCSS "Pro Audio" at critical priority.
pub fn mmcss() -> Option<HANDLE> {
    unsafe {
        let mut idx = 0u32;
        let h = AvSetMmThreadCharacteristicsW(&HSTRING::from("Pro Audio"), &mut idx).ok()?;
        let _ = AvSetMmThreadPriority(h, AVRT_PRIORITY_CRITICAL);
        Some(h)
    }
}

/// The words that identify a device independent of its driver: the model
/// ("g733", "g560", "cable-b"...) plus the endpoint type, with Windows'
/// "2- " instance numbers and vendor wording dropped. Logitech's driver
/// (installed with G HUB) and Windows' generic USB driver name the same
/// device slightly differently, so an exact name can stop matching.
fn name_key(name: &str) -> (Vec<String>, Option<&'static str>) {
    let l = name.to_lowercase();
    let kind = ["speakers", "headphones", "headset earphone", "microphone", "headset microphone", "line", "cable"]
        .into_iter()
        .find(|k| l.contains(k))
        .map(|k| match k {
            "headset earphone" | "headphones" | "speakers" => "out",
            "headset microphone" | "microphone" => "mic",
            _ => "other",
        });
    let models = l
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|w| w.len() >= 3 && w.chars().any(|c| c.is_ascii_digit()) && w.chars().any(|c| c.is_ascii_alphabetic()))
        .map(|w| w.to_string())
        .collect();
    (models, kind)
}

pub fn find_device(name: &str, render: bool) -> windows::core::Result<(IMMDevice, String)> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let flow = if render { eRender } else { eCapture };
        let coll = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        let want = name.trim().to_lowercase();
        let mut all = Vec::new();
        for i in 0..coll.GetCount()? {
            let d = coll.Item(i)?;
            let st = d.OpenPropertyStore(STGM_READ)?;
            let pv = st.GetValue(&PKEY_Device_FriendlyName)?;
            let fname = pv.to_string();
            if fname.to_lowercase().starts_with(&want) {
                return Ok((d, fname));
            }
            all.push((d, fname));
        }
        // no exact match: same model words (and same kind when known), but
        // only if exactly one device qualifies, so we never guess between two
        let (models, kind) = name_key(name);
        if !models.is_empty() {
            let hits: Vec<_> = all
                .into_iter()
                .filter(|(_, f)| {
                    let (m, k) = name_key(f);
                    models.iter().all(|w| m.contains(w)) && (kind.is_none() || k.is_none() || k == kind)
                })
                .collect();
            if hits.len() == 1 {
                return Ok(hits.into_iter().next().unwrap());
            }
        }
        Err(windows::core::Error::new(windows::core::HRESULT(0x80070490u32 as i32), format!("no endpoint '{name}'")))
    }
}

#[cfg(test)]
mod tests {
    use super::name_key;

    #[test]
    fn keys_ignore_driver_wording() {
        let a = name_key("Speakers (2- Logitech G733 Gaming Headset)");
        let b = name_key("Headphones (G733 Gaming Headset)");
        assert_eq!(a.0, vec!["g733"]);
        assert_eq!(a.0, b.0);
        assert_eq!(a.1, b.1);
        let m = name_key("Microphone (2- Logitech G733 Gaming Headset)");
        assert_eq!(m.1, Some("mic"));
        // cables keep their names (VB-Audio's driver doesn't change), so they
        // have no model words and never use the fallback
        assert!(name_key("CABLE-B Output (VB-Audio Cable B)").0.is_empty());
    }
}

/// Friendly names of the active endpoints (for the settings window).
pub fn list_devices(render: bool) -> Vec<String> {
    let r: windows::core::Result<Vec<String>> = (|| unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let coll = en.EnumAudioEndpoints(if render { eRender } else { eCapture }, DEVICE_STATE_ACTIVE)?;
        let mut v = Vec::new();
        for i in 0..coll.GetCount()? {
            let d = coll.Item(i)?;
            v.push(d.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_Device_FriendlyName)?.to_string());
        }
        v.sort();
        Ok(v)
    })();
    r.unwrap_or_default()
}

/// Whether another app is recording from this endpoint right now.
pub fn recorded_by_others(name: &str) -> windows::core::Result<bool> {
    unsafe {
        let (d, _) = find_device(name, false)?;
        let m: IAudioSessionManager2 = d.Activate(CLSCTX_ALL, None)?;
        let e = m.GetSessionEnumerator()?;
        for i in 0..e.GetCount()? {
            let s = e.GetSession(i)?;
            let pid = s.cast::<IAudioSessionControl2>()?.GetProcessId().unwrap_or(0);
            if s.GetState()? == AudioSessionStateActive && pid != std::process::id() {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum SampleKind {
    F32,
    I16,
    I24in32,
    I32,
}

#[derive(Clone, Copy, Debug)]
pub struct Fmt {
    pub ch: u16,
    pub kind: SampleKind,
}

fn make_fmt(ch: u16, kind: SampleKind) -> WAVEFORMATEXTENSIBLE {
    let (bits, valid, sub) = match kind {
        SampleKind::F32 => (32, 32, SUB_FLOAT),
        SampleKind::I16 => (16, 16, SUB_PCM),
        SampleKind::I24in32 => (32, 24, SUB_PCM),
        SampleKind::I32 => (32, 32, SUB_PCM),
    };
    let mask = match ch {
        1 => 0x4,
        2 => 0x3,
        6 => 0x3F,
        8 => 0x63F,
        _ => 0x3,
    };
    let ba = ch * bits / 8;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: 0xFFFE,
            nChannels: ch,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * ba as u32,
            nBlockAlign: ba,
            wBitsPerSample: bits,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: valid },
        dwChannelMask: mask,
        SubFormat: sub,
    }
}

fn parse_mix(p: *const WAVEFORMATEX) -> Fmt {
    unsafe {
        let w = std::ptr::read_unaligned(p);
        let tag = w.wFormatTag;
        let bits = w.wBitsPerSample;
        let mut kind = if bits == 16 { SampleKind::I16 } else { SampleKind::I32 };
        if tag == 3 {
            kind = SampleKind::F32;
        } else if tag == 0xFFFE {
            let x = std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE);
            let sub = x.SubFormat;
            let valid = x.Samples.wValidBitsPerSample;
            if sub == SUB_FLOAT {
                kind = SampleKind::F32;
            } else if bits == 32 && valid == 24 {
                kind = SampleKind::I24in32;
            }
        }
        Fmt { ch: w.nChannels, kind }
    }
}

// ---------------------------------------------------------------------------
// Capture: shared, event driven, Windows converts to 48 kHz float stereo.
// Where the device's own mix format is already 48 kHz, IAudioClient3 lets us
// ask for its smallest period instead of the default 10 ms.
// ---------------------------------------------------------------------------

pub struct CaptureInfo {
    pub mode: String,
    pub period_ms: f64,
}

pub fn capture_thread(
    source: String,
    mut prod: Producer<[f32; 2]>,
    st: Arc<ChanStats>,
    info: Arc<Mutex<CaptureInfo>>,
    stop: Arc<AtomicBool>,
) {
    com_init();
    let _mm = mmcss();
    loop {
        if stop.load(Relaxed) {
            return;
        }
        match run_capture(&source, &mut prod, &st, &info, &stop) {
            Ok(()) => return,
            Err(e) => {
                info.lock().unwrap().mode = format!("error: {e}");
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        }
    }
}

fn run_capture(
    source: &str,
    prod: &mut Producer<[f32; 2]>,
    st: &ChanStats,
    info: &Mutex<CaptureInfo>,
    stop: &AtomicBool,
) -> windows::core::Result<()> {
    unsafe {
        let (dev, fname) = find_device(source, false)?;
        let ev = CreateEventW(None, false, false, None)?;
        let want = make_fmt(2, SampleKind::F32);
        let mut mode = String::new();
        let mut period_ms = 10.0;

        // try the low-latency shared stream first
        let mut client: Option<IAudioClient> = None;
        if let Ok(c3) = dev.Activate::<IAudioClient3>(CLSCTX_ALL, None) {
            let mix = c3.GetMixFormat()?;
            let mw = std::ptr::read_unaligned(mix);
            let mf = parse_mix(mix);
            if mw.nSamplesPerSec == RATE {
                let (mut def, mut fund, mut minp, mut maxp) = (0u32, 0u32, 0u32, 0u32);
                if c3.GetSharedModeEnginePeriod(mix, &mut def, &mut fund, &mut minp, &mut maxp).is_ok()
                    && c3
                        .InitializeSharedAudioStream(AUDCLNT_STREAMFLAGS_EVENTCALLBACK, minp, mix, None)
                        .is_ok()
                {
                    period_ms = minp as f64 * 1000.0 / RATE as f64;
                    mode = format!("shared low-latency {:?} {}ch", mf.kind, mf.ch);
                    client = Some(c3.cast()?);
                }
            }
            CoTaskMemFree(Some(mix as *const _));
        }
        let fmt;
        let client = match client {
            Some(c) => {
                let mix = c.GetMixFormat()?;
                fmt = parse_mix(mix);
                CoTaskMemFree(Some(mix as *const _));
                c
            }
            None => {
                let c: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
                c.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    0,
                    0,
                    &want as *const _ as *const WAVEFORMATEX,
                    None,
                )?;
                fmt = Fmt { ch: 2, kind: SampleKind::F32 };
                mode = "shared, Windows converts to 48k float".into();
                c
            }
        };
        client.SetEventHandle(ev)?;
        let cap: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        {
            let mut i = info.lock().unwrap();
            i.mode = format!("{mode} ({fname})");
            i.period_ms = period_ms;
        }
        let ch = fmt.ch as usize;
        let mut last = 0.0f64;
        while !stop.load(Relaxed) {
            if WaitForSingleObject(ev, 500) != WAIT_OBJECT_0 {
                continue;
            }
            loop {
                let next = cap.GetNextPacketSize()?;
                if next == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut n = 0u32;
                let mut flags = 0u32;
                cap.GetBuffer(&mut data, &mut n, &mut flags, None, None)?;
                let n = n as usize;
                let now = qpc_secs();
                if last > 0.0 {
                    let gap = ((now - last) * 1e6) as u64;
                    if gap > st.worst_gap_us.load(Relaxed) {
                        st.worst_gap_us.store(gap, Relaxed);
                    }
                    if gap > 20_000 {
                        st.late_20ms.fetch_add(1, Relaxed);
                    }
                }
                last = now;
                let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                match prod.write_chunk_uninit(n) {
                    Ok(mut chunk) => {
                        let (a, b) = chunk.as_mut_slices();
                        let mut k = 0usize;
                        for dst in a.iter_mut().chain(b.iter_mut()) {
                            let v = if silent { [0.0, 0.0] } else { read_frame(data, k, ch, fmt.kind) };
                            dst.write(v);
                            k += 1;
                        }
                        chunk.commit_all();
                    }
                    Err(_) => {
                        st.overflow.fetch_add(1, Relaxed);
                    }
                }
                cap.ReleaseBuffer(n as u32)?;
                st.frames_in.fetch_add(n as u64, Relaxed);
                st.packets.fetch_add(1, Relaxed);
            }
        }
        let _ = client.Stop();
        let _ = CloseHandle(ev);
        Ok(())
    }
}

#[inline]
unsafe fn read_frame(data: *const u8, k: usize, ch: usize, kind: SampleKind) -> [f32; 2] {
    let r = |c: usize| -> f32 {
        let i = k * ch + c;
        match kind {
            SampleKind::F32 => *(data as *const f32).add(i),
            SampleKind::I16 => *(data as *const i16).add(i) as f32 / 32768.0,
            SampleKind::I24in32 | SampleKind::I32 => *(data as *const i32).add(i) as f32 / 2147483648.0,
        }
    };
    if ch >= 2 { [r(0), r(1)] } else { let m = r(0); [m, m] }
}

// ---------------------------------------------------------------------------
// Render: exclusive event-driven at the smallest period the device takes;
// otherwise IAudioClient3 at the engine's minimum shared period.
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct RenderStats {
    pub callbacks: AtomicU64,
    pub worst_us: AtomicU64,
    pub over_half: AtomicU64,
    pub late_events: AtomicU64,
    pub period_us: AtomicU64,
    pub limiter_frames: AtomicU64,
    pub clamped: AtomicU64,
    /// repairs of a slowed-down output, by kind (see watchdog.rs)
    pub topped_up: AtomicU64,
    /// own-queue ticks that found less than one period queued
    pub queue_low: AtomicU64,
    /// 1 once the own queue was given up for the driver's
    pub own_queue_dropped: AtomicU64,
    pub restarted: AtomicU64,
    pub reopened: AtomicU64,
}

pub struct RenderInfo {
    pub mode: String,
}

/// Test tap: what we send (left channel), plus the G733 clock's DAC time of
/// each block's first frame. Only allocated when asked for.
pub struct Tap {
    pub buf: Vec<f32>,
    pub blocks: Vec<(u64, f64)>,
    pub pos: AtomicU64,
    pub nblocks: AtomicU64,
}

pub const TAP_FRAMES: usize = 48000 * 300;
pub const TAP_BLOCKS: usize = 200_000;

pub fn render_thread(
    speakers: String,
    period_ms: Option<f64>,
    exclusive: bool,
    own_queue: bool,
    queue_ms: Option<f64>,
    mut mixer: Mixer,
    rst: Arc<RenderStats>,
    info: Arc<Mutex<RenderInfo>>,
    tap: Option<Arc<Mutex<Tap>>>,
    stop: Arc<AtomicBool>,
) {
    com_init();
    let _mm = mmcss();
    let mut dog = Watchdog::default();
    let mut own_queue = own_queue;
    while !stop.load(Relaxed) {
        let before = rst.reopened.load(Relaxed);
        let r = run_render(&speakers, period_ms, exclusive, own_queue, queue_ms, &mut mixer, &mut dog, &rst, &info, &tap, &stop);
        // our own queue got stuck: this device doesn't play well with it, so
        // use the driver's queue (with its watchdog) from now on
        if own_queue && rst.reopened.load(Relaxed) > before && info.lock().unwrap().mode.contains("own queue") {
            own_queue = false;
            rst.own_queue_dropped.store(1, Relaxed);
        }
        if let Err(e) = r {
            info.lock().unwrap().mode = format!("error: {e}");
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    }
}

/// Plays until stopped (or until the watchdog wants the device reopened, which
/// also returns Ok).
#[allow(clippy::too_many_arguments)]
fn run_render(
    speakers: &str,
    period_ms: Option<f64>,
    exclusive: bool,
    own_queue: bool,
    queue_ms: Option<f64>,
    mixer: &mut Mixer,
    dog: &mut Watchdog,
    rst: &RenderStats,
    info: &Mutex<RenderInfo>,
    tap: &Option<Arc<Mutex<Tap>>>,
    stop: &AtomicBool,
) -> windows::core::Result<()> {
    unsafe {
        let (dev, fname) = find_device(speakers, true)?;
        let ev = CreateEventW(None, false, false, None)?;
        let mut chosen: Option<(IAudioClient, Fmt, u32, bool)> = None; // client, fmt, frames, exclusive
        let mut pushed = false; // exclusive with our own queue
        let mut own_period = 0u32; // the period we asked for, in frames

        if exclusive {
            let probe: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let (mut def, mut minp) = (0i64, 0i64);
            probe.GetDevicePeriod(Some(&mut def), Some(&mut minp))?;
            let mut per = minp;
            if let Some(ms) = period_ms {
                per = per.max((ms * 10_000.0) as i64);
            }
            let tries = [
                (2, SampleKind::F32),
                (2, SampleKind::I24in32),
                (2, SampleKind::I16),
                (8, SampleKind::F32),
                (8, SampleKind::I24in32),
                (8, SampleKind::I16),
            ];
            // our own queue first (no event, buffer of 3 periods); the driver's
            // event-driven queue only if the device refuses that
            let modes: &[bool] = if own_queue { &[true, false] } else { &[false] };
            'modes: for &own in modes {
                for &(ch, kind) in tries.iter() {
                    let f = make_fmt(ch, kind);
                    let pf = &f as *const _ as *const WAVEFORMATEX;
                    if probe.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, pf, None).is_err() {
                        continue;
                    }
                    let (flags, bufd) = if own { (0, 3 * per) } else { (AUDCLNT_STREAMFLAGS_EVENTCALLBACK, per) };
                    let c: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
                    let mut r = c.Initialize(AUDCLNT_SHAREMODE_EXCLUSIVE, flags, bufd, per, pf, None);
                    let mut c = c;
                    if let Err(e) = &r {
                        if e.code().0 == E_NOT_ALIGNED {
                            let frames = c.GetBufferSize()?;
                            let aligned = (10_000_000.0 * frames as f64 / RATE as f64 + 0.5) as i64;
                            let ap = if own { aligned / 3 } else { aligned };
                            c = dev.Activate(CLSCTX_ALL, None)?;
                            r = c.Initialize(AUDCLNT_SHAREMODE_EXCLUSIVE, flags, aligned, ap, pf, None);
                        }
                    }
                    if r.is_ok() {
                        let frames = c.GetBufferSize()?;
                        chosen = Some((c, Fmt { ch, kind }, frames, true));
                        pushed = own;
                        own_period = (per as f64 * RATE as f64 / 1e7).round() as u32;
                        break 'modes;
                    }
                }
            }
        }
        if chosen.is_none() {
            let c3: IAudioClient3 = dev.Activate(CLSCTX_ALL, None)?;
            let mix = c3.GetMixFormat()?;
            let mf = parse_mix(mix);
            let (mut def, mut fund, mut minp, mut maxp) = (0u32, 0u32, 0u32, 0u32);
            c3.GetSharedModeEnginePeriod(mix, &mut def, &mut fund, &mut minp, &mut maxp)?;
            c3.InitializeSharedAudioStream(AUDCLNT_STREAMFLAGS_EVENTCALLBACK, minp, mix, None)?;
            CoTaskMemFree(Some(mix as *const _));
            let c: IAudioClient = c3.cast()?;
            let frames = c.GetBufferSize()?;
            chosen = Some((c, mf, frames, false));
        }
        let (client, fmt, buf_frames, excl) = chosen.unwrap();
        if pushed {
            let _ = CloseHandle(ev);
            return run_own_queue(client, fmt, buf_frames, own_period, queue_ms, &fname, mixer, rst, info, tap, stop);
        }
        client.SetEventHandle(ev)?;
        let rc: IAudioRenderClient = client.GetService()?;
        let clock: IAudioClock = client.GetService()?;
        let clock_f = clock.GetFrequency()? as f64;
        let (mut def, mut minp) = (0i64, 0i64);
        client.GetDevicePeriod(Some(&mut def), Some(&mut minp))?;
        let lat = client.GetStreamLatency().unwrap_or(0);
        let period_frames = if excl { buf_frames as usize } else { (minp as f64 * RATE as f64 / 1e7) as usize };
        rst.period_us.store((period_frames as f64 * 1e6 / RATE as f64) as u64, Relaxed);
        info.lock().unwrap().mode = format!(
            "{} {:?} {}ch, buffer {} frames ({:.2} ms), stream latency {:.2} ms ({fname})",
            if excl { "exclusive" } else { "shared low-latency" },
            fmt.kind,
            fmt.ch,
            buf_frames,
            buf_frames as f64 * 1000.0 / RATE as f64,
            lat as f64 / 10_000.0
        );

        // prefill silence, then start
        let p = rc.GetBuffer(buf_frames)?;
        std::ptr::write_bytes(p, 0, buf_frames as usize * fmt.ch as usize * bytes_per(fmt.kind));
        rc.ReleaseBuffer(buf_frames, 0)?;
        let mut written: u64 = buf_frames as u64;
        client.Start()?;
        let mut last_ev = 0.0f64;
        let period_s = period_frames as f64 / RATE as f64;
        while !stop.load(Relaxed) {
            if WaitForSingleObject(ev, 200) != WAIT_OBJECT_0 {
                rst.late_events.fetch_add(1, Relaxed);
                continue;
            }
            let t0 = qpc_secs();
            if last_ev > 0.0 && t0 - last_ev > 2.0 * period_s {
                rst.late_events.fetch_add(1, Relaxed);
            }
            // shared mode drops to other rhythms by design; only the exclusive
            // stream has to be fed on every beat
            let repair = if excl && last_ev > 0.0 { dog.request(t0 - last_ev, period_s) } else { None };
            last_ev = t0;
            let n = if excl { buf_frames } else { buf_frames - client.GetCurrentPadding()? };
            if n == 0 {
                continue;
            }
            let mix = mixer.render(n as usize, period_frames);
            let p = rc.GetBuffer(n)?;
            write_out(p, mix, fmt);
            rc.ReleaseBuffer(n, 0)?;

            if let Some(t) = tap {
                if let Ok(mut t) = t.try_lock() {
                    let (mut pos, mut qpc) = (0u64, 0u64);
                    if clock.GetPosition(&mut pos, Some(&mut qpc)).is_ok() {
                        let pos_frames = pos as f64 * RATE as f64 / clock_f;
                        let dac = qpc as f64 * 1e-7 + (written as f64 - pos_frames) / RATE as f64;
                        let nb = t.nblocks.load(Relaxed) as usize;
                        // numbered by the tap's own position, which starts at the
                        // first real block (written also counts the start-up silence)
                        let w = t.pos.load(Relaxed);
                        t.blocks[nb % TAP_BLOCKS] = (w, dac);
                        t.nblocks.store(nb as u64 + 1, Relaxed);
                    }
                    let tp = t.pos.load(Relaxed) as usize;
                    for (k, fr) in mix.iter().enumerate() {
                        t.buf[(tp + k) % TAP_FRAMES] = fr[0];
                    }
                    t.pos.store((tp + mix.len()) as u64, Relaxed);
                }
            }
            written += n as u64;

            let dt = ((qpc_secs() - t0) * 1e6) as u64;
            rst.callbacks.fetch_add(1, Relaxed);
            if dt > rst.worst_us.load(Relaxed) {
                rst.worst_us.store(dt, Relaxed);
            }
            if dt as f64 > 0.5 * period_s * 1e6 {
                rst.over_half.fetch_add(1, Relaxed);
            }
            rst.limiter_frames.store(mixer.limiter.active_frames, Relaxed);
            rst.clamped.store(mixer.limiter.clamped, Relaxed);

            match repair {
                None => {}
                Some(Repair::TopUp) => {
                    rst.topped_up.fetch_add(1, Relaxed);
                    // refused if the queue turns out to be full; the watchdog
                    // goes on to the next repair if this one didn't help
                    if let Ok(p) = rc.GetBuffer(buf_frames) {
                        write_out(p, mixer.render(buf_frames as usize, period_frames), fmt);
                        rc.ReleaseBuffer(buf_frames, 0)?;
                        written += buf_frames as u64;
                    }
                }
                Some(Repair::Restart) => {
                    rst.restarted.fetch_add(1, Relaxed);
                    client.Stop()?;
                    client.Reset()?;
                    let p = rc.GetBuffer(buf_frames)?;
                    write_out(p, mixer.render(buf_frames as usize, period_frames), fmt);
                    rc.ReleaseBuffer(buf_frames, 0)?;
                    // Reset puts the stream's clock back to zero
                    written = buf_frames as u64;
                    client.Start()?;
                    last_ev = 0.0;
                }
                Some(Repair::Reopen) => {
                    rst.reopened.fetch_add(1, Relaxed);
                    break;
                }
            }
        }
        let _ = client.Stop();
        let _ = CloseHandle(ev);
        Ok(())
    }
}

/// Exclusive output fed from our own queue (0.2.16): every millisecond, see
/// how much is still queued and top it up to about two periods plus 1 ms. The
/// driver never has to ask for a block, so its queue can't slip to one.
#[allow(clippy::too_many_arguments)]
unsafe fn run_own_queue(
    client: IAudioClient,
    fmt: Fmt,
    buf_frames: u32,
    period: u32,
    queue_ms: Option<f64>,
    fname: &str,
    mixer: &mut Mixer,
    rst: &RenderStats,
    info: &Mutex<RenderInfo>,
    tap: &Option<Arc<Mutex<Tap>>>,
    stop: &AtomicBool,
) -> windows::core::Result<()> {
    let rc: IAudioRenderClient = client.GetService()?;
    let clock: IAudioClock = client.GetService()?;
    let clock_f = clock.GetFrequency()? as f64;
    // The G733 hands back a bigger buffer than asked for (24 ms for 9 ms on
    // 27 Dec), so size the queue from the period we asked for, not the
    // buffer: two periods (6 ms at 3 ms, measured best on 28 Dec: no slowdowns,
    // no added delay) unless engine_queue_ms says otherwise.
    let target = match queue_ms {
        Some(ms) => (ms * RATE as f64 / 1000.0).round() as u32,
        None => 2 * period,
    }
    .clamp(period.max(48), buf_frames);
    let mut q = OwnQueue::new(target, period);
    rst.period_us.store((period as f64 * 1e6 / RATE as f64) as u64, Relaxed);
    let lat = client.GetStreamLatency().unwrap_or(0);
    info.lock().unwrap().mode = format!(
        "exclusive {:?} {}ch, own queue {:.2} ms (period {:.2} ms, buffer {:.2} ms), stream latency {:.2} ms ({fname})",
        fmt.kind,
        fmt.ch,
        q.target as f64 * 1000.0 / RATE as f64,
        period as f64 * 1000.0 / RATE as f64,
        buf_frames as f64 * 1000.0 / RATE as f64,
        lat as f64 / 10_000.0
    );
    let timer = CreateWaitableTimerExW(None, windows::core::PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)?;
    let due: i64 = -10_000; // 1 ms
    SetWaitableTimer(timer, &due, 1, None, None, false)?;

    // prefill silence to the target, then start
    let n = q.target.min(buf_frames);
    let p = rc.GetBuffer(n)?;
    std::ptr::write_bytes(p, 0, n as usize * fmt.ch as usize * bytes_per(fmt.kind));
    rc.ReleaseBuffer(n, 0)?;
    let mut written: u64 = n as u64;
    client.Start()?;
    let mut last = qpc_secs();
    let r = (|| -> windows::core::Result<()> {
        while !stop.load(Relaxed) {
            if WaitForSingleObject(timer, 100) != WAIT_OBJECT_0 {
                rst.late_events.fetch_add(1, Relaxed);
                continue;
            }
            let t0 = qpc_secs();
            if t0 - last > 0.004 {
                rst.late_events.fetch_add(1, Relaxed);
            }
            last = t0;
            let queued = client.GetCurrentPadding()?;
            if q.is_low(queued) {
                rst.queue_low.fetch_add(1, Relaxed);
            }
            match q.tick(queued, buf_frames - queued) {
                Tick::Write(0) => continue,
                Tick::Write(n) => {
                    let mix = mixer.render(n as usize, period as usize);
                    let p = rc.GetBuffer(n)?;
                    write_out(p, mix, fmt);
                    rc.ReleaseBuffer(n, 0)?;
                    // test tap: what we send, and when its first frame plays
                    if let Some(t) = tap {
                        if let Ok(mut t) = t.try_lock() {
                            let (mut pos, mut qpc) = (0u64, 0u64);
                            if clock.GetPosition(&mut pos, Some(&mut qpc)).is_ok() {
                                let pos_frames = pos as f64 * RATE as f64 / clock_f;
                                let dac = qpc as f64 * 1e-7 + (written as f64 - pos_frames) / RATE as f64;
                                let nb = t.nblocks.load(Relaxed) as usize;
                                // numbered by the tap's own position (written also
                                // counts the start-up silence)
                                t.blocks[nb % TAP_BLOCKS] = (t.pos.load(Relaxed), dac);
                                t.nblocks.store(nb as u64 + 1, Relaxed);
                            }
                            let tp = t.pos.load(Relaxed) as usize;
                            for (k, fr) in mix.iter().enumerate() {
                                t.buf[(tp + k) % TAP_FRAMES] = fr[0];
                            }
                            t.pos.store((tp + mix.len()) as u64, Relaxed);
                        }
                    }
                    written += n as u64;
                }
                Tick::Stuck(_) => {
                    // the device has stopped taking sound: open it again
                    rst.reopened.fetch_add(1, Relaxed);
                    return Ok(());
                }
            }
            let dt = ((qpc_secs() - t0) * 1e6) as u64;
            rst.callbacks.fetch_add(1, Relaxed);
            if dt > rst.worst_us.load(Relaxed) {
                rst.worst_us.store(dt, Relaxed);
            }
            if dt as f64 > 0.5 * period as f64 * 1e6 / RATE as f64 {
                rst.over_half.fetch_add(1, Relaxed);
            }
            rst.limiter_frames.store(mixer.limiter.active_frames, Relaxed);
            rst.clamped.store(mixer.limiter.clamped, Relaxed);
        }
        Ok(())
    })();
    let _ = client.Stop();
    let _ = CloseHandle(timer);
    r
}

/// A plain shared-mode render stream (used for the cleaned mic into
/// CABLE-D). `fill` is called on the audio thread with the frames wanted.
pub fn simple_render_thread(
    device: String,
    mut fill: Box<dyn FnMut(&mut [[f32; 2]]) + Send>,
    info: Arc<Mutex<RenderInfo>>,
    stop: Arc<AtomicBool>,
) {
    com_init();
    let _mm = mmcss();
    let mut buf = vec![[0.0f32; 2]; 9600];
    while !stop.load(Relaxed) {
        let r: windows::core::Result<()> = (|| unsafe {
            let (dev, fname) = find_device(&device, true)?;
            let ev = CreateEventW(None, false, false, None)?;
            let mut client: Option<(IAudioClient, Fmt)> = None;
            if let Ok(c3) = dev.Activate::<IAudioClient3>(CLSCTX_ALL, None) {
                let mix = c3.GetMixFormat()?;
                let mw = std::ptr::read_unaligned(mix);
                let mf = parse_mix(mix);
                let (mut def, mut fund, mut minp, mut maxp) = (0u32, 0u32, 0u32, 0u32);
                if mw.nSamplesPerSec == RATE
                    && c3.GetSharedModeEnginePeriod(mix, &mut def, &mut fund, &mut minp, &mut maxp).is_ok()
                    && c3.InitializeSharedAudioStream(AUDCLNT_STREAMFLAGS_EVENTCALLBACK, minp, mix, None).is_ok()
                {
                    client = Some((c3.cast()?, mf));
                }
                CoTaskMemFree(Some(mix as *const _));
            }
            let (client, fmt) = match client {
                Some(c) => c,
                None => {
                    let c: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
                    let want = make_fmt(2, SampleKind::F32);
                    c.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                        0,
                        0,
                        &want as *const _ as *const WAVEFORMATEX,
                        None,
                    )?;
                    (c, Fmt { ch: 2, kind: SampleKind::F32 })
                }
            };
            client.SetEventHandle(ev)?;
            let rc: IAudioRenderClient = client.GetService()?;
            let total = client.GetBufferSize()?;
            info.lock().unwrap().mode = format!("shared {:?} {}ch, buffer {} frames ({fname})", fmt.kind, fmt.ch, total);
            client.Start()?;
            while !stop.load(Relaxed) {
                if WaitForSingleObject(ev, 200) != WAIT_OBJECT_0 {
                    continue;
                }
                let n = (total - client.GetCurrentPadding()?) as usize;
                if n == 0 {
                    continue;
                }
                let n = n.min(buf.len());
                fill(&mut buf[..n]);
                let p = rc.GetBuffer(n as u32)?;
                write_out(p, &buf[..n], fmt);
                rc.ReleaseBuffer(n as u32, 0)?;
            }
            let _ = client.Stop();
            let _ = CloseHandle(ev);
            Ok(())
        })();
        if let Err(e) = r {
            info.lock().unwrap().mode = format!("error: {e}");
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    }
}

fn bytes_per(k: SampleKind) -> usize {
    match k {
        SampleKind::I16 => 2,
        _ => 4,
    }
}

#[inline]
unsafe fn write_out(p: *mut u8, mix: &[[f32; 2]], fmt: Fmt) {
    let ch = fmt.ch as usize;
    for (k, fr) in mix.iter().enumerate() {
        for c in 0..ch {
            let v = if c < 2 { fr[c] } else { 0.0 };
            let i = k * ch + c;
            match fmt.kind {
                SampleKind::F32 => *(p as *mut f32).add(i) = v,
                SampleKind::I16 => *(p as *mut i16).add(i) = (v * 32767.0).round().clamp(-32768.0, 32767.0) as i16,
                SampleKind::I24in32 | SampleKind::I32 => {
                    *(p as *mut i32).add(i) = ((v as f64 * 2147483647.0).round().clamp(-2147483648.0, 2147483647.0) as i32) & !0xFF
                }
            }
        }
    }
}
