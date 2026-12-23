//! Thumbnail shapes.
//!
//! Every shape is a signed distance function: given a point relative to the
//! centre of a `w`x`h` box it returns the distance to the shape's edge in
//! pixels, negative inside. Antialiased coverage then comes from one clamp
//! (`0.5 - d`), the same trick the rounded-rect code uses, so a new shape is
//! one more distance function rather than another pile of drawing code. The
//! picker turns a shape into an 8-bit mask once per size and reuses it for
//! every thumbnail; the selection ring evaluates the distance directly so it
//! follows the outline exactly.
//!
//! Coordinates: origin at the box centre, x right, y down.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeKind {
    Rounded,
    Parallelogram,
    Ellipse,
    Squircle,
}

impl ShapeKind {
    pub fn parse(s: &str) -> Option<ShapeKind> {
        match s.trim().trim_matches('"').to_ascii_lowercase().replace('-', "_").as_str() {
            "rounded" | "rect" | "rounded_rect" => Some(ShapeKind::Rounded),
            "parallelogram" | "skew" | "slice" => Some(ShapeKind::Parallelogram),
            "ellipse" | "circle" | "oval" => Some(ShapeKind::Ellipse),
            "squircle" => Some(ShapeKind::Squircle),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Shape {
    pub kind: ShapeKind,
    /// Corner rounding in pixels. Used by `rounded` and `parallelogram`; the
    /// ellipse and squircle are already round.
    pub radius: f64,
    /// Lean of the parallelogram in degrees; positive leans like `/`.
    pub skew_deg: f64,
}

/// A shape resolved for one box size, ready to be evaluated per pixel.
pub enum Geometry {
    RoundedBox { hx: f64, hy: f64, r: f64 },
    /// `|x/a|^n + |y/b|^n = 1`; n=2 is an ellipse, n=4 a squircle.
    Super { a: f64, b: f64, n: f64 },
    /// A convex polygon, already inset by `r` so subtracting `r` from the
    /// distance rounds the corners.
    Poly { verts: Vec<(f64, f64)>, r: f64 },
}

impl Shape {
    pub fn geometry(&self, w: f64, h: f64) -> Geometry {
        let (hx, hy) = (w / 2.0, h / 2.0);
        match self.kind {
            ShapeKind::Rounded => Geometry::RoundedBox { hx, hy, r: self.radius.clamp(0.0, hx.min(hy)) },
            ShapeKind::Ellipse => Geometry::Super { a: hx, b: hy, n: 2.0 },
            ShapeKind::Squircle => Geometry::Super { a: hx, b: hy, n: 4.0 },
            ShapeKind::Parallelogram => {
                let s = self.lean_px(w, h);
                let s = if self.skew_deg < 0.0 { -s } else { s };
                // Top edge shifted right for a positive skew.
                let verts = vec![(-hx + s.max(0.0), -hy), (hx + s.min(0.0), -hy), (hx - s.max(0.0), hy), (-hx - s.min(0.0), hy)];
                polygon(verts, self.radius)
            }
        }
    }

    /// How far, in pixels, a parallelogram's slanted sides lean across the
    /// full height of a `w`x`h` box -- zero for every other shape. Capped well
    /// under the width so the shape can't invert. The layout uses it to pack
    /// neighbouring parallelograms: their slanted edges are parallel, so each
    /// can sit this much closer to the last than its box suggests.
    pub fn lean_px(&self, w: f64, h: f64) -> f64 {
        if self.kind != ShapeKind::Parallelogram {
            return 0.0;
        }
        (h * self.skew_deg.abs().min(80.0).to_radians().tan()).min(w * 0.8)
    }

    /// 8-bit antialiased coverage of the shape inside a `w`x`h` box.
    pub fn mask(&self, w: i32, h: i32) -> Vec<u8> {
        let g = self.geometry(w as f64, h as f64);
        let mut out = vec![0u8; (w.max(0) * h.max(0)) as usize];
        for y in 0..h {
            for x in 0..w {
                let c = g.coverage(x as f64 + 0.5 - w as f64 / 2.0, y as f64 + 0.5 - h as f64 / 2.0);
                out[(y * w + x) as usize] = (c * 255.0 + 0.5) as u8;
            }
        }
        out
    }
}

/// Build a rounded convex polygon: inset every edge by `r` (capped so the
/// inset can't collapse) and let `sdf` give the distance back out.
fn polygon(verts: Vec<(f64, f64)>, radius: f64) -> Geometry {
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
    for &(x, y) in &verts {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let r = radius.clamp(0.0, 0.35 * (max_x - min_x).min(max_y - min_y));
    if r <= 0.0 {
        return Geometry::Poly { verts, r: 0.0 };
    }
    let n = verts.len();
    let (cx, cy) = verts.iter().fold((0.0, 0.0), |a, v| (a.0 + v.0, a.1 + v.1));
    let (cx, cy) = (cx / n as f64, cy / n as f64);
    // Outward unit normal of the edge from vertex i to i+1.
    let normal = |i: usize| {
        let (a, b) = (verts[i], verts[(i + 1) % n]);
        let (ex, ey) = (b.0 - a.0, b.1 - a.1);
        let len = (ex * ex + ey * ey).sqrt().max(1e-12);
        let (mut nx, mut ny) = (ey / len, -ex / len);
        let (mx, my) = ((a.0 + b.0) / 2.0 - cx, (a.1 + b.1) / 2.0 - cy);
        if nx * mx + ny * my < 0.0 {
            nx = -nx;
            ny = -ny;
        }
        (nx, ny)
    };
    let inset = (0..n)
        .map(|i| {
            let (n0, n1) = (normal((i + n - 1) % n), normal(i));
            let k = r / (1.0 + n0.0 * n1.0 + n0.1 * n1.1).max(1e-6);
            (verts[i].0 - (n0.0 + n1.0) * k, verts[i].1 - (n0.1 + n1.1) * k)
        })
        .collect();
    Geometry::Poly { verts: inset, r }
}

impl Geometry {
    /// Signed distance from `(px, py)` (box-centre relative) to the edge.
    pub fn sdf(&self, px: f64, py: f64) -> f64 {
        match self {
            Geometry::RoundedBox { hx, hy, r } => {
                let qx = px.abs() - (hx - r);
                let qy = py.abs() - (hy - r);
                (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r
            }
            Geometry::Super { a, b, n } => {
                // First-order distance to an implicit curve: F / |grad F|.
                // Exact enough within a pixel of the edge, which is all
                // antialiasing and the ring look at.
                let (u, v) = ((px / a).abs(), (py / b).abs());
                let f = u.powf(*n) + v.powf(*n) - 1.0;
                let gx = n * u.powf(n - 1.0) / a;
                let gy = n * v.powf(n - 1.0) / b;
                let g = (gx * gx + gy * gy).sqrt();
                if g < 1e-9 {
                    -a.min(*b)
                } else {
                    f / g
                }
            }
            Geometry::Poly { verts, r } => poly_sdf(px, py, verts) - r,
        }
    }

    /// Half extents `(x, y)` of an axis-aligned box, centred on the shape,
    /// whose every point is inside it by at least `margin` pixels -- so the
    /// distance field need not be evaluated there. Only the rounded rectangle
    /// has a simple one; the other shapes return `None`.
    pub fn core(&self, margin: f64) -> Option<(f64, f64)> {
        match self {
            Geometry::RoundedBox { hx, hy, r } => {
                let (cx, cy) = (hx - r - margin, hy - r - margin);
                (cx > 0.0 && cy > 0.0).then_some((cx, cy))
            }
            _ => None,
        }
    }

    pub fn coverage(&self, px: f64, py: f64) -> f64 {
        (0.5 - self.sdf(px, py)).clamp(0.0, 1.0)
    }
}

/// Exact signed distance to a simple polygon (negative inside).
fn poly_sdf(px: f64, py: f64, v: &[(f64, f64)]) -> f64 {
    let n = v.len();
    let mut d = (px - v[0].0).powi(2) + (py - v[0].1).powi(2);
    let mut sign = 1.0;
    let mut j = n - 1;
    for i in 0..n {
        let (ex, ey) = (v[j].0 - v[i].0, v[j].1 - v[i].1);
        let (wx, wy) = (px - v[i].0, py - v[i].1);
        let t = ((wx * ex + wy * ey) / (ex * ex + ey * ey).max(1e-12)).clamp(0.0, 1.0);
        let (bx, by) = (wx - ex * t, wy - ey * t);
        d = d.min(bx * bx + by * by);
        let c = (py >= v[i].1, py < v[j].1, ex * wy > ey * wx);
        if (c.0 && c.1 && c.2) || (!c.0 && !c.1 && !c.2) {
            sign = -sign;
        }
        j = i;
    }
    sign * d.sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [ShapeKind; 4] = [ShapeKind::Rounded, ShapeKind::Parallelogram, ShapeKind::Ellipse, ShapeKind::Squircle];

    fn shape(kind: ShapeKind) -> Shape {
        Shape { kind, radius: 10.0, skew_deg: 14.0 }
    }

    /// Fraction of a pixel inside the shape, by sampling the sign of the
    /// distance on a fine grid. Agrees with the one-sample coverage only if
    /// the distance is a good distance near the edge, which is the property
    /// antialiasing depends on.
    fn supersampled(g: &Geometry, w: i32, h: i32, x: i32, y: i32) -> f64 {
        const N: i32 = 12;
        let mut hit = 0;
        for sy in 0..N {
            for sx in 0..N {
                let px = x as f64 + (sx as f64 + 0.5) / N as f64 - w as f64 / 2.0;
                let py = y as f64 + (sy as f64 + 0.5) / N as f64 - h as f64 / 2.0;
                if g.sdf(px, py) <= 0.0 {
                    hit += 1;
                }
            }
        }
        hit as f64 / (N * N) as f64
    }

    #[test]
    fn coverage_agrees_with_supersampling_for_every_shape() {
        for kind in KINDS {
            for &(w, h) in &[(120, 120), (160, 90), (90, 160)] {
                let g = shape(kind).geometry(w as f64, h as f64);
                for y in 0..h {
                    for x in 0..w {
                        let got = g.coverage(x as f64 + 0.5 - w as f64 / 2.0, y as f64 + 0.5 - h as f64 / 2.0);
                        let want = supersampled(&g, w, h, x, y);
                        assert!((got - want).abs() < 0.13, "{kind:?} {w}x{h} at ({x},{y}): {got} vs {want}");
                    }
                }
            }
        }
    }

    #[test]
    fn centre_is_inside_and_box_corners_are_outside_for_the_non_rect_shapes() {
        for kind in KINDS {
            let g = shape(kind).geometry(200.0, 120.0);
            assert!(g.sdf(0.0, 0.0) < -10.0, "{kind:?} centre must be well inside");
            assert!(g.coverage(0.0, 0.0) == 1.0);
        }
        // Ellipse and squircle cut the bounding box's corners.
        for kind in [ShapeKind::Ellipse, ShapeKind::Squircle] {
            let g = shape(kind).geometry(200.0, 120.0);
            assert_eq!(g.coverage(99.0, 59.0), 0.0, "{kind:?} cuts the corner");
        }
    }

    #[test]
    fn nothing_leaks_outside_the_box() {
        for kind in KINDS {
            let (w, h) = (130, 80);
            let m = shape(kind).mask(w, h);
            // The outermost ring of pixels may be partially covered but
            // never past the box -- and the mask has exactly w*h entries.
            assert_eq!(m.len(), (w * h) as usize);
            let g = shape(kind).geometry(w as f64, h as f64);
            assert_eq!(g.coverage(w as f64 / 2.0 + 2.0, 0.0), 0.0, "{kind:?} right of the box");
            assert_eq!(g.coverage(-(w as f64) / 2.0 - 2.0, 0.0), 0.0, "{kind:?} left of the box");
            assert_eq!(g.coverage(0.0, h as f64 / 2.0 + 2.0), 0.0, "{kind:?} below the box");
        }
    }

    #[test]
    fn the_core_box_is_really_inside_by_the_margin() {
        let g = Shape { kind: ShapeKind::Rounded, radius: 12.0, skew_deg: 0.0 }.geometry(100.0, 60.0);
        let (cx, cy) = g.core(2.0).unwrap();
        assert!((cx - (50.0 - 12.0 - 2.0)).abs() < 1e-9 && (cy - (30.0 - 12.0 - 2.0)).abs() < 1e-9);
        // Everywhere in the box -- corners included -- is inside by at least the margin.
        for (x, y) in [(cx, cy), (-cx, cy), (cx, -cy), (-cx, -cy), (0.0, 0.0), (cx, 0.0)] {
            assert!(g.sdf(x, y) <= -2.0 + 1e-9, "({x}, {y}): {}", g.sdf(x, y));
        }
        assert!(g.core(40.0).is_none(), "a margin bigger than the shape leaves no core");
        for kind in [ShapeKind::Ellipse, ShapeKind::Squircle, ShapeKind::Parallelogram] {
            assert!(shape(kind).geometry(100.0, 60.0).core(1.0).is_none(), "{kind:?}");
        }
    }

    #[test]
    fn rounded_matches_the_closed_form() {
        let g = Shape { kind: ShapeKind::Rounded, radius: 12.0, skew_deg: 0.0 }.geometry(100.0, 60.0);
        assert!((g.sdf(0.0, 0.0) - -30.0).abs() < 1e-9, "centre is half the short side from the edge");
        assert!(g.sdf(50.0, 0.0).abs() < 1e-9, "on the right edge");
        // The corner arc: 12px radius centred at (38, 18).
        let on_arc = (38.0 + 12.0 * 0.5f64.sqrt(), 18.0 + 12.0 * 0.5f64.sqrt());
        assert!(g.sdf(on_arc.0, on_arc.1).abs() < 1e-9);
    }

    #[test]
    fn ellipse_edge_is_where_it_should_be() {
        let g = shape(ShapeKind::Ellipse).geometry(200.0, 100.0);
        assert!(g.sdf(100.0, 0.0).abs() < 1e-6, "right extreme");
        assert!(g.sdf(0.0, 50.0).abs() < 1e-6, "bottom extreme");
        assert!(g.sdf(60.0, 0.0) < -30.0);
        assert!(g.sdf(110.0, 0.0) > 5.0);
    }

    #[test]
    fn parallelogram_leans_the_requested_way() {
        let lean_right = Shape { kind: ShapeKind::Parallelogram, radius: 0.0, skew_deg: 20.0 }.geometry(200.0, 100.0);
        let lean_left = Shape { kind: ShapeKind::Parallelogram, radius: 0.0, skew_deg: -20.0 }.geometry(200.0, 100.0);
        // Like "/": the top-left box corner is cut away, the top-right is kept.
        assert_eq!(lean_right.coverage(-98.0, -48.0), 0.0);
        assert!(lean_right.coverage(98.0, -48.0) > 0.99);
        assert_eq!(lean_left.coverage(98.0, -48.0), 0.0);
        assert!(lean_left.coverage(-98.0, -48.0) > 0.99);
        // And mirrored shapes are mirror images.
        for &(x, y) in &[(10.0, 20.0), (-70.0, 30.0), (95.0, -45.0)] {
            assert!((lean_right.sdf(x, y) - lean_left.sdf(-x, y)).abs() < 1e-9);
        }
    }

    #[test]
    fn zero_skew_parallelogram_is_a_plain_rectangle() {
        let g = Shape { kind: ShapeKind::Parallelogram, radius: 0.0, skew_deg: 0.0 }.geometry(100.0, 60.0);
        assert!(g.sdf(49.9, 29.9) < 0.0);
        assert!(g.sdf(0.0, 30.0).abs() < 1e-9);
    }

    #[test]
    fn extreme_skew_cannot_invert_the_shape() {
        let g = Shape { kind: ShapeKind::Parallelogram, radius: 0.0, skew_deg: 89.0 }.geometry(100.0, 100.0);
        assert!(g.sdf(0.0, 0.0) < 0.0, "still has an interior");
    }

    #[test]
    fn rounding_pulls_parallelogram_corners_in_and_keeps_the_edges() {
        let sharp = Shape { kind: ShapeKind::Parallelogram, radius: 0.0, skew_deg: 14.0 }.geometry(200.0, 100.0);
        let round = Shape { kind: ShapeKind::Parallelogram, radius: 16.0, skew_deg: 14.0 }.geometry(200.0, 100.0);
        // Next to the bottom-left vertex the rounded shape is further inside...
        assert!(round.sdf(-98.0, 48.0) > sharp.sdf(-98.0, 48.0));
        // ...but the middle of a straight edge, and the centre, are unchanged.
        assert!((round.sdf(0.0, -50.0) - sharp.sdf(0.0, -50.0)).abs() < 1e-6);
        assert!((round.sdf(0.0, 0.0) - sharp.sdf(0.0, 0.0)).abs() < 1e-6);
    }

    #[test]
    fn only_the_parallelogram_leans() {
        for kind in [ShapeKind::Rounded, ShapeKind::Ellipse, ShapeKind::Squircle] {
            assert_eq!(shape(kind).lean_px(300.0, 200.0), 0.0, "{kind:?}");
        }
        let p = Shape { kind: ShapeKind::Parallelogram, radius: 0.0, skew_deg: 12.0 };
        // 200 * tan(12 deg) = 42.5
        assert!((p.lean_px(350.0, 200.0) - 42.51).abs() < 0.01);
        let neg = Shape { skew_deg: -12.0, ..p };
        assert_eq!(neg.lean_px(350.0, 200.0), p.lean_px(350.0, 200.0), "direction doesn't change how far it leans");
        assert_eq!(Shape { skew_deg: 0.0, ..p }.lean_px(350.0, 200.0), 0.0);
        assert!(Shape { skew_deg: 89.0, ..p }.lean_px(100.0, 100.0) <= 80.0, "capped under the width");
    }

    #[test]
    fn lean_matches_the_drawn_geometry() {
        // The slanted edge moves by exactly lean_px across the height.
        let p = Shape { kind: ShapeKind::Parallelogram, radius: 0.0, skew_deg: 15.0 };
        let (w, h) = (300.0, 180.0);
        let lean = p.lean_px(w, h);
        let g = p.geometry(w, h);
        // Walk the right edge: x at the top vs at the bottom.
        let edge_x = |y: f64| {
            let mut x = w / 2.0 + 20.0;
            while g.sdf(x, y) > 0.0 && x > 0.0 { x -= 0.01; }
            x
        };
        let (top, bottom) = (edge_x(-h / 2.0 + 0.001), edge_x(h / 2.0 - 0.001));
        assert!(((top - bottom) - lean).abs() < 0.2, "top {top} bottom {bottom} lean {lean}");
    }

    #[test]
    fn oversized_radius_degrades_instead_of_breaking() {
        for kind in KINDS {
            let g = Shape { kind, radius: 10_000.0, skew_deg: 30.0 }.geometry(120.0, 80.0);
            assert!(g.sdf(0.0, 0.0) < 0.0, "{kind:?} keeps an interior");
            assert!(g.sdf(0.0, 0.0).is_finite());
        }
    }

    #[test]
    fn mask_edges_are_antialiased() {
        let m = Shape { kind: ShapeKind::Ellipse, radius: 0.0, skew_deg: 0.0 }.mask(100, 100);
        let partial = m.iter().filter(|&&c| c > 8 && c < 247).count();
        assert!(partial > 60, "expected a soft edge, got {partial} partial pixels");
        assert_eq!(m[50 * 100 + 50], 255);
        assert_eq!(m[0], 0);
    }

    #[test]
    fn kinds_parse_by_name() {
        assert_eq!(ShapeKind::parse("Rounded"), Some(ShapeKind::Rounded));
        assert_eq!(ShapeKind::parse("hexagon"), None, "the hexagons are gone");
        assert_eq!(ShapeKind::parse("circle"), Some(ShapeKind::Ellipse));
        assert_eq!(ShapeKind::parse("blob"), None);
    }
}
