//! Vector text for the search pill: any TrueType/OpenType font, at any size
//! and weight.
//!
//! Fonts are found the way the rest of a desktop finds them -- through
//! fontconfig (`fc-match`) -- so `search_font = "Inter"` just works and
//! honours the user's fontconfig aliases, or a path to a font file can be
//! given directly. The weight is passed to fontconfig for static families
//! (it picks the nearest installed face) and, for variable fonts, applied
//! to the `wght` axis directly, so any value in the font's range works.
//!
//! Layout is deliberately simple: left-to-right, pair kerning, no shaping.
//! That covers Latin, Cyrillic, Greek and most symbol use; scripts that need
//! shaping (Arabic, Indic) will render unjoined.

use ab_glyph::{point, Font, FontVec, PxScale, ScaleFont, VariableFont};
use std::path::PathBuf;
use std::process::Command;

pub struct TextEngine {
    font: FontVec,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineMetrics {
    /// Distance from the baseline up to the top of the line (positive).
    pub ascent: f32,
    /// Distance from the baseline down to the bottom of the line (negative).
    pub descent: f32,
}

impl LineMetrics {
    pub fn height(&self) -> f32 {
        self.ascent - self.descent
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Source {
    Path(PathBuf),
    Family(String),
}

fn classify(spec: &str) -> Source {
    let spec = spec.trim();
    let lower = spec.to_ascii_lowercase();
    let looks_like_file = spec.contains('/')
        || spec.starts_with('~')
        || [".ttf", ".otf", ".ttc", ".otc"].iter().any(|e| lower.ends_with(e));
    if looks_like_file {
        let expanded = match spec.strip_prefix("~/") {
            Some(rest) => match std::env::var_os("HOME") {
                Some(home) => PathBuf::from(home).join(rest),
                None => PathBuf::from(spec),
            },
            None => PathBuf::from(spec),
        };
        Source::Path(expanded)
    } else {
        Source::Family(spec.to_string())
    }
}

/// CSS/OpenType weight (100-900) to fontconfig's own scale.
fn fc_weight(css: u16) -> i32 {
    // fontconfig: thin 0, extralight 40, light 50, regular 80, medium 100,
    // demibold 180, bold 200, extrabold 205, black 210.
    match css {
        0..=149 => 0,
        150..=249 => 40,
        250..=349 => 50,
        350..=449 => 80,
        450..=549 => 100,
        550..=649 => 180,
        650..=749 => 200,
        750..=849 => 205,
        _ => 210,
    }
}

/// Generic names fontconfig always resolves; asking for one of these and
/// getting a real family back is expected, not a substitution.
const GENERIC_FAMILIES: [&str; 8] =
    ["sans-serif", "sans", "serif", "monospace", "mono", "system-ui", "cursive", "fantasy"];

/// `Some(matched)` if the first family asked for isn't any of the families
/// fontconfig actually matched -- i.e. it silently substituted something
/// else because the requested font isn't installed.
fn substitution(requested: &str, matched_families: &str) -> Option<String> {
    let first = requested.split(',').next().unwrap_or("").trim().to_ascii_lowercase();
    if first.is_empty() || GENERIC_FAMILIES.contains(&first.as_str()) {
        return None;
    }
    let got: Vec<String> = matched_families.split(',').map(|f| f.trim().to_ascii_lowercase()).collect();
    if got.contains(&first) {
        None
    } else {
        Some(matched_families.split(',').next().unwrap_or("").trim().to_string())
    }
}

fn resolve(spec: &str, weight: u16) -> Result<(PathBuf, u32), String> {
    match classify(spec) {
        Source::Path(p) => {
            if p.is_file() {
                Ok((p, 0))
            } else {
                Err(format!("font file '{}' does not exist", p.display()))
            }
        }
        Source::Family(family) => {
            let pattern = format!("{}:weight={}", family, fc_weight(weight));
            let out = Command::new("fc-match")
                .args(["-f", "%{file}\n%{index}\n%{family}", &pattern])
                .output()
                .map_err(|e| format!("could not run fc-match ({e}); give search_font as a file path instead"))?;
            if !out.status.success() {
                return Err(format!("fc-match failed for '{family}'"));
            }
            let text = String::from_utf8_lossy(&out.stdout);
            let mut lines = text.lines();
            let file = lines.next().unwrap_or("").trim();
            let index: u32 = lines.next().and_then(|l| l.trim().parse().ok()).unwrap_or(0);
            if let Some(got) = lines.next().and_then(|fam| substitution(&family, fam)) {
                eprintln!("walldeck: font '{family}' is not installed; using '{got}' instead");
            }
            if file.is_empty() || !PathBuf::from(file).is_file() {
                return Err(format!("fontconfig found no font for '{family}'"));
            }
            Ok((PathBuf::from(file), index))
        }
    }
}

impl TextEngine {
    /// `spec` is a family name (resolved via fontconfig, comma-separated
    /// fallbacks allowed) or a path to a font file. `weight` is 100-900.
    pub fn load(spec: &str, weight: u16) -> Result<TextEngine, String> {
        let (path, index) = resolve(spec, weight)?;
        let data = std::fs::read(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        // Fontconfig packs a named-instance number into the high 16 bits of
        // the index; only the low bits select the face within a collection.
        let mut font = FontVec::try_from_vec_and_index(data, index & 0xFFFF)
            .map_err(|e| format!("{} is not a usable font: {e}", path.display()))?;
        if let Some(axis) = font.variations().into_iter().find(|a| &a.tag == b"wght") {
            let w = (weight as f32).clamp(axis.min_value, axis.max_value);
            font.set_variation(b"wght", w);
        }
        Ok(TextEngine { font })
    }

    pub fn has_glyph(&self, ch: char) -> bool {
        self.font.glyph_id(ch).0 != 0
    }

    pub fn metrics(&self, size: f32) -> LineMetrics {
        let s = self.font.as_scaled(PxScale::from(size));
        LineMetrics { ascent: s.ascent(), descent: s.descent() }
    }

    /// Advance width of `text` at `size` px, including pair kerning.
    pub fn measure(&self, text: &str, size: f32) -> f32 {
        let s = self.font.as_scaled(PxScale::from(size));
        let mut x = 0.0;
        let mut prev = None;
        for ch in text.chars() {
            let id = s.glyph_id(ch);
            if let Some(p) = prev {
                x += s.kern(p, id);
            }
            x += s.h_advance(id);
            prev = Some(id);
        }
        x
    }

    /// Rasterizes `text` with its origin at (`x`, `baseline`), calling
    /// `put(px, py, coverage)` for every covered pixel (coverage 0..=1).
    /// Returns the x where the text ends.
    pub fn draw(&self, text: &str, size: f32, x: f32, baseline: f32, mut put: impl FnMut(i32, i32, f32)) -> f32 {
        let s = self.font.as_scaled(PxScale::from(size));
        let mut pen = x;
        let mut prev = None;
        for ch in text.chars() {
            let id = s.glyph_id(ch);
            if let Some(p) = prev {
                pen += s.kern(p, id);
            }
            let glyph = id.with_scale_and_position(PxScale::from(size), point(pen, baseline));
            if let Some(outlined) = self.font.outline_glyph(glyph) {
                let b = outlined.px_bounds();
                outlined.draw(|gx, gy, c| put(b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32, c));
            }
            pen += s.h_advance(id);
            prev = Some(id);
        }
        pen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_families_are_told_apart() {
        assert_eq!(classify("Inter"), Source::Family("Inter".into()));
        assert_eq!(classify("JetBrains Mono, monospace"), Source::Family("JetBrains Mono, monospace".into()));
        assert_eq!(classify("/usr/share/fonts/x.ttf"), Source::Path("/usr/share/fonts/x.ttf".into()));
        assert_eq!(classify("fonts/x.otf"), Source::Path("fonts/x.otf".into()));
        assert_eq!(classify("Thing.TTF"), Source::Path("Thing.TTF".into()));
    }

    #[test]
    fn tilde_expands_to_home() {
        std::env::set_var("HOME", "/home/kura");
        assert_eq!(classify("~/f/x.ttf"), Source::Path("/home/kura/f/x.ttf".into()));
    }

    #[test]
    fn css_weights_map_to_fontconfig_steps() {
        assert_eq!(fc_weight(100), 0);
        assert_eq!(fc_weight(300), 50);
        assert_eq!(fc_weight(400), 80);
        assert_eq!(fc_weight(500), 100);
        assert_eq!(fc_weight(600), 180);
        assert_eq!(fc_weight(700), 200);
        assert_eq!(fc_weight(900), 210);
        // monotonic across the whole range
        let mut last = -1;
        for w in (100..=900).step_by(10) {
            let f = fc_weight(w);
            assert!(f >= last, "weight {w}");
            last = f;
        }
    }

    #[test]
    fn substitution_is_noticed_only_when_the_request_wasnt_met() {
        assert_eq!(substitution("Inter", "Inter,Inter Thin"), None);
        assert_eq!(substitution("inter", "Inter"), None, "case-insensitive");
        assert_eq!(substitution("Nope Font", "Inter,Inter Thin"), Some("Inter".into()));
        assert_eq!(substitution("Nope Font, Inter", "DejaVu Sans"), Some("DejaVu Sans".into()));
        assert_eq!(substitution("sans-serif", "DejaVu Sans"), None, "generics always resolve");
        assert_eq!(substitution("monospace", "Fira Code"), None);
        assert_eq!(substitution("", "DejaVu Sans"), None);
    }

    #[test]
    fn missing_font_file_is_a_clear_error() {
        let err = TextEngine::load("/nonexistent/nope.ttf", 400).err().unwrap();
        assert!(err.contains("does not exist"), "{err}");
    }

    /// Only meaningful where fontconfig has *some* sans font, which any
    /// desktop (and most CI images with fonts-dejavu) does; skipped
    /// otherwise rather than failing.
    #[test]
    fn a_system_font_measures_and_draws() {
        let Ok(e) = TextEngine::load("sans-serif", 400) else { return };
        assert!(e.has_glyph('a'));
        let w1 = e.measure("ab", 20.0);
        let w2 = e.measure("abab", 20.0);
        assert!(w1 > 0.0 && (w2 - 2.0 * w1).abs() < 4.0, "kerning aside, width is additive");
        assert!(e.measure("ab", 40.0) > 1.9 * w1, "scales with size");
        let m = e.metrics(20.0);
        assert!(m.ascent > 0.0 && m.descent < 0.0 && m.height() > 20.0 * 0.8);
        let mut covered = 0;
        e.draw("ab", 20.0, 0.0, 20.0, |_, _, c| {
            assert!((0.0..=1.0 + 1e-3).contains(&c));
            if c > 0.0 {
                covered += 1;
            }
        });
        assert!(covered > 20);
    }
}
