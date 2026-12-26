//! Settings window (`simmixer-engine.exe --settings`), in black and red
//! with frosted glass panels over the user's own picture (see glass.rs).
//! Edits simmixer.json in place, keeping every field it doesn't know about,
//! and saves 150 ms after a change; the running engine applies EQ/boost/mic
//! changes live and restarts itself only when devices change. Live levels
//! and status come from simmixer_engine_status.json, written by the engine.

use eframe::egui::{self, Color32, CornerRadius, RichText, Shape, Stroke};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use crate::updater::{self, Progress};

// ---- theme ---------------------------------------------------------------
/// Red is the brand and means "selected"; it never means trouble. Faults and
/// loud levels are amber.
struct Theme {
    ink: Color32,
    soft: Color32,
    line: Color32,
    field: Color32,
    menu: Color32,
    accent: Color32,
    good: Color32,
    warn: Color32,
    warn_ink: Color32,
}

const THEME: Theme = Theme {
    ink: Color32::from_rgb(0xf6, 0xf6, 0xf7),
    soft: Color32::from_rgb(0xd0, 0xd0, 0xd6),
    line: Color32::from_rgba_premultiplied(34, 34, 34, 34),
    field: Color32::from_rgba_premultiplied(8, 8, 9, 150),
    menu: Color32::from_rgb(0x1b, 0x1b, 0x1d),
    accent: Color32::from_rgb(0xd8, 0x10, 0x10),
    good: Color32::from_rgb(0x5f, 0xe0, 0x9a),
    warn: Color32::from_rgb(0xff, 0xb8, 0x1c),
    warn_ink: Color32::from_rgb(0x24, 0x18, 0x00),
};

fn th() -> &'static Theme {
    &THEME
}

const EQ_FREQS: [&str; 10] = ["32", "64", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];
const EQ_BUILTIN: [(&str, [f64; 10]); 8] = [
    ("Flat", [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
    // Measured on iRacing laps in 7 cars: tyre scrub is a hump at about
    // 700-900 Hz in all of them. Both lift that, keep the bass, and ease
    // 4-8 kHz, where the spotter's consonants sit. 2 kHz is cut less, because
    // clean laps don't show how much of a big slide is up there. Open wheelers put more of
    // their engine note at 200-230 Hz, so 250 Hz comes down instead of 500.
    ("iRacing sports car", [0.0, 1.0, 1.0, 0.0, -2.0, 4.0, -1.0, -3.0, -3.0, 0.0]),
    ("iRacing open wheeler", [0.0, 1.0, 1.0, -2.0, 0.0, 4.0, -1.0, -2.0, -2.0, 0.0]),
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
/// Content width from which the panels move aside for the picture.
const ROOMY: f32 = 940.0;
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
    /// heights of the panels that sit at the bottom, from the last frame
    mixer_row: f32,
    eq_row: f32,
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
            mixer_row: 250.0,
            eq_row: 300.0,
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

/// The bundled fonts (assets/fonts), else Windows' Segoe UI.
fn fonts(ctx: &egui::Context) {
    let mut f = egui::FontDefinitions::default();
    let win = std::path::Path::new(r"C:\Windows\Fonts");
    let bundled: [(&str, Option<&'static [u8]>); 3] = [("text", bundled_font("text")), ("number", bundled_font("number")), ("title", bundled_font("title"))];
    let fallback = [("text", "segoeui.ttf"), ("number", "seguisbi.ttf"), ("title", "seguisb.ttf")];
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
    for fam in ["number", "title"] {
        let mut list: Vec<String> = Vec::new();
        if f.font_data.contains_key(fam) {
            list.push(fam.into());
        }
        list.extend(base.iter().cloned());
        f.families.insert(egui::FontFamily::Name(fam.into()), list);
    }
    ctx.set_fonts(f);
}

/// Compiled in (assets/fonts, OFL; licences alongside). Barlow Condensed has
/// the same shapes as the lettering in the logo; its leaning cut is for the
/// big numbers. Text is Atkinson Hyperlegible.
fn bundled_font(which: &str) -> Option<&'static [u8]> {
    match which {
        "text" => Some(include_bytes!("../assets/fonts/AtkinsonHyperlegible-Regular.ttf")),
        "title" => Some(include_bytes!("../assets/fonts/BarlowCondensed-Medium.ttf")),
        "number" => Some(include_bytes!("../assets/fonts/BarlowCondensed-SemiBoldItalic.ttf")),
        _ => None,
    }
}

fn number(s: impl Into<String>, size: f32) -> RichText {
    RichText::new(s).size(size).family(egui::FontFamily::Name("number".into()))
}

fn title(s: impl Into<String>, size: f32) -> RichText {
    RichText::new(s).size(size).family(egui::FontFamily::Name("title".into())).color(th().ink)
}

fn style(ctx: &egui::Context) {
    fonts(ctx);
    let t = th();
    let mut v = egui::Visuals::dark();
    v.panel_fill = Color32::TRANSPARENT;
    v.window_fill = t.menu;
    v.window_stroke = Stroke::new(1.0, t.line);
    v.window_corner_radius = CornerRadius::same(16);
    v.menu_corner_radius = CornerRadius::same(14);
    v.extreme_bg_color = t.field;
    v.override_text_color = Some(t.ink);
    v.hyperlink_color = t.accent;
    v.selection.bg_fill = t.accent;
    v.selection.stroke = Stroke::new(1.0, t.ink);
    v.handle_shape = egui::style::HandleShape::Circle;
    let round = CornerRadius::same(18);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = round;
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, t.line);
    v.widgets.inactive.bg_fill = t.field;
    v.widgets.inactive.weak_bg_fill = t.field;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, t.line);
    v.widgets.inactive.fg_stroke = Stroke::new(1.5, t.ink);
    v.widgets.hovered.bg_fill = t.field;
    v.widgets.hovered.weak_bg_fill = t.field;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, t.soft);
    v.widgets.hovered.fg_stroke = Stroke::new(1.5, t.ink);
    v.widgets.active.bg_fill = t.accent;
    v.widgets.active.weak_bg_fill = t.accent;
    v.widgets.active.fg_stroke = Stroke::new(1.5, t.ink);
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

// ---- building blocks ------------------------------------------------------

/// Contents on a sheet of glass. The sheet goes underneath once its size is
/// known.
fn glass<R>(ui: &mut egui::Ui, radius: f32, margin: impl Into<egui::Margin>, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let under = ui.painter().add(Shape::Noop);
    let right = ui.max_rect().right();
    let r = egui::Frame::new().inner_margin(margin).show(ui, add);
    let mut rect = r.response.rect;
    if rect.left() < right {
        rect.max.x = rect.max.x.min(right);
    }
    ui.painter().set(under, crate::glass::sheet(ui.ctx(), rect, radius));
    r.inner
}

fn card<R>(ui: &mut egui::Ui, heading: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    glass(ui, 26.0, egui::Margin::symmetric(26, 20), |ui| {
        ui.set_width(ui.available_width());
        if !heading.is_empty() {
            ui.label(title(heading, 26.0));
            ui.add_space(6.0);
        }
        add(ui)
    })
}

/// Text that breaks onto more lines instead of widening its panel.
fn para(ui: &mut egui::Ui, text: RichText) {
    ui.add(egui::Label::new(text).wrap());
}

/// One line, cut with "..." where the space ends; the rest shows on hover.
fn line(ui: &mut egui::Ui, text: RichText) {
    ui.add(egui::Label::new(text).truncate());
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max - 1).collect();
    format!("{}\u{2026}", cut.trim_end())
}

/// The engine's own words for its output, in plain ones.
fn plain_output(mode: &str, period_ms: f64) -> String {
    match mode.split_whitespace().next().unwrap_or("") {
        "exclusive" => format!("Exclusive (lowest delay), {period_ms:.0} ms buffer"),
        "shared" => format!("Shared with other apps, {period_ms:.0} ms buffer"),
        _ => mode.to_string(),
    }
}

const WRONG_OUTPUT: &str = "default output is '";

/// The fault, short enough for the pill in the title row.
fn plain_status(s: &str) -> String {
    if s.starts_with(WRONG_OUTPUT) { "Windows is playing to the wrong device".into() } else { shorten(s, 44) }
}

fn plain_volumes(v: &str) -> String {
    let v = v.trim_start_matches("WARNING ");
    if let Some(name) = v.strip_prefix(WRONG_OUTPUT).and_then(|r| r.split("', not").next()) {
        format!("Left alone, because Windows plays to {name}. Set the Windows default output to CABLE Input so knob 1 works.")
    } else if v.contains("unknown") {
        v.to_string()
    } else if v.contains("raised") {
        "Turned back up to 100%".into()
    } else if v.contains("held at 100%") {
        "Kept at 100%".into()
    } else {
        v.to_string()
    }
}

/// The knob level, set like the logo: white, with a red copy set back up and
/// to the right.
fn race_number(ui: &mut egui::Ui, pct: Option<i64>) {
    let t = th();
    let size = 76.0;
    let text = pct.map(|p| p.to_string()).unwrap_or("-".into());
    let font = egui::FontId::new(size, egui::FontFamily::Name("number".into()));
    let g = ui.painter().layout_no_wrap(text, font, Color32::PLACEHOLDER);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(g.size().x + size * 0.12, g.size().y), egui::Sense::hover());
    let p = ui.painter();
    let live = pct.is_some_and(|v| v > 0);
    if live {
        p.galley(rect.min + egui::vec2(0.115, -0.055) * size, g.clone(), t.accent);
        p.galley(rect.min + egui::vec2(0.045, -0.022) * size, g.clone(), Color32::from_rgb(14, 14, 15));
    }
    p.galley(rect.min, g, if live { t.ink } else { t.soft });
    ui.label(number("%", 30.0).color(t.soft));
}

/// A glass bar with the selected item as a red pill.
fn pills(ui: &mut egui::Ui, items: &[String], sel: &mut usize) -> bool {
    let t = th();
    let mut changed = false;
    glass(ui, 25.0, 6, |ui| {
        ui.horizontal(|ui| {
            for (i, name) in items.iter().enumerate() {
                let on = *sel == i;
                let b = egui::Button::new(RichText::new(name).size(16.0).color(t.ink))
                    .fill(if on { t.accent } else { Color32::TRANSPARENT })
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

/// Quiet glass when all is well; solid amber with a "!" when it isn't, so a
/// fault can't be taken for part of the red theme.
fn status_pill(ui: &mut egui::Ui, ok: bool, text: &str) {
    let t = th();
    let row = |ui: &mut egui::Ui| {
        ui.horizontal(|ui| {
            // the title row runs right to left, so the text comes first
            ui.label(RichText::new(plain_status(text)).size(15.0).color(if ok { t.ink } else { t.warn_ink }));
            let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
            let p = ui.painter();
            if ok {
                p.circle_filled(rect.center(), 5.0, t.good);
            } else {
                p.circle_filled(rect.center(), 9.0, t.warn_ink);
                p.text(rect.center(), egui::Align2::CENTER_CENTER, "!", egui::FontId::new(15.0, egui::FontFamily::Name("title".into())), t.warn);
            }
        });
    };
    let margin = egui::Margin::symmetric(16, 8);
    if ok {
        glass(ui, 24.0, margin, row);
    } else {
        egui::Frame::new().fill(t.warn).corner_radius(CornerRadius::same(24)).inner_margin(margin).show(ui, row);
    }
}

/// At or below this the headset's battery is shown in amber.
const BATTERY_LOW: u64 = 15;

/// A small battery and its figure, on the same glass as the status pill.
/// Nothing at all unless the headset is on and has answered.
fn battery_pill(ui: &mut egui::Ui, b: &Value) {
    let t = th();
    let level = b["percent"].as_u64();
    let (text, hint) = match (b["state"].as_str(), level) {
        (Some("level"), Some(p)) => (format!("{p}%"), "Headset battery, estimated from its voltage"),
        (Some("charging"), _) => ("Charging".to_string(), "The headset is on its charging cable"),
        _ => return,
    };
    let c = if level.is_some_and(|p| p <= BATTERY_LOW) { t.warn } else { t.ink };
    let r = ui.scope(|ui| {
        glass(ui, 24.0, egui::Margin::symmetric(14, 8), |ui| {
            ui.horizontal(|ui| {
                // right to left, like the rest of the title row
                ui.label(RichText::new(text).size(15.0).color(c));
                let (rect, _) = ui.allocate_exact_size(egui::vec2(25.0, 18.0), egui::Sense::hover());
                let p = ui.painter();
                let case = egui::Rect::from_min_size(rect.left_center() - egui::vec2(0.0, 6.0), egui::vec2(22.0, 12.0));
                p.rect_stroke(case, 3.0, Stroke::new(1.5, c), egui::StrokeKind::Inside);
                p.rect_filled(egui::Rect::from_center_size(case.right_center() + egui::vec2(1.5, 0.0), egui::vec2(2.0, 5.0)), 1.0, c);
                if let Some(pct) = level {
                    let mut fill = case.shrink(3.0);
                    fill.set_width((fill.width() * pct as f32 / 100.0).max(1.5));
                    p.rect_filled(fill, 1.0, c);
                } else {
                    let m = case.center();
                    let bolt = [(1.5, -4.5), (-3.0, 0.8), (-0.3, 0.8), (-1.5, 4.5), (3.0, -0.8), (0.3, -0.8)];
                    for tri in [[0, 1, 2], [3, 4, 5]] {
                        p.add(Shape::convex_polygon(tri.iter().map(|i| m + egui::vec2(bolt[*i].0, bolt[*i].1)).collect(), c, Stroke::NONE));
                    }
                }
            });
        });
    });
    r.response.on_hover_text(hint);
}

/// A row of shift lights: white up to -12 dB, amber above it.
fn meter(ui: &mut egui::Ui, level_db: f64) {
    let t = th();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 12.0), egui::Sense::hover());
    let p = ui.painter();
    let lean = rect.height() * 0.16;
    let lights = ((rect.width() - lean) / 9.0).max(10.0) as usize;
    let pitch = (rect.width() - lean) / lights as f32;
    for i in 0..lights {
        let db = -60.0 + 60.0 * (i + 1) as f64 / lights as f64;
        let c = match (db <= level_db, db > -12.0) {
            (true, true) => t.warn,
            (true, false) => t.ink,
            (false, _) => t.line,
        };
        let x = rect.left() + pitch * i as f32;
        let w = pitch * 0.68;
        let pts = vec![egui::pos2(x + lean, rect.top()), egui::pos2(x + lean + w, rect.top()), egui::pos2(x + w, rect.bottom()), egui::pos2(x, rect.bottom())];
        p.add(Shape::convex_polygon(pts, c, Stroke::NONE));
    }
}

/// Skip down so that something `height` tall ends at the bottom of the view.
fn sink(ui: &mut egui::Ui, height: f32) {
    ui.add_space((ui.clip_rect().bottom() - ui.cursor().top() - height).max(0.0));
}

/// A left-aligned caption of a fixed width, so the values beside it line up.
fn caption(ui: &mut egui::Ui, width: f32, text: RichText) {
    ui.allocate_ui_with_layout(egui::vec2(width, 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.set_min_width(width);
        ui.label(text);
    });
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
        let band = ((ui.available_width() + 10.0) / 10.0 - 10.0).clamp(40.0, 106.0);
        for (i, g) in gains.iter_mut().enumerate() {
            ui.vertical(|ui| {
                ui.set_width(band);
                let r = ui.add(egui::Slider::new(g, -12.0..=12.0).vertical().step_by(0.5).show_value(false));
                // centred under the slider, not on the column
                for (text, size, c) in [(format!("{:+.0}", g), 15.0, t.ink), (EQ_FREQS[i].to_string(), 13.0, t.soft)] {
                    let (row, _) = ui.allocate_exact_size(egui::vec2(band, size * 1.3), egui::Sense::hover());
                    ui.painter().text(egui::pos2(r.rect.center().x, row.center().y), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(size), c);
                }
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
        crate::glass::backdrop(ui);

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
                    // darker than the panels, so the logo's red stands clear
                    glass(ui, 24.0, 0, |ui| {
                        egui::Frame::new().fill(Color32::from_black_alpha(150)).corner_radius(24).inner_margin(egui::Margin { left: 16, right: 22, top: 6, bottom: 6 }).show(ui, |ui| {
                            crate::glass::logo(ui);
                            ui.add_space(2.0);
                            ui.label(title("SimMixer", 34.0));
                        });
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (ok, text) = if !self.status_fresh {
                            (false, "Engine not running".to_string())
                        } else {
                            (self.status["ok"].as_bool().unwrap_or(false), self.status["status"].as_str().unwrap_or("").to_string())
                        };
                        status_pill(ui, ok, &text);
                        // a long fault in a narrow window needs the room more
                        if self.status_fresh && ui.available_width() > 130.0 {
                            battery_pill(ui, &self.status["battery"]);
                        }
                        if !self.saved_msg.is_empty() {
                            ui.label(RichText::new(&self.saved_msg).size(14.0).color(t.soft));
                        }
                    });
                });
                ui.add_space(14.0);
                // the long tabs run down the right side of a wide window, so
                // the picture stays in view on the left
                let mut area = ui.available_rect_before_wrap();
                if self.tab > 1 && area.width() > ROOMY {
                    area.min.x = area.max.x - 600.0;
                }
                // the scroll bar goes in the window's margin, beside the panels
                let width = area.width();
                area.max.x += 16.0;
                ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
                    let shown = egui::ScrollArea::vertical().id_salt(self.tab).auto_shrink([false, true]).show(ui, |ui| {
                        ui.set_max_width(width);
                        match self.tab {
                            0 => self.mixer_tab(ui),
                            1 => self.eq_tab(ui),
                            2 => self.mic_tab(ui),
                            3 => self.devices_tab(ui),
                            _ => self.health_tab(ui),
                        }
                    });
                    let view = shown.inner_rect;
                    if shown.state.offset().y + view.height() < shown.content_size.y - 1.0 {
                        crate::glass::fade_edge(ui, view, true);
                    }
                    if shown.state.offset().y > 1.0 {
                        crate::glass::fade_edge(ui, view, false);
                    }
                });
            });
        self.save_if_due();
        ctx.request_repaint_after(Duration::from_millis(if self.dirty_at.is_some() { 60 } else { 120 }));
    }

    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] {
        [0.03, 0.03, 0.035, 1.0]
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

    /// Four glass cards: knob level as a race number, live meter, EQ preset, cable.
    fn mixer_tab(&mut self, ui: &mut egui::Ui) {
        let t = th();
        let chans = self.channels();
        // one row along the bottom when there is room, clear of the picture
        let cols = match ui.available_width() {
            w if w > ROOMY => 4,
            w if w > 540.0 => 2,
            _ => 1,
        };
        if cols == 4 {
            sink(ui, self.mixer_row);
        }
        let top = ui.cursor().top();
        for row in chans.chunks(cols) {
            let sts: Vec<Value> = row.iter().map(|c| self.chan_status(c.0).cloned().unwrap_or(Value::Null)).collect();
            ui.columns(cols, |cs| {
                for (ci, (knob, name, source, preset)) in row.iter().enumerate() {
                    let st = &sts[ci];
                    let ui = &mut cs[ci];
                    {
                        card(ui, "", |ui| {
                            ui.horizontal(|ui| {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(RichText::new(format!("Knob {knob}")).size(14.0).color(t.soft));
                                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| line(ui, title(name, 26.0)));
                                });
                            });
                            let pct = st["percent"].as_i64();
                            ui.horizontal(|ui| {
                                race_number(ui, pct);
                            });
                            meter(ui, st["level_db"].as_f64().unwrap_or(-60.0));
                            ui.add_space(4.0);
                            line(ui, RichText::new(format!("EQ  {preset}")).size(14.0).color(t.soft));
                            line(ui, RichText::new(source.split(" (").next().unwrap_or("")).size(14.0).color(t.soft));
                        });
                    }
                }
            });
            if cols == 4 {
                self.mixer_row = ui.cursor().top() - top + 6.0;
            } else {
                ui.add_space(14.0);
            }
        }
    }

    fn eq_tab(&mut self, ui: &mut egui::Ui) {
        let chans = self.channels();
        if chans.is_empty() {
            return;
        }
        let names: Vec<String> = chans.iter().map(|c| c.1.clone()).collect();
        self.eq_chan = self.eq_chan.min(chans.len() - 1);
        let fit = ((ui.available_width() / names.len() as f32 - 30.0) / 9.0).clamp(5.0, 24.0) as usize;
        let short: Vec<String> = names.iter().map(|n| shorten(n, fit)).collect();
        pills(ui, &short, &mut self.eq_chan);
        ui.add_space(12.0);
        let i = self.eq_chan;
        let mut changed = false;
        let heading = format!("{} EQ", names[i]);
        let eq_row = self.eq_row;
        let ch = &mut self.profile()["channels"][i];
        if ch["eq"].is_null() {
            ch["eq"] = json!({"preset": "Flat", "gains": [0, 0, 0, 0, 0, 0, 0, 0, 0, 0], "headroom": true});
        }
        let roomy = ui.available_width() > ROOMY;
        if roomy {
            sink(ui, eq_row);
        }
        let top = ui.cursor().top();
        card(ui, &heading, |ui| {
            if eq_editor(ui, &format!("eq{i}"), &mut ch["eq"], &EQ_BUILTIN) {
                changed = true;
            }
        });
        if roomy {
            self.eq_row = ui.cursor().top() - top + 6.0;
        }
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
                egui::ComboBox::from_id_salt("micsrc").width(ui.available_width().min(340.0)).truncate().selected_text(&cur).show_ui(ui, |ui| {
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
                    caption(ui, 170.0, RichText::new(label));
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
                    egui::ComboBox::from_id_salt("spk").width(ui.available_width().min(340.0)).truncate().selected_text(&cur).show_ui(ui, |ui| {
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
                let mut bat = root["battery"].as_bool().unwrap_or(false);
                if ui.checkbox(&mut bat, "Show the battery level (G733)").changed() {
                    root["battery"] = json!(bat);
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
                        caption(ui, 12.0, RichText::new(format!("{}", ch["knob"].as_u64().unwrap_or(0))).size(14.0).color(t.soft));
                        let mut name = ch["name"].as_str().unwrap_or("").to_string();
                        if ui.add(egui::TextEdit::singleline(&mut name).desired_width(170.0)).changed() {
                            ch["name"] = json!(name);
                            knob_changes = true;
                        }
                        let cur = ch["source"].as_str().unwrap_or("").to_string();
                        egui::ComboBox::from_id_salt(format!("src{i}")).width(ui.available_width().min(280.0)).truncate().selected_text(&cur).show_ui(ui, |ui| {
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
            para(ui, RichText::new("Knob at 100% plays this many times louder; the limiter keeps it clean.").size(14.0).color(t.soft));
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
                ui.add(egui::Label::new(RichText::new(text).color(c)).wrap());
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
                para(ui, RichText::new("The engine isn't running. Start it from the Start menu or the tray.").color(t.warn));
                return;
            }
            let row = |ui: &mut egui::Ui, k: &str, v: String| {
                ui.horizontal(|ui| {
                    caption(ui, 150.0, RichText::new(k).color(t.soft));
                    para(ui, RichText::new(v));
                });
            };
            row(ui, "Version", s["version"].as_str().unwrap_or("").to_string());
            row(ui, "Playing through", self.root["speakers"].as_str().unwrap_or("").to_string());
            row(ui, "Connection", plain_output(s["output"].as_str().unwrap_or(""), s["period_ms"].as_f64().unwrap_or(0.0)));
            row(ui, "Windows volume", plain_volumes(s["volumes"].as_str().unwrap_or("")));
            match (s["battery"]["state"].as_str(), s["battery"]["percent"].as_u64()) {
                (Some("level"), Some(p)) => row(ui, "Headset battery", format!("About {p}%")),
                (Some("charging"), _) => row(ui, "Headset battery", "Charging".into()),
                (Some("off"), _) => row(ui, "Headset battery", "Headset is off".into()),
                _ => {}
            }
            let told = s["status"].as_str().unwrap_or("").starts_with(WRONG_OUTPUT) || s["mic"]["silent"].as_bool().unwrap_or(false);
            if !s["ok"].as_bool().unwrap_or(true) && !told {
                row(ui, "Problem", s["status"].as_str().unwrap_or("").to_string());
            }
            ui.horizontal(|ui| {
                caption(ui, 150.0, RichText::new("Mic").color(t.soft));
                let m = &s["mic"];
                if m["silent"].as_bool().unwrap_or(false) {
                    ui.add(egui::Label::new(RichText::new("No sound at all. Check the mute button, the mic arm and that the headset is on, then say something.").color(t.warn)).wrap());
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
                    caption(ui, 150.0, RichText::new(shorten(c["name"].as_str().unwrap_or(""), 18)));
                    let st = c["starves"].as_u64().unwrap_or(0);
                    let silent = c["silent_starves"].as_u64().unwrap_or(0);
                    let mut text = if st == 0 { "no dropouts".to_string() } else { format!("{st} dropouts since start") };
                    if silent > 0 {
                        text += &format!(" ({silent} more while silent, not audible)");
                    }
                    para(ui, RichText::new(text).color(if st == 0 { t.good } else { t.warn }));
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
        .with_inner_size([1240.0, 780.0])
        .with_min_inner_size([620.0, 520.0]);
    if let Ok(i) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/mark256.png")) {
        vp = vp.with_icon(i);
    }
    let opts = eframe::NativeOptions { viewport: vp, ..Default::default() };
    let _ = eframe::run_native("SimMixer settings", opts, Box::new(|cc| Ok(Box::new(SettingsApp::new(cc)))));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_words_become_plain() {
        assert_eq!(plain_output("exclusive I16 8ch, buffer 144 frames (3.00 ms), stream latency 3 ms", 3.0), "Exclusive (lowest delay), 3 ms buffer");
        assert_eq!(plain_output("error: device gone", 0.0), "error: device gone");
        assert_eq!(plain_volumes("default output 'CABLE Input': headset and cable held at 100%"), "Kept at 100%");
        assert!(plain_volumes("WARNING default output is 'X', not CABLE Input - knob 1").contains("plays to X."));
        assert_eq!(plain_status("default output is 'X', not CABLE Input"), "Windows is playing to the wrong device");
    }

    #[test]
    fn long_names_are_cut() {
        assert_eq!(shorten("Chat", 18), "Chat");
        assert_eq!(shorten("Everything else that plays", 10).chars().count(), 10);
    }
}
