//! Restart the VB-Cable drivers once, just after Dean signs in to Windows.
//!
//! Measured 27 Dec: after a driver restart the spotter (CABLE-A) runs
//! 46-49 ms instead of 63 ms, and keeps that over mixer restarts, but a PC
//! restart brings the slow state back. The restart needs admin rights, so it
//! goes through the admin task that is already on the PC (named in
//! simmixer.json as "engine_cable_reset_task"). No new start-up entry: it
//! runs from SimMixer's own start, and only when
//!   - the task is named in simmixer.json (off by default),
//!   - Dean signed in less than SIGNIN_LIMIT ago, so a mixer restart later
//!     in the day never drops the cables under a running game, and
//!   - the sim isn't running.

use std::os::windows::process::CommandExt;
use std::process::Command;
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SIGNIN_LIMIT: Duration = Duration::from_secs(10 * 60);
const TASK_TIMEOUT: Duration = Duration::from_secs(60);
/// Time for the cable endpoints to come back after the task ends.
const SETTLE: Duration = Duration::from_secs(3);

/// Time since Dean signed in. Not the Windows uptime: with Fast Startup a
/// shut-down and power-on keeps the uptime counting (the kernel hibernates),
/// but it always means a fresh sign-in. Falls back to uptime if Windows
/// won't say.
fn since_signin() -> Duration {
    use windows::Win32::System::RemoteDesktop::*;
    unsafe {
        let mut buf = windows::core::PWSTR::null();
        let mut len = 0u32;
        if WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSSessionInfo, &mut buf, &mut len).is_ok()
            && !buf.is_null()
            && len as usize >= std::mem::size_of::<WTSINFOW>()
        {
            let info = &*(buf.0 as *const WTSINFOW);
            let (logon, now) = (info.LogonTime, info.CurrentTime);
            WTSFreeMemory(buf.0 as *mut _);
            if logon > 0 && now >= logon {
                // FILETIME ticks are 100 ns
                return Duration::from_micros(((now - logon) / 10) as u64);
            }
        } else if !buf.is_null() {
            WTSFreeMemory(buf.0 as *mut _);
        }
        Duration::from_millis(windows::Win32::System::SystemInformation::GetTickCount64())
    }
}

fn schtasks(args: &[&str]) -> Option<String> {
    let out = Command::new("schtasks").args(args).creation_flags(CREATE_NO_WINDOW).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// "Running" while the task runs; None if Windows won't say.
fn task_running(task: &str) -> Option<bool> {
    let csv = schtasks(&["/query", "/tn", task, "/fo", "csv", "/nh"])?;
    Some(csv.contains("\"Running\""))
}

/// Returns a line for the log, or None when nothing was due.
pub fn maybe_reset(task: Option<&str>) -> Option<String> {
    let task = task.filter(|t| !t.is_empty())?;
    let up = since_signin();
    if up > SIGNIN_LIMIT {
        return None;
    }
    if crate::updater::iracing_running() {
        return Some("cable reset skipped: the sim is running".into());
    }
    let t0 = Instant::now();
    if schtasks(&["/run", "/tn", task]).is_none() {
        return Some(format!("cable reset FAILED: could not start task '{task}'"));
    }
    // give the task a moment to show as running, then wait for it to end
    std::thread::sleep(Duration::from_millis(500));
    loop {
        match task_running(task) {
            Some(true) if t0.elapsed() < TASK_TIMEOUT => std::thread::sleep(Duration::from_millis(250)),
            Some(true) => return Some(format!("cable reset: task '{task}' still running after {} s, going on", TASK_TIMEOUT.as_secs())),
            Some(false) => break,
            None => return Some(format!("cable reset: can't read task '{task}' status, going on")),
        }
    }
    std::thread::sleep(SETTLE);
    Some(format!("cable reset: task '{task}' done in {:.1} s ({} s after sign-in)",
        t0.elapsed().as_secs_f64(), up.as_secs()))
}
