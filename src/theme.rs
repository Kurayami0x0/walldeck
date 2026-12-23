//! Appearance settings: layout, colors, and motion.
//!
//! These are parsed out of the same file as everything else (see
//! `config.rs`) -- this module just owns the fields and their defaults.

use crate::anim::{Curve, Style};
use crate::config::Value;
use crate::shape::{Shape, ShapeKind};
use crate::view3d::{ViewKind, ViewParams};

/// `[r, g, b, a]`. `picker.rs` converts to the BGRA byte order the Argb8888
/// shm buffer wants at draw time -- the config file itself stays in the
/// order people actually think in ("#rrggbb" / "#rrggbbaa").
#[derive(Debug, Clone, Copy)]
pub struct Rgba(pub [u8; 4]);

pub fn parse_hex_color(s: &str) -> Option<Rgba> {
    let s = s.trim().trim_matches('"').trim_start_matches('#');
    let byte = |i: usize| u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok();
    match s.len() {
        6 => Some(Rgba([byte(0)?, byte(1)?, byte(2)?, 0xff])),
        8 => Some(Rgba([byte(0)?, byte(1)?, byte(2)?, byte(3)?])),
        _ => None,
    }
}

/// Where the picker appears on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Top,
    Bottom,
    Left,
    Right,
    Center,
}

impl Position {
    pub fn parse(s: &str) -> Option<Position> {
        match s.trim().trim_matches('"').to_ascii_lowercase().as_str() {
            "top" => Some(Position::Top),
            "bottom" => Some(Position::Bottom),
            "left" => Some(Position::Left),
            "right" => Some(Position::Right),
            "center" | "centre" => Some(Position::Center),
            _ => None,
        }
    }
}

/// How a wallpaper is fitted into a thumbnail cell whose shape differs from
/// the image's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// Fill the cell, cropping the overflow (what the square thumbnails did).
    Cover,
    /// Show the whole image, leaving the rest of the cell empty.
    Contain,
}

impl Fit {
    pub fn parse(s: &str) -> Option<Fit> {
        match s.trim().trim_matches('"').to_ascii_lowercase().as_str() {
            "cover" | "fill" | "crop" => Some(Fit::Cover),
            "contain" | "fit" => Some(Fit::Contain),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Theme {
    // -- layout --
    /// Where the picker sits: against one screen edge (sliding in from it)
    /// or floating in the middle as a grid.
    pub position: Position,
    /// Thumbnails visible at once along a top/bottom/left/right strip.
    pub visible_items: i32,
    /// Visible grid size for `position = center`.
    pub grid_columns: i32,
    pub grid_rows: i32,
    /// Gap between the screen edge and the picker, for edge positions.
    pub edge_margin: i32,
    /// Thin scroll bar along the panel when there are more thumbnails than
    /// fit.
    pub scroll_indicator: bool,
    /// Loop the centered single-row strip endlessly (last wallpaper back to
    /// the first). Only the centered one-row layout ever loops.
    pub strip_loop: bool,
    /// Dimmed "selected/matches" counter at the right of the search pill.
    pub search_counter: bool,
    /// Blink the text cursor in the search pill.
    pub search_cursor_blink: bool,
    /// Length of each lit / dark half of the blink, in milliseconds.
    pub search_cursor_blink_ms: u64,
    /// Clicking anywhere outside the picker closes it. Needs a transparent
    /// surface behind the picker to catch those clicks, so while open the
    /// picker also blocks clicks to the windows underneath.
    pub click_outside_closes: bool,
    /// Search text font: a family name (resolved through fontconfig, comma
    /// separated fallbacks allowed), a path to a font file, or `builtin` for
    /// the original pixel font.
    pub search_font: String,
    pub search_font_size: f64,
    /// 100-900. Variable fonts honour any value; static families use the
    /// nearest installed weight.
    pub search_font_weight: u16,
    /// Held-key repeat overrides. `None` follows the compositor's own
    /// keyboard settings; a rate of 0 turns repeat off.
    pub key_repeat_delay_ms: Option<u32>,
    pub key_repeat_rate: Option<u32>,
    /// Length of a thumbnail cell's longer side; the shorter one follows
    /// `thumb_aspect`.
    pub icon_size: i32,
    /// Thumbnail outline: rounded, parallelogram, ellipse or squircle.
    pub thumb_shape: ShapeKind,
    /// Cell width / height. 1.0 is square, 16/9 is widescreen.
    pub thumb_aspect: f64,
    /// Lean of the parallelogram, in degrees.
    pub thumb_skew: f64,
    pub thumb_fit: Fit,
    /// How the wallpapers are laid out: `flat` (the grid or strip),
    /// `carousel` (Cover Flow) or `stack` (a receding deck).
    pub view: ViewKind,
    /// Cards shown at once in the carousel and stack views.
    pub view_visible: i32,
    /// Brightness of the cards that aren't selected, 0 (black) to 1.
    pub view_shade: f64,
    /// Carousel: side-card turn in degrees, distance from the selected card
    /// to the next and between the rest (fractions of a card's width), and
    /// camera distance (multiples of a card's longer side).
    pub carousel_angle: f64,
    pub carousel_gap: f64,
    pub carousel_step: f64,
    pub carousel_depth: f64,
    /// Stack: backward tilt in degrees, how far the first and each further
    /// card rises behind the one in front (fractions of a card's height),
    /// and camera distance.
    pub stack_angle: f64,
    pub stack_gap: f64,
    pub stack_step: f64,
    pub stack_depth: f64,
    pub spacing: i32,
    /// Inset from the panel edge. Raised automatically if the selected
    /// thumbnail's growth and ring would otherwise be clipped by the panel
    /// (see `selection_reach`).
    pub padding: i32,
    pub corner_radius: i32,
    /// Corner rounding for the icon panel itself, separate from the per-icon
    /// `corner_radius`.
    pub window_corner_radius: i32,
    pub search_bar_height: i32,
    /// Width of the search bar box. It's centered below the icon panel and
    /// capped at the panel's width.
    pub search_bar_width: i32,
    /// Gap between the icon panel and the search bar under it.
    pub search_bar_gap: i32,
    /// Corner rounding for the search bar box, separate from
    /// `window_corner_radius`. Defaults to a full pill (half its height).
    pub search_bar_corner_radius: i32,

    // -- colors --
    pub background: Rgba,
    pub search_bar_background: Rgba,
    pub search_text_color: Rgba,
    pub highlight_border: Rgba,
    pub highlight_border_width: i32,
    /// 0-255. Non-highlighted thumbnails are drawn at this alpha (out of
    /// 255) so the highlighted one pops without needing a heavier border.
    pub dim_opacity: u8,

    // -- animation --
    pub open_duration_ms: f64,
    pub close_duration_ms: f64,
    /// How the picker enters: auto, slide, slide_fade, pop, fade, none.
    pub open_style: Style,
    /// How it leaves; `None` means "the same as `open_style`".
    pub close_style: Option<Style>,
    /// Easing for closing; `None` means "the same as `open_close_curve`".
    pub close_curve: Option<Curve>,
    /// The selected thumbnail grows to this factor of its size, and the
    /// others fade to `dim_opacity`, both easing in and out as the selection
    /// moves. 1.0 disables the growth.
    pub select_scale: f64,
    /// Star on pinned favorites: on/off, its size as a percentage of the
    /// thumbnail's shorter side (the star's outer radius), and its colour.
    pub favorite_badge: bool,
    pub favorite_badge_size: f64,
    pub favorite_badge_color: Rgba,
    /// How fast that growth and fade follow the selection, per second.
    pub select_smoothing: f64,
    /// Opening cascade: delay between consecutive thumbnails appearing, and
    /// how long each takes. A delay of 0 disables the cascade.
    pub stagger_ms: f64,
    pub stagger_duration_ms: f64,
    /// Each thumbnail grows from this fraction of its size as it appears.
    pub stagger_scale_from: f64,
    /// ...and rises this many pixels into place (0 = no travel).
    pub stagger_rise: i32,
    pub stagger_curve: Curve,
    /// Centered position only: the panel scales up from this factor (of its
    /// full size) while opening, and back down to it while closing -- a
    /// subtle "pop" instead of a flat fade. 1.0 disables the scale effect.
    /// Edge positions slide in instead and ignore this.
    pub open_close_scale_from: f64,
    /// Cubic-bezier control points (x1, y1, x2, y2) for the open/close
    /// easing curve -- same convention as CSS `cubic-bezier()`. Default is
    /// the standard "ease-in-out" curve.
    pub open_close_curve: (f64, f64, f64, f64),
    /// How fast the rendered scroll position chases the logical scroll
    /// target, in 1/sec -- higher is snappier, lower is floatier.
    pub scroll_smoothing: f64,
    /// Same idea, for the sliding highlight ring.
    pub highlight_smoothing: f64,
    /// Momentum decay after touchpad/wheel input stops.
    pub momentum_half_life_ms: f64,
    /// Pixels scrolled per discrete mouse-wheel "click". Touchpad
    /// scrolling uses its own reported delta directly and ignores this.
    pub wheel_step: i32,
}

impl Default for Theme {
    fn default() -> Self {
        Theme {
            position: Position::Center,
            visible_items: 3,
            grid_columns: 2,
            grid_rows: 2,
            edge_margin: 16,
            scroll_indicator: true,
            strip_loop: true,
            search_counter: true,
            search_cursor_blink: true,
            search_cursor_blink_ms: 530,
            click_outside_closes: true,
            search_font: "sans-serif".to_string(),
            search_font_size: 18.0,
            search_font_weight: 400,
            key_repeat_delay_ms: None,
            key_repeat_rate: None,
            icon_size: 350,
            thumb_shape: ShapeKind::Rounded,
            thumb_aspect: 1.0,
            thumb_skew: 12.0,
            thumb_fit: Fit::Cover,
            view: ViewKind::Flat,
            view_visible: 7,
            view_shade: 0.55,
            carousel_angle: 55.0,
            carousel_gap: 0.62,
            carousel_step: 0.22,
            carousel_depth: 2.5,
            stack_angle: 38.0,
            stack_gap: 0.16,
            stack_step: 0.11,
            stack_depth: 3.0,
            spacing: 15,
            padding: 10,
            corner_radius: 12,
            window_corner_radius: 20,
            search_bar_height: 44,
            search_bar_width: 300,
            search_bar_gap: 16,
            search_bar_corner_radius: 22,

            background: Rgba([0x1e, 0x1e, 0x2e, 0xeb]),
            search_bar_background: Rgba([0x18, 0x18, 0x25, 0xeb]),
            search_text_color: Rgba([0xcd, 0xd6, 0xf4, 0xff]),
            highlight_border: Rgba([0xf9, 0xe2, 0xaf, 0xff]),
            highlight_border_width: 3,
            dim_opacity: 190,

            open_duration_ms: 200.0,
            close_duration_ms: 160.0,
            open_style: Style::Auto,
            close_style: None,
            close_curve: None,
            select_scale: 1.04,
            favorite_badge: true,
            favorite_badge_size: 7.0,
            favorite_badge_color: Rgba([0xf9, 0xe2, 0xaf, 0xff]),
            select_smoothing: 18.0,
            stagger_ms: 0.0,
            stagger_duration_ms: 240.0,
            stagger_scale_from: 0.9,
            stagger_rise: 0,
            stagger_curve: (0.215, 0.61, 0.355, 1.0), // ease_out_cubic
            open_close_scale_from: 0.92,
            open_close_curve: (0.42, 0.0, 0.58, 1.0), // CSS "ease-in-out"
            scroll_smoothing: 14.0,
            highlight_smoothing: 20.0,
            momentum_half_life_ms: 120.0,
            wheel_step: 60,
        }
    }
}

impl Theme {
    /// Apply a single key. Returns false if this module doesn't own it.
    pub fn set_key(&mut self, key: &str, v: &Value) -> bool {
        match key {
            "position" => {
                match Position::parse(v.raw) {
                    Some(p) => self.position = p,
                    None => eprintln!(
                        "walldeck: {}: '{}' is not a valid position (top, bottom, left, right, center)",
                        v.loc, v.raw
                    ),
                }
            }
            "visible_items" => { if let Some(n) = v.int() { self.visible_items = n.max(1); } }
            "grid_columns" => { if let Some(n) = v.int() { self.grid_columns = n.max(1); } }
            "grid_rows" => { if let Some(n) = v.int() { self.grid_rows = n.max(1); } }
            "edge_margin" => { if let Some(n) = v.int() { self.edge_margin = n.max(0); } }
            "scroll_indicator" => { if let Some(b) = v.boolean() { self.scroll_indicator = b; } }
            "strip_loop" => { if let Some(b) = v.boolean() { self.strip_loop = b; } }
            "search_counter" => { if let Some(b) = v.boolean() { self.search_counter = b; } }
            "search_cursor_blink" => { if let Some(b) = v.boolean() { self.search_cursor_blink = b; } }
            "search_cursor_blink_ms" => { if let Some(n) = v.int() { self.search_cursor_blink_ms = n.clamp(50, 5000) as u64; } }
            "click_outside_closes" => { if let Some(b) = v.boolean() { self.click_outside_closes = b; } }
            "search_font" => { let s = v.text(); if !s.is_empty() { self.search_font = s; } }
            "search_font_size" => { if let Some(n) = v.float() { self.search_font_size = n.clamp(6.0, 200.0); } }
            "search_font_weight" => { if let Some(n) = v.int() { self.search_font_weight = n.clamp(100, 900) as u16; } }
            "key_repeat_delay_ms" => { if let Some(n) = v.int() { self.key_repeat_delay_ms = Some(n.max(0) as u32); } }
            "key_repeat_rate" => { if let Some(n) = v.int() { self.key_repeat_rate = Some(n.max(0) as u32); } }
            // Panel size is now derived from the icon size and the visible
            // counts, so these two no longer mean anything. Accepted (and
            // reported) so an old config doesn't also trip the unknown-key
            // warning.
            "window_width" | "window_height" => eprintln!(
                "walldeck: {}: `{}` is no longer used; the panel is sized from icon_size, \
                 spacing, padding and visible_items / grid_columns / grid_rows",
                v.loc, v.key
            ),
            "icon_size" => { if let Some(n) = v.int() { self.icon_size = n.max(1); } }
            "thumb_shape" => {
                match ShapeKind::parse(v.raw) {
                    Some(k) => self.thumb_shape = k,
                    None => eprintln!(
                        "walldeck: {}: '{}' is not a valid thumb_shape \
                         (rounded, parallelogram, ellipse, squircle)",
                        v.loc, v.raw
                    ),
                }
            }
            "thumb_aspect" => { if let Some(a) = v.ratio() { self.thumb_aspect = a.clamp(0.2, 5.0); } }
            "thumb_skew" => { if let Some(n) = v.float() { self.thumb_skew = n.clamp(-60.0, 60.0); } }
            "view" => {
                match ViewKind::parse(v.raw) {
                    Some(k) => self.view = k,
                    None => eprintln!("walldeck: {}: '{}' is not a valid view (flat, carousel, stack)", v.loc, v.raw),
                }
            }
            "view_visible" => { if let Some(n) = v.int() { self.view_visible = n.clamp(1, 15); } }
            "view_shade" => { if let Some(n) = v.float() { self.view_shade = n.clamp(0.0, 1.0); } }
            "carousel_angle" => { if let Some(n) = v.float() { self.carousel_angle = n.clamp(0.0, 80.0); } }
            "carousel_gap" => { if let Some(n) = v.float() { self.carousel_gap = n.clamp(0.05, 3.0); } }
            "carousel_step" => { if let Some(n) = v.float() { self.carousel_step = n.clamp(0.02, 2.0); } }
            "carousel_depth" => { if let Some(n) = v.float() { self.carousel_depth = n.clamp(1.2, 10.0); } }
            "stack_angle" => { if let Some(n) = v.float() { self.stack_angle = n.clamp(0.0, 80.0); } }
            "stack_gap" => { if let Some(n) = v.float() { self.stack_gap = n.clamp(0.02, 2.0); } }
            "stack_step" => { if let Some(n) = v.float() { self.stack_step = n.clamp(0.02, 2.0); } }
            "stack_depth" => { if let Some(n) = v.float() { self.stack_depth = n.clamp(1.2, 10.0); } }
            "thumb_fit" => {
                match Fit::parse(v.raw) {
                    Some(f) => self.thumb_fit = f,
                    None => eprintln!("walldeck: {}: '{}' is not a valid thumb_fit (cover, contain)", v.loc, v.raw),
                }
            }
            "spacing" => { if let Some(n) = v.int() { self.spacing = n.max(0); } }
            "padding" => { if let Some(n) = v.int() { self.padding = n.max(0); } }
            "corner_radius" => { if let Some(n) = v.int() { self.corner_radius = n.max(0); } }
            "window_corner_radius" => { if let Some(n) = v.int() { self.window_corner_radius = n.max(0); } }
            "search_bar_height" => { if let Some(n) = v.int() { self.search_bar_height = n.max(0); } }
            "search_bar_width" => { if let Some(n) = v.int() { self.search_bar_width = n.max(1); } }
            "search_bar_gap" => { if let Some(n) = v.int() { self.search_bar_gap = n.max(0); } }
            "search_bar_corner_radius" => { if let Some(n) = v.int() { self.search_bar_corner_radius = n.max(0); } }

            "background" => { if let Some(c) = v.color() { self.background = c; } }
            "search_bar_background" => { if let Some(c) = v.color() { self.search_bar_background = c; } }
            "search_text_color" => { if let Some(c) = v.color() { self.search_text_color = c; } }
            "highlight_border" => { if let Some(c) = v.color() { self.highlight_border = c; } }
            "highlight_border_width" => { if let Some(n) = v.int() { self.highlight_border_width = n.max(0); } }
            "dim_opacity" => { if let Some(n) = v.byte() { self.dim_opacity = n; } }

            "open_duration_ms" => { if let Some(n) = v.float() { self.open_duration_ms = n.max(0.0); } }
            "close_duration_ms" => { if let Some(n) = v.float() { self.close_duration_ms = n.max(0.0); } }
            "open_style" | "close_style" => {
                let same = key == "close_style" && v.text().eq_ignore_ascii_case("same");
                match (same, Style::parse(v.raw)) {
                    (true, _) => self.close_style = None,
                    (_, Some(st)) if key == "open_style" => self.open_style = st,
                    (_, Some(st)) => self.close_style = Some(st),
                    _ => eprintln!(
                        "walldeck: {}: '{}' is not a valid {} (auto, slide, slide_fade, pop, fade, none{})",
                        v.loc, v.raw, key, if key == "close_style" { ", same" } else { "" }
                    ),
                }
            }
            "close_curve" => {
                if v.text().eq_ignore_ascii_case("same") || v.text().is_empty() {
                    self.close_curve = None;
                } else if let Some(c) = v.curve() {
                    self.close_curve = Some(c);
                }
            }
            "favorite_badge" => { if let Some(b) = v.boolean() { self.favorite_badge = b; } }
            "favorite_badge_size" => { if let Some(n) = v.float() { self.favorite_badge_size = n.clamp(1.0, 30.0); } }
            "favorite_badge_color" => { if let Some(c) = v.color() { self.favorite_badge_color = c; } }
            "select_scale" => { if let Some(n) = v.float() { self.select_scale = n.clamp(0.5, 2.0); } }
            "select_smoothing" => { if let Some(n) = v.float() { self.select_smoothing = n.max(0.1); } }
            "stagger_ms" => { if let Some(n) = v.float() { self.stagger_ms = n.max(0.0); } }
            "stagger_duration_ms" => { if let Some(n) = v.float() { self.stagger_duration_ms = n.max(1.0); } }
            "stagger_scale_from" => { if let Some(n) = v.float() { self.stagger_scale_from = n.clamp(0.1, 2.0); } }
            "stagger_rise" => { if let Some(n) = v.int() { self.stagger_rise = n; } }
            "stagger_curve" => { if let Some(c) = v.curve() { self.stagger_curve = c; } }
            "open_close_scale_from" => { if let Some(n) = v.float() { self.open_close_scale_from = n.clamp(0.1, 1.0); } }
            "open_close_curve" => { if let Some(c) = v.curve() { self.open_close_curve = c; } }
            "scroll_smoothing" => { if let Some(n) = v.float() { self.scroll_smoothing = n.max(0.1); } }
            "highlight_smoothing" => { if let Some(n) = v.float() { self.highlight_smoothing = n.max(0.1); } }
            "momentum_half_life_ms" => { if let Some(n) = v.float() { self.momentum_half_life_ms = n.max(1.0); } }
            "wheel_step" => { if let Some(n) = v.int() { self.wheel_step = n; } }

            _ => return false,
        }
        true
    }

    /// Clamp radii against the boxes they round, so an oversized value
    /// degrades to "as round as this shape can be" instead of producing an
    /// inverted or garbage mask. Box-dependent clamps (the panel's own
    /// radius, the pill's width) happen in `Layout::new`, once the panel's
    /// real size is known.
    pub fn clamp(&mut self) {
        let (w, h) = self.cell_size();
        self.corner_radius = self.corner_radius.min(w.min(h) / 2);
    }

    /// Width and height of one thumbnail cell: `icon_size` along the longer
    /// side, the other from `thumb_aspect`.
    pub fn cell_size(&self) -> (i32, i32) {
        let a = self.thumb_aspect.clamp(0.2, 5.0);
        let icon = self.icon_size as f64;
        if a >= 1.0 {
            (self.icon_size, ((icon / a).round() as i32).max(1))
        } else {
            (((icon * a).round() as i32).max(1), self.icon_size)
        }
    }

    /// How far the selected thumbnail and its ring reach beyond a resting
    /// cell, in pixels. The panel's padding is never allowed to be smaller
    /// than this, so a growing thumbnail is never clipped by the panel edge.
    pub fn selection_reach(&self) -> i32 {
        let (w, h) = self.cell_size();
        // The epsilon keeps float noise (350 * 0.04 / 2 is 7.000000000000001)
        // from rounding an exact fit up by a whole pixel.
        let grow = (w.max(h) as f64 * (self.select_scale - 1.0).max(0.0) / 2.0 - 1e-6).ceil().max(0.0) as i32;
        grow + self.highlight_border_width
    }

    /// The settings of the chosen view, in the form `view3d` works with.
    pub fn view_params(&self) -> ViewParams {
        let (angle_deg, gap, step, depth) = match self.view {
            ViewKind::Stack => (self.stack_angle, self.stack_gap, self.stack_step, self.stack_depth),
            _ => (self.carousel_angle, self.carousel_gap, self.carousel_step, self.carousel_depth),
        };
        ViewParams {
            kind: self.view,
            visible: self.view_visible.max(1) as usize,
            shade: self.view_shade,
            angle_deg,
            gap,
            step,
            depth,
        }
    }

    pub fn shape(&self) -> Shape {
        Shape { kind: self.thumb_shape, radius: self.corner_radius as f64, skew_deg: self.thumb_skew }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(t: &mut Theme, key: &'static str, raw: &'static str) -> bool {
        t.set_key(key, &Value { raw, key, loc: "test" })
    }

    #[test]
    fn defaults_keep_the_original_look() {
        let t = Theme::default();
        assert_eq!(t.thumb_shape, ShapeKind::Rounded);
        assert_eq!(t.cell_size(), (350, 350), "square thumbnails");
        assert_eq!(t.thumb_fit, Fit::Cover);
        assert_eq!(t.open_style, Style::Auto, "slide on edges, pop in the centre, as before");
        assert_eq!(t.stagger_ms, 0.0, "no cascade unless asked for");
    }

    #[test]
    fn shape_keys_parse() {
        let mut t = Theme::default();
        assert!(set(&mut t, "thumb_shape", "Parallelogram"));
        assert_eq!(t.thumb_shape, ShapeKind::Parallelogram);
        assert!(set(&mut t, "thumb_aspect", "16:9"));
        assert_eq!(t.cell_size(), (350, 197));
        assert!(set(&mut t, "thumb_skew", "-300"));
        assert_eq!(t.thumb_skew, -60.0, "clamped");
        assert!(set(&mut t, "thumb_fit", "contain"));
        assert_eq!(t.thumb_fit, Fit::Contain);
    }

    #[test]
    fn bad_values_keep_the_previous_setting() {
        let mut t = Theme::default();
        set(&mut t, "thumb_shape", "squircle");
        set(&mut t, "thumb_shape", "blob");
        assert_eq!(t.thumb_shape, ShapeKind::Squircle);
        set(&mut t, "thumb_fit", "stretch");
        assert_eq!(t.thumb_fit, Fit::Cover);
        set(&mut t, "open_style", "teleport");
        assert_eq!(t.open_style, Style::Auto);
        set(&mut t, "thumb_aspect", "nonsense");
        assert_eq!(t.thumb_aspect, 1.0);
    }

    #[test]
    fn extreme_aspects_are_clamped_to_something_drawable() {
        let mut t = Theme::default();
        set(&mut t, "thumb_aspect", "1000:1");
        assert_eq!(t.cell_size(), (350, 70), "5:1 at most");
        set(&mut t, "thumb_aspect", "1:1000");
        assert_eq!(t.cell_size(), (70, 350));
    }

    #[test]
    fn animation_keys_parse() {
        let mut t = Theme::default();
        assert!(set(&mut t, "open_style", "slide-fade"));
        assert_eq!(t.open_style, Style::SlideFade);
        assert!(set(&mut t, "close_style", "fade"));
        assert_eq!(t.close_style, Some(Style::Fade));
        assert!(set(&mut t, "close_style", "same"));
        assert_eq!(t.close_style, None, "`same` goes back to following open_style");
        assert!(set(&mut t, "close_curve", "ease_in"));
        assert_eq!(t.close_curve, Some((0.42, 0.0, 1.0, 1.0)));
        assert!(set(&mut t, "close_curve", "same"));
        assert_eq!(t.close_curve, None);
        assert!(set(&mut t, "stagger_ms", "-5"));
        assert_eq!(t.stagger_ms, 0.0, "negative delay means off");
        assert!(set(&mut t, "stagger_ms", "40"));
        assert!(set(&mut t, "stagger_curve", "ease_out_back"));
        assert_eq!(t.stagger_curve, crate::anim::curve_preset("ease_out_back").unwrap());
        assert!(set(&mut t, "select_scale", "9"));
        assert_eq!(t.select_scale, 2.0);
        assert!(set(&mut t, "select_scale", "1.0"));
        assert_eq!(t.select_scale, 1.0, "1.0 turns the growth off");
    }

    #[test]
    fn corner_radius_is_capped_by_the_short_side() {
        let mut t = Theme { thumb_aspect: 4.0, corner_radius: 500, ..Theme::default() };
        t.clamp();
        assert_eq!(t.corner_radius, t.cell_size().1 / 2);
    }

    #[test]
    fn unknown_keys_are_left_for_the_caller() {
        let mut t = Theme::default();
        assert!(!set(&mut t, "thumb_banana", "1"));
    }

    #[test]
    fn view_keys_parse_and_clamp() {
        let mut t = Theme::default();
        assert_eq!(t.view, ViewKind::Flat, "the ordinary layout unless asked");
        assert!(set(&mut t, "view", "carousel"));
        assert_eq!(t.view, ViewKind::Carousel);
        assert!(set(&mut t, "view", "Stack"));
        assert_eq!(t.view, ViewKind::Stack);
        assert!(set(&mut t, "view", "wheel"));
        assert_eq!(t.view, ViewKind::Stack, "a bad value keeps the previous one");
        assert!(set(&mut t, "view_visible", "99"));
        assert_eq!(t.view_visible, 15);
        assert!(set(&mut t, "view_visible", "0"));
        assert_eq!(t.view_visible, 1);
        assert!(set(&mut t, "view_shade", "7"));
        assert_eq!(t.view_shade, 1.0);
        assert!(set(&mut t, "carousel_angle", "200"));
        assert_eq!(t.carousel_angle, 80.0);
        assert!(set(&mut t, "carousel_depth", "0"));
        assert_eq!(t.carousel_depth, 1.2, "the camera can't sit inside a card");
        assert!(set(&mut t, "stack_step", "0.2"));
        assert_eq!(t.stack_step, 0.2);
    }

    #[test]
    fn view_params_pick_the_chosen_views_settings() {
        let mut t = Theme { carousel_angle: 61.0, stack_angle: 27.0, ..Theme::default() };
        t.view = ViewKind::Carousel;
        assert_eq!(t.view_params().angle_deg, 61.0);
        t.view = ViewKind::Stack;
        assert_eq!(t.view_params().angle_deg, 27.0);
        assert_eq!(t.view_params().kind, ViewKind::Stack);
        assert_eq!(t.view_params().visible, 7);
    }

    #[test]
    fn favorite_badge_keys_parse_and_clamp() {
        let mut t = Theme::default();
        assert!(set(&mut t, "favorite_badge", "false"));
        assert!(!t.favorite_badge);
        assert!(set(&mut t, "favorite_badge_size", "12.5"));
        assert_eq!(t.favorite_badge_size, 12.5);
        assert!(set(&mut t, "favorite_badge_size", "500"));
        assert_eq!(t.favorite_badge_size, 30.0);
        assert!(set(&mut t, "favorite_badge_size", "0"));
        assert_eq!(t.favorite_badge_size, 1.0);
        assert!(set(&mut t, "favorite_badge_color", "#ff0000"));
        assert_eq!(t.favorite_badge_color.0, [255, 0, 0, 255]);
    }
}
