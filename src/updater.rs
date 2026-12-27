//! Self-update from GitHub releases, like the iRacing Optimizer: look at
//! the latest release of DeanRussell40/simmixer-rs, and if it is newer than
//! this build, download its simmixer-engine.exe, swap it in next to the
//! running one (Windows lets a running exe be renamed) and restart into it.
//! Only when Windows starts the engine or from the settings window's button,
//! and never while iRacing is running. Uses Windows' own WinHTTP.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

const OWNER_REPO: &str = "DeanRussell40/simmixer-rs";
const ASSET: &str = "simmixer-engine.exe";

pub fn version_newer(latest: &str, current: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.trim_start_matches('v').split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).map(|x| x.parse().unwrap_or(0)).collect()
    };
    let (a, b) = (parse(latest), parse(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (*a.get(i).unwrap_or(&0), *b.get(i).unwrap_or(&0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// GET with optional bearer token; follows redirects (release downloads go
/// to a signed storage URL). Returns (status, body).
fn http_get(url: &str, token: Option<&str>, accept: &str) -> Result<(u32, Vec<u8>), String> {
    unsafe {
        let ses = WinHttpOpen(&HSTRING::from("SimMixer-updater"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        if ses.is_null() {
            return Err("WinHttpOpen failed".into());
        }
        let r = (|| {
            let (host, path) = split_url(url)?;
            let con = WinHttpConnect(ses, &HSTRING::from(host.as_str()), INTERNET_DEFAULT_HTTPS_PORT, 0);
            if con.is_null() {
                return Err("connect failed".to_string());
            }
            let req = WinHttpOpenRequest(con, &HSTRING::from("GET"), &HSTRING::from(path.as_str()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE);
            if req.is_null() {
                let _ = WinHttpCloseHandle(con);
                return Err("open request failed".to_string());
            }
            let mut headers = format!("Accept: {accept}\r\nX-GitHub-Api-Version: 2022-11-28\r\n");
            // the token only ever goes to GitHub's API host, never to the
            // storage host a download redirects to
            if let (Some(t), true) = (token, host == "api.github.com") {
                headers.push_str(&format!("Authorization: Bearer {t}\r\n"));
            }
            let hw: Vec<u16> = headers.encode_utf16().collect();
            let ok = WinHttpSendRequest(req, Some(&hw), None, 0, 0, 0).is_ok() && WinHttpReceiveResponse(req, std::ptr::null_mut()).is_ok();
            let mut status = 0u32;
            let mut len = 4u32;
            let mut body = Vec::new();
            let mut location = None;
            if ok {
                let _ = WinHttpQueryHeaders(req, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut status as *mut _ as *mut _), &mut len, std::ptr::null_mut());
                if (300..400).contains(&status) {
                    let mut buf = vec![0u16; 4096];
                    let mut blen = (buf.len() * 2) as u32;
                    if WinHttpQueryHeaders(req, WINHTTP_QUERY_LOCATION, PCWSTR::null(), Some(buf.as_mut_ptr() as *mut _), &mut blen, std::ptr::null_mut()).is_ok() {
                        location = Some(String::from_utf16_lossy(&buf[..(blen / 2) as usize]));
                    }
                } else {
                    loop {
                        let mut avail = 0u32;
                        if WinHttpQueryDataAvailable(req, &mut avail).is_err() || avail == 0 {
                            break;
                        }
                        let start = body.len();
                        body.resize(start + avail as usize, 0);
                        let mut read = 0u32;
                        if WinHttpReadData(req, body[start..].as_mut_ptr() as *mut _, avail, &mut read).is_err() {
                            break;
                        }
                        body.truncate(start + read as usize);
                    }
                }
            }
            let _ = WinHttpCloseHandle(req);
            let _ = WinHttpCloseHandle(con);
            if !ok {
                return Err("request failed".into());
            }
            if let Some(loc) = location {
                return Ok((status, loc.into_bytes()));
            }
            Ok((status, body))
        })();
        let _ = WinHttpCloseHandle(ses);
        // WinHTTP follows redirects itself for most cases; handle the rest
        match r {
            Ok((s, loc)) if (300..400).contains(&s) => http_get(&String::from_utf8_lossy(&loc), None, accept),
            other => other,
        }
    }
}

fn split_url(url: &str) -> Result<(String, String), String> {
    let rest = url.strip_prefix("https://").ok_or("not https")?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    Ok((host.to_string(), format!("/{path}")))
}

#[derive(Clone)]
pub struct Release {
    pub tag: String,
    pub asset_api_url: String,
}

pub fn latest_release(token: Option<&str>) -> Result<Release, String> {
    let (st, body) = http_get(&format!("https://api.github.com/repos/{OWNER_REPO}/releases/latest"), token, "application/vnd.github+json")?;
    if st != 200 {
        return Err(format!("GitHub said {st}"));
    }
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let tag = v["tag_name"].as_str().unwrap_or("").to_string();
    let asset = v["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"] == ASSET))
        .and_then(|x| x["url"].as_str())
        .ok_or("release has no simmixer-engine.exe")?
        .to_string();
    Ok(Release { tag, asset_api_url: asset })
}

/// Download the release exe next to the running one as `.new`.
pub fn download(rel: &Release, token: Option<&str>, exe: &Path) -> Result<PathBuf, String> {
    let (st, body) = http_get(&rel.asset_api_url, token, "application/octet-stream")?;
    if st != 200 {
        return Err(format!("download said {st}"));
    }
    if body.len() < 100_000 || &body[..2] != b"MZ" {
        return Err("download is not a Windows program".into());
    }
    let new = exe.with_extension("new.exe");
    std::fs::write(&new, &body).map_err(|e| e.to_string())?;
    Ok(new)
}

/// Put the new exe in place of the running one; the old one is kept as
/// `.old.exe` (one step back).
pub fn swap_in(exe: &Path, new: &Path) -> Result<(), String> {
    let old = exe.with_extension("old.exe");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).map_err(|e| format!("rename running exe: {e}"))?;
    if let Err(e) = std::fs::rename(new, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(format!("move new exe: {e}"));
    }
    Ok(())
}

/// Also true when Windows won't say, so an update can't interrupt a race.
pub fn iracing_running() -> bool {
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return true };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let n = String::from_utf16_lossy(&e.szExeFile[..e.szExeFile.iter().position(|c| *c == 0).unwrap_or(260)]);
                if n.eq_ignore_ascii_case("iRacingSim64DX11.exe") {
                    found = true;
                    break;
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(snap);
        found
    }
}

/// Download `rel` and put it in place of this exe; the caller restarts the
/// engine. Refuses while iRacing is running.
fn install(rel: &Release) -> Result<(), String> {
    const RACING: &str = "iRacing is running, so nothing was changed";
    if iracing_running() {
        return Err(RACING.into());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let new = download(rel, None, &exe)?;
    // it may have been started during the download
    if iracing_running() {
        let _ = std::fs::remove_file(&new);
        return Err(RACING.into());
    }
    swap_in(&exe, &new)
}

/// The one automatic check, when Windows has started the engine: install a
/// newer release and call `restart`. Retries for a few minutes only if GitHub
/// can't be reached (the network may not be up yet).
pub fn update_at_start(log: impl Fn(&str) + Send + 'static, restart: impl Fn() + Send + 'static) {
    let current = env!("CARGO_PKG_VERSION");
    for wait in [20, 60, 60, 60] {
        std::thread::sleep(Duration::from_secs(wait));
        match latest_release(None) {
            Ok(rel) if version_newer(&rel.tag, current) => {
                log(&format!("update    {} is out (running {current}), installing", rel.tag));
                match install(&rel) {
                    Ok(()) => {
                        log(&format!("update    installed {}, restarting (previous kept as .old.exe)", rel.tag));
                        restart();
                    }
                    Err(e) => log(&format!("update    not installed: {e}")),
                }
                return;
            }
            Ok(rel) => {
                log(&format!("update    up to date ({current}; latest release {})", rel.tag));
                return;
            }
            Err(e) => log(&format!("update    check failed: {e}")),
        }
    }
}

/// Where the settings window's "Check for updates" has got to.
pub enum Progress {
    Idle,
    Working(&'static str),
    UpToDate,
    Found(Release),
    Failed(String),
    /// done; the message to show
    Installed(String),
}

pub fn check_from_settings(p: Arc<Mutex<Progress>>) {
    *p.lock().unwrap() = Progress::Working("Checking...");
    std::thread::spawn(move || {
        let r = match latest_release(None) {
            Ok(rel) if version_newer(&rel.tag, env!("CARGO_PKG_VERSION")) => Progress::Found(rel),
            Ok(_) => Progress::UpToDate,
            Err(e) => Progress::Failed(format!("Could not check: {e}")),
        };
        *p.lock().unwrap() = r;
    });
}

pub fn install_from_settings(rel: Release, p: Arc<Mutex<Progress>>, log: impl Fn(&str) + Send + 'static) {
    *p.lock().unwrap() = Progress::Working("Installing...");
    std::thread::spawn(move || {
        let r = match install(&rel) {
            Ok(()) => {
                log(&format!("update    installed {} from the settings window (previous kept as .old.exe)", rel.tag));
                if crate::ui::ask_engine_to_restart() {
                    Progress::Installed(format!("{} is installed. Close and reopen this window to see it.", rel.tag))
                } else {
                    Progress::Installed(format!("{} is installed and will run the next time SimMixer starts.", rel.tag))
                }
            }
            Err(e) => {
                log(&format!("update    not installed: {e}"));
                Progress::Failed(format!("Not installed: {e}"))
            }
        };
        *p.lock().unwrap() = r;
    });
}
#[cfg(test)]
mod tests {
    use super::version_newer;

    #[test]
    fn versions() {
        assert!(version_newer("v0.2.0", "0.1.9"));
        assert!(version_newer("v0.10.0", "0.9.0"));
        assert!(!version_newer("v0.1.0", "0.1.0"));
        assert!(!version_newer("v0.1.0", "0.2.0"));
    }
}
