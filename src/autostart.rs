//! "Start with Windows": the per-user Run key (no admin), pointing at this exe.

use windows::core::HSTRING;
use windows::Win32::System::Registry::*;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const NAME: &str = "SimMixer";
/// On the Run key's command only: tells the engine that Windows started it.
pub const FLAG: &str = "--windows-start";

fn command(exe: &std::path::Path) -> String {
    format!("\"{}\" {FLAG}", exe.display())
}

fn open(write: bool) -> Option<HKEY> {
    let mut k = HKEY::default();
    let access = if write { KEY_SET_VALUE | KEY_QUERY_VALUE } else { KEY_QUERY_VALUE };
    unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(RUN), 0, access, &mut k).is_ok().then_some(k) }
}

/// The command stored for SimMixer, if any.
pub fn current() -> Option<String> {
    let k = open(false)?;
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let ok = unsafe {
        RegQueryValueExW(k, &HSTRING::from(NAME), None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut len)).is_ok()
    };
    unsafe {
        let _ = RegCloseKey(k);
    }
    ok.then(|| String::from_utf16_lossy(&buf[..(len as usize / 2)]).trim_end_matches('\0').to_string())
}

pub fn enabled() -> bool {
    current().is_some()
}

/// Versions up to 0.2.6 stored the command without FLAG; add it.
pub fn upgrade() {
    let Ok(exe) = std::env::current_exe() else { return };
    if current().is_some_and(|c| c.eq_ignore_ascii_case(&format!("\"{}\"", exe.display()))) {
        let _ = set(true);
    }
}

pub fn set(on: bool) -> Result<(), String> {
    let k = open(true).ok_or("can't open the Run key")?;
    let r = unsafe {
        if on {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let cmd = command(&exe);
            let w: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2);
            RegSetValueExW(k, &HSTRING::from(NAME), 0, REG_SZ, Some(bytes)).ok().map_err(|e| e.to_string())
        } else {
            let e = RegDeleteValueW(k, &HSTRING::from(NAME));
            if e.is_ok() || e == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND { Ok(()) } else { Err(format!("{e:?}")) }
        }
    };
    unsafe {
        let _ = RegCloseKey(k);
    }
    r
}
