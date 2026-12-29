//! Loads the user's login shell environment on macOS/Linux and applies OpenCode Desktop's service
//! environment variables (`packages/desktop/src/main/service/shell-env.ts`,
//! `packages/desktop/src/main/lifecycle/environment.ts:49-60,127-147`).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::OnceLock;
use std::time::Duration;

#[cfg(unix)]
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Looks up `key` in an explicit service env map (case-insensitively on Windows), or the process env.
pub(super) fn lookup_env(env: Option<&BTreeMap<String, String>>, key: &str) -> Option<OsString> {
    let Some(map) = env else {
        return std::env::var_os(key);
    };
    map.get(key)
        .or_else(|| {
            if cfg!(windows) {
                map.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v)
            } else {
                None
            }
        })
        .map(OsString::from)
}

/// Cached login-shell environment on Unix (probed at most once per process, off the UI thread).
#[cfg(unix)]
static SHELL_ENV: OnceLock<Option<BTreeMap<String, String>>> = OnceLock::new();

/// Set by the AppImage runtime for Desktop itself. Tools that inherit them can mistake Desktop's
/// AppImage for their own (`packages/client/src/service-contender.ts:13-14`, `opencode#67594`).
const APPIMAGE_ENV: &[&str] = &["APPIMAGE", "APPDIR", "ARGV0", "OWD"];

/// Collects inherited UTF-8 environment variables without panicking on non-UTF-8 OS bytes.
fn utf8_env_vars() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

fn strip_appimage_env(env: &mut BTreeMap<String, String>) {
    for key in APPIMAGE_ENV {
        env.remove(*key);
    }
}

/// Builds the full environment map for spawning `opencode serve --service`, matching official
/// Desktop's `preferApplicationEnvironment` + `ensureLoopbackNoProxy` + AppImage env stripping
/// (`packages/desktop/src/main/lifecycle/environment.ts:49-60,136-147`,
/// `packages/client/src/service-contender.ts:13-25`, `opencode#67594`).
pub(super) fn service_env(isolated: bool) -> BTreeMap<String, String> {
    let mut env = utf8_env_vars();
    strip_appimage_env(&mut env);
    #[cfg(unix)]
    if let Some(shell_env) = SHELL_ENV.get_or_init(load_unix_shell_env) {
        apply_unix_shell_env(&mut env, shell_env);
    }
    apply_service_overrides(&mut env, isolated);
    env
}

/// Same as [`service_env`], but on Unix only merges the login-shell environment if it has already
/// been probed so quitting the app never blocks on a shell subprocess.
pub(super) fn cached_service_env(isolated: bool) -> BTreeMap<String, String> {
    let mut env = utf8_env_vars();
    strip_appimage_env(&mut env);
    #[cfg(unix)]
    if let Some(Some(shell_env)) = SHELL_ENV.get() {
        apply_unix_shell_env(&mut env, shell_env);
    }
    apply_service_overrides(&mut env, isolated);
    env
}

#[cfg(unix)]
fn apply_unix_shell_env(env: &mut BTreeMap<String, String>, shell_env: &BTreeMap<String, String>) {
    // Official deletes an inherited XDG_STATE_HOME when the user's shell didn't set one
    // (`environment.ts:53`), unless this run explicitly rooted dirs via RUNE_DIRS_ROOT.
    if !shell_env.contains_key("XDG_STATE_HOME") && !super::host::rooted() {
        env.remove("XDG_STATE_HOME");
    }
    for (k, v) in shell_env {
        env.insert(k.clone(), v.clone());
    }
}

fn apply_service_overrides(env: &mut BTreeMap<String, String>, isolated: bool) {
    env.insert("OPENCODE_EXPERIMENTAL_ICON_DISCOVERY".into(), "true".into());
    env.insert("OPENCODE_EXPERIMENTAL_FILEWATCHER".into(), "true".into());
    env.insert("OPENCODE_CLIENT".into(), "desktop".into());

    if isolated && let Some(data) = super::host::data_dir() {
        set_service_var(env, "XDG_STATE_HOME".into(), data.to_string_lossy().into_owned());
    }

    apply_loopback_no_proxy(env);
}

/// Full user environment merged with the cached Unix login-shell environment, for plugin child
/// processes that need the user's shell `PATH` on GUI-launched macOS/Linux apps without sidecar-
/// specific overrides. Returns `None` on Windows or when the login shell probe is unavailable.
pub(super) fn login_env() -> Option<BTreeMap<String, String>> {
    #[cfg(unix)]
    {
        let shell_env = SHELL_ENV.get_or_init(load_unix_shell_env).as_ref()?;
        let mut env = utf8_env_vars();
        strip_appimage_env(&mut env);
        for (k, v) in shell_env {
            env.insert(k.clone(), v.clone());
        }
        Some(env)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Merges `127.0.0.1,localhost,::1` into both `NO_PROXY` and `no_proxy`
/// (`packages/desktop/src/main/lifecycle/environment.ts:136-147`).
fn apply_loopback_no_proxy(env: &mut BTreeMap<String, String>) {
    // Entries borrow from `env` until the one joined `String` is built: no per-entry copies.
    let joined = {
        let mut seen: rustc_hash::FxHashSet<&str> = rustc_hash::FxHashSet::default();
        let mut merged: Vec<&str> = Vec::new();
        for source in [
            env.get("NO_PROXY").map(String::as_str).unwrap_or(""),
            env.get("no_proxy").map(String::as_str).unwrap_or(""),
            "127.0.0.1,localhost,::1",
        ] {
            for entry in source.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if seen.insert(entry) {
                    merged.push(entry);
                }
            }
        }
        merged.join(",")
    };
    env.insert("NO_PROXY".into(), joined.clone());
    env.insert("no_proxy".into(), joined);
}

fn same_key(key: &str, expected: &str) -> bool {
    key == expected || (cfg!(windows) && key.eq_ignore_ascii_case(expected))
}

fn set_service_var(env: &mut BTreeMap<String, String>, key: String, value: String) {
    #[cfg(windows)]
    env.retain(|existing, _| !existing.eq_ignore_ascii_case(&key));
    env.insert(key, value);
}

fn service_path(path: &Path) -> Option<PathBuf> {
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    let cwd = super::process::service_workdir().or_else(|| std::env::current_dir().ok())?;
    // Resolve C:folder against a service cwd on C: only. Another drive's implicit
    // working directory is not available here, so never guess a plugin destination.
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next() {
        if cwd.components().next() != Some(std::path::Component::Prefix(prefix)) {
            return None;
        }
        return Some(cwd.join(path.strip_prefix(prefix.as_os_str()).ok()?));
    }
    Some(cwd.join(path))
}

/// Match the bundled plugins' trim() and resolve both inherited and saved relative paths
/// against the service's cwd before opening files or passing the environment to the CLI.
fn normalize_config_paths(env: &mut BTreeMap<String, String>) -> Result<(), String> {
    for (key, value) in env {
        if !same_key(key, "OPENCODE_CONFIG_DIR") && !same_key(key, "XDG_CONFIG_HOME") {
            continue;
        }
        let trimmed = value.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_relative() {
            *value = service_path(Path::new(trimmed))
                .and_then(|path| path.into_os_string().into_string().ok())
                .ok_or_else(|| "Could not resolve background service configuration path".to_owned())?;
        } else if trimmed.len() != value.len() {
            *value = trimmed.to_owned();
        }
    }
    Ok(())
}

/// Shared by the CLI configuration reader and bundled plugin installer
/// (`packages/desktop/src/main/service/service-options.ts:50-52`, `opencode#70010`).
pub(super) fn config_dir(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let var = |key: &str| lookup_env(Some(env), key).filter(|v| !v.is_empty());
    if let Some(custom) = var("OPENCODE_CONFIG_DIR") {
        return Some(PathBuf::from(custom));
    }
    if let Some(xdg) = var("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(xdg).join("opencode"));
    }
    // Preserve WeiLai's USERPROFILE then HOME order in Git Bash before falling back
    // to Windows' HOMEDRIVE / HOMEPATH for profiles without either variable.
    let home = if cfg!(windows) { var("USERPROFILE").or_else(|| var("HOME")) } else { var("HOME") };
    let home = home.map(PathBuf::from).or_else(|| rune::dirs::home_from(var))?;
    Some(service_path(&home)?.join(".config").join("opencode"))
}

#[derive(serde::Deserialize)]
struct SavedServiceConfig {
    #[serde(default)]
    env: Option<BTreeMap<String, String>>,
}

/// Reads the environment saved with `opencode service set env` from the CLI's config directory
/// beside `registration`'s filename (`service.json` or `service-local.json`), keeping Desktop's
/// original state directory and registration filename
/// (`packages/desktop/src/main/service/service-options.ts:36-48`, `opencode#70010`).
fn saved_service_env(
    registration: &Path,
    base_env: &BTreeMap<String, String>,
) -> Option<BTreeMap<String, String>> {
    let name = registration.file_name()?;
    let config_dir = config_dir(base_env)?;
    let text = std::fs::read_to_string(config_dir.join(name)).ok()?;
    let mut saved = serde_json::from_str::<SavedServiceConfig>(&text).ok()?.env?;
    saved.retain(|k, _| !k.is_empty() && !same_key(k, "XDG_STATE_HOME") && !same_key(k, "OPENCODE_DESKTOP_SERVER_CHANNEL"));
    Some(saved)
}

/// Merges saved service environment variables into `env` for spawning `opencode serve --service`.
/// Bun reads startup variables such as `NODE_EXTRA_CA_CERTS` only when the process starts, so
/// they must be present in the spawn environment
/// (`packages/desktop/src/main/service/service-options.ts:21-23`).
pub(super) fn prepare_service_env(
    registration: &Path,
    env: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    normalize_config_paths(env)?;
    let Some(saved) = saved_service_env(registration, env).filter(|saved| !saved.is_empty()) else {
        return Ok(());
    };
    let state_dir = |vars: &BTreeMap<String, String>| super::service::state_dir_with(|key| lookup_env(Some(vars), key));
    let original_state = state_dir(env);
    for (k, v) in saved {
        set_service_var(env, k, v);
    }
    // A saved HOME / USERPROFILE can indirectly move the default state directory. Keep the
    // saved home for tools, but pin the state root only if registration would otherwise move.
    if let Some(root) = original_state
        && state_dir(env).as_ref() != Some(&root)
    {
        set_service_var(env, "XDG_STATE_HOME".into(), root.to_string_lossy().into_owned());
    }
    // Keep loopback bypasses intact if the saved env also overrides NO_PROXY / no_proxy.
    apply_loopback_no_proxy(env);
    normalize_config_paths(env)
}

#[cfg(unix)]
fn resolve_user_shell(env_shell: Option<&str>, login_shell: Option<&str>) -> String {
    let env_shell = env_shell.map(str::trim).filter(|s| !s.is_empty());
    let login = login_shell.map(str::trim).filter(|s| !s.is_empty() && *s != "unknown");
    env_shell.or(login).unwrap_or("/bin/sh").to_owned()
}

#[cfg(unix)]
fn is_nushell(shell: &str) -> bool {
    let name = Path::new(shell).file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    let raw = shell.to_ascii_lowercase();
    name == "nu" || name == "nu.exe" || raw.ends_with("\\nu.exe")
}

#[cfg(unix)]
const SHELL_ENV_START: &[u8] = b"\0__OPENCODE_SHELL_ENV_START__\0";
#[cfg(unix)]
const SHELL_ENV_END: &[u8] = b"\0__OPENCODE_SHELL_ENV_END__\0";

// Format-split so `BASH_EXECUTION_STRING` under `set -a` never contains the literal assembled sentinel.
#[cfg(unix)]
const POSIX_PROBE_CMD: &str = "printf '\\000__OPENCODE_%s__\\000' SHELL_ENV_START && env -0 && printf '\\000__OPENCODE_%s__\\000' SHELL_ENV_END";
#[cfg(unix)]
const POSIX_PROBE_CMD_ABS: &str = "printf '\\000__OPENCODE_%s__\\000' SHELL_ENV_START && /usr/bin/env -0 && printf '\\000__OPENCODE_%s__\\000' SHELL_ENV_END";

#[cfg(unix)]
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

#[cfg(unix)]
fn is_valid_env_name(k: &str) -> bool {
    !k.is_empty() && !k.bytes().any(|b| b == b'=' || b <= 0x20 || b == 0x7f)
}

#[cfg(unix)]
fn parse_shell_env(out: &[u8]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let Some(start) = find_subslice(out, SHELL_ENV_START) else {
        return env;
    };
    let payload_start = start + SHELL_ENV_START.len();
    let Some(end_rel) = find_subslice(&out[payload_start..], SHELL_ENV_END) else {
        return env;
    };
    let payload_end = payload_start + end_rel;
    let payload = &out[payload_start..payload_end];
    for record in payload.split(|&b| b == b'\0') {
        let entry = String::from_utf8_lossy(record);
        if let Some((k, v)) = entry.split_once('=')
            && is_valid_env_name(k)
        {
            env.insert(k.to_owned(), v.to_owned());
        }
    }
    env
}

/// Outcome of waiting for a child process while reading its stdout channel up to a deadline.
pub(super) enum WaitOutput {
    Exited(std::process::ExitStatus, Vec<u8>),
    TimedOut,
    Error(std::io::Error),
}

/// Waits for `child` to exit while capturing stdout from `rx` up to `timeout`.
///
/// Blocks on `rx` so stdout EOF wakes immediately instead of polling `try_wait` at 50 Hz. Each wait
/// slice is capped at 250 ms so a child that already exited while a grandchild still holds stdout
/// open is noticed without stalling the full `timeout` (matching the 250 ms post-exit drain grace).
/// After EOF or disconnect, any remaining exit wait backs off exponentially (`1..=20 ms`) up to the
/// same deadline before killing and reaping `child`.
pub(super) fn wait_child_with_stdout(
    child: &mut std::process::Child,
    rx: &std::sync::mpsc::Receiver<Vec<u8>>,
    timeout: Duration,
) -> WaitOutput {
    use std::sync::mpsc::RecvTimeoutError;
    const EXIT_CHECK_SLICE: Duration = Duration::from_millis(250);
    const MAX_REAP_BACKOFF: Duration = Duration::from_millis(20);

    let deadline = rune::time::Instant::now() + timeout;
    let output = loop {
        let remaining = deadline.saturating_duration_since(rune::time::Instant::now());
        match rx.recv_timeout(remaining.min(EXIT_CHECK_SLICE)) {
            Ok(buf) => break buf,
            Err(RecvTimeoutError::Disconnected) => break Vec::new(),
            Err(RecvTimeoutError::Timeout) => match child.try_wait() {
                Ok(Some(status)) => {
                    let buf = if status.success() {
                        rx.recv_timeout(EXIT_CHECK_SLICE).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    return WaitOutput::Exited(status, buf);
                }
                Ok(None) if rune::time::Instant::now() >= deadline => {
                    child.kill().ok();
                    child.wait().ok();
                    return WaitOutput::TimedOut;
                }
                Ok(None) => {}
                Err(err) => {
                    child.kill().ok();
                    child.wait().ok();
                    return WaitOutput::Error(err);
                }
            },
        }
    };

    let mut delay = Duration::from_millis(1);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return WaitOutput::Exited(status, output),
            Ok(None) => {
                let remaining = deadline.saturating_duration_since(rune::time::Instant::now());
                if remaining.is_zero() {
                    child.kill().ok();
                    child.wait().ok();
                    return WaitOutput::TimedOut;
                }
                std::thread::sleep(delay.min(remaining));
                delay = (delay * 2).min(MAX_REAP_BACKOFF);
            }
            Err(err) => {
                child.kill().ok();
                child.wait().ok();
                return WaitOutput::Error(err);
            }
        }
    }
}

#[cfg(unix)]
enum Probe {
    Loaded(BTreeMap<String, String>),
    Timeout,
    Unavailable,
}

#[cfg(unix)]
fn probe_shell(shell: &str, args: &[&str]) -> Probe {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;

    let mut cmd = Command::new(shell);
    for key in APPIMAGE_ENV {
        cmd.env_remove(key);
    }
    let mut child = match cmd
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return Probe::Unavailable,
    };
    let Some(stdout) = child.stdout.take() else {
        child.kill().ok();
        child.wait().ok();
        return Probe::Unavailable;
    };
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::Builder::new().name("opencode-shell-env".into()).spawn(move || {
        let mut buf = Vec::new();
        stdout.take(1 << 20).read_to_end(&mut buf).ok();
        tx.send(buf).ok();
    });
    if reader.is_err() {
        child.kill().ok();
        child.wait().ok();
        return Probe::Unavailable;
    }

    match wait_child_with_stdout(&mut child, &rx, PROBE_TIMEOUT) {
        WaitOutput::Exited(status, out) if status.success() => {
            let env = parse_shell_env(&out);
            if env.is_empty() { Probe::Unavailable } else { Probe::Loaded(env) }
        }
        WaitOutput::Exited(..) | WaitOutput::Error(_) => Probe::Unavailable,
        WaitOutput::TimedOut => Probe::Timeout,
    }
}

#[cfg(unix)]
fn default_posix_shell() -> &'static str {
    if cfg!(target_os = "macos") {
        "/bin/zsh"
    } else if Path::new("/bin/bash").is_file() {
        "/bin/bash"
    } else {
        "/bin/sh"
    }
}

/// Probes Nushell with separate short flags (Nushell does not combine `-il`) and explicit external
/// `printf`/`env -0` framed by NUL sentinels so older versions where bare `env` was a built-in
/// still emit NUL-delimited pairs and startup/logout output is ignored. Falls back once to the
/// platform default POSIX login shell while preserving `SHELL`.
#[cfg(unix)]
fn load_nushell_env(shell: String) -> Option<BTreeMap<String, String>> {
    let has_usr_bin_env = Path::new("/usr/bin/env").is_file();
    let printf = if Path::new("/usr/bin/printf").is_file() { "/usr/bin/printf" } else { "^printf" };
    let env_bin = if has_usr_bin_env { "/usr/bin/env" } else { "^env" };
    let nu_cmd = format!(
        "{printf} '\\000__OPENCODE_%s__\\000' SHELL_ENV_START; {env_bin} -0; let c = $env.LAST_EXIT_CODE; if $c == 0 {{ {printf} '\\000__OPENCODE_%s__\\000' SHELL_ENV_END }}; exit $c"
    );
    let nu_probe = match probe_shell(&shell, &["-i", "-l", "-c", &nu_cmd]) {
        Probe::Unavailable => probe_shell(&shell, &["-l", "-c", &nu_cmd]),
        other => other,
    };
    if let Probe::Loaded(env) = nu_probe {
        return Some(env);
    }
    let posix_cmd = if has_usr_bin_env { POSIX_PROBE_CMD_ABS } else { POSIX_PROBE_CMD };
    let Probe::Loaded(mut env) = probe_shell(default_posix_shell(), &["-l", "-c", posix_cmd])
    else {
        return None;
    };
    env.insert("SHELL".into(), shell);
    Some(env)
}

/// `loadShellEnv` (`packages/desktop/src/main/service/shell-env.ts:99-129`): tries `-il` first,
/// returns `None` on timeout without falling back, falls back to `-l` on non-zero/error.
/// Unlike the legacy Electron implementation, probes frame output with NUL-delimited sentinels
/// (`opencode#67777`) and Nushell is probed via [`load_nushell_env`] instead of returning `None`
/// immediately (`opencode#70716`).
#[cfg(unix)]
fn load_unix_shell_env() -> Option<BTreeMap<String, String>> {
    let env_shell = std::env::var_os("SHELL").and_then(|s| s.into_string().ok());
    let login = super::process::login_shell();
    let shell = resolve_user_shell(env_shell.as_deref(), login.as_deref());
    if is_nushell(&shell) {
        return load_nushell_env(shell);
    }
    match probe_shell(&shell, &["-il", "-c", POSIX_PROBE_CMD]) {
        Probe::Loaded(env) => Some(env),
        Probe::Timeout => None,
        Probe::Unavailable => match probe_shell(&shell, &["-l", "-c", POSIX_PROBE_CMD]) {
            Probe::Loaded(env) => Some(env),
            Probe::Timeout | Probe::Unavailable => None,
        },
    }
}
