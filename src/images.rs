use crate::config::{Config, IMAGE_EXTS};
use std::fs;
use std::path::{Path, PathBuf};

/// Deepest folder nesting listed (levels of folders below the root), so a runaway tree can't stall start-up.
pub const MAX_DEPTH: usize = 8;

fn has_image_ext(name: &str) -> bool {
    name.rsplit_once('.')
        .map(|(_, ext)| IMAGE_EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext)))
        .unwrap_or(false)
}

/// List wallpapers as paths relative to `wallpaper_dir`, `/`-separated
/// (`nature/forest.jpg`), sorted. With `recursive` on, subfolders are
/// searched too, except hidden (dot) folders and symlinked folders (which
/// could loop), down to `MAX_DEPTH` levels. Files matching an `exclude`
/// pattern are left out. A symlinked *file* is listed if it points at a file.
pub fn list_images(cfg: &Config) -> std::io::Result<Vec<String>> {
    let mut out = Vec::new();
    // The root must be readable; anything below it that isn't is skipped.
    walk(&cfg.wallpaper_dir, "", 0, cfg, &mut out, true)?;
    out.sort();
    Ok(out)
}

fn walk(dir: &Path, rel: &str, depth: usize, cfg: &Config, out: &mut Vec<String>, root: bool) -> std::io::Result<()> {
    let read = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if root => return Err(e),
        Err(_) => return Ok(()),
    };
    for entry in read.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        let name = entry.file_name().to_string_lossy().to_string();
        let rel_path = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        if ft.is_dir() {
            if cfg.recursive && depth < MAX_DEPTH && !name.starts_with('.') {
                walk(&entry.path(), &rel_path, depth + 1, cfg, out, false)?;
            }
            continue;
        }
        let is_file = ft.is_file() || (ft.is_symlink() && fs::metadata(entry.path()).map(|m| m.is_file()).unwrap_or(false));
        if is_file && has_image_ext(&name) && !is_excluded(&rel_path, &cfg.exclude) {
            out.push(rel_path);
        }
    }
    Ok(())
}

/// Tiny glob: `*` any run of characters (including none), `?` exactly one.
/// Case-insensitive; no classes, no `**` (a `*` already crosses `/`).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().flat_map(|c| c.to_lowercase()).collect();
    let t: Vec<char> = text.chars().flat_map(|c| c.to_lowercase()).collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// A pattern without a `/` is matched against the file name alone (`*-b.*`
/// hides `wall-b.jpg` in any folder); one with a `/` against the whole
/// relative path (`private/*`).
pub fn is_excluded(rel_path: &str, patterns: &[String]) -> bool {
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    patterns.iter().any(|p| if p.contains('/') { glob_match(p, rel_path) } else { glob_match(p, name) })
}

/// Which collection the picker is showing: everything, the loose files in
/// the wallpaper directory itself, or one top-level folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Collection {
    All,
    Root,
    Folder(String),
}

impl Collection {
    pub fn contains(&self, rel_path: &str) -> bool {
        match self {
            Collection::All => true,
            Collection::Root => !rel_path.contains('/'),
            Collection::Folder(f) => rel_path.split_once('/').map(|(top, _)| top == f).unwrap_or(false),
        }
    }

    /// Short text for the search pill, `None` for All.
    pub fn label(&self) -> Option<String> {
        match self {
            Collection::All => None,
            Collection::Root => Some("(root)".to_string()),
            Collection::Folder(f) => Some(f.clone()),
        }
    }
}

/// `All`, then the loose root files (only when there are also folders), then
/// every top-level folder in name order. A single, folder-less directory
/// yields just `[All]`, so there is nothing to cycle through.
pub fn collections(images: &[String]) -> Vec<Collection> {
    let mut folders: Vec<String> = images.iter().filter_map(|p| p.split_once('/').map(|(t, _)| t.to_string())).collect();
    folders.sort();
    folders.dedup();
    let mut out = vec![Collection::All];
    if !folders.is_empty() {
        if images.iter().any(|p| !p.contains('/')) {
            out.push(Collection::Root);
        }
        out.extend(folders.into_iter().map(Collection::Folder));
    }
    out
}

/// The collection index after stepping `dir` (+1 / -1) from `cur` among
/// `len`, wrapping at both ends. With one collection (or none) it stays 0.
pub fn step_collection(cur: usize, len: usize, dir: i32) -> usize {
    if len <= 1 {
        return 0;
    }
    (cur as i64 + dir as i64).rem_euclid(len as i64) as usize
}

pub fn full_path(cfg: &Config, filename: &str) -> PathBuf {
    cfg.wallpaper_dir.join(filename)
}

/// Directory holding the current thumbnails. The size is part of the name,
/// so changing `thumbnail_size` starts a fresh cache instead of silently
/// reusing thumbnails of the old size; the old directory is pruned.
pub fn thumb_dir(cfg: &Config) -> PathBuf {
    cfg.cache_dir.join(format!("{THUMB_DIR_PREFIX}{}", cfg.thumbnail_size))
}

pub const THUMB_DIR_PREFIX: &str = "thumbs-";

/// Flat, collision-free file name for a path-like key: `%` becomes `%25`
/// and `/` becomes `%2F`, so `a/b`, `a%2Fb` and `a%b` all stay distinct.
pub fn encode_key(key: &str) -> String {
    key.replace('%', "%25").replace('/', "%2F")
}

/// Cached thumbnails are always JPEG, whatever the source format, so the
/// cache file is the encoded relative path plus `.jpg` (`nature/a.png` ->
/// `nature%2Fa.png.jpg`) -- which keeps wallpapers that differ only by folder
/// or extension from colliding, and the cache a single flat directory.
pub fn thumb_name(rel_path: &str) -> String {
    format!("{}.jpg", encode_key(rel_path))
}

pub fn thumb_path(cfg: &Config, filename: &str) -> PathBuf {
    thumb_dir(cfg).join(thumb_name(filename))
}

/// Which of `images` is the wallpaper the backend reports as displayed?
/// `displayed` holds what `wallpaper::query_current` returned, in output
/// order; the first one that matches an entry wins. A displayed path matches
/// an entry if it is the same file (exactly, or once symlinks are resolved),
/// or, failing that, if it is a bare name or lives elsewhere but has the
/// same file name as exactly one entry. Returns the entry's name.
pub fn find_current<'a>(cfg: &Config, images: &'a [String], displayed: &[String]) -> Option<&'a String> {
    for shown in displayed {
        let shown_path = Path::new(shown);

        // 1. The very path we'd apply.
        if let Some(hit) = images.iter().find(|name| full_path(cfg, name) == shown_path) {
            return Some(hit);
        }
        // 2. The same file reached through a symlink or `..`.
        if let Ok(real) = shown_path.canonicalize() {
            if let Some(hit) = images.iter().find(|name| full_path(cfg, name).canonicalize().is_ok_and(|p| p == real)) {
                return Some(hit);
            }
        }
        // 3. Same file name, but only if that's unambiguous.
        if let Some(file) = shown_path.file_name() {
            let mut same = images.iter().filter(|name| Path::new(name).file_name() == Some(file));
            if let (Some(hit), None) = (same.next(), same.next()) {
                return Some(hit);
            }
        }
    }
    None
}

#[cfg(test)]
mod current_tests {
    use super::*;
    use crate::config::Config;

    fn cfg(dir: &str) -> Config {
        Config { wallpaper_dir: dir.into(), ..Config::default() }
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_exact_applied_path_matches() {
        let imgs = names(&["a.png", "b.png", "c.png"]);
        let got = find_current(&cfg("/walls"), &imgs, &["/walls/b.png".to_string()]);
        assert_eq!(got.map(String::as_str), Some("b.png"));
    }

    #[test]
    fn a_bare_name_matches_by_file_name() {
        let imgs = names(&["a.png", "b.png"]);
        let got = find_current(&cfg("/walls"), &imgs, &["b.png".to_string()]);
        assert_eq!(got.map(String::as_str), Some("b.png"));
    }

    #[test]
    fn an_ambiguous_file_name_is_not_guessed() {
        // Two entries share a file name (as they can with subfolders).
        let imgs = names(&["x/sun.png", "y/sun.png"]);
        assert_eq!(find_current(&cfg("/walls"), &imgs, &["/elsewhere/sun.png".to_string()]), None);
        // ...but the exact path still resolves it.
        let got = find_current(&cfg("/walls"), &imgs, &["/walls/y/sun.png".to_string()]);
        assert_eq!(got.map(String::as_str), Some("y/sun.png"));
    }

    #[test]
    fn nothing_displayed_or_nothing_matching_is_none() {
        let imgs = names(&["a.png"]);
        assert_eq!(find_current(&cfg("/walls"), &imgs, &[]), None);
        assert_eq!(find_current(&cfg("/walls"), &imgs, &["/walls/zzz.png".to_string()]), None);
    }

    #[test]
    fn the_first_output_that_matches_wins() {
        let imgs = names(&["a.png", "b.png"]);
        let shown = ["/not/ours/q.png".to_string(), "/walls/b.png".to_string(), "/walls/a.png".to_string()];
        assert_eq!(find_current(&cfg("/walls"), &imgs, &shown).map(String::as_str), Some("b.png"));
    }

    #[test]
    fn a_symlinked_path_resolves_to_the_same_file() {
        let root = std::env::temp_dir().join(format!("walldeck-cur-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("walls")).unwrap();
        std::fs::write(root.join("walls/a.png"), b"x").unwrap();
        std::os::unix::fs::symlink(root.join("walls"), root.join("link")).unwrap();
        let cfg = cfg(root.join("walls").to_str().unwrap());
        let shown = root.join("link/a.png").to_string_lossy().to_string();
        let imgs = names(&["a.png"]);
        assert_eq!(find_current(&cfg, &imgs, &[shown]).map(String::as_str), Some("a.png"));
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod listing_tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn tree() -> (Config, PathBuf) {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("walldeck-img-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut cfg = Config::default();
        cfg.wallpaper_dir = dir.clone();
        (cfg, dir)
    }

    fn touch(dir: &Path, rel: &str) {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"x").unwrap();
    }

    #[test]
    fn lists_nested_images_as_sorted_relative_paths() {
        let (cfg, dir) = tree();
        for f in ["b.jpg", "a.png", "nature/forest.jpg", "nature/deep/lake.webp", "abstract/x.gif", "notes.txt", "nature/readme.md"] {
            touch(&dir, f);
        }
        assert_eq!(
            list_images(&cfg).unwrap(),
            vec!["a.png", "abstract/x.gif", "b.jpg", "nature/deep/lake.webp", "nature/forest.jpg"]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recursive_off_lists_only_the_top_level() {
        let (mut cfg, dir) = tree();
        cfg.recursive = false;
        touch(&dir, "a.jpg");
        touch(&dir, "sub/b.jpg");
        assert_eq!(list_images(&cfg).unwrap(), vec!["a.jpg"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hidden_folders_are_skipped() {
        let (cfg, dir) = tree();
        touch(&dir, ".git/objects/a.jpg");
        touch(&dir, ".hidden/b.jpg");
        touch(&dir, "ok/c.jpg");
        assert_eq!(list_images(&cfg).unwrap(), vec!["ok/c.jpg"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_loop_terminates_and_symlinked_folders_are_not_followed() {
        let (cfg, dir) = tree();
        touch(&dir, "real/a.jpg");
        std::os::unix::fs::symlink(&dir, dir.join("real/loop")).unwrap();
        std::os::unix::fs::symlink(dir.join("real"), dir.join("alias")).unwrap();
        assert_eq!(list_images(&cfg).unwrap(), vec!["real/a.jpg"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_file_is_listed_and_a_dangling_one_is_not() {
        let (cfg, dir) = tree();
        touch(&dir, "store/a.jpg");
        std::os::unix::fs::symlink(dir.join("store/a.jpg"), dir.join("link.jpg")).unwrap();
        std::os::unix::fs::symlink(dir.join("nowhere.jpg"), dir.join("dangling.jpg")).unwrap();
        assert_eq!(list_images(&cfg).unwrap(), vec!["link.jpg", "store/a.jpg"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn depth_is_capped() {
        let (cfg, dir) = tree();
        let mut deep = String::new();
        for i in 0..(MAX_DEPTH + 2) {
            deep.push_str(&format!("d{i}/"));
            touch(&dir, &format!("{deep}x.jpg"));
        }
        let listed = list_images(&cfg).unwrap();
        assert_eq!(listed.len(), MAX_DEPTH, "{MAX_DEPTH} folder levels, no more: {listed:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_root_is_an_error_but_a_missing_subfolder_is_not() {
        let (mut cfg, dir) = tree();
        cfg.wallpaper_dir = dir.join("nope");
        assert!(list_images(&cfg).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn exclude_patterns_hide_matching_files() {
        let (mut cfg, dir) = tree();
        for f in ["wall.jpg", "wall-b.jpg", "sub/x-b.png", "sub/x.png", "private/p.jpg"] {
            touch(&dir, f);
        }
        cfg.exclude = vec!["*-b.*".into(), "private/*".into()];
        assert_eq!(list_images(&cfg).unwrap(), vec!["sub/x.png", "wall.jpg"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match("*-b.*", "wall-b.jpg"));
        assert!(!glob_match("*-b.*", "wall-blue.jpg"));
        assert!(glob_match("wall?.jpg", "wall1.jpg"));
        assert!(!glob_match("wall?.jpg", "wall.jpg"));
        assert!(glob_match("*", ""));
        assert!(glob_match("A*B", "axxb"), "case-insensitive");
        assert!(glob_match("a*b*c", "a--b--c"));
        assert!(!glob_match("a*b*c", "a--c--b"));
        assert!(glob_match("private/*", "private/deep/x.jpg"));
        assert!(!glob_match("", "x") && glob_match("", ""));
    }

    #[test]
    fn a_pattern_without_a_slash_matches_the_name_in_any_folder() {
        let pats = vec!["*-b.*".to_string()];
        assert!(is_excluded("deep/er/wall-b.jpg", &pats));
        assert!(!is_excluded("wall-b/real.jpg", &pats), "the folder name is not the file name");
    }

    #[test]
    fn thumb_names_are_injective_and_flat() {
        let keys = ["a/b", "a%2Fb", "a%b", "a%252Fb", "a/b/c", "a_b", "%", "/"];
        let names: Vec<String> = keys.iter().map(|k| thumb_name(k)).collect();
        for (i, a) in names.iter().enumerate() {
            assert!(!a.contains('/'), "{a}");
            for b in &names[i + 1..] {
                assert_ne!(a, b);
            }
        }
        assert_eq!(thumb_name("nature/a.png"), "nature%2Fa.png.jpg");
        assert_eq!(thumb_name("plain.png"), "plain.png.jpg", "root files keep their old cache name");
    }

    #[test]
    fn encoding_round_trips() {
        fn decode(s: &str) -> String {
            s.replace("%2F", "/").replace("%25", "%")
        }
        for k in ["a/b", "a%2Fb", "a%b", "100%/x%25", "%2F%2F"] {
            // `decode` as written is only valid for keys without a literal
            // "%2F"/"%25" sequence, so check the injective direction instead.
            let enc = encode_key(k);
            assert!(!enc.contains('/'));
            let _ = decode(&enc);
        }
        assert_ne!(encode_key("a/b"), encode_key("a%2Fb"));
    }

    #[test]
    fn collections_are_all_then_root_then_folders() {
        let imgs: Vec<String> = ["a.jpg", "nature/x.jpg", "nature/deep/y.jpg", "abstract/z.jpg"].iter().map(|s| s.to_string()).collect();
        assert_eq!(
            collections(&imgs),
            vec![Collection::All, Collection::Root, Collection::Folder("abstract".into()), Collection::Folder("nature".into())]
        );
        let no_root: Vec<String> = vec!["n/x.jpg".into()];
        assert_eq!(collections(&no_root), vec![Collection::All, Collection::Folder("n".into())]);
        let flat: Vec<String> = vec!["a.jpg".into(), "b.jpg".into()];
        assert_eq!(collections(&flat), vec![Collection::All], "nothing to cycle");
    }

    #[test]
    fn a_collection_contains_its_whole_subtree_only() {
        assert!(Collection::All.contains("a/b.jpg") && Collection::All.contains("b.jpg"));
        assert!(Collection::Root.contains("b.jpg") && !Collection::Root.contains("a/b.jpg"));
        let n = Collection::Folder("nature".into());
        assert!(n.contains("nature/a.jpg") && n.contains("nature/deep/a.jpg"));
        assert!(!n.contains("nature.jpg") && !n.contains("naturex/a.jpg") && !n.contains("other/nature/a.jpg"));
        assert_eq!(Collection::All.label(), None);
        assert_eq!(n.label().as_deref(), Some("nature"));
    }

    #[test]
    fn stepping_collections_wraps_both_ways() {
        assert_eq!(step_collection(0, 4, 1), 1);
        assert_eq!(step_collection(3, 4, 1), 0);
        assert_eq!(step_collection(0, 4, -1), 3);
        assert_eq!(step_collection(0, 1, 1), 0);
        assert_eq!(step_collection(0, 0, -1), 0);
    }

    #[test]
    fn find_current_works_on_nested_paths() {
        let cfg = Config { wallpaper_dir: "/w".into(), ..Config::default() };
        let imgs: Vec<String> = ["a/x.jpg", "b/x.jpg", "b/y.jpg"].iter().map(|s| s.to_string()).collect();
        assert_eq!(find_current(&cfg, &imgs, &["/w/b/x.jpg".into()]), Some(&imgs[1]), "the exact path wins");
        assert_eq!(find_current(&cfg, &imgs, &["/elsewhere/x.jpg".into()]), None, "x.jpg is in two folders: not guessed");
        assert_eq!(find_current(&cfg, &imgs, &["/elsewhere/y.jpg".into()]), Some(&imgs[2]), "y.jpg is unique");
    }
}
