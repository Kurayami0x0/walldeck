//! The wallpaper backend: shells out to an `awww`-compatible CLI.
//!
//! Nothing here assumes a particular flag set beyond the `img [flags] <path>`
//! shape -- which flags get passed is entirely driven by the config, and any
//! unset option is simply omitted (see `TransitionOpts`).

use crate::config::{Config, TransitionOpts};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Why an apply failed, so the caller can decide how loudly to complain.
#[derive(Debug)]
pub enum ApplyError {
    /// The backend binary itself couldn't be run at all.
    Spawn(String),
    /// The backend ran and reported failure. For a namespaced target this
    /// most commonly means no daemon is running for that namespace.
    Backend { status: String, stderr: String },
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApplyError::Spawn(e) => write!(f, "{e}"),
            ApplyError::Backend { status, stderr } if stderr.is_empty() => {
                write!(f, "exited with {status}")
            }
            ApplyError::Backend { status, stderr } => write!(f, "exited with {status}: {stderr}"),
        }
    }
}

/// Apply `image` to one target. `namespace` of `None` is the backend's
/// default (unnamed) namespace.
pub fn apply(
    cfg: &Config,
    namespace: Option<&str>,
    opts: &TransitionOpts,
    image: &Path,
) -> Result<(), ApplyError> {
    let mut cmd = Command::new(&cfg.command);
    cmd.arg("img");
    cmd.args(opts.to_args());
    if let Some(ns) = namespace {
        cmd.args(["--namespace", ns]);
    }
    cmd.arg(image);

    // Captured rather than inherited so a backend error can be folded into
    // our own message instead of being dumped raw between our warnings.
    let out = cmd
        .output()
        .map_err(|e| ApplyError::Spawn(format!("failed to run '{}': {e}", cfg.command)))?;

    if out.status.success() {
        return Ok(());
    }
    Err(ApplyError::Backend {
        status: out.status.to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
    })
}

/// Look up an executable on `$PATH`. Used for the startup dependency check,
/// in place of shelling out to `which` for something this simple.
/// Quote `s` for `sh`: wrapped in single quotes, with embedded single quotes
/// written as `'\''`. Always safe to paste into a command line.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The hook command with every `{path}` replaced by the quoted path.
pub fn expand_hook(template: &str, path: &Path) -> String {
    template.replace("{path}", &shell_quote(&path.to_string_lossy()))
}

/// Start `post_apply_command` for a committed pick, detached: output goes
/// nowhere and nothing is waited for, so walldeck exits promptly. Returns
/// an error only if the shell itself could not be started.
pub fn run_hook(cfg: &Config, name: &str, path: &Path) -> Result<(), String> {
    let template = cfg.post_apply_command.trim();
    if template.is_empty() {
        return Ok(());
    }
    Command::new("sh")
        .arg("-c")
        .arg(expand_hook(template, path))
        .env("WALLDECK_PATH", path)
        .env("WALLDECK_NAME", name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not start post_apply_command: {e}"))
}

pub fn is_on_path(program: &str) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    let Ok(path) = std::env::var("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join(program).is_file())
}

/// How long to wait for `query` before giving up. A healthy daemon answers in
/// a few milliseconds; this only matters for a wedged one, which must not
/// stop the picker from opening.
const QUERY_TIMEOUT: Duration = Duration::from_millis(1000);

/// What the backend is showing, one entry per output that has an *image* on
/// it (colour fills carry no path and are skipped), in the order the
/// backend lists them. Empty when the backend can't be asked or answers
/// with something unexpected -- callers treat that as "don't know".
///
/// This is `<command> query [--namespace <ns>]`, whose text output is
/// `NAMESPACE: OUTPUT: WxH, scale: N, currently displaying: image: PATH`.
pub fn query_current(cfg: &Config, namespace: Option<&str>) -> Vec<String> {
    let mut cmd = Command::new(&cfg.command);
    cmd.arg("query");
    if let Some(ns) = namespace {
        cmd.args(["--namespace", ns]);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return Vec::new();
    };

    // Read on a thread so a daemon that never answers can't hang us; the
    // deadline below kills the child, which closes the pipe and ends it.
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut text = String::new();
        if let Some(mut out) = stdout {
            let _ = out.read_to_string(&mut text);
        }
        text
    });
    let deadline = Instant::now() + QUERY_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return Vec::new(),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Vec::new();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    reader.join().map(|text| parse_query(&text)).unwrap_or_default()
}

/// Pull the displayed image out of each `currently displaying: image: ...`
/// line. Anything else (colour fills, blank lines, a future format) is
/// ignored rather than guessed at.
pub fn parse_query(text: &str) -> Vec<String> {
    const MARKER: &str = "currently displaying:";
    text.lines()
        .filter_map(|line| {
            let after = line.split_once(MARKER)?.1.trim();
            let image = after.strip_prefix("image:")?.trim();
            (!image.is_empty()).then(|| image.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_documented_text_format() {
        let out = "awww: DP-1: 1920x1080, scale: 1, currently displaying: image: /home/k/Pictures/a.png\n\
                   awww: HDMI-A-1: 2560x1440, scale: 1, currently displaying: image: /home/k/Pictures/b.jpg\n";
        assert_eq!(parse_query(out), ["/home/k/Pictures/a.png", "/home/k/Pictures/b.jpg"]);
    }

    #[test]
    fn handles_an_empty_namespace_and_paths_with_spaces() {
        let out = ": eDP-1: 1920x1200, scale: 2, currently displaying: image: /home/k/My Walls/sun set.png\n";
        assert_eq!(parse_query(out), ["/home/k/My Walls/sun set.png"]);
    }

    #[test]
    fn colour_fills_and_noise_are_skipped() {
        let out = "\n\
                   : DP-1: 1920x1080, scale: 1, currently displaying: color: 1e1e2e\n\
                   garbage\n\
                   : DP-2: 1920x1080, scale: 1, currently displaying: image: wall.png\n\
                   : DP-3: 1920x1080, scale: 1, currently displaying: image:\n";
        assert_eq!(parse_query(out), ["wall.png"], "bare names are kept for the caller to match");
        assert!(parse_query("").is_empty());
    }

    fn cfg_with(command: &str) -> Config {
        Config { command: command.to_string(), ..Config::default() }
    }

    #[test]
    fn a_missing_backend_means_no_answer_not_a_crash() {
        assert!(query_current(&cfg_with("/nonexistent/walldeck-test-backend"), None).is_empty());
    }

    #[test]
    fn a_backend_that_fails_means_no_answer() {
        // `false` exits 1 whatever it's asked.
        assert!(query_current(&cfg_with("false"), Some("ns")).is_empty());
    }

    #[test]
    fn a_backend_that_hangs_is_given_up_on() {
        let dir = std::env::temp_dir().join(format!("walldeck-query-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("hang.sh");
        std::fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = Instant::now();
        assert!(query_current(&cfg_with(script.to_str().unwrap()), None).is_empty());
        assert!(started.elapsed() < Duration::from_secs(5), "returned after the timeout, not after the sleep");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_working_backend_is_read_and_the_namespace_flag_is_passed() {
        let dir = std::env::temp_dir().join(format!("walldeck-query-ok-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake-awww.sh");
        // Echo the arguments back inside a plausible query line.
        std::fs::write(&script, "#!/bin/sh\necho \": DP-1: 1x1, scale: 1, currently displaying: image: /w/$*.png\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = cfg_with(script.to_str().unwrap());
        assert_eq!(query_current(&cfg, None), ["/w/query.png"]);
        assert_eq!(query_current(&cfg, Some("main")), ["/w/query --namespace main.png"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn shell_quote_is_safe_for_awkward_text() {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote("$HOME `id` $(id) \\ ; &"), "'$HOME `id` $(id) \\ ; &'");
        assert_eq!(shell_quote("two\nlines"), "'two\nlines'");
    }

    #[test]
    fn quoted_paths_survive_a_real_shell_round_trip() {
        for raw in ["/tmp/a b.jpg", "/tmp/it's.jpg", "/tmp/$x`y`.jpg", "/tmp/new\nline.jpg"] {
            let out = Command::new("sh").arg("-c").arg(format!("printf %s {}", shell_quote(raw))).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), raw);
        }
    }

    #[test]
    fn the_hook_template_gets_the_quoted_path() {
        let cmd = expand_hook("matugen image {path} --x {path}", Path::new("/w/a b.jpg"));
        assert_eq!(cmd, "matugen image '/w/a b.jpg' --x '/w/a b.jpg'");
    }

    #[test]
    fn the_hook_runs_with_its_environment_and_an_empty_one_is_a_no_op() {
        let dir = std::env::temp_dir().join(format!("walldeck-hook-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("out.txt");
        let mut cfg = Config::default();
        assert!(run_hook(&cfg, "n.jpg", Path::new("/x/n.jpg")).is_ok(), "empty hook is fine");
        cfg.post_apply_command = format!("printf '%s|%s|%s' {{path}} \"$WALLDECK_NAME\" \"$WALLDECK_PATH\" > {}", shell_quote(&out.to_string_lossy()));
        run_hook(&cfg, "n 1.jpg", Path::new("/x/n 1.jpg")).unwrap();
        for _ in 0..100 {
            if out.exists() && std::fs::metadata(&out).map(|m| m.len() > 0).unwrap_or(false) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "/x/n 1.jpg|n 1.jpg|/x/n 1.jpg");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
