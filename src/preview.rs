//! Momentary live preview: apply the highlighted wallpaper to the main
//! target right away, and put the original back on a second press, Escape, or
//! when the picker is cancelled.
//!
//! Three small, separately tested pieces: the shortcut (`Chord`), the pure
//! decision logic (`PreviewState`), and the worker thread that talks to the
//! backend so the picker never waits on `awww img` (`Worker`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

// ------------------------------------------------------------------ shortcut

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChordKey {
    /// A letter or digit, lower case.
    Char(char),
    /// `f1`..`f12`.
    Fn(u8),
}

/// A keyboard shortcut such as `ctrl+p` or `alt+shift+f5`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: ChordKey,
}

impl Chord {
    /// `none` (or `off`, `disabled`, empty) gives `Ok(None)`. Otherwise
    /// modifiers and one key joined by `+`, in any order and case. A letter or
    /// digit needs `ctrl` or `alt`: bare typing belongs to the search box.
    pub fn parse(text: &str) -> Result<Option<Chord>, String> {
        let t = text.trim().to_ascii_lowercase();
        if matches!(t.as_str(), "" | "none" | "off" | "disabled" | "false") {
            return Ok(None);
        }
        let (mut ctrl, mut alt, mut shift) = (false, false, false);
        let mut key = None;
        for part in t.split('+').map(str::trim) {
            match part {
                "ctrl" | "control" => ctrl = true,
                "alt" => alt = true,
                "shift" => shift = true,
                p if key.is_none() => {
                    key = Some(match p.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                        Some(n) if (1..=12).contains(&n) => ChordKey::Fn(n),
                        _ => {
                            let mut cs = p.chars();
                            match (cs.next(), cs.next()) {
                                (Some(c), None) if c.is_ascii_alphanumeric() => ChordKey::Char(c),
                                _ => return Err(format!("'{p}' is not a key (a letter, a digit or f1-f12)")),
                            }
                        }
                    })
                }
                _ => return Err(format!("'{text}' has more than one key")),
            }
        }
        let key = key.ok_or_else(|| format!("'{text}' has no key"))?;
        if matches!(key, ChordKey::Char(_)) && !(ctrl || alt) {
            return Err(format!("'{text}' needs ctrl or alt: a bare letter would be typed into the search"));
        }
        Ok(Some(Chord { ctrl, alt, shift, key }))
    }

    /// Does a key press match? `key_char` is the keysym's character (if it
    /// has one) and `raw` its raw keysym value; modifiers must match exactly.
    pub fn matches(&self, key_char: Option<char>, raw: u32, ctrl: bool, alt: bool, shift: bool) -> bool {
        if (self.ctrl, self.alt, self.shift) != (ctrl, alt, shift) {
            return false;
        }
        match self.key {
            ChordKey::Char(c) => key_char.map(|k| k.to_ascii_lowercase()) == Some(c),
            ChordKey::Fn(n) => raw == 0xffbe + (n as u32 - 1), // XK_F1 = 0xffbe
        }
    }
}

// -------------------------------------------------------------- state machine

/// What the picker should do after the preview shortcut was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    /// Apply this entry to the main target (as a preview).
    Apply(usize),
    /// Put the original wallpaper back.
    Revert,
    /// Nothing.
    Ignore,
}

/// Which entry (if any) is currently being previewed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PreviewState {
    active: Option<usize>,
}

impl PreviewState {
    pub fn new() -> PreviewState {
        PreviewState::default()
    }

    pub fn active(&self) -> Option<usize> {
        self.active
    }

    /// The shortcut. `highlighted` is the entry under the selection (none for
    /// an empty list); `repeat` marks an auto-repeat of a held key, which
    /// never does anything.
    pub fn press(&mut self, highlighted: Option<usize>, repeat: bool) -> Press {
        let Some(h) = highlighted else { return Press::Ignore };
        if repeat {
            return Press::Ignore;
        }
        if self.active == Some(h) {
            self.active = None;
            Press::Revert
        } else {
            self.active = Some(h);
            Press::Apply(h)
        }
    }

    /// Escape (or a cancelled close): `true` if a preview was live and the
    /// original must be put back. Calling it again is a no-op.
    pub fn cancel(&mut self) -> bool {
        self.active.take().is_some()
    }

    /// Enter on `highlighted`: `true` if that wallpaper is already on the
    /// main target as the preview, so applying it again can be skipped.
    pub fn commit_is_applied(&self, highlighted: usize) -> bool {
        self.active == Some(highlighted)
    }
}

// --------------------------------------------------------------------- worker

struct Slot {
    pending: Option<PathBuf>,
    closed: bool,
    last_ok: bool,
}

/// Runs backend calls on its own thread. Requests are "latest wins, at most
/// one in flight": a request made while one is running replaces any request
/// already waiting, so mashing the shortcut can't queue up a pile of applies.
pub struct Worker {
    shared: Arc<(Mutex<Slot>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    /// `run` applies one image and reports success or an error message.
    pub fn spawn(run: impl Fn(&Path) -> Result<(), String> + Send + 'static) -> Worker {
        let shared = Arc::new((Mutex::new(Slot { pending: None, closed: false, last_ok: true }), Condvar::new()));
        let theirs = Arc::clone(&shared);
        let handle = std::thread::spawn(move || {
            let (lock, cv) = &*theirs;
            loop {
                let path = {
                    let mut slot = lock.lock().unwrap();
                    loop {
                        if let Some(p) = slot.pending.take() {
                            break p;
                        }
                        if slot.closed {
                            return; // nothing left to do
                        }
                        slot = cv.wait(slot).unwrap();
                    }
                };
                let result = run(&path);
                if let Err(e) = &result {
                    eprintln!("walldeck: preview: {e}");
                }
                lock.lock().unwrap().last_ok = result.is_ok();
            }
        });
        Worker { shared, handle: Some(handle) }
    }

    /// Ask for `path` to be applied, replacing any request not yet started.
    pub fn request(&self, path: PathBuf) {
        let (lock, cv) = &*self.shared;
        lock.lock().unwrap().pending = Some(path);
        cv.notify_one();
    }

    /// Wait for the call in flight and the one waiting (if any), then stop.
    /// Returns whether the last call that ran succeeded.
    pub fn finish(mut self) -> bool {
        let (lock, cv) = &*self.shared;
        lock.lock().unwrap().closed = true;
        cv.notify_one();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let ok = lock.lock().unwrap().last_ok;
        ok
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Dropped without `finish`: still don't leave the thread waiting.
        let (lock, cv) = &*self.shared;
        if let Ok(mut s) = lock.lock() {
            s.closed = true;
        }
        cv.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    // ---- chord

    #[test]
    fn chords_parse_in_any_order_and_case() {
        let c = Chord::parse("Ctrl+P").unwrap().unwrap();
        assert_eq!(c, Chord { ctrl: true, alt: false, shift: false, key: ChordKey::Char('p') });
        assert_eq!(Chord::parse("shift + alt+ f5").unwrap(), Some(Chord { ctrl: false, alt: true, shift: true, key: ChordKey::Fn(5) }));
        assert_eq!(Chord::parse("f12").unwrap().unwrap().key, ChordKey::Fn(12), "a function key needs no modifier");
        assert_eq!(Chord::parse("alt+7").unwrap().unwrap().key, ChordKey::Char('7'));
    }

    #[test]
    fn none_disables_and_nonsense_is_an_error() {
        for off in ["none", "NONE", "off", "", "  "] {
            assert_eq!(Chord::parse(off), Ok(None), "{off:?}");
        }
        for bad in ["p", "ctrl", "ctrl+", "ctrl+pp", "ctrl+p+q", "ctrl+f13", "ctrl+f0", "ctrl+é", "shift+p"] {
            assert!(Chord::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn matching_is_exact_on_modifiers_and_case_insensitive_on_the_key() {
        let c = Chord::parse("ctrl+p").unwrap().unwrap();
        assert!(c.matches(Some('p'), 0x70, true, false, false));
        assert!(c.matches(Some('P'), 0x50, true, false, false), "caps lock or shift state of the keysym is ignored");
        assert!(!c.matches(Some('p'), 0x70, true, false, true), "extra shift");
        assert!(!c.matches(Some('p'), 0x70, false, false, false), "no ctrl");
        assert!(!c.matches(Some('p'), 0x70, true, true, false), "extra alt");
        assert!(!c.matches(Some('o'), 0x6f, true, false, false));
        let f = Chord::parse("f5").unwrap().unwrap();
        assert!(f.matches(None, 0xffbe + 4, false, false, false));
        assert!(!f.matches(None, 0xffbe + 5, false, false, false));
    }

    // ---- state machine

    #[test]
    fn first_press_applies_the_highlighted_entry() {
        let mut s = PreviewState::new();
        assert_eq!(s.press(Some(3), false), Press::Apply(3));
        assert_eq!(s.active(), Some(3));
    }

    #[test]
    fn pressing_again_on_the_previewed_entry_reverts() {
        let mut s = PreviewState::new();
        s.press(Some(3), false);
        assert_eq!(s.press(Some(3), false), Press::Revert);
        assert_eq!(s.active(), None);
        assert_eq!(s.press(Some(3), false), Press::Apply(3), "and a third press previews again");
    }

    #[test]
    fn pressing_on_a_different_entry_switches_the_preview() {
        let mut s = PreviewState::new();
        s.press(Some(3), false);
        assert_eq!(s.press(Some(5), false), Press::Apply(5));
        assert_eq!(s.active(), Some(5));
        assert_eq!(s.press(Some(3), false), Press::Apply(3), "back to the first is a switch, not a revert");
    }

    #[test]
    fn moving_the_highlight_does_not_change_the_preview() {
        let mut s = PreviewState::new();
        s.press(Some(3), false);
        // The picker simply never calls the state machine when the highlight moves.
        assert_eq!(s.active(), Some(3));
        assert!(s.commit_is_applied(3));
        assert!(!s.commit_is_applied(4));
    }

    #[test]
    fn key_repeat_and_an_empty_list_are_ignored() {
        let mut s = PreviewState::new();
        assert_eq!(s.press(Some(1), true), Press::Ignore);
        assert_eq!(s.active(), None, "a repeat never starts a preview");
        s.press(Some(1), false);
        assert_eq!(s.press(Some(1), true), Press::Ignore);
        assert_eq!(s.active(), Some(1), "nor ends one");
        assert_eq!(s.press(None, false), Press::Ignore);
    }

    #[test]
    fn cancel_reverts_once() {
        let mut s = PreviewState::new();
        assert!(!s.cancel(), "nothing to revert");
        s.press(Some(2), false);
        assert!(s.cancel());
        assert!(!s.cancel(), "already reverted");
        assert_eq!(s.active(), None);
        assert!(!s.commit_is_applied(2));
    }

    // ---- worker

    #[test]
    fn requests_run_and_finish_waits_for_them() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = Arc::clone(&seen);
        let w = Worker::spawn(move |p| {
            std::thread::sleep(Duration::from_millis(20));
            s2.lock().unwrap().push(p.to_path_buf());
            Ok(())
        });
        w.request(PathBuf::from("/a"));
        assert!(w.finish());
        assert_eq!(*seen.lock().unwrap(), vec![PathBuf::from("/a")]);
    }

    #[test]
    fn latest_request_wins_while_one_is_in_flight() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = Arc::clone(&seen);
        let w = Worker::spawn(move |p| {
            std::thread::sleep(Duration::from_millis(80));
            s2.lock().unwrap().push(p.to_string_lossy().to_string());
            Ok(())
        });
        w.request(PathBuf::from("/1"));
        std::thread::sleep(Duration::from_millis(20)); // /1 is now running
        for p in ["/2", "/3", "/4", "/5"] {
            w.request(PathBuf::from(p));
        }
        w.finish();
        assert_eq!(*seen.lock().unwrap(), vec!["/1", "/5"], "the in-flight one completes, only the last waiting one follows");
    }

    #[test]
    fn at_most_one_call_is_ever_in_flight() {
        let (cur, peak) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (c2, p2) = (Arc::clone(&cur), Arc::clone(&peak));
        let w = Worker::spawn(move |_| {
            let now = c2.fetch_add(1, Ordering::SeqCst) + 1;
            p2.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(5));
            c2.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        });
        for i in 0..50 {
            w.request(PathBuf::from(format!("/{i}")));
            std::thread::sleep(Duration::from_millis(1));
        }
        w.finish();
        assert_eq!(peak.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn finish_with_nothing_requested_returns_at_once_and_reports_ok() {
        let w = Worker::spawn(|_| Err("never called".into()));
        assert!(w.finish());
    }

    #[test]
    fn a_failed_last_call_is_reported() {
        let w = Worker::spawn(|p| if p == Path::new("/bad") { Err("boom".into()) } else { Ok(()) });
        w.request(PathBuf::from("/ok"));
        std::thread::sleep(Duration::from_millis(30));
        w.request(PathBuf::from("/bad"));
        assert!(!w.finish());
    }

    #[test]
    fn a_revert_requested_just_before_finish_still_runs() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = Arc::clone(&seen);
        let w = Worker::spawn(move |p| {
            std::thread::sleep(Duration::from_millis(40));
            s2.lock().unwrap().push(p.to_string_lossy().to_string());
            Ok(())
        });
        w.request(PathBuf::from("/preview"));
        std::thread::sleep(Duration::from_millis(10));
        w.request(PathBuf::from("/original"));
        w.finish();
        assert_eq!(seen.lock().unwrap().last().map(String::as_str), Some("/original"), "the original is what is left showing");
    }
}
