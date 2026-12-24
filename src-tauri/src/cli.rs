//! Where a provider's CLI is on Windows, and how to start it, for the sign-ins SlopBar runs
//! (`accounts::cli_at`, `login::command`).
//!
//! `where.exe` searched SlopBar's own PATH, the one Windows gave it when it started. A CLI installed
//! since stayed invisible until the next Windows sign-in, and a computer whose only Claude Code was
//! the Claude desktop app's own copy had none at all. The CLI is now looked for in this order, the
//! first hit winning:
//! 1. on PATH as a terminal opened now has it (`fresh_path`, Windows' own reading of the registry),
//!    then in the folders only SlopBar's own PATH has;
//! 2. in its installers' usual folders, which need not be on PATH: `%USERPROFILE%\.local\bin`
//!    (Anthropic's installer, which leaves PATH to the user), `%LOCALAPPDATA%\Programs\OpenAI\Codex\bin`
//!    (OpenAI's), `%APPDATA%\npm` (npm's default global folder) and
//!    `%LOCALAPPDATA%\Microsoft\WinGet\Links` (winget);
//! 3. Claude Code only: the copy the Claude desktop app downloads for its own sessions,
//!    `%APPDATA%\Claude\claude-code\<version>\<id>\claude.exe` (or the same in the packaged app's
//!    redirected folder), newest version first, and only one the app marked verified (`.verified`)
//!    whose size is the one it recorded (`.payload`).
//!
//! A folder counts the way cmd.exe reads it for the bare name: the first PATHEXT extension with a
//! file there, which must be one cmd runs itself (.exe, .cmd, .bat, .com). The sign-in keeps running
//! the bare name (`login::action`), so cmd never parses a path. Its process gets SlopBar's own PATH
//! with what Windows has added since, and the found folder first when cmd would otherwise run
//! another file there (`launch`), all within 8,191 characters: past that, cmd.exe searches no PATH
//! at all. The Claude desktop app's own executables are never taken (`%LOCALAPPDATA%\AnthropicClaude`,
//! any Electron or Squirrel app folder, the WindowsApps execution aliases): started with a sign-in's
//! arguments they would open the desktop app.
//!
//! Nothing is started to check a candidate (as with where.exe): finding one costs some file checks
//! and one read of the environment Windows would give a new process.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::accounts::Provider;

/// Where a CLI was found (see the module comment).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Path,
    Installer,
    DesktopApp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub exe: PathBuf,
    pub kind: Kind,
}

/// How to start the provider's CLI by its bare name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Launch {
    pub found: Option<Found>,
    /// The process's PATH; None leaves it as it is.
    pub path: Option<OsString>,
    /// For the Claude desktop app's copy, what the app sets when it runs it: no self-update of a
    /// copy the app manages, and Windows' own certificate store (a network that inspects TLS
    /// re-signs with a root only that store has) unless NODE_EXTRA_CA_CERTS names one.
    pub env: Vec<(&'static str, &'static str)>,
}

/// What a search reads: gathered once by `Places::current`, or built by a test.
#[derive(Debug, Clone, Default)]
pub struct Places {
    /// PATH's folders in search order: `fresh_path`'s, then those only SlopBar's own PATH has.
    pub path: Vec<PathBuf>,
    /// PATH's folders for a process SlopBar starts: its own, then those only `fresh_path` has.
    pub child: Vec<PathBuf>,
    /// PATHEXT's extensions, lower case, each with its dot.
    pub pathext: Vec<String>,
    /// %USERPROFILE%, %APPDATA% and %LOCALAPPDATA%.
    pub home: Option<PathBuf>,
    pub roaming: Option<PathBuf>,
    pub local: Option<PathBuf>,
}

/// cmd.exe's own PATHEXT when the variable is missing.
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD;.VBS;.VBE;.JS;.JSE;.WSF;.WSH;.MSC";
/// Extensions cmd.exe runs itself; any other goes to a file association instead.
const NATIVE: [&str; 4] = [".exe", ".cmd", ".bat", ".com"];
/// The longest PATH cmd.exe searches, in UTF-16 units: with a longer one it finds nothing on it.
const CMD_PATH_LIMIT: usize = 8191;
/// What separates PATH's folders.
const SEPARATOR: &str = if cfg!(windows) { ";" } else { ":" };
/// The packaged Claude app's family name: its name and the hash Windows derives from the
/// publisher's signing identity, which no other publisher's package can have. A packaged app may
/// write its own redirected folder, so a `Claude_…` package of anyone else's is never a place
/// SlopBar runs a program from.
const CLAUDE_PACKAGE: &str = "Claude_pzs8sxrjxfjjc";

/// The CLI's bare name, as `login::action` runs it.
pub fn name(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "claude",
        Provider::Codex => "codex",
        Provider::Gemini => "gemini",
    }
}

/// The CLI's name and the PowerShell line that installs it on Windows, for the message shown when
/// none is found (`cliMissing`; `CLI_INSTALL` in i18n.js holds the same).
pub fn install_hint(provider: Provider) -> (&'static str, &'static str) {
    match provider {
        Provider::Claude => ("Claude Code", "irm https://claude.ai/install.ps1 | iex"),
        Provider::Codex => ("Codex CLI", r#"powershell -ExecutionPolicy ByPass -c "irm https://chatgpt.com/codex/install.ps1 | iex""#),
        Provider::Gemini => ("Gemini CLI", "npm install -g @google/gemini-cli"),
    }
}

impl Places {
    pub fn current() -> Self {
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let (own, fresh) = (std::env::var_os("PATH"), fresh_path());
        Places {
            path: folders(&[fresh.as_deref(), own.as_deref()]),
            child: folders(&[own.as_deref(), fresh.as_deref()]),
            pathext: pathext(std::env::var_os("PATHEXT").as_deref()),
            home: var("USERPROFILE").or_else(dirs::home_dir),
            roaming: var("APPDATA"),
            local: var("LOCALAPPDATA"),
        }
    }
}

/// The provider's CLI on Windows, as things are now.
pub fn find(provider: Provider) -> Option<Found> {
    find_in(provider, &Places::current())
}

/// How to start the provider's CLI by its bare name, as things are now.
pub fn launch(provider: Provider) -> Launch {
    launch_in(provider, &Places::current(), std::env::var_os("NODE_EXTRA_CA_CERTS").is_some_and(|v| !v.is_empty()))
}

/// cmd.exe in Windows' own folder, by its full path. With PATH set for a child process, Rust looks
/// for a bare program name on that PATH first, so `cmd.exe` alone could run a file of that name
/// from the CLI's folder, or from any folder ahead of System32.
pub fn cmd_exe() -> PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let mut buf = [0u16; 512];
        let n = unsafe { windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n > 0 && n < buf.len() {
            return PathBuf::from(OsString::from_wide(&buf[..n])).join("cmd.exe");
        }
        PathBuf::from(r"C:\Windows\System32\cmd.exe")
    }
    #[cfg(not(windows))]
    PathBuf::from("cmd.exe")
}

pub fn find_in(provider: Provider, places: &Places) -> Option<Found> {
    let name = name(provider);
    let installers = [
        places.home.as_ref().map(|h| h.join(".local").join("bin")),
        places.local.as_ref().map(|l| l.join("Programs").join("OpenAI").join("Codex").join("bin")),
        places.roaming.as_ref().map(|r| r.join("npm")),
        places.local.as_ref().map(|l| l.join("Microsoft").join("WinGet").join("Links")),
    ];
    let mut seen = HashSet::new();
    let dirs = places.path.iter().cloned().map(|d| (d, Kind::Path))
        .chain(installers.into_iter().flatten().map(|d| (d, Kind::Installer)));
    for (dir, kind) in dirs {
        // One look at the folder first: an offline network folder then costs one wait, not one
        // per extension.
        if !seen.insert(key(&dir)) || !carriable(&dir) || !dir.is_dir() {
            continue;
        }
        match in_dir(&dir, name, &places.pathext) {
            Some(exe) if !app_folder(&dir, places.local.as_deref()) => return Some(Found { exe, kind }),
            _ => {}
        }
    }
    match provider {
        Provider::Claude => desktop_copies(places).into_iter().next().map(|exe| Found { exe, kind: Kind::DesktopApp }),
        // The Codex app's own codex.exe is a preview build the app replaces as it updates; a
        // sign-in can hold it open for 15 minutes.
        Provider::Codex | Provider::Gemini => None,
    }
}

/// Finds the Google Antigravity CLI (`agy`) on Windows: `ANTIGRAVITY_CLI_PATH` if set, otherwise
/// the highest-versioned copy across `%USERPROFILE%\.gemini\bin`, PATH, `%LOCALAPPDATA%\agy\bin`,
/// WinGet Links, `%USERPROFILE%\.local\bin`, and `%APPDATA%\npm`.
pub fn find_antigravity() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("ANTIGRAVITY_CLI_PATH").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    find_antigravity_in(&Places::current())
}

pub fn find_antigravity_in(places: &Places) -> Option<PathBuf> {
    let candidates = antigravity_candidates(places);
    select_antigravity(candidates, probe_antigravity_version)
}

fn antigravity_candidates(places: &Places) -> Vec<PathBuf> {
    let first = places.home.as_ref().map(|h| h.join(".gemini").join("bin"));
    let extra = [
        places.local.as_ref().map(|l| l.join("agy").join("bin")),
        places.local.as_ref().map(|l| l.join("Microsoft").join("WinGet").join("Links")),
        places.home.as_ref().map(|h| h.join(".local").join("bin")),
        places.roaming.as_ref().map(|r| r.join("npm")),
    ];
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for dir in first.into_iter().chain(places.path.iter().cloned()).chain(extra.into_iter().flatten()) {
        if !seen.insert(key(&dir)) || !carriable(&dir) || !dir.is_dir() {
            continue;
        }
        if let Some(exe) = in_dir(&dir, "agy", &places.pathext) {
            if !app_folder(&dir, places.local.as_deref()) {
                out.push(exe);
            }
        }
    }
    out
}

fn select_antigravity<F>(candidates: Vec<PathBuf>, mut probe: F) -> Option<PathBuf>
where
    F: FnMut(&Path) -> Option<Vec<u64>>,
{
    if candidates.len() <= 1 {
        return candidates.into_iter().next();
    }
    let mut best: Option<(Option<Vec<u64>>, PathBuf)> = None;
    for exe in candidates {
        let ver = probe(&exe);
        let replace = match &best {
            None => true,
            Some((best_ver, _)) => match (&ver, best_ver) {
                (Some(v), Some(bv)) => v > bv,
                (Some(_), None) => true,
                _ => false,
            },
        };
        if replace {
            best = Some((ver, exe));
        }
    }
    best.map(|(_, exe)| exe)
}

fn parse_antigravity_version(text: &str) -> Option<Vec<u64>> {
    for token in text.split_whitespace() {
        let stripped = token.strip_prefix('v').or_else(|| token.strip_prefix('V')).unwrap_or(token);
        let parts = version_number(stripped);
        if !parts.is_empty() {
            return Some(parts);
        }
    }
    None
}

fn probe_antigravity_version(exe: &Path) -> Option<Vec<u64>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, SystemTime};

    type CacheKey = (PathBuf, Option<u64>, Option<SystemTime>);
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, Option<Vec<u64>>>>> = OnceLock::new();
    let meta = std::fs::metadata(exe).ok();
    let cache_key = (
        exe.to_path_buf(),
        meta.as_ref().map(|m| m.len()),
        meta.as_ref().and_then(|m| m.modified().ok()),
    );
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(cached) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&cache_key) {
        return cached.clone();
    }
    let mut cmd = crate::sources::command(&exe.to_string_lossy());
    cmd.args(["--version"])
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    let out = crate::sources::output_within(&mut cmd, Duration::from_secs(3));
    let Some(out) = out else {
        return None;
    };
    let parsed = if out.status.success() {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        parse_antigravity_version(&stdout).or_else(|| parse_antigravity_version(&stderr))
    } else {
        None
    };
    cache.lock().unwrap_or_else(|e| e.into_inner()).insert(cache_key, parsed.clone());
    parsed
}

/// Official `@google/gemini-cli` installed-app OAuth client ID.
pub(crate) const DEFAULT_GEMINI_CLIENT_ID: &str = "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com";

/// Extracts Google's installed-app OAuth client ID and optional client secret from the locally
/// installed `@google/gemini-cli` package (or `GEMINI_OAUTH_CLIENT_ID` / `GEMINI_OAUTH_CLIENT_SECRET`
/// env vars) so monitoring can renew independent Gemini CLI OAuth sessions without embedding client
/// secrets in source control.
pub fn gemini_oauth_client() -> (String, Option<String>) {
    let env_id = std::env::var("GEMINI_OAUTH_CLIENT_ID").ok().filter(|s| !s.trim().is_empty());
    let env_secret = std::env::var("GEMINI_OAUTH_CLIENT_SECRET").ok().filter(|s| !s.trim().is_empty());
    if let (Some(id), Some(secret)) = (&env_id, &env_secret) {
        return (id.clone(), Some(secret.clone()));
    }
    // Cache extracted (client_id, client_secret) once found so token refreshes never re-scan
    // multi-MB `@google/gemini-cli/bundle/*.js` files on disk.
    static CACHED: std::sync::OnceLock<std::sync::Mutex<Option<(String, String)>>> = std::sync::OnceLock::new();
    let cache = CACHED.get_or_init(|| std::sync::Mutex::new(None));
    let no_env = env_id.is_none() && env_secret.is_none();
    if no_env {
        if let Some((id, secret)) = cache.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            return (id, Some(secret));
        }
    }
    let places = Places::current();
    let extracted = extract_gemini_oauth_from_places(&places);
    let id = env_id
        .or_else(|| extracted.as_ref().map(|(id, _)| id.clone()))
        .unwrap_or_else(|| DEFAULT_GEMINI_CLIENT_ID.to_string());
    let secret = env_secret.or_else(|| extracted.and_then(|(_, s)| s));
    if no_env {
        if let Some(ref sec) = secret {
            *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((id.clone(), sec.clone()));
        }
    }
    (id, secret)
}

fn extract_gemini_oauth_from_places(places: &Places) -> Option<(String, Option<String>)> {
    let mut roots = Vec::new();
    if let Some(found) = find_in(Provider::Gemini, places) {
        if let Some(parent) = found.exe.parent() {
            roots.push(parent.join("node_modules"));
            if let Some(grand) = parent.parent() {
                roots.push(grand.join("lib").join("node_modules"));
                roots.push(grand.join("node_modules"));
            }
        }
    }
    if let Some(roaming) = &places.roaming {
        roots.push(roaming.join("npm").join("node_modules"));
    }
    if let Some(pf) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
        roots.push(pf.join("nodejs").join("node_modules"));
    }
    if let Some(home) = &places.home {
        if let Ok(entries) = std::fs::read_dir(home.join("tools")) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("node")) {
                    roots.push(p.join("node_modules"));
                }
            }
        }
    }
    for root in roots {
        let candidates = [
            root.join("@google").join("gemini-cli").join("node_modules").join("@google").join("gemini-cli-core").join("dist").join("src").join("code_assist").join("oauth2.js"),
            root.join("@google").join("gemini-cli-core").join("dist").join("src").join("code_assist").join("oauth2.js"),
        ];
        for path in candidates {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Some(pair) = parse_gemini_oauth_js(&text) {
                    return Some(pair);
                }
            }
        }
        // Newer `@google/gemini-cli` releases bundle code into `bundle/chunk-*.js` and `bundle/gemini.js`.
        let bundle = root.join("@google").join("gemini-cli").join("bundle");
        if let Ok(entries) = std::fs::read_dir(&bundle) {
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("js")))
                .collect();
            files.sort();
            for path in files {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    if text.contains("OAUTH_CLIENT_ID") {
                        if let Some(pair) = parse_gemini_oauth_js(&text) {
                            return Some(pair);
                        }
                    }
                }
            }
        }
    }
    None
}

pub(crate) fn parse_gemini_oauth_js(text: &str) -> Option<(String, Option<String>)> {
    fn extract_const(text: &str, name: &str) -> Option<String> {
        for (at, _) in text.match_indices(name) {
            let rest = text[at + name.len()..].trim_start();
            let Some(after_eq) = rest.strip_prefix('=') else { continue };
            let after = after_eq.trim_start();
            let Some(quote) = after.chars().next().filter(|c| *c == '\'' || *c == '"') else { continue };
            let inner = &after[1..];
            let Some(end) = inner.find(quote) else { continue };
            let val = inner[..end].trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
        None
    }
    let id = extract_const(text, "OAUTH_CLIENT_ID")?;
    let secret = extract_const(text, "OAUTH_CLIENT_SECRET");
    Some((id, secret))
}

/// Finds `npm` (`npm.cmd` / `npm.exe`) on Windows PATH or common Node install folders.
fn find_npm(places: &Places) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = places.path.clone();
    if let Some(pf) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
        dirs.push(pf.join("nodejs"));
    }
    if let Some(local) = &places.local {
        dirs.push(local.join("Programs").join("nodejs"));
    }
    if let Some(home) = &places.home {
        if let Ok(entries) = std::fs::read_dir(home.join("tools")) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("node")) {
                    dirs.push(p);
                }
            }
        }
    }
    let mut seen = HashSet::new();
    for dir in dirs {
        if !seen.insert(key(&dir)) || !dir.is_dir() {
            continue;
        }
        if let Some(exe) = in_dir(&dir, "npm", &places.pathext) {
            return Some(exe);
        }
    }
    None
}

/// Ensures `@google/gemini-cli` is installed on this machine when Gemini OAuth credentials are not
/// yet discoverable, running `npm install -g @google/gemini-cli` silently once if `npm` is present.
pub fn ensure_gemini_cli() -> bool {
    if gemini_oauth_client().1.is_some() {
        return true;
    }
    static INSTALL_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    let _guard = INSTALL_LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
    if gemini_oauth_client().1.is_some() {
        return true;
    }
    let places = Places::current();
    let Some(npm) = find_npm(&places) else {
        return false;
    };
    let mut cmd = if npm.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat")) {
        let mut c = crate::sources::command(&cmd_exe().to_string_lossy());
        c.args(["/d", "/c", &npm.to_string_lossy(), "install", "-g", "@google/gemini-cli"]);
        c
    } else {
        let mut c = crate::sources::command(&npm.to_string_lossy());
        c.args(["install", "-g", "@google/gemini-cli"]);
        c
    };
    if let Some(parent) = npm.parent() {
        let mut path = parent.as_os_str().to_os_string();
        if let Some(existing) = std::env::var_os("PATH") {
            path.push(SEPARATOR);
            path.push(existing);
        }
        cmd.env("PATH", path);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Ok((mut child, _tree)) = crate::login::ProcessTree::spawn(&mut cmd, false) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
            }
        }
    }
    gemini_oauth_client().1.is_some()
}

/// Ensures the Antigravity CLI (`agy`) is installed on Windows machines where Antigravity Desktop
/// is signed in, running `winget install --id Google.AntigravityCLI` silently once in the background.
pub fn ensure_antigravity_cli() -> bool {
    if find_antigravity().is_some() {
        return true;
    }
    if crate::desktop_apps::read_antigravity_email().is_none() {
        return false;
    }
    static INSTALL_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    let _guard = INSTALL_LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner());
    if find_antigravity().is_some() {
        return true;
    }
    let places = Places::current();
    let winget = places
        .local
        .as_ref()
        .map(|l| l.join("Microsoft").join("WindowsApps").join("winget.exe"))
        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| !m.is_dir()))
        .or_else(|| {
            places.path.iter().find_map(|d| in_dir(d, "winget", &places.pathext))
        });
    let Some(winget) = winget else {
        return false;
    };
    let mut cmd = crate::sources::command(&winget.to_string_lossy());
    cmd.args([
        "install",
        "--id",
        "Google.AntigravityCLI",
        "-e",
        "--silent",
        "--accept-package-agreements",
        "--accept-source-agreements",
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
    if let Ok((mut child, _tree)) = crate::login::ProcessTree::spawn(&mut cmd, false) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
            }
        }
    }
    find_antigravity().is_some()
}

fn launch_in(provider: Provider, places: &Places, extra_ca: bool) -> Launch {
    let Some(found) = find_in(provider, places) else { return Launch::default() };
    // PATH as SlopBar's own with what Windows has added since; the found folder goes first only
    // when cmd would otherwise run another file for the bare name (a stale npm shim, say), so the
    // CLI's own lookups keep the order they had.
    let plain = fit(None, &places.child);
    let runs = plain.iter().filter(|d| d.is_absolute() && d.is_dir()).find_map(|d| first_match(d, name(provider), &places.pathext));
    let path = if runs.as_deref() == Some(found.exe.as_path()) { plain } else { fit(found.exe.parent(), &places.child) };
    let env = match found.kind {
        Kind::DesktopApp if extra_ca => vec![("DISABLE_AUTOUPDATER", "1")],
        Kind::DesktopApp => vec![("DISABLE_AUTOUPDATER", "1"), ("NODE_USE_SYSTEM_CA", "1")],
        _ => vec![],
    };
    Launch { found: Some(found), path: Some(join(&path)), env }
}

/// What cmd.exe runs in `dir` for the bare `name`: the first PATHEXT extension with a regular file
/// there.
fn first_match(dir: &Path, name: &str, pathext: &[String]) -> Option<PathBuf> {
    pathext.iter().map(|ext| dir.join(format!("{name}{ext}"))).find(|f| f.is_file())
}

/// `first_match`, when it is a file cmd runs itself; None when cmd would hand it to a file
/// association instead (a `.ps1` listed first in PATHEXT, say).
fn in_dir(dir: &Path, name: &str, pathext: &[String]) -> Option<PathBuf> {
    first_match(dir, name, pathext).filter(|f| {
        let ext = f.extension().map(|e| format!(".{}", e.to_string_lossy().to_ascii_lowercase()));
        ext.is_some_and(|e| NATIVE.contains(&e.as_str()))
    })
}

/// Whether PATH can carry `dir` to another process and mean the same folder there: absolute, and
/// no separator or quote in its name.
fn carriable(dir: &Path) -> bool {
    let text = dir.to_string_lossy();
    dir.is_absolute() && !text.contains(SEPARATOR) && !text.contains('"')
}

/// Whether `dir` is a desktop app's own folder, whose `claude.exe` is the app (started with a
/// sign-in's arguments, it would open the app): `%LOCALAPPDATA%\AnthropicClaude`, any Electron
/// app's folder (`resources\app.asar`), a Squirrel install's root (`Update.exe`), or the WindowsApps
/// folders of packaged apps and their execution aliases.
fn app_folder(dir: &Path, local: Option<&Path>) -> bool {
    dir.components().any(|c| c.as_os_str().eq_ignore_ascii_case("WindowsApps"))
        || local.is_some_and(|l| inside(dir, &l.join("AnthropicClaude")))
        || dir.join("resources").join("app.asar").exists()
        || dir.join("Update.exe").exists()
}

/// One spelling per folder: case, separators and a trailing separator ignored.
fn key(dir: &Path) -> String {
    dir.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

fn inside(dir: &Path, folder: &Path) -> bool {
    let (dir, folder) = (key(dir), key(folder));
    dir == folder || dir.starts_with(&format!("{folder}\\"))
}

/// The folders of the PATH values `lists`, in order, each once; empty entries dropped.
fn folders(lists: &[Option<&OsStr>]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    lists.iter().flatten().flat_map(std::env::split_paths)
        .filter(|d| !d.as_os_str().is_empty() && !d.to_string_lossy().contains('"') && seen.insert(key(d)))
        .collect()
}

/// PATHEXT's extensions, lower case, each with its dot (cmd's own list when it is missing).
fn pathext(raw: Option<&OsStr>) -> Vec<String> {
    let raw = raw.map(|v| v.to_string_lossy().into_owned()).filter(|v| !v.trim().is_empty());
    let list = raw.as_deref().unwrap_or(DEFAULT_PATHEXT);
    list.split(';').map(|e| e.trim().to_ascii_lowercase()).filter(|e| e.len() > 1 && e.starts_with('.')).collect()
}

/// One PATH entry as written: quoted when its name holds the separator.
fn entry(dir: &Path) -> OsString {
    if dir.to_string_lossy().contains(SEPARATOR) {
        let mut quoted = OsString::from("\"");
        quoted.push(dir.as_os_str());
        quoted.push("\"");
        quoted
    } else {
        dir.as_os_str().to_owned()
    }
}

fn wide_len(text: &OsStr) -> usize {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        text.encode_wide().count()
    }
    #[cfg(not(windows))]
    text.len()
}

/// `first`, then `dirs` in order, each once, keeping whole entries only while PATH stays within
/// what cmd.exe searches (`CMD_PATH_LIMIT`).
fn fit(first: Option<&Path>, dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let (mut out, mut len) = (Vec::new(), 0);
    for dir in first.into_iter().chain(dirs.iter().map(PathBuf::as_path)) {
        let more = wide_len(&entry(dir)) + usize::from(!out.is_empty());
        if len + more > CMD_PATH_LIMIT || !seen.insert(key(dir)) {
            continue;
        }
        len += more;
        out.push(dir.to_owned());
    }
    out
}

fn join(dirs: &[PathBuf]) -> OsString {
    let mut path = OsString::new();
    for (i, dir) in dirs.iter().enumerate() {
        if i > 0 {
            path.push(SEPARATOR);
        }
        path.push(entry(dir));
    }
    path
}

/// The Claude desktop app's own copies of Claude Code, best first: newest version, then newest
/// file. Only copies the app finished and checked: `.verified` beside them, and the size `.payload`
/// recorded (`{"sha256", "size"}`).
fn desktop_copies(places: &Places) -> Vec<PathBuf> {
    let roots = [
        places.roaming.as_ref().map(|r| r.join("Claude")),
        places.local.as_ref().map(|l| l.join("Packages").join(CLAUDE_PACKAGE).join("LocalCache").join("Roaming").join("Claude")),
    ];
    let mut found = vec![];
    for data in roots.into_iter().flatten() {
        let Ok(versions) = std::fs::read_dir(data.join("claude-code")) else { continue };
        for version in versions.flatten() {
            let number = version_number(&version.file_name().to_string_lossy());
            let Ok(ids) = std::fs::read_dir(version.path()) else { continue };
            for id in ids.flatten() {
                let dir = id.path();
                let exe = dir.join("claude.exe");
                let Ok(meta) = std::fs::metadata(&exe) else { continue };
                if !meta.is_file() || !dir.join(".verified").is_file() || payload_size(&dir).is_some_and(|s| s != meta.len()) {
                    continue;
                }
                // What cmd would run there must be this very file.
                if !carriable(&dir) || app_folder(&dir, places.local.as_deref()) || in_dir(&dir, "claude", &places.pathext).as_deref() != Some(exe.as_path()) {
                    continue;
                }
                found.push((number.clone(), meta.modified().ok(), exe));
            }
        }
    }
    found.sort_by(|a, b| (&b.0, b.1).cmp(&(&a.0, a.1)));
    found.into_iter().map(|(_, _, exe)| exe).collect()
}

/// A version folder's name as numbers to compare ("2.1.325" is [2, 1, 325]); a name that starts
/// with no number sorts below every version.
fn version_number(name: &str) -> Vec<u64> {
    let mut parts = vec![];
    for part in name.split('.') {
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        let Ok(n) = digits.parse() else { break };
        parts.push(n);
        if digits.len() != part.len() {
            break;
        }
    }
    parts
}

/// The size the desktop app recorded for a download, from its small `.payload` file.
fn payload_size(dir: &Path) -> Option<u64> {
    let file = dir.join(".payload");
    if std::fs::metadata(&file).ok()?.len() > 4096 {
        return None;
    }
    serde_json::from_slice::<serde_json::Value>(&std::fs::read(file).ok()?).ok()?["size"].as_u64()
}

/// PATH as Windows gives it to a process started now: the machine's and the user's PATH from the
/// registry, expanded the way a new sign-in to Windows expands them (`CreateEnvironmentBlock`
/// without inheriting this process's environment).
#[cfg(windows)]
fn fresh_path() -> Option<OsString> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{TOKEN_DUPLICATE, TOKEN_QUERY};
    use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut token) == 0 {
            return None;
        }
        let mut block: *mut core::ffi::c_void = std::ptr::null_mut();
        let made = CreateEnvironmentBlock(&mut block, token, 0) != 0;
        CloseHandle(token);
        if !made || block.is_null() {
            return None;
        }
        let path = variable(block as *const u16, "Path");
        DestroyEnvironmentBlock(block);
        path
    }
}

#[cfg(not(windows))]
fn fresh_path() -> Option<OsString> {
    None
}

/// `name`'s value in an environment block (`NAME=value\0…\0\0`, UTF-16), compared without case as
/// Windows does. The entries for each drive's current folder (`=C:=C:\…`) are never a match.
///
/// # Safety
/// `block` points to a complete environment block.
#[cfg(windows)]
unsafe fn variable(block: *const u16, name: &str) -> Option<OsString> {
    use std::os::windows::ffi::OsStringExt;
    let mut at = block;
    loop {
        let mut len = 0;
        while *at.add(len) != 0 {
            len += 1;
        }
        if len == 0 {
            return None;
        }
        let entry = std::slice::from_raw_parts(at, len);
        if let Some(eq) = entry.iter().skip(1).position(|&c| c == u16::from(b'=')).map(|i| i + 1) {
            if String::from_utf16_lossy(&entry[..eq]).eq_ignore_ascii_case(name) {
                return Some(OsString::from_wide(&entry[eq + 1..]));
            }
        }
        at = at.add(len + 1);
    }
}

#[cfg(test)]
mod tests;
