//! The picture behind the settings window, and the frosted glass panels that
//! sit on it.
//!
//! The picture is `SimMixer\\background.jpg` (or .png) in the user's folder. It
//! stays on the PC and is never part of this repository or the .exe; without
//! one the backdrop is plain dark bodywork. It is scaled and blurred once for
//! the current window size (and again when a resize settles), then kept as
//! two textures: one sharp, one blurred. A panel is a mesh that shows the
//! blurred one, bends the sharp one around its rim like the edge of a lens,
//! and adds haze, grain and a lit edge. There is no shader and no per-frame
//! blur, and nothing runs once the window is closed.

use eframe::egui::{self, epaint, Color32, Pos2, Rect, Shape, TextureHandle, Vec2};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// The #40 logo as distance fields (R: white numerals, G: red numerals,
/// B: car), so it stays crisp at any size. 128 is the edge, 12 steps a pixel.
const LOGO_W: usize = 360;
const LOGO_H: usize = 310;
const EDGE_SCALE: f32 = 12.0;

fn logo_field() -> &'static [u8] {
    static F: OnceLock<Vec<u8>> = OnceLock::new();
    F.get_or_init(|| match eframe::icon_data::from_png_bytes(include_bytes!("../assets/livery_sdf.png")) {
        Ok(i) if i.width as usize == LOGO_W && i.height as usize == LOGO_H => i.rgba,
        _ => vec![0; LOGO_W * LOGO_H * 4],
    })
}

/// Distance inside each logo shape at a point, in logo pixels.
fn logo_at(x: f32, y: f32) -> [f32; 3] {
    let f = logo_field();
    if x < 0.0 || y < 0.0 || x >= (LOGO_W - 1) as f32 || y >= (LOGO_H - 1) as f32 {
        return [-10.0; 3];
    }
    let (xi, yi) = (x as usize, y as usize);
    let (fx, fy) = (x - xi as f32, y - yi as f32);
    std::array::from_fn(|c| {
        let at = |i: usize, j: usize| f[(j * LOGO_W + i) * 4 + c] as f32;
        let a = at(xi, yi) * (1.0 - fx) + at(xi + 1, yi) * fx;
        let b = at(xi, yi + 1) * (1.0 - fx) + at(xi + 1, yi + 1) * fx;
        (a * (1.0 - fy) + b * fy - 128.0) / EDGE_SCALE
    })
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn bump(x: f32, centre: f32, half_width: f32) -> f32 {
    let d = (x - centre) / half_width;
    (-d * d).exp()
}

/// The user's own picture, if there is one.
fn load_picture() -> Option<image::RgbImage> {
    let dir = crate::config::home().join("SimMixer");
    ["background.jpg", "background.jpeg", "background.png"].iter().map(|n| dir.join(n)).filter(|p| p.exists()).find_map(|p| Some(image::ImageReader::open(p).ok()?.with_guessed_format().ok()?.decode().ok()?.to_rgb8()))
}

/// Where the picture goes: it fills the width and the top part of the window,
/// set high so its subject clears the panels; its reflection fills the rest.
/// Returns scale, left and top.
fn place(w: f32, h: f32, pw: f32, ph: f32) -> (f32, f32, f32) {
    const RAISE: f32 = 0.13; // share of the picture cut off the top
    const FILL: f32 = 0.80; // share of the window's height it must cover
    let scale = (w / pw).max(h * FILL / (ph * (1.0 - RAISE)));
    (scale, (w - pw * scale) * 0.5, -ph * scale * RAISE)
}

fn paint_backdrop(w: usize, h: usize, picture: Option<&image::RgbImage>) -> Vec<[u8; 3]> {
    let (wf, hf) = (w as f32, h as f32);
    let fitted = picture.map(|p| {
        let (scale, left, top) = place(wf, hf, p.width() as f32, p.height() as f32);
        let size = |k: u32| ((k as f32 * scale).ceil() as u32).max(1);
        // Triangle averages every source pixel when scaling down, so thin
        // lines don't shimmer or break up
        (image::imageops::resize(p, size(p.width()), size(p.height()), image::imageops::FilterType::Triangle), left as i64, top as i64)
    });
    let mut out = Vec::with_capacity(w * h);
    let mut noise: u32 = 0x9e37_79b9;
    for y in 0..h {
        let v = y as f32 / hf;
        for x in 0..w {
            let c = if let Some((p, left, top)) = &fitted {
                let (px, py) = ((x as i64 - left).clamp(0, p.width() as i64 - 1), y as i64 - top);
                let end = p.height() as f32;
                // below the picture the wet floor carries on as its own
                // reflection, getting darker
                let row = if py as f32 >= end { (2.0 * end) as i64 - 1 - py } else { py };
                let drop = ((py as f32 / end - 0.80) / 0.42).clamp(0.0, 1.0);
                // the scenery above the subject stays in the background
                let down = ((py as f32 / end - 0.13) / 0.24).clamp(0.0, 1.0);
                let keep = (1.0 - 0.80 * drop) * (0.72 + 0.28 * down);
                let q = p.get_pixel(px as u32, row.clamp(0, p.height() as i64 - 1) as u32).0;
                std::array::from_fn(|i| 7.0 + (q[i] as f32 - 7.0) * keep)
            } else {
                let sweep = v + x as f32 / wf * 0.16;
                let strip = bump(sweep, 0.17, 0.035) + 0.55 * bump(sweep, 0.30, 0.016);
                let base = 9.0 + 13.0 * (1.0 - 0.55 * v);
                mix([base, base, base + 1.0], [120.0, 122.0, 128.0], strip * 0.34)
            };
            // a little noise keeps the dark gradients from banding
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let n = (noise & 0xff) as f32 / 255.0;
            out.push(c.map(|k: f32| (k + n).clamp(0.0, 255.0) as u8));
        }
    }
    out
}

/// Fine grain for the frosting, tiled across the panels.
const GRAIN: usize = 128;

fn paint_grain() -> egui::ColorImage {
    let mut n: u32 = 0x1234_5679;
    let px = (0..GRAIN * GRAIN)
        .map(|_| {
            n ^= n << 13;
            n ^= n >> 17;
            n ^= n << 5;
            let a = ((n >> 8) as f32 / (u32::MAX >> 8) as f32 * 11.9).round() as u8;
            Color32::from_rgba_premultiplied(a, a, a, 0)
        })
        .collect();
    egui::ColorImage::new([GRAIN, GRAIN], px)
}

/// Quarter-size copy, blurred.
fn soften(src: &[[u8; 3]], w: usize, h: usize, radius: f32) -> (Vec<[u8; 3]>, usize, usize) {
    let (sw, sh) = ((w / 4).max(1), (h / 4).max(1));
    let mut a = vec![[0f32; 3]; sw * sh];
    for y in 0..sh {
        for x in 0..sw {
            let mut s = [0f32; 3];
            for j in 0..4 {
                for i in 0..4 {
                    let p = src[(y * 4 + j).min(h - 1) * w + (x * 4 + i).min(w - 1)];
                    for c in 0..3 {
                        s[c] += p[c] as f32 / 16.0;
                    }
                }
            }
            a[y * sw + x] = s;
        }
    }
    // three box blurs each way are close to a gaussian
    // the ends of each box count in part, so the radius needn't be whole
    let r = radius as isize;
    let end = radius - r as f32;
    let total = 2.0 * radius + 1.0;
    let mut b = a.clone();
    for _ in 0..3 {
        for (n, lines, step, stride) in [(sw, sh, 1, sw), (sh, sw, sw, 1)] {
            for line in 0..lines {
                let at = |i: isize| line * stride + i.clamp(0, n as isize - 1) as usize * step;
                let mut s = [0f32; 3];
                for i in -r..=r {
                    for c in 0..3 {
                        s[c] += a[at(i)][c];
                    }
                }
                for i in 0..n as isize {
                    let (before, after) = (a[at(i - r - 1)], a[at(i + r + 1)]);
                    b[at(i)] = std::array::from_fn(|c| (s[c] + end * (before[c] + after[c])) / total);
                    for c in 0..3 {
                        s[c] += a[at(i + r + 1)][c] - a[at(i - r)][c];
                    }
                }
            }
            std::mem::swap(&mut a, &mut b);
        }
    }
    (a.iter().map(|p| p.map(|k| (k + 0.5) as u8)).collect(), sw, sh)
}

/// The logo for the title bar, on a transparent ground.
fn paint_logo(h: usize) -> egui::ColorImage {
    let w = h * LOGO_W / LOGO_H;
    let step = LOGO_H as f32 / h as f32;
    let mut px = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0f32; 4];
            for k in 0..16 {
                let fx = (x as f32 + (k % 4) as f32 / 4.0 + 0.125) * step;
                let fy = (y as f32 + (k / 4) as f32 / 4.0 + 0.125) * step;
                let l = logo_at(fx, fy);
                let c = if l[0] > 0.0 {
                    [255.0, 255.0, 255.0, 255.0]
                } else if l[2] > 0.0 || (l[1] > 0.0 && l[0] < -4.5) {
                    [228.0, 24.0, 24.0, 255.0]
                } else {
                    [0.0; 4]
                };
                for i in 0..4 {
                    sum[i] += c[i] / 16.0;
                }
            }
            px.push(Color32::from_rgba_premultiplied(sum[0] as u8, sum[1] as u8, sum[2] as u8, sum[3] as u8));
        }
    }
    egui::ColorImage::new([w, h], px)
}

#[derive(Clone)]
struct Livery {
    sharp: TextureHandle,
    soft: TextureHandle,
    logo: TextureHandle,
    grain: TextureHandle,
    picture: Option<Arc<image::RgbImage>>,
    size: [usize; 2],
    resized: Option<([usize; 2], Instant)>,
}

fn key() -> egui::Id {
    egui::Id::unique("livery")
}

fn livery(ctx: &egui::Context) -> Option<Livery> {
    ctx.data(|d| d.get_temp(key()))
}

fn image(px: &[[u8; 3]], w: usize, h: usize) -> egui::ColorImage {
    egui::ColorImage::new([w, h], px.iter().map(|p| Color32::from_rgb(p[0], p[1], p[2])).collect())
}

/// Paint the backdrop over the whole window. Call first in each frame.
pub fn backdrop(ui: &egui::Ui) {
    let ctx = ui.ctx();
    let r = ctx.content_rect();
    let ppp = ctx.pixels_per_point();
    let cap = (2560.0 / (r.width().max(r.height()) * ppp).max(1.0)).min(1.0);
    let want = [r.width(), r.height()].map(|k| ((k * ppp * cap) as usize).max(16));
    let old = livery(ctx);
    let mut now = old.clone();
    let redraw = match &mut now {
        None => true,
        Some(l) if l.size == want => {
            l.resized = None;
            false
        }
        // stretch the old picture while the window is being dragged
        Some(l) => match l.resized {
            Some((s, t)) if s == want => t.elapsed() > Duration::from_millis(200),
            _ => {
                l.resized = Some((want, Instant::now()));
                false
            }
        },
    };
    if redraw {
        let [w, h] = want;
        let picture = match &old {
            Some(l) => l.picture.clone(),
            None => load_picture().map(Arc::new),
        };
        let px = paint_backdrop(w, h, picture.as_deref());
        let blur = (10.2 * ppp * cap / 4.0).max(1.0);
        let (sp, sw, sh) = soften(&px, w, h, blur);
        let o = egui::TextureOptions::LINEAR;
        now = Some(Livery {
            sharp: ctx.load_texture("livery", image(&px, w, h), o),
            soft: ctx.load_texture("livery-soft", image(&sp, sw, sh), o),
            grain: old.as_ref().map(|l| l.grain.clone()).unwrap_or_else(|| ctx.load_texture("grain", paint_grain(), egui::TextureOptions::LINEAR_REPEAT)),
            picture,
            logo: old.map(|l| l.logo).unwrap_or_else(|| ctx.load_texture("logo", paint_logo((LOGO_SHOWN * ppp) as usize), o)),
            size: want,
            resized: None,
        });
    }
    let Some(l) = now else { return };
    ui.painter().image(l.sharp.id(), r, Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)), Color32::WHITE);
    ctx.data_mut(|d| d.insert_temp(key(), l));
}

const LOGO_SHOWN: f32 = 50.0;

/// The #40 and car, for the title row.
pub fn logo(ui: &mut egui::Ui) {
    let size = egui::vec2(LOGO_SHOWN * LOGO_W as f32 / LOGO_H as f32, LOGO_SHOWN);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    if let Some(l) = livery(ui.ctx()) {
        ui.painter().image(l.logo.id(), rect, Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)), Color32::WHITE);
    }
}

/// Points and outward normals around a rounded rectangle, `inset` in from the
/// edge. Every inset gives the same number of points, so rings join up.
fn contour(rect: Rect, radius: f32, inset: f32) -> Vec<(Pos2, Vec2)> {
    const STEPS: usize = 10;
    let r = rect.shrink(inset);
    let k = (radius - inset).max(0.0);
    let mut out = Vec::with_capacity(4 * (STEPS + 1));
    for (q, corner) in [r.right_bottom(), r.left_bottom(), r.left_top(), r.right_top()].into_iter().enumerate() {
        let inward = r.center() - corner;
        let c = corner + egui::vec2(inward.x.signum() * k, inward.y.signum() * k);
        for s in 0..=STEPS {
            let a = (q as f32 + s as f32 / STEPS as f32) * std::f32::consts::FRAC_PI_2;
            let n = egui::vec2(a.cos(), a.sin());
            out.push((c + n * k, n));
        }
    }
    out
}

fn join(m: &mut egui::Mesh, a: u32, b: u32, n: u32) {
    for i in 0..n {
        let j = (i + 1) % n;
        m.add_triangle(a + i, a + j, b + i);
        m.add_triangle(a + j, b + j, b + i);
    }
}

fn glow(a: f32) -> Color32 {
    // no alpha: added to what is underneath
    let a = (a * 255.0) as u8;
    Color32::from_rgba_premultiplied(a, a, a, 0)
}

/// Let a scrolling view melt into the backdrop at its bottom or top edge
/// instead of being cut off.
pub fn fade_edge(ui: &egui::Ui, view: Rect, bottom: bool) {
    let Some(l) = livery(ui.ctx()) else { return };
    let screen = ui.ctx().content_rect();
    // shadows spill sideways, so cover a little more than the view
    let (x0, x1) = (view.left() - 30.0, view.right() + 30.0);
    let (solid, clear) = if bottom { (view.bottom() + 1.0, view.bottom() - 34.0) } else { (view.top() - 1.0, view.top() + 34.0) };
    let mut m = egui::Mesh::with_texture(l.sharp.id());
    for (y, c) in [(solid, Color32::WHITE), (clear, Color32::TRANSPARENT)] {
        for x in [x0, x1] {
            m.vertices.push(epaint::Vertex { pos: egui::pos2(x, y), uv: egui::pos2((x - screen.left()) / screen.width(), (y - screen.top()) / screen.height()), color: c });
        }
    }
    m.add_triangle(0, 1, 2);
    m.add_triangle(1, 3, 2);
    ui.painter().add(Shape::mesh(m));
}

/// How much of the picture's light the frosting lets through, of 255.
const HOLD: u8 = 97;

/// One sheet of frosted glass.
pub fn sheet(ctx: &egui::Context, rect: Rect, radius: f32) -> Shape {
    let Some(l) = livery(ctx) else { return Shape::Noop };
    let screen = ctx.content_rect();
    let radius = radius.min(rect.width().min(rect.height()) * 0.5);
    let uv = |p: Pos2| egui::pos2((p.x - screen.left()) / screen.width(), (p.y - screen.top()) / screen.height());
    let bezel = 20f32.min(rect.width().min(rect.height()) * 0.4);
    // near the rim the glass shows what lies further in, folded back
    let bend = |p: Pos2, n: Vec2, d: f32| p - n * (bezel * 1.5 * (1.0 - d / bezel).max(0.0).powi(2));
    let depths = [0.0, 0.12, 0.28, 0.5, 0.75, 1.0].map(|f| f * bezel);
    let n = contour(rect, radius, 0.0).len() as u32;

    let ringed = |tex, colour: &dyn Fn(f32) -> Color32| {
        let mut m = egui::Mesh::with_texture(tex);
        // half a point of fade outside the edge, so it isn't jagged
        for (p, nn) in contour(rect, radius, 0.0) {
            m.vertices.push(epaint::Vertex { pos: p + nn * 0.6, uv: uv(bend(p, nn, 0.0)), color: Color32::TRANSPARENT });
        }
        for d in depths {
            for (p, nn) in contour(rect, radius, d) {
                m.vertices.push(epaint::Vertex { pos: p, uv: uv(bend(p, nn, d)), color: colour(d) });
            }
        }
        for k in 0..depths.len() as u32 {
            join(&mut m, k * n, (k + 1) * n, n);
        }
        m
    };
    let mut body = ringed(l.soft.id(), &|_| Color32::from_gray(HOLD));
    let last = depths.len() as u32 * n;
    let centre = body.vertices.len() as u32;
    body.vertices.push(epaint::Vertex { pos: rect.center(), uv: uv(rect.center()), color: Color32::from_gray(HOLD) });
    for i in 0..n {
        body.add_triangle(last + i, last + (i + 1) % n, centre);
    }
    let rim = ringed(l.sharp.id(), &|d| Color32::WHITE.gamma_multiply((1.0 - d / bezel).powi(2) * 0.6));

    // light: a faint sheen from above and a bright line along the lit edge
    let mut light = egui::Mesh::default();
    let ring = contour(rect, radius, 0.0);
    for (p, _) in &ring {
        light.colored_vertex(*p, glow(0.10625 - 0.0425 * (p.y - rect.top()) / rect.height().max(1.0)));
    }
    light.colored_vertex(rect.center(), glow(0.085));
    for i in 0..n {
        light.add_triangle(i, (i + 1) % n, n);
    }
    let mut grain = light.clone();
    grain.texture_id = l.grain.id();
    let tile = GRAIN as f32 / ctx.pixels_per_point();
    for v in &mut grain.vertices {
        v.uv = egui::pos2(v.pos.x / tile, v.pos.y / tile);
        v.color = Color32::WHITE;
    }
    let first = light.vertices.len() as u32;
    let sun = egui::vec2(-0.45, -0.89);
    let edge = |nn: Vec2| {
        let k = nn.dot(sun);
        0.13 + 0.60 * k.max(0.0).powi(2) + 0.26 * (-k).max(0.0).powi(4)
    };
    for (inset, f) in [(-0.6, 0.0), (0.2, 1.0), (1.0, 0.8), (2.4, 0.0)] {
        for (p, nn) in contour(rect, radius, inset) {
            light.colored_vertex(p, glow(edge(nn) * f));
        }
    }
    for k in 0..3 {
        join(&mut light, first + k * n, first + (k + 1) * n, n);
    }
    let shadow = egui::Shadow { offset: [0, 10], blur: 28, spread: 0, color: Color32::from_black_alpha(120) };
    Shape::Vec(vec![shadow.as_shape(rect, egui::CornerRadius::same(radius as u8)).into(), Shape::mesh(body), Shape::mesh(rim), Shape::mesh(grain), Shape::mesh(light)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_field_loads() {
        // inside the white 4's stem, inside the car, and off the artwork
        assert!(logo_at(127.0, 198.0)[0] > 0.0);
        assert!(logo_at(122.0, 272.0)[2] > 0.0);
        assert!(logo_at(5.0, 5.0).iter().all(|d| *d < 0.0));
    }

    #[test]
    fn picture_covers_the_top_of_any_window() {
        for (w, h) in [(620.0, 520.0), (1240.0, 780.0), (3840.0, 2160.0), (700.0, 1400.0)] {
            let (s, left, top) = place(w, h, 2688.0, 1512.0);
            assert!(left <= 0.0 && left + 2688.0 * s >= w - 0.01);
            assert!(top <= 0.0 && top + 1512.0 * s >= h * 0.79);
        }
    }

    #[test]
    fn softening_keeps_flat_colour_flat() {
        for radius in [1.0, 2.55, 3.0] {
            let (px, ..) = soften(&[[90, 20, 40]; 64 * 64], 64, 64, radius);
            assert!(px.iter().all(|p| p.iter().zip([90, 20, 40]).all(|(a, b)| a.abs_diff(b) <= 1)));
        }
    }

    #[test]
    fn rings_line_up() {
        let r = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 100.0));
        assert_eq!(contour(r, 28.0, 0.0).len(), contour(r, 28.0, 40.0).len());
        assert!(contour(r, 28.0, 0.0).iter().all(|(p, _)| r.expand(0.01).contains(*p)));
    }
}
