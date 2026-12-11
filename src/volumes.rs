//! Windows volume housekeeping, as simmixer.pyw's hold_speaker(): while the
//! default output is a cable (so every app on "Default" goes through knob 1),
//! hold the headset and that cable at 100% so the knobs are the only volume
//! controls. If the default is anything else, leave the headset alone.

use crate::wasapi::{com_init, find_device};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

fn default_output() -> windows::core::Result<(IMMDevice, String)> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let d = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let name = d.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_Device_FriendlyName)?.to_string();
        Ok((d, name))
    }
}

fn hold_full(d: &IMMDevice) -> windows::core::Result<bool> {
    unsafe {
        let v: IAudioEndpointVolume = d.Activate(CLSCTX_ALL, None)?;
        let now = v.GetMasterVolumeLevelScalar()?;
        if now < 0.99 {
            v.SetMasterVolumeLevelScalar(1.0, std::ptr::null())?;
            return Ok(true);
        }
        Ok(false)
    }
}

fn looks_like_cable(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("cable") || n.contains("vb-audio")
}

pub fn volume_thread(speakers: String, status: Arc<Mutex<String>>, stop: Arc<AtomicBool>) {
    com_init();
    while !stop.load(Relaxed) {
        let msg = match default_output() {
            Ok((def, name)) if looks_like_cable(&name) => {
                let mut done = Vec::new();
                if let Ok((spk, _)) = find_device(&speakers, true) {
                    if hold_full(&spk).unwrap_or(false) {
                        done.push("headset");
                    }
                }
                if hold_full(&def).unwrap_or(false) {
                    done.push("default cable");
                }
                if done.is_empty() {
                    format!("default output '{name}': headset and cable held at 100%")
                } else {
                    format!("default output '{name}': raised {} to 100%", done.join(" + "))
                }
            }
            Ok((_, name)) => format!(
                "WARNING default output is '{name}', not CABLE Input - knob 1 can't control apps on Default; headset volume left alone"
            ),
            Err(e) => format!("default output unknown: {e}"),
        };
        *status.lock().unwrap() = msg;
        std::thread::sleep(Duration::from_secs(5));
    }
}
