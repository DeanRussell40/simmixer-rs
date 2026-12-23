//! Tray icon (red #40 logo) with a status tooltip and menu, and the small
//! popup that shows a knob's level while it turns. Plain Win32 + GDI on the
//! main thread; the audio never waits on any of this.

use crate::battery::Battery;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct UiState {
    pub names: Arc<Mutex<HashMap<u32, String>>>,
    pub percents: Arc<Mutex<HashMap<u32, i32>>>,
    pub last_change: Arc<Mutex<Option<(u32, Instant)>>>,
    pub popups: Arc<std::sync::atomic::AtomicBool>,
    pub status: Arc<Mutex<String>>,
    pub battery: crate::battery::Shared,
    pub log_path: std::path::PathBuf,
    /// restart the engine (into a just-installed update)
    pub restart: Box<dyn Fn() + Send + Sync>,
}

static STATE: OnceLock<Arc<UiState>> = OnceLock::new();
/// The tray window, so another thread can ask the UI to remove the icon and
/// exit (used when restarting after a settings change).
pub static TRAY_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

pub fn request_quit() {
    let h = TRAY_HWND.load(std::sync::atomic::Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), WM_COMMAND, WPARAM(ID_QUIT), LPARAM(0));
        }
    } else {
        std::process::exit(0);
    }
}

/// From the settings window (another process): have the running engine
/// restart itself. False if there is no engine to ask.
pub fn ask_engine_to_restart() -> bool {
    unsafe {
        FindWindowExW(HWND_MESSAGE, None, w!("SimMixerEngineTray"), None)
            .and_then(|h| PostMessageW(h, WM_RESTART, WPARAM(0), LPARAM(0)))
            .is_ok()
    }
}

static mut POPUP: HWND = HWND(std::ptr::null_mut());
static mut SHOWN: Option<(u32, i32, Instant)> = None;

const WM_TRAY: u32 = WM_APP + 1;
const WM_RESTART: u32 = WM_APP + 2;
const ID_LOG: usize = 10;
const ID_JSON: usize = 11;
const ID_QUIT: usize = 12;
const ID_SETTINGS: usize = 13;
const POP_W: i32 = 280;
const POP_H: i32 = 78;
// Black and red, as in settings.rs (COLORREF is 0x00BBGGRR)
const RED: COLORREF = COLORREF(0x0010_10D8); // level bar #d81010
const BG: COLORREF = COLORREF(0x0016_1414); // near black #141416
const WHITE: COLORREF = COLORREF(0x00F7_F6F6); // text #f6f6f7
const DIM: COLORREF = COLORREF(0x00D6_D0D0); // soft #d0d0d6
const TRACK: COLORREF = COLORREF(0x003C_3838); // empty bar #38383c

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn load_icon(size: i32) -> HICON {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        // embedded resource 1 (CI/MSVC build), else the .ico next to the exe
        if let Ok(h) = LoadImageW(hinst, PCWSTR(1 as *const u16), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
            return HICON(h.0);
        }
        if let Ok(exe) = std::env::current_exe() {
            for p in [exe.with_file_name("simmixer.ico"), exe.parent().unwrap().join("../../assets/simmixer.ico")] {
                let wp = wide(&p.to_string_lossy());
                if let Ok(h) = LoadImageW(None, PCWSTR(wp.as_ptr()), IMAGE_ICON, size, size, LR_LOADFROMFILE) {
                    return HICON(h.0);
                }
            }
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
    }
}

fn tray_tip(st: &UiState) -> String {
    let pc = st.percents.lock().unwrap();
    let names = st.names.lock().unwrap();
    let mut keys: Vec<_> = names.keys().copied().collect();
    keys.sort();
    let parts: Vec<String> = keys
        .iter()
        .map(|k| match pc.get(k) {
            Some(p) => format!("{} {}%", names[k], p),
            None => format!("{} -", names[k]),
        })
        .collect();
    let headset = match *st.battery.lock().unwrap() {
        Some(Battery::Level(p)) => format!("\nHeadset battery {p}%"),
        Some(Battery::Charging) => "\nHeadset charging".into(),
        _ => String::new(),
    };
    let mut s = format!("SimMixer engine{headset}\n{}", parts.join(", "));
    s.truncate(127);
    s
}

fn set_tip(nid: &mut NOTIFYICONDATAW, tip: &str) {
    let w: Vec<u16> = tip.encode_utf16().take(127).collect();
    nid.szTip = [0; 128];
    nid.szTip[..w.len()].copy_from_slice(&w);
}

unsafe fn paint_popup(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let bg = CreateSolidBrush(BG);
    FillRect(hdc, &rc, bg);
    let _ = DeleteObject(bg);
    if let Some((knob, pct, _)) = SHOWN {
        let st = STATE.get().unwrap();
        let name = st.names.lock().unwrap().get(&knob).cloned().unwrap_or(format!("Knob {knob}"));
        SetBkMode(hdc, TRANSPARENT);
        let f1 = CreateFontW(20, 0, 0, 0, 600, 0, 0, 0, 0, 0, 0, 5, 0, w!("Segoe UI"));
        let old = SelectObject(hdc, f1);
        SetTextColor(hdc, WHITE);
        let mut t: Vec<u16> = name.encode_utf16().collect();
        let mut r = RECT { left: 16, top: 10, right: POP_W - 70, bottom: 36 };
        DrawTextW(hdc, &mut t, &mut r, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
        SetTextColor(hdc, if pct == 0 { DIM } else { WHITE });
        let mut p: Vec<u16> = format!("{pct}%").encode_utf16().collect();
        let mut r2 = RECT { left: POP_W - 80, top: 10, right: POP_W - 16, bottom: 36 };
        DrawTextW(hdc, &mut p, &mut r2, DT_RIGHT | DT_SINGLELINE);
        SelectObject(hdc, old);
        let _ = DeleteObject(f1);
        // level bar
        let track = CreateSolidBrush(TRACK);
        let bar = RECT { left: 16, top: 48, right: POP_W - 16, bottom: 58 };
        FillRect(hdc, &bar, track);
        let _ = DeleteObject(track);
        let fill = CreateSolidBrush(RED);
        let w = ((bar.right - bar.left) as f32 * pct as f32 / 100.0) as i32;
        let fr = RECT { left: bar.left, top: bar.top, right: bar.left + w, bottom: bar.bottom };
        FillRect(hdc, &fr, fill);
        let _ = DeleteObject(fill);
    }
    let _ = EndPaint(hwnd, &ps);
}

unsafe extern "system" fn popup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint_popup(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            let ev = (lp.0 & 0xFFFF) as u32;
            if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU || ev == WM_LBUTTONUP {
                let menu = CreatePopupMenu().unwrap();
                let st = STATE.get().unwrap();
                let status = wide(&st.status.lock().unwrap().chars().take(90).collect::<String>());
                let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(status.as_ptr()));
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                let _ = AppendMenuW(menu, MF_STRING | MF_DEFAULT, ID_SETTINGS, w!("Settings..."));
                let _ = AppendMenuW(menu, MF_STRING, ID_LOG, w!("Open engine log"));
                let _ = AppendMenuW(menu, MF_STRING, ID_JSON, w!("Open simmixer.json"));
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, w!("Quit SimMixer engine"));
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = SetForegroundWindow(hwnd);
                let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, None);
                let _ = DestroyMenu(menu);
            }
            LRESULT(0)
        }
        WM_RESTART => {
            (STATE.get().unwrap().restart)();
            LRESULT(0)
        }
        WM_COMMAND => {
            let st = STATE.get().unwrap();
            match wp.0 & 0xFFFF {
                ID_SETTINGS => {
                    if let Ok(exe) = std::env::current_exe() {
                        let _ = std::process::Command::new(exe).arg("--settings").spawn();
                    }
                }
                ID_LOG => open(&st.log_path),
                ID_JSON => open(&crate::config::home().join("simmixer.json")),
                ID_QUIT => {
                    let mut nid = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() };
                    let _ = Shell_NotifyIconW(NIM_DELETE, &mut nid);
                    std::process::exit(0);
                }
                _ => {}
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn open(p: &std::path::Path) {
    let _ = std::process::Command::new("explorer").arg(p).spawn();
}

/// Runs forever on the calling (main) thread.
pub fn run(state: Arc<UiState>) {
    let _ = STATE.set(state.clone());
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
        let wc = WNDCLASSW { lpfnWndProc: Some(tray_proc), hInstance: hinst, lpszClassName: w!("SimMixerEngineTray"), ..Default::default() };
        RegisterClassW(&wc);
        let pc = WNDCLASSW {
            lpfnWndProc: Some(popup_proc),
            hInstance: hinst,
            lpszClassName: w!("SimMixerEnginePopup"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&pc);
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("SimMixerEngineTray"), w!("SimMixer engine"), WINDOW_STYLE(0), 0, 0, 0, 0, HWND_MESSAGE, None, hinst, None).unwrap();
        TRAY_HWND.store(hwnd.0 as isize, std::sync::atomic::Ordering::Relaxed);

        let mut wa = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut wa as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let popup = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            w!("SimMixerEnginePopup"),
            w!("SimMixer"),
            WS_POPUP,
            wa.right - POP_W - 16,
            wa.bottom - POP_H - 16,
            POP_W,
            POP_H,
            None,
            None,
            hinst,
            None,
        )
        .unwrap();
        let _ = SetLayeredWindowAttributes(popup, COLORREF(0), 240, LWA_ALPHA);
        let rgn = CreateRoundRectRgn(0, 0, POP_W + 1, POP_H + 1, 14, 14);
        SetWindowRgn(popup, rgn, true);
        POPUP = popup;

        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: load_icon(16),
            ..Default::default()
        };
        set_tip(&mut nid, &tray_tip(&state));
        let _ = Shell_NotifyIconW(NIM_ADD, &mut nid);

        // 50 ms tick: popup and tooltip
        let _ = SetTimer(hwnd, 1, 50, None);
        let mut last_tip = String::new();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            if msg.message == WM_TIMER && msg.hwnd == hwnd {
                let tip = tray_tip(&state);
                if tip != last_tip {
                    set_tip(&mut nid, &tip);
                    nid.uFlags = NIF_TIP;
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &mut nid);
                    last_tip = tip;
                }
                let change = *state.last_change.lock().unwrap();
                if let Some((knob, t)) = change {
                    let age = t.elapsed().as_secs_f32();
                    if state.popups.load(std::sync::atomic::Ordering::Relaxed) && age < 1.5 {
                        let pct = *state.percents.lock().unwrap().get(&knob).unwrap_or(&0);
                        let prev = SHOWN;
                        if prev.map(|p| (p.0, p.1)) != Some((knob, pct)) {
                            SHOWN = Some((knob, pct, t));
                            let _ = InvalidateRect(popup, None, true);
                        }
                        let _ = ShowWindow(popup, SW_SHOWNOACTIVATE);
                    } else if SHOWN.is_some() {
                        SHOWN = None;
                        let _ = ShowWindow(popup, SW_HIDE);
                    }
                }
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
