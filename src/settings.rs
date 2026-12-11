//! Settings window (`simmixer-engine.exe --settings`). Edits simmixer.json in
//! place, keeping every field it doesn't know about, and saves shortly after
//! each change; the running engine applies EQ/boost/mic changes live and
//! restarts itself only when devices change.

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

// ---- theme: every colour lives here ------------------------------------
pub struct Theme {
    pub bg: Color32,
    pub glass: Color32,
    pub glass_edge: Color32,
    pub ink: Color32,
    pub mute: Color32,
    pub accent: Color32,
    pub brand: Color32,
}

pub const THEME: Theme = Theme {
    bg: Color32::from_rgba_premultiplied(10, 18, 32, 200),
    glass: Color32::from_rgba_premultiplied(22, 36, 58, 170),
    glass_edge: Color32::from_rgba_premultiplied(120, 180, 230, 60),
    ink: Color32::from_rgb(236, 244, 252),
    mute: Color32::from_rgb(140, 160, 185),
    accent: Color32::from_rgb(56, 189, 248),
    brand: Color32::from_rgb(216, 16, 16),
};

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

struct Devices {
    outputs: Vec<String>,
    inputs: Vec<String>,
}

pub struct SettingsApp {
    root: Value,
    dirty_at: Option<Instant>,
    devices: Devices,
    tab: usize,
    saved_msg: String,
}

fn json_path() -> std::path::PathBuf {
    crate::config::home().join("simmixer.json")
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
        SettingsApp { root, dirty_at: None, devices, tab: 0, saved_msg: String::new() }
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
                self.saved_msg = if ok { "Saved - applied to the engine".into() } else { "Could not save simmixer.json".into() };
            }
        }
    }
}

fn looks_like_cable(n: &str) -> bool {
    let l = n.to_lowercase();
    l.contains("cable") || l.contains("vb-audio")
}

fn style(ctx: &egui::Context) {
    let t = &THEME;
    let mut v = egui::Visuals::dark();
    v.panel_fill = Color32::TRANSPARENT;
    v.window_fill = t.glass;
    v.extreme_bg_color = Color32::from_rgba_premultiplied(8, 14, 26, 200);
    v.override_text_color = Some(t.ink);
    v.selection.bg_fill = t.accent.gamma_multiply(0.6);
    v.selection.stroke = Stroke::new(1.0, t.accent);
    v.widgets.inactive.bg_fill = Color32::from_rgba_premultiplied(40, 60, 90, 160);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgba_premultiplied(40, 60, 90, 120);
    v.widgets.hovered.bg_fill = Color32::from_rgba_premultiplied(60, 90, 130, 190);
    v.widgets.active.bg_fill = t.accent.gamma_multiply(0.8);
    v.slider_trailing_fill = true;
    ctx.all_styles_mut(|s| {
        s.visuals = v.clone();
        s.spacing.item_spacing = egui::vec2(10.0, 8.0);
        s.spacing.slider_width = 220.0;
    });
}

fn card<R>(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let t = &THEME;
    egui::Frame::new()
        .fill(t.glass)
        .stroke(Stroke::new(1.0, t.glass_edge))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(16)
        .show(ui, |ui| {
            ui.label(RichText::new(title).size(17.0).strong().color(t.ink));
            ui.add_space(4.0);
            add(ui)
        })
        .inner
}

fn eq_editor(ui: &mut egui::Ui, id: &str, eq: &mut Value, presets: &[(&str, [f64; 10])]) -> bool {
    let mut changed = false;
    let mut gains: Vec<f64> = (0..10).map(|i| eq["gains"][i].as_f64().unwrap_or(0.0)).collect();
    let cur = eq["preset"].as_str().unwrap_or("Custom").to_string();
    ui.horizontal(|ui| {
        ui.label("EQ");
        egui::ComboBox::from_id_salt(format!("{id}-preset")).selected_text(&cur).show_ui(ui, |ui| {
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
    ui.horizontal(|ui| {
        for (i, g) in gains.iter_mut().enumerate() {
            ui.vertical(|ui| {
                let r = ui.add(egui::Slider::new(g, -12.0..=12.0).vertical().step_by(0.5).show_value(false));
                ui.label(RichText::new(format!("{:+.0}", g)).size(11.0).color(THEME.mute));
                ui.label(RichText::new(EQ_FREQS[i]).size(11.0).color(THEME.mute));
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

impl eframe::App for SettingsApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let t = &THEME;
        let ctx = ui.ctx().clone();
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(t.bg).inner_margin(18))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("40").size(28.0).strong().color(t.brand));
                    ui.label(RichText::new("SimMixer").size(26.0).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(&self.saved_msg).color(t.mute));
                    });
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    for (i, name) in ["Knobs", "Mic", "Output"].iter().enumerate() {
                        let sel = self.tab == i;
                        let txt = RichText::new(*name).size(15.0).color(if sel { t.accent } else { t.mute });
                        if ui.selectable_label(sel, txt).clicked() {
                            self.tab = i;
                        }
                    }
                });
                ui.add_space(8.0);
                egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                    0 => self.knobs_tab(ui),
                    1 => self.mic_tab(ui),
                    _ => self.output_tab(ui),
                });
            });
        self.save_if_due();
        if self.dirty_at.is_some() {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
    }

    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }
}

impl SettingsApp {
    fn knobs_tab(&mut self, ui: &mut egui::Ui) {
        let inputs = self.devices.inputs.clone();
        let n = self.profile()["channels"].as_array().map(|a| a.len()).unwrap_or(0);
        for i in 0..n {
            let mut changed = false;
            let knob = self.profile()["channels"][i]["knob"].as_u64().unwrap_or(0);
            let title = format!("Knob {knob}");
            let ch = &mut self.profile()["channels"][i];
            card(ui, &title, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Name");
                    let mut name = ch["name"].as_str().unwrap_or("").to_string();
                    if ui.add(egui::TextEdit::singleline(&mut name).desired_width(200.0)).changed() {
                        ch["name"] = json!(name);
                        changed = true;
                    }
                    ui.label("Source");
                    let cur = ch["source"].as_str().unwrap_or("").to_string();
                    egui::ComboBox::from_id_salt(format!("src{i}")).width(260.0).selected_text(&cur).show_ui(ui, |ui| {
                        for d in inputs.iter().filter(|d| looks_like_cable(d)) {
                            if ui.selectable_label(d.starts_with(&cur), d).clicked() {
                                ch["source"] = json!(d);
                                changed = true;
                            }
                        }
                    });
                });
                if ch["eq"].is_null() {
                    ch["eq"] = json!({"preset": "Flat", "gains": [0, 0, 0, 0, 0, 0, 0, 0, 0, 0], "headroom": true});
                }
                if eq_editor(ui, &format!("eq{i}"), &mut ch["eq"], &EQ_BUILTIN) {
                    changed = true;
                }
            });
            ui.add_space(10.0);
            if changed {
                self.touch();
            }
        }
    }

    fn mic_tab(&mut self, ui: &mut egui::Ui) {
        let inputs = self.devices.inputs.clone();
        let mut changed = false;
        let m = &mut self.root["mic"];
        card(ui, "Microphone clean-up", |ui| {
            let mut on = m["on"].as_bool().unwrap_or(false);
            if ui.checkbox(&mut on, "On (cleaned mic goes to CABLE-D for iRacing / Discord)").changed() {
                m["on"] = json!(on);
                changed = true;
            }
            ui.horizontal(|ui| {
                ui.label("Mic");
                let cur = m["source"].as_str().unwrap_or("").to_string();
                egui::ComboBox::from_id_salt("micsrc").width(320.0).selected_text(&cur).show_ui(ui, |ui| {
                    for d in inputs.iter().filter(|d| !looks_like_cable(d)) {
                        if ui.selectable_label(*d == cur, d).clicked() {
                            m["source"] = json!(d);
                            changed = true;
                        }
                    }
                });
            });
            let mut slider = |ui: &mut egui::Ui, key: &str, label: &str, lo: f64, hi: f64, step: f64, unit: &str, def: f64| {
                let mut v = m[key].as_f64().unwrap_or(def);
                ui.horizontal(|ui| {
                    ui.label(label);
                    if ui.add(egui::Slider::new(&mut v, lo..=hi).step_by(step).suffix(unit)).changed() {
                        m[key] = json!(v);
                        changed = true;
                    }
                });
            };
            slider(ui, "gain_db", "Gain", -12.0, 24.0, 0.5, " dB", 0.0);
            slider(ui, "gate_db", "Gate opens above", -80.0, -20.0, 1.0, " dB", -50.0);
            slider(ui, "nr_mix", "Noise removal strength", 0.0, 100.0, 5.0, " %", 100.0);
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
                toggle(ui, "hpf", "Cut rumble below 80 Hz", true);
                toggle(ui, "eq_on", "EQ", true);
                toggle(ui, "bypass", "Bypass (plain mic)", false);
            });
            if m["eq"].is_null() {
                m["eq"] = json!({"preset": "Flat", "gains": [0, 0, 0, 0, 0, 0, 0, 0, 0, 0], "headroom": false});
            }
            if eq_editor(ui, "miceq", &mut m["eq"], &EQ_MIC) {
                changed = true;
            }
        });
        if changed {
            self.touch();
        }
    }

    fn output_tab(&mut self, ui: &mut egui::Ui) {
        let outputs = self.devices.outputs.clone();
        let mut changed = false;
        let boost_now = self.profile()["boost"].as_f64().unwrap_or(2.5);
        let root = &mut self.root;
        card(ui, "Headset", |ui| {
            ui.horizontal(|ui| {
                ui.label("Play through");
                let cur = root["speakers"].as_str().unwrap_or("").to_string();
                egui::ComboBox::from_id_salt("spk").width(320.0).selected_text(&cur).show_ui(ui, |ui| {
                    for d in &outputs {
                        if ui.selectable_label(*d == cur, d).clicked() {
                            root["speakers"] = json!(d);
                            changed = true;
                        }
                    }
                });
            });
            let mut ex = root["engine_exclusive_out"].as_bool().unwrap_or(true);
            if ui.checkbox(&mut ex, "Exclusive output (lowest delay; other apps can't play straight to the headset)").changed() {
                root["engine_exclusive_out"] = json!(ex);
                changed = true;
            }
            ui.horizontal(|ui| {
                ui.label("Output buffer");
                let cur = root["engine_period_ms"].as_f64();
                for (lab, v) in [("Smallest", None), ("5 ms", Some(5.0)), ("10 ms", Some(10.0))] {
                    if ui.selectable_label(cur == v, lab).clicked() {
                        root["engine_period_ms"] = match v { Some(x) => json!(x), None => Value::Null };
                        changed = true;
                    }
                }
            });
            let mut pop = root["popups"].as_bool().unwrap_or(true);
            if ui.checkbox(&mut pop, "Show the level popup when a knob turns").changed() {
                root["popups"] = json!(pop);
                changed = true;
            }
        });
        ui.add_space(10.0);
        let mut boost = boost_now;
        card(ui, "Loudness", |ui| {
            ui.horizontal(|ui| {
                ui.label("Boost");
                if ui.add(egui::Slider::new(&mut boost, 1.0..=6.0).step_by(0.5)).changed() {
                    changed = true;
                }
            });
            ui.label(RichText::new("Knob at 100% plays at this many times full level; the limiter keeps it clean.").color(THEME.mute));
        });
        if boost != boost_now {
            self.profile()["boost"] = json!(boost);
        }
        if changed {
            self.touch();
        }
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
    let icon = image_from_ico();
    let mut vp = egui::ViewportBuilder::default()
        .with_title("SimMixer settings")
        .with_inner_size([760.0, 720.0])
        .with_min_inner_size([560.0, 420.0])
        .with_transparent(true);
    if let Some(i) = icon {
        vp = vp.with_icon(i);
    }
    let opts = eframe::NativeOptions { viewport: vp, ..Default::default() };
    let _ = eframe::run_native(
        "SimMixer settings",
        opts,
        Box::new(|cc| {
            glass(cc);
            Ok(Box::new(SettingsApp::new(cc)))
        }),
    );
}

/// Windows 11 acrylic ("glass") behind the transparent window.
fn glass(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::HasWindowHandle;
    if std::env::var("SIMMIXER_NO_GLASS").is_ok() {
        return;
    }
    if let Ok(h) = cc.window_handle() {
        let _ = window_vibrancy::apply_acrylic(&h, Some((12, 22, 40, 120)));
    }
}

fn image_from_ico() -> Option<egui::IconData> {
    let bytes = include_bytes!("../assets/mark256.png");
    let img = eframe::icon_data::from_png_bytes(bytes).ok()?;
    Some(img)
}
