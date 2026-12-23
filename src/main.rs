mod anim;
mod effects;
mod config;
mod feedback;
mod favorites;
mod font;
mod fuzzy;
mod images;
mod input;
mod layout;
mod picker;
mod preview;
mod shape;
mod sorting;
mod text;
mod view3d;
mod theme;
mod thumbnails;
mod wallpaper;

use config::Config;
use feedback::{notify, play_sound};
use std::path::PathBuf;
use std::process::exit;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
walldeck — a Wayland layer-shell wallpaper picker

USAGE:
    walldeck [OPTIONS]

OPTIONS:
    -h, --help         Print this help and exit
    -V, --version      Print version and exit
        --config-path  Print the config file path being used and exit

ENVIRONMENT:
    WALLDECK_CONFIG    Override the config file path
";

fn main() {
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                exit(0);
            }
            "-V" | "--version" => {
                println!("walldeck {VERSION}");
                exit(0);
            }
            "--config-path" => {
                match Config::path() {
                    Some(p) => println!("{}", p.display()),
                    None => println!("(could not determine a config path)"),
                }
                exit(0);
            }
            other => {
                eprintln!("walldeck: unrecognized argument '{other}'\n");
                print!("{USAGE}");
                exit(2);
            }
        }
    }

    let cfg = Config::load();

    if !wallpaper::is_on_path(&cfg.command) {
        eprintln!(
            "walldeck: backend '{}' not found on PATH (set `command` in the config \
             to point at your wallpaper daemon's CLI)",
            cfg.command
        );
        exit(1);
    }

    if !cfg.wallpaper_dir.is_dir() {
        eprintln!(
            "walldeck: wallpaper directory '{}' does not exist (set `wallpaper_dir` in the config)",
            cfg.wallpaper_dir.display()
        );
        exit(1);
    }

    let all_images = images::list_images(&cfg).unwrap_or_else(|e| {
        eprintln!(
            "walldeck: could not read '{}': {e}",
            cfg.wallpaper_dir.display()
        );
        exit(1);
    });
    if all_images.is_empty() {
        eprintln!(
            "walldeck: no images in {} (supported: {})",
            cfg.wallpaper_dir.display(),
            config::IMAGE_EXTS.join(", ")
        );
        exit(1);
    }

    let originals = all_images;

    if let Err(e) = thumbnails::ensure_thumbnails(&cfg, &originals) {
        eprintln!("walldeck: could not build the thumbnail cache: {e}");
        exit(1);
    }
    if cfg.secondary.enabled {
        effects::prune_stale(&cfg, &originals);
    }

    // Ask the backend what's showing now, so the picker can open on it. Any
    // failure here just means "don't know" and the picker opens at the top.
    let displayed = if cfg.preselect_current || cfg.preview_shortcut.is_some() {
        wallpaper::query_current(&cfg, cfg.namespace.as_deref())
    } else {
        Vec::new()
    };
    let current = if cfg.preselect_current { images::find_current(&cfg, &originals, &displayed).cloned() } else { None };

    // Live preview needs the original to put back: exactly one wallpaper
    // showing. Anything else (backend down, a colour fill, different images
    // per output) disables the shortcut for this run, and says so.
    let original = match (cfg.preview_shortcut, preview_original(&displayed)) {
        (Some(_), Ok(path)) => Some(path),
        (Some(_), Err(why)) => {
            let msg = format!("Live preview is off for this run: {why}");
            eprintln!("walldeck: {msg}");
            notify(&cfg, "walldeck: preview unavailable", &msg);
            None
        }
        (None, _) => None,
    };

    // Cancelling (Escape / close) exits quietly without touching anything.
    let Some(picked) = picker::pick(&cfg, &originals, current.as_deref(), original.as_deref()) else {
        exit(0);
    };

    apply_selection(&cfg, &picked.name, picked.main_applied);
}

/// The one wallpaper currently showing, as the backend reported it, or why
/// that can't be determined.
fn preview_original(displayed: &[String]) -> Result<PathBuf, String> {
    let mut distinct: Vec<&String> = Vec::new();
    for d in displayed {
        if !distinct.contains(&d) {
            distinct.push(d);
        }
    }
    match distinct.as_slice() {
        [] => Err("couldn't tell which wallpaper is showing (is the daemon running, or is it a colour fill?)".to_string()),
        [one] => Ok(PathBuf::from(one)),
        _ => Err("your outputs show different wallpapers, so there's no single one to put back".to_string()),
    }
}

/// Apply the picked wallpaper to the primary target, then to the optional
/// secondary one. The primary is fatal on failure; a secondary failure
/// (typically: no daemon for its namespace) is only a notification, so
/// running a single daemon is a supported setup rather than an error on
/// every pick. Set `secondary_enabled = false` to silence it.
fn apply_selection(cfg: &Config, selected: &str, main_applied: bool) {
    let primary_path = images::full_path(cfg, selected);
    // `main_applied`: already showing as the live preview, so the primary is
    // not applied a second time; the secondary target and the hook still run.
    if !main_applied {
        if let Err(e) = wallpaper::apply(cfg, cfg.namespace.as_deref(), &cfg.opts, &primary_path) {
            let msg = format!("Could not apply {selected}: {e}");
            eprintln!("walldeck: {msg}");
            notify(cfg, "walldeck: wallpaper failed", &msg);
            exit(1);
        }
    }

    let mut applied = vec![selected.to_string()];

    if cfg.secondary.enabled {
        match apply_secondary(cfg, selected) {
            Ok(Some(name)) => applied.push(name),
            Ok(None) => {}
            Err(msg) => {
                eprintln!("walldeck: {msg}");
                notify(cfg, "walldeck: secondary target skipped", &msg);
            }
        }
    }

    if let Err(msg) = wallpaper::run_hook(cfg, selected, &primary_path) {
        eprintln!("walldeck: {msg}");
        notify(cfg, "walldeck: hook failed", &msg);
    }

    notify(cfg, "Wallpaper changed", &applied.join("\n"));
    play_sound(cfg);
}

/// `Ok(Some(name))` applied, `Ok(None)` nothing to do, `Err(msg)` failed.
/// The secondary target gets the picked wallpaper run through the
/// `secondary_effects` chain, or the wallpaper itself if the chain is empty.
fn apply_secondary(cfg: &Config, selected: &str) -> Result<Option<String>, String> {
    let primary_path = images::full_path(cfg, selected);
    let (name, path) = if cfg.secondary.effects.is_empty() {
        (selected.to_string(), primary_path)
    } else {
        match effects::get_or_generate(cfg, &primary_path, selected) {
            Ok(p) => (format!("{selected} ({})", effects::chain_canonical(&cfg.secondary.effects)), p),
            Err(e) => {
                eprintln!("walldeck: could not apply the effects to {selected}: {e}, leaving that target unchanged");
                return Ok(None);
            }
        }
    };

    let ns = cfg.secondary.namespace.as_deref();
    match wallpaper::apply(cfg, ns, &cfg.secondary.opts, &path) {
        Ok(()) => Ok(Some(name)),
        Err(e) => {
            let where_ = match ns {
                Some(ns) => format!("namespace '{ns}'"),
                None => "the default namespace".to_string(),
            };
            Err(format!(
                "could not apply {name} to {where_}: {e} \
                 (is a daemon running for it? set `secondary_enabled = false` if you only run one)"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A throwaway directory holding a fake backend that appends its
    /// arguments, one call per line, to `log`.
    struct Rig {
        dir: PathBuf,
        cfg: Config,
    }

    impl Rig {
        fn new() -> Rig {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!("walldeck-rig-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("walls/nature")).unwrap();
            let script = dir.join("fake-awww");
            fs::write(&script, format!("#!/bin/sh\necho \"$@\" >> '{}'\n", dir.join("log").display())).unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
            let mut cfg = Config::default();
            cfg.command = script.to_string_lossy().to_string();
            cfg.wallpaper_dir = dir.join("walls");
            cfg.cache_dir = dir.join("cache");
            cfg.notifications = false;
            cfg.sound_file = None;
            cfg.secondary.namespace = Some("overview".into());
            cfg.secondary.effects = vec![effects::Effect::Dim(0.5)];
            image::RgbaImage::from_pixel(8, 8, image::Rgba([200, 100, 50, 255])).save(dir.join("walls/nature/a.png")).unwrap();
            Rig { dir, cfg }
        }
        fn calls(&self) -> Vec<String> {
            fs::read_to_string(self.dir.join("log")).unwrap_or_default().lines().map(str::to_string).collect()
        }
        fn original(&self) -> String {
            self.dir.join("walls/nature/a.png").to_string_lossy().to_string()
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_normal_pick_applies_the_original_to_main_and_the_effects_copy_to_the_secondary() {
        let rig = Rig::new();
        apply_selection(&rig.cfg, "nature/a.png", false);
        let calls = rig.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[0].starts_with("img ") && !calls[0].contains("--namespace") && calls[0].ends_with(&rig.original()), "{}", calls[0]);
        assert!(calls[1].contains("--namespace overview"), "{}", calls[1]);
        let generated = calls[1].rsplit(' ').next().unwrap();
        assert!(generated.contains("/effects/") && generated.ends_with("nature%2Fa.png.png"), "{generated}");
        assert_eq!(image::open(generated).unwrap().to_rgba8().get_pixel(0, 0).0, [100, 50, 25, 255], "the chain was applied");
    }

    #[test]
    fn an_empty_chain_sends_the_same_wallpaper_to_the_secondary() {
        let mut rig = Rig::new();
        rig.cfg.secondary.effects.clear();
        apply_selection(&rig.cfg, "nature/a.png", false);
        let calls = rig.calls();
        assert!(calls[1].contains("--namespace overview") && calls[1].ends_with(&rig.original()), "{calls:?}");
        assert!(!rig.dir.join("cache/effects").exists());
    }

    #[test]
    fn enter_on_the_previewed_wallpaper_skips_main_but_still_does_the_secondary_and_the_hook() {
        let mut rig = Rig::new();
        let marker = rig.dir.join("hook-ran");
        rig.cfg.post_apply_command = format!("touch {}", wallpaper::shell_quote(&marker.to_string_lossy()));
        apply_selection(&rig.cfg, "nature/a.png", true);
        let calls = rig.calls();
        assert_eq!(calls.len(), 1, "no second primary apply: {calls:?}");
        assert!(calls[0].contains("--namespace overview"));
        for _ in 0..100 {
            if marker.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(marker.exists(), "the hook still runs");
    }

    #[test]
    fn a_missing_secondary_daemon_is_only_a_notification() {
        let mut rig = Rig::new();
        // A backend that fails for the secondary namespace only.
        let script = rig.dir.join("picky-awww");
        fs::write(&script, "#!/bin/sh\ncase \"$*\" in *overview*) echo no daemon >&2; exit 1;; esac\nexit 0\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        rig.cfg.command = script.to_string_lossy().to_string();
        let r = apply_secondary(&rig.cfg, "nature/a.png");
        assert!(r.is_err() && r.unwrap_err().contains("secondary_enabled"));
    }

    #[test]
    fn previews_use_the_preview_transition_only_on_the_main_namespace_and_the_revert_restores_the_original() {
        let mut rig = Rig::new();
        rig.cfg.preview_opts.transition_type = Some("fade".into());
        rig.cfg.preview_opts.duration = Some("0.3".into());
        let cfg = rig.cfg.clone();
        let worker = preview::Worker::spawn(move |p| wallpaper::apply(&cfg, cfg.namespace.as_deref(), &cfg.preview_opts, p).map_err(|e| e.to_string()));
        let previewed = rig.dir.join("walls/nature/a.png");
        let original = PathBuf::from("/somewhere/original.png");
        worker.request(previewed.clone());
        std::thread::sleep(std::time::Duration::from_millis(150));
        worker.request(original.clone());
        assert!(worker.finish());
        let calls = rig.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        for c in &calls {
            assert!(c.contains("--transition-type fade") && c.contains("--transition-duration 0.3"), "preview flags: {c}");
            assert!(!c.contains("overview"), "the secondary is never touched by a preview: {c}");
        }
        assert!(calls[0].ends_with(&previewed.to_string_lossy().to_string()));
        assert!(calls[1].ends_with("/somewhere/original.png"), "the revert restores the original path");
    }

    #[test]
    fn the_original_to_restore_must_be_one_wallpaper() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(preview_original(&s(&["/w/a.png"])), Ok(PathBuf::from("/w/a.png")));
        assert_eq!(preview_original(&s(&["/w/a.png", "/w/a.png"])), Ok(PathBuf::from("/w/a.png")), "two outputs, same image");
        assert!(preview_original(&s(&[])).is_err(), "backend down or a colour fill");
        assert!(preview_original(&s(&["/w/a.png", "/w/b.png"])).unwrap_err().contains("different wallpapers"));
    }
}
