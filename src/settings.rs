//! Settings window (`simmixer-engine.exe --settings`), in Dean's Jarvis
//! "glass and sky" look (docs/theme-glass-sky.md on the theme-spec branch).
//! Edits simmixer.json in place, keeping every field it doesn't know about,
//! and saves 150 ms after a change; the running engine applies EQ/boost/mic
//! changes live and restarts itself only when devices change. Live levels
//! and status come from simmixer_engine_status.json, written by the engine.

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use crate::updater::{self, Progress};

// ---- theme ---------------------------------------------------------------
pub struct Theme {
    pub night: bool,
    pub sky: [Color32; 3],
    pub glass: Color32,
    pub glass_edge: Color32,
    pub field: Color32,
    pub ink: Color32,
    pub soft: Color32,
    pub line: Color32,
    pub accent: Color32,
    pub pill: Color32,
    pub pill_ink: Color32,
    pub good: Color32,
    pub warn: Color32,
    pub brand: Color32,
    pub hills: [Color32; 3],
}

const fn white_a(a: u8) -> Color32 {
    Color32::from_rgba_premultiplied(a, a, a, a)
}

const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    // premultiply at compile time
    Color32::from_rgba_premultiplied(
        ((r as u16 * a as u16) / 255) as u8,
        ((g as u16 * a as u16) / 255) as u8,
        ((b as u16 * a as u16) / 255) as u8,
        a,
    )
}

const DAY: Theme = Theme {
    night: false,
    sky: [Color32::from_rgb(0x5a, 0xa7, 0xe6), Color32::from_rgb(0xa9, 0xd4, 0xf5), Color32::from_rgb(0xe9, 0xf4, 0xfb)],
    glass: white_a(107),      // rgba(255,255,255,.42)
    glass_edge: white_a(153), // rgba(255,255,255,.6)
    field: white_a(170),
    ink: Color32::from_rgb(0x1d, 0x2b, 0x36),
    soft: Color32::from_rgb(0x5d, 0x6f, 0x7e),
    line: rgba(29, 43, 54, 38), // rgba(29,43,54,.15)
    accent: Color32::from_rgb(0x1f, 0x7f, 0x9f),
    pill: Color32::from_rgb(0x1d, 0x2b, 0x36),
    pill_ink: Color32::WHITE,
    good: Color32::from_rgb(0x2f, 0xa6, 0x6a),
    warn: Color32::from_rgb(0xf5, 0xb2, 0x3c),
    brand: Color32::from_rgb(216, 16, 16),
    hills: [Color32::from_rgb(0x8f, 0xb3, 0xc9), Color32::from_rgb(0x6f, 0x9a, 0x86), Color32::from_rgb(0x5c, 0x8a, 0x6c)],
};

const NIGHT: Theme = Theme {
    night: true,
    sky: [Color32::from_rgb(0x0b, 0x16, 0x33), Color32::from_rgb(0x1c, 0x31, 0x5c), Color32::from_rgb(0x35, 0x4f, 0x7c)],
    glass: rgba(20, 30, 55, 107), // rgba(20,30,55,.42)
    glass_edge: white_a(36),      // rgba(255,255,255,.14)
    field: rgba(20, 30, 55, 170),
    ink: Color32::from_rgb(0xee, 0xf4, 0xfb),
    soft: Color32::from_rgb(0xa9, 0xbb, 0xd0),
    line: white_a(38),
    accent: Color32::from_rgb(0x7f, 0xc8, 0xe8),
    pill: Color32::from_rgb(0xf5, 0xb2, 0x3c),
    pill_ink: Color32::from_rgb(0x2a, 0x1a, 0x00),
    good: Color32::from_rgb(0x9b, 0xe7, 0xbd),
    warn: Color32::from_rgb(0xf5, 0xb2, 0x3c),
    brand: Color32::from_rgb(230, 40, 40),
    hills: [Color32::from_rgb(0x2a, 0x3d, 0x5a), Color32::from_rgb(0x22, 0x36, 0x3c), Color32::from_rgb(0x1b, 0x2e, 0x2b)],
};

static THEME_CELL: OnceLock<&'static Theme> = OnceLock::new();

fn th() -> &'static Theme {
    THEME_CELL.get_or_init(|| {
        if let Ok(v) = std::env::var("SIMMIXER_THEME") {
            return if v == "night" { &NIGHT } else { &DAY };
        }
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        if t.wHour >= 19 || t.wHour < 6 { &NIGHT } else { &DAY }
    })
}

const EQ_FREQS: [&str; 10] = ["32", "64", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];
const EQ_BUILTIN: [(&str, [f64; 10]); 6] = [
    ("Flat", [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Voice clarity", [-12.0, -8.0, -4.0, -1.0, 0.0, 1.0, 3.0, 4.0, 1.0, -1.0]),
    ("Bass cut", [-12.0, -8.0, -5.0, -2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Bass boost", [6.0, 6.0, 4.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Treble soften", [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, -3.0, -5.0, -6.0]),
    ("FPS (copy of G HUB)", [0.0, 0.0, -1.0, -1.0, 4.0, 5.0, 3.0, 3.0, 2.0, 0.0]),
];
const EQ_MIC: [(&str, [f64; 10]); 4] = [
    ("Flat", [0.0; 10]),
    ("Less tinny", [0.0, 0.0, 3.0, 4.0, 2.0, 0.0, -1.0, -3.0, -5.0, -8.0]),
    ("Warm and clear", [0.0, 0.0, 2.0, 3.0, 1.0, 1.0, 2.0, -1.0, -4.0, -7.0]),
    ("Broadcast", [0.0, 0.0, 3.0, 2.0, 0.0, 1.0, 2.0, 1.0, -2.0, -4.0]),
];
const TABS: [&str; 5] = ["Mixer", "EQ", "Mic", "Devices", "Health"];

struct Devices {
    outputs: Vec<String>,
    inputs: Vec<String>,
}

pub struct SettingsApp {
    root: Value,
    dirty_at: Option<Instant>,
    devices: Devices,
    tab: usize,
    eq_chan: usize,
    saved_msg: String,
    status: Value,
    status_fresh: bool,
    status_read: Instant,
    update: Arc<Mutex<Progress>>,
}

fn json_path() -> std::path::PathBuf {
    crate::config::home().join("simmixer.json")
}

fn status_path() -> std::path::PathBuf {
    crate::config::home().join("simmixer_engine_status.json")
}

impl SettingsApp {
    fn new(cc: &eframe::CreationContext<'_>) -> SettingsApp {
        style(&cc.egui_ctx);
        let root: Value = std::fs::read_to_string(json_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(json!({}));
        crate::wasapi::com_init();
        let devices = Devices {
            outputs: crate::wasapi::list_devices(true).into_iter().filter(|n| !looks_like_cable(n)).collect(),
            inputs: crate::wasapi::list_devices(false),
        };
        let mut app = SettingsApp {
            root,
            dirty_at: None,
            devices,
            tab: 0,
            eq_chan: 0,
            saved_msg: String::new(),
            status: Value::Null,
            status_fresh: false,
            status_read: Instant::now() - Duration::from_secs(10),
            update: Arc::new(Mutex::new(Progress::Idle)),
        };
        if let Ok(t) = std::env::var("SIMMIXER_SETTINGS_TAB") {
            app.tab = t.parse().unwrap_or(0).min(TABS.len() - 1);
        }
        app
    }

    fn profile(&mut self) -> &mut Value {
        let name = self.root["profile"].as_str().unwrap_or("Default").to_string();
        &mut self.root["profiles"][name]
    }

    fn touch(&mut self) {
        self.dirty_at = Some(Instant::now());
    }

    fn save_if_due(&mut self) {
        if let Some(t) = self.dirty_at {
            if t.elapsed() >= Duration::from_millis(150) {
                self.dirty_at = None;
                let p = json_path();
                let tmp = p.with_extension("json.tmp");
                let ok = serde_json::to_string_pretty(&self.root)
                    .ok()
                    .is_some_and(|s| std::fs::write(&tmp, s).is_ok() && std::fs::rename(&tmp, &p).is_ok());
                self.saved_msg = if ok { "Saved".into() } else { "Could not save simmixer.json".into() };
            }
        }
    }

    fn read_status(&mut self) {
        if self.status_read.elapsed() < Duration::from_millis(200) {
            return;
        }
        self.status_read = Instant::now();
        let p = status_path();
        let fresh = std::fs::metadata(&p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(3));
        self.status_fresh = fresh;
        if let Some(v) = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok()) {
            self.status = v;
        }
    }

    fn chan_status(&self, knob: u64) -> Option<&Value> {
        self.status["channels"].as_array()?.iter().find(|c| c["knob"].as_u64() == Some(knob))
    }
}

fn looks_like_cable(n: &str) -> bool {
    let l = n.to_lowercase();
    l.contains("cable") || l.contains("vb-audio")
}

// ---- fonts and style ----------------------------------------------------

/// The Jarvis fonts if bundled (assets/fonts), else Windows' Segoe UI.
fn fonts(ctx: &egui::Context) {
    let mut f = egui::FontDefinitions::default();
    let win = std::path::Path::new(r"C:\Windows\Fonts");
    let bundled: [(&str, Option<&'static [u8]>); 3] = [("text", bundled_font("text")), ("light", bundled_font("light")), ("bold", bundled_font("bold"))];
    let fallback = [("text", "segoeui.ttf"), ("light", "segoeuil.ttf"), ("bold", "seguisb.ttf")];
    for ((name, b), (_, file)) in bundled.iter().zip(fallback) {
        let data = match b {
            Some(bytes) => Some(egui::FontData::from_static(bytes)),
            None => std::fs::read(win.join(file)).ok().map(egui::FontData::from_owned),
        };
        if let Some(d) = data {
            f.font_data.insert((*name).into(), std::sync::Arc::new(d));
        }
    }
    if f.font_data.contains_key("text") {
        f.families.get_mut(&egui::FontFamily::Proportional).unwrap().insert(0, "text".into());
    }
    let base = f.families[&egui::FontFamily::Proportional].clone();
    for fam in ["light", "bold"] {
        let mut list: Vec<String> = Vec::new();
        if f.font_data.contains_key(fam) {
            list.push(fam.into());
        }
        list.extend(base.iter().cloned());
        f.families.insert(egui::FontFamily::Name(fam.into()), list);
    }
    ctx.set_fonts(f);
}

/// The Jarvis fonts, compiled in (assets/fonts, OFL; licences alongside).
/// Outfit is a variable font whose default instance is Thin; egui can't
/// pick a weight yet, so it is used only for big numbers and the title,
/// where thin is the look the spec asks for. Text is Atkinson Hyperlegible.
fn bundled_font(which: &str) -> Option<&'static [u8]> {
    match which {
        "text" => Some(include_bytes!("../assets/fonts/AtkinsonHyperlegible-Regular.ttf")),
        "bold" => Some(include_bytes!("../assets/fonts/AtkinsonHyperlegible-Bold.ttf")),
        "light" => Some(include_bytes!("../assets/fonts/Outfit-Variable.ttf")),
        _ => None,
    }
}

fn light(s: impl Into<String>, size: f32) -> RichText {
    RichText::new(s).size(size).family(egui::FontFamily::Name("light".into()))
}

fn bold(s: impl Into<String>, size: f32) -> RichText {
    RichText::new(s).size(size).family(egui::FontFamily::Name("bold".into()))
}

fn style(ctx: &egui::Context) {
    fonts(ctx);
    let t = th();
    let mut v = if t.night { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.panel_fill = Color32::TRANSPARENT;
    v.window_fill = if t.night { Color32::from_rgb(0x1b, 0x28, 0x46) } else { Color32::from_rgb(0xf4, 0xf8, 0xfb) };
    v.window_stroke = Stroke::new(1.0, t.glass_edge);
    v.window_corner_radius = CornerRadius::same(16);
    v.menu_corner_radius = CornerRadius::same(14);
    v.extreme_bg_color = t.field;
    v.override_text_color = Some(t.ink);
    v.hyperlink_color = t.accent;
    // selected items in lists keep the normal text colour, so the highlight
    // has to be a light tint (a dark pill made the chosen item unreadable)
    v.selection.bg_fill = t.accent.gamma_multiply(0.30);
    v.selection.stroke = Stroke::new(1.0, t.ink);
    v.handle_shape = egui::style::HandleShape::Circle;
    let round = CornerRadius::same(18);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = round;
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, t.line);
    v.widgets.inactive.bg_fill = t.field;
    v.widgets.inactive.weak_bg_fill = t.field;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, t.glass_edge);
    v.widgets.inactive.fg_stroke = Stroke::new(1.5, t.ink);
    v.widgets.hovered.bg_fill = t.field;
    v.widgets.hovered.weak_bg_fill = t.field;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, t.accent);
    v.widgets.hovered.fg_stroke = Stroke::new(1.5, t.ink);
    v.widgets.active.bg_fill = t.pill;
    v.widgets.active.weak_bg_fill = t.pill;
    v.widgets.active.fg_stroke = Stroke::new(1.5, t.pill_ink);
    v.slider_trailing_fill = true;
    ctx.all_styles_mut(|s| {
        s.visuals = v.clone();
        s.spacing.item_spacing = egui::vec2(10.0, 9.0);
        s.spacing.button_padding = egui::vec2(14.0, 6.0);
        s.spacing.slider_width = 240.0;
        s.spacing.slider_rail_height = 6.0;
        s.spacing.interact_size.y = 30.0;
        for (ts, size) in [(egui::TextStyle::Body, 16.0), (egui::TextStyle::Button, 16.0), (egui::TextStyle::Small, 13.0)] {
            if let Some(f) = s.text_styles.get_mut(&ts) {
                f.size = size;
            }
        }
    });
}

// ---- the sky ---------------------------------------------------------------

fn paint_sky(ui: &egui::Ui) {
    let t = th();
    let r = ui.ctx().content_rect();
    let p = ui.painter();
    let mut mesh = egui::Mesh::default();
    let stops = [(0.0, t.sky[0]), (0.55, t.sky[1]), (1.0, t.sky[2])];
    for w in stops.windows(2) {
        let (y0, c0) = w[0];
        let (y1, c1) = w[1];
        let top = r.top() + r.height() * y0;
        let bot = r.top() + r.height() * y1;
        let i = mesh.vertices.len() as u32;
        mesh.colored_vertex(egui::pos2(r.left(), top), c0);
        mesh.colored_vertex(egui::pos2(r.right(), top), c0);
        mesh.colored_vertex(egui::pos2(r.left(), bot), c1);
        mesh.colored_vertex(egui::pos2(r.right(), bot), c1);
        mesh.add_triangle(i, i + 1, i + 2);
        mesh.add_triangle(i + 1, i + 3, i + 2);
    }
    p.add(egui::Shape::mesh(mesh));
    // sun glow (day) or a soft moon (night), top right
    let sun = egui::pos2(r.left() + r.width() * 0.82, r.top() + r.height() * 0.07);
    let (glow, steps, radius) = if t.night { ((210, 225, 255), 14, 160.0) } else { ((255, 246, 200), 22, 300.0) };
    for i in (1..=steps).rev() {
        let f = i as f32 / steps as f32;
        let a = ((1.0 - f) * (1.0 - f) * if t.night { 26.0 } else { 60.0 }) as u8;
        p.circle_filled(sun, radius * f, rgba_rt(glow.0, glow.1, glow.2, a));
    }
    if t.night {
        p.circle_filled(sun, 16.0, Color32::from_rgb(0xee, 0xf4, 0xfb));
    }
    // clouds
    let cloud = if t.night { white_a(28) } else { white_a(150) };
    for (cx, cy, rx, ry) in [(0.55, 0.07, 120.0, 18.0), (0.60, 0.058, 64.0, 20.0), (0.93, 0.15, 110.0, 16.0), (0.90, 0.14, 56.0, 18.0)] {
        let c = egui::pos2(r.left() + r.width() * cx, r.top() + r.height() * cy);
        p.add(egui::Shape::ellipse_filled(c, egui::vec2(rx, ry), cloud));
    }
    // three layered hills along the bottom, like the Jarvis page
    for (k, (base, amp, phase)) in [(0.84, 22.0, 0.3), (0.89, 18.0, 1.7), (0.94, 12.0, 3.1)].iter().enumerate() {
        let mut pts = Vec::new();
        let n = 48;
        for i in 0..=n {
            let x = r.left() + r.width() * i as f32 / n as f32;
            let u = i as f32 / n as f32 * std::f32::consts::TAU;
            let y = r.top() + r.height() * base + amp * (u * 1.3 + phase).sin() + amp * 0.5 * (u * 2.7 + phase * 2.0).sin();
            pts.push(egui::pos2(x, y));
        }
        pts.push(egui::pos2(r.right(), r.bottom()));
        pts.push(egui::pos2(r.left(), r.bottom()));
        let mut m = egui::Mesh::default();
        let c = t.hills[k];
        let bottom_l = pts.len() as u32 - 1;
        for (i, q) in pts.iter().enumerate() {
            m.colored_vertex(*q, c);
            let _ = i;
        }
        // fan from each top point down to the bottom edge
        for i in 0..n as u32 {
            let a = i;
            let b = i + 1;
            let bl = m.vertices.len() as u32;
            m.colored_vertex(egui::pos2(pts[i as usize].x, r.bottom()), c);
            m.colored_vertex(egui::pos2(pts[b as usize].x, r.bottom()), c);
            m.add_triangle(a, b, bl);
            m.add_triangle(b, bl + 1, bl);
        }
        let _ = bottom_l;
        p.add(egui::Shape::mesh(m));
    }
}

fn rgba_rt(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

// ---- building blocks ------------------------------------------------------

fn glass_frame(radius: u8) -> egui::Frame {
    let t = th();
    egui::Frame::new()
        .fill(t.glass)
        .stroke(Stroke::new(1.0, t.glass_edge))
        .corner_radius(CornerRadius::same(radius))
        .shadow(egui::Shadow { offset: [0, 14], blur: 36, spread: 0, color: Color32::from_rgba_premultiplied(20, 40, 60, 40) })
}

fn card<R>(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    glass_frame(28)
        .inner_margin(egui::Margin::symmetric(26, 20))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !title.is_empty() {
                ui.label(RichText::new(title).size(22.0).color(th().ink));
                ui.add_space(6.0);
            }
            add(ui)
        })
        .inner
}

/// The Jarvis nav: a glass pill with the selected item as a dark pill.
fn pills(ui: &mut egui::Ui, items: &[String], sel: &mut usize) -> bool {
    let t = th();
    let mut changed = false;
    glass_frame(30).inner_margin(6).show(ui, |ui| {
        ui.horizontal(|ui| {
            for (i, name) in items.iter().enumerate() {
                let on = *sel == i;
                let b = egui::Button::new(RichText::new(name).size(16.0).color(if on { t.pill_ink } else { t.ink }))
                    .fill(if on { t.pill } else { Color32::TRANSPARENT })
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(24))
                    .min_size(egui::vec2(88.0, 38.0));
                if ui.add(b).clicked() && !on {
                    *sel = i;
                    changed = true;
                }
            }
        });
    });
    changed
}

fn status_pill(ui: &mut egui::Ui, ok: bool, text: &str) {
    let t = th();
    glass_frame(30).inner_margin(egui::Margin::symmetric(16, 8)).show(ui, |ui| {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
            let c = if ok { t.good } else { t.warn };
            ui.painter().circle_filled(rect.center(), 9.0, c.gamma_multiply(0.25));
            ui.painter().circle_filled(rect.center(), 6.0, c);
            ui.label(RichText::new(text).size(15.0).color(if ok && !t.night { Color32::from_rgb(0x25, 0x6b, 0x46) } else { t.ink }));
        });
    });
}

fn meter(ui: &mut egui::Ui, level_db: f64) {
    let t = th();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 10.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(5), t.line);
    let frac = ((level_db + 60.0) / 60.0).clamp(0.0, 1.0) as f32;
    if frac > 0.0 {
        let mut fr = rect;
        fr.set_width(rect.width() * frac);
        let c = if level_db > -3.0 { t.brand } else if level_db > -12.0 { t.warn } else { t.good };
        p.rect_filled(fr, CornerRadius::same(5), c);
    }
}

fn eq_editor(ui: &mut egui::Ui, id: &str, eq: &mut Value, presets: &[(&str, [f64; 10])]) -> bool {
    let t = th();
    let mut changed = false;
    let mut gains: Vec<f64> = (0..10).map(|i| eq["gains"][i].as_f64().unwrap_or(0.0)).collect();
    let cur = eq["preset"].as_str().unwrap_or("Custom").to_string();
    ui.horizontal(|ui| {
        ui.label("Preset");
        egui::ComboBox::from_id_salt(format!("{id}-preset")).width(200.0).selected_text(&cur).show_ui(ui, |ui| {
            for (name, g) in presets {
                if ui.selectable_label(cur == *name, *name).clicked() {
                    gains = g.to_vec();
                    eq["preset"] = json!(name);
                    changed = true;
                }
            }
        });
        let mut head = eq["headroom"].as_bool().unwrap_or(true);
        if ui.checkbox(&mut head, "Headroom (never clips)").changed() {
            eq["headroom"] = json!(head);
            changed = true;
        }
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().slider_width = 150.0;
        ui.visuals_mut().slider_trailing_fill = false;
        for (i, g) in gains.iter_mut().enumerate() {
            ui.vertical(|ui| {
                ui.set_width(48.0);
                let r = ui.add(egui::Slider::new(g, -12.0..=12.0).vertical().step_by(0.5).show_value(false));
                ui.label(RichText::new(format!("{:+.0}", g)).size(15.0).color(t.ink));
                ui.label(RichText::new(EQ_FREQS[i]).size(12.0).color(t.soft));
                if r.changed() {
                    changed = true;
                    eq["preset"] = json!("Custom");
                }
            });
        }
    });
    if changed {
        eq["gains"] = json!(gains);
    }
    changed
}

// ---- the window ----------------------------------------------------------

impl eframe::App for SettingsApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let t = th();
        let ctx = ui.ctx().clone();
        self.read_status();
        paint_sky(ui);

        egui::Panel::bottom("nav")
            .frame(egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 0, top: 6, bottom: 18 }))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    let names: Vec<String> = TABS.iter().map(|s| s.to_string()).collect();
                    let w = 96.0 * TABS.len() as f32 + 12.0;
                    ui.allocate_ui(egui::vec2(w, 52.0), |ui| {
                        pills(ui, &names, &mut self.tab);
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(egui::Margin { left: 28, right: 28, top: 22, bottom: 6 }))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(bold("40", 36.0).color(t.brand));
                    ui.label(light("SimMixer", 36.0).color(t.ink));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (ok, text) = if !self.status_fresh {
                            (false, "Engine not running".to_string())
                        } else {
                            (self.status["ok"].as_bool().unwrap_or(false), self.status["status"].as_str().unwrap_or("").to_string())
                        };
                        status_pill(ui, ok, &text);
                        if !self.saved_msg.is_empty() {
                            ui.label(RichText::new(&self.saved_msg).size(14.0).color(t.soft));
                        }
                    });
                });
                ui.add_space(14.0);
                egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                    0 => self.mixer_tab(ui),
                    1 => self.eq_tab(ui),
                    2 => self.mic_tab(ui),
                    3 => self.devices_tab(ui),
                    _ => self.health_tab(ui),
                });
            });
        self.save_if_due();
        ctx.request_repaint_after(Duration::from_millis(if self.dirty_at.is_some() { 60 } else { 120 }));
    }

    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] {
        th().sky[2].to_normalized_gamma_f32()
    }
}

impl SettingsApp {
    fn channels(&mut self) -> Vec<(u64, String, String, String)> {
        self.profile()["channels"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|c| {
                        (
                            c["knob"].as_u64().unwrap_or(0),
                            c["name"].as_str().unwrap_or("").to_string(),
                            c["source"].as_str().unwrap_or("").to_string(),
                            c["eq"]["preset"].as_str().unwrap_or("Flat").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Four glass cards: big thin knob number, live meter, EQ preset, cable.
    fn mixer_tab(&mut self, ui: &mut egui::Ui) {
        let t = th();
        let chans = self.channels();
        let cols = if ui.available_width() > 640.0 { 2 } else { 1 };
        for row in chans.chunks(cols) {
            let sts: Vec<Value> = row.iter().map(|c| self.chan_status(c.0).cloned().unwrap_or(Value::Null)).collect();
            ui.columns(cols, |cs| {
                for (ci, (knob, name, source, preset)) in row.iter().enumerate() {
                    let st = &sts[ci];
                    let ui = &mut cs[ci];
                    {
                        card(ui, "", |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(name).size(22.0).color(t.ink));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(RichText::new(format!("Knob {knob}")).size(14.0).color(t.soft));
                                });
                            });
                            let pct = st["percent"].as_i64();
                            ui.horizontal(|ui| {
                                ui.label(light(pct.map(|p| p.to_string()).unwrap_or("-".into()), 64.0).color(t.ink));
                                ui.label(light("%", 26.0).color(t.soft));
                            });
                            meter(ui, st["level_db"].as_f64().unwrap_or(-60.0));
                            ui.add_space(4.0);
                            ui.label(RichText::new(format!("EQ  {preset}")).size(14.0).color(t.soft));
                            ui.label(RichText::new(source.trim_end_matches(" (VB-Audio Virtual").trim_end_matches(" (VB-Audio Cable")).size(14.0).color(t.soft));
                        });
                    }
                }
            });
            ui.add_space(14.0);
        }
    }

    fn eq_tab(&mut self, ui: &mut egui::Ui) {
        let chans = self.channels();
        if chans.is_empty() {
            return;
        }
        let names: Vec<String> = chans.iter().map(|c| c.1.clone()).collect();
        self.eq_chan = self.eq_chan.min(chans.len() - 1);
        pills(ui, &names, &mut self.eq_chan);
        ui.add_space(12.0);
        let i = self.eq_chan;
        let mut changed = false;
        let title = format!("{} EQ", names[i]);
        let ch = &mut self.profile()["channels"][i];
        if ch["eq"].is_null() {
            ch["eq"] = json!({"preset": "Flat", "gains": [0, 0, 0, 0, 0, 0, 0, 0, 0, 0], "headroom": true});
        }
        card(ui, &title, |ui| {
            if eq_editor(ui, &format!("eq{i}"), &mut ch["eq"], &EQ_BUILTIN) {
                changed = true;
            }
        });
        if changed {
            self.touch();
        }
    }

    fn mic_tab(&mut self, ui: &mut egui::Ui) {
        let t = th();
        let inputs = self.devices.inputs.clone();
        let (lin, lout) = (self.status["mic"]["in"].as_f64().unwrap_or(0.0), self.status["mic"]["out"].as_f64().unwrap_or(0.0));
        let mut changed = false;
        let m = &mut self.root["mic"];
        card(ui, "Microphone", |ui| {
            let mut on = m["on"].as_bool().unwrap_or(false);
            if ui.checkbox(&mut on, "Clean up my mic (to CABLE-D for iRacing and Discord)").changed() {
                m["on"] = json!(on);
                changed = true;
            }
            ui.horizontal(|ui| {
                ui.label("Mic");
                let cur = m["source"].as_str().unwrap_or("").to_string();
                egui::ComboBox::from_id_salt("micsrc").width(340.0).selected_text(&cur).show_ui(ui, |ui| {
                    for d in inputs.iter().filter(|d| !looks_like_cable(d)) {
                        if ui.selectable_label(*d == cur, d).clicked() {
                            m["source"] = json!(d);
                            changed = true;
                        }
                    }
                });
            });
            let db = |v: f64| if v > 1e-5 { (20.0 * v.log10()).max(-60.0) } else { -60.0 };
            ui.label(RichText::new("Your voice in").size(13.0).color(t.soft));
            meter(ui, db(lin));
            ui.label(RichText::new("After clean-up").size(13.0).color(t.soft));
            meter(ui, db(lout));
        });
        ui.add_space(14.0);
        card(ui, "Clean-up", |ui| {
            let mut slider = |ui: &mut egui::Ui, key: &str, label: &str, lo: f64, hi: f64, step: f64, unit: &str, def: f64| {
                let mut v = m[key].as_f64().unwrap_or(def);
                ui.horizontal(|ui| {
                    ui.add_sized([170.0, 24.0], egui::Label::new(label));
                    if ui.add(egui::Slider::new(&mut v, lo..=hi).step_by(step).suffix(unit)).changed() {
                        m[key] = json!(v);
                        changed = true;
                    }
                });
            };
            slider(ui, "gain_db", "Gain", -12.0, 24.0, 0.5, " dB", 0.0);
            slider(ui, "gate_db", "Gate opens above", -80.0, -20.0, 1.0, " dB", -50.0);
            slider(ui, "nr_mix", "Noise removal", 0.0, 100.0, 5.0, " %", 100.0);
            let mut toggle = |ui: &mut egui::Ui, key: &str, label: &str, def: bool| {
                let mut b = m[key].as_bool().unwrap_or(def);
                if ui.checkbox(&mut b, label).changed() {
                    m[key] = json!(b);
                    changed = true;
                }
            };
            ui.horizontal_wrapped(|ui| {
                toggle(ui, "gate_on", "Gate", true);
                toggle(ui, "leveller", "Leveller", false);
                toggle(ui, "limiter", "Limiter", true);
                toggle(ui, "hpf", "Cut rumble", true);
                toggle(ui, "eq_on", "EQ", true);
                toggle(ui, "bypass", "Bypass (plain mic)", false);
            });
        });
        ui.add_space(14.0);
        if m["eq"].is_null() {
            m["eq"] = json!({"preset": "Flat", "gains": [0, 0, 0, 0, 0, 0, 0, 0, 0, 0], "headroom": false});
        }
        card(ui, "Mic EQ", |ui| {
            if eq_editor(ui, "miceq", &mut m["eq"], &EQ_MIC) {
                changed = true;
            }
        });
        if changed {
            self.touch();
        }
    }

    fn devices_tab(&mut self, ui: &mut egui::Ui) {
        let t = th();
        let outputs = self.devices.outputs.clone();
        let inputs = self.devices.inputs.clone();
        let mut changed = false;
        let boost_now = self.profile()["boost"].as_f64().unwrap_or(2.5);
        {
            let root = &mut self.root;
            card(ui, "Headset", |ui| {
                ui.horizontal(|ui| {
                    ui.label("Play through");
                    let cur = root["speakers"].as_str().unwrap_or("").to_string();
                    egui::ComboBox::from_id_salt("spk").width(340.0).selected_text(&cur).show_ui(ui, |ui| {
                        for d in &outputs {
                            if ui.selectable_label(*d == cur, d).clicked() {
                                root["speakers"] = json!(d);
                                changed = true;
                            }
                        }
                    });
                });
                let mut ex = root["engine_exclusive_out"].as_bool().unwrap_or(true);
                if ui.checkbox(&mut ex, "Exclusive output (lowest delay)").changed() {
                    root["engine_exclusive_out"] = json!(ex);
                    changed = true;
                }
                ui.horizontal(|ui| {
                    ui.label("Output buffer");
                    let opts = [None, Some(5.0), Some(10.0)];
                    let cur = root["engine_period_ms"].as_f64();
                    let mut sel = opts.iter().position(|o| *o == cur).unwrap_or(0);
                    let names = vec!["Smallest".to_string(), "5 ms".into(), "10 ms".into()];
                    if pills(ui, &names, &mut sel) {
                        root["engine_period_ms"] = match opts[sel] {
                            Some(x) => json!(x),
                            None => Value::Null,
                        };
                        changed = true;
                    }
                });
                let mut pop = root["popups"].as_bool().unwrap_or(true);
                if ui.checkbox(&mut pop, "Show the level popup when a knob turns").changed() {
                    root["popups"] = json!(pop);
                    changed = true;
                }
                let mut auto = crate::autostart::enabled();
                if ui.checkbox(&mut auto, "Start SimMixer with Windows").changed() {
                    let _ = crate::autostart::set(auto);
                }
            });
        }
        ui.add_space(14.0);
        let n = self.profile()["channels"].as_array().map(|a| a.len()).unwrap_or(0);
        let mut knob_changes = false;
        {
            let prof = self.profile();
            card(ui, "Knobs", |ui| {
                for i in 0..n {
                    let ch = &mut prof["channels"][i];
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{}", ch["knob"].as_u64().unwrap_or(0))).size(14.0).color(t.soft));
                        let mut name = ch["name"].as_str().unwrap_or("").to_string();
                        if ui.add(egui::TextEdit::singleline(&mut name).desired_width(170.0)).changed() {
                            ch["name"] = json!(name);
                            knob_changes = true;
                        }
                        let cur = ch["source"].as_str().unwrap_or("").to_string();
                        egui::ComboBox::from_id_salt(format!("src{i}")).width(280.0).selected_text(&cur).show_ui(ui, |ui| {
                            for d in inputs.iter().filter(|d| looks_like_cable(d)) {
                                if ui.selectable_label(d.starts_with(&cur), d).clicked() {
                                    ch["source"] = json!(d);
                                    knob_changes = true;
                                }
                            }
                        });
                    });
                }
            });
        }
        ui.add_space(14.0);
        let mut boost = boost_now;
        card(ui, "Loudness", |ui| {
            ui.horizontal(|ui| {
                ui.label("Boost");
                ui.add(egui::Slider::new(&mut boost, 1.0..=6.0).step_by(0.5));
            });
            ui.label(RichText::new("Knob at 100% plays this many times louder; the limiter keeps it clean.").size(14.0).color(t.soft));
        });
        if boost != boost_now {
            self.profile()["boost"] = json!(boost);
            changed = true;
        }
        if changed || knob_changes {
            self.touch();
        }
    }

    /// "Check for updates" and what came of it; installs only on a second click.
    fn updates_card(&mut self, ui: &mut egui::Ui) {
        let t = th();
        let (mut check, mut install) = (false, None);
        card(ui, "Updates", |ui| {
            ui.horizontal(|ui| {
                let p = self.update.lock().unwrap();
                let idle = !matches!(*p, Progress::Working(_) | Progress::Installed(_));
                check = ui.add_enabled(idle, egui::Button::new("Check for updates")).clicked();
                let (text, c) = match &*p {
                    Progress::Idle => ("Also checked when SimMixer starts with Windows.".to_string(), t.soft),
                    Progress::Working(s) => (s.to_string(), t.soft),
                    Progress::UpToDate => (format!("You have the latest version ({}).", env!("CARGO_PKG_VERSION")), t.good),
                    Progress::Found(rel) => (format!("{} is out.", rel.tag), t.ink),
                    Progress::Failed(e) => (e.clone(), t.warn),
                    Progress::Installed(s) => (s.clone(), t.good),
                };
                ui.label(RichText::new(text).color(c));
                if let Progress::Found(rel) = &*p {
                    if ui.button("Install (sound stops for a few seconds)").clicked() {
                        install = Some(rel.clone());
                    }
                }
            });
        });
        if check {
            updater::check_from_settings(self.update.clone());
        } else if let Some(rel) = install {
            let log = crate::config::home().join("simmixer_engine.log");
            updater::install_from_settings(rel, self.update.clone(), move |m| crate::log_line(&log, m));
        }
    }

    fn health_tab(&mut self, ui: &mut egui::Ui) {
        let t = th();
        let s = self.status.clone();
        card(ui, "Engine", |ui| {
            if !self.status_fresh {
                ui.label(RichText::new("The engine isn't running. Start it from the Start menu or the tray.").color(t.warn));
                return;
            }
            let row = |ui: &mut egui::Ui, k: &str, v: String| {
                ui.horizontal(|ui| {
                    ui.add_sized([150.0, 22.0], egui::Label::new(RichText::new(k).color(t.soft)));
                    ui.label(v);
                });
            };
            row(ui, "Version", s["version"].as_str().unwrap_or("").to_string());
            row(ui, "Headset", s["output"].as_str().unwrap_or("").to_string());
            row(ui, "Output period", format!("{:.2} ms", s["period_ms"].as_f64().unwrap_or(0.0)));
            row(ui, "Windows volumes", s["volumes"].as_str().unwrap_or("").to_string());
            ui.horizontal(|ui| {
                ui.add_sized([150.0, 22.0], egui::Label::new(RichText::new("Mic").color(t.soft)));
                let m = &s["mic"];
                if m["silent"].as_bool().unwrap_or(false) {
                    ui.label(RichText::new("No sound at all. Check the mute button, the mic arm and that the headset is on, then say something.").color(t.warn));
                } else {
                    ui.label(if m["on"].as_bool().unwrap_or(true) { "OK" } else { "Clean-up is off" });
                }
            });
        });
        ui.add_space(14.0);
        self.updates_card(ui);
        ui.add_space(14.0);
        card(ui, "Channels", |ui| {
            for c in s["channels"].as_array().cloned().unwrap_or_default() {
                ui.horizontal(|ui| {
                    ui.add_sized([150.0, 22.0], egui::Label::new(c["name"].as_str().unwrap_or("")));
                    let st = c["starves"].as_u64().unwrap_or(0);
                    let silent = c["silent_starves"].as_u64().unwrap_or(0);
                    ui.label(RichText::new(if st == 0 { "no dropouts".to_string() } else { format!("{st} dropouts since start") }).color(if st == 0 { t.good } else { t.warn }));
                    if silent > 0 {
                        ui.label(RichText::new(format!("(+{silent} while silent, not audible)")).size(14.0).color(t.soft));
                    }
                });
            }
            ui.add_space(6.0);
            if ui.button("Open the engine log").clicked() {
                let _ = std::process::Command::new("explorer").arg(crate::config::home().join("simmixer_engine.log")).spawn();
            }
        });
    }
}

pub fn run() {
    // one settings window at a time
    unsafe {
        use windows::core::w;
        use windows::Win32::System::Threading::CreateMutexW;
        let h = CreateMutexW(None, true, w!("Local\\SimMixerEngineSettings"));
        if windows::Win32::Foundation::GetLastError() == windows::Win32::Foundation::ERROR_ALREADY_EXISTS {
            let _ = h;
            return;
        }
    }
    let mut vp = egui::ViewportBuilder::default()
        .with_title("SimMixer settings")
        .with_inner_size([900.0, 800.0])
        .with_min_inner_size([620.0, 520.0]);
    if let Ok(i) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/mark256.png")) {
        vp = vp.with_icon(i);
    }
    let opts = eframe::NativeOptions { viewport: vp, ..Default::default() };
    let _ = eframe::run_native("SimMixer settings", opts, Box::new(|cc| Ok(Box::new(SettingsApp::new(cc)))));
}
