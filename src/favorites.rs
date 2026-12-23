//! Pinned favorites: a plain text file with one wallpaper path (relative to
//! `wallpaper_dir`) per line, kept under the XDG state directory and written
//! atomically on every toggle.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// `$XDG_STATE_HOME/walldeck/favorites`, else `~/.local/state/walldeck/favorites`.
pub fn state_path(xdg_state_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    match xdg_state_home.filter(|s| !s.is_empty()) {
        Some(base) => Some(PathBuf::from(base).join("walldeck/favorites")),
        None => home.filter(|h| !h.is_empty()).map(|h| PathBuf::from(h).join(".local/state/walldeck/favorites")),
    }
}

pub fn default_path() -> Option<PathBuf> {
    state_path(std::env::var("XDG_STATE_HOME").ok().as_deref(), std::env::var("HOME").ok().as_deref())
}

/// One entry per non-empty line; duplicates collapse. Line endings are
/// stripped but other whitespace is kept (it can be part of a file name).
pub fn parse(text: &str) -> HashSet<String> {
    text.lines().map(|l| l.trim_end_matches('\r')).filter(|l| !l.is_empty()).map(str::to_string).collect()
}

/// Sorted, one per line. An entry that cannot be one line (it contains a
/// line break) is skipped: it could not be read back.
pub fn serialize(favorites: &HashSet<String>) -> String {
    let mut v: Vec<&String> = favorites.iter().filter(|p| !p.contains(['\n', '\r'])).collect();
    v.sort();
    v.into_iter().map(|p| format!("{p}\n")).collect()
}

/// Whether `rel_path` can be stored at all.
pub fn is_storable(rel_path: &str) -> bool {
    !rel_path.is_empty() && !rel_path.contains(['\n', '\r'])
}

/// Read the file; a missing or unreadable one is an empty set.
pub fn load(path: &Path) -> HashSet<String> {
    fs::read_to_string(path).map(|t| parse(&t)).unwrap_or_default()
}

/// Keep only favorites whose file still exists under `root`.
pub fn prune(favorites: &mut HashSet<String>, root: &Path) {
    favorites.retain(|p| root.join(p).exists());
}

/// Write through a temp file in the same directory and rename it over the
/// target, so a crash never leaves half a file.
pub fn save(path: &Path, favorites: &HashSet<String>) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".favorites.{}.tmp", std::process::id()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(serialize(favorites).as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(v: &[&str]) -> HashSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }
    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("walldeck-fav-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn state_path_prefers_xdg_then_home() {
        assert_eq!(state_path(Some("/x"), Some("/h")), Some(PathBuf::from("/x/walldeck/favorites")));
        assert_eq!(state_path(Some(""), Some("/h")), Some(PathBuf::from("/h/.local/state/walldeck/favorites")));
        assert_eq!(state_path(None, Some("/h")), Some(PathBuf::from("/h/.local/state/walldeck/favorites")));
        assert_eq!(state_path(None, None), None);
    }

    #[test]
    fn parse_ignores_blank_lines_and_collapses_duplicates() {
        assert_eq!(parse("a.jpg\n\nb/c.png\r\na.jpg\n  \n"), set(&["a.jpg", "b/c.png", "  "]), "only truly empty lines are skipped");
    }

    #[test]
    fn serialize_is_sorted_and_round_trips_odd_characters() {
        let f = set(&["z.jpg", "a b.jpg", "näch/é#%$.png", " lead.jpg", "dir/it's.jpg"]);
        let text = serialize(&f);
        assert_eq!(text.lines().next(), Some(" lead.jpg"));
        assert_eq!(parse(&text), f);
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn entries_with_line_breaks_are_not_storable() {
        assert!(!is_storable("a\nb.jpg") && !is_storable("") && is_storable("a b.jpg"));
        assert_eq!(serialize(&set(&["ok.jpg", "bad\nname.jpg"])), "ok.jpg\n");
    }

    #[test]
    fn save_is_atomic_and_load_reads_it_back() {
        let d = tmpdir("save");
        let p = d.join("state/walldeck/favorites"); // parent directories get created
        let f = set(&["a.jpg", "n/b.png"]);
        save(&p, &f).unwrap();
        assert_eq!(load(&p), f);
        save(&p, &set(&["c.jpg"])).unwrap();
        assert_eq!(load(&p), set(&["c.jpg"]), "rewritten, not appended");
        let leftovers: Vec<_> = fs::read_dir(p.parent().unwrap()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        assert_eq!(leftovers, vec!["favorites"], "no temp file left behind");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_missing_or_unreadable_file_is_an_empty_set() {
        let d = tmpdir("missing");
        assert!(load(&d.join("nope")).is_empty());
        assert!(load(&d).is_empty(), "a directory is not a file");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn prune_drops_favorites_whose_file_is_gone() {
        let d = tmpdir("prune");
        fs::create_dir_all(d.join("n")).unwrap();
        fs::write(d.join("n/keep.jpg"), b"x").unwrap();
        let mut f = set(&["n/keep.jpg", "gone.jpg"]);
        prune(&mut f, &d);
        assert_eq!(f, set(&["n/keep.jpg"]));
        let p = d.join("fav");
        save(&p, &f).unwrap();
        assert_eq!(load(&p), set(&["n/keep.jpg"]), "dropped on the next write");
        let _ = fs::remove_dir_all(&d);
    }
}
