//! Fuzzy matching for the search pill. Pure: no Wayland, no allocation worth
//! mentioning, instant per keystroke for thousands of names.
//!
//! A term matches when its characters appear in the haystack in order
//! (case-insensitively). Among all the ways to line them up, the best-scoring
//! alignment wins (a small DP in the style of fzf): consecutive characters,
//! word boundaries and a prefix of the name score up; gaps and a late first
//! match score down. A query is split on whitespace and *every* term has to
//! match (their scores add).

const MATCH: i32 = 16;
const BOUNDARY: i32 = 12;
const CONSECUTIVE: i32 = 10;
const PREFIX: i32 = 20;
const GAP: i32 = 2;
const LATE_MAX: i32 = 10;
/// A match in the directory part of a path counts for this fraction less.
const PATH_DIVISOR: i32 = 2;

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn is_separator(c: char) -> bool {
    matches!(c, '_' | '-' | '.' | ' ' | '/')
}

/// Bonus for matching the character at `j`: start of the string, after a
/// separator, or a camelCase hump.
fn boundary_bonus(h: &[char], j: usize) -> i32 {
    if j == 0 {
        return BOUNDARY;
    }
    let (prev, cur) = (h[j - 1], h[j]);
    if is_separator(prev) || (prev.is_lowercase() && cur.is_uppercase()) {
        BOUNDARY
    } else {
        0
    }
}

/// Score one term against `haystack`, or `None` if it isn't a subsequence.
/// An empty term matches everything with score 0.
pub fn fuzzy_score(query: &str, haystack: &str) -> Option<i32> {
    let q: Vec<char> = query.chars().map(lower).collect();
    if q.is_empty() {
        return Some(0);
    }
    let h: Vec<char> = haystack.chars().collect();
    let hl: Vec<char> = h.iter().map(|&c| lower(c)).collect();
    if q.len() > h.len() {
        return None;
    }
    const NONE: i32 = i32::MIN / 2;
    // `prev[j]`: best score with the previous query char placed at `j`.
    let mut prev = vec![NONE; h.len()];
    for (i, &qc) in q.iter().enumerate() {
        let mut cur = vec![NONE; h.len()];
        // Best of `prev[j'] + GAP * j'` over j' < j - 1, so that placing at j
        // after j' costs `GAP * (j - j' - 1)` -- tracked incrementally.
        let mut best_gap = NONE;
        for j in 0..h.len() {
            if i > 0 && j >= 2 && prev[j - 2] > NONE {
                best_gap = best_gap.max(prev[j - 2] + GAP * (j as i32 - 2));
            }
            if hl[j] != qc {
                continue;
            }
            let here = MATCH + boundary_bonus(&h, j);
            cur[j] = if i == 0 {
                let late = (j as i32).min(LATE_MAX);
                here - late + if j == 0 { PREFIX } else { 0 }
            } else {
                let mut best = NONE;
                if j >= 1 && prev[j - 1] > NONE {
                    best = prev[j - 1] + CONSECUTIVE;
                }
                if best_gap > NONE {
                    best = best.max(best_gap - GAP * (j as i32 - 1));
                }
                if best == NONE {
                    continue;
                }
                best + here
            };
        }
        prev = cur;
    }
    prev.into_iter().filter(|&s| s > NONE).max()
}

/// Score a whole query against a relative path: terms are AND-ed and their
/// scores add. Each term is matched against the file name first and the full
/// path second (counting for less), whichever is better.
pub fn score_path(query: &str, path: &str) -> Option<i32> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let mut total = 0;
    let mut any = false;
    for term in query.split_whitespace() {
        any = true;
        let by_name = fuzzy_score(term, name);
        let by_path = if name.len() == path.len() { None } else { fuzzy_score(term, path).map(|s| s / PATH_DIVISOR) };
        total += by_name.into_iter().chain(by_path).max()?;
    }
    let _ = any;
    Some(total)
}

/// Indices of `paths` that match `query`, best first. Ties keep the incoming
/// order, which is the caller's sort order (so favourites and the sort mode
/// decide ties). An empty query returns every index in order.
pub fn rank<'a>(query: &str, paths: impl Iterator<Item = &'a str>) -> Vec<usize> {
    if query.split_whitespace().next().is_none() {
        return paths.enumerate().map(|(i, _)| i).collect();
    }
    let mut scored: Vec<(i32, usize)> = paths.enumerate().filter_map(|(i, p)| score_path(query, p).map(|s| (s, i))).collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, i)| i).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subsequence_matches_and_a_non_subsequence_does_not() {
        assert!(fuzzy_score("wlpr", "wallpaper.jpg").is_some());
        assert!(fuzzy_score("wlpr", "forest.jpg").is_none());
        assert!(fuzzy_score("zz", "abc").is_none());
        assert!(fuzzy_score("abcd", "abc").is_none(), "longer than the haystack");
    }

    #[test]
    fn matching_ignores_case() {
        assert_eq!(fuzzy_score("FOREST", "forest.jpg"), fuzzy_score("forest", "FOREST.jpg"));
    }

    #[test]
    fn exact_beats_prefix_beats_boundary_beats_scattered() {
        let exact = fuzzy_score("sun", "sun").unwrap();
        let prefix = fuzzy_score("sun", "sunset").unwrap();
        let boundary = fuzzy_score("sun", "red_sun").unwrap();
        let inside = fuzzy_score("sun", "bsunb").unwrap();
        let scattered = fuzzy_score("sun", "bsxuxnb").unwrap();
        assert!(exact >= prefix, "{exact} {prefix}");
        assert!(prefix > boundary, "{prefix} {boundary}");
        assert!(boundary > inside, "{boundary} {inside}");
        assert!(inside > scattered, "{inside} {scattered}");
    }

    #[test]
    fn a_run_beats_the_same_letters_with_a_gap() {
        let run = fuzzy_score("ab", "xxabxx").unwrap();
        let gap = fuzzy_score("ab", "xaxxbx").unwrap();
        assert!(run > gap, "{run} {gap}");
    }

    #[test]
    fn the_best_alignment_is_found_even_when_the_first_letter_repeats() {
        // The first 'a' is a poor start; the DP must find the later run at a
        // word boundary instead of committing to the early one.
        let s = fuzzy_score("ab", "xaxxx_ab").unwrap();
        let only_early = fuzzy_score("ab", "xaxxxxxb").unwrap();
        assert!(s > only_early, "{s} {only_early}");
    }

    #[test]
    fn camel_case_humps_count_as_boundaries() {
        let hump = fuzzy_score("fb", "fooBar").unwrap();
        let flat = fuzzy_score("fb", "foobar").unwrap();
        assert!(hump > flat);
    }

    #[test]
    fn terms_are_anded_and_scores_add() {
        assert!(score_path("sun set", "sunset_beach.jpg").is_some());
        assert!(score_path("sun xyz", "sunset_beach.jpg").is_none());
        let one = score_path("sun", "sunset_beach.jpg").unwrap();
        let two = score_path("sun beach", "sunset_beach.jpg").unwrap();
        assert!(two > one);
        assert_eq!(score_path("  ", "anything"), Some(0));
    }

    #[test]
    fn the_file_name_counts_more_than_the_directory() {
        let in_name = score_path("nature", "misc/nature.jpg").unwrap();
        let in_dir = score_path("nature", "nature/misc.jpg").unwrap();
        assert!(in_name > in_dir, "{in_name} {in_dir}");
        assert!(score_path("nature", "nature/misc.jpg").is_some(), "the path still matches");
    }

    #[test]
    fn unicode_and_empty_strings_are_safe() {
        assert!(fuzzy_score("é", "Été.jpg").is_some());
        assert!(fuzzy_score("日本", "日本の風景.png").is_some());
        assert_eq!(fuzzy_score("", ""), Some(0));
        assert_eq!(fuzzy_score("a", ""), None);
        assert_eq!(score_path("x", ""), None);
    }

    #[test]
    fn rank_orders_by_score_and_keeps_ties_in_input_order() {
        let names = ["b_wall.jpg", "wall.jpg", "wall2.jpg", "other.jpg", "wall1.jpg"];
        let r = rank("wall", names.iter().copied());
        assert!(!r.contains(&3));
        assert_eq!(r[0], 1, "the exact stem first");
        // wall1 and wall2 score the same: input order decides.
        let p1 = r.iter().position(|&i| i == 2).unwrap();
        let p2 = r.iter().position(|&i| i == 4).unwrap();
        assert!(p1 < p2);
        assert_eq!(rank("", names.iter().copied()), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn a_few_thousand_names_rank_instantly() {
        let names: Vec<String> = (0..5000).map(|i| format!("collection{}/wallpaper_{i}_landscape.jpg", i % 17)).collect();
        let t = std::time::Instant::now();
        let r = rank("wlpr land", names.iter().map(String::as_str));
        assert_eq!(r.len(), 5000);
        assert!(t.elapsed().as_millis() < 500, "took {:?}", t.elapsed());
    }
}
