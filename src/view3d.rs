//! Perspective views: the carousel (Cover Flow) and the depth stack.
//!
//! Like `layout.rs` and `anim.rs` this is pure arithmetic with no drawing or
//! Wayland in it, so every rule can be unit-tested.
//!
//! Each card is a flat rectangle placed in 3D, turned by an angle, and
//! projected through a pinhole camera onto the screen. A rectangle seen
//! through a pinhole is a *homography* of the unit square, so a card is drawn
//! by mapping each screen pixel back into the card's own coordinates -- see
//! `Homography`. Where a card sits is a function of one number, its offset
//! `d` from the selection in (continuous) cards: 0 is the selected card, 1
//! the next one along, and so on. Because `d` is continuous, scrolling is
//! just `d` changing smoothly and every card glides.
//!
//! Coordinates: x right, y down on screen; the camera looks down -z, so a
//! larger z is nearer the viewer. Poses are relative to the middle of the
//! stage, which the caller positions.

/// A card is `(x, y)` screen corners in the order top-left, top-right,
/// bottom-right, bottom-left.
pub type Quad = [(f64, f64); 4];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewKind {
    /// The ordinary flat grid/strip.
    Flat,
    /// A row of cards: the selected one upright in the middle, the rest
    /// turned inward and receding to either side.
    Carousel,
    /// A deck seen from the front and slightly above: the selected card in
    /// front, the following ones stacked behind it, receding upward.
    Stack,
}

impl ViewKind {
    pub fn parse(s: &str) -> Option<ViewKind> {
        match s.trim().trim_matches('"').to_ascii_lowercase().replace('-', "_").as_str() {
            "flat" | "grid" | "strip" | "none" => Some(ViewKind::Flat),
            "carousel" | "coverflow" | "cover_flow" => Some(ViewKind::Carousel),
            "stack" | "depth" | "deck" => Some(ViewKind::Stack),
            _ => None,
        }
    }
}

/// Everything that shapes a view, already resolved for the chosen kind.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewParams {
    pub kind: ViewKind,
    /// Cards shown at once, including the selected one.
    pub visible: usize,
    /// Brightness of the cards that aren't selected, 0 (black) to 1.
    pub shade: f64,
    /// Carousel: how far side cards are turned. Stack: how far every card
    /// is tilted back. Degrees.
    pub angle_deg: f64,
    /// Distance from the selected card to the next one, as a fraction of the
    /// card's width (carousel) or height (stack).
    pub gap: f64,
    /// Distance between each further card, same units.
    pub step: f64,
    /// Camera distance as a multiple of the card's larger side. Smaller is
    /// stronger perspective.
    pub depth: f64,
}

/// Where one card is, and how it should be painted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    /// Projected corners, relative to the stage origin.
    pub quad: Quad,
    /// Multiplier on the card's colour (1 = as is).
    pub shade: f64,
    /// Overall opacity; cards fade out at the edges of what is shown.
    pub alpha: f64,
    /// How much of the selection frame the card carries: 1 on the selected
    /// card, fading to 0 as it moves away.
    pub ring: f64,
}

// How far back, as a fraction of the card's size, carousel cards are pushed.
const CAROUSEL_PUSH_FIRST: f64 = 0.85;
const CAROUSEL_PUSH_STEP: f64 = 0.15;
// How far each card in the stack sits behind the one in front of it.
const STACK_PUSH_STEP: f64 = 0.30;

fn smooth01(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A value that runs from 0 at `a = 0` to `v1` at `a = 1`, easing out of rest
/// and then continuing in a straight line with slope `slope` -- so the first
/// card moves off smoothly, the rest are evenly spaced, and there is no kink
/// where the two meet (the slope is continuous). Hermite cubic with end
/// slopes 0 and `slope`.
fn ramp(a: f64, v1: f64, slope: f64) -> f64 {
    if a <= 0.0 {
        0.0
    } else if a >= 1.0 {
        v1 + slope * (a - 1.0)
    } else {
        let (t2, t3) = (a * a, a * a * a);
        (-2.0 * t3 + 3.0 * t2) * v1 + (t3 - t2) * slope
    }
}

/// `x` wrapped into `(-n/2, n/2]`: the signed shortest way round a loop of
/// `n` items.
pub fn circ(x: f64, n: usize) -> f64 {
    let n = n as f64;
    x - n * (x / n).round()
}

/// Cards on either side of the selected one in a carousel.
fn side(p: &ViewParams) -> usize {
    p.visible.saturating_sub(1) / 2
}

impl ViewParams {
    /// The pose of a card `d` cards from the selection, for a card whose
    /// flat size is `cw` x `ch`.
    pub fn pose(&self, cw: f64, ch: f64, d: f64) -> Pose {
        match self.kind {
            ViewKind::Carousel => self.carousel_pose(cw, ch, d),
            ViewKind::Stack => self.stack_pose(cw, ch, d),
            ViewKind::Flat => {
                let (hw, hh) = (cw / 2.0, ch / 2.0);
                Pose { quad: [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)], shade: 1.0, alpha: 1.0, ring: 1.0 }
            }
        }
    }

    fn carousel_pose(&self, cw: f64, ch: f64, d: f64) -> Pose {
        let a = d.abs();
        let s = if d < 0.0 { -1.0 } else { 1.0 };
        let turn = smooth01(a.min(1.0));
        let x_c = s * ramp(a, self.gap * cw, self.step * cw);
        let z_c = -ramp(a, CAROUSEL_PUSH_FIRST * cw, CAROUSEL_PUSH_STEP * cw);
        // Side cards face the middle: the edge nearer the selection is the
        // one that turns away from the viewer.
        let theta = -s * self.angle_deg.to_radians() * turn;
        let (sin, cos) = theta.sin_cos();
        let big = cw.max(ch);
        let cam = (self.depth * big).max(big * 1.2);

        let (hw, hh) = (cw / 2.0, ch / 2.0);
        let corners = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)];
        let quad = corners.map(|(lx, ly)| {
            let x = x_c + lx * cos;
            let z = z_c - lx * sin;
            let f = cam / (cam - z);
            (x * f, ly * f)
        });

        let reach = side(self) as f64;
        Pose {
            quad,
            shade: 1.0 - (1.0 - self.shade) * turn,
            alpha: (reach + 1.0 - a).clamp(0.0, 1.0),
            ring: (1.0 - a * 1.4).clamp(0.0, 1.0),
        }
    }

    fn stack_pose(&self, cw: f64, ch: f64, d: f64) -> Pose {
        // Cards behind the selected one (d > 0) rise and recede; the ones
        // already passed (d < 0) come forward and drop away as they fade.
        let lift = if d >= 0.0 { ramp(d, self.gap * ch, self.step * ch) } else { self.step * ch * d };
        let y_c = -lift;
        let z_c = -STACK_PUSH_STEP * ch * d;
        let (sin, cos) = self.angle_deg.to_radians().sin_cos();
        let big = cw.max(ch);
        let cam = (self.depth * big).max(big * 1.2);

        let (hw, hh) = (cw / 2.0, ch / 2.0);
        let corners = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)];
        let quad = corners.map(|(lx, ly)| {
            // Tilted back about the horizontal axis: the top edge (ly < 0)
            // is the far one.
            let y = y_c + ly * cos;
            let z = z_c + ly * sin;
            let f = cam / (cam - z);
            (lx * f, y * f)
        });

        let shown = self.visible.max(1) as f64;
        let depth_t = if d > 0.0 { (d / (shown - 1.0).max(1.0)).min(1.0) } else { 0.0 };
        let alpha = if d >= 0.0 { (shown - d).clamp(0.0, 1.0) } else { (1.0 + d / 0.7).clamp(0.0, 1.0) };
        Pose { quad, shade: 1.0 - (1.0 - self.shade) * depth_t, alpha, ring: (1.0 - d.abs() * 1.4).clamp(0.0, 1.0) }
    }

    /// Bounding box `(min_x, min_y, max_x, max_y)` of every card the view can
    /// show at rest -- what the stage has to be big enough to hold.
    pub fn extent(&self, cw: f64, ch: f64) -> (f64, f64, f64, f64) {
        let ds: Vec<f64> = match self.kind {
            ViewKind::Flat => vec![0.0],
            ViewKind::Carousel => {
                let n = side(self) as i32;
                (-n..=n).map(|k| k as f64).collect()
            }
            ViewKind::Stack => (0..self.visible.max(1)).map(|k| k as f64).collect(),
        };
        let mut b = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for d in ds {
            for (x, y) in self.pose(cw, ch, d).quad {
                b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
            }
        }
        b
    }

    /// The cards to draw for a selection at (unwrapped, continuous) position
    /// `pos` in a list of `n`, as `(index, d)` and ordered far to near so
    /// painting them in order stacks them correctly. The list is a loop, so
    /// the last entries sit beside the first ones.
    pub fn visible_cards(&self, n: usize, pos: f64) -> Vec<(usize, f64)> {
        if n == 0 || self.kind == ViewKind::Flat {
            return Vec::new();
        }
        let (lo, hi) = match self.kind {
            ViewKind::Carousel => {
                let r = side(self) as f64 + 1.0;
                (-r, r)
            }
            _ => (-1.0, self.visible.max(1) as f64),
        };
        let base = pos.round() as i64;
        let reach = (hi - lo) as i64 + 2;
        let mut found: Vec<(usize, f64)> = Vec::new();
        for k in -reach..=reach {
            let raw = base + k;
            let d = raw as f64 - pos;
            if d < lo || d > hi {
                continue;
            }
            let idx = raw.rem_euclid(n as i64) as usize;
            // A short list can place the same entry at two offsets; keep the
            // one nearer the selection.
            match found.iter_mut().find(|(i, _)| *i == idx) {
                Some(slot) if d.abs() < slot.1.abs() => slot.1 = d,
                Some(_) => {}
                None => found.push((idx, d)),
            }
        }
        let far_first = |&(_, d): &(usize, f64)| if self.kind == ViewKind::Stack { d } else { d.abs() };
        found.sort_by(|a, b| far_first(b).total_cmp(&far_first(a)));
        found
    }
}

/// The map between a card's own coordinates and the screen. `(u, v)` runs
/// over the unit square, with `(0, 0)` at the card's top-left corner.
#[derive(Debug, Clone, Copy)]
pub struct Homography {
    fwd: [f64; 9],
    inv: [f64; 9],
}

impl Homography {
    /// The projective map taking the unit square's corners to `q` (top-left,
    /// top-right, bottom-right, bottom-left). `None` for a degenerate quad.
    pub fn from_quad(q: Quad) -> Option<Homography> {
        let (p0, p1, p2, p3) = (q[0], q[1], q[2], q[3]);
        let sx = p0.0 - p1.0 + p2.0 - p3.0;
        let sy = p0.1 - p1.1 + p2.1 - p3.1;
        let (a, b, d, e, g, h);
        if sx.abs() < 1e-12 && sy.abs() < 1e-12 {
            // A parallelogram: affine, no perspective.
            a = p1.0 - p0.0;
            b = p3.0 - p0.0;
            d = p1.1 - p0.1;
            e = p3.1 - p0.1;
            g = 0.0;
            h = 0.0;
        } else {
            let (dx1, dx2) = (p1.0 - p2.0, p3.0 - p2.0);
            let (dy1, dy2) = (p1.1 - p2.1, p3.1 - p2.1);
            let den = dx1 * dy2 - dx2 * dy1;
            if den.abs() < 1e-12 {
                return None;
            }
            g = (sx * dy2 - dx2 * sy) / den;
            h = (dx1 * sy - sx * dy1) / den;
            a = p1.0 - p0.0 + g * p1.0;
            b = p3.0 - p0.0 + h * p3.0;
            d = p1.1 - p0.1 + g * p1.1;
            e = p3.1 - p0.1 + h * p3.1;
        }
        let fwd = [a, b, p0.0, d, e, p0.1, g, h, 1.0];
        Some(Homography { fwd, inv: invert3(&fwd)? })
    }

    /// Where card coordinate `(u, v)` lands on screen.
    #[allow(dead_code)] // the picker only maps back; the tests and callers needing corners map forward
    pub fn to_screen(self, u: f64, v: f64) -> (f64, f64) {
        let m = &self.fwd;
        let w = m[6] * u + m[7] * v + m[8];
        ((m[0] * u + m[1] * v + m[2]) / w, (m[3] * u + m[4] * v + m[5]) / w)
    }

    /// The card coordinate under screen point `(x, y)`; `None` if the point
    /// maps behind the camera. It is *not* limited to the unit square, so a
    /// caller can ask about a frame around the card.
    pub fn to_card(self, x: f64, y: f64) -> Option<(f64, f64)> {
        let m = &self.inv;
        let w = m[6] * x + m[7] * y + m[8];
        if w.abs() < 1e-12 {
            return None;
        }
        Some(((m[0] * x + m[1] * y + m[2]) / w, (m[3] * x + m[4] * y + m[5]) / w))
    }

    /// The row-major inverse matrix, for a caller that wants to step across
    /// a scanline without recomputing it per pixel.
    pub fn inverse(&self) -> [f64; 9] {
        self.inv
    }
}

fn invert3(m: &[f64; 9]) -> Option<[f64; 9]> {
    let [a, b, c, d, e, f, g, h, i] = *m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if det.abs() < 1e-14 {
        return None;
    }
    let r = 1.0 / det;
    Some([
        (e * i - f * h) * r,
        (c * h - b * i) * r,
        (b * f - c * e) * r,
        (f * g - d * i) * r,
        (a * i - c * g) * r,
        (c * d - a * f) * r,
        (d * h - e * g) * r,
        (b * g - a * h) * r,
        (a * e - b * d) * r,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn carousel() -> ViewParams {
        ViewParams { kind: ViewKind::Carousel, visible: 7, shade: 0.55, angle_deg: 55.0, gap: 0.62, step: 0.22, depth: 2.5 }
    }

    fn stack() -> ViewParams {
        ViewParams { kind: ViewKind::Stack, visible: 6, shade: 0.55, angle_deg: 38.0, gap: 0.16, step: 0.11, depth: 3.0 }
    }

    const CW: f64 = 300.0;
    const CH: f64 = 200.0;

    fn width(q: &Quad) -> f64 {
        let top = (q[1].0 - q[0].0).abs();
        let bottom = (q[2].0 - q[3].0).abs();
        top.max(bottom)
    }

    fn left_edge_height(q: &Quad) -> f64 {
        (q[3].1 - q[0].1).abs()
    }

    fn right_edge_height(q: &Quad) -> f64 {
        (q[2].1 - q[1].1).abs()
    }

    fn centre_x(q: &Quad) -> f64 {
        q.iter().map(|p| p.0).sum::<f64>() / 4.0
    }

    // ---- homography ----

    #[test]
    fn the_unit_square_maps_onto_the_quad_and_back() {
        let quad: Quad = [(10.0, 20.0), (210.0, 40.0), (190.0, 160.0), (30.0, 150.0)];
        let h = Homography::from_quad(quad).unwrap();
        for (i, (u, v)) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].into_iter().enumerate() {
            let (x, y) = h.to_screen(u, v);
            assert!((x - quad[i].0).abs() < 1e-9 && (y - quad[i].1).abs() < 1e-9, "corner {i}: ({x}, {y})");
            let (bu, bv) = h.to_card(quad[i].0, quad[i].1).unwrap();
            assert!((bu - u).abs() < 1e-9 && (bv - v).abs() < 1e-9, "corner {i} back: ({bu}, {bv})");
        }
    }

    #[test]
    fn mapping_forward_then_back_is_the_identity_inside_the_card() {
        let quad: Quad = [(0.0, 0.0), (300.0, 30.0), (280.0, 220.0), (20.0, 190.0)];
        let h = Homography::from_quad(quad).unwrap();
        for i in 0..=10 {
            for j in 0..=10 {
                let (u, v) = (i as f64 / 10.0, j as f64 / 10.0);
                let (x, y) = h.to_screen(u, v);
                let (bu, bv) = h.to_card(x, y).unwrap();
                assert!((bu - u).abs() < 1e-9 && (bv - v).abs() < 1e-9, "({u}, {v}) -> ({x}, {y}) -> ({bu}, {bv})");
            }
        }
    }

    #[test]
    fn an_axis_aligned_rectangle_is_a_plain_scale_and_shift() {
        let q: Quad = [(50.0, 60.0), (150.0, 60.0), (150.0, 110.0), (50.0, 110.0)];
        let h = Homography::from_quad(q).unwrap();
        let (u, v) = h.to_card(100.0, 85.0).unwrap();
        assert!((u - 0.5).abs() < 1e-12 && (v - 0.5).abs() < 1e-12);
        assert_eq!(h.inverse()[6], 0.0, "no perspective terms");
        assert_eq!(h.inverse()[7], 0.0);
    }

    #[test]
    fn perspective_is_not_linear_across_the_card() {
        // A trapezoid (top narrower than bottom, so the top is the far edge):
        // the far half of the card takes up less of the screen than the near
        // half, so the card's midline is not halfway between its top and
        // bottom edges but nearer the far one.
        let q: Quad = [(40.0, 0.0), (160.0, 0.0), (200.0, 100.0), (0.0, 100.0)];
        let h = Homography::from_quad(q).unwrap();
        let (_, mid_y) = h.to_screen(0.5, 0.5);
        assert!(mid_y < 50.0 - 1.0, "the far (top) half is compressed, so the middle sits high: {mid_y}");
    }

    #[test]
    fn degenerate_quads_are_rejected() {
        let flat: Quad = [(0.0, 0.0), (10.0, 0.0), (20.0, 0.0), (30.0, 0.0)];
        assert!(Homography::from_quad(flat).is_none());
        let point: Quad = [(5.0, 5.0); 4];
        assert!(Homography::from_quad(point).is_none());
    }

    // ---- carousel ----

    #[test]
    fn the_selected_carousel_card_is_a_plain_upright_rectangle() {
        let p = carousel().pose(CW, CH, 0.0);
        let want: Quad = [(-150.0, -100.0), (150.0, -100.0), (150.0, 100.0), (-150.0, 100.0)];
        for (got, want) in p.quad.iter().zip(want) {
            assert!((got.0 - want.0).abs() < 1e-9 && (got.1 - want.1).abs() < 1e-9, "{got:?} vs {want:?}");
        }
        assert_eq!((p.shade, p.alpha, p.ring), (1.0, 1.0, 1.0));
    }

    #[test]
    fn side_cards_mirror_each_other() {
        let v = carousel();
        for d in [0.3, 1.0, 1.7, 3.0] {
            let (l, r) = (v.pose(CW, CH, -d), v.pose(CW, CH, d));
            // Mirroring x and swapping left/right corners gives the same quad.
            let mirrored: Quad = [(-r.quad[1].0, r.quad[1].1), (-r.quad[0].0, r.quad[0].1), (-r.quad[3].0, r.quad[3].1), (-r.quad[2].0, r.quad[2].1)];
            for (a, b) in l.quad.iter().zip(mirrored) {
                assert!((a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9, "d={d}: {a:?} vs {b:?}");
            }
            assert_eq!((l.shade, l.alpha), (r.shade, r.alpha));
        }
    }

    #[test]
    fn carousel_side_cards_face_the_middle() {
        // Right-hand card: its inner (left) edge is the far one, so it is
        // shorter on screen than the outer (right) edge. Left-hand: reverse.
        let v = carousel();
        let r = v.pose(CW, CH, 1.0).quad;
        assert!(left_edge_height(&r) < right_edge_height(&r), "right card: inner edge must be smaller");
        let l = v.pose(CW, CH, -1.0).quad;
        assert!(right_edge_height(&l) < left_edge_height(&l), "left card: inner edge must be smaller");
    }

    #[test]
    fn side_cards_are_narrower_and_darker_than_the_selected_one() {
        let v = carousel();
        let c = v.pose(CW, CH, 0.0);
        let s = v.pose(CW, CH, 1.0);
        assert!(width(&s.quad) < width(&c.quad) * 0.8);
        assert!(s.quad[0].1.abs() < c.quad[0].1.abs() + 1.0 || left_edge_height(&s.quad) < CH, "no larger than the selected card");
        assert!((s.shade - 0.55).abs() < 1e-9);
        // Beyond the first neighbour the turn is already complete.
        assert!((v.pose(CW, CH, 2.5).shade - 0.55).abs() < 1e-9);
    }

    #[test]
    fn carousel_cards_never_swap_places() {
        // Walking outward, each card's middle moves further from centre.
        let v = carousel();
        let mut prev = 0.0;
        for i in 1..=40 {
            let d = i as f64 * 0.1;
            let x = centre_x(&v.pose(CW, CH, d).quad);
            assert!(x > prev, "d={d}: {x} <= {prev}");
            prev = x;
        }
    }

    #[test]
    fn carousel_poses_change_smoothly_with_no_jumps() {
        // Including through d = 0 and d = 1, where the formulas change.
        let v = carousel();
        for step in 0..=300 {
            let d = -1.5 + step as f64 * 0.01;
            let (a, b) = (v.pose(CW, CH, d), v.pose(CW, CH, d + 0.01));
            for (p, q) in a.quad.iter().zip(b.quad) {
                let jump = ((p.0 - q.0).powi(2) + (p.1 - q.1).powi(2)).sqrt();
                assert!(jump < 12.0, "d={d}: corner jumped {jump}px in 0.01 cards");
            }
            assert!((a.shade - b.shade).abs() < 0.05 && (a.alpha - b.alpha).abs() < 0.05);
        }
    }

    #[test]
    fn carousel_fades_out_beyond_what_is_shown() {
        let v = carousel(); // 7 visible = 3 each side
        assert_eq!(v.pose(CW, CH, 3.0).alpha, 1.0);
        assert!((v.pose(CW, CH, 3.5).alpha - 0.5).abs() < 1e-9);
        assert_eq!(v.pose(CW, CH, 4.0).alpha, 0.0);
        assert_eq!(v.pose(CW, CH, -4.0).alpha, 0.0);
    }

    #[test]
    fn the_selection_frame_stays_with_the_selected_card() {
        let v = carousel();
        assert_eq!(v.pose(CW, CH, 0.0).ring, 1.0);
        assert_eq!(v.pose(CW, CH, 1.0).ring, 0.0);
        let half = v.pose(CW, CH, 0.3).ring;
        assert!(half > 0.0 && half < 1.0, "fading between: {half}");
    }

    // ---- stack ----

    #[test]
    fn stack_cards_tilt_back_so_the_top_edge_is_narrower() {
        let v = stack();
        for d in [0.0, 1.0, 3.0] {
            let q = v.pose(CW, CH, d).quad;
            let top = (q[1].0 - q[0].0).abs();
            let bottom = (q[2].0 - q[3].0).abs();
            assert!(top < bottom, "d={d}: top {top} should be narrower than bottom {bottom}");
        }
    }

    #[test]
    fn stack_cards_recede_upward_and_shrink() {
        let v = stack();
        let mut prev_top = f64::MAX;
        let mut prev_w = f64::MAX;
        for d in 0..5 {
            let q = v.pose(CW, CH, d as f64).quad;
            assert!(q[0].1 < prev_top, "card {d} should sit higher than the one in front");
            assert!(width(&q) < prev_w, "card {d} should be narrower than the one in front");
            prev_top = q[0].1;
            prev_w = width(&q);
        }
    }

    #[test]
    fn stack_shows_a_strip_of_each_card_behind_the_front_one() {
        let v = stack();
        let front = v.pose(CW, CH, 0.0).quad;
        let behind = v.pose(CW, CH, 1.0).quad;
        // The card behind peeks out above the front one's top edge.
        assert!(behind[0].1 < front[0].1 - 4.0, "visible strip of {}px", front[0].1 - behind[0].1);
    }

    #[test]
    fn stack_cards_already_passed_drop_forward_and_fade_away() {
        let v = stack();
        let front = v.pose(CW, CH, 0.0);
        let leaving = v.pose(CW, CH, -0.5);
        assert!(leaving.quad[0].1 > front.quad[0].1, "it moves down the screen");
        assert!(width(&leaving.quad) > width(&front.quad), "and toward the viewer, so it grows");
        assert!(leaving.alpha < 1.0 && leaving.alpha > 0.0);
        assert_eq!(v.pose(CW, CH, -1.0).alpha, 0.0);
        assert_eq!(v.pose(CW, CH, 0.0).alpha, 1.0);
    }

    #[test]
    fn stack_fades_its_last_card_out_and_darkens_with_depth() {
        let v = stack(); // 6 visible
        assert_eq!(v.pose(CW, CH, 5.0).alpha, 1.0);
        assert_eq!(v.pose(CW, CH, 6.0).alpha, 0.0);
        assert_eq!(v.pose(CW, CH, 0.0).shade, 1.0);
        assert!(v.pose(CW, CH, 1.0).shade > v.pose(CW, CH, 4.0).shade);
        assert!((v.pose(CW, CH, 5.0).shade - 0.55).abs() < 1e-9);
    }

    #[test]
    fn stack_poses_change_smoothly_with_no_jumps() {
        let v = stack();
        for step in 0..=400 {
            let d = -1.0 + step as f64 * 0.015;
            let (a, b) = (v.pose(CW, CH, d), v.pose(CW, CH, d + 0.015));
            for (p, q) in a.quad.iter().zip(b.quad) {
                let jump = ((p.0 - q.0).powi(2) + (p.1 - q.1).powi(2)).sqrt();
                assert!(jump < 12.0, "d={d}: corner jumped {jump}px");
            }
        }
    }

    // ---- extents ----

    #[test]
    fn the_extent_holds_every_card_at_rest() {
        for v in [carousel(), stack()] {
            let (x0, y0, x1, y1) = v.extent(CW, CH);
            let ds: Vec<f64> = if v.kind == ViewKind::Carousel { (-3..=3).map(f64::from).collect() } else { (0..6).map(f64::from).collect() };
            for d in ds {
                for (x, y) in v.pose(CW, CH, d).quad {
                    assert!(x >= x0 - 1e-9 && x <= x1 + 1e-9 && y >= y0 - 1e-9 && y <= y1 + 1e-9, "{:?} d={d}", v.kind);
                }
            }
        }
    }

    #[test]
    fn the_carousel_extent_is_symmetric_and_wider_than_one_card() {
        let (x0, y0, x1, y1) = carousel().extent(CW, CH);
        assert!((x0 + x1).abs() < 1e-6, "centred horizontally");
        assert!(x1 - x0 > CW * 2.0);
        assert!(y0 < 0.0 && y1 > 0.0);
    }

    #[test]
    fn the_stack_extent_is_taller_than_one_card_and_grows_with_more_cards() {
        let few = ViewParams { visible: 3, ..stack() };
        let many = ViewParams { visible: 8, ..stack() };
        let h = |v: &ViewParams| {
            let e = v.extent(CW, CH);
            e.3 - e.1
        };
        assert!(h(&few) > CH * 0.9);
        assert!(h(&many) > h(&few));
    }

    // ---- which cards are shown ----

    #[test]
    fn the_carousel_shows_the_selection_and_its_neighbours_far_to_near() {
        let cards = carousel().visible_cards(100, 50.0);
        let idx: Vec<usize> = cards.iter().map(|c| c.0).collect();
        assert!(idx.contains(&50));
        assert_eq!(cards.last().unwrap(), &(50, 0.0), "the selected card is painted last, on top");
        for (i, d) in &cards {
            assert_eq!(*i as f64 - 50.0, *d);
            assert!(d.abs() <= 4.0);
        }
        // Far to near: |d| never increases along the list.
        assert!(cards.windows(2).all(|w| w[0].1.abs() >= w[1].1.abs()));
    }

    #[test]
    fn the_list_is_a_loop_so_the_ends_sit_side_by_side() {
        let n = 20;
        let at_start = carousel().visible_cards(n, 0.0);
        assert!(at_start.contains(&(19, -1.0)), "the last entry is just left of the first");
        assert!(at_start.contains(&(17, -3.0)));
        let at_end = carousel().visible_cards(n, 19.0);
        assert!(at_end.contains(&(0, 1.0)), "and the first is just right of the last");
    }

    #[test]
    fn a_selection_between_two_cards_shows_both_with_fractional_offsets() {
        let cards = carousel().visible_cards(50, 10.25);
        let d10 = cards.iter().find(|c| c.0 == 10).unwrap().1;
        let d11 = cards.iter().find(|c| c.0 == 11).unwrap().1;
        assert!((d10 + 0.25).abs() < 1e-9 && (d11 - 0.75).abs() < 1e-9);
    }

    #[test]
    fn short_lists_never_repeat_an_entry() {
        for n in 1..=8 {
            let cards = carousel().visible_cards(n, 0.0);
            let mut idx: Vec<usize> = cards.iter().map(|c| c.0).collect();
            idx.sort();
            idx.dedup();
            assert_eq!(idx.len(), cards.len(), "n={n}: {cards:?}");
            assert!(cards.len() <= n);
            assert!(cards.iter().any(|&(i, d)| i == 0 && d == 0.0), "n={n}");
        }
        assert!(carousel().visible_cards(0, 0.0).is_empty());
    }

    #[test]
    fn the_stack_shows_following_cards_behind_and_one_leaving() {
        let cards = stack().visible_cards(100, 10.0);
        let idx: Vec<usize> = cards.iter().map(|c| c.0).collect();
        assert!(idx.contains(&10) && idx.contains(&15), "front plus five behind: {idx:?}");
        assert!(!idx.contains(&20));
        // Farthest first, selected card on top, the one just passed nearer still.
        assert!(cards.windows(2).all(|w| w[0].1 >= w[1].1));
        assert_eq!(cards.first().unwrap().1.round(), 6.0);
        assert_eq!(cards.last().unwrap().1, -1.0_f64.max(cards.last().unwrap().1));
        // Mid-transition the card leaving is partway to gone.
        let mid = stack().visible_cards(100, 10.4);
        assert!(mid.iter().any(|&(i, d)| i == 10 && d < 0.0));
    }

    #[test]
    fn flat_views_have_nothing_to_paint() {
        let flat = ViewParams { kind: ViewKind::Flat, ..carousel() };
        assert!(flat.visible_cards(10, 3.0).is_empty());
    }

    #[test]
    fn circ_takes_the_short_way_round() {
        assert_eq!(circ(3.0, 10), 3.0);
        assert_eq!(circ(7.0, 10), -3.0);
        assert_eq!(circ(-7.0, 10), 3.0);
        assert_eq!(circ(10.0, 10), 0.0);
        assert!((circ(9.5, 10) - -0.5).abs() < 1e-12);
    }

    #[test]
    fn view_names_parse() {
        assert_eq!(ViewKind::parse("Carousel"), Some(ViewKind::Carousel));
        assert_eq!(ViewKind::parse("cover-flow"), Some(ViewKind::Carousel));
        assert_eq!(ViewKind::parse("stack"), Some(ViewKind::Stack));
        assert_eq!(ViewKind::parse("depth"), Some(ViewKind::Stack));
        assert_eq!(ViewKind::parse("flat"), Some(ViewKind::Flat));
        assert_eq!(ViewKind::parse("wheel"), None);
    }
}
