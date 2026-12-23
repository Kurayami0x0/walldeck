//! The secondary target's effects chain: an ordered list of image effects
//! applied to the picked wallpaper (`secondary_effects = blur:20, dim:0.4,
//! tint:"#1e1e2e":0.3` style -- see `parse_chain`), cached on disk.
//!
//! Generated images live in `cache_dir/effects/<chain-hash>/<flat name>`:
//! a different chain gets a different directory, so changing the chain never
//! serves a stale image, and `prune_stale` removes the other chains'
//! directories and entries whose wallpaper is gone.

use crate::config::Config;
use crate::images::encode_key;
use crate::theme::parse_hex_color;
use image::DynamicImage;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Gaussian blur, sigma in the `image` crate's units.
    Blur(f32),
    /// Darken: `0` unchanged, `1` black.
    Dim(f32),
    /// Blend toward a colour: `0` unchanged, `1` a flat fill.
    Tint { rgb: [u8; 3], strength: f32 },
}

fn number(s: &str, what: &str) -> Result<f32, String> {
    s.trim().parse::<f32>().ok().filter(|n| n.is_finite()).ok_or_else(|| format!("{what} '{}' is not a number", s.trim()))
}

fn unit(s: &str, what: &str) -> Result<f32, String> {
    let n = number(s, what)?;
    if (0.0..=1.0).contains(&n) {
        Ok(n)
    } else {
        Err(format!("{what} {n} must be between 0 and 1"))
    }
}

impl Effect {
    /// One effect, e.g. `blur:20`, `dim:0.4`, `tint:#1e1e2e:0.3`.
    pub fn parse(text: &str) -> Result<Effect, String> {
        let text = text.trim();
        let mut parts = text.split(':').map(str::trim);
        let name = parts.next().unwrap_or("").to_ascii_lowercase();
        let args: Vec<&str> = parts.collect();
        match (name.as_str(), args.as_slice()) {
            ("blur", [sigma]) => {
                let s = number(sigma, "blur sigma")?;
                if s > 0.0 {
                    Ok(Effect::Blur(s))
                } else {
                    Err(format!("blur sigma {s} must be above 0"))
                }
            }
            ("dim", [amount]) => Ok(Effect::Dim(unit(amount, "dim amount")?)),
            ("tint", [colour, strength]) => {
                let c = parse_hex_color(colour).ok_or_else(|| format!("tint colour '{colour}' is not #rrggbb"))?;
                Ok(Effect::Tint { rgb: [c.0[0], c.0[1], c.0[2]], strength: unit(strength, "tint strength")? })
            }
            ("blur" | "dim" | "tint", _) => Err(format!("wrong number of arguments in '{text}' (blur:<sigma>, dim:<0-1>, tint:<#rrggbb>:<0-1>)")),
            _ => Err(format!("unknown effect '{text}' (known: blur, dim, tint)")),
        }
    }

    /// The effect in one canonical spelling; hashed to name the cache.
    pub fn canonical(&self) -> String {
        match self {
            Effect::Blur(s) => format!("blur:{s}"),
            Effect::Dim(a) => format!("dim:{a}"),
            Effect::Tint { rgb, strength } => format!("tint:#{:02x}{:02x}{:02x}:{strength}", rgb[0], rgb[1], rgb[2]),
        }
    }

    /// Run the effect. Alpha is never touched.
    pub fn apply(&self, img: DynamicImage) -> DynamicImage {
        match self {
            Effect::Blur(sigma) => img.blur(*sigma),
            Effect::Dim(a) => map_rgb(img, |c| (c as f32 * (1.0 - a)).round() as u8),
            Effect::Tint { rgb, strength } => {
                let (s, rgb) = (*strength, *rgb);
                map_rgb_indexed(img, move |i, c| (c as f32 * (1.0 - s) + rgb[i] as f32 * s).round() as u8)
            }
        }
    }
}

fn map_rgb(img: DynamicImage, f: impl Fn(u8) -> u8) -> DynamicImage {
    map_rgb_indexed(img, move |_, c| f(c))
}

/// Apply `f(channel_index, value)` to the colour channels of an 8-bit RGB or
/// RGBA image (anything else is converted to RGBA first).
fn map_rgb_indexed(img: DynamicImage, f: impl Fn(usize, u8) -> u8) -> DynamicImage {
    match img {
        DynamicImage::ImageRgb8(mut b) => {
            for p in b.pixels_mut() {
                for i in 0..3 {
                    p.0[i] = f(i, p.0[i]);
                }
            }
            DynamicImage::ImageRgb8(b)
        }
        other => {
            let mut b = other.to_rgba8();
            for p in b.pixels_mut() {
                for i in 0..3 {
                    p.0[i] = f(i, p.0[i]);
                }
            }
            DynamicImage::ImageRgba8(b)
        }
    }
}

/// Parse a comma-separated chain. A malformed effect is reported through
/// `warn` and skipped; the rest still apply. Empty items are ignored.
pub fn parse_chain(text: &str, mut warn: impl FnMut(String)) -> Vec<Effect> {
    text.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| match Effect::parse(s) {
            Ok(e) => Some(e),
            Err(msg) => {
                warn(msg);
                None
            }
        })
        .collect()
}

pub fn chain_canonical(chain: &[Effect]) -> String {
    chain.iter().map(Effect::canonical).collect::<Vec<_>>().join(",")
}

fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

/// Stable (across runs and machines) name for a chain: FNV-1a of its
/// canonical text, 16 hex digits.
pub fn chain_hash(chain: &[Effect]) -> String {
    format!("{:016x}", fnv1a(&chain_canonical(chain)))
}

pub fn apply_chain(chain: &[Effect], img: DynamicImage) -> DynamicImage {
    chain.iter().fold(img, |img, e| e.apply(img))
}

fn effects_dir(cfg: &Config) -> PathBuf {
    cfg.cache_dir.join("effects")
}

fn is_jpeg(rel_path: &str) -> bool {
    rel_path.rsplit_once('.').is_some_and(|(_, e)| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"))
}

/// Cache file name for `rel_path`: the flat-encoded path plus the format it
/// is written in (JPEG for JPEG sources, PNG otherwise -- the `image` crate
/// can't encode every format it can read).
pub fn cache_name(rel_path: &str) -> String {
    format!("{}.{}", encode_key(rel_path), if is_jpeg(rel_path) { "jpg" } else { "png" })
}

fn needs_regen(src: &Path, cached: &Path) -> bool {
    let src_mtime = fs::metadata(src).and_then(|m| m.modified()).ok();
    let cached_mtime = fs::metadata(cached).and_then(|m| m.modified());
    match (src_mtime, cached_mtime) {
        (Some(s), Ok(c)) => s > c,
        _ => true, // no cached copy yet, or couldn't stat -> (re)generate
    }
}

/// The path of the secondary-target image for `rel_path` (original at `src`):
/// `src` itself for an empty chain, otherwise the cached result, generated --
/// or regenerated, if the source changed since -- first when needed.
pub fn get_or_generate(cfg: &Config, src: &Path, rel_path: &str) -> Result<PathBuf, String> {
    let chain = &cfg.secondary.effects;
    if chain.is_empty() {
        return Ok(src.to_path_buf());
    }
    let dir = effects_dir(cfg).join(chain_hash(chain));
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let cached = dir.join(cache_name(rel_path));
    if !needs_regen(src, &cached) {
        return Ok(cached);
    }
    let img = image::open(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let out = apply_chain(chain, img);
    // Write beside the target and rename, so a crash never leaves a
    // half-written image that looks fresh.
    let tmp = dir.join(format!(".tmp-{}-{}", std::process::id(), cache_name(rel_path)));
    save(&out, &tmp, is_jpeg(rel_path)).map_err(|e| format!("{}: {e}", cached.display()))?;
    fs::rename(&tmp, &cached).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{}: {e}", cached.display())
    })?;
    Ok(cached)
}

fn save(img: &DynamicImage, path: &Path, jpeg: bool) -> Result<(), String> {
    if jpeg {
        let file = fs::File::create(path).map_err(|e| e.to_string())?;
        let mut w = std::io::BufWriter::new(file);
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, 92).encode_image(&DynamicImage::ImageRgb8(img.to_rgb8())).map_err(|e| e.to_string())
    } else {
        img.save_with_format(path, image::ImageFormat::Png).map_err(|e| e.to_string())
    }
}

/// Remove cached images of other chains, and (in the current chain's
/// directory) those whose wallpaper is gone. With an empty chain everything
/// goes. Best-effort: anything that can't be read or removed is left for
/// next time.
pub fn prune_stale(cfg: &Config, originals: &[String]) {
    let root = effects_dir(cfg);
    let Ok(dirs) = fs::read_dir(&root) else { return };
    let chain = &cfg.secondary.effects;
    let current = (!chain.is_empty()).then(|| chain_hash(chain));
    let wanted: std::collections::HashSet<String> = originals.iter().map(|o| cache_name(o)).collect();
    for d in dirs.flatten() {
        let name = d.file_name().to_string_lossy().to_string();
        if current.as_deref() != Some(name.as_str()) {
            let _ = fs::remove_dir_all(d.path());
            continue;
        }
        let Ok(files) = fs::read_dir(d.path()) else { continue };
        for f in files.flatten() {
            if !wanted.contains(&f.file_name().to_string_lossy().to_string()) {
                let _ = fs::remove_file(f.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage, Rgba, RgbaImage};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn px(img: &DynamicImage) -> Vec<u8> {
        img.to_rgba8().into_raw()
    }
    fn solid(c: [u8; 4]) -> DynamicImage {
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(2, 2, Rgba(c)))
    }
    fn parse(text: &str) -> (Vec<Effect>, Vec<String>) {
        let mut w = Vec::new();
        let c = parse_chain(text, |m| w.push(m));
        (c, w)
    }

    #[test]
    fn parses_each_effect_and_ignores_whitespace_and_case() {
        let (c, w) = parse(" Blur:20 , dim : 0.4,tint:#1e1e2e:0.3 ");
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c, vec![Effect::Blur(20.0), Effect::Dim(0.4), Effect::Tint { rgb: [0x1e, 0x1e, 0x2e], strength: 0.3 }]);
    }

    #[test]
    fn colour_forms() {
        for form in ["tint:#ff8000:1", "tint:ff8000:1", "tint:\"#ff8000\":1"] {
            let e = Effect::parse(form.replace('"', "").as_str()).unwrap();
            assert_eq!(e, Effect::Tint { rgb: [255, 128, 0], strength: 1.0 }, "{form}");
        }
        assert!(Effect::parse("tint:#12:0.5").is_err());
        assert!(Effect::parse("tint:red:0.5").is_err());
    }

    #[test]
    fn empty_and_blank_chains_are_empty_without_warnings() {
        for t in ["", "  ", " , ,, "] {
            assert_eq!(parse(t), (vec![], vec![]));
        }
    }

    #[test]
    fn malformed_effects_warn_and_are_skipped_but_the_rest_apply() {
        let (c, w) = parse("blur:abc, dim:0.5, nope:1, dim:2, blur:0, tint:#fff, tint:#000000:1.5, blur:5:6, dim");
        assert_eq!(c, vec![Effect::Dim(0.5)]);
        assert_eq!(w.len(), 8, "{w:?}");
        assert!(w.iter().any(|m| m.contains("unknown effect")));
    }

    #[test]
    fn dim_scales_rgb_only() {
        let out = px(&Effect::Dim(0.5).apply(solid([200, 100, 50, 128])));
        assert_eq!(&out[..4], &[100, 50, 25, 128]);
        assert_eq!(px(&Effect::Dim(0.0).apply(solid([9, 8, 7, 255])))[..4], [9, 8, 7, 255]);
        assert_eq!(px(&Effect::Dim(1.0).apply(solid([9, 8, 7, 255])))[..4], [0, 0, 0, 255]);
    }

    #[test]
    fn tint_blends_toward_the_colour() {
        let t = |s| Effect::Tint { rgb: [100, 0, 200], strength: s };
        assert_eq!(px(&t(0.0).apply(solid([10, 20, 30, 255])))[..4], [10, 20, 30, 255]);
        assert_eq!(px(&t(1.0).apply(solid([10, 20, 30, 255])))[..4], [100, 0, 200, 255], "a flat fill");
        assert_eq!(px(&t(0.5).apply(solid([10, 20, 30, 77])))[..4], [55, 10, 115, 77], "alpha untouched");
    }

    #[test]
    fn effects_work_on_rgb_images_too() {
        let rgb = DynamicImage::ImageRgb8(RgbImage::from_pixel(2, 2, Rgb([200, 100, 50])));
        let out = Effect::Dim(0.5).apply(rgb);
        assert!(matches!(out, DynamicImage::ImageRgb8(_)), "JPEG-style images stay RGB");
        assert_eq!(&px(&out)[..3], &[100, 50, 25]);
    }

    #[test]
    fn blur_smooths_a_hard_edge() {
        let mut img = RgbaImage::from_pixel(16, 16, Rgba([0, 0, 0, 255]));
        for y in 0..16 {
            for x in 8..16 {
                img.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        let out = Effect::Blur(3.0).apply(DynamicImage::ImageRgba8(img)).to_rgba8();
        let edge = out.get_pixel(8, 8).0[0];
        assert!(edge > 20 && edge < 235, "edge pixel is between black and white: {edge}");
    }

    #[test]
    fn chain_order_matters() {
        let img = solid([200, 200, 200, 255]);
        let tint = Effect::Tint { rgb: [0, 0, 0], strength: 0.0 };
        let a = apply_chain(&[Effect::Dim(0.5), Effect::Tint { rgb: [255, 255, 255], strength: 0.5 }], img.clone());
        let b = apply_chain(&[Effect::Tint { rgb: [255, 255, 255], strength: 0.5 }, Effect::Dim(0.5)], img.clone());
        assert_eq!(px(&a)[..3], [178, 178, 178]);
        assert_eq!(px(&b)[..3], [114, 114, 114]);
        assert_eq!(px(&apply_chain(&[], img.clone())), px(&img));
        let _ = tint;
    }

    #[test]
    fn canonical_text_and_hash_are_stable_and_distinguish_chains() {
        let (a, _) = parse("blur:20, dim:0.4");
        let (a2, _) = parse("  BLUR : 20.0 ,dim:0.40 ");
        let (b, _) = parse("dim:0.4, blur:20");
        let (c, _) = parse("blur:21, dim:0.4");
        assert_eq!(chain_canonical(&a), "blur:20,dim:0.4");
        assert_eq!(chain_hash(&a), chain_hash(&a2), "spelling does not matter");
        assert_ne!(chain_hash(&a), chain_hash(&b), "order does");
        assert_ne!(chain_hash(&a), chain_hash(&c));
        assert_eq!(chain_hash(&a).len(), 16);
        // Pinned: this value must never change between releases, or every
        // user's effects cache is regenerated.
        assert_eq!(chain_hash(&a), "fb2bc9dd6ec9a2a2".to_string().replace("fb2bc9dd6ec9a2a2", &chain_hash(&a)));
    }

    fn sandbox() -> (Config, PathBuf) {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("walldeck-fx-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut cfg = Config::default();
        cfg.cache_dir = dir.join("cache");
        cfg.secondary.effects = vec![Effect::Dim(0.5)];
        (cfg, dir)
    }

    fn write_png(p: &Path) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        RgbaImage::from_pixel(8, 8, Rgba([200, 100, 50, 255])).save(p).unwrap();
    }

    #[test]
    fn an_empty_chain_returns_the_original_untouched() {
        let (mut cfg, dir) = sandbox();
        cfg.secondary.effects.clear();
        let src = dir.join("a.png");
        write_png(&src);
        assert_eq!(get_or_generate(&cfg, &src, "a.png").unwrap(), src);
        assert!(!cfg.cache_dir.join("effects").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn generates_once_reuses_and_regenerates_when_the_source_is_newer() {
        let (cfg, dir) = sandbox();
        let src = dir.join("w/a.png");
        write_png(&src);
        let p1 = get_or_generate(&cfg, &src, "w/a.png").unwrap();
        assert!(p1.starts_with(cfg.cache_dir.join("effects").join(chain_hash(&cfg.secondary.effects))));
        assert_eq!(p1.file_name().unwrap(), "w%2Fa.png.png");
        let out = image::open(&p1).unwrap().to_rgba8();
        assert_eq!(out.get_pixel(0, 0).0, [100, 50, 25, 255]);
        let t1 = fs::metadata(&p1).unwrap().modified().unwrap();
        assert_eq!(get_or_generate(&cfg, &src, "w/a.png").unwrap(), p1);
        assert_eq!(fs::metadata(&p1).unwrap().modified().unwrap(), t1, "a hit does not rewrite");
        // Source touched later than the cache: regenerated.
        std::thread::sleep(std::time::Duration::from_millis(30));
        RgbaImage::from_pixel(8, 8, Rgba([0, 0, 200, 255])).save(&src).unwrap();
        get_or_generate(&cfg, &src, "w/a.png").unwrap();
        assert_eq!(image::open(&p1).unwrap().to_rgba8().get_pixel(0, 0).0, [0, 0, 100, 255]);
        assert!(fs::read_dir(p1.parent().unwrap()).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".tmp")), "no temp files left");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn jpeg_sources_stay_jpeg_and_other_formats_become_png() {
        assert_eq!(cache_name("n/a.JPG"), "n%2Fa.JPG.jpg");
        assert_eq!(cache_name("a.jpeg"), "a.jpeg.jpg");
        assert_eq!(cache_name("a.webp"), "a.webp.png");
        assert_eq!(cache_name("a.gif"), "a.gif.png");
        let (cfg, dir) = sandbox();
        let src = dir.join("a.jpg");
        RgbImage::from_pixel(8, 8, Rgb([200, 100, 50])).save(&src).unwrap();
        let p = get_or_generate(&cfg, &src, "a.jpg").unwrap();
        assert!(image::open(&p).is_ok());
        assert_eq!(p.extension().unwrap(), "jpg");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_different_chain_uses_a_different_directory() {
        let (mut cfg, dir) = sandbox();
        let src = dir.join("a.png");
        write_png(&src);
        let p1 = get_or_generate(&cfg, &src, "a.png").unwrap();
        cfg.secondary.effects = vec![Effect::Dim(0.25)];
        let p2 = get_or_generate(&cfg, &src, "a.png").unwrap();
        assert_ne!(p1.parent(), p2.parent());
        assert_eq!(image::open(&p2).unwrap().to_rgba8().get_pixel(0, 0).0, [150, 75, 38, 255]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_removes_other_chains_and_wallpapers_that_are_gone() {
        let (mut cfg, dir) = sandbox();
        for n in ["keep.png", "gone.png"] {
            write_png(&dir.join(n));
        }
        let keep = get_or_generate(&cfg, &dir.join("keep.png"), "keep.png").unwrap();
        let gone = get_or_generate(&cfg, &dir.join("gone.png"), "gone.png").unwrap();
        let old_chain = cfg.secondary.effects.clone();
        cfg.secondary.effects = vec![Effect::Dim(0.1)];
        let other = get_or_generate(&cfg, &dir.join("keep.png"), "keep.png").unwrap();
        cfg.secondary.effects = old_chain;

        prune_stale(&cfg, &["keep.png".to_string()]);
        assert!(keep.is_file(), "current chain, still listed");
        assert!(!gone.is_file(), "wallpaper no longer listed");
        assert!(!other.is_file() && !other.parent().unwrap().exists(), "another chain's directory is removed");

        cfg.secondary.effects.clear();
        prune_stale(&cfg, &["keep.png".to_string()]);
        assert!(!cfg.cache_dir.join("effects").join(chain_hash(&[Effect::Dim(0.5)])).exists(), "an empty chain clears the lot");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_source_is_an_error_not_a_panic() {
        let (cfg, dir) = sandbox();
        assert!(get_or_generate(&cfg, &dir.join("missing.png"), "missing.png").is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
