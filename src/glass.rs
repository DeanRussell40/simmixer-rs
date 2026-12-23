//! The black and red race livery behind the settings window, and the glass
//! panels that sit on it.
//!
//! The backdrop is drawn once on the CPU for the current window size (and
//! again when a resize settles), then kept as two small textures: one sharp,
//! one blurred. A glass panel is a mesh that shows the blurred one, bends the
//! sharp one around its rim like the edge of a lens, and adds a lit edge.
//! There is no shader and no per-frame blur, so a panel costs a few hundred
//! triangles, and nothing at all once the window is closed.

use eframe::egui::{self, epaint, Color32, Pos2, Rect, Shape, TextureHandle, Vec2};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The #40 logo as distance fields (R: white numerals, G: red numerals,
/// B: car), so it stays crisp at any size. 128 is the edge, 12 steps a pixel.
const LOGO_W: usize = 360;
const LOGO_H: usize = 310;
const EDGE_SCALE: f32 = 12.0;
/// The numerals' part of the logo: left, top, width, height.
const NUMERALS: [f32; 4] = [47.0, 10.0, 303.0, 222.0];

const RED: [f32; 3] = [216.0, 16.0, 16.0];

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

/// Black bodywork under garage strip lights, with the #40 across it.
fn paint_backdrop(w: usize, h: usize) -> Vec<[u8; 3]> {
    let (wf, hf) = (w as f32, h as f32);
    // numerals: most of the window's height, centred, running off both sides
    // of a narrow window
    let scale = (hf * 0.80 / NUMERALS[3]).max(wf * 0.86 / NUMERALS[2]);
    let ox = wf * 0.50 - (NUMERALS[0] + NUMERALS[2] * 0.5) * scale;
    let oy = hf * 0.49 - (NUMERALS[1] + NUMERALS[3] * 0.5) * scale;
    let mut out = Vec::with_capacity(w * h);
    let mut noise: u32 = 0x9e37_79b9;
    for y in 0..h {
        let v = y as f32 / hf;
        for x in 0..w {
            // `lean` follows the slope of the numerals
            let lean = (x as f32 + (y as f32 - hf * 0.5) * 0.16) / hf;
            let u = x as f32 / wf;
            let strip = bump(v + u * 0.16, 0.17, 0.035) + 0.55 * bump(v + u * 0.16, 0.30, 0.016);
            let shade = 1.0 - 0.55 * v;
            let mut c = [9.0 + 13.0 * shade, 9.0 + 13.0 * shade, 10.0 + 14.0 * shade];
            c = mix(c, [120.0, 122.0, 128.0], strip * 0.34);
            // two pinstripes running with the numerals
            for (at, half) in [(0.055, 0.020), (0.100, 0.006)] {
                let d = (half - (lean - at).abs()) * hf;
                c = mix(c, RED, (d + 0.5).clamp(0.0, 1.0) * (0.35 + 0.6 * v));
            }
            let l = logo_at((x as f32 - ox) / scale, (y as f32 - oy) / scale);
            let cover = |d: f32| (d * scale + 0.5).clamp(0.0, 1.0);
            let lit = 1.05 - 0.45 * v + 0.5 * strip;
            c = mix(c, RED.map(|k| k * lit + 26.0 * strip), cover(l[1]));
            // dark gap, then the front numerals in graphite
            c = mix(c, [7.0, 7.0, 8.0], cover(l[0] + 4.5));
            let g = 60.0 - 26.0 * v + 95.0 * strip;
            c = mix(c, [g, g, g * 1.04], cover(l[0]));
            // a little noise keeps the dark gradients from banding
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let n = (noise & 0xff) as f32 / 255.0;
            out.push(c.map(|k| (k + n).clamp(0.0, 255.0) as u8));
        }
    }
    out
}

/// Quarter-size copy, blurred.
fn soften(src: &[[u8; 3]], w: usize, h: usize, radius: usize) -> (Vec<[u8; 3]>, usize, usize) {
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
    let r = radius as isize;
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
                    b[at(i)] = s.map(|k| k / (2 * r + 1) as f32);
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
    let cap = (2048.0 / (r.width().max(r.height()) * ppp).max(1.0)).min(1.0);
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
        let px = paint_backdrop(w, h);
        let blur = (6.0 * ppp * cap / 4.0).round().max(1.0) as usize;
        let (sp, sw, sh) = soften(&px, w, h, blur);
        let o = egui::TextureOptions::LINEAR;
        now = Some(Livery {
            sharp: ctx.load_texture("livery", image(&px, w, h), o),
            soft: ctx.load_texture("livery-soft", image(&sp, sw, sh), o),
            logo: old.map(|l| l.logo).unwrap_or_else(|| ctx.load_texture("logo", paint_logo((LOGO_SHOWN * ppp) as usize), o)),
            size: want,
            resized: None,
        });
    }
    let Some(l) = now else { return };
    ui.painter().image(l.sharp.id(), r, Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)), Color32::WHITE);
    ctx.data_mut(|d| d.insert_temp(key(), l));
}

const LOGO_SHOWN: f32 = 58.0;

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

/// One sheet of glass.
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
    let mut body = ringed(l.soft.id(), &|_| Color32::from_gray(112));
    let last = depths.len() as u32 * n;
    let centre = body.vertices.len() as u32;
    body.vertices.push(epaint::Vertex { pos: rect.center(), uv: uv(rect.center()), color: Color32::from_gray(112) });
    for i in 0..n {
        body.add_triangle(last + i, last + (i + 1) % n, centre);
    }
    let rim = ringed(l.sharp.id(), &|d| Color32::WHITE.gamma_multiply((1.0 - d / bezel).powi(2) * 0.9));

    // light: a faint sheen from above and a bright line along the lit edge
    let mut light = egui::Mesh::default();
    let ring = contour(rect, radius, 0.0);
    for (p, _) in &ring {
        light.colored_vertex(*p, glow(0.085 - 0.055 * (p.y - rect.top()) / rect.height().max(1.0)));
    }
    light.colored_vertex(rect.center(), glow(0.055));
    for i in 0..n {
        light.add_triangle(i, (i + 1) % n, n);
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
    Shape::Vec(vec![shadow.as_shape(rect, egui::CornerRadius::same(radius as u8)).into(), Shape::mesh(body), Shape::mesh(rim), Shape::mesh(light)])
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
    fn rings_line_up() {
        let r = Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 100.0));
        assert_eq!(contour(r, 28.0, 0.0).len(), contour(r, 28.0, 40.0).len());
        assert!(contour(r, 28.0, 0.0).iter().all(|(p, _)| r.expand(0.01).contains(*p)));
    }
}
