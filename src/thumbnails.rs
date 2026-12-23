//! Thumbnail cache: decode and resize in-process with `image` + `rayon`.
//!
//! Cache layout is one JPEG per wallpaper under `cache_dir/thumbs-<size>/`,
//! named after the wallpaper (see `images::thumb_name`). Thumbnails keep the
//! wallpaper's own aspect ratio -- cropping and fitting to a cell's shape
//! happens at draw time -- so one cache serves every thumbnail shape and
//! layout. They are regenerated when the source is newer, and pruned when the
//! source disappears, so the cache stays in step with the wallpaper
//! directory without ever needing a manual clear.

use crate::config::Config;
use crate::feedback::{notify, play_sound};
use crate::images::{full_path, thumb_dir, thumb_name, thumb_path, THUMB_DIR_PREFIX};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use rayon::prelude::*;
use std::fs;
use std::io::BufWriter;

/// If `path` (or its nearest existing ancestor) is owned by a different
/// user than the one running us, say so -- that's the single most common
/// cause of a cache directory refusing writes (typically left behind by an
/// earlier run under `sudo`), and the raw OS error alone doesn't point at
/// it. Empty string if nothing useful to add.
fn ownership_hint(path: &std::path::Path) -> String {
    use std::os::unix::fs::MetadataExt;

    let mut probe = path;
    let existing = loop {
        if let Ok(meta) = fs::metadata(probe) {
            break Some((probe, meta));
        }
        match probe.parent() {
            Some(parent) if parent != probe => probe = parent,
            _ => break None,
        }
    };
    let Some((found, meta)) = existing else {
        return String::new();
    };
    let owner_uid = meta.uid();
    // SAFETY: getuid() has no documented failure mode and no preconditions.
    let our_uid = unsafe { libc_getuid() };
    if owner_uid == our_uid {
        return String::new();
    }
    format!(
        " ('{}' is owned by uid {owner_uid}, not you -- if an earlier run \
         used sudo by mistake, `sudo chown -R $USER: '{}'` or removing it \
         and letting walldeck recreate it should fix this)",
        found.display(),
        found.display(),
    )
}

extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
}

/// True if `src` has no thumbnail yet, or the thumbnail predates the source.
fn needs_thumb(src: &std::path::Path, thumb: &std::path::Path) -> bool {
    let src_mtime = fs::metadata(src).and_then(|m| m.modified()).ok();
    let thumb_meta = fs::metadata(thumb).and_then(|m| m.modified());

    match (src_mtime, thumb_meta) {
        (Some(src_t), Ok(thumb_t)) => src_t > thumb_t,
        _ => true, // no thumb yet, or couldn't stat -> (re)generate
    }
}

/// Downscale a source image so its longest edge is `size` (never upscaling)
/// and write it into the cache as a JPEG. The aspect ratio is preserved.
///
/// The file is written under a temporary name and renamed into place, so a
/// run killed mid-write (or two walldeck instances at once) can never leave a
/// truncated thumbnail that later looks fresh.
fn generate_one(src: &std::path::Path, thumb: &std::path::Path, size: u32, quality: u8) -> Result<(), String> {
    let img = image::open(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let img = if img.width().max(img.height()) > size {
        // CatmullRom is nearly as sharp as Lanczos3 for thumbnails at a
        // fraction of the cost, which matters on a first run over a big
        // wallpaper folder.
        img.resize(size, size, FilterType::CatmullRom)
    } else {
        img
    };
    // JPEG has no alpha; flatten (transparent PNGs come out over black).
    let rgb = img.to_rgb8();

    let tmp = thumb.with_extension("jpg.tmp");
    let write = || -> Result<(), String> {
        let file = fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
        let mut out = BufWriter::new(file);
        JpegEncoder::new_with_quality(&mut out, quality)
            .encode_image(&rgb)
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::io::Write::flush(&mut out).map_err(|e| format!("{}: {e}", tmp.display()))?;
        fs::rename(&tmp, thumb).map_err(|e| format!("{}: {e}", thumb.display()))
    };
    let result = write();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Build or refresh the cache in parallel (rayon's global pool already caps
/// concurrency at the core count), then prune orphans.
pub fn ensure_thumbnails(cfg: &Config, images: &[String]) -> std::io::Result<()> {
    let dir = thumb_dir(cfg);
    fs::create_dir_all(&dir).map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!("{}: {e}{}", dir.display(), ownership_hint(&cfg.cache_dir)),
        )
    })?;

    let pending: Vec<&String> = images
        .iter()
        .filter(|img| needs_thumb(&full_path(cfg, img), &thumb_path(cfg, img)))
        .collect();

    // Only announce when there's actually work to do -- on the common path
    // the cache is warm and the picker should just appear.
    if !pending.is_empty() {
        notify(
            cfg,
            "walldeck",
            &format!("Generating {} thumbnail(s)…", pending.len()),
        );
        play_sound(cfg);
    }

    pending.par_iter().for_each(|img| {
        let src = full_path(cfg, img);
        let thumb = thumb_path(cfg, img);
        if let Err(e) = generate_one(&src, &thumb, cfg.thumbnail_size, cfg.thumbnail_quality) {
            eprintln!("walldeck: thumbnail generation failed for {img}: {e}");
        }
    });

    prune_stale(cfg, images)?;
    Ok(())
}

/// Remove everything in the cache that the current run doesn't use:
/// thumbnails whose wallpaper no longer exists, thumbnail directories of
/// other sizes, and the loose files an older walldeck left directly in
/// `cache_dir` (square cover-crops, before thumbnails kept their aspect).
/// The `blurred` directory is somebody else's and is left alone.
fn prune_stale(cfg: &Config, images: &[String]) -> std::io::Result<()> {
    let current = thumb_dir(cfg);
    let wanted: std::collections::HashSet<String> = images.iter().map(|i| thumb_name(i)).collect();

    for entry in fs::read_dir(&cfg.cache_dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let kind = entry.file_type()?;
        if kind.is_file() {
            // Legacy thumbnail (or stray file): nothing lives loose here now.
            let _ = fs::remove_file(&path);
        } else if kind.is_dir() && name.starts_with(THUMB_DIR_PREFIX) && path != current {
            let _ = fs::remove_dir_all(&path);
        }
    }

    for entry in fs::read_dir(&current)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !wanted.contains(&name) {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A fresh wallpaper dir + cache dir under the OS temp dir.
    fn sandbox(tag: &str) -> (PathBuf, Config) {
        let root = std::env::temp_dir().join(format!("walldeck-thumbs-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("walls")).unwrap();
        let cfg = Config {
            wallpaper_dir: root.join("walls"),
            cache_dir: root.join("cache"),
            notifications: false,
            sound_file: None,
            thumbnail_size: 64,
            ..Config::default()
        };
        (root, cfg)
    }

    fn write_png(path: &std::path::Path, w: u32, h: u32) {
        image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, 90]))
            .save(path)
            .unwrap();
    }

    #[test]
    fn thumbnails_keep_the_aspect_ratio_and_are_jpeg() {
        let (root, cfg) = sandbox("aspect");
        write_png(&cfg.wallpaper_dir.join("wide.png"), 400, 200);
        write_png(&cfg.wallpaper_dir.join("tall.png"), 100, 300);
        let images = vec!["tall.png".to_string(), "wide.png".to_string()];
        ensure_thumbnails(&cfg, &images).unwrap();

        let wide = thumb_path(&cfg, "wide.png");
        assert_eq!(wide.file_name().unwrap(), "wide.png.jpg");
        assert_eq!(image::image_dimensions(&wide).unwrap(), (64, 32), "longest edge = thumbnail_size");
        assert_eq!(image::image_dimensions(thumb_path(&cfg, "tall.png")).unwrap(), (21, 64));
        let bytes = fs::read(&wide).unwrap();
        assert_eq!(&bytes[..2], &[0xFF, 0xD8], "JPEG magic, whatever the source format");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn small_sources_are_not_upscaled() {
        let (root, cfg) = sandbox("small");
        write_png(&cfg.wallpaper_dir.join("tiny.png"), 40, 20);
        ensure_thumbnails(&cfg, &["tiny.png".to_string()]).unwrap();
        assert_eq!(image::image_dimensions(thumb_path(&cfg, "tiny.png")).unwrap(), (40, 20));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_warm_cache_is_left_alone_and_no_temp_files_remain() {
        let (root, cfg) = sandbox("warm");
        write_png(&cfg.wallpaper_dir.join("a.png"), 200, 100);
        let images = vec!["a.png".to_string()];
        ensure_thumbnails(&cfg, &images).unwrap();
        let thumb = thumb_path(&cfg, "a.png");
        let first = fs::metadata(&thumb).unwrap().modified().unwrap();
        assert!(!needs_thumb(&cfg.wallpaper_dir.join("a.png"), &thumb));
        ensure_thumbnails(&cfg, &images).unwrap();
        assert_eq!(fs::metadata(&thumb).unwrap().modified().unwrap(), first, "not regenerated");
        let leftovers: Vec<_> = fs::read_dir(thumb_dir(&cfg))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn pruning_drops_orphans_other_sizes_and_legacy_files_but_not_blurred() {
        let (root, cfg) = sandbox("prune");
        write_png(&cfg.wallpaper_dir.join("keep.png"), 80, 80);
        let images = vec!["keep.png".to_string()];
        ensure_thumbnails(&cfg, &images).unwrap();

        // An orphan in the current dir, an old-size dir, a legacy loose
        // thumbnail, and a generated blur that must survive.
        fs::write(thumb_dir(&cfg).join("gone.png.jpg"), b"x").unwrap();
        fs::create_dir_all(cfg.cache_dir.join("thumbs-350")).unwrap();
        fs::write(cfg.cache_dir.join("thumbs-350/old.jpg"), b"x").unwrap();
        fs::write(cfg.cache_dir.join("keep.png"), b"legacy square crop").unwrap();
        fs::create_dir_all(cfg.cache_dir.join("blurred")).unwrap();
        fs::write(cfg.cache_dir.join("blurred/keep-b.png"), b"blur").unwrap();

        ensure_thumbnails(&cfg, &images).unwrap();
        assert!(thumb_path(&cfg, "keep.png").is_file());
        assert!(!thumb_dir(&cfg).join("gone.png.jpg").exists(), "orphan pruned");
        assert!(!cfg.cache_dir.join("thumbs-350").exists(), "other size pruned");
        assert!(!cfg.cache_dir.join("keep.png").exists(), "legacy loose file pruned");
        assert!(cfg.cache_dir.join("blurred/keep-b.png").is_file(), "blurred copies untouched");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn changing_the_size_starts_a_fresh_cache() {
        let (root, mut cfg) = sandbox("resize");
        write_png(&cfg.wallpaper_dir.join("a.png"), 300, 300);
        let images = vec!["a.png".to_string()];
        ensure_thumbnails(&cfg, &images).unwrap();
        assert_eq!(image::image_dimensions(thumb_path(&cfg, "a.png")).unwrap(), (64, 64));
        cfg.thumbnail_size = 96;
        ensure_thumbnails(&cfg, &images).unwrap();
        assert_eq!(image::image_dimensions(thumb_path(&cfg, "a.png")).unwrap(), (96, 96));
        assert!(!cfg.cache_dir.join("thumbs-64").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn unreadable_sources_do_not_stop_the_rest() {
        let (root, cfg) = sandbox("bad");
        fs::write(cfg.wallpaper_dir.join("broken.png"), b"not an image").unwrap();
        write_png(&cfg.wallpaper_dir.join("ok.png"), 90, 60);
        let images = vec!["broken.png".to_string(), "ok.png".to_string()];
        ensure_thumbnails(&cfg, &images).unwrap();
        assert!(thumb_path(&cfg, "ok.png").is_file());
        assert!(!thumb_path(&cfg, "broken.png").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn nested_wallpapers_get_flat_thumbnails_and_survive_pruning() {
        let (root, cfg) = sandbox("nested");
        fs::create_dir_all(cfg.wallpaper_dir.join("a")).unwrap();
        fs::create_dir_all(cfg.wallpaper_dir.join("b")).unwrap();
        write_png(&cfg.wallpaper_dir.join("a/x.png"), 80, 40);
        write_png(&cfg.wallpaper_dir.join("b/x.png"), 40, 80);
        let images = vec!["a/x.png".to_string(), "b/x.png".to_string()];
        ensure_thumbnails(&cfg, &images).unwrap();
        let (ta, tb) = (thumb_path(&cfg, "a/x.png"), thumb_path(&cfg, "b/x.png"));
        assert!(ta.is_file() && tb.is_file() && ta != tb, "same file name in two folders must not collide");
        assert_eq!(ta.parent(), tb.parent(), "the cache stays one flat directory");
        // Dropping one wallpaper prunes only its thumbnail.
        ensure_thumbnails(&cfg, &images[..1]).unwrap();
        assert!(ta.is_file() && !tb.is_file());
        let _ = fs::remove_dir_all(&root);
    }
}
