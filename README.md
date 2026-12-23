<div align="center">

# walldeck

**A keyboard-driven wallpaper picker for Wayland**

See your wallpapers, search them, preview one for real, apply it.

![Rust 2021](https://img.shields.io/badge/rust-2021-orange?logo=rust)
![wlr-layer-shell](https://img.shields.io/badge/wayland-wlr--layer--shell-blue?logo=wayland&logoColor=white)
![MIT license](https://img.shields.io/badge/license-MIT-green)

[Install](#install) · [Usage](#usage) · [Configuration](#configuration) · [Guides](#guides)

</div>

---

## Why

Choosing a wallpaper is a visual job, so walldeck puts the pictures on screen: a
layer-shell overlay of thumbnails that opens on a keybind, takes your pick and
exits.

It only *picks*. An [`awww`](https://codeberg.org/LGFae/awww)-compatible daemon
sets the wallpaper and remembers it across sessions, and theming belongs to
whatever you hook in afterwards.

```mermaid
flowchart LR
    P([pick]) --> M[main target]
    M --> S["second target<br/>blur · dim · tint"]
    S --> H["your hook<br/>e.g. matugen"]
```

The second target and the hook are both optional. Everything up to the handoff
(listing, decoding, caching, drawing) happens in one process, with no external
menu, no image-processing subprocess and no GPU context.

## Highlights

| | |
| --- | --- |
| **Placement** | A strip on any screen edge, or a centred grid, fitted to the output |
| **Views** | `flat`, a Cover Flow `carousel`, or a receding `stack` drawn in perspective |
| **Thumbnails** | Rounded, parallelogram, ellipse or squircle, at any aspect ratio, antialiased |
| **Finding things** | Fuzzy search, subfolder collections, pinned favorites, three sort modes |
| **Live preview** | `Ctrl`+`P` shows the highlighted wallpaper for real; press again to revert |
| **Second target** | A blurred, dimmed or tinted copy for another namespace, such as an overview layer |
| **Motion** | Selectable open/close styles and easing, momentum scrolling, a looping strip |
| **Config** | One file, every key optional; a typo warns instead of failing |

## Requirements

| For | You need |
| --- | --- |
| Running | A compositor with `wlr-layer-shell`, and `libxkbcommon` |
| Setting wallpapers | [`awww`](https://codeberg.org/LGFae/awww) (formerly `swww`), or anything with the same `img` / `query` interface |
| Building | A Rust toolchain |
| Fonts by family name | `fontconfig` (`fc-match`); not needed for a font file path or `builtin` |
| Notifications *(optional)* | `notify-send` |
| Completion sound *(optional)* | `pw-play` or another command-line player |

The second target needs `--namespace` support, which pre-rename `swww` lacks.
Supported images: JPEG, PNG, GIF, BMP and WebP.

## Install

```sh
git clone https://github.com/YOUR_USERNAME/walldeck
cd walldeck
cargo build --release

install -Dm755 target/release/walldeck ~/.local/bin/walldeck
install -Dm644 man/walldeck.1 ~/.local/share/man/man1/walldeck.1
install -Dm644 man/walldeck.5 ~/.local/share/man/man5/walldeck.5

# Skip this if you already have a config you want to keep
install -Dm644 config.example.conf ~/.config/walldeck/config.conf
```

> [!IMPORTANT]
> Build in release mode. The renderer is pure software, and a debug build
> stutters visibly.

If `man walldeck` finds nothing, add `~/.local/share/man` to your `MANPATH`.

## Usage

walldeck is one-shot, so bind it to a key. In niri:

```kdl
binds {
    Mod+Shift+W { spawn "walldeck"; }
}
```

Your wallpaper daemon must already be running, and `~/.local/bin` must be on the
compositor's `PATH` (or give the full path).

```
walldeck [OPTIONS]

  -h, --help         Print help and exit
  -V, --version      Print version and exit
      --config-path  Print the config file path in use and exit
```

Exit status is `0` after applying or cancelling, `1` if setup or applying fails,
and `2` for an unknown option.

### Controls

| Input | Action |
| --- | --- |
| `←` / `→` | Move the selection, looping past either end |
| `↑` / `↓` | Move a row in the grid; otherwise previous / next |
| `Home` / `End` | Jump to the first / last |
| `PgUp` / `PgDn` | Jump a screenful |
| `Enter` | Apply the selection |
| Typing | Fuzzy-search by filename |
| `Backspace` | Delete a character (hold to repeat) |
| `Ctrl`+`Backspace` / `Ctrl`+`W` | Delete a word |
| `Ctrl`+`U` | Clear the search |
| `Tab` / `Shift`+`Tab` | Next / previous collection |
| `Ctrl`+`F` | Pin or unpin a favorite |
| `Ctrl`+`S` | Cycle the sort mode |
| `Ctrl`+`P` | Preview the highlighted wallpaper, or revert |
| `Esc` | Clear the search; close if it is already empty |
| Scroll | Pan the strip or grid; one card per notch in carousel / stack |
| Click | Apply; in carousel / stack, a side card comes to the front first |
| Click outside | Close |

## Configuration

The config file is `$WALLDECK_CONFIG` if set, otherwise
`$XDG_CONFIG_HOME/walldeck/config.conf` (usually
`~/.config/walldeck/config.conf`). Write only what you want to change:

```ini
[paths]
wallpaper_dir      = ~/Pictures/Wallpapers
post_apply_command = matugen image {path}

[secondary]
secondary_enabled  = false        # if you run a single daemon

[layout]
position           = bottom       # top | bottom | left | right | center
view               = carousel     # flat | carousel | stack
thumb_aspect       = 16:9
thumb_shape        = rounded      # rounded | parallelogram | ellipse | squircle

[search]
search_font        = Inter
```

`[section]` headers are only for readability. Keys are global.

> [!NOTE]
> The second target is **on by default**, using the `overview` namespace. If no
> daemon is listening there, the wallpaper still applies, but you get a
> notification each time. Run `awww-daemon --namespace overview`, or set
> `secondary_enabled = false`.

| Reference | What it covers |
| --- | --- |
| [`config.example.conf`](config.example.conf) | Every key with its default, annotated |
| [`man 5 walldeck`](man/walldeck.5) | The same keys as a reference page |
| [`man walldeck`](man/walldeck.1) | Command line, controls, exit codes, files |

## Guides

<details>
<summary><b>Layouts and views</b></summary>
<br>

`position = center` (the default) is a grid sized by `grid_columns` and
`grid_rows`. The edge positions are strips showing `visible_items` thumbnails.
The search pill sits under the panel, except at `bottom`, where it goes above.
A centred grid with a single row becomes an endless strip (`strip_loop`).

`view = carousel` and `view = stack` draw the wallpapers as cards in perspective
and loop from the last back to the first. `view_visible`, `view_shade` and the
`carousel_*` / `stack_*` keys shape them.

</details>

<details>
<summary><b>Transitions</b></summary>
<br>

The `transition_*`, `resize`, `fill_color` and `filter` keys are passed to the
backend as the matching `--flag value`, and omitted when empty, so the backend's
own default applies. Anything else goes in `extra_args`:

```ini
transition_type  = wipe
transition_angle = 30
extra_args       = --invert-y
```

`extra_args` is split on whitespace with no quoting. Prefix a key with
`secondary_` or `preview_` to set it for that case only.

</details>

<details>
<summary><b>Subfolders and collections</b></summary>
<br>

With `recursive = true` (the default), subfolders are included, up to 8 levels,
skipping hidden and symlinked folders. A wallpaper is identified by its path
below `wallpaper_dir`, so equal filenames in different folders stay distinct.

`Tab` steps through **All**, the loose files, then each top-level folder. Search
applies inside the current collection.

`exclude` takes comma-separated, case-insensitive globs (`*` and `?`). A pattern
without `/` matches filenames in any folder; one with `/` matches the relative
path:

```ini
exclude = *-draft.*, private/*
```

</details>

<details>
<summary><b>Favorites and sorting</b></summary>
<br>

Pinned wallpapers are listed first and marked with a star (`favorite_badge`,
`favorite_badge_size`, `favorite_badge_color`). They are saved immediately to
`$XDG_STATE_HOME/walldeck/favorites`, one relative path per line.

`sort` is `name`, `newest` or `shuffle`, and applies while the search is empty.
During a search, match score ranks first and favorites only win ties.

</details>

<details>
<summary><b>Live preview</b></summary>
<br>

`Ctrl`+`P` applies the highlighted wallpaper to the main target with its own
short transition. It is momentary: moving the highlight does not change the
preview. Cancelling restores the original, while `Enter` on the previewed
wallpaper keeps it. The second target and the hook never run for a preview.

To revert, walldeck must know what was showing, so the backend has to report
exactly one wallpaper. If it can't, preview is disabled for that run and you are
notified. If walldeck is killed mid-preview, the previewed wallpaper stays.

Change the key with `preview_shortcut`, or set it to `none`.

</details>

<details>
<summary><b>Second target and effects</b></summary>
<br>

Your pick is applied again to `secondary_namespace`, after passing through an
ordered chain of effects:

| Effect | Result |
| --- | --- |
| `blur:<sigma>` | Gaussian blur; higher is blurrier |
| `dim:<0-1>` | Darken; `1` is black |
| `tint:<#rrggbb>:<0-1>` | Blend toward a colour; `1` is a flat fill |

```ini
secondary_effects = "blur:20, dim:0.4, tint:#1e1e2e:0.3"
```

Quote values containing `#`, which otherwise starts a comment. An empty chain
applies the wallpaper unchanged. Results are cached, so only the first pick of a
large image has to wait.

</details>

<details>
<summary><b>Thumbnail cache</b></summary>
<br>

One JPEG per wallpaper lives in `cache_dir/thumbs-<size>/`, keeping the image's
aspect ratio, so changing shape or layout never rebuilds it. Thumbnails
regenerate when the source changes and are removed when it disappears. Deleting
the cache is always safe.

Keep `thumbnail_size` at or above `icon_size`, or thumbnails are upscaled.

</details>

## Design notes

For anyone changing the code.

<details>
<summary><b>Rendering, motion and geometry</b></summary>
<br>

**Pacing.** Input handlers only update state and mark the surface dirty.
`draw()` alone attaches and commits, with at most one frame in flight, so
touchpad bursts can't outrun the compositor.

**Motion.** Scroll and highlight each have a target set by input and a rendered
value that eases toward it, so keys and momentum share one motion path.

**Shapes.** Every outline is a signed distance function (`shape.rs`), which
gives the antialiased mask, the selection ring and hit-testing from one
definition.

**Perspective.** Carousel and stack cards are rectangles projected through a
pinhole camera (`view3d.rs`). Each screen pixel maps back into card space, so the
frame tilts with its card and clicks use the same mapping.

**Compositing.** Buffers are premultiplied BGRA, blended in integer math, since
this is the hot path of a pure software renderer.

**Dependencies.** Five crates. Config parsing is a small `key = value` reader
rather than `serde` / `toml`. Search text uses `ab_glyph` with pair kerning and
no shaping, so Arabic and Indic scripts render unjoined.

</details>

## Development

```sh
cargo test
```

Tests run without a compositor, using a fake backend for the apply flow. The
Wayland event loop needs a live session and isn't covered.

## License

[MIT](LICENSE)
