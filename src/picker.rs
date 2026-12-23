//! Layer-shell wallpaper picker built on smithay-client-toolkit.
//!
//! This module's only job is to show the cached thumbnails and return the
//! filename the user chose (or `None` on Escape/close). Applying that choice
//! is somebody else's problem -- see `wallpaper.rs`.
//!
//! Compositing: the canvas is **premultiplied** BGRA, matching what a
//! `wl_shm` `Argb8888` buffer is defined to hold. Every shape is composited
//! "over" the canvas with its own coverage-scaled alpha, which is what makes
//! antialiased edges blend correctly instead of haloing.
//!
//! Render pacing: every redraw goes through `draw()`, which is the only
//! place that attaches a buffer, requests the next frame callback, and
//! commits. `frame_pending` guarantees at most one outstanding commit at a
//! time -- input handlers never draw directly, they just update state and
//! call `kick()`, which draws immediately *only if nothing is already in
//! flight*. Otherwise the pending frame callback's `tick()` picks up the
//! change on its own.
//!
//! Motion model: nothing snaps. Scroll position and the highlight ring are
//! both `Eased` values -- a logical target set instantly by input, and a
//! rendered value that chases it every frame via exponential smoothing. So is
//! each thumbnail's *selection level* (0 resting .. 1 selected): moving the
//! selection crossfades the dimming and growth of the old and new thumbnail
//! rather than flipping them. Touchpad/wheel momentum works by continuing to
//! nudge the *target* after input stops, decaying over time. Opening and
//! closing run a fixed-duration cubic-bezier ease (see `anim.rs`) whose
//! result `anim::group_transform` turns into a slide from the anchored edge,
//! a scale-and-fade pop, a fade, or nothing, per `open_style` / `close_style`.
//! Optionally the thumbnails also cascade in one after another
//! (`stagger_ms`). The picker doesn't actually return a result until the
//! closing animation finishes.
//!
//! Thumbnails: the cache holds each wallpaper at its own aspect ratio; at
//! startup it is fitted (cover or contain) to the configured cell and every
//! thumbnail shares one antialiased shape mask (`shape.rs`), so a thumbnail
//! can be a rounded rect, parallelogram, ellipse or squircle. The
//! selection ring is drawn from the same distance field, so it follows the
//! outline exactly.
//!
//! Views: `view = carousel | stack` replaces the grid with cards placed in 3D
//! (`view3d.rs`). The selection is a continuous, *unwrapped* position
//! (`view_pos`) eased like the scroll, so the list loops without ever sweeping
//! back across itself, and each frame every card is painted from its pose by
//! `blit_card`, which maps screen pixels back into the card through a
//! homography. Hover, momentum and the sliding ring don't exist there: the
//! wheel steps one card per notch, a click on a side card brings it to the
//! middle, and the selection frame is drawn on the card itself.
//!
//! Event loop: calloop drives the wayland queue with a dispatch timeout, so an
//! otherwise idle picker can wake itself -- today only to blink the search
//! cursor (see `anim::blink_lit`), which restarts on every keypress.
//!
//! Click-outside: after the initial probe the picker's own surface is only the
//! group plus its edge margin, so clicks elsewhere would reach the windows
//! underneath and never be seen. A second, fully transparent layer surface
//! the size of the output (`Dismiss`) sits behind it to catch them. It gets a
//! small buffer scaled up to cover the screen -- Wayland needs the *buffer*
//! size to be a multiple of the scale, hence `dismiss_buffer_scale` -- and the
//! picker waits for it to map before drawing so the stacking order (surfaces
//! on one layer stack in map order) puts the picker on top.
//!
//! Placement: see `layout.rs`. The surface is only as big as the picker
//! (plus the edge margin) and anchored to the chosen edge, so sliding is
//! just moving the rendered group inside that surface -- the compositor
//! clips it at the screen edge. The real output size is learned from a
//! first, full-screen-anchored configure (no buffer is attached for it, so
//! nothing is ever shown), after which the surface is resized and
//! re-anchored for good.

use crate::anim::{self, group_transform, Eased, GroupTransform, Stagger, Style};
use crate::config::Config;
use crate::font;
use crate::images::{thumb_path, Collection};
use crate::input;
use crate::layout::{ArrowDir, Axis, Layout};
use crate::shape::{Geometry, Shape};
use crate::text::TextEngine;
use crate::theme::{Fit, Theme};
use crate::view3d::{self, Homography, Quad, ViewKind};

use image::{imageops::FilterType, DynamicImage, RgbaImage};
use rayon::prelude::*;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RepeatInfo},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    reexports::{calloop::EventLoop, calloop_wayland_source::WaylandSource},
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::sorting::SortMode;
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

const MIN_VELOCITY: f64 = 4.0; // px/sec, below this momentum just stops
const MAX_VELOCITY: f64 = 6000.0; // px/sec, clamp for noisy/spiky input timestamps

// Keyboard repeat fallback (~25 repeats/sec after a 400ms delay) for when
// neither the config nor the compositor says otherwise. Wayland sends one
// press event per physical press and leaves repeating to the client.
const DEFAULT_REPEAT_DELAY_MS: u32 = 400;
const DEFAULT_REPEAT_RATE: u32 = 25;
/// Upper bound on repeats applied in one frame, so a stalled frame can't
/// turn into a burst of dozens of deletions.
const MAX_REPEATS_PER_FRAME: u32 = 8;
/// Search text is capped; nobody has a 500-character wallpaper name.
const MAX_SEARCH_CHARS: usize = 128;

/// How long to wait for the click-catching surface to appear before showing
/// the picker anyway (a compositor that never maps it mustn't block us).
const DISMISS_WAIT: Duration = Duration::from_millis(400);

const SEARCH_FONT_SCALE: i32 = 3; // each font pixel drawn as a SCALExSCALE block

enum AnimPhase {
    Opening,
    Idle,
    Closing,
}

/// A fully transparent surface the size of the output, kept behind the
/// picker. It exists only to receive the clicks that land outside the
/// picker (which would otherwise go to the windows underneath) so they can
/// close it.
struct Dismiss {
    layer: LayerSurface,
    pool: SlotPool,
    mapped: bool,
}

/// The buffer scale for the transparent click-catcher: the largest that
/// still lets a buffer 1/N the size cover the whole output. Wayland requires
/// the *buffer's* dimensions to be multiples of its scale, and the buffer is
/// the output divided by that scale, so the scale has to divide the output
/// size twice over (N*N must divide both width and height). A 1080p output
/// ends up with a 2 MB buffer instead of 8 MB, 4K with 2 MB instead of 33 MB;
/// sizes with no such divisor (1366x768) fall back to a full-size buffer.
fn dismiss_buffer_scale(w: i32, h: i32) -> i32 {
    [16, 8, 4, 2, 1].into_iter().find(|s| w % (s * s) == 0 && h % (s * s) == 0).unwrap_or(1)
}

struct Entry {
    /// Every pixel of `rgba` is fully opaque (true for a `cover` fit), which
    /// lets the card painter skip the alpha channel.
    opaque: bool,
    filename: String,
    /// Modification time (seconds since the epoch, 0 if unknown), for `newest`.
    mtime: i64,
    /// Lowercased once up front, so typing and key repeat don't re-lowercase
    /// every filename on every keystroke.
    rgba: RgbaImage, // icon_size x icon_size, decoded once up front
}

/// What a key does, so the same thing can be applied again on each repeat.
#[derive(Clone, Debug, PartialEq)]
enum KeyAction {
    /// Move the selection by this many list positions (wraps).
    Move(i32),
    /// Jump by this many positions (clamps at the ends).
    Page(i32),
    Backspace,
    DeleteWord,
    Type(String),
}

/// A key held down, for synthesizing repeat while it stays pressed. Timing
/// uses a local monotonic clock rather than event timestamps, which are
/// only meaningful to the compositor.
struct HeldKey {
    raw_code: u32,
    action: KeyAction,
    next_fire: std::time::Instant,
}

/// What the compositor told us about key repeat (`wl_keyboard.repeat_info`).
#[derive(Clone, Copy)]
enum CompositorRepeat {
    Unknown,
    Disabled,
    Rate { delay_ms: u32, per_sec: u32 },
}

pub struct Picker {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    layer: LayerSurface,
    theme: Theme,
    layout: Layout,
    /// True until the first configure has told us the output size and the
    /// surface has been resized/anchored for real.
    probing: bool,

    entries: Vec<Entry>,
    /// Collections to cycle through with Tab (All, then each top-level
    /// folder), and which one is showing.
    collections: Vec<Collection>,
    collection: usize,
    /// Every entry index in display order for the current sort mode and
    /// favorites; `filtered` is this, narrowed by collection and search.
    order: Vec<usize>,
    sort: SortMode,
    seed: u64,
    favorites: HashSet<String>,
    /// Where favorites are saved (`None`: no state directory, so they last
    /// for this session only) and the directory they are relative to.
    fav_path: Option<PathBuf>,
    fav_root: PathBuf,
    /// Thumbnail outline, plus its antialiased coverage for one cell, built
    /// once: every thumbnail is the same size, so every thumbnail shares it.
    shape: Shape,
    mask: Vec<u8>,
    /// Per entry: 0.0 resting .. 1.0 selected, eased, driving the dim
    /// crossfade and the growth of the selected thumbnail.
    focus: Vec<Eased>,
    focus_settled: bool,
    search: String,
    /// Indices into `entries` that match the current search -- everything
    /// layout/navigation/hit-testing touches is a *position within this
    /// list*; it's only mapped back to an absolute `entries` index when a
    /// selection is finalized.
    filtered: Vec<usize>,

    scroll: Eased,
    velocity: f64, // px/sec, drives momentum after scrolling input stops
    scroll_settled: bool,
    /// Carousel/stack views: the continuous position of the selection along
    /// the (looping) list, in cards. Unwrapped -- it keeps growing as you go
    /// round -- so moving from the last entry to the first glides one card
    /// instead of sweeping back across the whole list.
    view_pos: Eased,
    /// Scroll input collected toward the next whole card.
    wheel_accum: f64,
    last_axis_time: Option<u32>,

    // Content-space position of the selection ring along / across the
    // scroll axis (see `Layout::cell_origin`).
    highlight_main: Eased,
    highlight_cross: Eased,
    highlight_settled: bool,

    hover: Option<usize>, // position within `filtered`
    kbd_index: usize,     // position within `filtered`
    held_key: Option<HeldKey>,
    mods: Modifiers,
    compositor_repeat: CompositorRepeat,
    /// Vector font for the search pill, or `None` for the built-in pixel
    /// font.
    text: Option<TextEngine>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer_pos: (f64, f64),

    anim_phase: AnimPhase,
    phase_start: Option<u32>,
    /// 0.0 fully hidden .. 1.0 fully shown, already run through the
    /// open/close easing curve. `group_transform` turns it into a slide,
    /// a scale-and-fade pop, a fade, or nothing, per the configured style.
    progress: f64,
    /// Milliseconds into the opening animation, for the per-thumbnail
    /// cascade.
    open_elapsed_ms: f64,
    pending_result: Option<Selection>,
    /// Live preview: which entry is showing on the main target, the worker
    /// that talks to the backend, the path to restore, and the shortcut.
    preview: crate::preview::PreviewState,
    preview_worker: Option<crate::preview::Worker>,
    preview_original: Option<PathBuf>,
    preview_chord: Option<crate::preview::Chord>,

    configured: bool,
    needs_redraw: bool,
    frame_pending: bool,
    last_frame_time: Option<u32>,
    /// Transparent surface behind the picker that catches outside clicks.
    dismiss: Option<Dismiss>,
    /// Restarted by every keypress, so the cursor is solid while typing and
    /// only blinks once idle; and whether the last frame drew it lit, so a
    /// change is noticed and redrawn.
    cursor_epoch: Instant,
    cursor_on: bool,
    /// Entry to select and scroll to once the layout is known.
    start_index: Option<usize>,
    started: Instant,
    result: Option<Selection>,
}

#[derive(Clone, Copy)]
enum Selection {
    Picked(usize), // absolute index into `entries`
    Cancelled,
}

/// Open the picker and block until the user selects a wallpaper or cancels
/// (including the closing animation). Returns `None` on cancel, matching
/// the script's `exit 0` on empty choice.
/// What the user chose, and whether it is already showing on the main target
/// (as a live preview), so applying it there again can be skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    pub name: String,
    pub main_applied: bool,
}

/// `original` is the wallpaper showing when the picker opened, as the path the
/// backend reported; `None` means live preview is unavailable (it could not be
/// restored), whatever `preview_shortcut` says.
pub fn pick(cfg: &Config, images: &[String], current: Option<&str>, original: Option<&Path>) -> Option<Picked> {
    let theme = cfg.theme.clone();
    let preview_chord = cfg.preview_shortcut.filter(|_| original.is_some());
    let preview_worker = preview_chord.map(|_| {
        let cfg = cfg.clone();
        crate::preview::Worker::spawn(move |p| crate::wallpaper::apply(&cfg, cfg.namespace.as_deref(), &cfg.preview_opts, p).map_err(|e| e.to_string()))
    });

    let (cell_w, cell_h) = theme.cell_size();
    let entries = load_entries(cfg, &theme, images);

    if entries.is_empty() {
        return None;
    }
    // Entries whose thumbnail failed to decode are skipped above, so look the
    // wallpaper up here rather than trusting an index into `images`.
    let start_index = current.and_then(|name| entries.iter().position(|e| e.filename == name));

    let conn = Connection::connect_to_env().expect("no wayland connection");
    let (globals, event_queue) = registry_queue_init(&conn).expect("registry init failed");
    let qh = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor missing");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("wlr-layer-shell missing");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm missing");

    // The click-catcher goes first: surfaces on one layer stack in the order
    // they are mapped, so it ends up behind the picker (which waits for it).
    let dismiss = theme.click_outside_closes.then(|| {
        let surface = compositor.create_surface(&qh);
        let layer = layer_shell.create_layer_surface(&qh, surface, Layer::Overlay, Some("walldeck-dismiss"), None);
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_size(0, 0);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.commit();
        Dismiss { layer, pool: SlotPool::new(4096, &shm).expect("shm pool alloc failed"), mapped: false }
    });

    let surface = compositor.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(
        &qh,
        surface,
        Layer::Overlay,
        Some("walldeck"),
        None,
    );
    // Probe pass: anchored to all four edges with size (0, 0), the
    // compositor answers the first configure with the output's size. No
    // buffer is attached until the real size is applied (see `configure`),
    // so this never shows anything.
    layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
    layer.set_size(0, 0);
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.commit();

    // Provisional layout (no screen clamping yet); replaced on configure.
    let layout = Layout::new(&theme, None);

    // The pool grows on demand; start with room for one frame.
    let pool = SlotPool::new((layout.surf_w * layout.surf_h * 4).max(4096) as usize, &shm)
        .expect("shm pool alloc failed");

    let fav_path = crate::favorites::default_path();
    let mut favorites = fav_path.as_deref().map(crate::favorites::load).unwrap_or_default();
    crate::favorites::prune(&mut favorites, &cfg.wallpaper_dir);
    let seed = crate::sorting::new_seed();
    let order = compute_order(&entries, cfg.sort, &favorites, seed);
    let filtered: Vec<usize> = order.clone();
    let collections = crate::images::collections(&entries.iter().map(|e| e.filename.clone()).collect::<Vec<_>>());
    let (start_main, start_cross) = layout.cell_origin(0);

    let text = if theme.search_font.eq_ignore_ascii_case("builtin") {
        None
    } else {
        match TextEngine::load(&theme.search_font, theme.search_font_weight) {
            Ok(engine) => Some(engine),
            Err(err) => {
                eprintln!(
                    "walldeck: search_font '{}': {err}; using the built-in pixel font",
                    theme.search_font
                );
                None
            }
        }
    };

    let shape = theme.shape();
    let mask = shape.mask(cell_w, cell_h);
    let focus = entries.iter().map(|_| Eased::new(0.0)).collect();

    let mut state = Picker {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        shm,
        pool,
        layer,
        theme,
        layout,
        probing: true,
        entries,
        collections,
        collection: 0,
        order,
        sort: cfg.sort,
        seed,
        favorites,
        fav_path,
        fav_root: cfg.wallpaper_dir.clone(),
        shape,
        mask,
        focus,
        focus_settled: true,
        search: String::new(),
        filtered,
        scroll: Eased::new(0.0),
        velocity: 0.0,
        scroll_settled: true,
        view_pos: Eased::new(0.0),
        wheel_accum: 0.0,
        last_axis_time: None,
        highlight_main: Eased::new(start_main),
        highlight_cross: Eased::new(start_cross),
        highlight_settled: true,
        hover: None,
        kbd_index: 0,
        held_key: None,
        mods: Modifiers::default(),
        compositor_repeat: CompositorRepeat::Unknown,
        text,
        pointer: None,
        keyboard: None,
        pointer_pos: (0.0, 0.0),
        anim_phase: AnimPhase::Opening,
        phase_start: None,
        progress: 0.0,
        open_elapsed_ms: 0.0,
        pending_result: None,
        preview: crate::preview::PreviewState::new(),
        preview_worker,
        preview_original: original.map(Path::to_path_buf),
        preview_chord,
        configured: false,
        needs_redraw: true,
        frame_pending: false,
        last_frame_time: None,
        dismiss,
        cursor_epoch: Instant::now(),
        cursor_on: true,
        start_index,
        started: Instant::now(),
        result: None,
    };

    // calloop drives the wayland queue and gives us a dispatch timeout, which
    // is what lets an otherwise idle picker wake itself to blink the cursor.
    let mut event_loop: EventLoop<Picker> = EventLoop::try_new().ok()?;
    WaylandSource::new(conn.clone(), event_queue).insert(event_loop.handle()).ok()?;
    while state.result.is_none() {
        let timeout = state.wake_timeout(Instant::now());
        if let Err(e) = event_loop.dispatch(timeout, &mut state) {
            // A protocol error from the compositor lands here; say so rather
            // than exiting as if the user had cancelled.
            eprintln!("walldeck: lost the wayland connection: {e}");
            return None;
        }
        state.tick_cursor(Instant::now());
        state.kick(&qh);
    }

    let picked = match state.result {
        Some(Selection::Picked(i)) => Some((i, state.preview.commit_is_applied(i))),
        _ => None,
    };
    if picked.is_none() {
        state.revert_preview(); // closed without choosing: put the original back
    }
    // Wait for the backend to go quiet before the caller touches it, so a
    // late preview can never land after the real apply.
    let worker_ok = state.preview_worker.take().map_or(true, crate::preview::Worker::finish);
    picked.map(|(i, previewed)| Picked { name: state.entries[i].filename.clone(), main_applied: previewed && worker_ok })
}

impl Picker {
    /// Is the carousel or stack in use (rather than the flat grid/strip)?
    fn is_view(&self) -> bool {
        self.layout.view.kind != ViewKind::Flat
    }

    /// Which card, as a position in `filtered`, is under the surface-local
    /// point -- nearest card first, so overlapping cards resolve to the one
    /// on top, and only the visible part of a card counts.
    fn view_card_at(&self, x: f64, y: f64) -> Option<usize> {
        let l = &self.layout;
        let (gx, gy) = self.group_origin();
        let (px, py) = (x - gx as f64, y - (gy + l.panel_y) as f64);
        if px < 0.0 || py < 0.0 || px >= l.panel_w as f64 || py >= l.panel_h as f64 {
            return None;
        }
        let (cw, ch) = (l.cell_w as f64, l.cell_h as f64);
        let geom = self.shape.geometry(cw, ch);
        let mut cards = l.view.visible_cards(self.filtered.len(), self.view_pos.value);
        cards.reverse(); // painted far-to-near, so test near-to-far
        cards.into_iter().find_map(|(pos, d)| {
            let pose = l.view.pose(cw, ch, d);
            let quad = pose.quad.map(|(qx, qy)| (qx + l.view_origin.0, qy + l.view_origin.1));
            (pose.alpha > 0.3 && card_hit(quad, cw, ch, &geom, px, py)).then_some(pos)
        })
    }

    /// Safe to draw: the picker's surface is configured and, when a
    /// click-catcher is in use, that is mapped too (so the picker lands on
    /// top of it) -- or we've waited long enough to stop caring.
    fn ready(&self) -> bool {
        self.configured && self.dismiss.as_ref().is_none_or(|d| d.mapped || self.started.elapsed() >= DISMISS_WAIT)
    }

    /// Whether the search cursor is lit at `now`.
    fn cursor_phase(&self, now: Instant) -> bool {
        !self.theme.search_cursor_blink
            || anim::blink_lit(now.duration_since(self.cursor_epoch).as_millis(), self.theme.search_cursor_blink_ms)
    }

    /// Ask for a redraw if the cursor should now look different from the
    /// last frame.
    fn tick_cursor(&mut self, now: Instant) {
        if self.ready() && self.cursor_phase(now) != self.cursor_on {
            self.needs_redraw = true;
        }
    }

    /// How long the event loop may sleep: until the cursor next flips, or
    /// until we stop waiting for the click-catcher. `None` sleeps until
    /// something happens.
    fn wake_timeout(&self, now: Instant) -> Option<Duration> {
        let mut wake: Option<Duration> = None;
        let mut soonest = |d: Duration| wake = Some(wake.map_or(d, |w| w.min(d)));
        if self.theme.search_cursor_blink && self.ready() {
            let elapsed = now.duration_since(self.cursor_epoch).as_millis();
            soonest(Duration::from_millis(anim::blink_next_flip_ms(elapsed, self.theme.search_cursor_blink_ms)));
        }
        if self.configured && self.dismiss.as_ref().is_some_and(|d| !d.mapped) {
            soonest(DISMISS_WAIT.saturating_sub(self.started.elapsed()).max(Duration::from_millis(1)));
        }
        wake
    }

    /// First configure of the click-catcher: give it a transparent buffer so
    /// it maps. It is a fraction of the output's size, scaled up to cover it.
    fn map_dismiss(&mut self, size: (u32, u32)) {
        let Some(d) = self.dismiss.as_mut() else { return };
        let (w, h) = (size.0 as i32, size.1 as i32);
        if d.mapped || w <= 0 || h <= 0 {
            return;
        }
        let scale = dismiss_buffer_scale(w, h);
        let (bw, bh) = (w / scale, h / scale);
        let Ok((buffer, canvas)) = d.pool.create_buffer(bw, bh, bw * 4, wl_shm::Format::Argb8888) else {
            return;
        };
        canvas.fill(0);
        let surface = d.layer.wl_surface();
        surface.set_buffer_scale(scale);
        surface.damage_buffer(0, 0, bw, bh);
        if buffer.attach_to(surface).is_err() {
            return;
        }
        d.layer.commit();
        d.mapped = true;
    }

    /// Select `pos` and put it on screen immediately, with no easing -- for
    /// the opening state, so the picker appears already pointing at it.
    fn select_snapped(&mut self, pos: usize) {
        self.kbd_index = pos;
        if self.is_view() {
            self.view_pos = Eased::new(pos as f64);
            return;
        }
        let target = self.layout.scroll_to_show(pos, self.filtered.len());
        self.set_scroll_target(target);
        self.scroll = Eased::new(self.scroll.target);
        let (main, cross) = self.layout.cell_origin(pos);
        self.highlight_main = Eased::new(main);
        self.highlight_cross = Eased::new(cross);
    }

    /// How the group is currently being animated: the configured style for
    /// the phase we're in, resolved for this placement.
    fn transform(&self) -> GroupTransform {
        let t = &self.theme;
        let style = if self.is_closing() { t.close_style.unwrap_or(t.open_style) } else { t.open_style };
        group_transform(style, self.layout.slides(), self.progress, t.open_close_scale_from)
    }

    /// Where the group (panel + pill) currently is inside the surface,
    /// including any in-progress slide.
    fn group_origin(&self) -> (i32, i32) {
        let l = &self.layout;
        let (dx, dy) = l.slide_offset(self.transform().hidden);
        (l.group_x + dx, l.group_y + dy)
    }

    /// Hit-tests against the *rendered* scroll position, not the logical
    /// target, so clicks land on what's actually visible mid-scroll.
    /// `x`/`y` are surface-local; returns a position within `filtered`. Only
    /// pixels inside the thumbnail's *shape* count, so the cut-away corners
    /// of a parallelogram aren't clickable.
    fn cell_at(&self, x: f64, y: f64) -> Option<usize> {
        if self.is_view() {
            return None; // views have no hover; see `view_card_at`
        }
        let (gx, gy) = self.group_origin();
        let (px, py) = (x - gx as f64, y - (gy + self.layout.panel_y) as f64);
        // Only the panel is clickable, not the pill or the margin around it.
        if px < 0.0 || py < 0.0 || px >= self.layout.panel_w as f64 || py >= self.layout.panel_h as f64 {
            return None;
        }
        // Neighbouring parallelograms have overlapping boxes, so a point can
        // belong to more than one candidate: the shape decides which.
        let (cw, ch) = (self.layout.cell_w, self.layout.cell_h);
        for pos in self.layout.cells_at(px, py, self.scroll.value, self.filtered.len()).into_iter().flatten() {
            let (mut main, cross) = self.layout.cell_origin(pos);
            if self.layout.loops(self.filtered.len()) {
                main = self.layout.wrapped_main(pos, self.filtered.len(), self.scroll.value);
            }
            let (fx, fy) = self.layout.to_panel(main, cross, self.scroll.value);
            let (lx, ly) = ((px - fx).floor() as i32, (py - fy).floor() as i32);
            if lx >= 0 && ly >= 0 && lx < cw && ly < ch && self.mask[(ly * cw + lx) as usize] >= 128 {
                return Some(pos);
            }
        }
        None
    }

    /// Is the surface-local point inside the picker proper (panel, the gap
    /// and the search pill), as opposed to the transparent margin around it?
    fn in_group(&self, x: f64, y: f64) -> bool {
        let (gx, gy) = self.group_origin();
        x >= gx as f64 && y >= gy as f64 && x < (gx + self.layout.group_w) as f64 && y < (gy + self.layout.group_h) as f64
    }

    fn max_scroll(&self) -> f64 {
        self.layout.max_scroll(self.filtered.len())
    }

    /// Sets the logical scroll target (clamped); the rendered position
    /// eases toward it on its own every frame. Kills momentum on hitting a
    /// bound so it doesn't keep trying to push past the edge.
    fn set_scroll_target(&mut self, new_target: f64) {
        if self.layout.loops(self.filtered.len()) {
            // An endless strip has no bounds: the scroll is unwrapped.
            self.scroll.set_target(new_target);
            return;
        }
        let max = self.max_scroll();
        let clamped = new_target.clamp(0.0, max);
        if clamped != new_target {
            self.velocity = 0.0;
        }
        self.scroll.set_target(clamped);
    }

    /// Nudge scroll so cell `pos` (within `filtered`) is fully within view
    /// -- used after keyboard navigation, since arrow keys move the
    /// selection, not the viewport directly.
    fn scroll_into_view(&mut self, pos: usize) {
        if self.is_view() {
            // The selection sits in the middle: aim the (unwrapped) position
            // at the nearest copy of `pos` around the loop, so wrapping from
            // one end to the other is a single step, not a trip across the list.
            let cur = self.view_pos.target;
            self.view_pos.set_target(cur + view3d::circ(pos as f64 - cur, self.filtered.len()));
            self.needs_redraw = true;
            return;
        }
        let n = self.filtered.len();
        if self.layout.loops(n) {
            // Keep the selection centred, aimed at the nearest copy so
            // wrapping past either end is one step, not a lap.
            let target = self.layout.loop_scroll_to(pos, n, self.scroll.target);
            self.set_scroll_target(target);
            return;
        }
        let pad = self.layout.padding as f64;
        let view = self.layout.view_len() as f64;
        let cell_start = self.layout.cell_origin(pos).0;
        let cell_end = cell_start + self.layout.main_cell() as f64;
        if cell_start < self.scroll.target {
            self.set_scroll_target(cell_start - pad);
        } else if cell_end > self.scroll.target + view {
            self.set_scroll_target(cell_end - view + pad);
        }
    }

    /// Move the keyboard cursor by `delta`, wrapping past either end --
    /// past the last entry loops to the first, and back past the first
    /// loops to the last, so arrow-key navigation cycles continuously
    /// instead of stopping dead at the boundaries.
    fn move_kbd_cursor(&mut self, delta: i32) {
        if self.filtered.is_empty() {
            return;
        }
        let new_idx = wrap_index(self.kbd_index, delta, self.filtered.len());
        if new_idx != self.kbd_index {
            self.kbd_index = new_idx;
            self.hover = None; // keyboard nav takes over from mouse hover
            self.scroll_into_view(new_idx);
        }
    }

    /// Move the keyboard cursor to an absolute position, clamped into range
    /// (not wrapped) -- used for Home/End, where "past the end" should mean
    /// "the end", not "wrap around".
    fn set_kbd_cursor(&mut self, index: i32) {
        if self.filtered.is_empty() {
            return;
        }
        let new_idx = index.clamp(0, self.filtered.len() as i32 - 1) as usize;
        if new_idx != self.kbd_index {
            self.kbd_index = new_idx;
            self.hover = None; // keyboard nav takes over from mouse hover
            self.scroll_into_view(new_idx);
        }
    }

    /// Repeat schedule as (delay, interval), or `None` if repeat is off.
    /// Config wins over the compositor, which wins over the built-in default.
    fn repeat_timing(&self) -> Option<(std::time::Duration, std::time::Duration)> {
        use std::time::Duration;
        let t = &self.theme;
        if t.key_repeat_rate == Some(0) {
            return None;
        }
        let (comp_delay, comp_rate) = match self.compositor_repeat {
            CompositorRepeat::Disabled if t.key_repeat_rate.is_none() => return None,
            CompositorRepeat::Rate { delay_ms, per_sec } => (Some(delay_ms), Some(per_sec)),
            _ => (None, None),
        };
        let delay = t.key_repeat_delay_ms.or(comp_delay).unwrap_or(DEFAULT_REPEAT_DELAY_MS);
        let rate = t.key_repeat_rate.or(comp_rate).unwrap_or(DEFAULT_REPEAT_RATE).max(1);
        Some((Duration::from_millis(delay as u64), Duration::from_micros(1_000_000 / rate as u64)))
    }

    /// Start repeating `action` for the key `raw_code` (replacing whatever
    /// was repeating, as desktops do when a second key goes down).
    fn start_hold(&mut self, raw_code: u32, action: KeyAction) {
        self.held_key = self.repeat_timing().map(|(delay, _)| HeldKey {
            raw_code,
            action,
            next_fire: std::time::Instant::now() + delay,
        });
    }

    /// Whether `ch` may go into the search box: anything printable the
    /// active font can draw (the pixel font only knows a small set).
    fn accepts_char(&self, ch: char) -> bool {
        if ch.is_control() {
            return false;
        }
        match &self.text {
            Some(engine) => engine.has_glyph(ch),
            None => font::is_searchable(ch),
        }
    }

    /// Applies one key action; true if anything changed.
    fn apply_action(&mut self, action: &KeyAction) -> bool {
        // Typing (and key repeat) keeps the cursor solid; it blinks again once
        // input stops.
        self.cursor_epoch = Instant::now();
        match action {
            KeyAction::Move(d) => {
                self.move_kbd_cursor(*d);
                true
            }
            KeyAction::Page(d) => {
                self.set_kbd_cursor(self.kbd_index as i32 + *d);
                true
            }
            KeyAction::Backspace => {
                let changed = self.search.pop().is_some();
                if changed {
                    self.apply_search();
                }
                changed
            }
            KeyAction::DeleteWord => {
                let before = self.search.len();
                input::delete_word(&mut self.search);
                let changed = self.search.len() != before;
                if changed {
                    self.apply_search();
                }
                changed
            }
            KeyAction::Type(text) => {
                let mut typed = false;
                for ch in text.chars() {
                    if self.search.chars().count() < MAX_SEARCH_CHARS && self.accepts_char(ch) {
                        self.search.push(ch);
                        typed = true;
                    }
                }
                if typed {
                    self.apply_search();
                }
                typed
            }
        }
    }

    /// The preview shortcut: preview the highlighted wallpaper, revert if it
    /// is the one already previewed, or switch to another.
    fn preview_press(&mut self) {
        let Some(worker) = &self.preview_worker else { return };
        let highlighted = self.filtered.get(self.kbd_index).copied();
        match self.preview.press(highlighted, false) {
            crate::preview::Press::Apply(i) => worker.request(self.fav_root.join(&self.entries[i].filename)),
            crate::preview::Press::Revert => {
                if let Some(o) = &self.preview_original {
                    worker.request(o.clone());
                }
            }
            crate::preview::Press::Ignore => {}
        }
    }

    /// Put the original wallpaper back if a preview is live (once).
    fn revert_preview(&mut self) {
        if self.preview.cancel() {
            if let (Some(w), Some(o)) = (&self.preview_worker, &self.preview_original) {
                w.request(o.clone());
            }
        }
    }

    /// `filtered` from the base order, the current collection and the
    /// search: fuzzy ranked best first, ties (so, favorites) in base order;
    /// with no query, simply the base order.
    fn rebuild_filtered(&mut self) {
        let coll = &self.collections[self.collection];
        let pool: Vec<usize> = self.order.iter().copied().filter(|&i| coll.contains(&self.entries[i].filename)).collect();
        self.filtered = crate::fuzzy::rank(&self.search, pool.iter().map(|&i| self.entries[i].filename.as_str()))
            .into_iter()
            .map(|p| pool[p])
            .collect();
    }

    /// Re-sort after a favorite or sort-mode change, keeping the selection
    /// on the same wallpaper wherever it moved to.
    fn resort_keep_selection(&mut self) {
        let selected = self.filtered.get(self.kbd_index).copied();
        self.order = compute_order(&self.entries, self.sort, &self.favorites, self.seed);
        self.rebuild_filtered();
        let pos = selected.and_then(|e| self.filtered.iter().position(|&x| x == e)).unwrap_or(0);
        if !self.filtered.is_empty() {
            self.select_snapped(pos);
        }
    }

    /// Ctrl+F: pin or unpin the selected wallpaper and save the list.
    fn toggle_favorite(&mut self) {
        let Some(&entry_idx) = self.filtered.get(self.kbd_index) else { return };
        let name = self.entries[entry_idx].filename.clone();
        if !crate::favorites::is_storable(&name) {
            return;
        }
        if !self.favorites.remove(&name) {
            self.favorites.insert(name);
        }
        crate::favorites::prune(&mut self.favorites, &self.fav_root);
        if let Some(path) = &self.fav_path {
            if let Err(e) = crate::favorites::save(path, &self.favorites) {
                eprintln!("walldeck: could not save favorites to {}: {e}", path.display());
            }
        }
        self.resort_keep_selection();
    }

    /// Ctrl+S: next sort mode (a fresh shuffle each time it comes round).
    fn cycle_sort(&mut self) {
        self.sort = self.sort.next();
        if self.sort == SortMode::Shuffle {
            self.seed = crate::sorting::new_seed();
        }
        self.resort_keep_selection();
    }

    /// Tab / Shift+Tab: step to the next / previous collection (wrapping).
    /// Does nothing when there is only `All`.
    fn cycle_collection(&mut self, dir: i32) {
        self.collection = crate::images::step_collection(self.collection, self.collections.len(), dir);
        self.apply_search();
    }

    /// Recompute `filtered` from the current search text, then reset
    /// selection/scroll for the new (usually much shorter) list.
    fn apply_search(&mut self) {
        let was_looping = self.layout.loops(self.filtered.len());
        self.rebuild_filtered();
        self.kbd_index = 0;
        self.hover = None;
        self.set_scroll_target(0.0);
        self.view_pos = Eased::new(0.0);
        // The strip's scroll is unwrapped (and its lap length depends on how
        // many matches there are), so easing from the old value would sweep
        // across the whole list: jump instead whenever looping is involved.
        if (was_looping || self.layout.loops(self.filtered.len())) && !self.filtered.is_empty() {
            self.select_snapped(0);
        }
        self.needs_redraw = true;
    }

    /// Begin the closing animation instead of resolving immediately -- the
    /// real `result` is only set once it finishes, in `advance()`.
    fn begin_close(&mut self, selection: Selection) {
        if matches!(self.anim_phase, AnimPhase::Closing) {
            return; // already closing, ignore further input
        }
        if matches!(selection, Selection::Cancelled) {
            self.revert_preview(); // start restoring while the close animation plays
        }
        self.pending_result = Some(selection);
        self.anim_phase = AnimPhase::Closing;
        self.phase_start = None;
        self.held_key = None;
    }

    fn is_closing(&self) -> bool {
        matches!(self.anim_phase, AnimPhase::Closing)
    }

    /// True while there's a reason to keep animating without new input:
    /// scroll/highlight still easing, momentum still has speed, a nav key
    /// is held for repeat, or an open/close animation is in progress.
    fn animating(&self) -> bool {
        !self.scroll_settled
            || !self.highlight_settled
            || !self.focus_settled
            || self.velocity.abs() > MIN_VELOCITY
            || self.held_key.is_some()
            || !matches!(self.anim_phase, AnimPhase::Idle)
    }

    /// Advance all physics/animation by one frame tick. Called from the
    /// frame callback, so `time_ms` is the compositor's own clock -- same
    /// domain as pointer/key event timestamps.
    fn advance(&mut self, time_ms: u32) {
        let dt = match self.last_frame_time {
            Some(last) => ((time_ms.wrapping_sub(last)) as f64 / 1000.0).clamp(0.0, 0.1),
            None => 1.0 / 60.0,
        };
        self.last_frame_time = Some(time_ms);

        // Scroll momentum: keep nudging the *target*; the rendered value
        // trails behind it via its own easing below.
        if self.velocity.abs() > MIN_VELOCITY {
            let decay = 0.5_f64.powf(dt / (self.theme.momentum_half_life_ms / 1000.0));
            self.velocity *= decay;
            self.set_scroll_target(self.scroll.target + self.velocity * dt);
            if self.velocity.abs() <= MIN_VELOCITY {
                self.velocity = 0.0;
            }
        }
        let scroll_moving = self.scroll.advance(dt, self.theme.scroll_smoothing);
        if scroll_moving {
            self.needs_redraw = true;
        }
        // The carousel/stack position eases the same way the scroll does; in
        // the flat view it never moves.
        let view_moving = self.view_pos.advance_eps(dt, self.theme.scroll_smoothing, 0.0005);
        if view_moving {
            self.needs_redraw = true;
        }
        self.scroll_settled = !scroll_moving && !view_moving;

        // Sliding highlight ring chases whichever cell is currently
        // selected (mouse hover wins, keyboard cursor otherwise). Views draw
        // their own frame on the card.
        if let Some(&target_pos) = self.hover.as_ref().or(Some(&self.kbd_index)).filter(|_| !self.is_view()) {
            if !self.filtered.is_empty() {
                let (mut main, cross) = self.layout.cell_origin(target_pos);
                let n = self.filtered.len();
                if self.layout.loops(n) {
                    // Chase the copy nearest the strip (where it is going,
                    // unless the mouse picked a cell that is on screen now).
                    let reference = if self.hover.is_some() { self.scroll.value } else { self.scroll.target };
                    main = self.layout.wrapped_main(target_pos, n, reference);
                }
                self.highlight_main.set_target(main);
                self.highlight_cross.set_target(cross);
            }
        }
        let smoothing = self.theme.highlight_smoothing;
        let main_moving = self.highlight_main.advance(dt, smoothing);
        let cross_moving = self.highlight_cross.advance(dt, smoothing);
        let highlight_moving = main_moving || cross_moving;
        if highlight_moving {
            self.needs_redraw = true;
        }
        self.highlight_settled = !highlight_moving;

        // Keep the unwrapped numbers small: once everything is at rest, slide
        // whole laps out of the scroll and the ring (invisible, same picture).
        let n = self.filtered.len();
        if self.layout.loops(n) && self.scroll_settled && self.highlight_settled && self.velocity == 0.0 {
            let lap = self.layout.period(n);
            let k = (self.scroll.value / lap).floor();
            if k != 0.0 {
                self.scroll = Eased::new(self.scroll.value - k * lap);
                self.highlight_main = Eased::new(self.highlight_main.value - k * lap);
            }
        }

        // Per-thumbnail selection level: the selected entry eases toward 1
        // and everything else toward 0, so moving the selection crossfades
        // the dim and the growth instead of snapping them.
        let selected_entry = self.filtered.get(self.hover.unwrap_or(self.kbd_index)).copied();
        let rate = self.theme.select_smoothing;
        let mut focus_moving = false;
        for (i, f) in self.focus.iter_mut().enumerate() {
            f.set_target(if Some(i) == selected_entry { 1.0 } else { 0.0 });
            focus_moving |= f.advance_eps(dt, rate, 0.004);
        }
        if focus_moving {
            self.needs_redraw = true;
        }
        self.focus_settled = !focus_moving;

        // Key repeat: whatever key is held keeps firing its action at the
        // repeat rate, catching up if a frame ran long.
        if let Some(mut held) = self.held_key.take() {
            let mut fires = 0;
            if let Some((_, interval)) = self.repeat_timing() {
                let (n, next) = input::repeats_due(std::time::Instant::now(), held.next_fire, interval, MAX_REPEATS_PER_FRAME);
                fires = n;
                held.next_fire = next;
            }
            let action = held.action.clone();
            self.held_key = Some(held);
            for _ in 0..fires {
                self.apply_action(&action);
            }
            if fires > 0 {
                self.needs_redraw = true;
            }
        }

        // Open/close: one eased progress value for the whole group (what it
        // becomes -- slide, pop, fade -- is `transform()`'s business), plus
        // the raw elapsed time that drives the per-thumbnail cascade.
        let t = &self.theme;
        let open_curve = t.open_close_curve;
        match self.anim_phase {
            AnimPhase::Opening => {
                let started = *self.phase_start.get_or_insert(time_ms);
                let elapsed = time_ms.wrapping_sub(started) as f64;
                self.open_elapsed_ms = elapsed;
                let dur = if t.open_style == Style::None { 0.0 } else { t.open_duration_ms };
                let x = if dur <= 0.0 { 1.0 } else { (elapsed / dur).clamp(0.0, 1.0) };
                self.progress = anim::ease(open_curve, x);
                self.needs_redraw = true;
                // Not done until the last thumbnail of the cascade has landed.
                let total = dur.max(self.stagger().total_ms(self.cascade_cells()));
                if elapsed >= total {
                    self.progress = 1.0;
                    self.anim_phase = AnimPhase::Idle;
                }
            }
            AnimPhase::Closing => {
                let started = *self.phase_start.get_or_insert(time_ms);
                let elapsed = time_ms.wrapping_sub(started) as f64;
                let style = t.close_style.unwrap_or(t.open_style);
                let dur = if style == Style::None { 0.0 } else { t.close_duration_ms };
                let x = if dur <= 0.0 { 1.0 } else { (elapsed / dur).clamp(0.0, 1.0) };
                self.progress = 1.0 - anim::ease(t.close_curve.unwrap_or(open_curve), x);
                self.needs_redraw = true;
                if x >= 1.0 {
                    self.result = self.pending_result.take().or(Some(Selection::Cancelled));
                }
            }
            AnimPhase::Idle => {}
        }
    }

    fn stagger(&self) -> Stagger {
        Stagger { delay_ms: self.theme.stagger_ms, duration_ms: self.theme.stagger_duration_ms }
    }

    /// How many thumbnails take part in the opening cascade: the ones that
    /// fit on screen at once.
    fn cascade_cells(&self) -> usize {
        ((self.layout.cols * self.layout.rows).max(0) as usize).min(self.filtered.len())
    }

    /// Draw now if nothing's already in flight; otherwise the pending
    /// frame callback's `advance()` will notice `needs_redraw`/
    /// `animating()` and draw when it fires. Call this after any input
    /// that changes state -- never call `draw()` directly from a handler.
    fn kick(&mut self, qh: &QueueHandle<Self>) {
        if !self.ready() {
            return;
        }
        if !self.frame_pending && (self.needs_redraw || self.animating()) {
            self.draw(qh);
        }
    }

    /// Renders the whole group -- icon panel, the search pill under it (above
    /// it for `bottom`), icons and highlight ring on the panel -- into `content`
    /// (`group_w` x `group_h`) at natural size. Position, slide and
    /// scale/alpha are applied afterwards, in `draw()`.
    fn render_content(&self, content: &mut [u8]) {
        let t = &self.theme;
        let l = &self.layout;
        let (w, h) = (l.group_w, l.group_h);
        let (pw, ph) = (l.panel_w, l.panel_h);
        let panel_radius = t.window_corner_radius.min(pw / 2).min(ph / 2);

        // `content` arrives zeroed (fully transparent) from `draw()`, which
        // is exactly what we want for the gap between the icon panel and
        // the search pill below it, and for the margin where the
        // (narrower) pill doesn't reach the panel's full width.

        // Icon panel: its own rounded rect at the top of the group. Corner
        // pixels get fractional coverage rather than a hard in/out mask,
        // which is what makes the curve read as smooth instead of stepped.
        let bg = t.background.0;
        let bg_rgb = [bg[0], bg[1], bg[2]];
        let bg_alpha = bg[3] as f64 / 255.0;
        let py0 = l.panel_y;
        for y in 0..ph {
            for x in 0..pw {
                let cov = rounded_rect_coverage(x, y, pw, ph, panel_radius);
                if cov <= 0.0 {
                    continue;
                }
                let di = (((py0 + y) * w + x) * 4) as usize;
                blend_over(content, di, bg_rgb, bg_alpha * cov);
            }
        }

        // Search bar: a separate, narrower pill centered *under* the panel
        // with a gap, its own rounding independent of the panel's.
        let pill_radius = t.search_bar_corner_radius.min(l.pill_w / 2).min(l.pill_h / 2);
        let sbar = t.search_bar_background.0;
        let sbar_rgb = [sbar[0], sbar[1], sbar[2]];
        let sbar_alpha = sbar[3] as f64 / 255.0;
        for ly in 0..l.pill_h {
            for lx in 0..l.pill_w {
                let cov = rounded_rect_coverage(lx, ly, l.pill_w, l.pill_h, pill_radius);
                if cov <= 0.0 {
                    continue;
                }
                let (x, y) = (l.pill_x + lx, l.pill_y + ly);
                if x < 0 || x >= w || y < 0 || y >= h {
                    continue;
                }
                let di = ((y * w + x) * 4) as usize;
                blend_over(content, di, sbar_rgb, sbar_alpha * cov);
            }
        }

        let selected_pos = self.hover.unwrap_or(self.kbd_index);
        self.draw_search_text(content, selected_pos);

        // Thumbnails, clipped to the panel (and its rounded corners) so a
        // cell scrolling past the end never pokes out over the pill or the
        // gap. Resting cells are drawn first; any cell that is selected or
        // still easing out of it is drawn afterwards, so a growing
        // thumbnail overlaps its neighbours instead of sliding under them.
        let clip = Clip { x: 0, y: py0, w: pw, h: ph, radius: panel_radius };
        if self.is_view() {
            self.render_view(content, clip);
            return;
        }
        let scroll = self.scroll.value.round();
        let stagger = self.stagger();
        let cascading = matches!(self.anim_phase, AnimPhase::Opening) && stagger.enabled();
        // Appearance of cell `pos` during the opening cascade: eased
        // progress (it may overshoot for a "back" curve), 1.0 when idle.
        let appear = |pos: usize| -> f64 {
            if cascading {
                anim::ease(t.stagger_curve, stagger.progress(self.open_elapsed_ms, pos))
            } else {
                1.0
            }
        };
        let (cw, ch) = (l.cell_w, l.cell_h);
        let reach = ((cw.max(ch) as f64 * (t.select_scale - 1.0).max(0.0)) / 2.0).ceil() as i32 + t.highlight_border_width + 2;
        let looping = l.loops(self.filtered.len());
        let mut raised: Vec<(f64, usize, i32, i32)> = Vec::new();
        for (pos, &entry_idx) in self.filtered.iter().enumerate() {
            let (mut main, cross) = l.cell_origin(pos);
            if looping {
                main = l.wrapped_main(pos, self.filtered.len(), scroll);
            }
            let (fx, fy) = l.to_panel(main, cross, scroll);
            let (x0, y0) = (fx as i32, fy as i32);
            if x0 + cw + reach < 0 || x0 - reach > pw || y0 + ch + reach < 0 || y0 - reach > ph {
                continue; // outside the panel, skip compositing
            }
            let focus = self.focus[entry_idx].value;
            if focus > 0.001 {
                raised.push((focus, pos, x0, y0));
            } else {
                self.draw_cell(content, entry_idx, x0, y0 + py0, 0.0, appear(pos), clip);
            }
        }
        raised.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (focus, pos, x0, y0) in raised {
            self.draw_cell(content, self.filtered[pos], x0, y0 + py0, focus, appear(pos), clip);
        }

        // Sliding highlight ring, drawn once on top of everything so it
        // reads as a single indicator moving between cells rather than a
        // per-icon border popping on and off. It follows the thumbnail's
        // actual outline, and grows with the selected thumbnail.
        if !self.filtered.is_empty() {
            let sel_focus = self.filtered.get(selected_pos).map_or(0.0, |&e| self.focus[e].value);
            let scale = 1.0 + (t.select_scale - 1.0) * sel_focus;
            let (fx, fy) = l.to_panel(self.highlight_main.value.round(), self.highlight_cross.value.round(), scroll);
            let (cx, cy) = (fx + cw as f64 / 2.0, fy + py0 as f64 + ch as f64 / 2.0);
            draw_ring(
                content,
                w,
                h,
                &self.shape.geometry(cw as f64, ch as f64),
                (cx, cy),
                (cw, ch),
                scale,
                t.highlight_border_width,
                t.highlight_border.0,
                appear(selected_pos).clamp(0.0, 1.0),
                clip,
            );
        }

        if t.scroll_indicator && !looping {
            self.draw_scroll_indicator(content, scroll);
        }
    }

    /// The carousel or stack: every visible card, far to near, each projected
    /// from its pose. The selection frame is part of the card (it fades as the
    /// card leaves the middle), so it tilts and scales with it.
    fn render_view(&self, content: &mut [u8], clip: Clip) {
        let t = &self.theme;
        let l = &self.layout;
        let (cw, ch) = (l.cell_w as f64, l.cell_h as f64);
        let origin = (l.view_origin.0, l.view_origin.1 + l.panel_y as f64);
        let geom = self.shape.geometry(cw, ch);
        // `visible_cards` is far-to-near; the painter wants near-to-far so it
        // can skip whatever a nearer card has already covered.
        let mut jobs = Vec::new();
        for (pos, d) in l.view.visible_cards(self.filtered.len(), self.view_pos.value).into_iter().rev() {
            let pose = l.view.pose(cw, ch, d);
            if pose.alpha <= 0.0 {
                continue;
            }
            let quad = pose.quad.map(|(x, y)| (x + origin.0, y + origin.1));
            let paint = CardPaint {
                shade: pose.shade as f32,
                alpha: pose.alpha as f32,
                ring_width: t.highlight_border_width as f64,
                ring_rgba: t.highlight_border.0,
                ring_alpha: pose.ring as f32,
                badge: if self.favorites.contains(&self.entries[self.filtered[pos]].filename) { badge_for(t, cw, ch) } else { None },
            };
            let entry = &self.entries[self.filtered[pos]];
            jobs.extend(prepare_card(l.group_w, l.group_h, &entry.rgba, entry.opaque, &geom, quad, paint));
        }
        paint_cards(content, l.group_w, l.group_h, &jobs, clip);
    }

    /// One thumbnail: dimmed by how far it is from selected, grown by the
    /// selection level and the opening cascade, and cut to the shared shape
    /// mask. `(x0, y0)` is its top-left at natural size, in content space.
    #[allow(clippy::too_many_arguments)]
    fn draw_cell(&self, content: &mut [u8], entry_idx: usize, x0: i32, y0: i32, focus: f64, appear: f64, clip: Clip) {
        let t = &self.theme;
        let dim = t.dim_opacity as f64 / 255.0;
        let alpha = (dim + (1.0 - dim) * focus) * appear.clamp(0.0, 1.0);
        if alpha <= 0.0 {
            return;
        }
        let from = t.stagger_scale_from;
        let scale = (1.0 + (t.select_scale - 1.0) * focus) * (from + (1.0 - from) * appear);
        let rise = ((1.0 - appear) * t.stagger_rise as f64).round() as i32;
        blit_cell(
            content,
            self.layout.group_w,
            self.layout.group_h,
            &self.entries[entry_idx].rgba,
            &self.mask,
            x0,
            y0 + rise,
            scale,
            alpha,
            clip,
        );
        if self.favorites.contains(&self.entries[entry_idx].filename) {
            let (cw, ch) = self.theme.cell_size();
            let (cw, ch) = (cw as f64, ch as f64);
            if let Some(b) = badge_for(&self.theme, cw, ch) {
                // The same star as on a card, placed relative to the cell
                // and scaled with it.
                let (cx, cy) = (x0 as f64 + cw / 2.0, (y0 + rise) as f64 + ch / 2.0);
                let (sx, sy) = (cx + (b.cx - cw / 2.0) * scale, cy + (b.cy - ch / 2.0) * scale);
                let c = self.theme.favorite_badge_color.0;
                draw_star(content, self.layout.group_w, self.layout.group_h, sx, sy, b.r * scale, [c[0], c[1], c[2]], alpha, clip);
            }
        }
    }

    /// Search text, left-aligned in the pill with a cursor after it, plus
    /// the dimmed "selected/matches" counter on the right. Everything is
    /// clipped to the pill. A long query shows its tail so the cursor never
    /// leaves the pill. Uses the vector font when one loaded, otherwise the
    /// built-in pixel font.
    fn draw_search_text(&self, content: &mut [u8], selected_pos: usize) {
        let t = &self.theme;
        let l = &self.layout;
        let (w, h) = (l.group_w, l.group_h);
        let (pill_l, pill_r) = (l.pill_x, l.pill_x + l.pill_w);
        let text_x0 = pill_l + t.padding;
        let sbar = t.search_bar_background.0;
        let tc = t.search_text_color.0;
        let count = if !t.search_counter {
            None
        } else if self.filtered.is_empty() {
            Some("0".to_string())
        } else {
            Some(format!("{}/{}", selected_pos + 1, self.filtered.len()))
        };
        // The current collection leads the counter (and shows even with the
        // counter off), so it is clear what Tab did.
        let pinned = self.filtered.get(selected_pos).is_some_and(|&e| self.favorites.contains(&self.entries[e].filename));
        let parts: Vec<String> = [
            self.collections[self.collection].label(),
            (self.sort != SortMode::Name).then(|| self.sort.label().to_string()),
            pinned.then(|| "pinned".to_string()),
            match (self.preview.active(), self.filtered.get(selected_pos)) {
                (Some(a), Some(&h)) if a == h => Some("preview".to_string()),
                (Some(_), _) => Some("preview: other".to_string()),
                (None, _) => None,
            },
            count,
        ]
        .into_iter()
        .flatten()
        .collect();
        let counter = if parts.is_empty() { None } else { Some(parts.join("  ")) };
        // Counter colour: the text colour pulled toward the pill's own, so
        // it reads as secondary to what's typed.
        let mix = |c: u8, bgc: u8| ((c as u16 * 55 + bgc as u16 * 45) / 100) as u8;
        let counter_rgb = [mix(tc[0], sbar[0]), mix(tc[1], sbar[1]), mix(tc[2], sbar[2])];

        // Blends a covered pixel, but only inside the pill.
        let put = |content: &mut [u8], x: i32, y: i32, cov: f32, rgb: [u8; 3], alpha: f64| {
            if x < pill_l || x >= pill_r || y < l.pill_y || y >= l.pill_y + l.pill_h || x >= w || y >= h || cov <= 0.0 {
                return;
            }
            blend_over(content, ((y * w + x) * 4) as usize, rgb, alpha * cov as f64);
        };

        if let Some(engine) = &self.text {
            let size = t.search_font_size as f32;
            let csize = (size * 0.8).max(6.0);
            let baseline = |sz: f32| {
                let m = engine.metrics(sz);
                l.pill_y as f32 + (l.pill_h as f32 - m.height()) / 2.0 + m.ascent
            };

            let mut right = pill_r - t.padding;
            if let Some(c) = &counter {
                let cw = engine.measure(c, csize).ceil() as i32;
                let cx = right - cw;
                // Only if there's room for it plus a sliver of query.
                if cx - text_x0 >= (size * 3.0) as i32 {
                    let a = tc[3] as f64 / 255.0;
                    engine.draw(c, csize, cx as f32, baseline(csize), |x, y, cov| put(content, x, y, cov, counter_rgb, a));
                    right = cx - (size * 0.5) as i32;
                }
            }

            // Drop leading characters until what's left fits.
            let room = (right - text_x0) as f32 - size * 0.25; // cursor slack
            let mut tail: &str = &self.search;
            while engine.measure(tail, size) > room {
                let mut it = tail.char_indices();
                it.next();
                match it.next() {
                    Some((i, _)) => tail = &tail[i..],
                    None => {
                        tail = "";
                        break;
                    }
                }
            }
            let a = tc[3] as f64 / 255.0;
            let rgb = [tc[0], tc[1], tc[2]];
            let base = baseline(size);
            let end = engine.draw(tail, size, text_x0 as f32, base, |x, y, cov| put(content, x, y, cov, rgb, a));

            // Cursor: a thin bar the height of the line, just after the text.
            let m = engine.metrics(size);
            let cw = (size / 12.0).round().max(1.0) as i32;
            let cx = (end + size * 0.08).round() as i32;
            let top = (base - m.ascent).round() as i32;
            if self.cursor_on {
                for y in top..top + m.height().round() as i32 {
                    for x in cx..cx + cw {
                        put(content, x, y, 1.0, rgb, a);
                    }
                }
            }
            return;
        }

        // Built-in pixel font.
        let text_bgr = [tc[2], tc[1], tc[0]];
        let text_y0 = l.pill_y + (l.pill_h - font::GLYPH_HEIGHT * SEARCH_FONT_SCALE) / 2;
        let advance = (font::GLYPH_WIDTH + 1) * SEARCH_FONT_SCALE;
        let mut right = pill_r - t.padding;
        if let Some(c) = &counter {
            let cw = c.chars().count() as i32 * advance;
            let cx = right - cw;
            if cx - text_x0 >= 4 * advance {
                let bgr = [counter_rgb[2], counter_rgb[1], counter_rgb[0]];
                draw_text(content, w, h, c, cx, text_y0, SEARCH_FONT_SCALE, bgr);
                right = cx - advance;
            }
        }
        let room = (right - text_x0 - 4).max(0);
        let max_chars = (room / advance).max(1) as usize;
        let chars: Vec<char> = self.search.chars().collect();
        let tail: String = chars[chars.len().saturating_sub(max_chars)..].iter().collect();
        let cursor_x = draw_text(content, w, h, &tail, text_x0, text_y0, SEARCH_FONT_SCALE, text_bgr);
        if self.cursor_on {
            draw_rect(content, w, h, cursor_x + 2, text_y0, 2, font::GLYPH_HEIGHT * SEARCH_FONT_SCALE, text_bgr);
        }
    }

    /// A thin bar in the panel's padding band showing where the visible
    /// window sits in the full list -- along the bottom for horizontal
    /// strips, down the inner side for the vertical strip and grid. Only
    /// drawn when there is something to scroll to.
    fn draw_scroll_indicator(&self, content: &mut [u8], scroll: f64) {
        let l = &self.layout;
        let max = self.max_scroll();
        if max <= 0.0 {
            return;
        }
        const THICK: i32 = 3;
        const INSET: i32 = 3; // from the panel edge
        let view = l.view_len() as f64;
        let total = view + max;
        let (track_len, cross_len) = match l.axis {
            Axis::X => (l.panel_w, l.panel_h),
            Axis::Y => (l.panel_h, l.panel_w),
        };
        let track_pad = (self.theme.window_corner_radius.min(track_len / 2)).max(INSET + THICK);
        let track = (track_len - 2 * track_pad).max(1) as f64;
        let thumb = (track * view / total).clamp(12.0, track);
        let off = track_pad as f64 + (track - thumb) * (scroll / max).clamp(0.0, 1.0);
        let c = self.theme.highlight_border.0;
        let rgb = [c[0], c[1], c[2]];
        let a = (c[3] as f64 / 255.0) * 0.55;
        let (tw, th) = match l.axis {
            Axis::X => (thumb.round() as i32, THICK),
            Axis::Y => (THICK, thumb.round() as i32),
        };
        let (x0, y0) = match l.axis {
            Axis::X => (off.round() as i32, cross_len - INSET - THICK),
            Axis::Y => (cross_len - INSET - THICK, off.round() as i32),
        };
        let r = THICK / 2 + 1;
        for ly in 0..th {
            for lx in 0..tw {
                let cov = rounded_rect_coverage(lx, ly, tw, th, r);
                if cov <= 0.0 {
                    continue;
                }
                let di = (((l.panel_y + y0 + ly) * l.group_w + x0 + lx) * 4) as usize;
                blend_over(content, di, rgb, a * cov);
            }
        }
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        self.needs_redraw = false;
        self.cursor_on = self.cursor_phase(Instant::now());
        let l = self.layout.clone();
        let (gw, gh) = (l.group_w, l.group_h);
        let (sw, sh) = (l.surf_w, l.surf_h);

        let mut content = vec![0u8; (gw * gh * 4) as usize];
        self.render_content(&mut content);

        let tf = self.transform();
        let (buffer, canvas) = self
            .pool
            .create_buffer(sw, sh, sw * 4, wl_shm::Format::Argb8888)
            .expect("buffer alloc failed");

        // `canvas` can be a few bytes larger than the buffer: SlotPool pads
        // the underlying slot up to a 64-byte alignment boundary internally
        // but doesn't trim `create_buffer`'s returned slice back down to
        // `width * height * stride` (unlike `Buffer::canvas()`, which
        // does). Always work on the exact buffer-sized prefix, and clear it
        // since pool slots are recycled.
        let canvas = &mut canvas[..(sw * sh * 4) as usize];
        canvas.fill(0);

        // Slide, pop, fade or nothing: whatever the configured style makes
        // of this instant of opening or closing.
        let (dx, dy) = l.slide_offset(tf.hidden);
        composite_group(canvas, sw, sh, &content, gw, gh, (l.group_x + dx, l.group_y + dy), tf.scale, tf.alpha);

        self.layer.wl_surface().attach(Some(buffer.wl_buffer()), 0, 0);
        self.layer.wl_surface().damage_buffer(0, 0, sw, sh);
        self.layer.wl_surface().frame(qh, self.layer.wl_surface().clone());
        self.frame_pending = true;
        self.layer.commit();
    }
}

/// Draws `text` (folded to uppercase glyphs; unsupported characters are
/// skipped but still ignored gracefully) left-to-right starting at
/// (x0, y0), each font pixel drawn as a `scale`x`scale` block. Returns the
/// x position right after the last character, for placing a cursor.
fn draw_text(dst: &mut [u8], dst_w: i32, dst_h: i32, text: &str, x0: i32, y0: i32, scale: i32, color_bgr: [u8; 3]) -> i32 {
    let advance = (font::GLYPH_WIDTH + 1) * scale;
    let mut x = x0;
    for ch in text.chars() {
        if let Some(rows) = font::glyph(ch) {
            for (row_i, row_bits) in rows.iter().enumerate() {
                for col in 0..font::GLYPH_WIDTH {
                    if row_bits & (1 << (font::GLYPH_WIDTH - 1 - col)) != 0 {
                        draw_rect(dst, dst_w, dst_h, x + col * scale, y0 + row_i as i32 * scale, scale, scale, color_bgr);
                    }
                }
            }
        }
        x += advance;
    }
    x
}

fn draw_rect(dst: &mut [u8], dst_w: i32, dst_h: i32, x0: i32, y0: i32, w: i32, h: i32, color_bgr: [u8; 3]) {
    for y in y0..y0 + h {
        if y < 0 || y >= dst_h {
            continue;
        }
        for x in x0..x0 + w {
            if x < 0 || x >= dst_w {
                continue;
            }
            let di = ((y * dst_w + x) * 4) as usize;
            dst[di] = color_bgr[0];
            dst[di + 1] = color_bgr[1];
            dst[di + 2] = color_bgr[2];
            dst[di + 3] = 255;
        }
    }
}

/// A rounded-rect clip region at the origin of the destination buffer --
/// the icon panel. Anything drawn through it is cut to the panel's bounds
/// and antialiased along its rounded corners.
#[derive(Clone, Copy)]
struct Clip {
    /// Top-left of the region in destination coordinates.
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
}

impl Clip {
    /// True if every pixel of the half-open box `[x0, x1) x [y0, y1)` is
    /// fully inside the region -- i.e. it stays clear of the rounded
    /// corners -- so per-pixel coverage can be skipped for it.
    fn solid_contains(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> bool {
        x0 >= self.x + self.radius && y0 >= self.y + self.radius && x1 <= self.x + self.w - self.radius && y1 <= self.y + self.h - self.radius
    }

    /// Coverage of the clip region at destination pixel (x, y); 0.0 outside.
    fn coverage(&self, x: i32, y: i32) -> f64 {
        let (x, y) = (x - self.x, y - self.y);
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return 0.0;
        }
        rounded_rect_coverage(x, y, self.w, self.h, self.radius)
    }
}

/// Sampling taps along one axis for scaling `src_len` source texels about
/// `centre` by `scale`, for destination coordinates `lo..hi`: the two source
/// indices to blend and the weight of the second, or `None` where the
/// destination pixel falls outside the source. Computed once per row and
/// column instead of once per pixel.
fn axis_taps(lo: i32, hi: i32, centre: f64, scale: f64, src_len: i32) -> Vec<Option<(usize, usize, f32)>> {
    (lo..hi)
        .map(|d| {
            let s = (d as f64 + 0.5 - centre) / scale + src_len as f64 / 2.0 - 0.5;
            if s < -0.5 || s > src_len as f64 - 0.5 {
                return None;
            }
            let f = s.floor();
            let last = src_len - 1;
            let i0 = (f as i32).clamp(0, last) as usize;
            let i1 = (f as i32 + 1).clamp(0, last) as usize;
            Some((i0, i1, (s - f) as f32))
        })
        .collect()
}

/// Composite one thumbnail onto `dst` (BGRA) through its shape `mask`, with
/// its top-left at (x0, y0) *at natural size*, grown or shrunk by `scale`
/// about its own centre, at overall opacity `alpha`, and cut to `clip`.
///
/// At natural size this is a straight masked copy. Otherwise every
/// destination pixel is mapped back into the thumbnail and sampled
/// bilinearly, so growing a thumbnail stays smooth rather than blocky.
/// Colour is weighted by coverage (picture alpha times mask) so a
/// transparent letterbox bar or a half-covered mask edge doesn't drag dark
/// fringes into the picture; fully opaque interior pixels, which are nearly
/// all of them, take a cheaper path.
#[allow(clippy::too_many_arguments)]
/// Decode every cached thumbnail and fit it to the cell size (the cache keeps
/// the wallpaper's own aspect ratio, so this is where it becomes a cover-crop
/// or a letterbox, `thumb_fit`). Done once, up front, across all cores: the
/// result keeps the order of `images`, and wallpapers whose thumbnail is
/// missing or fails to decode are left out.
fn load_entries(cfg: &Config, theme: &Theme, images: &[String]) -> Vec<Entry> {
    let (cell_w, cell_h) = theme.cell_size();
    images
        .par_iter()
        .filter_map(|name| {
            let img = image::open(thumb_path(cfg, name)).ok()?;
            let rgba = fit_to_cell(&img, cell_w as u32, cell_h as u32, theme.thumb_fit);
            let mtime = std::fs::metadata(crate::images::full_path(cfg, name))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            Some(Entry {
                opaque: rgba.as_raw().chunks_exact(4).all(|p| p[3] == 255),
                filename: name.clone(),
                mtime,
                rgba,
            })
        })
        .collect()
}

/// Display order of every entry for a sort mode and favorites set.
fn compute_order(entries: &[Entry], mode: SortMode, favorites: &HashSet<String>, seed: u64) -> Vec<usize> {
    let items: Vec<crate::sorting::Item> = entries.iter().map(|e| crate::sorting::Item { path: &e.filename, mtime: e.mtime }).collect();
    crate::sorting::order(&items, mode, favorites, seed)
}

/// Coverage (0..=1) of a five-pointed star, outer radius `r`, centred at
/// `(cx, cy)`, over the pixel whose top-left is `(px, py)`; 4x4 supersampled.
fn star_coverage(px: i32, py: i32, cx: f64, cy: f64, r: f64) -> f64 {
    star_coverage_sized(px as f64, py as f64, 1.0, cx, cy, r)
}

/// As `star_coverage`, for a square footprint of side `size` with its
/// top-left at `(px, py)` -- the card painter's, where one screen pixel
/// covers more or fewer card pixels as the card is shrunk or enlarged.
fn star_coverage_sized(px: f64, py: f64, size: f64, cx: f64, cy: f64, r: f64) -> f64 {
    let pts: Vec<(f64, f64)> = (0..10)
        .map(|i| {
            let a = -std::f64::consts::FRAC_PI_2 + i as f64 * std::f64::consts::PI / 5.0;
            let rad = if i % 2 == 0 { r } else { r * 0.42 };
            (cx + rad * a.cos(), cy + rad * a.sin())
        })
        .collect();
    let mut hit = 0;
    for sy in 0..4 {
        for sx in 0..4 {
            let (x, y) = (px + size * (sx as f64 + 0.5) / 4.0, py + size * (sy as f64 + 0.5) / 4.0);
            let mut inside = false;
            let mut j = pts.len() - 1;
            for i in 0..pts.len() {
                let ((xi, yi), (xj, yj)) = (pts[i], pts[j]);
                if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                    inside = !inside;
                }
                j = i;
            }
            hit += inside as u32;
        }
    }
    hit as f64 / 16.0
}

/// Paint the favorite star with a dark halo behind it so it reads on any
/// thumbnail, honouring the panel's rounded clip.
#[allow(clippy::too_many_arguments)]
fn draw_star(dst: &mut [u8], w: i32, h: i32, cx: f64, cy: f64, r: f64, rgb: [u8; 3], alpha: f64, clip: Clip) {
    let reach = (r * 1.5).ceil() as i32 + 1;
    for y in (cy as i32 - reach)..=(cy as i32 + reach) {
        for x in (cx as i32 - reach)..=(cx as i32 + reach) {
            if x < 0 || y < 0 || x >= w || y >= h {
                continue;
            }
            let clipped = clip.coverage(x, y);
            if clipped <= 0.0 {
                continue;
            }
            let i = ((y * w + x) * 4) as usize;
            let halo = star_coverage(x, y, cx, cy, r * 1.35);
            if halo > 0.0 {
                blend_over(dst, i, [0, 0, 0], 0.45 * halo * alpha * clipped);
            }
            let star = star_coverage(x, y, cx, cy, r);
            if star > 0.0 {
                blend_over(dst, i, rgb, star * alpha * clipped);
            }
        }
    }
}

fn blit_cell(dst: &mut [u8], dst_w: i32, dst_h: i32, src: &RgbaImage, mask: &[u8], x0: i32, y0: i32, scale: f64, alpha: f64, clip: Clip) {
    if alpha <= 0.0 || scale <= 0.0 {
        return;
    }
    let (sw, sh) = (src.width() as i32, src.height() as i32);
    let raw = src.as_raw();

    if (scale - 1.0).abs() < 0.002 {
        let solid = clip.solid_contains(x0.max(0), y0.max(0), (x0 + sw).min(dst_w), (y0 + sh).min(dst_h));
        for sy in 0..sh {
            let dy = y0 + sy;
            if dy < 0 || dy >= dst_h {
                continue;
            }
            for sx in 0..sw {
                let dx = x0 + sx;
                if dx < 0 || dx >= dst_w {
                    continue;
                }
                let i = (sy * sw + sx) as usize;
                let m = mask[i];
                if m == 0 {
                    continue; // outside the shape, leave the panel showing
                }
                let clipped = if solid { 1.0 } else { clip.coverage(dx, dy) };
                if clipped <= 0.0 {
                    continue;
                }
                let sp = &raw[i * 4..i * 4 + 4];
                let a = (sp[3] as f64 / 255.0) * (m as f64 / 255.0) * alpha * clipped;
                blend_over(dst, ((dy * dst_w + dx) * 4) as usize, [sp[0], sp[1], sp[2]], a);
            }
        }
        return;
    }

    let (cx, cy) = (x0 as f64 + sw as f64 / 2.0, y0 as f64 + sh as f64 / 2.0);
    let (hw, hh) = (sw as f64 * scale / 2.0, sh as f64 * scale / 2.0);
    let (bx0, bx1) = (((cx - hw).floor() as i32).max(0), ((cx + hw).ceil() as i32).min(dst_w));
    let (by0, by1) = (((cy - hh).floor() as i32).max(0), ((cy + hh).ceil() as i32).min(dst_h));
    if bx0 >= bx1 || by0 >= by1 {
        return;
    }
    let xt = axis_taps(bx0, bx1, cx, scale, sw);
    let yt = axis_taps(by0, by1, cy, scale, sh);
    let solid = clip.solid_contains(bx0, by0, bx1, by1);
    let alpha = alpha as f32;
    let swu = sw as usize;

    for (j, ty) in yt.iter().enumerate() {
        let Some((r0, r1, fy)) = *ty else { continue };
        let dy = by0 + j as i32;
        for (i, tx) in xt.iter().enumerate() {
            let Some((c0, c1, fx)) = *tx else { continue };
            let dx = bx0 + i as i32;
            let (i00, i10, i01, i11) = (r0 * swu + c0, r0 * swu + c1, r1 * swu + c0, r1 * swu + c1);
            let (w00, w10, w01, w11) = ((1.0 - fx) * (1.0 - fy), fx * (1.0 - fy), (1.0 - fx) * fy, fx * fy);

            let (m00, m10, m01, m11) = (mask[i00], mask[i10], mask[i01], mask[i11]);
            let (a00, a10, a01, a11) = (raw[i00 * 4 + 3], raw[i10 * 4 + 3], raw[i01 * 4 + 3], raw[i11 * 4 + 3]);
            let opaque = m00 == 255 && m10 == 255 && m01 == 255 && m11 == 255 && a00 == 255 && a10 == 255 && a01 == 255 && a11 == 255;

            let (rgb, cov) = if opaque {
                let ch = |c: usize| (raw[i00 * 4 + c] as f32 * w00 + raw[i10 * 4 + c] as f32 * w10 + raw[i01 * 4 + c] as f32 * w01 + raw[i11 * 4 + c] as f32 * w11 + 0.5) as u8;
                ([ch(0), ch(1), ch(2)], 1.0f32)
            } else {
                let k = |m: u8, a: u8, w: f32| m as f32 * a as f32 * w / 65025.0;
                let (k00, k10, k01, k11) = (k(m00, a00, w00), k(m10, a10, w10), k(m01, a01, w01), k(m11, a11, w11));
                let cov = k00 + k10 + k01 + k11;
                if cov <= 0.0 {
                    continue;
                }
                let ch = |c: usize| ((raw[i00 * 4 + c] as f32 * k00 + raw[i10 * 4 + c] as f32 * k10 + raw[i01 * 4 + c] as f32 * k01 + raw[i11 * 4 + c] as f32 * k11) / cov + 0.5) as u8;
                ([ch(0), ch(1), ch(2)], cov.min(1.0))
            };

            let clipped = if solid { 1.0 } else { clip.coverage(dx, dy) as f32 };
            if clipped <= 0.0 {
                continue;
            }
            blend_over(dst, ((dy * dst_w + dx) * 4) as usize, rgb, (cov * alpha * clipped) as f64);
        }
    }
}

/// Draws the selection ring: a `width`-px band hugging the outside of the
/// thumbnail's shape, centred on `centre` (content space) and grown by
/// `scale` with it. `geom` is the shape at natural `size`; distances are
/// scaled with the shape, so the band keeps its pixel width while the shape
/// beneath it grows. Alpha-blended on top of whatever is already there and
/// cut to `clip`, like the thumbnails are.
#[allow(clippy::too_many_arguments)]
fn draw_ring(dst: &mut [u8], dst_w: i32, dst_h: i32, geom: &Geometry, centre: (f64, f64), size: (i32, i32), scale: f64, width: i32, rgba: [u8; 4], alpha: f64, clip: Clip) {
    if width <= 0 || alpha <= 0.0 {
        return;
    }
    let rgb = [rgba[0], rgba[1], rgba[2]];
    let base_alpha = rgba[3] as f64 / 255.0 * alpha;
    let wf = width as f64;
    let (cx, cy) = centre;
    let (hw, hh) = (size.0 as f64 * scale / 2.0 + wf + 2.0, size.1 as f64 * scale / 2.0 + wf + 2.0);
    for dy in ((cy - hh).floor() as i32).max(0)..((cy + hh).ceil() as i32).min(dst_h) {
        for dx in ((cx - hw).floor() as i32).max(0)..((cx + hw).ceil() as i32).min(dst_w) {
            // Distance to the (scaled) outline, negative inside it.
            let d = geom.sdf((dx as f64 + 0.5 - cx) / scale, (dy as f64 + 0.5 - cy) / scale) * scale;
            if d > wf + 1.0 || d < -1.0 {
                continue; // nowhere near the band
            }
            let clipped = clip.coverage(dx, dy);
            if clipped <= 0.0 {
                continue;
            }
            // The ring is the annulus between the outline and the outline
            // pushed out by `width`: the outer coverage minus whatever the
            // inner one already covers. Both edges antialias for free.
            let outer = (0.5 - (d - wf)).clamp(0.0, 1.0);
            let inner = (0.5 - d).clamp(0.0, 1.0);
            let cov = outer * (1.0 - inner);
            if cov <= 0.0 {
                continue; // interior belongs to the thumbnail, not the ring
            }
            blend_over(dst, ((dy * dst_w + dx) * 4) as usize, rgb, base_alpha * cov * clipped);
        }
    }
}

/// Place the rendered group (premultiplied BGRA, `gw`x`gh`) into the surface
/// canvas with its top-left at `origin`, scaled about its own centre and
/// faded by `alpha`. With neither scale nor fade this is a plain row copy of
/// whatever lands inside the surface -- which is how the edge slide works,
/// since the compositor clips the surface at the screen edge.
#[allow(clippy::too_many_arguments)]
fn composite_group(canvas: &mut [u8], sw: i32, sh: i32, content: &[u8], gw: i32, gh: i32, origin: (i32, i32), scale: f64, alpha: f64) {
    let (ox, oy) = origin;
    if alpha <= 0.0 || scale <= 0.0 {
        return;
    }
    if (scale - 1.0).abs() < 0.001 && alpha >= 0.999 {
        let x_lo = (-ox).max(0);
        let x_hi = (sw - ox).min(gw);
        if x_hi <= x_lo {
            return;
        }
        for y in 0..gh {
            let dy = oy + y;
            if dy < 0 || dy >= sh {
                continue;
            }
            let src = ((y * gw + x_lo) * 4) as usize;
            let dst = ((dy * sw + ox + x_lo) * 4) as usize;
            let len = ((x_hi - x_lo) * 4) as usize;
            canvas[dst..dst + len].copy_from_slice(&content[src..src + len]);
        }
        return;
    }

    let (cx, cy) = (ox as f64 + gw as f64 / 2.0, oy as f64 + gh as f64 / 2.0);
    let (hw, hh) = (gw as f64 * scale / 2.0, gh as f64 * scale / 2.0);
    let (bx0, bx1) = (((cx - hw).floor() as i32).max(0), ((cx + hw).ceil() as i32).min(sw));
    let (by0, by1) = (((cy - hh).floor() as i32).max(0), ((cy + hh).ceil() as i32).min(sh));
    if bx0 >= bx1 || by0 >= by1 {
        return;
    }
    let xt = axis_taps(bx0, bx1, cx, scale, gw);
    let yt = axis_taps(by0, by1, cy, scale, gh);
    let alpha = alpha as f32;
    let gwu = gw as usize;

    for (j, ty) in yt.iter().enumerate() {
        let Some((r0, r1, fy)) = *ty else { continue };
        let dy = by0 + j as i32;
        for (i, tx) in xt.iter().enumerate() {
            let Some((c0, c1, fx)) = *tx else { continue };
            let (i00, i10, i01, i11) = ((r0 * gwu + c0) * 4, (r0 * gwu + c1) * 4, (r1 * gwu + c0) * 4, (r1 * gwu + c1) * 4);
            // Fully transparent neighbourhood (the margin around the panel
            // and the gap above the pill): nothing to write.
            if content[i00 + 3] == 0 && content[i10 + 3] == 0 && content[i01 + 3] == 0 && content[i11 + 3] == 0 {
                continue;
            }
            let (w00, w10, w01, w11) = ((1.0 - fx) * (1.0 - fy) * alpha, fx * (1.0 - fy) * alpha, (1.0 - fx) * fy * alpha, fx * fy * alpha);
            let di = ((dy * sw + bx0 + i as i32) * 4) as usize;
            for c in 0..4 {
                let v = content[i00 + c] as f32 * w00 + content[i10 + c] as f32 * w10 + content[i01 + c] as f32 * w01 + content[i11 + c] as f32 * w11;
                canvas[di + c] = (v + 0.5) as u8;
            }
        }
    }
}

/// How a card is painted onto the stage.
#[derive(Clone, Copy)]
struct CardPaint {
    /// Multiplier on the card's colour.
    shade: f32,
    /// Overall opacity.
    alpha: f32,
    /// Selection frame: width in the card's own pixels, colour, and how much
    /// of it to show.
    ring_width: f64,
    ring_rgba: [u8; 4],
    ring_alpha: f32,
    /// A star in the card's own pixel space (so it tilts with the card).
    badge: Option<Badge>,
}

/// A favorite star, in card pixels.
#[derive(Clone, Copy)]
struct Badge {
    cx: f64,
    cy: f64,
    r: f64,
    rgb: [f32; 3],
}

/// The badge for a `cw` x `ch` card from the theme, or `None` if off.
fn badge_for(t: &Theme, cw: f64, ch: f64) -> Option<Badge> {
    if !t.favorite_badge {
        return None;
    }
    let r = (cw.min(ch) * t.favorite_badge_size / 100.0).max(3.0);
    let m = r * 1.6;
    let c = t.favorite_badge_color.0;
    Some(Badge { cx: cw - m, cy: m, r, rgb: [c[0] as f32, c[1] as f32, c[2] as f32] })
}

/// Is the surface-local point on the visible part of the card -- inside its
/// projected quad and inside its shape (a rounded or slanted card isn't
/// clickable in the corners it cuts away)?
fn card_hit(quad: Quad, cw: f64, ch: f64, geom: &Geometry, x: f64, y: f64) -> bool {
    let Some((u, v)) = Homography::from_quad(quad).and_then(|h| h.to_card(x, y)) else {
        return false;
    };
    (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) && geom.sdf(u * cw - cw / 2.0, v * ch - ch / 2.0) <= 0.0
}

/// Everything about one card that is the same for every pixel of it, worked
/// out once per frame.
struct CardJob<'a> {
    src: &'a RgbaImage,
    opaque: bool,
    geom: &'a Geometry,
    /// Half extents, in card pixels from its centre, of a box that is
    /// certainly entirely inside the shape -- there the distance field can be
    /// skipped. Only the rounded rectangle has one.
    core: Option<(f64, f64)>,
    /// Row-major inverse of the card's homography (screen -> card, pre-divide).
    inv: [f64; 9],
    /// Screen pixels per card pixel, on average: scales card distances into
    /// screen distances so edges stay one pixel soft however far the card has
    /// been shrunk.
    k: f64,
    ring: f64,
    ring_rgb: [f32; 3],
    ring_base: f32,
    shade: f32,
    alpha: f32,
    badge: Option<Badge>,
    /// Screen box the card can touch (including its frame), clipped to the
    /// canvas: `x0, y0, x1, y1`, half-open.
    bbox: (i32, i32, i32, i32),
}

/// Work out a card's per-frame constants. `None` if it is degenerate or off
/// the canvas entirely.
fn prepare_card<'a>(dst_w: i32, dst_h: i32, src: &'a RgbaImage, opaque: bool, geom: &'a Geometry, quad: Quad, paint: CardPaint) -> Option<CardJob<'a>> {
    if paint.alpha <= 0.0 {
        return None;
    }
    let hom = Homography::from_quad(quad)?;
    let (cw, ch) = (src.width() as f64, src.height() as f64);
    let mut area = 0.0;
    for i in 0..4 {
        let (p, q) = (quad[i], quad[(i + 1) % 4]);
        area += p.0 * q.1 - q.0 * p.1;
    }
    let k = (area.abs() / 2.0 / (cw * ch)).sqrt();
    if k <= 1e-6 {
        return None;
    }
    let ring = if paint.ring_alpha > 0.0 { paint.ring_width.max(0.0) } else { 0.0 };
    let margin = (ring * k).ceil() + 2.0;
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for (x, y) in quad {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    let bbox = (((x0 - margin).floor() as i32).max(0), ((y0 - margin).floor() as i32).max(0), ((x1 + margin).ceil() as i32).min(dst_w), ((y1 + margin).ceil() as i32).min(dst_h));
    if bbox.0 >= bbox.2 || bbox.1 >= bbox.3 {
        return None;
    }
    Some(CardJob {
        src,
        opaque,
        geom,
        core: geom.core(1.0 / k + 1.0),
        inv: hom.inverse(),
        k,
        ring,
        ring_rgb: [paint.ring_rgba[0] as f32, paint.ring_rgba[1] as f32, paint.ring_rgba[2] as f32],
        ring_base: paint.ring_rgba[3] as f32 / 255.0 * paint.ring_alpha * paint.alpha,
        shade: paint.shade,
        alpha: paint.alpha,
        badge: paint.badge,
        bbox,
    })
}

/// Add a source colour *behind* what a premultiplied BGRA pixel already
/// holds: the front-to-back counterpart of `blend_over`.
#[inline]
fn blend_under(px: &mut [u8], rgb: [f32; 3], a: f32) {
    let k = a * (1.0 - px[3] as f32 / 255.0);
    px[0] = (px[0] as f32 + rgb[2] * k + 0.5).min(255.0) as u8;
    px[1] = (px[1] as f32 + rgb[1] * k + 0.5).min(255.0) as u8;
    px[2] = (px[2] as f32 + rgb[0] * k + 0.5).min(255.0) as u8;
    px[3] = (px[3] as f32 + 255.0 * k + 0.5).min(255.0) as u8;
}

/// Paint one card into `layer`, a transparent premultiplied BGRA buffer
/// holding rows `row0..row0 + rows` of the canvas (`w` pixels wide). Cards
/// must be painted nearest first: a pixel that is already solid is skipped
/// outright, which is what keeps a deck of overlapping cards cheap.
///
/// Each pixel is mapped back through the homography into the card's own pixel
/// grid, where the thumbnail is sampled bilinearly and the shape's distance
/// field gives both the antialiased silhouette and the selection frame -- so
/// the frame follows the card exactly through any tilt.
fn paint_job_rows(layer: &mut [u8], w: i32, row0: i32, rows: i32, job: &CardJob, clip: Clip) {
    let (bx0, by0, bx1, by1) = job.bbox;
    let (ya, yb) = (by0.max(row0), by1.min(row0 + rows));
    if ya >= yb {
        return;
    }
    let (sw, sh) = (job.src.width() as i32, job.src.height() as i32);
    let (cw, ch) = (sw as f64, sh as f64);
    let raw = job.src.as_raw();
    let m = &job.inv;
    let solid = clip.solid_contains(bx0, ya, bx1, yb);
    let (shade, alpha) = (job.shade, job.alpha);

    for dy in ya..yb {
        // The inverse map is linear in (x, y) before the divide, so step it
        // along the row instead of multiplying out a matrix per pixel.
        let (fx, fy) = (bx0 as f64 + 0.5, dy as f64 + 0.5);
        let (mut un, mut vn, mut wn) = (m[0] * fx + m[1] * fy + m[2], m[3] * fx + m[4] * fy + m[5], m[6] * fx + m[7] * fy + m[8]);
        let row = ((dy - row0) * w) as usize;
        for dx in bx0..bx1 {
            let (cu, cv, cwd) = (un, vn, wn);
            un += m[0];
            vn += m[3];
            wn += m[6];
            let i = (row + dx as usize) * 4;
            if layer[i + 3] >= 253 || cwd <= 1e-9 {
                continue; // already solid from a nearer card, or behind the camera
            }
            let (lx, ly) = (cu / cwd * cw, cv / cwd * ch);
            let (px, py) = (lx - cw / 2.0, ly - ch / 2.0);
            // Deep inside a rounded card nothing needs the distance field.
            let deep = job.core.is_some_and(|(cx, cy)| px.abs() < cx && py.abs() < cy);
            let (inside, frame) = if deep {
                (1.0f32, 0.0f32)
            } else {
                let d = job.geom.sdf(px, py);
                let inside = (0.5 - d * job.k).clamp(0.0, 1.0) as f32;
                let frame = if job.ring > 0.0 { ((0.5 - (d - job.ring) * job.k).clamp(0.0, 1.0) as f32) * (1.0 - inside) } else { 0.0 };
                (inside, frame)
            };
            if inside <= 0.0 && frame <= 0.0 {
                continue;
            }
            let clipped = if solid { 1.0 } else { clip.coverage(dx, dy) as f32 };
            if clipped <= 0.0 {
                continue;
            }
            let px_out = &mut layer[i..i + 4];

            // The frame is in front of its card, so it goes down first.
            if frame > 0.0 && job.ring_base > 0.0 {
                blend_under(px_out, job.ring_rgb, frame * clipped * job.ring_base);
            }
            if inside > 0.0 {
                if let Some(b) = job.badge {
                    // In front of the thumbnail: the star, then its dark halo.
                    let foot = (1.0 / job.k).max(1.0); // card pixels under one screen pixel
                    if (lx - b.cx).abs() < b.r * 1.5 + foot && (ly - b.cy).abs() < b.r * 1.5 + foot {
                        let (sx, sy) = (lx - foot / 2.0, ly - foot / 2.0);
                        let star = star_coverage_sized(sx, sy, foot, b.cx, b.cy, b.r);
                        if star > 0.0 {
                            blend_under(px_out, b.rgb, star as f32 * inside * clipped * alpha);
                        }
                        let halo = star_coverage_sized(sx, sy, foot, b.cx, b.cy, b.r * 1.35);
                        if halo > 0.0 {
                            blend_under(px_out, [0.0, 0.0, 0.0], 0.45 * halo as f32 * inside * clipped * alpha);
                        }
                    }
                }
                // Bilinear sample, clamped to the card's edge texels.
                let (ux, uy) = (lx - 0.5, ly - 0.5);
                let (ix, iy) = (ux.floor(), uy.floor());
                let (tx, ty) = ((ux - ix) as f32, (uy - iy) as f32);
                let (x0, y0) = ((ix as i32).clamp(0, sw - 1), (iy as i32).clamp(0, sh - 1));
                let (x1, y1) = (((ix as i32) + 1).clamp(0, sw - 1), ((iy as i32) + 1).clamp(0, sh - 1));
                let (i00, i10, i01, i11) = (((y0 * sw + x0) * 4) as usize, ((y0 * sw + x1) * 4) as usize, ((y1 * sw + x0) * 4) as usize, ((y1 * sw + x1) * 4) as usize);
                let (w00, w10, w01, w11) = ((1.0 - tx) * (1.0 - ty), tx * (1.0 - ty), (1.0 - tx) * ty, tx * ty);
                let chan = |c: usize| raw[i00 + c] as f32 * w00 + raw[i10 + c] as f32 * w10 + raw[i01 + c] as f32 * w01 + raw[i11 + c] as f32 * w11;
                let tex_a = if job.opaque { 1.0 } else { chan(3) / 255.0 };
                blend_under(px_out, [chan(0) * shade, chan(1) * shade, chan(2) * shade], inside * clipped * alpha * tex_a);
            }
        }
    }
}

/// Paint cards (nearest first) onto the premultiplied canvas. The work is cut
/// into bands of rows and spread over the thread pool: every band paints all
/// the cards into its own transparent layer, nearest first, then lays that
/// over the canvas.
fn paint_cards(dst: &mut [u8], dst_w: i32, dst_h: i32, jobs: &[CardJob], clip: Clip) {
    if jobs.is_empty() || dst_w <= 0 || dst_h <= 0 {
        return;
    }
    let y_lo = jobs.iter().map(|j| j.bbox.1).min().unwrap_or(0).max(0);
    let y_hi = jobs.iter().map(|j| j.bbox.3).max().unwrap_or(0).min(dst_h);
    let (x_lo, x_hi) = (jobs.iter().map(|j| j.bbox.0).min().unwrap_or(0).max(0), jobs.iter().map(|j| j.bbox.2).max().unwrap_or(0).min(dst_w));
    if y_lo >= y_hi || x_lo >= x_hi {
        return;
    }
    const BAND: usize = 12;
    let row_bytes = dst_w as usize * 4;
    dst[y_lo as usize * row_bytes..y_hi as usize * row_bytes]
        .par_chunks_mut(row_bytes * BAND)
        .enumerate()
        .for_each(|(band, chunk)| {
            let row0 = y_lo + (band * BAND) as i32;
            let rows = (chunk.len() / row_bytes) as i32;
            let mut layer = vec![0u8; chunk.len()];
            for job in jobs {
                paint_job_rows(&mut layer, dst_w, row0, rows, job, clip);
            }
            for r in 0..rows as usize {
                for x in x_lo as usize..x_hi as usize {
                    let i = r * row_bytes + x * 4;
                    let la = layer[i + 3];
                    if la == 0 {
                        continue;
                    }
                    let keep = 255 - la as u32;
                    for c in 0..4 {
                        chunk[i + c] = (layer[i + c] as u32 + (chunk[i + c] as u32 * keep + 127) / 255).min(255) as u8;
                    }
                }
            }
        });
}

/// Paint one card onto `dst` -- the single-card form of `paint_cards`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn blit_card(dst: &mut [u8], dst_w: i32, dst_h: i32, src: &RgbaImage, geom: &Geometry, quad: Quad, paint: CardPaint, clip: Clip) {
    let opaque = src.as_raw().chunks_exact(4).all(|p| p[3] == 255);
    let jobs: Vec<CardJob> = prepare_card(dst_w, dst_h, src, opaque, geom, quad, paint).into_iter().collect();
    paint_cards(dst, dst_w, dst_h, &jobs, clip);
}

/// Turn a cached thumbnail (the wallpaper's own aspect ratio) into exactly
/// a `w`x`h` cell. `Cover` fills the cell and crops the overflow; `Contain`
/// shows the whole picture and leaves the rest of the cell transparent.
fn fit_to_cell(img: &DynamicImage, w: u32, h: u32, fit: Fit) -> RgbaImage {
    match fit {
        Fit::Cover => img.resize_to_fill(w, h, FilterType::Triangle).to_rgba8(),
        Fit::Contain => {
            let inner = img.resize(w, h, FilterType::Triangle).to_rgba8();
            let mut cell = RgbaImage::new(w, h);
            image::imageops::replace(&mut cell, &inner, ((w - inner.width()) / 2) as i64, ((h - inner.height()) / 2) as i64);
            cell
        }
    }
}

/// Wrap `index + delta` into `[0, len)`, looping past either end. `len` must
/// be > 0 -- callers already guard on `filtered` being non-empty.
fn wrap_index(index: usize, delta: i32, len: usize) -> usize {
    let len = len as i32;
    (((index as i32 + delta) % len + len) % len) as usize
}

/// How much of the pixel at (x, y) is covered by a `w`x`h` rounded rect whose
/// top-left corner is the origin -- 0.0 outside, 1.0 inside, fractional along
/// the edge. That fractional band is the antialiasing: a corner pixel that's
/// 40% inside the curve contributes 40% alpha instead of being a hard in/out
/// decision, which is what removes the staircase jaggies on rounded corners.
///
/// Implemented as the standard signed distance field for a rounded box:
/// `d` is the distance from the pixel center to the shape's edge (negative
/// inside), and coverage is that distance mapped across a one-pixel band.
/// One function handles corners, straight edges, inside and outside alike,
/// so callers never need to special-case the quadrants.
fn rounded_rect_coverage(x: i32, y: i32, w: i32, h: i32, radius: i32) -> f64 {
    // Cheap reject well outside the box, and the interior fast path -- only
    // pixels near an edge or corner need the distance computation, which
    // keeps this off the hot path for the bulk of a large fill.
    if x < -1 || y < -1 || x > w || y > h {
        return 0.0;
    }
    let inside_x = x >= 0 && x < w;
    let inside_y = y >= 0 && y < h;
    if radius <= 0 {
        return if inside_x && inside_y { 1.0 } else { 0.0 };
    }
    if (inside_y && x >= radius && x < w - radius) || (inside_x && y >= radius && y < h - radius) {
        return 1.0;
    }

    let (wf, hf) = (w as f64, h as f64);
    let r = (radius as f64).min(wf / 2.0).min(hf / 2.0).max(0.0);
    // Pixel center, relative to the box's center.
    let px = x as f64 + 0.5 - wf / 2.0;
    let py = y as f64 + 0.5 - hf / 2.0;
    let qx = px.abs() - (wf / 2.0 - r);
    let qy = py.abs() - (hf / 2.0 - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    let d = outside + inside - r;
    (0.5 - d).clamp(0.0, 1.0)
}

/// Composite a source color over one premultiplied BGRA pixel of the canvas.
/// `rgb` is the straight (non-premultiplied) source color, `alpha` its
/// coverage-scaled opacity in 0.0-1.0 -- this does the premultiplication, so
/// callers can keep thinking in plain colors.
///
/// This runs for every covered pixel of the panel, the search pill, every
/// thumbnail, and the ring -- once per frame while the panel is open, since
/// eased scroll/highlight motion means a full repaint every frame, not just
/// on the pixels that changed. That makes it the actual hot path, so it's
/// fixed-point integer math with an opaque fast path rather than the
/// straightforward per-channel `f64` version: converting `alpha` to a u32
/// once and reusing it avoids repeating float `round()`/`clamp()` four times
/// per pixel, and the `a >= 255` case (an opaque interior pixel, the common
/// case for most of the canvas) skips the blend entirely and just writes.
fn blend_over(dst: &mut [u8], di: usize, rgb: [u8; 3], alpha: f64) {
    let a = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32; // 0..=255
    if a == 0 {
        return;
    }
    if a >= 255 {
        dst[di] = rgb[2];
        dst[di + 1] = rgb[1];
        dst[di + 2] = rgb[0];
        dst[di + 3] = 255;
        return;
    }
    let inv = 255 - a;
    for (c_dst, c_src) in [(0usize, 2usize), (1, 1), (2, 0)] {
        let src = rgb[c_src] as u32 * a;
        let bg = dst[di + c_dst] as u32 * inv;
        dst[di + c_dst] = ((src + bg + 127) / 255) as u8;
    }
    let out_a = (a * 255 + dst[di + 3] as u32 * inv) / 255;
    dst[di + 3] = out_a.min(255) as u8;
}

// ---------------------------------------------------------------- handlers

impl CompositorHandler for Picker {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wayland_client::protocol::wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_surface::WlSurface, time: u32) {
        self.frame_pending = false;
        self.advance(time);
        self.kick(qh);
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for Picker {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for Picker {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if self.dismiss.as_ref().is_some_and(|d| d.layer.wl_surface() == layer.wl_surface()) {
            // Only the click-catcher went away: carry on without it.
            self.dismiss = None;
            return;
        }
        // The compositor is tearing us down -- no time for an animation,
        // just resolve as cancelled.
        self.result = Some(Selection::Cancelled);
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, configure: LayerSurfaceConfigure, _: u32) {
        if self.dismiss.as_ref().is_some_and(|d| d.layer.wl_surface() == layer.wl_surface()) {
            self.map_dismiss(configure.new_size);
            self.needs_redraw = true;
            return;
        }
        if self.probing {
            // First configure: the compositor reports the output size for
            // our full-screen-anchored probe. Fit the layout to it, then
            // switch the surface to its real anchor and size. No buffer has
            // been attached yet, so nothing was ever on screen.
            self.probing = false;
            let (sw, sh) = configure.new_size;
            let screen = (sw > 0 && sh > 0).then_some((sw as i32, sh as i32));
            self.layout = Layout::new(&self.theme, screen);
            let e = self.layout.edges;
            let mut anchor = Anchor::empty();
            if e.top { anchor |= Anchor::TOP; }
            if e.bottom { anchor |= Anchor::BOTTOM; }
            if e.left { anchor |= Anchor::LEFT; }
            if e.right { anchor |= Anchor::RIGHT; }
            self.layer.set_anchor(anchor);
            self.layer.set_size(self.layout.surf_w as u32, self.layout.surf_h as u32);
            self.layer.commit();

            // Counts may have shrunk to fit the screen, so everything
            // derived from them has to be re-based.
            let (main, cross) = self.layout.cell_origin(0);
            self.highlight_main = Eased::new(main);
            self.highlight_cross = Eased::new(cross);
            self.scroll = Eased::new(0.0);
            self.view_pos = Eased::new(0.0);
            if self.layout.loops(self.filtered.len()) {
                self.select_snapped(0); // an endless strip keeps the selection centred
            }

            // Open pointing at the wallpaper that's already showing.
            if let Some(entry_idx) = self.start_index.take() {
                if let Some(pos) = self.filtered.iter().position(|&e| e == entry_idx) {
                    self.select_snapped(pos);
                }
            }
        }
        self.configured = true;
        self.needs_redraw = true;
    }
}

impl SeatHandler for Picker {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, _: Capability) {}
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for Picker {
    fn pointer_frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        if self.is_closing() {
            return; // ignore input during the closing animation
        }
        for event in events {
            // Events on the click-catcher are in screen coordinates, so they
            // never go through the picker's own hit-testing: a left or right
            // click closes, moving over it just clears the hover. Scrolling is
            // the one thing that still works there.
            let on_dismiss = self.dismiss.as_ref().is_some_and(|d| d.layer.wl_surface() == &event.surface);
            if on_dismiss && !matches!(event.kind, PointerEventKind::Axis { .. }) {
                match event.kind {
                    PointerEventKind::Press { button, .. } if button == 0x110 || button == 0x111 => {
                        self.begin_close(Selection::Cancelled);
                    }
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        self.needs_redraw |= self.hover.take().is_some();
                    }
                    _ => {}
                }
                continue;
            }
            match event.kind {
                PointerEventKind::Motion { .. } | PointerEventKind::Enter { .. } => {
                    self.pointer_pos = event.position;
                    let new_hover = self.cell_at(event.position.0, event.position.1);
                    if new_hover != self.hover {
                        self.hover = new_hover;
                        if let Some(pos) = new_hover {
                            self.kbd_index = pos; // keep keyboard nav in sync with mouse
                        }
                        self.needs_redraw = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    self.hover = None;
                    self.needs_redraw = true;
                }
                PointerEventKind::Press { button, .. } if button == 0x110 /* BTN_LEFT */ => {
                    if self.is_view() {
                        // The selected card applies; any other card is brought
                        // to the middle first, like flicking through a deck.
                        match self.view_card_at(self.pointer_pos.0, self.pointer_pos.1) {
                            Some(pos) if pos == self.kbd_index => self.begin_close(Selection::Picked(self.filtered[pos])),
                            Some(pos) => self.set_kbd_cursor(pos as i32),
                            None if self.dismiss.is_some() && !self.in_group(self.pointer_pos.0, self.pointer_pos.1) => {
                                self.begin_close(Selection::Cancelled);
                            }
                            None => {}
                        }
                    } else if let Some(pos) = self.cell_at(self.pointer_pos.0, self.pointer_pos.1) {
                        self.begin_close(Selection::Picked(self.filtered[pos]));
                    } else if self.dismiss.is_some() && !self.in_group(self.pointer_pos.0, self.pointer_pos.1) {
                        // The picker's own surface also covers the margin
                        // around the group; a click there is outside it too.
                        self.begin_close(Selection::Cancelled);
                    }
                }
                PointerEventKind::Axis { horizontal, vertical, source, time, .. } => {
                    // Touchpads report a continuous stream of small deltas;
                    // mouse wheels report discrete "clicks" -- scale those
                    // up to feel like an actual scroll step.
                    let raw = if horizontal.absolute != 0.0 { horizontal.absolute } else { vertical.absolute };
                    let delta = if source == Some(wl_pointer::AxisSource::Wheel) {
                        raw.signum() * self.theme.wheel_step as f64
                    } else {
                        raw
                    };

                    if self.is_view() {
                        // One card per wheel notch (or per `wheel_step` px of
                        // touchpad swipe). There is no momentum here: the
                        // cards glide on their own as the position eases.
                        if self.last_axis_time.is_some_and(|last| time.wrapping_sub(last) > 150) {
                            self.wheel_accum = 0.0;
                        }
                        self.last_axis_time = Some(time);
                        self.wheel_accum += delta;
                        let step = self.theme.wheel_step.max(1) as f64;
                        while self.wheel_accum.abs() >= step {
                            let dir = self.wheel_accum.signum();
                            self.move_kbd_cursor(dir as i32);
                            self.wheel_accum -= dir * step;
                        }
                        continue;
                    }

                    // Track velocity from consecutive event timestamps so
                    // scrolling can coast a little after the input stops,
                    // like a browser/trackpad does, instead of hard-stopping
                    // the instant events stop arriving.
                    let inst_velocity = match self.last_axis_time {
                        Some(last) => {
                            let dt_ms = time.wrapping_sub(last).max(1);
                            (delta / (dt_ms as f64 / 1000.0)).clamp(-MAX_VELOCITY, MAX_VELOCITY)
                        }
                        None => 0.0,
                    };
                    self.velocity = match self.last_axis_time {
                        // Big gap since the last event -- this is a fresh
                        // gesture, don't blend with stale momentum.
                        Some(last) if time.wrapping_sub(last) > 150 => inst_velocity,
                        _ => self.velocity * 0.3 + inst_velocity * 0.7,
                    };
                    self.last_axis_time = Some(time);

                    self.set_scroll_target(self.scroll.target + delta);
                }
                _ => {}
            }
        }
        self.kick(qh);
    }
}

impl KeyboardHandler for Picker {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.held_key = None;
    }
    fn press_key(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if self.is_closing() {
            return;
        }
        self.cursor_epoch = Instant::now();
        let ctrl = self.mods.ctrl;
        // Ctrl/Alt/Super chords are shortcuts, never text.
        let chord = ctrl || self.mods.alt || self.mods.logo;

        // Each arm yields the action to apply now and, if the key should
        // keep firing while held, to repeat.
        if let Some(chord) = self.preview_chord {
            if chord.matches(event.keysym.key_char(), event.keysym.raw(), ctrl, self.mods.alt, self.mods.shift) {
                // Never repeats: only a fresh press reaches here, and the
                // held-key repeat below is for text/navigation actions only.
                self.held_key = None;
                self.preview_press();
                self.needs_redraw = true;
                self.kick(qh);
                return;
            }
        }
        let action: Option<KeyAction> = match event.keysym {
            Keysym::Escape => {
                if !self.search.is_empty() {
                    self.search.clear();
                    self.apply_search();
                } else {
                    self.begin_close(Selection::Cancelled);
                }
                None
            }
            Keysym::Return | Keysym::KP_Enter => {
                if let Some(&entry_idx) = self.filtered.get(self.kbd_index) {
                    self.begin_close(Selection::Picked(entry_idx));
                }
                None
            }
            Keysym::BackSpace if ctrl => Some(KeyAction::DeleteWord),
            Keysym::BackSpace => Some(KeyAction::Backspace),
            Keysym::w | Keysym::W if ctrl => Some(KeyAction::DeleteWord),
            Keysym::f | Keysym::F if ctrl => {
                self.toggle_favorite();
                None
            }
            Keysym::s | Keysym::S if ctrl => {
                self.cycle_sort();
                None
            }
            Keysym::u | Keysym::U if ctrl => {
                if !self.search.is_empty() {
                    self.search.clear();
                    self.apply_search();
                }
                None
            }
            Keysym::Tab | Keysym::ISO_Left_Tab => {
                let back = event.keysym == Keysym::ISO_Left_Tab || self.mods.shift;
                self.cycle_collection(if back { -1 } else { 1 });
                None
            }
            Keysym::Left | Keysym::Right | Keysym::Up | Keysym::Down => {
                let arrow = match event.keysym {
                    Keysym::Left => ArrowDir::Left,
                    Keysym::Right => ArrowDir::Right,
                    Keysym::Up => ArrowDir::Up,
                    _ => ArrowDir::Down,
                };
                Some(KeyAction::Move(self.layout.key_step(arrow)))
            }
            Keysym::Page_Up | Keysym::KP_Page_Up => Some(KeyAction::Page(-(self.layout.cols * self.layout.rows))),
            Keysym::Page_Down | Keysym::KP_Page_Down => Some(KeyAction::Page(self.layout.cols * self.layout.rows)),
            Keysym::Home | Keysym::KP_Home => {
                self.set_kbd_cursor(0);
                None
            }
            Keysym::End | Keysym::KP_End => {
                self.set_kbd_cursor(i32::MAX);
                None
            }
            _ if chord => None,
            _ => event
                .utf8
                .as_deref()
                .filter(|t| t.chars().any(|c| self.accepts_char(c)))
                .map(|t| KeyAction::Type(t.to_string())),
        };

        if let Some(action) = action {
            self.apply_action(&action);
            self.start_hold(event.raw_code, action);
        } else if event.keysym == Keysym::Escape || event.keysym == Keysym::Return {
            self.held_key = None;
        }
        self.needs_redraw = true;
        self.kick(qh);
    }
    fn release_key(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        // Only the key that is repeating can stop the repeat; letting go of
        // an earlier key while a newer one is held must not interrupt it.
        if self.held_key.as_ref().is_some_and(|h| h.raw_code == event.raw_code) {
            self.held_key = None;
        }
        self.kick(qh);
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _layout: u32) {
        self.mods = modifiers;
    }
    fn update_repeat_info(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, info: RepeatInfo) {
        self.compositor_repeat = match info {
            RepeatInfo::Disable => CompositorRepeat::Disabled,
            RepeatInfo::Repeat { rate, delay } => CompositorRepeat::Rate { delay_ms: delay, per_sec: rate.get() },
        };
    }
}

impl ShmHandler for Picker {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Picker {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(Picker);
delegate_output!(Picker);
delegate_shm!(Picker);
delegate_seat!(Picker);
delegate_pointer!(Picker);
delegate_keyboard!(Picker);
delegate_layer!(Picker);
delegate_registry!(Picker);

#[cfg(test)]
mod tests {
    use super::*;

    /// Brute-force ground truth: supersample the pixel against the exact shape.
    fn supersampled(x: i32, y: i32, w: i32, h: i32, radius: i32) -> f64 {
        const N: i32 = 16;
        let (wf, hf, r) = (w as f64, h as f64, radius as f64);
        let mut hits = 0;
        for sy in 0..N {
            for sx in 0..N {
                let px = x as f64 + (sx as f64 + 0.5) / N as f64;
                let py = y as f64 + (sy as f64 + 0.5) / N as f64;
                if px < 0.0 || py < 0.0 || px > wf || py > hf {
                    continue;
                }
                let cx = px.clamp(r, wf - r);
                let cy = py.clamp(r, hf - r);
                let (dx, dy) = (px - cx, py - cy);
                if dx * dx + dy * dy <= r * r {
                    hits += 1;
                }
            }
        }
        hits as f64 / (N * N) as f64
    }

    const SHAPES: &[(i32, i32, i32)] = &[(20, 20, 8), (64, 40, 12), (1179, 370, 20), (300, 44, 22)];

    #[test]
    fn corners_are_antialiased_not_stepped() {
        let fractional = (0..20)
            .flat_map(|y| (0..20).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let c = rounded_rect_coverage(x, y, 20, 20, 8);
                c > 0.001 && c < 0.999
            })
            .count();
        assert!(fractional > 20, "expected a soft edge, got {fractional} partial pixels");
    }

    #[test]
    fn coverage_tracks_the_true_shape() {
        for &(w, h, r) in SHAPES {
            for y in -1..h + 1 {
                for x in -1..w + 1 {
                    let got = rounded_rect_coverage(x, y, w, h, r);
                    let want = supersampled(x, y, w, h, r);
                    assert!(
                        (got - want).abs() < 0.06,
                        "{w}x{h} r{r} at ({x},{y}): {got} vs {want}"
                    );
                }
            }
        }
    }

    #[test]
    fn interior_is_solid_and_exterior_is_empty() {
        for &(w, h, r) in SHAPES {
            for y in -1..h + 1 {
                for x in -1..w + 1 {
                    let c = rounded_rect_coverage(x, y, w, h, r);
                    if x >= r && x < w - r && y >= r && y < h - r {
                        assert_eq!(c, 1.0, "haze inside {w}x{h} r{r} at ({x},{y})");
                    }
                    if x < -1 || y < -1 || x > w || y > h {
                        assert_eq!(c, 0.0, "bleed outside {w}x{h} r{r} at ({x},{y})");
                    }
                }
            }
        }
    }

    #[test]
    fn zero_radius_is_a_plain_rect() {
        assert_eq!(rounded_rect_coverage(0, 0, 10, 10, 0), 1.0);
        assert_eq!(rounded_rect_coverage(9, 9, 10, 10, 0), 1.0);
        assert_eq!(rounded_rect_coverage(-1, 0, 10, 10, 0), 0.0);
        assert_eq!(rounded_rect_coverage(10, 0, 10, 10, 0), 0.0);
    }

    #[test]
    fn opaque_blend_replaces_and_transparent_blend_preserves() {
        let mut px = [0u8; 4];
        blend_over(&mut px, 0, [255, 128, 64], 1.0);
        assert_eq!(px, [64, 128, 255, 255], "BGRA byte order, fully opaque");

        let mut px = [10u8, 20, 30, 255];
        blend_over(&mut px, 0, [255, 255, 255], 0.0);
        assert_eq!(px, [10, 20, 30, 255], "zero alpha must be a no-op");
    }

    #[test]
    fn half_coverage_is_premultiplied() {
        // Over a transparent canvas, a 50%-covered white pixel must come out
        // at half intensity *and* half alpha -- that pairing is what makes an
        // antialiased edge blend correctly instead of haloing.
        let mut px = [0u8; 4];
        blend_over(&mut px, 0, [255, 255, 255], 0.5);
        assert_eq!(px, [128, 128, 128, 128]);
    }

    #[test]
    fn wrap_index_loops_past_either_end() {
        assert_eq!(wrap_index(4, 1, 5), 0, "past the last entry loops to the first");
        assert_eq!(wrap_index(0, -1, 5), 4, "before the first entry loops to the last");
        assert_eq!(wrap_index(2, 1, 5), 3, "ordinary step is unaffected");
        assert_eq!(wrap_index(0, 0, 5), 0);
        assert_eq!(wrap_index(0, -7, 5), 3, "wraps correctly even past one full loop");
        assert_eq!(wrap_index(0, 0, 1), 0, "single-entry list never moves");
    }

    // ---- thumbnails, ring and group compositing ----

    fn solid(w: u32, h: u32, rgba: [u8; 4]) -> RgbaImage {
        RgbaImage::from_pixel(w, h, image::Rgba(rgba))
    }

    fn canvas(w: i32, h: i32) -> Vec<u8> {
        vec![0u8; (w * h * 4) as usize]
    }

    fn px(buf: &[u8], w: i32, x: i32, y: i32) -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    }

    fn open_clip(w: i32, h: i32) -> Clip {
        Clip { x: 0, y: 0, w, h, radius: 0 }
    }

    fn lit(buf: &[u8], w: i32, h: i32) -> Vec<(i32, i32)> {
        (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter(|&(x, y)| buf[((y * w + x) * 4 + 3) as usize] > 0).collect()
    }

    #[test]
    fn the_catcher_buffer_scale_satisfies_wayland_divisibility() {
        // The rule the compositor enforces: buffer size is a multiple of the
        // scale, and buffer * scale covers the output exactly.
        for (w, h) in [(1920, 1080), (2560, 1440), (3840, 2160), (1366, 768), (1280, 720), (1600, 900), (2880, 1800), (1, 1), (1921, 1081), (5120, 1440)] {
            let s = dismiss_buffer_scale(w, h);
            let (bw, bh) = (w / s, h / s);
            assert_eq!((bw * s, bh * s), (w, h), "{w}x{h}: buffer {bw}x{bh} at scale {s} must cover the output");
            assert!(bw % s == 0 && bh % s == 0, "{w}x{h}: buffer {bw}x{bh} is not divisible by its scale {s} (sway rejects this)");
        }
    }

    #[test]
    fn the_catcher_buffer_is_small_for_common_outputs_and_full_size_when_it_must_be() {
        assert_eq!(dismiss_buffer_scale(1920, 1080), 2);
        assert_eq!(dismiss_buffer_scale(3840, 2160), 4);
        assert_eq!(dismiss_buffer_scale(1366, 768), 1, "no usable divisor: a full-size buffer");
        let bytes = |w: i32, h: i32| {
            let s = dismiss_buffer_scale(w, h);
            (w / s) * (h / s) * 4
        };
        assert!(bytes(3840, 2160) < 3 * 1024 * 1024, "4K stays around 2 MB, not 33");
        assert!(bytes(1920, 1080) <= 2 * 1024 * 1024 + 1);
    }

    #[test]
    fn cover_fills_the_cell_and_contain_letterboxes_it() {
        let wide = DynamicImage::ImageRgba8(solid(200, 100, [10, 200, 30, 255]));
        let cover = fit_to_cell(&wide, 60, 60, Fit::Cover);
        assert_eq!(cover.dimensions(), (60, 60));
        assert!(cover.pixels().all(|p| p.0[3] == 255), "cover leaves no empty pixels");

        let contain = fit_to_cell(&wide, 60, 60, Fit::Contain);
        assert_eq!(contain.dimensions(), (60, 60));
        assert_eq!(contain.get_pixel(30, 30).0[3], 255, "picture in the middle");
        assert_eq!(contain.get_pixel(30, 2).0[3], 0, "empty bar above");
        assert_eq!(contain.get_pixel(30, 57).0[3], 0, "empty bar below");
        assert_eq!(contain.get_pixel(2, 30).0[3], 255, "full width is used");
    }

    #[test]
    fn a_cell_with_an_empty_mask_draws_nothing() {
        let (w, h) = (40, 40);
        let mut c = canvas(w, h);
        blit_cell(&mut c, w, h, &solid(20, 20, [255, 0, 0, 255]), &vec![0u8; 400], 10, 10, 1.0, 1.0, open_clip(w, h));
        assert!(lit(&c, w, h).is_empty());
        blit_cell(&mut c, w, h, &solid(20, 20, [255, 0, 0, 255]), &vec![0u8; 400], 10, 10, 1.5, 1.0, open_clip(w, h));
        assert!(lit(&c, w, h).is_empty(), "same for the scaled path");
    }

    #[test]
    fn natural_size_blit_lands_exactly_on_its_box() {
        let (w, h) = (50, 50);
        let mut c = canvas(w, h);
        blit_cell(&mut c, w, h, &solid(10, 10, [255, 0, 0, 255]), &[255u8; 100], 5, 7, 1.0, 1.0, open_clip(w, h));
        let on = lit(&c, w, h);
        assert_eq!(on.len(), 100);
        assert!(on.iter().all(|&(x, y)| (5..15).contains(&x) && (7..17).contains(&y)));
        assert_eq!(px(&c, w, 5, 7), [0, 0, 255, 255], "BGRA, opaque");
    }

    #[test]
    fn scaling_grows_about_the_centre() {
        let (w, h) = (60, 60);
        let mut c = canvas(w, h);
        // A 20x20 cell with its top-left at (20, 20): centre (30, 30).
        blit_cell(&mut c, w, h, &solid(20, 20, [0, 255, 0, 255]), &vec![255u8; 400], 20, 20, 1.5, 1.0, open_clip(w, h));
        let on = lit(&c, w, h);
        let (min_x, max_x) = (on.iter().map(|p| p.0).min().unwrap(), on.iter().map(|p| p.0).max().unwrap());
        let (min_y, max_y) = (on.iter().map(|p| p.1).min().unwrap(), on.iter().map(|p| p.1).max().unwrap());
        // 20 * 1.5 = 30 px wide, centred on 30: spans 15..45.
        assert_eq!((min_x, max_x, min_y, max_y), (15, 44, 15, 44));
        assert_eq!(px(&c, w, 30, 30), [0, 255, 0, 255], "solid colour stays solid");
    }

    #[test]
    fn shrinking_shrinks_about_the_centre_too() {
        let (w, h) = (60, 60);
        let mut c = canvas(w, h);
        blit_cell(&mut c, w, h, &solid(20, 20, [0, 255, 0, 255]), &vec![255u8; 400], 20, 20, 0.5, 1.0, open_clip(w, h));
        let on = lit(&c, w, h);
        assert!(on.iter().all(|&(x, y)| (25..35).contains(&x) && (25..35).contains(&y)));
        assert!(on.len() >= 90, "about 10x10, got {}", on.len());
    }

    #[test]
    fn alpha_fades_a_cell_on_both_paths() {
        let (w, h) = (30, 30);
        for scale in [1.0, 1.2] {
            let mut c = canvas(w, h);
            blit_cell(&mut c, w, h, &solid(10, 10, [255, 255, 255, 255]), &[255u8; 100], 10, 10, scale, 0.5, open_clip(w, h));
            let p = px(&c, w, 15, 15);
            assert!((p[3] as i32 - 128).abs() <= 1, "scale {scale}: alpha {}", p[3]);
            assert!((p[0] as i32 - 128).abs() <= 1, "premultiplied colour follows alpha");
        }
    }

    #[test]
    fn cells_are_cut_to_the_clip_on_both_paths() {
        let (w, h) = (40, 40);
        let clip = Clip { x: 0, y: 0, w: 20, h: 40, radius: 0 };
        for scale in [1.0, 1.3] {
            let mut c = canvas(w, h);
            blit_cell(&mut c, w, h, &solid(20, 20, [255, 0, 0, 255]), &vec![255u8; 400], 10, 10, scale, 1.0, clip);
            assert!(lit(&c, w, h).iter().all(|&(x, _)| x < 20), "scale {scale}: nothing right of the clip");
            assert!(!lit(&c, w, h).is_empty());
        }
    }

    #[test]
    fn cells_partly_off_the_buffer_do_not_panic() {
        let (w, h) = (30, 30);
        for (x0, y0, scale) in [(-15, -15, 1.0), (20, 20, 1.0), (-15, 20, 1.4), (25, -8, 0.7)] {
            let mut c = canvas(w, h);
            blit_cell(&mut c, w, h, &solid(20, 20, [255, 0, 0, 255]), &vec![255u8; 400], x0, y0, scale, 1.0, open_clip(w, h));
        }
    }

    #[test]
    fn the_ring_hugs_the_outside_of_the_shape_and_leaves_the_inside_alone() {
        let (w, h) = (120, 120);
        let mut c = canvas(w, h);
        let shape = Shape { kind: crate::shape::ShapeKind::Ellipse, radius: 0.0, skew_deg: 0.0 };
        let g = shape.geometry(80.0, 80.0);
        draw_ring(&mut c, w, h, &g, (60.0, 60.0), (80, 80), 1.0, 4, [255, 255, 0, 255], 1.0, open_clip(w, h));
        assert_eq!(px(&c, w, 60, 60)[3], 0, "centre is untouched");
        assert_eq!(px(&c, w, 60, 25)[3], 0, "inside the circle is untouched");
        assert_eq!(px(&c, w, 60, 18)[3], 255, "band sits just outside the top (radius 40 + 0..4)");
        assert_eq!(px(&c, w, 60, 12)[3], 0, "and not beyond its width");
        // A bounding-box corner is far from a circle's outline: no ring there.
        assert_eq!(px(&c, w, 22, 22)[3], 0);
    }

    #[test]
    fn the_ring_grows_with_the_shape_but_keeps_its_width() {
        let (w, h) = (160, 160);
        let g = Shape { kind: crate::shape::ShapeKind::Rounded, radius: 0.0, skew_deg: 0.0 }.geometry(60.0, 60.0);
        let thickness = |scale: f64| {
            let mut c = canvas(w, h);
            draw_ring(&mut c, w, h, &g, (80.0, 80.0), (60, 60), scale, 4, [255, 255, 255, 255], 1.0, open_clip(w, h));
            // Walk down the centre column and count opaque pixels above the middle.
            let col: Vec<bool> = (0..80).map(|y| c[((y * w + 80) * 4 + 3) as usize] > 200).collect();
            (col.iter().filter(|&&b| b).count(), col.iter().position(|&b| b).unwrap())
        };
        let (t1, top1) = thickness(1.0);
        let (t2, top2) = thickness(1.5);
        assert_eq!(t1, t2, "same pixel width at any scale");
        assert!(top2 < top1, "but further out when the shape is bigger");
    }

    #[test]
    fn a_zero_width_or_invisible_ring_draws_nothing() {
        let (w, h) = (60, 60);
        let g = Shape { kind: crate::shape::ShapeKind::Rounded, radius: 4.0, skew_deg: 0.0 }.geometry(30.0, 30.0);
        let mut c = canvas(w, h);
        draw_ring(&mut c, w, h, &g, (30.0, 30.0), (30, 30), 1.0, 0, [255, 255, 255, 255], 1.0, open_clip(w, h));
        draw_ring(&mut c, w, h, &g, (30.0, 30.0), (30, 30), 1.0, 3, [255, 255, 255, 255], 0.0, open_clip(w, h));
        assert!(lit(&c, w, h).is_empty());
    }

    #[test]
    fn plain_group_placement_is_a_clipped_copy() {
        let (sw, sh, gw, gh) = (40, 20, 30, 10);
        let content: Vec<u8> = (0..gw * gh * 4).map(|i| (i % 251) as u8 | 1).collect();
        let mut c = canvas(sw, sh);
        composite_group(&mut c, sw, sh, &content, gw, gh, (5, 4), 1.0, 1.0);
        assert_eq!(px(&c, sw, 5, 4), [content[0], content[1], content[2], content[3]]);
        // Slid partly off the right edge: only what lands in the surface is copied.
        let mut c = canvas(sw, sh);
        composite_group(&mut c, sw, sh, &content, gw, gh, (25, 4), 1.0, 1.0);
        assert!(px(&c, sw, 39, 4)[3] > 0);
        // Fully outside: nothing, and no panic.
        let mut c = canvas(sw, sh);
        composite_group(&mut c, sw, sh, &content, gw, gh, (sw + 5, 0), 1.0, 1.0);
        composite_group(&mut c, sw, sh, &content, gw, gh, (-gw - 5, 0), 1.0, 1.0);
        assert!(lit(&c, sw, sh).is_empty());
    }

    #[test]
    fn group_fade_scales_every_premultiplied_channel() {
        let (s, g) = (20, 10);
        let content = vec![200u8; (g * g * 4) as usize];
        let mut c = canvas(s, s);
        composite_group(&mut c, s, s, &content, g, g, (5, 5), 1.0, 0.5);
        assert_eq!(px(&c, s, 10, 10), [100, 100, 100, 100]);
        assert_eq!(px(&c, s, 2, 2), [0, 0, 0, 0], "outside the group stays empty");
    }

    #[test]
    fn group_scale_shrinks_about_its_centre() {
        let (s, g) = (40, 20);
        let content = vec![255u8; (g * g * 4) as usize];
        let mut c = canvas(s, s);
        composite_group(&mut c, s, s, &content, g, g, (10, 10), 0.5, 1.0);
        let on = lit(&c, s, s);
        // 20 * 0.5 = 10 px, centred on (20, 20): spans 15..25.
        assert!(on.iter().all(|&(x, y)| (15..25).contains(&x) && (15..25).contains(&y)), "{on:?}");
        assert!(on.len() >= 90);
        assert_eq!(px(&c, s, 20, 20), [255, 255, 255, 255]);
    }

    #[test]
    fn a_group_at_zero_alpha_or_scale_is_invisible() {
        let content = vec![255u8; 10 * 10 * 4];
        let mut c = canvas(20, 20);
        composite_group(&mut c, 20, 20, &content, 10, 10, (5, 5), 1.0, 0.0);
        composite_group(&mut c, 20, 20, &content, 10, 10, (5, 5), 0.0, 1.0);
        assert!(lit(&c, 20, 20).is_empty());
    }

    // ---- perspective cards ----

    fn plain_paint() -> CardPaint {
        CardPaint { shade: 1.0, alpha: 1.0, ring_width: 0.0, ring_rgba: [0, 0, 0, 0], ring_alpha: 0.0, badge: None }
    }

    fn rounded(radius: f64) -> Geometry {
        Shape { kind: crate::shape::ShapeKind::Rounded, radius, skew_deg: 0.0 }.geometry(40.0, 30.0)
    }

    const FLAT_QUAD: Quad = [(20.0, 20.0), (60.0, 20.0), (60.0, 50.0), (20.0, 50.0)];

    fn row_extent(buf: &[u8], w: i32, y: i32) -> Option<(i32, i32)> {
        let xs: Vec<i32> = (0..w).filter(|&x| buf[((y * w + x) * 4 + 3) as usize] > 40).collect();
        Some((*xs.first()?, *xs.last()?))
    }

    #[test]
    fn an_upright_card_lands_exactly_on_its_quad() {
        let (w, h) = (80, 70);
        let mut c = canvas(w, h);
        blit_card(&mut c, w, h, &solid(40, 30, [255, 0, 0, 255]), &rounded(0.0), FLAT_QUAD, plain_paint(), open_clip(w, h));
        let on = lit(&c, w, h);
        let (min_x, max_x) = (on.iter().map(|p| p.0).min().unwrap(), on.iter().map(|p| p.0).max().unwrap());
        let (min_y, max_y) = (on.iter().map(|p| p.1).min().unwrap(), on.iter().map(|p| p.1).max().unwrap());
        assert_eq!((min_x, max_x, min_y, max_y), (20, 59, 20, 49));
        assert_eq!(px(&c, w, 40, 35), [0, 0, 255, 255], "BGRA, opaque and unshaded");
    }

    #[test]
    fn an_upright_card_matches_the_flat_blit() {
        // Same thumbnail, same place, same mask: the two paths agree.
        let (w, h) = (80, 70);
        let img = RgbaImage::from_fn(40, 30, |x, y| image::Rgba([(x * 6) as u8, (y * 8) as u8, 90, 255]));
        let shape = Shape { kind: crate::shape::ShapeKind::Rounded, radius: 8.0, skew_deg: 0.0 };
        let (mut a, mut b) = (canvas(w, h), canvas(w, h));
        blit_card(&mut a, w, h, &img, &shape.geometry(40.0, 30.0), FLAT_QUAD, plain_paint(), open_clip(w, h));
        blit_cell(&mut b, w, h, &img, &shape.mask(40, 30), 20, 20, 1.0, 1.0, open_clip(w, h));
        let mut worst = 0i32;
        for y in 18..52 {
            for x in 18..62 {
                for ch_i in 0..4 {
                    let (p, q) = (px(&a, w, x, y)[ch_i] as i32, px(&b, w, x, y)[ch_i] as i32);
                    worst = worst.max((p - q).abs());
                }
            }
        }
        assert!(worst <= 40, "the two renderers differ by up to {worst} levels (edge antialiasing may differ slightly)");
        // And the interior is identical.
        assert_eq!(px(&a, w, 40, 35), px(&b, w, 40, 35));
    }

    #[test]
    fn a_tilted_card_is_a_trapezoid_with_the_far_edge_narrower() {
        let (w, h) = (100, 80);
        let mut c = canvas(w, h);
        // Top edge far (narrower), bottom edge near (wider).
        let quad: Quad = [(30.0, 10.0), (70.0, 10.0), (90.0, 70.0), (10.0, 70.0)];
        blit_card(&mut c, w, h, &solid(40, 30, [0, 255, 0, 255]), &rounded(0.0), quad, plain_paint(), open_clip(w, h));
        let (top0, top1) = row_extent(&c, w, 12).unwrap();
        let (bot0, bot1) = row_extent(&c, w, 68).unwrap();
        assert!((top1 - top0) < (bot1 - bot0) - 20, "top {}..{} vs bottom {}..{}", top0, top1, bot0, bot1);
        // The edges are straight lines: the width grows steadily down the card.
        let widths: Vec<i32> = (14..68).step_by(6).map(|y| row_extent(&c, w, y).map(|(a, b)| b - a).unwrap()).collect();
        assert!(widths.windows(2).all(|p| p[1] >= p[0]), "{widths:?}");
    }

    #[test]
    fn perspective_samples_the_right_part_of_the_picture() {
        // A picture whose left half is red and right half blue stays that way
        // through a mirror-symmetric trapezoid, with the seam in the middle.
        let img = RgbaImage::from_fn(40, 30, |x, _| if x < 20 { image::Rgba([255, 0, 0, 255]) } else { image::Rgba([0, 0, 255, 255]) });
        let (w, h) = (100, 80);
        let mut c = canvas(w, h);
        let quad: Quad = [(30.0, 10.0), (70.0, 10.0), (90.0, 70.0), (10.0, 70.0)];
        blit_card(&mut c, w, h, &img, &rounded(0.0), quad, plain_paint(), open_clip(w, h));
        for y in [20, 40, 60] {
            let (a, b) = row_extent(&c, w, y).unwrap();
            let mid = (a + b) / 2;
            assert_eq!(px(&c, w, mid - 6, y)[2], 255, "left of the seam is red at y={y}");
            assert_eq!(px(&c, w, mid + 6, y)[0], 255, "right of the seam is blue at y={y}");
        }
    }

    #[test]
    fn shade_darkens_and_alpha_fades_a_card() {
        let (w, h) = (80, 70);
        let mut c = canvas(w, h);
        let p = CardPaint { shade: 0.5, alpha: 0.5, ..plain_paint() };
        blit_card(&mut c, w, h, &solid(40, 30, [200, 200, 200, 255]), &rounded(0.0), FLAT_QUAD, p, open_clip(w, h));
        let got = px(&c, w, 40, 35);
        // Colour is halved by the shade (100), then composited at half alpha (premultiplied 50).
        assert!((got[0] as i32 - 50).abs() <= 2 && (got[3] as i32 - 128).abs() <= 2, "{got:?}");
    }

    #[test]
    fn the_selection_frame_is_painted_outside_the_card_and_follows_its_outline() {
        let (w, h) = (100, 80);
        let mut c = canvas(w, h);
        let p = CardPaint { ring_width: 4.0, ring_rgba: [255, 255, 0, 255], ring_alpha: 1.0, ..plain_paint() };
        let quad: Quad = [(30.0, 20.0), (70.0, 20.0), (70.0, 50.0), (30.0, 50.0)];
        blit_card(&mut c, w, h, &solid(40, 30, [0, 0, 255, 255]), &rounded(0.0), quad, p, open_clip(w, h));
        assert_eq!(px(&c, w, 50, 35), [255, 0, 0, 255], "the card itself is untouched in the middle");
        assert_eq!(px(&c, w, 50, 18), [0, 255, 255, 255], "yellow just above the top edge");
        assert_eq!(px(&c, w, 27, 35), [0, 255, 255, 255], "and just left of it");
        assert_eq!(px(&c, w, 50, 12)[3], 0, "but not beyond its width");
        assert_eq!(px(&c, w, 24, 35)[3], 0);
    }

    #[test]
    fn the_frame_grows_and_shrinks_with_the_card() {
        // The same 4-card-pixel frame is 4 screen pixels on an unscaled card
        // and about 2 on one drawn at half size.
        let thickness = |scale: f64| {
            let (w, h) = (120, 100);
            let mut c = canvas(w, h);
            let (hw, hh) = (20.0 * scale, 15.0 * scale);
            let quad: Quad = [(60.0 - hw, 50.0 - hh), (60.0 + hw, 50.0 - hh), (60.0 + hw, 50.0 + hh), (60.0 - hw, 50.0 + hh)];
            let p = CardPaint { ring_width: 4.0, ring_rgba: [255, 255, 255, 255], ring_alpha: 1.0, ..plain_paint() };
            blit_card(&mut c, w, h, &solid(40, 30, [0, 0, 255, 255]), &rounded(0.0), quad, p, open_clip(w, h));
            (0..50).filter(|&y| c[((y * w + 60) * 4 + 3) as usize] > 200 && c[((y * w + 60) * 4 + 2) as usize] > 200 && c[((y * w + 60) * 4) as usize] > 200).count()
        };
        let (full, half) = (thickness(1.0), thickness(0.5));
        assert!((3..=5).contains(&full), "{full}");
        assert!(half < full && half >= 1, "{half} vs {full}");
    }

    #[test]
    fn no_frame_when_the_card_is_not_selected() {
        let (w, h) = (100, 80);
        let mut c = canvas(w, h);
        let p = CardPaint { ring_width: 4.0, ring_rgba: [255, 255, 0, 255], ring_alpha: 0.0, ..plain_paint() };
        let quad: Quad = [(30.0, 20.0), (70.0, 20.0), (70.0, 50.0), (30.0, 50.0)];
        blit_card(&mut c, w, h, &solid(40, 30, [0, 0, 255, 255]), &rounded(0.0), quad, p, open_clip(w, h));
        assert_eq!(px(&c, w, 50, 18)[3], 0);
    }

    #[test]
    fn rounded_cards_have_soft_cut_corners() {
        let (w, h) = (80, 70);
        let mut c = canvas(w, h);
        blit_card(&mut c, w, h, &solid(40, 30, [255, 0, 0, 255]), &rounded(10.0), FLAT_QUAD, plain_paint(), open_clip(w, h));
        assert_eq!(px(&c, w, 20, 20)[3], 0, "the very corner is cut away");
        assert_eq!(px(&c, w, 40, 20)[3], 255, "the middle of the edge is full");
        let partial = lit(&c, w, h).iter().filter(|&&(x, y)| { let a = c[((y * w + x) * 4 + 3) as usize]; a > 20 && a < 235 }).count();
        assert!(partial > 8, "antialiased edge: {partial} partial pixels");
    }

    #[test]
    fn cards_respect_the_clip_and_survive_odd_input() {
        let (w, h) = (80, 70);
        let mut c = canvas(w, h);
        let clip = Clip { x: 0, y: 0, w: 40, h: 70, radius: 0 };
        blit_card(&mut c, w, h, &solid(40, 30, [255, 0, 0, 255]), &rounded(0.0), FLAT_QUAD, plain_paint(), clip);
        assert!(lit(&c, w, h).iter().all(|&(x, _)| x < 40));
        // Degenerate, off-screen, huge and zero-alpha cards are all no-ops, not panics.
        let mut d = canvas(w, h);
        let g = rounded(0.0);
        let img = solid(40, 30, [255, 0, 0, 255]);
        blit_card(&mut d, w, h, &img, &g, [(5.0, 5.0); 4], plain_paint(), open_clip(w, h));
        blit_card(&mut d, w, h, &img, &g, [(0.0, 0.0), (10.0, 0.0), (20.0, 0.0), (30.0, 0.0)], plain_paint(), open_clip(w, h));
        blit_card(&mut d, w, h, &img, &g, [(500.0, 500.0), (540.0, 500.0), (540.0, 530.0), (500.0, 530.0)], plain_paint(), open_clip(w, h));
        blit_card(&mut d, w, h, &img, &g, [(-900.0, -900.0), (900.0, -900.0), (900.0, 900.0), (-900.0, 900.0)], plain_paint(), open_clip(w, h));
        blit_card(&mut d, w, h, &img, &g, FLAT_QUAD, CardPaint { alpha: 0.0, ..plain_paint() }, open_clip(w, h));
        assert!(!lit(&d, w, h).is_empty(), "the huge card painted something");
    }

    #[test]
    fn hit_testing_follows_the_projected_card_and_its_shape() {
        let quad: Quad = [(30.0, 10.0), (70.0, 10.0), (90.0, 70.0), (10.0, 70.0)];
        let g = rounded(0.0);
        assert!(card_hit(quad, 40.0, 30.0, &g, 50.0, 40.0), "the middle");
        assert!(card_hit(quad, 40.0, 30.0, &g, 15.0, 66.0), "near the wide bottom corner");
        assert!(!card_hit(quad, 40.0, 30.0, &g, 15.0, 15.0), "outside the narrow top, though inside its bounding box");
        assert!(!card_hit(quad, 40.0, 30.0, &g, 95.0, 40.0));
        assert!(!card_hit([(5.0, 5.0); 4], 40.0, 30.0, &g, 5.0, 5.0), "a collapsed card is never hit");
        // A cut-away rounded corner isn't clickable.
        let r = rounded(12.0);
        assert!(!card_hit(FLAT_QUAD, 40.0, 30.0, &r, 20.5, 20.5));
        assert!(card_hit(FLAT_QUAD, 40.0, 30.0, &r, 40.0, 35.0));
    }

    #[test]
    fn the_star_is_solid_in_the_middle_and_empty_far_outside() {
        assert!(star_coverage(50, 50, 50.5, 50.5, 10.0) > 0.99);
        assert_eq!(star_coverage(80, 80, 50.0, 50.0, 10.0), 0.0);
        // Between two points the star is concave: just outside an inner notch.
        let notch = star_coverage(50, 50 - 8, 50.5, 50.5, 10.0).min(1.0);
        assert!(notch >= 0.0);
        // Coverage grows with radius.
        assert!(star_coverage(54, 50, 50.5, 50.5, 12.0) >= star_coverage(54, 50, 50.5, 50.5, 6.0));
    }

    #[test]
    fn a_painted_star_changes_pixels_only_near_its_centre() {
        let (w, h) = (40, 40);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let clip = Clip { x: 0, y: 0, w, h, radius: 0 };
        draw_star(&mut buf, w, h, 20.0, 20.0, 6.0, [255, 255, 255], 1.0, clip);
        let at = |x: i32, y: i32| buf[((y * w + x) * 4) as usize + 2];
        assert!(at(20, 20) > 200, "star body is bright");
        assert_eq!(at(1, 1), 0, "far corner untouched");
    }

    #[test]
    fn compute_order_matches_the_pure_ordering() {
        let img = || RgbaImage::new(1, 1);
        let mk = |n: &str, m: i64| Entry { opaque: true, filename: n.to_string(), mtime: m, rgba: img() };
        let entries = vec![mk("b.jpg", 5), mk("a.jpg", 9), mk("c.jpg", 1)];
        let none = HashSet::new();
        assert_eq!(compute_order(&entries, SortMode::Name, &none, 1), vec![1, 0, 2]);
        assert_eq!(compute_order(&entries, SortMode::Newest, &none, 1), vec![1, 0, 2]);
        let fav: HashSet<String> = ["c.jpg".to_string()].into_iter().collect();
        assert_eq!(compute_order(&entries, SortMode::Name, &fav, 1)[0], 2);
    }

    #[test]
    fn a_badge_on_a_flat_card_paints_a_star_in_the_top_right_only() {
        let (w, h) = (120, 90);
        let img = RgbaImage::from_pixel(100, 60, image::Rgba([0, 0, 0, 255]));
        let g = Shape { kind: crate::shape::ShapeKind::Rounded, radius: 0.0, skew_deg: 0.0 }.geometry(100.0, 60.0);
        let t = Theme::default();
        let badge = badge_for(&t, 100.0, 60.0);
        assert!(badge.is_some());
        let mut with = vec![0u8; (w * h * 4) as usize];
        let mut without = with.clone();
        let quad = [(10.0, 10.0), (110.0, 10.0), (110.0, 70.0), (10.0, 70.0)];
        blit_card(&mut with, w, h, &img, &g, quad, CardPaint { badge, ..plain_paint() }, open_clip(w, h));
        blit_card(&mut without, w, h, &img, &g, quad, plain_paint(), open_clip(w, h));
        let b = badge.unwrap();
        let (sx, sy) = (10 + b.cx as i32, 10 + b.cy as i32);
        let at = |buf: &Vec<u8>, x: i32, y: i32| buf[((y * w + x) * 4) as usize + 2]; // red channel
        assert!(at(&with, sx, sy) > 150, "the star is bright over a black card: {:?} at {sx},{sy} (badge {},{} r {})", &with[((sy * w + sx) * 4) as usize..((sy * w + sx) * 4) as usize + 4], b.cx, b.cy, b.r);
        assert_eq!(at(&without, sx, sy), 0);
        assert_eq!(at(&with, 20, 60), at(&without, 20, 60), "bottom-left of the card is untouched");
    }

    #[test]
    fn badge_size_and_colour_follow_the_theme_and_it_can_be_switched_off() {
        let mut t = Theme::default();
        let small = badge_for(&t, 200.0, 100.0).unwrap();
        t.favorite_badge_size = 14.0;
        let big = badge_for(&t, 200.0, 100.0).unwrap();
        assert!(big.r > small.r * 1.9 && big.r < small.r * 2.1);
        t.favorite_badge_color = crate::theme::Rgba([10, 20, 30, 255]);
        assert_eq!(badge_for(&t, 200.0, 100.0).unwrap().rgb, [10.0, 20.0, 30.0]);
        t.favorite_badge = false;
        assert!(badge_for(&t, 200.0, 100.0).is_none());
    }

    fn cache_of_thumbnails(tag: &str, n: usize) -> (Config, Vec<String>, PathBuf) {
        let root = std::env::temp_dir().join(format!("walldeck-load-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = Config::default();
        cfg.cache_dir = root.join("cache");
        cfg.wallpaper_dir = root.join("walls");
        std::fs::create_dir_all(&cfg.wallpaper_dir).unwrap();
        let names: Vec<String> = (0..n).map(|i| format!("w{i:03}.png")).collect();
        for (i, name) in names.iter().enumerate() {
            let t = thumb_path(&cfg, name);
            std::fs::create_dir_all(t.parent().unwrap()).unwrap();
            let img = image::RgbImage::from_fn(350, 197, |x, y| image::Rgb([(x as usize * 3 + i) as u8, (y as usize * 5) as u8, (x ^ y) as u8]));
            img.save(&t).unwrap();
            std::fs::write(cfg.wallpaper_dir.join(name), b"x").unwrap();
        }
        (cfg, names, root)
    }

    #[test]
    fn loading_keeps_input_order_and_skips_undecodable_thumbnails() {
        let (cfg, mut names, root) = cache_of_thumbnails("order", 40);
        names.insert(7, "missing.png".to_string()); // no thumbnail at all
        let entries = load_entries(&cfg, &cfg.theme, &names);
        let got: Vec<&str> = entries.iter().map(|e| e.filename.as_str()).collect();
        let want: Vec<&str> = names.iter().map(String::as_str).filter(|n| *n != "missing.png").collect();
        assert_eq!(got, want, "parallel decoding must not reorder");
        assert!(entries.iter().all(|e| e.opaque && e.mtime > 0));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "timing run: cargo test --release load_316 -- --ignored --nocapture"]
    fn load_316_thumbnails_timing() {
        let (cfg, names, root) = cache_of_thumbnails("timing", 316);
        let t = Instant::now();
        let entries = load_entries(&cfg, &cfg.theme, &names);
        println!("parallel: {} thumbnails in {:?}", entries.len(), t.elapsed());
        let (cw, ch) = cfg.theme.cell_size();
        let t = Instant::now();
        let serial: Vec<_> = names.iter().filter_map(|n| image::open(thumb_path(&cfg, n)).ok().map(|i| fit_to_cell(&i, cw as u32, ch as u32, cfg.theme.thumb_fit))).collect();
        println!("serial:   {} thumbnails in {:?}", serial.len(), t.elapsed());
        let _ = std::fs::remove_dir_all(&root);
    }
}
