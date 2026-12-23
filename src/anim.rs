//! Motion primitives: easing curves, smoothed values, and the arithmetic
//! behind the open/close animation and the per-thumbnail stagger.
//!
//! Like `layout.rs` this is pure math with no Wayland or drawing in it, so the
//! timing rules can be unit-tested without a compositor.

/// Close enough to the target to call a position-like value "arrived".
const EASE_SETTLE_EPS: f64 = 0.05;

/// Standard CSS-style cubic-bezier easing: control points (x1,y1) and
/// (x2,y2), endpoints implicitly fixed at (0,0) and (1,1). `t` is time
/// progress 0..1; returns eased progress, which may leave 0..1 when a control
/// point's y does (the "back" curves overshoot on purpose). Solved with a few
/// Newton iterations on the x(u)=t curve, the same approach browsers use.
pub fn cubic_bezier(t: f64, x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    let component = |u: f64, p1: f64, p2: f64| {
        let mu = 1.0 - u;
        3.0 * mu * mu * u * p1 + 3.0 * mu * u * u * p2 + u * u * u
    };
    let derivative = |u: f64, p1: f64, p2: f64| {
        let mu = 1.0 - u;
        3.0 * mu * mu * p1 + 6.0 * mu * u * (p2 - p1) + 3.0 * u * u * (1.0 - p2)
    };
    let mut u = t;
    for _ in 0..8 {
        let x = component(u, x1, x2) - t;
        let dx = derivative(u, x1, x2);
        if dx.abs() < 1e-6 {
            break;
        }
        u = (u - x / dx).clamp(0.0, 1.0);
    }
    component(u, y1, y2)
}

pub type Curve = (f64, f64, f64, f64);

pub fn ease(curve: Curve, t: f64) -> f64 {
    cubic_bezier(t, curve.0, curve.1, curve.2, curve.3)
}

/// Named easing curves, so nobody has to remember bezier numbers for the
/// common cases. Names are case-insensitive and `-`/`_` are interchangeable.
pub fn curve_preset(name: &str) -> Option<Curve> {
    let n = name.trim().trim_matches('"').to_ascii_lowercase().replace('-', "_");
    Some(match n.as_str() {
        "linear" => (0.0, 0.0, 1.0, 1.0),
        "ease" => (0.25, 0.1, 0.25, 1.0),
        "ease_in" => (0.42, 0.0, 1.0, 1.0),
        "ease_out" => (0.0, 0.0, 0.58, 1.0),
        "ease_in_out" => (0.42, 0.0, 0.58, 1.0),
        "ease_out_cubic" => (0.215, 0.61, 0.355, 1.0),
        "ease_in_cubic" => (0.55, 0.055, 0.675, 0.19),
        "ease_out_quint" => (0.23, 1.0, 0.32, 1.0),
        "ease_out_expo" => (0.16, 1.0, 0.3, 1.0),
        // The "back" family overshoots its target and settles, which reads
        // as springy. Only the per-thumbnail stagger lets that show: the
        // group as a whole is clamped so it never leaves its surface.
        "ease_out_back" => (0.34, 1.56, 0.64, 1.0),
        "ease_in_back" => (0.36, 0.0, 0.66, -0.56),
        "ease_in_out_back" => (0.68, -0.6, 0.32, 1.6),
        _ => return None,
    })
}

/// A value that chases a target every frame via exponential smoothing
/// instead of snapping to it -- the same primitive drives scroll position,
/// the sliding highlight ring, and each thumbnail's selection level.
pub struct Eased {
    pub value: f64,
    pub target: f64,
}

impl Eased {
    pub fn new(v: f64) -> Self {
        Eased { value: v, target: v }
    }

    pub fn set_target(&mut self, t: f64) {
        self.target = t;
    }

    /// Advances toward the target; returns `false` once it's close enough
    /// to consider settled (so callers can stop scheduling frames).
    pub fn advance(&mut self, dt: f64, rate: f64) -> bool {
        self.advance_eps(dt, rate, EASE_SETTLE_EPS)
    }

    /// Same, with an explicit settle threshold -- the default is in pixels,
    /// which is far too coarse for a 0..1 level.
    pub fn advance_eps(&mut self, dt: f64, rate: f64, eps: f64) -> bool {
        let diff = self.target - self.value;
        if diff.abs() < eps {
            self.value = self.target;
            return false;
        }
        self.value += diff * (1.0 - (-rate * dt).exp());
        true
    }
}

/// How the picker enters and leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// Slide in from the anchored edge for top/bottom/left/right, pop for
    /// the centered grid -- the original behaviour.
    Auto,
    /// Slide from the anchored screen edge. The centered grid has no edge,
    /// so it pops instead.
    Slide,
    /// Slide from the edge while fading in.
    SlideFade,
    /// Scale up from `open_close_scale_from` while fading in.
    Pop,
    /// Fade only.
    Fade,
    /// No animation at all.
    None,
}

impl Style {
    pub fn parse(s: &str) -> Option<Style> {
        match s.trim().trim_matches('"').to_ascii_lowercase().replace('-', "_").as_str() {
            "auto" => Some(Style::Auto),
            "slide" => Some(Style::Slide),
            "slide_fade" | "slide+fade" => Some(Style::SlideFade),
            "pop" | "scale" => Some(Style::Pop),
            "fade" => Some(Style::Fade),
            "none" | "off" => Some(Style::None),
            _ => None,
        }
    }

    /// Resolve `Auto` and the no-edge fallbacks for a given placement.
    pub fn resolve(self, has_edge: bool) -> Style {
        match (self, has_edge) {
            (Style::Auto, true) => Style::Slide,
            (Style::Auto, false) => Style::Pop,
            (Style::Slide | Style::SlideFade, false) => Style::Pop,
            (s, _) => s,
        }
    }
}

/// What the group (panel + pill) looks like at one instant of opening or
/// closing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroupTransform {
    /// 0.0 fully shown .. 1.0 fully off-screen along the slide axis.
    pub hidden: f64,
    /// Uniform scale about the group's centre.
    pub scale: f64,
    /// 0.0 transparent .. 1.0 opaque.
    pub alpha: f64,
}

impl GroupTransform {
    pub const REST: GroupTransform = GroupTransform { hidden: 0.0, scale: 1.0, alpha: 1.0 };
}

/// `progress` is 0.0 (hidden) .. 1.0 (shown), already run through the easing
/// curve; values outside that range (an overshooting curve) are clamped,
/// because the group can't leave its surface.
pub fn group_transform(style: Style, has_edge: bool, progress: f64, scale_from: f64) -> GroupTransform {
    let p = progress.clamp(0.0, 1.0);
    match style.resolve(has_edge) {
        Style::Slide => GroupTransform { hidden: 1.0 - p, ..GroupTransform::REST },
        Style::SlideFade => GroupTransform { hidden: 1.0 - p, scale: 1.0, alpha: p },
        Style::Pop => GroupTransform { hidden: 0.0, scale: scale_from + (1.0 - scale_from) * p, alpha: p },
        Style::Fade => GroupTransform { alpha: p, ..GroupTransform::REST },
        Style::None | Style::Auto => GroupTransform::REST,
    }
}

/// Timeline of the per-thumbnail cascade while opening.
#[derive(Debug, Clone, Copy)]
pub struct Stagger {
    /// Delay between consecutive thumbnails. 0 turns the cascade off.
    pub delay_ms: f64,
    /// How long each thumbnail takes to settle.
    pub duration_ms: f64,
}

impl Stagger {
    pub fn enabled(&self) -> bool {
        self.delay_ms > 0.0 && self.duration_ms > 0.0
    }

    /// 0..1 progress of thumbnail number `rank`, `elapsed_ms` into opening.
    pub fn progress(&self, elapsed_ms: f64, rank: usize) -> f64 {
        if !self.enabled() {
            return 1.0;
        }
        ((elapsed_ms - rank as f64 * self.delay_ms) / self.duration_ms).clamp(0.0, 1.0)
    }

    /// When the last of `count` thumbnails finishes.
    pub fn total_ms(&self, count: usize) -> f64 {
        if !self.enabled() || count == 0 {
            return 0.0;
        }
        (count - 1) as f64 * self.delay_ms + self.duration_ms
    }
}

/// Is a blinking cursor lit `elapsed_ms` after the last keypress? It starts
/// lit (so it's solid while you type) and then alternates every
/// `half_period_ms`.
pub fn blink_lit(elapsed_ms: u128, half_period_ms: u64) -> bool {
    let half = half_period_ms.max(1) as u128;
    (elapsed_ms / half) & 1 == 0
}

/// Milliseconds until `blink_lit` next changes (always at least 1, so a
/// caller using it as a timeout can never spin).
pub fn blink_next_flip_ms(elapsed_ms: u128, half_period_ms: u64) -> u64 {
    let half = half_period_ms.max(1) as u128;
    (half - elapsed_ms % half).max(1) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bezier_hits_its_endpoints_and_linear_is_identity() {
        for c in [(0.42, 0.0, 0.58, 1.0), (0.34, 1.56, 0.64, 1.0)] {
            assert!((ease(c, 0.0)).abs() < 1e-9);
            assert!((ease(c, 1.0) - 1.0).abs() < 1e-9);
        }
        for i in 0..=10 {
            let t = i as f64 / 10.0;
            assert!((ease(curve_preset("linear").unwrap(), t) - t).abs() < 1e-6);
        }
    }

    #[test]
    fn ease_in_out_is_slow_at_both_ends_and_monotonic() {
        let c = curve_preset("ease_in_out").unwrap();
        assert!(ease(c, 0.1) < 0.1 && ease(c, 0.9) > 0.9);
        let mut prev = 0.0;
        for i in 1..=100 {
            let v = ease(c, i as f64 / 100.0);
            assert!(v >= prev);
            prev = v;
        }
    }

    #[test]
    fn back_curves_overshoot_and_settle() {
        let c = curve_preset("ease-out-back").unwrap();
        let peak = (0..=100).map(|i| ease(c, i as f64 / 100.0)).fold(0.0, f64::max);
        assert!(peak > 1.02, "expected overshoot, peak was {peak}");
        assert!((ease(c, 1.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn preset_names_are_forgiving_and_unknown_ones_are_rejected() {
        assert!(curve_preset("Ease-In-Out").is_some());
        assert!(curve_preset("\"ease_out\"").is_some());
        assert!(curve_preset("bouncy").is_none());
    }

    #[test]
    fn eased_settles_and_snaps_exactly() {
        let mut e = Eased::new(0.0);
        e.set_target(1.0);
        let mut frames = 0;
        while e.advance_eps(1.0 / 60.0, 20.0, 0.002) {
            frames += 1;
            assert!(frames < 600, "never settled");
        }
        assert_eq!(e.value, 1.0, "snaps to the target once close enough");
    }

    #[test]
    fn auto_resolves_per_placement() {
        assert_eq!(Style::Auto.resolve(true), Style::Slide);
        assert_eq!(Style::Auto.resolve(false), Style::Pop);
        assert_eq!(Style::Slide.resolve(false), Style::Pop, "no edge to slide from");
        assert_eq!(Style::SlideFade.resolve(false), Style::Pop);
        assert_eq!(Style::Fade.resolve(true), Style::Fade);
        assert_eq!(Style::parse("Slide-Fade"), Some(Style::SlideFade));
        assert_eq!(Style::parse("zoom"), None);
    }

    #[test]
    fn transforms_run_from_hidden_to_rest() {
        for style in [Style::Auto, Style::Slide, Style::SlideFade, Style::Pop, Style::Fade] {
            for edge in [true, false] {
                let end = group_transform(style, edge, 1.0, 0.9);
                assert_eq!(end, GroupTransform::REST, "{style:?} edge={edge} must end at rest");
            }
        }
        let slide = group_transform(Style::Slide, true, 0.0, 0.9);
        assert_eq!((slide.hidden, slide.alpha, slide.scale), (1.0, 1.0, 1.0), "slide alone doesn't fade");
        let both = group_transform(Style::SlideFade, true, 0.25, 0.9);
        assert_eq!((both.hidden, both.alpha), (0.75, 0.25));
        let pop = group_transform(Style::Pop, false, 0.0, 0.9);
        assert_eq!((pop.scale, pop.alpha, pop.hidden), (0.9, 0.0, 0.0));
        assert_eq!(group_transform(Style::None, true, 0.0, 0.9), GroupTransform::REST);
    }

    #[test]
    fn overshooting_progress_is_clamped_for_the_group() {
        let t = group_transform(Style::Pop, false, 1.08, 0.9);
        assert_eq!(t, GroupTransform::REST);
        let t = group_transform(Style::Slide, true, -0.1, 0.9);
        assert_eq!(t.hidden, 1.0);
    }

    #[test]
    fn stagger_runs_each_cell_in_turn() {
        let s = Stagger { delay_ms: 40.0, duration_ms: 200.0 };
        assert_eq!(s.progress(0.0, 0), 0.0);
        assert_eq!(s.progress(0.0, 3), 0.0, "later cells haven't started");
        assert_eq!(s.progress(100.0, 0), 0.5);
        assert!(s.progress(100.0, 2) < s.progress(100.0, 1), "later cells trail earlier ones");
        assert_eq!(s.progress(10_000.0, 7), 1.0);
        assert_eq!(s.total_ms(4), 3.0 * 40.0 + 200.0);
        assert_eq!(s.total_ms(0), 0.0);
    }

    #[test]
    fn a_zero_delay_disables_the_cascade() {
        let s = Stagger { delay_ms: 0.0, duration_ms: 200.0 };
        assert!(!s.enabled());
        assert_eq!(s.progress(0.0, 5), 1.0, "everything is simply there");
        assert_eq!(s.total_ms(9), 0.0);
    }

    #[test]
    fn the_cursor_is_solid_right_after_typing_then_alternates() {
        assert!(blink_lit(0, 500), "lit immediately");
        assert!(blink_lit(499, 500));
        assert!(!blink_lit(500, 500), "first dark half");
        assert!(!blink_lit(999, 500));
        assert!(blink_lit(1000, 500), "and back");
        assert!(blink_lit(10_000, 500), "even multiples are lit");
        assert!(!blink_lit(10_500, 500));
    }

    #[test]
    fn the_next_flip_is_always_ahead_and_lands_on_a_boundary() {
        assert_eq!(blink_next_flip_ms(0, 500), 500);
        assert_eq!(blink_next_flip_ms(120, 500), 380);
        assert_eq!(blink_next_flip_ms(499, 500), 1);
        assert_eq!(blink_next_flip_ms(500, 500), 500, "never zero");
        for elapsed in [0u128, 1, 250, 499, 500, 777, 1234] {
            let before = blink_lit(elapsed, 500);
            let after = blink_lit(elapsed + blink_next_flip_ms(elapsed, 500) as u128, 500);
            assert_ne!(before, after, "at {elapsed}ms the state really does flip after the timeout");
        }
    }

    #[test]
    fn a_zero_half_period_cannot_divide_by_zero_or_spin() {
        let _ = blink_lit(100, 0);
        assert!(blink_next_flip_ms(100, 0) >= 1);
    }
}
