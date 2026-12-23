//! Panel geometry for each picker position.
//!
//! Everything here is pure arithmetic -- no Wayland, no drawing -- so the
//! placement rules can be unit-tested without a compositor.
//!
//! Terminology:
//! - **panel**: the rounded rect holding the thumbnails.
//! - **pill**: the search bar, a separate rounded rect *under* the panel
//!   (or *above* it for `bottom`, so the panel stays against the screen
//!   edge and the pill sits toward the middle of the screen).
//! - **group**: panel + gap + pill. This is the unit that gets placed on
//!   screen and slid in and out.
//! - **surface**: the layer-shell surface. For edge positions it is just
//!   big enough to hold the group plus the margin on the anchored side, and
//!   it is anchored to that edge, so the compositor clips the sliding group
//!   exactly at the screen edge without us needing a full-screen buffer.
//!
//! Scrolling always happens along one *main axis*: X for the horizontal
//! strips (top/bottom), Y for the vertical strip (left/right) and for the
//! centered grid (which scrolls by whole rows).

use crate::theme::{Position, Theme};
use crate::view3d::{ViewKind, ViewParams};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
}

/// Which surface edges to anchor to. Kept independent of sctk's `Anchor`
/// bitflags so this module has no Wayland dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Edges {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

#[derive(Debug, Clone)]
pub struct Layout {
    pub position: Position,
    pub axis: Axis,
    /// Visible columns / rows in the panel (after fitting to the screen).
    pub cols: i32,
    #[allow(dead_code)] // informational; only the tests read it
    pub rows: i32,

    /// Size of one thumbnail cell. Not necessarily square: see
    /// `Theme::cell_size`.
    pub cell_w: i32,
    pub cell_h: i32,
    /// How far, horizontally, neighbouring cells' *boxes* overlap. Zero for
    /// every shape but the parallelogram, whose slanted sides are parallel
    /// and so can sit that much closer than the boxes suggest: with plain
    /// grid packing the slant leaves a gap of `spacing + lean` between
    /// neighbours instead of `spacing`.
    pub overlap_x: i32,
    /// The carousel/stack settings, with `visible` already reduced if the
    /// stage wouldn't otherwise fit the screen. `kind` is `Flat` for the
    /// ordinary layout, in which case none of the rest applies.
    pub view: ViewParams,
    /// Where the views' poses are centred, in panel-local coordinates: the
    /// middle of the stage, shifted so the cards' bounding box is centred in
    /// it (a stack's cards all rise, so its origin sits low).
    pub view_origin: (f64, f64),
    pub spacing: i32,
    pub padding: i32,
    /// Whether this layout is *eligible* to loop: a centered single row of
    /// flat thumbnails with `strip_loop` on. Whether it actually loops also
    /// depends on how many entries there are, see `loops`.
    pub loopable: bool,

    pub panel_w: i32,
    pub panel_h: i32,
    /// Panel's top edge within the group (0, or below the pill for bottom).
    pub panel_y: i32,
    pub pill_x: i32,
    pub pill_y: i32,
    pub pill_w: i32,
    pub pill_h: i32,
    pub group_w: i32,
    pub group_h: i32,

    /// Layer surface size and the group's resting origin inside it.
    pub surf_w: i32,
    pub surf_h: i32,
    pub group_x: i32,
    pub group_y: i32,
    pub edges: Edges,
}

impl Layout {
    /// `screen` is the output size if known. Without it nothing is clamped
    /// and the configured counts are used as-is.
    pub fn new(t: &Theme, screen: Option<(i32, i32)>) -> Layout {
        let (cell_w, cell_h) = t.cell_size();
        // Room for the selected thumbnail to grow without touching the edge.
        let padding = t.padding.max(t.selection_reach());
        let margin = t.edge_margin;
        let pill_extra = t.search_bar_gap + t.search_bar_height;

        // Neighbouring parallelograms nest: pack them by the lean. Rounded
        // *down*, so rounding can only ever leave a sub-pixel gap, never make
        // two shapes overlap.
        let overlap_x = (t.shape().lean_px(cell_w as f64, cell_h as f64).floor() as i32).clamp(0, cell_w - 1);
        let pitch_x = cell_w + t.spacing - overlap_x;
        let pitch_y = cell_h + t.spacing;

        // How many cells fit along each direction of the screen, leaving the
        // edge margin on both sides (and room for the pill below the panel).
        let fit = |avail: Option<i32>, cell: i32, pitch: i32| -> i32 {
            match avail {
                Some(a) => ((a - 2 * padding - cell).div_euclid(pitch) + 1).max(1),
                None => i32::MAX,
            }
        };
        let fit_cols = fit(screen.map(|(w, _)| w - 2 * margin), cell_w, pitch_x);
        let fit_rows = fit(screen.map(|(_, h)| h - 2 * margin - pill_extra), cell_h, pitch_y);

        let (cols, rows) = match t.position {
            Position::Top | Position::Bottom => (t.visible_items.min(fit_cols), 1),
            Position::Left | Position::Right => (1, t.visible_items.min(fit_rows)),
            Position::Center => (t.grid_columns.min(fit_cols), t.grid_rows.min(fit_rows)),
        };
        let (cols, rows) = (cols.max(1), rows.max(1));
        // Scrolling runs along X for the horizontal strips, and along Y for
        // the vertical strip and the centered grid (by whole rows) -- except
        // that a centered grid with a single row is just a horizontal strip,
        // and scrolls like one: cell by cell, not a whole row at a time.
        let axis = match t.position {
            Position::Top | Position::Bottom => Axis::X,
            Position::Left | Position::Right => Axis::Y,
            Position::Center if rows == 1 => Axis::X,
            Position::Center => Axis::Y,
        };

        let mut panel_w = 2 * padding + cell_w + (cols - 1) * pitch_x;
        let mut panel_h = 2 * padding + cell_h + (rows - 1) * pitch_y;
        let (mut cols, mut rows, mut axis) = (cols, rows, axis);

        // The carousel and stack replace the grid with a stage sized to the
        // cards' projected extent. If it won't fit the screen, show fewer
        // cards rather than run off the edge.
        let mut view = t.view_params();
        let mut view_origin = (0.0, 0.0);
        if view.kind != ViewKind::Flat {
            let (cw, ch) = (cell_w as f64, cell_h as f64);
            let (x0, y0, x1, y1) = loop {
                let e = view.extent(cw, ch);
                let (w, h) = ((e.2 - e.0).ceil() as i32 + 2 * padding, (e.3 - e.1).ceil() as i32 + 2 * padding);
                let fits = screen.is_none_or(|(sw, sh)| w <= sw - 2 * margin && h <= sh - 2 * margin - pill_extra);
                if fits || view.visible <= 1 {
                    break e;
                }
                view.visible -= 1;
            };
            panel_w = (x1 - x0).ceil() as i32 + 2 * padding;
            panel_h = (y1 - y0).ceil() as i32 + 2 * padding;
            view_origin = (panel_w as f64 / 2.0 - (x0 + x1) / 2.0, panel_h as f64 / 2.0 - (y0 + y1) / 2.0);
            // Carousels run sideways, stacks run up and down.
            axis = if view.kind == ViewKind::Carousel { Axis::X } else { Axis::Y };
            cols = 1;
            rows = 1;
        }
        let pill_w = t.search_bar_width.min(panel_w).max(1);
        let pill_h = t.search_bar_height;
        let group_w = panel_w;
        let group_h = panel_h + pill_extra;

        // The pill goes under the panel everywhere except `bottom`, where
        // "under" would put it between the panel and the screen edge.
        let pill_above = t.position == Position::Bottom;
        let (panel_y, pill_y) = if pill_above {
            (pill_extra, 0)
        } else {
            (0, panel_h + t.search_bar_gap)
        };

        let (surf_w, surf_h, group_x, group_y, edges) = match t.position {
            Position::Right => (
                group_w + margin,
                group_h,
                0,
                0,
                Edges { right: true, ..Edges::default() },
            ),
            Position::Left => (
                group_w + margin,
                group_h,
                margin,
                0,
                Edges { left: true, ..Edges::default() },
            ),
            Position::Top => (
                group_w,
                group_h + margin,
                0,
                margin,
                Edges { top: true, ..Edges::default() },
            ),
            Position::Bottom => (
                group_w,
                group_h + margin,
                0,
                0,
                Edges { bottom: true, ..Edges::default() },
            ),
            Position::Center => (group_w, group_h, 0, 0, Edges::default()),
        };

        let loopable = t.strip_loop && t.position == Position::Center && rows == 1 && axis == Axis::X && view.kind == ViewKind::Flat;

        Layout {
            position: t.position,
            axis,
            cols,
            rows,
            cell_w,
            cell_h,
            overlap_x,
            view,
            view_origin,
            spacing: t.spacing,
            padding,
            loopable,
            panel_w,
            panel_h,
            panel_y,
            pill_x: (group_w - pill_w) / 2,
            pill_y,
            pill_w,
            pill_h,
            group_w,
            group_h,
            surf_w,
            surf_h,
            group_x,
            group_y,
            edges,
        }
    }

    /// Cell length and pitch along the scroll axis (`main`) and across it
    /// (`cross`). With non-square cells the two differ, so nothing outside
    /// this module should assume a single stride.
    pub fn main_cell(&self) -> i32 {
        match self.axis {
            Axis::X => self.cell_w,
            Axis::Y => self.cell_h,
        }
    }

    pub fn cross_cell(&self) -> i32 {
        match self.axis {
            Axis::X => self.cell_h,
            Axis::Y => self.cell_w,
        }
    }

    /// Distance between successive cells' origins. Horizontally this is
    /// reduced by `overlap_x` (see there); vertically it never is.
    pub fn main_stride(&self) -> i32 {
        match self.axis {
            Axis::X => self.cell_w + self.spacing - self.overlap_x,
            Axis::Y => self.cell_h + self.spacing,
        }
    }

    pub fn cross_stride(&self) -> i32 {
        match self.axis {
            Axis::X => self.cell_h + self.spacing,
            Axis::Y => self.cell_w + self.spacing - self.overlap_x,
        }
    }

    /// Items per line across the scroll axis: 1 for strips, `cols` for the
    /// grid.
    fn per_line(&self) -> i32 {
        match self.axis {
            Axis::X => 1,
            Axis::Y => self.cols,
        }
    }

    /// Number of lines (columns for X strips, rows otherwise) that `n`
    /// entries occupy along the scroll axis.
    fn lines(&self, n: usize) -> i32 {
        let n = n as i32;
        (n + self.per_line() - 1) / self.per_line()
    }

    /// Length of the visible window along the scroll axis.
    pub fn view_len(&self) -> i32 {
        match self.axis {
            Axis::X => self.panel_w,
            Axis::Y => self.panel_h,
        }
    }

    /// Length of one full lap of the strip, in content pixels.
    pub fn period(&self, n: usize) -> f64 {
        n as f64 * self.main_stride() as f64
    }

    /// Does the strip loop endlessly right now? Only an eligible layout
    /// (`loopable`) with enough entries that no cell would ever be on screen
    /// twice: at least `cols + 2` of them, and a lap at least as long as the
    /// window plus one cell (padding and the grown selection included).
    /// Decided from the current `n`, because searching changes it.
    pub fn loops(&self, n: usize) -> bool {
        self.loopable
            && n >= self.cols as usize + 2
            && self.period(n) >= (self.view_len() + self.main_cell()) as f64
    }

    /// Content-space start of the copy of cell `pos` (of `n`) that is nearest
    /// the middle of the window when scrolled to `scroll`. Moving `scroll`
    /// by `e` moves every returned origin by `-e`, except that a cell hops
    /// by one lap when it is at least half a lap from the middle, which is
    /// always outside the window (see `loops`), so the hop never shows.
    pub fn wrapped_main(&self, pos: usize, n: usize, scroll: f64) -> f64 {
        let origin = self.cell_origin(pos).0;
        let period = self.period(n);
        if n == 0 || period <= 0.0 {
            return origin;
        }
        let mid = scroll + self.view_len() as f64 / 2.0;
        let centre = origin + self.main_cell() as f64 / 2.0;
        origin + ((mid - centre) / period).round() * period
    }

    /// The unwrapped scroll that centres the copy of `pos` nearest to where
    /// the strip currently is (`from`), i.e. the shortest way round.
    pub fn loop_scroll_to(&self, pos: usize, n: usize, from: f64) -> f64 {
        self.wrapped_main(pos, n, from) + self.main_cell() as f64 / 2.0 - self.view_len() as f64 / 2.0
    }

    /// The scroll offset a freshly opened picker should start at so cell
    /// `pos` (of `n`) is on screen. In a strip the cell is centred in the
    /// panel; in a multi-row grid its row is brought to the top instead,
    /// since centring would leave the rows half-scrolled. Always within the
    /// scrollable range, so the first cells open at 0 and the last ones at
    /// the far end rather than past it.
    pub fn scroll_to_show(&self, pos: usize, n: usize) -> f64 {
        if self.loops(n) {
            // No ends to stop at: the cell is simply centred.
            return self.cell_origin(pos).0 + self.main_cell() as f64 / 2.0 - self.view_len() as f64 / 2.0;
        }
        let start = self.cell_origin(pos).0;
        let target = if self.cols > 1 && self.rows > 1 {
            start - self.padding as f64
        } else {
            start + self.main_cell() as f64 / 2.0 - self.view_len() as f64 / 2.0
        };
        target.clamp(0.0, self.max_scroll(n))
    }

    pub fn max_scroll(&self, n: usize) -> f64 {
        let lines = self.lines(n);
        let content = if lines == 0 { 2 * self.padding } else { 2 * self.padding + self.main_cell() + (lines - 1) * self.main_stride() };
        (content - self.view_len()).max(0) as f64
    }

    /// Content-space `(main, cross)` of the top-left of cell `pos`. `main`
    /// runs along the scroll axis and is *not* yet scrolled.
    pub fn cell_origin(&self, pos: usize) -> (f64, f64) {
        let pos = pos as i32;
        let (line, col) = match self.axis {
            Axis::X => (pos, 0),
            Axis::Y => (pos / self.cols, pos % self.cols),
        };
        (
            (self.padding + line * self.main_stride()) as f64,
            (self.padding + col * self.cross_stride()) as f64,
        )
    }

    /// Panel-local `(x, y)` of a content-space `(main, cross)` point after
    /// subtracting `scroll`.
    pub fn to_panel(&self, main: f64, cross: f64, scroll: f64) -> (f64, f64) {
        match self.axis {
            Axis::X => (main - scroll, cross),
            Axis::Y => (cross, main - scroll),
        }
    }

    /// Hit test in panel-local coordinates. Returns a position within the
    /// filtered list. Where neighbouring boxes overlap (parallelograms) this
    /// is only the first candidate: use `cells_at` and test the shape.
    #[allow(dead_code)] // the picker uses `cells_at`; this is the plain form the tests use
    pub fn cell_at(&self, x: f64, y: f64, scroll: f64, n: usize) -> Option<usize> {
        self.cells_at(x, y, scroll, n).into_iter().flatten().next()
    }

    /// Every cell whose *box* contains the panel-local point, nearest first --
    /// at most two, and two only where boxes overlap (parallelograms), in
    /// which case the point's shape decides which one it is really on.
    pub fn cells_at(&self, x: f64, y: f64, scroll: f64, n: usize) -> [Option<usize>; 2] {
        if self.loops(n) {
            // Slots repeat every `n`: find the slot(s) under the point in
            // unwrapped content space, then fold them back into the list.
            let (main, cross) = (x + scroll - self.padding as f64, y - self.padding as f64);
            if cross < 0.0 || cross >= self.cross_cell() as f64 {
                return [None, None];
            }
            let (stride, cell) = (self.main_stride() as f64, self.main_cell() as f64);
            let k = (main / stride).floor();
            let mut found = [None, None];
            let mut count = 0;
            for slot in [k, k - 1.0] {
                if main - slot * stride >= 0.0 && main - slot * stride < cell && count < 2 {
                    found[count] = Some((slot as i64).rem_euclid(n as i64) as usize);
                    count += 1;
                }
            }
            return found;
        }
        let (main, cross) = match self.axis {
            Axis::X => (x + scroll, y),
            Axis::Y => (y + scroll, x),
        };
        let (main, cross) = (main - self.padding as f64, cross - self.padding as f64);
        if main < 0.0 || cross < 0.0 {
            return [None, None];
        }
        // Indices along one direction whose box holds `offset`: the one the
        // stride lands on, plus its predecessor when the boxes overlap.
        let along = |offset: f64, stride: i32, cell: i32| -> [Option<i32>; 2] {
            let (stride, cell) = (stride as f64, cell as f64);
            let k = (offset / stride).floor();
            let mut out = [None, None];
            if offset - k * stride < cell {
                out[0] = Some(k as i32);
            }
            if cell > stride && k >= 1.0 && offset - (k - 1.0) * stride < cell {
                out[1] = Some(k as i32 - 1);
            }
            out
        };
        let lines = along(main, self.main_stride(), self.main_cell());
        let cols = along(cross, self.cross_stride(), self.cross_cell());

        let mut found = [None, None];
        let mut count = 0;
        for line in lines.into_iter().flatten() {
            for col in cols.into_iter().flatten() {
                let pos = match self.axis {
                    Axis::X if col == 0 => line,
                    Axis::Y if col < self.cols => line * self.cols + col,
                    _ => continue,
                };
                if (pos as usize) < n && count < 2 {
                    found[count] = Some(pos as usize);
                    count += 1;
                }
            }
        }
        found
    }

    /// Step for an arrow key, in list positions. Grids move a whole row for
    /// up/down; strips treat every arrow as "previous"/"next".
    pub fn key_step(&self, dir: ArrowDir) -> i32 {
        match (self.position, dir) {
            (_, ArrowDir::Left) => -1,
            (_, ArrowDir::Right) => 1,
            // A centered grid moves a whole row; a single centered row is a
            // strip, where up and down step like left and right.
            (Position::Center, ArrowDir::Up) if self.axis == Axis::Y => -self.cols,
            (Position::Center, ArrowDir::Down) if self.axis == Axis::Y => self.cols,
            (_, ArrowDir::Up) => -1,
            (_, ArrowDir::Down) => 1,
        }
    }

    /// How far the group is displaced from its resting place while sliding.
    /// `hidden` is 0.0 when fully shown and 1.0 when fully off-screen. The
    /// travel always ends with the group entirely outside the surface, i.e.
    /// past the screen edge it is anchored to.
    pub fn slide_offset(&self, hidden: f64) -> (i32, i32) {
        let h = hidden.clamp(0.0, 1.0);
        let r = |v: i32| (v as f64 * h).round() as i32;
        match self.position {
            Position::Right => (r(self.surf_w - self.group_x), 0),
            Position::Left => (-r(self.group_x + self.group_w), 0),
            Position::Top => (0, -r(self.group_y + self.group_h)),
            Position::Bottom => (0, r(self.surf_h - self.group_y)),
            Position::Center => (0, 0),
        }
    }

    /// Edge positions slide; the centered grid pops (scale + fade) instead,
    /// since it has no edge to come from.
    pub fn slides(&self) -> bool {
        self.position != Position::Center
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrowDir {
    Left,
    Right,
    Up,
    Down,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(pos: Position) -> Theme {
        Theme { position: pos, ..Theme::default() }
    }

    #[test]
    fn strips_and_grid_get_the_expected_shape() {
        let t = theme(Position::Bottom);
        let l = Layout::new(&t, None);
        assert_eq!((l.cols, l.rows), (3, 1));
        assert_eq!(l.panel_w, 2 * 10 + 3 * 350 + 2 * 15);
        assert_eq!(l.panel_h, 370);

        let l = Layout::new(&theme(Position::Right), None);
        assert_eq!((l.cols, l.rows), (1, 3));
        assert_eq!(l.panel_w, 370);

        let l = Layout::new(&theme(Position::Center), None);
        assert_eq!((l.cols, l.rows), (2, 2));
    }

    #[test]
    fn pill_sits_under_the_panel_except_on_bottom() {
        for pos in [Position::Top, Position::Left, Position::Right, Position::Center] {
            let t = theme(pos);
            let l = Layout::new(&t, None);
            assert_eq!(l.panel_y, 0, "{pos:?}");
            assert_eq!(l.pill_y, l.panel_h + t.search_bar_gap, "{pos:?}");
            assert_eq!(l.group_h, l.pill_y + l.pill_h, "{pos:?}");
        }
        // Bottom: pill above, panel flush with the screen-edge side.
        let t = theme(Position::Bottom);
        let l = Layout::new(&t, None);
        assert_eq!(l.pill_y, 0);
        assert_eq!(l.panel_y, l.pill_h + t.search_bar_gap);
        assert_eq!(l.group_h, l.panel_y + l.panel_h);
    }

    #[test]
    fn pill_is_centered_and_inside_the_group_everywhere() {
        for pos in [Position::Top, Position::Bottom, Position::Left, Position::Right, Position::Center] {
            let l = Layout::new(&theme(pos), None);
            assert!(l.pill_x >= 0 && l.pill_x + l.pill_w <= l.group_w, "{pos:?}");
            assert_eq!(l.pill_x, (l.group_w - l.pill_w) / 2, "pill is centered, {pos:?}");
            // pill and panel never overlap
            let (p0, p1) = (l.pill_y, l.pill_y + l.pill_h);
            let (a0, a1) = (l.panel_y, l.panel_y + l.panel_h);
            assert!(p1 <= a0 || a1 <= p0, "{pos:?}");
        }
    }

    #[test]
    fn counts_shrink_to_fit_the_screen() {
        // 1080p with the default 350px icons: three rows plus the pill don't
        // fit vertically, so the side strips drop to what does.
        let l = Layout::new(&theme(Position::Left), Some((1920, 1080)));
        let t = theme(Position::Left);
        assert!(l.rows < 3);
        assert!(l.group_h + 2 * t.edge_margin <= 1080);
        // Never below one cell, even on an absurdly small screen.
        let l = Layout::new(&theme(Position::Center), Some((100, 100)));
        assert_eq!((l.cols, l.rows), (1, 1));
    }

    #[test]
    fn surface_is_anchored_to_the_matching_edge_only() {
        let e = |p| Layout::new(&theme(p), None).edges;
        assert_eq!(e(Position::Right), Edges { right: true, ..Edges::default() });
        assert_eq!(e(Position::Left), Edges { left: true, ..Edges::default() });
        assert_eq!(e(Position::Top), Edges { top: true, ..Edges::default() });
        assert_eq!(e(Position::Bottom), Edges { bottom: true, ..Edges::default() });
        assert_eq!(e(Position::Center), Edges::default());
    }

    #[test]
    fn margin_is_on_the_screen_side_of_the_group() {
        let t = theme(Position::Right);
        let l = Layout::new(&t, None);
        assert_eq!(l.surf_w, l.group_w + t.edge_margin);
        assert_eq!(l.group_x, 0, "group hugs the inner side, margin on the right");
        let l = Layout::new(&theme(Position::Left), None);
        assert_eq!(l.group_x, t.edge_margin);
        let l = Layout::new(&theme(Position::Top), None);
        assert_eq!(l.group_y, t.edge_margin);
        let l = Layout::new(&theme(Position::Bottom), None);
        assert_eq!(l.group_y, 0);
        assert_eq!(l.surf_h, l.group_h + t.edge_margin);
    }

    #[test]
    fn sliding_ends_fully_outside_the_surface() {
        for pos in [Position::Top, Position::Bottom, Position::Left, Position::Right] {
            let l = Layout::new(&theme(pos), None);
            assert_eq!(l.slide_offset(0.0), (0, 0), "{pos:?}");
            let (dx, dy) = l.slide_offset(1.0);
            let (x0, y0) = (l.group_x + dx, l.group_y + dy);
            let outside = x0 >= l.surf_w || x0 + l.group_w <= 0 || y0 >= l.surf_h || y0 + l.group_h <= 0;
            assert!(outside, "{pos:?}: group still visible at hidden=1.0");
        }
        let l = Layout::new(&theme(Position::Center), None);
        assert_eq!(l.slide_offset(1.0), (0, 0));
        assert!(!l.slides());
    }

    #[test]
    fn slides_from_the_right_edge_direction() {
        let r = Layout::new(&theme(Position::Right), None).slide_offset(0.5);
        let l = Layout::new(&theme(Position::Left), None).slide_offset(0.5);
        let t = Layout::new(&theme(Position::Top), None).slide_offset(0.5);
        let b = Layout::new(&theme(Position::Bottom), None).slide_offset(0.5);
        assert!(r.0 > 0 && r.1 == 0);
        assert!(l.0 < 0 && l.1 == 0);
        assert!(t.1 < 0 && t.0 == 0);
        assert!(b.1 > 0 && b.0 == 0);
    }

    #[test]
    fn cell_origins_follow_the_axis() {
        let l = Layout::new(&theme(Position::Bottom), None);
        assert_eq!(l.cell_origin(0), (10.0, 10.0));
        assert_eq!(l.cell_origin(2), (10.0 + 2.0 * 365.0, 10.0));
        let l = Layout::new(&theme(Position::Right), None);
        assert_eq!(l.cell_origin(2), (10.0 + 2.0 * 365.0, 10.0), "main = y, cross = x");
        let l = Layout::new(&theme(Position::Center), None);
        assert_eq!(l.cell_origin(3), (10.0 + 365.0, 10.0 + 365.0), "row 1, col 1");
    }

    #[test]
    fn hit_testing_round_trips_every_cell() {
        for pos in [Position::Bottom, Position::Right, Position::Center] {
            let l = Layout::new(&theme(pos), None);
            let n = 4;
            for p in 0..n {
                let (m, c) = l.cell_origin(p);
                let (x, y) = l.to_panel(m, c, 0.0);
                let (mx, my) = (l.cell_w as f64 / 2.0, l.cell_h as f64 / 2.0);
                assert_eq!(l.cell_at(x + mx, y + my, 0.0, n), Some(p), "{pos:?} cell {p}");
                assert_eq!(l.cell_at(x - 1.0, y + my, 0.0, n).filter(|&q| q == p), None, "{pos:?} just outside");
            }
            assert_eq!(l.cell_at(1.0, 1.0, 0.0, n), None, "padding corner is no cell");
        }
    }

    #[test]
    fn hit_testing_ignores_missing_cells_in_a_partial_last_row() {
        let l = Layout::new(&theme(Position::Center), None);
        // 3 entries in a 2-wide grid: the bottom-right slot is empty.
        let (m, c) = l.cell_origin(3);
        let (x, y) = l.to_panel(m, c, 0.0);
        assert_eq!(l.cell_at(x + 5.0, y + 5.0, 0.0, 3), None);
    }

    #[test]
    fn scroll_range_covers_the_overflow_only() {
        let l = Layout::new(&theme(Position::Bottom), None);
        assert_eq!(l.max_scroll(3), 0.0, "exactly what's visible");
        assert_eq!(l.max_scroll(1), 0.0);
        assert_eq!(l.max_scroll(4), 365.0, "one extra cell");
        let l = Layout::new(&theme(Position::Center), None);
        assert_eq!(l.max_scroll(4), 0.0, "a full 2x2 needs no scroll");
        assert_eq!(l.max_scroll(5), 365.0, "a fifth entry adds a row");
    }

    fn widescreen(pos: Position) -> Theme {
        Theme { position: pos, thumb_aspect: 16.0 / 9.0, ..Theme::default() }
    }

    #[test]
    fn widescreen_cells_keep_the_long_side_at_icon_size() {
        let t = widescreen(Position::Center);
        assert_eq!(t.cell_size(), (350, 197));
        let portrait = Theme { thumb_aspect: 9.0 / 16.0, ..Theme::default() };
        assert_eq!(portrait.cell_size(), (197, 350));
        assert_eq!(Theme::default().cell_size(), (350, 350), "square by default");
    }

    #[test]
    fn panel_size_follows_each_axis_own_cell_size() {
        let l = Layout::new(&widescreen(Position::Center), None);
        assert_eq!(l.panel_w, 2 * 10 + 2 * 350 + 15);
        assert_eq!(l.panel_h, 2 * 10 + 2 * 197 + 15);
    }

    #[test]
    fn strips_scroll_by_the_cell_length_along_their_axis() {
        // Horizontal strip: main axis is x, so the pitch is width + spacing.
        let l = Layout::new(&widescreen(Position::Bottom), None);
        assert_eq!((l.main_cell(), l.cross_cell()), (350, 197));
        assert_eq!(l.cell_origin(2), (10.0 + 2.0 * 365.0, 10.0));
        assert_eq!(l.max_scroll(4), 365.0);
        // Vertical strip: main axis is y, so the pitch is height + spacing.
        let l = Layout::new(&widescreen(Position::Right), None);
        assert_eq!((l.main_cell(), l.cross_cell()), (197, 350));
        assert_eq!(l.cell_origin(2), (10.0 + 2.0 * 212.0, 10.0));
        assert_eq!(l.max_scroll(4), 212.0);
    }

    #[test]
    fn hit_testing_round_trips_with_non_square_cells() {
        for pos in [Position::Bottom, Position::Right, Position::Center] {
            let l = Layout::new(&widescreen(pos), None);
            for p in 0..4 {
                let (m, c) = l.cell_origin(p);
                let (x, y) = l.to_panel(m, c, 0.0);
                let (w, h) = (l.cell_w as f64, l.cell_h as f64);
                assert_eq!(l.cell_at(x + w / 2.0, y + h / 2.0, 0.0, 4), Some(p), "{pos:?} cell {p}");
                // Past the short side but inside the long side's extent: a gap.
                assert_ne!(l.cell_at(x + w / 2.0, y + h + 2.0, 0.0, 4), Some(p), "{pos:?} below cell {p}");
            }
        }
    }

    #[test]
    fn fitting_to_the_screen_uses_each_dimension_separately() {
        // 16:9 cells are shorter than they are wide, so more rows fit than
        // square cells would allow on the same screen.
        let square = Layout::new(&Theme { position: Position::Left, visible_items: 8, ..Theme::default() }, Some((1920, 1080)));
        let wide = Layout::new(&Theme { position: Position::Left, visible_items: 8, thumb_aspect: 16.0 / 9.0, ..Theme::default() }, Some((1920, 1080)));
        assert!(wide.rows > square.rows, "{} vs {}", wide.rows, square.rows);
        assert!(wide.group_h + 2 * 16 <= 1080);
    }

    #[test]
    fn padding_makes_room_for_the_grown_selection() {
        // Default look: growth (7) + ring (3) already equals the padding of 10.
        assert_eq!(Theme::default().selection_reach(), 10);
        assert_eq!(Layout::new(&theme(Position::Center), None).padding, 10);

        // A bigger zoom would poke past the panel edge, so the padding grows.
        let big = Theme { select_scale: 1.10, ..Theme::default() };
        let reach = big.selection_reach();
        assert_eq!(reach, 18 + 3);
        let l = Layout::new(&big, None);
        assert_eq!(l.padding, reach);
        assert_eq!(l.panel_w, 2 * reach + 2 * 350 + 15, "panel is sized from the raised padding");
        assert_eq!(l.cell_origin(0), (reach as f64, reach as f64));

        // No zoom, no ring: the configured padding is respected as written.
        let flat = Theme { select_scale: 1.0, highlight_border_width: 0, padding: 4, ..Theme::default() };
        assert_eq!(Layout::new(&flat, None).padding, 4);
    }

    #[test]
    fn preselect_centres_a_strip_cell_and_clamps_at_the_ends() {
        // Three visible items, twenty entries, horizontal strip.
        let l = Layout::new(&theme(Position::Bottom), None);
        let n = 20;
        assert_eq!(l.scroll_to_show(0, n), 0.0, "the first cell needs no scroll");
        assert_eq!(l.scroll_to_show(1, n), 0.0, "still fully in view without scrolling");
        let mid = l.scroll_to_show(10, n);
        let cell_start = l.cell_origin(10).0;
        let centre = cell_start + l.main_cell() as f64 / 2.0 - mid;
        assert!((centre - l.view_len() as f64 / 2.0).abs() < 1e-9, "centred in the panel");
        assert_eq!(l.scroll_to_show(n - 1, n), l.max_scroll(n), "the last cell stops at the far end");
        assert!(l.scroll_to_show(n - 2, n) <= l.max_scroll(n));
    }

    #[test]
    fn preselect_in_a_grid_brings_the_row_to_the_top() {
        let l = Layout::new(&theme(Position::Center), None);
        assert!(l.cols > 1 && l.rows > 1);
        let n = 40;
        let pos = 9; // somewhere in the middle of the list
        let s = l.scroll_to_show(pos, n);
        let (main, _) = l.cell_origin(pos);
        assert!((main - s - l.padding as f64).abs() < 1e-9, "the cell's row sits at the top of the panel");
        assert_eq!(l.scroll_to_show(0, n), 0.0);
        assert_eq!(l.scroll_to_show(n - 1, n), l.max_scroll(n));
    }

    #[test]
    fn preselect_never_asks_for_a_scroll_outside_the_range() {
        for pos_kind in [Position::Top, Position::Right, Position::Center] {
            let l = Layout::new(&theme(pos_kind), None);
            for n in [1usize, 2, 3, 7, 50] {
                for p in 0..n {
                    let s = l.scroll_to_show(p, n);
                    assert!(s >= 0.0 && s <= l.max_scroll(n), "{pos_kind:?} n={n} p={p}: {s}");
                }
            }
        }
    }

    // ---- a centered single row is a strip ----

    fn centered(cols: i32, rows: i32) -> Theme {
        Theme { position: Position::Center, grid_columns: cols, grid_rows: rows, ..Theme::default() }
    }

    #[test]
    fn a_centered_single_row_scrolls_horizontally_like_a_strip() {
        for cols in [1, 3, 5] {
            let l = Layout::new(&centered(cols, 1), None);
            assert_eq!(l.axis, Axis::X, "{cols} columns, one row");
            // Cells run left to right one stride apart, all on the same row.
            for p in 0..6usize {
                let (main, cross) = l.cell_origin(p);
                assert_eq!(main, (l.padding + p as i32 * l.main_stride()) as f64);
                assert_eq!(cross, l.padding as f64);
            }
            // Far more entries than columns: the rest are reachable by scrolling.
            assert!(l.max_scroll(30) > 0.0 || cols >= 30);
        }
        // More than one row is still a grid that scrolls by rows.
        assert_eq!(Layout::new(&centered(3, 2), None).axis, Axis::Y);
        assert_eq!(Layout::new(&centered(1, 4), None).axis, Axis::Y);
    }

    #[test]
    fn a_centered_single_row_scrolls_cell_by_cell_not_row_by_row() {
        let l = Layout::new(&centered(3, 1), None);
        let n = 20;
        // Keeping cell 10 in view scrolls by roughly one cell per step, so
        // neighbouring cells are never skipped over a whole row at a time.
        let a = l.scroll_to_show(9, n);
        let b = l.scroll_to_show(10, n);
        assert!((b - a - l.main_stride() as f64).abs() < 1e-9, "one cell's pitch per step, got {}", b - a);
        // And it is centred, like any strip.
        let centre = l.cell_origin(10).0 + l.main_cell() as f64 / 2.0 - b;
        assert!((centre - l.view_len() as f64 / 2.0).abs() < 1e-9);
    }

    #[test]
    fn up_and_down_step_like_left_and_right_in_a_centered_strip() {
        let strip = Layout::new(&centered(4, 1), None);
        assert_eq!(strip.key_step(ArrowDir::Up), -1);
        assert_eq!(strip.key_step(ArrowDir::Down), 1);
        assert_eq!(strip.key_step(ArrowDir::Left), -1);
        assert_eq!(strip.key_step(ArrowDir::Right), 1);
        // A real grid still jumps a whole row.
        let grid = Layout::new(&centered(4, 2), None);
        assert_eq!(grid.key_step(ArrowDir::Up), -4);
        assert_eq!(grid.key_step(ArrowDir::Down), 4);
    }

    #[test]
    fn a_centered_single_row_is_hit_tested_along_x() {
        let l = Layout::new(&centered(3, 1), None);
        let n = 10;
        for p in 0..3usize {
            let (m, c) = l.cell_origin(p);
            let (x, y) = l.to_panel(m, c, 0.0);
            let (cx, cy) = (x + l.cell_w as f64 / 2.0, y + l.cell_h as f64 / 2.0);
            assert_eq!(l.cell_at(cx, cy, 0.0, n), Some(p));
            // Scrolled one stride along, the same screen point lands one cell further on.
            assert_eq!(l.cell_at(cx, cy, l.main_stride() as f64, n), Some(p + 1));
        }
    }

    #[test]
    fn a_centered_single_row_that_only_just_fits_is_clamped_by_the_screen() {
        // Ask for ten columns on a 1920-wide screen: it must still fit.
        let l = Layout::new(&centered(10, 1), Some((1920, 1080)));
        assert_eq!(l.axis, Axis::X);
        assert!(l.cols < 10 && l.panel_w + 2 * 16 <= 1920);
    }

    // ---- parallelograms nest ----

    fn para(spacing: i32, skew: f64, pos: Position) -> Theme {
        Theme {
            position: pos,
            spacing,
            thumb_aspect: 16.0 / 9.0,
            thumb_shape: crate::shape::ShapeKind::Parallelogram,
            thumb_skew: skew,
            corner_radius: 0,
            ..Theme::default()
        }
    }

    /// Horizontal distance, at `y` (cell-local, from the box centre), between
    /// the right edge of one cell's shape and the left edge of the next's.
    fn gap_between_neighbours(l: &Layout, skew: f64, y: f64) -> f64 {
        use crate::shape::{Shape, ShapeKind};
        let (w, h) = (l.cell_w as f64, l.cell_h as f64);
        let g = Shape { kind: ShapeKind::Parallelogram, radius: 0.0, skew_deg: skew }.geometry(w, h);
        let (mut left, mut right) = (f64::MAX, f64::MIN);
        let mut x = -w / 2.0;
        while x < w / 2.0 {
            if g.sdf(x, y) <= 0.0 {
                left = left.min(x);
                right = right.max(x);
            }
            x += 0.02;
        }
        // Next cell starts one stride later.
        (left + l.main_stride() as f64) - right
    }

    #[test]
    fn neighbouring_parallelograms_are_spacing_apart_not_spacing_plus_lean() {
        for (spacing, skew) in [(0, 12.0), (0, -12.0), (8, 12.0), (20, 25.0), (0, 30.0)] {
            let l = Layout::new(&para(spacing, skew, Position::Bottom), None);
            assert!(l.overlap_x > 0);
            for y in [-60.0, 0.0, 60.0] {
                let gap = gap_between_neighbours(&l, skew, y);
                // Within the one pixel lost to rounding the lean down.
                assert!((gap - spacing as f64).abs() < 1.05 && gap >= spacing as f64 - 0.05, "spacing {spacing} skew {skew} y {y}: gap {gap}");
            }
        }
    }

    #[test]
    fn zero_spacing_parallelograms_touch_instead_of_leaving_a_lean_sized_gap() {
        let l = Layout::new(&para(0, 12.0, Position::Bottom), None);
        // The old packing left cell_h * tan(12) = ~42px between them.
        assert!(gap_between_neighbours(&l, 12.0, 0.0) < 1.05);
        assert!(l.main_stride() < l.cell_w, "stride {} is tighter than the box {}", l.main_stride(), l.cell_w);
        assert_eq!(l.main_stride(), l.cell_w - l.overlap_x);
    }

    #[test]
    fn other_shapes_keep_plain_grid_packing() {
        for kind in [crate::shape::ShapeKind::Rounded, crate::shape::ShapeKind::Ellipse, crate::shape::ShapeKind::Squircle] {
            let l = Layout::new(&Theme { thumb_shape: kind, thumb_skew: 40.0, ..Theme::default() }, None);
            assert_eq!(l.overlap_x, 0, "{kind:?}");
            assert_eq!(l.main_stride(), l.main_cell() + l.spacing);
        }
    }

    #[test]
    fn nested_cells_shrink_the_panel_and_extend_the_fit() {
        let flat = Layout::new(&Theme { position: Position::Bottom, thumb_aspect: 16.0 / 9.0, ..Theme::default() }, None);
        let nest = Layout::new(&para(15, 12.0, Position::Bottom), None);
        assert_eq!(nest.panel_w, 2 * nest.padding + nest.cell_w + (nest.cols - 1) * nest.main_stride());
        assert!(nest.panel_w < flat.panel_w, "nesting makes the same number of cells narrower");
        // Vertical packing is unaffected by the lean.
        let v = Layout::new(&para(15, 12.0, Position::Right), None);
        assert_eq!(v.main_stride(), v.cell_h + 15);
        // On a real screen, nested cells fit more per row.
        let screen = Some((1920, 1080));
        let a = Layout::new(&Theme { visible_items: 20, ..para(15, 12.0, Position::Bottom) }, screen);
        let b = Layout::new(&Theme { visible_items: 20, position: Position::Bottom, thumb_aspect: 16.0 / 9.0, ..Theme::default() }, screen);
        assert!(a.cols >= b.cols, "{} vs {}", a.cols, b.cols);
    }

    #[test]
    fn max_scroll_uses_the_nested_stride() {
        let l = Layout::new(&para(0, 12.0, Position::Bottom), None);
        let n = 10usize;
        let content = 2 * l.padding + l.cell_w + (n as i32 - 1) * l.main_stride();
        assert_eq!(l.max_scroll(n), (content - l.view_len()) as f64);
        assert_eq!(l.max_scroll(0), 0.0);
    }

    #[test]
    fn overlapping_boxes_yield_both_candidates_and_a_single_cell_elsewhere() {
        let l = Layout::new(&para(0, 12.0, Position::Bottom), None);
        let n = 6;
        // Inside the strip of overlap between cell 1's right side and cell 2's left side.
        let x = (l.padding + 2 * l.main_stride()) as f64 + l.overlap_x as f64 / 2.0;
        let y = l.padding as f64 + l.cell_h as f64 / 2.0;
        let both = l.cells_at(x, y, 0.0, n);
        assert_eq!(both, [Some(2), Some(1)], "nearest first");
        // Well inside one cell: only that one.
        let x = (l.padding + 2 * l.main_stride()) as f64 + l.cell_w as f64 / 2.0;
        assert_eq!(l.cells_at(x, y, 0.0, n), [Some(2), None]);
        // Plain grid packing never produces a second candidate.
        let flat = Layout::new(&theme(Position::Bottom), None);
        let x = (flat.padding + flat.main_stride()) as f64 + 5.0;
        assert_eq!(flat.cells_at(x, flat.padding as f64 + 5.0, 0.0, 6)[1], None);
    }

    #[test]
    fn hit_test_round_trips_for_nested_parallelograms_in_every_position() {
        use crate::shape::{Shape, ShapeKind};
        for pos in [Position::Bottom, Position::Right, Position::Center] {
            let l = Layout::new(&para(6, 14.0, pos), None);
            let n = 8;
            let shape = Shape { kind: ShapeKind::Parallelogram, radius: 0.0, skew_deg: 14.0 };
            let mask = shape.mask(l.cell_w, l.cell_h);
            let visible = (l.cols * l.rows) as usize;
            for p in 0..visible.min(n) {
                let (m, c) = l.cell_origin(p);
                let (fx, fy) = l.to_panel(m, c, 0.0);
                // The centre of every cell resolves to that cell once the shape is consulted.
                let (cx, cy) = (fx + l.cell_w as f64 / 2.0, fy + l.cell_h as f64 / 2.0);
                let hit = l.cells_at(cx, cy, 0.0, n).into_iter().flatten().find(|&q| {
                    let (m, c) = l.cell_origin(q);
                    let (qx, qy) = l.to_panel(m, c, 0.0);
                    let (lx, ly) = ((cx - qx).floor() as i32, (cy - qy).floor() as i32);
                    lx >= 0 && ly >= 0 && lx < l.cell_w && ly < l.cell_h && mask[(ly * l.cell_w + lx) as usize] >= 128
                });
                assert_eq!(hit, Some(p), "{pos:?} cell {p}");
            }
        }
    }

    // ---- carousel and stack stages ----

    fn viewed(kind: ViewKind, pos: Position) -> Theme {
        Theme { view: kind, position: pos, thumb_aspect: 3.0 / 4.0, icon_size: 320, ..Theme::default() }
    }

    #[test]
    fn the_flat_view_is_untouched_by_the_view_machinery() {
        let l = Layout::new(&Theme::default(), None);
        assert_eq!(l.view.kind, ViewKind::Flat);
        assert_eq!(l.view_origin, (0.0, 0.0));
        assert_eq!(l.panel_w, 2 * l.padding + l.cell_w + (l.cols - 1) * l.main_stride());
    }

    #[test]
    fn a_carousel_stage_is_sized_from_the_cards_it_shows() {
        let t = viewed(ViewKind::Carousel, Position::Center);
        let l = Layout::new(&t, None);
        let e = t.view_params().extent(l.cell_w as f64, l.cell_h as f64);
        assert_eq!(l.panel_w, (e.2 - e.0).ceil() as i32 + 2 * l.padding);
        assert_eq!(l.panel_h, (e.3 - e.1).ceil() as i32 + 2 * l.padding);
        assert_eq!(l.axis, Axis::X, "carousels run sideways");
        assert_eq!((l.cols, l.rows), (1, 1), "there is no grid in a view");
        assert!(l.panel_w > 2 * l.cell_w, "wide enough for the cards either side");
        assert!(l.pill_w <= l.panel_w);
    }

    #[test]
    fn a_stack_stage_is_tall_and_runs_up_and_down() {
        let t = viewed(ViewKind::Stack, Position::Center);
        let l = Layout::new(&t, None);
        assert_eq!(l.axis, Axis::Y);
        assert!(l.panel_h > l.cell_h + l.padding * 2, "room for the cards rising behind the front one");
        let e = t.view_params().extent(l.cell_w as f64, l.cell_h as f64);
        assert_eq!(l.panel_h, (e.3 - e.1).ceil() as i32 + 2 * l.padding);
    }

    #[test]
    fn the_cards_are_centred_in_their_stage_with_a_margin_all_round() {
        for kind in [ViewKind::Carousel, ViewKind::Stack] {
            let t = viewed(kind, Position::Center);
            let l = Layout::new(&t, None);
            let (x0, y0, x1, y1) = t.view_params().extent(l.cell_w as f64, l.cell_h as f64);
            let (ox, oy) = l.view_origin;
            let (left, right) = (x0 + ox, l.panel_w as f64 - (x1 + ox));
            let (top, bottom) = (y0 + oy, l.panel_h as f64 - (y1 + oy));
            for (a, b, what) in [(left, right, "left/right"), (top, bottom, "top/bottom")] {
                assert!((a - b).abs() < 1.0, "{kind:?} {what}: {a} vs {b}");
                assert!(a >= l.padding as f64 - 1.0, "{kind:?} {what}: margin {a} smaller than the padding");
            }
        }
    }

    #[test]
    fn views_show_fewer_cards_rather_than_overflow_the_screen() {
        // The stack's far cards converge, so its height grows slowly with the
        // card count (335px for one card, 475px for fifteen); it takes a
        // shorter screen to make it give way.
        for (kind, (sw, sh)) in [(ViewKind::Carousel, (700, 520)), (ViewKind::Stack, (700, 440))] {
            let t = Theme { view_visible: 15, ..viewed(kind, Position::Center) };
            let unbounded = Layout::new(&t, None);
            let fitted = Layout::new(&t, Some((sw, sh)));
            assert_eq!(unbounded.view.visible, 15, "no screen, no clamping");
            assert!(fitted.view.visible < 15, "{kind:?}: {} cards", fitted.view.visible);
            assert!(fitted.group_w + 2 * t.edge_margin <= sw, "{kind:?}: {}px wide", fitted.group_w);
            assert!(fitted.group_h + 2 * t.edge_margin <= sh, "{kind:?}: {}px tall", fitted.group_h);
            assert!(fitted.view.visible >= 1);
        }
        // A screen that already has room keeps every card.
        let roomy = Layout::new(&Theme { view_visible: 5, ..viewed(ViewKind::Carousel, Position::Center) }, Some((3840, 2160)));
        assert_eq!(roomy.view.visible, 5);
    }

    #[test]
    fn views_work_in_every_position() {
        for kind in [ViewKind::Carousel, ViewKind::Stack] {
            for pos in [Position::Top, Position::Bottom, Position::Left, Position::Right, Position::Center] {
                let l = Layout::new(&viewed(kind, pos), Some((1920, 1080)));
                assert!(l.panel_w > 0 && l.panel_h > 0 && l.group_w > 0, "{kind:?} {pos:?}");
                assert_eq!(l.slides(), pos != Position::Center, "{kind:?} {pos:?}: edge positions still slide");
            }
        }
    }

    #[test]
    fn up_and_down_step_by_one_card_in_both_views() {
        for kind in [ViewKind::Carousel, ViewKind::Stack] {
            let l = Layout::new(&viewed(kind, Position::Center), None);
            assert_eq!(l.key_step(ArrowDir::Up), -1, "{kind:?}");
            assert_eq!(l.key_step(ArrowDir::Down), 1, "{kind:?}");
            assert_eq!(l.key_step(ArrowDir::Left), -1, "{kind:?}");
            assert_eq!(l.key_step(ArrowDir::Right), 1, "{kind:?}");
        }
    }

    #[test]
    fn arrow_keys_map_per_layout() {
        let g = Layout::new(&theme(Position::Center), None);
        assert_eq!(g.key_step(ArrowDir::Down), 2);
        assert_eq!(g.key_step(ArrowDir::Up), -2);
        assert_eq!(g.key_step(ArrowDir::Right), 1);
        let s = Layout::new(&theme(Position::Right), None);
        assert_eq!(s.key_step(ArrowDir::Down), 1);
        assert_eq!(s.key_step(ArrowDir::Up), -1);
        assert_eq!(s.key_step(ArrowDir::Left), -1);
    }

    // ---- looping strip -------------------------------------------------

    fn looper(cols: i32, spacing: i32) -> Layout {
        let mut t = centered(cols, 1);
        t.spacing = spacing;
        Layout::new(&t, None)
    }

    #[test]
    fn only_a_centered_single_row_is_loopable() {
        assert!(looper(5, 10).loopable);
        assert!(!Layout::new(&centered(5, 2), None).loopable, "grids never loop");
        let mut t = centered(5, 1);
        t.position = Position::Top;
        assert!(!Layout::new(&t, None).loopable, "edge strips stay finite");
        let mut t = centered(5, 1);
        t.strip_loop = false;
        assert!(!Layout::new(&t, None).loopable, "strip_loop = false keeps the old behaviour");
    }

    #[test]
    fn looping_needs_cols_plus_two_entries() {
        let l = looper(5, 10);
        assert!(!l.loops(6), "n == cols + 1 stays finite");
        assert!(l.loops(40));
        assert!(!l.loops(0));
    }

    #[test]
    fn the_nearest_copy_is_chosen_symmetrically() {
        let l = looper(3, 0);
        let n = 20;
        let period = l.period(n);
        // Scrolled so cell 0 is centred, cell 0 itself is the nearest copy.
        let s0 = l.loop_scroll_to(0, n, 0.0);
        assert_eq!(l.wrapped_main(0, n, s0), l.cell_origin(0).0);
        // The last cell sits one step *left* of it, not a lap to the right.
        let last = l.wrapped_main(n - 1, n, s0);
        assert_eq!(last, l.cell_origin(0).0 - l.main_stride() as f64);
        // And the first sits one step right when the last is centred.
        let s_last = l.loop_scroll_to(n - 1, n, s0);
        assert_eq!(l.wrapped_main(0, n, s_last), l.cell_origin(n - 1).0 + l.main_stride() as f64 - period);
    }

    #[test]
    fn scrolling_never_shows_a_discontinuity() {
        let l = looper(4, 12);
        let n = 15;
        assert!(l.loops(n));
        let (vl, cell) = (l.view_len() as f64, l.main_cell() as f64);
        let mut s = -3000.0;
        while s < 3000.0 {
            let e = 1.0;
            for pos in 0..n {
                let (a, b) = (l.wrapped_main(pos, n, s), l.wrapped_main(pos, n, s + e));
                if (a - b).abs() > 1e-9 {
                    // A hop: only allowed while the cell is outside the window.
                    for (m, sc) in [(a, s), (b, s + e)] {
                        let x = m - sc;
                        assert!(x + cell <= 0.0 || x >= vl, "cell {pos} hopped while visible at x={x}");
                    }
                }
            }
            s += 7.3;
        }
    }

    #[test]
    fn a_copy_is_never_on_screen_twice() {
        let l = looper(4, 12);
        let n = 8;
        if !l.loops(n) {
            return;
        }
        let vl = l.view_len() as f64;
        for s in [0.0, 123.4, -999.0, 5000.0] {
            for pos in 0..n {
                let x = l.wrapped_main(pos, n, s) - s;
                let other = x + l.period(n);
                let other_l = x - l.period(n);
                for o in [other, other_l] {
                    assert!(o + l.main_cell() as f64 <= 0.0 || o >= vl);
                }
            }
        }
    }

    #[test]
    fn looping_hit_testing_round_trips_and_wraps() {
        let l = looper(4, 12);
        let n = 15;
        for scroll in [0.0, 77.0, -500.0, 4321.0] {
            for pos in 0..n {
                let main = l.wrapped_main(pos, n, scroll);
                let x = main - scroll + l.main_cell() as f64 / 2.0;
                if x < 0.0 || x >= l.panel_w as f64 {
                    continue;
                }
                let y = l.padding as f64 + l.cross_cell() as f64 / 2.0;
                assert_eq!(l.cell_at(x, y, scroll, n), Some(pos), "scroll {scroll} pos {pos}");
            }
        }
        // Left of the first cell at scroll 0 is the end of the list.
        assert_eq!(l.cell_at(l.padding as f64 + 1.0, l.padding as f64 + 1.0, -(l.main_stride() as f64), n), Some(n - 1));
    }

    #[test]
    fn preselect_centres_without_clamping_when_looping() {
        let l = looper(3, 10);
        let n = 20;
        assert!(l.loops(n));
        let first = l.scroll_to_show(0, n);
        assert!(first < 0.0, "cell 0 is centred, which is left of the start: {first}");
        let mid = l.cell_origin(10).0 + l.main_cell() as f64 / 2.0 - l.view_len() as f64 / 2.0;
        assert_eq!(l.scroll_to_show(10, n), mid);
    }

    #[test]
    fn a_short_list_is_left_finite() {
        let l = looper(5, 10);
        assert!(!l.loops(6));
        assert_eq!(l.scroll_to_show(0, 6), 0.0);
        assert!(l.max_scroll(6) >= 0.0);
    }
}
