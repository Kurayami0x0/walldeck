//! The order wallpapers are listed in when the search box is empty (and the
//! tie-break when it isn't): pinned favorites first, then the chosen sort
//! mode. Pure, so it is easy to test.

use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortMode {
    /// Alphabetical by relative path.
    Name,
    /// Most recently modified first.
    Newest,
    /// A random order, fixed for as long as the seed is.
    Shuffle,
}

impl SortMode {
    pub fn parse(s: &str) -> Option<SortMode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "name" => Some(SortMode::Name),
            "newest" => Some(SortMode::Newest),
            "shuffle" => Some(SortMode::Shuffle),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SortMode::Name => "name",
            SortMode::Newest => "newest",
            SortMode::Shuffle => "shuffle",
        }
    }

    /// Name -> newest -> shuffle -> name.
    pub fn next(self) -> SortMode {
        match self {
            SortMode::Name => SortMode::Newest,
            SortMode::Newest => SortMode::Shuffle,
            SortMode::Shuffle => SortMode::Name,
        }
    }
}

/// What the ordering needs to know about one wallpaper.
pub struct Item<'a> {
    pub path: &'a str,
    /// Modification time, seconds since the epoch (0 when unknown).
    pub mtime: i64,
}

fn xorshift(mut x: u64) -> u64 {
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    x
}

fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

/// A fresh shuffle seed from the clock and process id: no `rand` crate.
pub fn new_seed() -> u64 {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
    xorshift(nanos ^ ((std::process::id() as u64) << 32)) | 1
}

/// Where `path` lands in a shuffle with this seed. Depends on the path
/// alone, so adding or removing other wallpapers never reshuffles the rest.
fn shuffle_key(seed: u64, path: &str) -> u64 {
    xorshift(xorshift((seed ^ fnv1a(path)) | 1))
}

/// Indices into `items`, in display order: favorites first, then by `mode`,
/// with ties (and anything otherwise equal) broken by path so the result is
/// fully deterministic.
pub fn order(items: &[Item], mode: SortMode, favorites: &HashSet<String>, seed: u64) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..items.len()).collect();
    idx.sort_by(|&a, &b| {
        let (x, y) = (&items[a], &items[b]);
        let fav = favorites.contains(y.path).cmp(&favorites.contains(x.path)); // true sorts first
        fav.then_with(|| match mode {
            SortMode::Name => std::cmp::Ordering::Equal,
            SortMode::Newest => y.mtime.cmp(&x.mtime),
            SortMode::Shuffle => shuffle_key(seed, x.path).cmp(&shuffle_key(seed, y.path)),
        })
        .then_with(|| x.path.cmp(y.path))
    });
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items<'a>(v: &[(&'a str, i64)]) -> Vec<Item<'a>> {
        v.iter().map(|&(path, mtime)| Item { path, mtime }).collect()
    }
    fn paths<'a>(it: &[Item<'a>], o: &[usize]) -> Vec<&'a str> {
        o.iter().map(|&i| it[i].path).collect()
    }
    fn favs(v: &[&str]) -> HashSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn name_order_is_alphabetical_by_path() {
        let it = items(&[("b.jpg", 1), ("a/z.jpg", 2), ("a.jpg", 3)]);
        assert_eq!(paths(&it, &order(&it, SortMode::Name, &favs(&[]), 1)), ["a.jpg", "a/z.jpg", "b.jpg"]);
    }

    #[test]
    fn newest_is_descending_with_name_breaking_ties() {
        let it = items(&[("old.jpg", 10), ("b.jpg", 50), ("a.jpg", 50), ("mid.jpg", 30)]);
        assert_eq!(paths(&it, &order(&it, SortMode::Newest, &favs(&[]), 1)), ["a.jpg", "b.jpg", "mid.jpg", "old.jpg"]);
    }

    #[test]
    fn favorites_are_pinned_first_whatever_the_mode() {
        let it = items(&[("a.jpg", 1), ("b.jpg", 99), ("c.jpg", 50), ("d.jpg", 2)]);
        let f = favs(&["d.jpg", "a.jpg"]);
        assert_eq!(paths(&it, &order(&it, SortMode::Name, &f, 1)), ["a.jpg", "d.jpg", "b.jpg", "c.jpg"]);
        assert_eq!(paths(&it, &order(&it, SortMode::Newest, &f, 1)), ["d.jpg", "a.jpg", "b.jpg", "c.jpg"]);
        let s = paths(&it, &order(&it, SortMode::Shuffle, &f, 7));
        assert_eq!(s.iter().take(2).copied().collect::<HashSet<_>>(), ["a.jpg", "d.jpg"].into_iter().collect());
    }

    #[test]
    fn shuffle_is_a_permutation_stable_for_a_seed_and_different_across_seeds() {
        let names: Vec<String> = (0..60).map(|i| format!("w{i:02}.jpg")).collect();
        let it: Vec<Item> = names.iter().map(|n| Item { path: n, mtime: 0 }).collect();
        let a = order(&it, SortMode::Shuffle, &favs(&[]), 12345);
        assert_eq!(a, order(&it, SortMode::Shuffle, &favs(&[]), 12345), "same seed, same order");
        let mut sorted = a.clone();
        sorted.sort();
        assert_eq!(sorted, (0..60).collect::<Vec<_>>(), "every wallpaper exactly once");
        assert_ne!(a, order(&it, SortMode::Shuffle, &favs(&[]), 999), "a new seed reshuffles");
        assert_ne!(a, (0..60).collect::<Vec<_>>(), "and it is not just the name order");
    }

    #[test]
    fn a_wallpaper_keeps_its_shuffle_rank_when_others_come_and_go() {
        let all: Vec<String> = (0..30).map(|i| format!("w{i}.jpg")).collect();
        let it: Vec<Item> = all.iter().map(|n| Item { path: n, mtime: 0 }).collect();
        let full: Vec<&str> = paths(&it, &order(&it, SortMode::Shuffle, &favs(&[]), 5));
        let fewer: Vec<Item> = all.iter().step_by(2).map(|n| Item { path: n, mtime: 0 }).collect();
        let part: Vec<&str> = paths(&fewer, &order(&fewer, SortMode::Shuffle, &favs(&[]), 5));
        let filtered: Vec<&str> = full.into_iter().filter(|p| part.contains(p)).collect();
        assert_eq!(filtered, part, "relative order unchanged");
    }

    #[test]
    fn empty_and_single_lists() {
        assert!(order(&[], SortMode::Newest, &favs(&[]), 1).is_empty());
        let it = items(&[("only.jpg", 1)]);
        assert_eq!(order(&it, SortMode::Shuffle, &favs(&["only.jpg"]), 0), vec![0]);
    }

    #[test]
    fn parsing_and_cycling() {
        assert_eq!(SortMode::parse(" Newest "), Some(SortMode::Newest));
        assert_eq!(SortMode::parse("random"), None);
        let mut m = SortMode::Name;
        let seen: Vec<_> = (0..4).map(|_| { let c = m; m = m.next(); c }).collect();
        assert_eq!(seen, [SortMode::Name, SortMode::Newest, SortMode::Shuffle, SortMode::Name]);
        assert_eq!(SortMode::Shuffle.label(), "shuffle");
    }

    #[test]
    fn seeds_are_nonzero() {
        assert_ne!(new_seed(), 0);
    }
}
