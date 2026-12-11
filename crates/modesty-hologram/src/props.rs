//! 3D Volumetric Procedural Props, Interactive Toys, Live-Anchored Whiskers & Emitter Rings.
//! Writes directly into pre-allocated flat GPU buffers (zero per-frame heap allocations).

use crate::brain::{lerp, Pose, PropKind, Toy};
use std::f32::consts::PI;

pub const MAX_PROP_TRIS: usize = 340;
pub const MAX_EXTRA_LINES: usize = 480;
const RING_SEGS: usize = 36;

pub struct GeometrySink<'a> {
    pub tri_buf: &'a mut Vec<f32>,
    pub tri_count: usize,
    pub max_tris: usize,
    pub line_buf: &'a mut Vec<f32>,
    pub line_count: usize,
    pub max_lines: usize,
}

impl<'a> GeometrySink<'a> {
    #[inline]
    pub fn push_tri(&mut self, a: [f32; 3], b: [f32; 3], c: [f32; 3], mat: u8) {
        if self.tri_count >= self.max_tris {
            return;
        }
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let mut nx = e1[1] * e2[2] - e1[2] * e2[1];
        let mut ny = e1[2] * e2[0] - e1[0] * e2[2];
        let mut nz = e1[0] * e2[1] - e1[1] * e2[0];
        let nl = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-6);
        nx /= nl;
        ny /= nl;
        nz /= nl;
        let mf = mat as f32;
        self.tri_buf.extend_from_slice(&[
            a[0], a[1], a[2], nx, ny, nz, mf, 1.0, 0.0, 0.0,
            b[0], b[1], b[2], nx, ny, nz, mf, 0.0, 1.0, 0.0,
            c[0], c[1], c[2], nx, ny, nz, mf, 0.0, 0.0, 1.0,
        ]);
        self.tri_count += 1;
    }

    #[inline]
    pub fn push_line(&mut self, a: [f32; 3], b: [f32; 3], mat: u8, ph: f32) {
        if self.line_count >= self.max_lines {
            return;
        }
        let mf = mat as f32;
        self.line_buf.extend_from_slice(&[
            a[0], a[1], a[2], mf, ph,
            b[0], b[1], b[2], mf, ph + 0.45,
        ]);
        self.line_count += 1;
    }
}

#[inline]
fn xform_local(l: [f32; 3], c: [f32; 3], yaw: f32, pitch: f32, roll: f32) -> [f32; 3] {
    let [mut x, mut y, mut z] = l;
    if pitch != 0.0 {
        let (sp, cp) = pitch.sin_cos();
        let ny = y * cp - z * sp;
        let nz = y * sp + z * cp;
        y = ny;
        z = nz;
    }
    if yaw != 0.0 {
        let (sy, cy) = yaw.sin_cos();
        let nx = x * cy + z * sy;
        let nz = -x * sy + z * cy;
        x = nx;
        z = nz;
    }
    if roll != 0.0 {
        let (sr, cr) = roll.sin_cos();
        let nx = x * cr - y * sr;
        let ny = x * sr + y * cr;
        x = nx;
        y = ny;
    }
    [x + c[0], y + c[1], z + c[2]]
}

fn add_box(
    sink: &mut GeometrySink<'_>,
    center: [f32; 3],
    size: [f32; 3],
    yaw: f32,
    pitch: f32,
    roll: f32,
    mat: u8,
    wire_mat: Option<u8>,
) {
    let (hx, hy, hz) = (size[0] * 0.5, size[1] * 0.5, size[2] * 0.5);
    let raw = [
        [-hx, -hy, -hz], [hx, -hy, -hz], [hx, hy, -hz], [-hx, hy, -hz],
        [-hx, -hy,  hz], [hx, -hy,  hz], [hx, hy,  hz], [-hx, hy,  hz],
    ];
    let mut pts = [[0.0_f32; 3]; 8];
    for i in 0..8 {
        pts[i] = xform_local(raw[i], center, yaw, pitch, roll);
    }
    const FACES: [[usize; 4]; 6] = [
        [4, 5, 6, 7], [1, 0, 3, 2], [0, 4, 7, 3],
        [5, 1, 2, 6], [3, 7, 6, 2], [0, 1, 5, 4],
    ];
    for [a, b, c, d] in FACES {
        sink.push_tri(pts[a], pts[b], pts[c], mat);
        sink.push_tri(pts[a], pts[c], pts[d], mat);
    }
    if let Some(wm) = wire_mat {
        const EDGES: [[usize; 2]; 12] = [
            [0, 1], [1, 2], [2, 3], [3, 0],
            [4, 5], [5, 6], [6, 7], [7, 4],
            [0, 4], [1, 5], [2, 6], [3, 7],
        ];
        for (i, [a, b]) in EDGES.iter().enumerate() {
            sink.push_line(pts[*a], pts[*b], wm, i as f32 * 0.35);
        }
    }
}

fn add_octahedron(
    sink: &mut GeometrySink<'_>,
    center: [f32; 3],
    r: f32,
    yaw: f32,
    pitch: f32,
    roll: f32,
    mat: u8,
    wire_mat: Option<u8>,
) {
    let raw = [
        [0.0, r, 0.0], [r, 0.0, 0.0], [0.0, 0.0, r],
        [-r, 0.0, 0.0], [0.0, 0.0, -r], [0.0, -r, 0.0],
    ];
    let mut pts = [[0.0_f32; 3]; 6];
    for i in 0..6 {
        pts[i] = xform_local(raw[i], center, yaw, pitch, roll);
    }
    const TRIS: [[usize; 3]; 8] = [
        [0, 2, 1], [0, 3, 2], [0, 4, 3], [0, 1, 4],
        [5, 1, 2], [5, 2, 3], [5, 3, 4], [5, 4, 1],
    ];
    for [a, b, c] in TRIS {
        sink.push_tri(pts[a], pts[b], pts[c], mat);
    }
    if let Some(wm) = wire_mat {
        const EDGES: [[usize; 2]; 12] = [
            [0, 1], [0, 2], [0, 3], [0, 4],
            [5, 1], [5, 2], [5, 3], [5, 4],
            [1, 2], [2, 3], [3, 4], [4, 1],
        ];
        for (i, [a, b]) in EDGES.iter().enumerate() {
            sink.push_line(pts[*a], pts[*b], wm, i as f32 * 0.4);
        }
    }
}

fn add_ring(
    sink: &mut GeometrySink<'_>,
    center: [f32; 3],
    rad: f32,
    segs: usize,
    yaw: f32,
    pitch: f32,
    roll: f32,
    spin: f32,
    mat: u8,
) {
    for s in 0..segs {
        let a0 = spin + (s as f32 / segs as f32) * PI * 2.0;
        let a1 = spin + ((s + 1) as f32 / segs as f32) * PI * 2.0;
        let p0 = xform_local([a0.cos() * rad, 0.0, a0.sin() * rad], center, yaw, pitch, roll);
        let p1 = xform_local([a1.cos() * rad, 0.0, a1.sin() * rad], center, yaw, pitch, roll);
        sink.push_line(p0, p1, mat, s as f32 * 0.3);
    }
}

pub fn build_scene_extras(
    sink: &mut GeometrySink<'_>,
    whisker_anchors: [[f32; 3]; 3], // [nose, cheek_r, cheek_l]
    pose: &Pose,
    t: f32,
    busy_val: f32,
    pulse_amt: f32,
) {
    let (sy, cy) = pose.body_yaw.sin_cos();
    let to_world = |lx: f32, ly: f32, lz: f32| -> [f32; 3] {
        [lx * cy + lz * sy + pose.body_x, ly + pose.hover_y, -lx * sy + lz * cy]
    };

    // 1. Counter-rotating Holographic Emitter Rings
    let ring_spin = t * (0.45 + busy_val * 0.9);
    let radii = [0.68_f32, 0.49];
    let ys = [-0.79_f32, -0.775];
    let r_mat: u8 = if pose.happy_glow > 0.4 { 4 } else if pose.night_glow > 0.55 { 5 } else { 0 };
    for rk in 0..2 {
        let rad = radii[rk] * (1.0 + pulse_amt * 0.11);
        let ry = ys[rk];
        let dir = if rk == 0 { 1.0 } else { -1.0 };
        let tilt = if rk == 1 && busy_val > 0.5 { 0.18 * (t * 1.5).sin() } else { 0.0 };
        for s in 0..RING_SEGS {
            let a0 = ring_spin * dir + (s as f32 / RING_SEGS as f32) * PI * 2.0;
            let a1 = ring_spin * dir + ((s + 1) as f32 / RING_SEGS as f32) * PI * 2.0;
            let (x0, z0) = (a0.cos() * rad, a0.sin() * rad);
            let (x1, z1) = (a1.cos() * rad, a1.sin() * rad);
            sink.push_line([x0, ry + x0 * tilt, z0], [x1, ry + x1 * tilt, z1], r_mat, s as f32 * 0.25);
        }
    }

    // 2. 6 Live-Anchored Glowing Holographic Whiskers (3 left, 3 right)
    let [nose, cheek_r, cheek_l] = whisker_anchors;
    let norm3 = |a: [f32; 3], b: [f32; 3]| -> [f32; 3] {
        let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-6);
        [d[0] / l, d[1] / l, d[2] / l]
    };
    let vr = norm3(cheek_r, nose);
    let vl = norm3(cheek_l, nose);
    let w_tw = (t * 18.0).sin() * pose.sniff * 0.032;
    let w_mat: u8 = if pose.happy_glow > 0.5 { 4 } else { 0 };
    for w in 0..3 {
        let fan_y = (w as f32 - 1.0) * 0.048 + w_tw * if w % 2 == 0 { 1.0 } else { -1.0 };
        let len = if w == 1 { 0.20 } else { 0.165 };
        sink.push_line(cheek_r, [cheek_r[0] + vr[0] * len, cheek_r[1] + vr[1] * len + fan_y, cheek_r[2] + vr[2] * len], w_mat, w as f32 * 0.7);
        sink.push_line(cheek_l, [cheek_l[0] + vl[0] * len, cheek_l[1] + vl[1] * len + fan_y, cheek_l[2] + vl[2] * len], w_mat, w as f32 * 0.7 + 1.1);
    }

    // 3. Task Props & Interactive 3D Toys
    let tt = pose.prop_t;
    let sc = pose.prop_intensity.max(0.01);

    match pose.prop {
        PropKind::None => {}
        PropKind::CodeConsole => {
            let (cz, y_top, y_bot, xh) = (0.62_f32, -0.07_f32, -0.37_f32, 0.31_f32);
            let tl = to_world(-xh, y_top, cz - 0.04);
            let tr = to_world(xh, y_top, cz - 0.04);
            let bl = to_world(-xh, y_bot, cz + 0.02);
            let br = to_world(xh, y_bot, cz + 0.02);
            sink.push_tri(bl, br, tr, 0);
            sink.push_tri(bl, tr, tl, 0);
            sink.push_line(tl, tr, 0, 0.0);
            sink.push_line(bl, br, 0, 1.0);
            sink.push_line(bl, tl, 0, 2.0);
            sink.push_line(br, tr, 0, 3.0);
            for b in 0..10 {
                let row = b % 5;
                let col_slot = b / 5;
                let frac = (row as f32 + 0.5) / 5.0;
                let ly = lerp(y_bot + 0.035, y_top - 0.035, frac);
                let lz = lerp(cz + 0.028, cz - 0.028, frac);
                let indent = match row % 3 { 1 => 0.05, 2 => 0.09, _ => 0.0 };
                let xs = if col_slot == 0 { -xh + 0.04 + indent } else { 0.02 + (row % 2) as f32 * 0.03 };
                let max_l = if col_slot == 0 { 0.18 } else { 0.19 };
                let len = max_l * (0.35 + 0.65 * (t * 5.6 + b as f32 * 1.37).sin().abs());
                let xe = (xs + len).min(xh - 0.03);
                let bmat: u8 = if b == 2 || b == 7 { 2 } else if b == 4 { 6 } else { 0 };
                sink.push_line(to_world(xs, ly, lz), to_world(xe, ly, lz), bmat, b as f32 * 0.6);
            }
            if (t * 11.0).sin() > 0.0 {
                let cy_c = y_bot + 0.095;
                sink.push_line(to_world(0.22, cy_c - 0.018, cz + 0.01), to_world(0.22, cy_c + 0.018, cz + 0.01), 6, 0.0);
            }
        }
        PropKind::WrenchGear => {
            let gc = to_world(-0.14, -0.10, 0.58);
            let spin = t * 2.8;
            let teeth = 8;
            for i in 0..teeth {
                let a0 = spin + (i as f32 / teeth as f32) * PI * 2.0;
                let a1 = spin + ((i as f32 + 0.5) / teeth as f32) * PI * 2.0;
                let a2 = spin + ((i as f32 + 1.0) / teeth as f32) * PI * 2.0;
                let p0 = [gc[0] + a0.cos() * 0.095, gc[1] + a0.sin() * 0.095, gc[2]];
                let p1 = [gc[0] + a1.cos() * 0.145, gc[1] + a1.sin() * 0.145, gc[2]];
                let p2 = [gc[0] + a2.cos() * 0.095, gc[1] + a2.sin() * 0.095, gc[2]];
                sink.push_tri(gc, p0, p1, 4);
                sink.push_tri(gc, p1, p2, 4);
                sink.push_line(p0, p1, 4, i as f32 * 0.4);
                sink.push_line(p1, p2, 4, i as f32 * 0.4 + 0.2);
            }
            let sw = (t * 9.5).sin() * 0.55;
            let wp = to_world(0.20, -0.06 + (t * 9.5).sin() * 0.07, 0.56);
            add_box(sink, wp, [0.045, 0.28, 0.032], pose.body_yaw, 0.1, sw - 0.35, 0, Some(4));
            let jp = to_world(0.15, 0.07 + (t * 9.5).sin() * 0.08, 0.56);
            add_octahedron(sink, jp, 0.065, pose.body_yaw, 0.0, sw, 4, Some(4));
        }
        PropKind::MagnifyingRadar => {
            let sweep = (t * 2.4).sin();
            let lc = to_world(0.16 + sweep * 0.12, 0.14, 0.62);
            let segs = 10;
            for i in 0..segs {
                let a0 = (i as f32 / segs as f32) * PI * 2.0;
                let a1 = ((i + 1) as f32 / segs as f32) * PI * 2.0;
                let p0 = [lc[0] + a0.cos() * 0.14, lc[1] + a0.sin() * 0.14, lc[2]];
                let p1 = [lc[0] + a1.cos() * 0.14, lc[1] + a1.sin() * 0.14, lc[2]];
                sink.push_tri(lc, p0, p1, 6);
                sink.push_line(p0, p1, 6, i as f32 * 0.5);
            }
            sink.push_line([lc[0] + 0.08, lc[1] - 0.10, lc[2]], to_world(0.24 + sweep * 0.12, -0.06, 0.54), 4, 0.0);
            let ping = (t * 0.9) % 1.0;
            add_ring(sink, [lc[0], lc[1], lc[2] + 0.06], 0.08 + ping * 0.24, 14, pose.body_yaw, PI * 0.5, 0.0, t * 2.0, 6);
        }
        PropKind::HoloTome => {
            let bc = to_world(0.0, -0.14, 0.60);
            add_box(sink, [bc[0] - 0.13, bc[1], bc[2]], [0.24, 0.20, 0.018], pose.body_yaw - 0.38, 0.24, 0.0, 0, Some(0));
            add_box(sink, [bc[0] + 0.13, bc[1], bc[2]], [0.24, 0.20, 0.018], pose.body_yaw + 0.38, 0.24, 0.0, 0, Some(0));
            let pa = (t * 1.6).sin() * 1.15;
            let pm = to_world(pa.sin() * 0.11, -0.11 + pa.cos() * 0.05, 0.60 + pa.cos() * 0.04);
            let sb = to_world(0.0, -0.22, 0.60);
            let st = to_world(0.0, -0.04, 0.60);
            sink.push_line(sb, st, 4, 0.0);
            sink.push_line(st, [pm[0], pm[1] + 0.08, pm[2]], 6, 1.0);
            sink.push_line(sb, [pm[0], pm[1] - 0.08, pm[2]], 6, 1.4);
            sink.push_line([pm[0], pm[1] - 0.08, pm[2]], [pm[0], pm[1] + 0.08, pm[2]], 6, 1.8);
        }
        PropKind::QuillRibbon => {
            let sx = (t * 6.2).sin();
            let tip = to_world(0.08 + sx * 0.14, -0.06 + (t * 9.3).cos() * 0.05, 0.60);
            let top = to_world(0.22 + sx * 0.12, 0.20 + (t * 9.3).cos() * 0.04, 0.56);
            sink.push_line(tip, top, 4, 0.0);
            add_octahedron(sink, top, 0.045, t * 3.0, 0.0, 0.0, 5, Some(4));
            for s in 0..12 {
                let u0 = s as f32 / 12.0;
                let u1 = (s + 1) as f32 / 12.0;
                let y0 = -0.14 + (u0 * 7.5 - t * 5.2).sin() * 0.065;
                let y1 = -0.14 + (u1 * 7.5 - t * 5.2).sin() * 0.065;
                sink.push_line(to_world(-0.28 + u0 * 0.56, y0, 0.62), to_world(-0.28 + u1 * 0.56, y1, 0.62), if s % 3 == 0 { 5 } else { 0 }, s as f32 * 0.4);
            }
        }
        PropKind::NeuralGyro => {
            add_ring(sink, [pose.body_x, 0.72 + pose.hover_y, 0.05], 0.48, 20, t * 1.1, 0.62, t * 0.5, 0.0, 5);
            add_ring(sink, [pose.body_x, 0.72 + pose.hover_y, 0.05], 0.36, 16, -t * 1.6, -0.78, -t * 0.8, 0.0, 0);
            for k in 0..4 {
                let a = t * 1.9 + k as f32 * (PI * 0.5);
                let c = [pose.body_x + a.cos() * 0.54, 0.68 + pose.hover_y + (a * 2.0).sin() * 0.14, a.sin() * 0.46];
                add_octahedron(sink, c, 0.055, t * 3.0 + k as f32, t * 2.0, 0.0, if k % 2 == 0 { 5 } else { 0 }, Some(5));
            }
        }
        PropKind::SwarmDrones => {
            let beat = (t * 5.2).sin();
            let b0 = to_world(0.22 + beat * 0.08, 0.04, 0.46);
            let b1 = to_world(0.36 + beat * 0.18, 0.32 + (t * 5.2).cos() * 0.12, 0.56);
            sink.push_line(b0, b1, 4, 0.0);
            let n = pose.subagent_count.clamp(2, 6);
            for d in 0..n {
                let a = t * 2.1 + (d as f32 / n as f32) * PI * 2.0;
                let r = 0.66 + (t * 3.0 + d as f32).sin() * 0.08;
                let pos = [pose.body_x + a.cos() * r, 0.35 + pose.hover_y + (t * 2.8 + d as f32 * 1.7).sin() * 0.22, a.sin() * r];
                add_octahedron(sink, pos, 0.068, a, 0.3, 0.0, if d % 2 == 0 { 6 } else { 0 }, Some(6));
                sink.push_line(b1, pos, 6, d as f32 * 0.9);
            }
        }
        PropKind::AudioRings => {
            for r in 0..3 {
                let rad = 0.46 + r as f32 * 0.14 + (t * 10.0 - r as f32 * 1.4).sin() * 0.04;
                add_ring(sink, [pose.body_x, 0.38 + pose.hover_y, 0.05], rad, 18, 0.0, PI * 0.5 + (t * 2.0 + r as f32).sin() * 0.15, 0.0, t * if r % 2 == 0 { 1.2 } else { -1.2 }, if r == 1 { 6 } else { 0 });
            }
        }
        PropKind::WarningBeacon => {
            let by = 1.12 + pose.hover_y + (t * 8.0).sin() * 0.04;
            add_octahedron(sink, [pose.body_x, by, 0.08], 0.105, t * 4.5, 0.0, 0.0, 2, Some(4));
            let ping = (t * 1.6) % 1.0;
            add_ring(sink, [pose.body_x, by, 0.08], 0.12 + ping * 0.36, 16, 0.0, 0.0, 0.0, t * 3.0, 2);
        }
        PropKind::DizzyStars => {
            for s in 0..3 {
                let a = t * 4.8 + s as f32 * (PI * 2.0 / 3.0);
                let c = [pose.body_x + a.cos() * 0.42, 0.88 + pose.hover_y + (a * 2.0).sin() * 0.05, a.sin() * 0.36];
                add_octahedron(sink, c, 0.052, t * 6.0, t * 4.0, 0.0, 4, Some(2));
            }
        }
        PropKind::Toy(Toy::Cheese) => {
            let nib = (tt * 17.5).sin() * 0.015;
            let cc = to_world(0.0, 0.04 + nib, 0.58);
            let s = 0.16 * sc;
            let cyaw = pose.body_yaw + 0.35 + (tt * 2.2).sin() * 0.12;
            let raw = [
                [-s, -s * 0.55, -s * 0.65], [s, -s * 0.55, -s * 0.45], [0.0, -s * 0.55, s * 0.95],
                [-s,  s * 0.55, -s * 0.65], [s,  s * 0.55, -s * 0.45], [0.0,  s * 0.55, s * 0.95],
            ];
            let mut w = [[0.0_f32; 3]; 6];
            for i in 0..6 {
                w[i] = xform_local(raw[i], cc, cyaw, 0.18, 0.1);
            }
            sink.push_tri(w[3], w[4], w[5], 4);
            sink.push_tri(w[0], w[2], w[1], 4);
            sink.push_tri(w[0], w[1], w[4], 4); sink.push_tri(w[0], w[4], w[3], 4);
            sink.push_tri(w[1], w[2], w[5], 4); sink.push_tri(w[1], w[5], w[4], 4);
            sink.push_tri(w[2], w[0], w[3], 4); sink.push_tri(w[2], w[3], w[5], 4);
            const WE: [[usize; 2]; 9] = [[0, 1], [1, 2], [2, 0], [3, 4], [4, 5], [5, 3], [0, 3], [1, 4], [2, 5]];
            for (i, [a, b]) in WE.iter().enumerate() {
                sink.push_line(w[*a], w[*b], 4, i as f32 * 0.3);
            }
        }
        PropKind::Toy(Toy::Yarn) => {
            let side = (tt * 2.2).sin();
            let bounce = (tt * 4.4).sin().abs();
            let c = [side * 0.44 + pose.body_x, -0.52 + bounce * 0.56 + pose.hover_y * 0.3, 0.56 + (tt * 2.2).cos() * 0.12];
            let r = 0.135 * sc;
            add_octahedron(sink, c, r, tt * 5.2, tt * 3.8, tt * 2.1, 5, Some(2));
            add_ring(sink, c, r * 1.08, 12, tt * 4.5, 0.7, 0.4, 0.0, 2);
            add_ring(sink, c, r * 1.08, 12, -tt * 3.8, -0.8, 1.1, 0.0, 5);
            for k in 0..6 {
                let t0 = tt - k as f32 * 0.06;
                let t1 = tt - (k + 1) as f32 * 0.06;
                let p0 = [(t0 * 2.2).sin() * 0.44, -0.52 + (t0 * 4.4).sin().abs() * 0.56, 0.56 + (t0 * 2.2).cos() * 0.12];
                let p1 = [(t1 * 2.2).sin() * 0.44, -0.52 + (t1 * 4.4).sin().abs() * 0.56, 0.56 + (t1 * 2.2).cos() * 0.12];
                sink.push_line(p0, p1, 2, k as f32 * 0.5);
            }
        }
        PropKind::Toy(Toy::Laser) => {
            let [lx, lz] = pose.laser_pos;
            let ly = -0.74_f32;
            add_octahedron(sink, [lx, ly + 0.03, lz], 0.055 * sc, tt * 8.0, 0.0, 0.0, 2, Some(2));
            add_ring(sink, [lx, ly, lz], 0.10 + (tt * 14.0).sin() * 0.025, 12, 0.0, 0.0, 0.0, tt * 4.0, 2);
            sink.push_line([lx * 0.35 + 0.55, 1.15, lz + 0.35], [lx, ly + 0.03, lz], 2, tt * 4.0);
        }
        PropKind::Toy(Toy::Coffee) => {
            let sp = (tt % 3.2) / 3.2;
            let sipping = (0.25..0.72).contains(&sp);
            let mc = to_world(0.14, if sipping { 0.14 } else { -0.06 }, 0.54);
            let (r, h, segs) = (0.095 * sc, 0.15 * sc, 6);
            for i in 0..segs {
                let a0 = (i as f32 / segs as f32) * PI * 2.0 + pose.body_yaw;
                let a1 = ((i + 1) as f32 / segs as f32) * PI * 2.0 + pose.body_yaw;
                let b0 = [mc[0] + a0.cos() * r * 0.85, mc[1] - h * 0.5, mc[2] + a0.sin() * r * 0.85];
                let b1 = [mc[0] + a1.cos() * r * 0.85, mc[1] - h * 0.5, mc[2] + a1.sin() * r * 0.85];
                let t0 = [mc[0] + a0.cos() * r, mc[1] + h * 0.5, mc[2] + a0.sin() * r];
                let t1 = [mc[0] + a1.cos() * r, mc[1] + h * 0.5, mc[2] + a1.sin() * r];
                sink.push_tri(b0, b1, t1, 0);
                sink.push_tri(b0, t1, t0, 0);
                sink.push_tri([mc[0], mc[1] + h * 0.38, mc[2]], t0, t1, 4);
                sink.push_line(t0, t1, 4, i as f32 * 0.4);
                sink.push_line(b0, t0, 0, i as f32 * 0.4);
            }
            sink.push_line([mc[0] + r, mc[1] + h * 0.25, mc[2]], [mc[0] + r + 0.06, mc[1], mc[2]], 4, 0.0);
            sink.push_line([mc[0] + r + 0.06, mc[1], mc[2]], [mc[0] + r, mc[1] - h * 0.25, mc[2]], 4, 0.5);
        }
        PropKind::Toy(Toy::Cube) => {
            let cc = to_world(0.0, 0.04 + (tt * 3.0).sin() * 0.04, 0.60);
            let (outer, inner) = (0.20 * sc, 0.105 * sc);
            add_box(sink, cc, [inner, inner, inner], tt * 2.6, tt * 1.9, tt * 1.1, 5, Some(4));
            let (ho, hi) = (outer * 0.5, inner * 0.5);
            let signs: [[f32; 3]; 8] = [
                [-1.0, -1.0, -1.0], [1.0, -1.0, -1.0], [1.0, 1.0, -1.0], [-1.0, 1.0, -1.0],
                [-1.0, -1.0,  1.0], [1.0, -1.0,  1.0], [1.0, 1.0,  1.0], [-1.0, 1.0,  1.0],
            ];
            let mut op = [[0.0_f32; 3]; 8];
            let mut ip = [[0.0_f32; 3]; 8];
            for k in 0..8 {
                let s = signs[k];
                op[k] = xform_local([s[0] * ho, s[1] * ho, s[2] * ho], cc, -tt * 1.4, tt * 1.1, 0.0);
                ip[k] = xform_local([s[0] * hi, s[1] * hi, s[2] * hi], cc, tt * 2.6, tt * 1.9, tt * 1.1);
            }
            const CE: [[usize; 2]; 12] = [
                [0, 1], [1, 2], [2, 3], [3, 0],
                [4, 5], [5, 6], [6, 7], [7, 4],
                [0, 4], [1, 5], [2, 6], [3, 7],
            ];
            for (i, [a, b]) in CE.iter().enumerate() {
                sink.push_line(op[*a], op[*b], 0, i as f32 * 0.3);
            }
            for k in 0..8 {
                sink.push_line(op[k], ip[k], 5, k as f32 * 0.45);
            }
        }
        PropKind::Toy(Toy::Umbrella) => {
            let uc = to_world(0.08, 1.08, 0.04);
            let apex = [uc[0], uc[1] + 0.18 * sc, uc[2]];
            let rad = 0.62 * sc;
            let ribs = 8;
            sink.push_line(apex, to_world(0.18, 0.04, 0.34), 4, 0.0);
            for i in 0..ribs {
                let a0 = (i as f32 / ribs as f32) * PI * 2.0 + tt * 0.5;
                let a1 = ((i + 1) as f32 / ribs as f32) * PI * 2.0 + tt * 0.5;
                let p0 = [uc[0] + a0.cos() * rad, uc[1] - 0.04, uc[2] + a0.sin() * rad];
                let p1 = [uc[0] + a1.cos() * rad, uc[1] - 0.04, uc[2] + a1.sin() * rad];
                sink.push_tri(apex, p0, p1, if i % 2 == 0 { 5 } else { 0 });
                sink.push_line(apex, p0, 0, i as f32 * 0.4);
                sink.push_line(p0, p1, 5, i as f32 * 0.4 + 0.2);
            }
            for r in 0..14 {
                let ang = (r as f32 / 14.0) * PI * 2.0 + 0.3;
                let rr = 0.66 + (r % 3) as f32 * 0.12;
                let fall = (tt * 1.9 + r as f32 * 0.37) % 1.0;
                let ry = 1.15 - fall * 1.85;
                let (rx, rz) = (ang.cos() * rr, ang.sin() * rr);
                sink.push_line([rx, ry, rz], [rx, ry - 0.14, rz], 0, r as f32 * 0.5);
            }
        }
        PropKind::Toy(Toy::Music) => {
            let dc = to_world(0.0, -0.26, 0.58);
            add_box(sink, dc, [0.64 * sc, 0.04, 0.24 * sc], pose.body_yaw, 0.12, 0.0, 0, Some(5));
            add_ring(sink, [dc[0] - 0.16 * cy, dc[1] + 0.03, dc[2] + 0.16 * sy], 0.095 * sc, 12, pose.body_yaw, 0.12, 0.0, tt * 6.5, 4);
            add_ring(sink, [dc[0] + 0.16 * cy, dc[1] + 0.03, dc[2] - 0.16 * sy], 0.095 * sc, 12, pose.body_yaw, 0.12, 0.0, -tt * 6.5, 6);
            const EQ_MATS: [u8; 7] = [0, 6, 5, 4, 5, 6, 0];
            for b in 0..7 {
                let bx = (b as f32 - 3.0) * 0.082;
                let bh = (0.06 + (tt * 8.4 + b as f32 * 0.92).sin().abs() * 0.22) * sc;
                let bp = to_world(bx, -0.14 + bh * 0.5, 0.64);
                add_box(sink, bp, [0.038, bh, 0.025], pose.body_yaw, 0.0, 0.0, EQ_MATS[b], Some(EQ_MATS[b]));
            }
        }
        PropKind::Toy(Toy::Drone) => {
            let dx = (tt * 2.2).sin() * 0.72;
            let dy = 0.55 + (tt * 4.4).sin() * 0.22;
            let dz = (tt * 2.2).cos() * 0.58;
            let heading = ((tt * 2.2).cos() * 0.72).atan2(-(tt * 2.2).sin() * 0.58);
            let bank = -(tt * 2.2).sin() * 0.52;
            let s = 0.15 * sc;
            let raw = [[0.0, 0.0, s * 1.4], [-s * 1.15, 0.0, -s * 0.85], [s * 1.15, 0.0, -s * 0.85], [0.0, s * 0.42, -s * 0.35]];
            let mut d = [[0.0_f32; 3]; 4];
            for i in 0..4 {
                d[i] = xform_local(raw[i], [dx, dy, dz], heading, 0.12, bank);
            }
            sink.push_tri(d[0], d[1], d[3], 6);
            sink.push_tri(d[0], d[3], d[2], 6);
            sink.push_tri(d[0], d[2], d[1], 0);
            sink.push_tri(d[1], d[2], d[3], 6);
            sink.push_line(d[0], d[1], 6, 0.0);
            sink.push_line(d[0], d[2], 6, 0.5);
            sink.push_line(d[1], d[2], 4, 1.0);
            sink.push_line(d[0], d[3], 0, 1.5);
        }
        PropKind::Toy(Toy::Juggle) => {
            for j in 0..2 {
                let ph = tt * 4.8 + (j + 1) as f32 * (PI * 2.0 / 3.0);
                let wp = to_world(ph.sin() * 0.38, 0.32 + ph.cos().abs() * 0.62, 0.32);
                let m = if j == 0 { 4 } else { 5 };
                add_octahedron(sink, wp, 0.082 * sc, tt * 5.0 + j as f32, tt * 3.0, 0.0, m, Some(m));
            }
        }
        PropKind::Toy(Toy::Party) => {
            add_ring(sink, [pose.body_x, 0.45 + pose.hover_y, 0.0], 0.68 * sc, 20, tt * 2.4, 0.52, tt * 1.2, 0.0, 4);
            add_ring(sink, [pose.body_x, 0.45 + pose.hover_y, 0.0], 0.54 * sc, 16, -tt * 3.1, -0.64, -tt * 1.5, 0.0, 2);
        }
        PropKind::Toy(Toy::Wheel) => {
            // 3D Glowing Spoked Holographic Exercise Wheel + Sleek A-Frame Stand!
            let wc = [pose.body_x, 0.04, -0.02];
            let r = 0.96 * sc;
            let hw = 0.24 * sc; // half-width in Z
            let segs = 20usize;
            let spin = -tt * 8.2; // bottom rungs rush backward right under his feet!
            let (mut prev_f, mut prev_b) = ([0.0_f32; 3], [0.0_f32; 3]);
            for i in 0..=segs {
                let a = (i as f32 / segs as f32) * PI * 2.0 + spin;
                let (ca, sa) = (a.cos() * r, a.sin() * r);
                let pf = [wc[0] + ca, wc[1] + sa, wc[2] + hw];
                let pb = [wc[0] + ca, wc[1] + sa, wc[2] - hw];
                if i > 0 {
                    let rim_mat = if i % 2 == 0 { 0 } else { 4 };
                    sink.push_line(prev_f, pf, rim_mat, i as f32 * 0.25);
                    sink.push_line(prev_b, pb, rim_mat, i as f32 * 0.25 + 0.5);
                    // Subtle translucent tread strip facets on every other segment
                    if i % 2 == 0 {
                        sink.push_tri(prev_f, pf, pb, 0);
                        sink.push_tri(prev_f, pb, prev_b, 0);
                    }
                    // Rotating cross-rungs & back spokes!
                    if i % 2 == 0 {
                        sink.push_line(pf, pb, 4, i as f32 * 0.4);
                    }
                    if i % 4 == 0 {
                        sink.push_line([wc[0], wc[1], wc[2] - hw], pb, 6, i as f32 * 0.3);
                    }
                }
                prev_f = pf;
                prev_b = pb;
            }
            // Glowing emerald/gold axle hub behind him
            let hub = [wc[0], wc[1], wc[2] - hw - 0.04];
            add_octahedron(sink, hub, 0.11 * sc, 0.0, 0.0, spin, 6, Some(4));
            // Sleek A-frame holographic stand anchored to the floor below the wheel!
            let fl = [wc[0] - 0.56 * sc, wc[1] - r - 0.04, wc[2] - hw - 0.10];
            let fr = [wc[0] + 0.56 * sc, wc[1] - r - 0.04, wc[2] - hw - 0.10];
            let f_front_l = [wc[0] - 0.56 * sc, wc[1] - r - 0.04, wc[2] + hw + 0.06];
            let f_front_r = [wc[0] + 0.56 * sc, wc[1] - r - 0.04, wc[2] + hw + 0.06];
            sink.push_line(hub, fl, 0, 0.0);
            sink.push_line(hub, fr, 0, 0.5);
            sink.push_line(fl, fr, 6, 1.0);
            sink.push_line(fl, f_front_l, 0, 1.5);
            sink.push_line(fr, f_front_r, 0, 2.0);
            sink.push_line(f_front_l, f_front_r, 6, 2.5);
        }
        PropKind::Toy(Toy::HamsterBall) => {
            // 3D Translucent Crystal Geodesic Hamster Ball enclosing the mouse & rolling physically!
            let bc = [pose.body_x, 0.04, 0.0];
            let r = 1.06 * sc;
            let rz = pose.ball_spin[0];
            let rx = pose.ball_spin[1];
            let rot_ball = |p: [f32; 3]| -> [f32; 3] {
                // Rotate around Z (horizontal rolling), then X (vertical rolling)
                let (cz, sz) = (rz.cos(), rz.sin());
                let x1 = p[0] * cz - p[1] * sz;
                let y1 = p[0] * sz + p[1] * cz;
                let z1 = p[2];
                let (cx, sx) = (rx.cos(), rx.sin());
                let y2 = y1 * cx - z1 * sx;
                let z2 = y1 * sx + z1 * cx;
                [bc[0] + x1, bc[1] + y2, bc[2] + z2]
            };

            let segs = 22usize;
            // 1. Equatorial amber-gold latch seam ring (XZ plane)
            let mut prev = rot_ball([r, 0.0, 0.0]);
            for i in 1..=segs {
                let a = (i as f32 / segs as f32) * PI * 2.0;
                let cur = rot_ball([a.cos() * r, 0.0, a.sin() * r]);
                sink.push_line(prev, cur, 4, i as f32 * 0.2);
                prev = cur;
            }
            // 2. Two orthogonal glowing cyan/emerald meridian rings (XY & YZ planes)
            let mut prev_xy = rot_ball([r, 0.0, 0.0]);
            let mut prev_yz = rot_ball([0.0, r, 0.0]);
            for i in 1..=segs {
                let a = (i as f32 / segs as f32) * PI * 2.0;
                let cur_xy = rot_ball([a.cos() * r, a.sin() * r, 0.0]);
                let cur_yz = rot_ball([0.0, a.cos() * r, a.sin() * r]);
                sink.push_line(prev_xy, cur_xy, 0, i as f32 * 0.25);
                sink.push_line(prev_yz, cur_yz, 6, i as f32 * 0.25 + 0.5);
                prev_xy = cur_xy;
                prev_yz = cur_yz;
            }
            // 3. Diagonal geodesic ribs + air-vent latitude rings (north & south)
            for lat_sign in [-1.0_f32, 1.0_f32] {
                let y_lat = lat_sign * r * 0.56;
                let r_lat = (r * r - y_lat * y_lat).sqrt();
                let mut pl = rot_ball([r_lat, y_lat, 0.0]);
                for i in 1..=14 {
                    let a = (i as f32 / 14.0) * PI * 2.0;
                    let cl = rot_ball([a.cos() * r_lat, y_lat, a.sin() * r_lat]);
                    sink.push_line(pl, cl, 0, i as f32 * 0.35);
                    // Subtle crystal vent facets (only 14 tiny triangles per hemisphere -> ultra-transparent!)
                    if i % 2 == 0 {
                        let pole = rot_ball([0.0, lat_sign * r, 0.0]);
                        sink.push_tri(pole, pl, cl, 6);
                    }
                    pl = cl;
                }
            }
        }
    }
}
