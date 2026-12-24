//! Which account each provider's desktop app on this machine is signed in to, beside the CLI's.
//!
//! The CLIs and the desktop apps keep separate sign-ins on some providers, so "in use" can mean
//! two accounts on one machine. SlopBar reads only what each app publishes about itself, never a
//! token, cookie or session store:
//!
//! - **Claude Desktop** writes `lastKnownAccountUuid` into its `config.json`
//!   (`%APPDATA%\Claude`, or the packaged app's redirected copy). Only that key is read; the rest
//!   of the file (its encrypted token caches among it) is never looked at. A Claude slot id is
//!   `<account uuid>:<organization uuid>`, so the uuid names the slot.
//! - A running ChatGPT app can have its own account. Shared Codex CLI state alone
//!   cannot verify a new desktop sign-in.
//! - **Antigravity** (Google's Gemini desktop app) writes `agy.onboarding.lastLoginUsername` into
//!   `%APPDATA%\Antigravity\app_storage.json`. Only that key is read; the rest of the file is
//!   never looked at. It matches a Gemini account by email.
//!
//! After local Use, Windows can select an exact match in the app menu (see automatic), sign out
//! and relaunch Claude Desktop (clearing only auth keys/session storage and preserving
//! `claude_desktop_config.json`), and restart a running Codex desktop app so it picks up the
//! switched `~/.codex/auth.json`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::accounts::Provider;
use crate::model::{AccountUsage, SeatDrift};

pub(crate) mod follow;
#[cfg(any(feature = "desktop", test))]
pub(crate) mod automatic;

/// How remote machines (through presence) and the UI name the desktop app as a place in use.
pub const PLACE: &str = "Desktop app";

/// What one provider's desktop app on this machine is signed in to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signed {
    /// A Claude account, by its account uuid (several organizations can share one).
    ClaudeAccount(String),
    /// The Codex app shares the CLI's sign-in on Windows.
    SharesCli,
    /// Last exact account observed in the ChatGPT desktop UI.
    ChatGptEmail(String),
    /// An Antigravity (Gemini desktop) account, by its signed-in email/username.
    GeminiEmail(String),
}

/// Each provider's desktop app on this machine, when installed and readable.
#[derive(Debug, Clone, Default)]
pub struct Apps {
    pub claude: Option<Signed>,
    pub codex: Option<Signed>,
    pub gemini: Option<Signed>,
    /// The Codex app is installed while `CODEX_HOME` points the CLI SlopBar reads elsewhere: the
    /// app keeps its own sign-in in `~/.codex`, which SlopBar does not see (`unseen`).
    pub codex_elsewhere: bool,
}

impl Apps {
    pub fn get(&self, provider: Provider) -> Option<&Signed> {
        match provider {
            Provider::Claude => self.claude.as_ref(),
            Provider::Codex => self.codex.as_ref(),
            Provider::Gemini => self.gemini.as_ref(),
        }
    }
}

/// The desktop app's display name, for notices and the API.
pub fn app_name(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "Claude Desktop",
        Provider::Codex => "Codex app",
        Provider::Gemini => "Antigravity",
    }
}

/// Where Claude Desktop keeps `config.json`: the classic install's folder and the packaged
/// (MSIX) app's redirected copy. The newest existing one is the live one.
fn claude_configs() -> Vec<PathBuf> {
    let mut out = vec![];
    if let Some(roaming) = std::env::var_os("APPDATA") {
        out.push(PathBuf::from(roaming).join("Claude").join("config.json"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let packages = PathBuf::from(local).join("Packages");
        if let Ok(entries) = std::fs::read_dir(&packages) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with("Claude_") {
                    out.push(e.path().join("LocalCache").join("Roaming").join("Claude").join("config.json"));
                }
            }
        }
    }
    out
}

/// The account uuid Claude Desktop last signed in with, from its `config.json` text. Only the
/// one key is taken: every other value (the encrypted token caches among them) is skipped by the
/// parser, never kept.
pub fn claude_uuid_in(text: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Config {
        #[serde(rename = "lastKnownAccountUuid")]
        uuid: Option<String>,
    }
    let config: Config = serde_json::from_str(text).ok()?;
    let uuid = config.uuid?;
    let uuid = uuid.trim();
    (!uuid.is_empty() && uuid.len() <= 64 && uuid.chars().all(|c| c.is_ascii_hexdigit() || c == '-')).then(|| uuid.to_string())
}

fn read_claude() -> Option<Signed> {
    let newest = claude_configs()
        .into_iter()
        .filter_map(|p| Some((std::fs::metadata(&p).and_then(|m| m.modified()).ok()?, p)))
        .max_by_key(|(at, _)| *at)?;
    let text = std::fs::read_to_string(newest.1).ok()?;
    claude_uuid_in(&text).map(Signed::ClaudeAccount)
}

/// Whether the Codex desktop app is installed for this user (it unpacks its CLI here).
pub(crate) fn codex_installed() -> bool {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else { return false };
    let local = PathBuf::from(local);
    if local.join("OpenAI").join("Codex").join("bin").is_dir() {
        return true;
    }
    std::fs::read_dir(local.join("Packages"))
        .map(|d| d.flatten().any(|e| e.file_name().to_string_lossy().starts_with("OpenAI.Codex_")))
        .unwrap_or(false)
}

/// Where Antigravity Desktop keeps `app_storage.json`.
fn antigravity_configs() -> Vec<PathBuf> {
    let mut out = vec![];
    if let Some(roaming) = std::env::var_os("APPDATA") {
        out.push(PathBuf::from(roaming).join("Antigravity").join("app_storage.json"));
    }
    out
}

/// The account email/username Antigravity Desktop last signed in with, from its `app_storage.json`
/// text. Only `agy.onboarding.lastLoginUsername` is read; every other key is ignored.
pub fn antigravity_email_in(text: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Storage {
        #[serde(rename = "agy.onboarding.lastLoginUsername")]
        username: Option<String>,
    }
    let storage: Storage = serde_json::from_str(text).ok()?;
    let email = storage.username?;
    let email = email.trim();
    (!email.is_empty()
        && email.len() <= 254
        && email.contains('@')
        && !email.chars().any(|c| c.is_control() || c.is_whitespace()))
    .then(|| email.to_string())
}

/// The email signed in to Antigravity Desktop on this Windows user profile, if readable.
pub fn read_antigravity_email() -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let newest = antigravity_configs()
        .into_iter()
        .filter_map(|p| Some((std::fs::metadata(&p).and_then(|m| m.modified()).ok()?, p)))
        .max_by_key(|(at, _)| *at)?;
    let text = std::fs::read_to_string(newest.1).ok()?;
    antigravity_email_in(&text)
}

fn read_gemini() -> Option<Signed> {
    read_antigravity_email().map(Signed::GeminiEmail)
}

// A packaged ChatGPT window may retain another login after the CLI changes.
// Keep at most one UI observation in memory for this switch, never a credential.
static CHATGPT: std::sync::Mutex<Option<(Instant, String)>> = std::sync::Mutex::new(None);

pub fn remember_chatgpt(email: &str) {
    *CHATGPT.lock().unwrap() = Some((Instant::now(), email.into()));
}

fn chatgpt() -> Option<Signed> {
    let mut last = CHATGPT.lock().unwrap();
    if last.as_ref().is_some_and(|(at, _)| at.elapsed() >= GUIDE_FOR) { *last = None; }
    last.as_ref().map(|(_, email)| Signed::ChatGptEmail(email.clone()))
}

/// Reads all desktop apps. Cheap: two small files and a few directory checks.
pub fn read() -> Apps {
    if !cfg!(windows) {
        return Apps::default();
    }
    // With CODEX_HOME set, the CLI SlopBar sees may not use the home the app does.
    let shares = std::env::var_os("CODEX_HOME").is_none_or(|h| h.is_empty());
    let installed = codex_installed();
    let packaged = std::env::var_os("LOCALAPPDATA").is_some_and(|base|
        PathBuf::from(base).join("Packages").join("OpenAI.Codex_2p2nqsd0c76g0").is_dir());
    let codex = if packaged { chatgpt() } else { (shares && installed).then_some(Signed::SharesCli) };
    Apps {
        claude: read_claude(),
        codex_elsewhere: installed && codex.is_none(),
        codex,
        gemini: read_gemini(),
    }
}

/// The providers whose desktop app here is signed in to an account SlopBar does not have, as
/// `apply` left `list`: Claude Desktop's or Antigravity's account is no slot's (no account is
/// marked `desktop`), or the Codex app keeps a sign-in SlopBar does not see
/// (`Apps::codex_elsewhere`). Whatever the CLI here is signed in to, if anything. Use there cannot
/// be counted (`machine_load`).
pub fn unseen(list: &[AccountUsage], apps: &Apps) -> Vec<Provider> {
    let mut out = vec![];
    if matches!(apps.claude, Some(Signed::ClaudeAccount(_))) && !list.iter().any(|a| a.provider == Provider::Claude && a.desktop) {
        out.push(Provider::Claude);
    }
    if apps.codex_elsewhere || (matches!(apps.codex, Some(Signed::ChatGptEmail(_))) && !list.iter().any(|a| a.provider == Provider::Codex && a.desktop)) {
        out.push(Provider::Codex);
    }
    if matches!(apps.gemini, Some(Signed::GeminiEmail(_))) && !list.iter().any(|a| a.provider == Provider::Gemini && a.desktop) {
        out.push(Provider::Gemini);
    }
    out
}

/// The CLI on Windows itself (not WSL): the source the Codex app shares.
fn on_windows(a: &AccountUsage) -> bool {
    a.active && a.sources.iter().any(|s| !s.starts_with("WSL"))
}

/// Whether account `a` is the one `signed` names.
fn matches(a: &AccountUsage, signed: &Signed) -> bool {
    match signed {
        Signed::ClaudeAccount(uuid) => a.provider == Provider::Claude && a.id.split(':').next() == Some(uuid.as_str()),
        Signed::SharesCli => on_windows(a),
        Signed::ChatGptEmail(email) => a.provider == Provider::Codex && a.email.as_deref().is_some_and(|e| e.eq_ignore_ascii_case(email)),
        Signed::GeminiEmail(email) => a.provider == Provider::Gemini && a.email.as_deref().is_some_and(|e| e.eq_ignore_ascii_case(email)),
    }
}

fn label(a: &AccountUsage) -> String {
    a.alias.clone().or_else(|| a.email.clone()).unwrap_or_else(|| a.id.chars().take(8).collect())
}

/// Marks the account each desktop app is signed in to (`desktop`) and, when that is not the
/// account the CLI uses, the drift on both (`seats`). A desktop app signed in to an account
/// SlopBar does not have still flags the CLI's account, with no desktop label.
pub fn apply(list: &mut [AccountUsage], apps: &Apps) {
    for a in list.iter_mut() {
        a.desktop = false;
        a.seats = None;
    }
    for provider in Provider::ALL {
        let Some(signed) = apps.get(provider) else { continue };
        // Several organizations of one Claude account: the Windows CLI's one if it is among them,
        // else one in use in WSL, else any.
        let desktop = list.iter().position(|a| a.provider == provider && matches(a, signed) && on_windows(a))
            .or_else(|| list.iter().position(|a| a.provider == provider && matches(a, signed) && a.active))
            .or_else(|| list.iter().position(|a| a.provider == provider && matches(a, signed)));
        let cli = list.iter().position(|a| a.provider == provider && on_windows(a));
        if let Some(d) = desktop {
            list[d].desktop = true;
        }
        if desktop == cli || cli.is_none() {
            continue;
        }
        let drift = SeatDrift {
            app: app_name(provider).into(),
            cli: cli.map(|i| label(&list[i])),
            desktop: desktop.map(|i| label(&list[i])),
        };
        for i in [cli, desktop].into_iter().flatten() {
            list[i].seats = Some(drift.clone());
        }
    }
}

/// What "Use" did about the desktop app (in the switch result and the API).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum DesktopSwitch {
    /// Waiting for independent confirmation of a local desktop switch.
    Switching,
    SignInRequired,
    /// "Use also switches the desktop app" is off.
    Off,
    /// No desktop app for this provider here.
    NotInstalled,
    /// It is already on that account.
    Already,
    /// It shares the CLI's sign-in, now switched; it uses the account once it reloads (restart).
    Shared,
    /// It shares the CLI's sign-in, and SlopBar restarted the running Codex desktop app.
    Restarted,
    /// SlopBar opened it for the user to sign in with `expected`, and watches for that.
    Guided { expected: String },
    /// SlopBar signed Claude Desktop out, cleared its auth session (preserving MCP config), and
    /// relaunched it to trigger re-auth as `expected`, watching for it to sign in.
    SignedOut { expected: String },
    /// SlopBar saved the outgoing desktop session and restored a saved session snapshot for
    /// `expected`, relaunching already signed in (zero manual auth).
    Restored { expected: String },
}

const SESSION_RELS: [&str; 8] = [
    "Network/Cookies",
    "Network/Cookies-journal",
    "Cookies",
    "Cookies-journal",
    "Local Storage",
    "Session Storage",
    "IndexedDB",
    "WebStorage",
];

fn is_claude_auth_key(k: &str) -> bool {
    k == "lastKnownAccountUuid" || k.starts_with("oauth:")
}

fn is_antigravity_auth_key(k: &str) -> bool {
    k == "agy.onboarding.lastLoginUsername" || k.starts_with("oauth:") || k.starts_with("auth:")
}

fn valid_claude_uuid(uuid: &str) -> bool {
    let u = uuid.trim();
    !u.is_empty() && u.len() <= 64 && u.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

fn antigravity_key(email: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(email.trim().to_ascii_lowercase().as_bytes());
    format!("{:x}", h.finalize())
}

fn extract_auth_keys(text: &str, is_auth: fn(&str) -> bool) -> Option<serde_json::Map<String, serde_json::Value>> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let obj = value.as_object()?;
    let out: serde_json::Map<String, serde_json::Value> = obj
        .iter()
        .filter(|(k, _)| is_auth(k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    (!out.is_empty()).then_some(out)
}

fn merge_auth_keys(text: Option<&str>, keys: &serde_json::Map<String, serde_json::Value>, is_auth: fn(&str) -> bool) -> Option<String> {
    let mut value: serde_json::Value = text
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
    let obj = value.as_object_mut()?;
    obj.retain(|k, _| !is_auth(k.as_str()));
    for (k, v) in keys {
        obj.insert(k.clone(), v.clone());
    }
    serde_json::to_string_pretty(&value).ok()
}

fn strip_auth_keys(text: &str, is_auth: fn(&str) -> bool) -> Option<String> {
    let mut value: serde_json::Value = serde_json::from_str(text).ok()?;
    let obj = value.as_object_mut()?;
    let to_remove: Vec<String> = obj.keys().filter(|k| is_auth(k.as_str())).cloned().collect();
    if to_remove.is_empty() {
        return None;
    }
    for key in to_remove {
        obj.remove(&key);
    }
    serde_json::to_string_pretty(&value).ok()
}

/// Removes only authentication/session keys (`lastKnownAccountUuid` and `oauth:*`) from Claude
/// Desktop's `config.json` text. Returns `Some(updated)` only when at least one key was removed.
/// Never logs or returns secret values.
pub fn strip_claude_auth_keys(text: &str) -> Option<String> {
    strip_auth_keys(text, is_claude_auth_key)
}

fn copy_entry(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    if src.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            let _ = copy_entry(&entry.path(), &dst.join(entry.file_name()));
        }
        Ok(())
    } else if src.is_file() {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _ = std::fs::copy(src, dst)?;
        Ok(())
    } else {
        Ok(())
    }
}

fn clear_session_entries(dir: &std::path::Path) {
    for rel in SESSION_RELS {
        let path = dir.join(rel);
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        } else if path.is_file() {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn clear_app_dir(dir: &std::path::Path, config_name: &str, is_auth: fn(&str) -> bool) -> std::io::Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let config_path = dir.join(config_name);
    if let Ok(text) = std::fs::read_to_string(&config_path) {
        if let Some(updated) = strip_auth_keys(&text, is_auth) {
            let tmp = dir.join(format!(".{config_name}.slopbar-tmp"));
            std::fs::write(&tmp, updated)?;
            if let Err(e) = std::fs::rename(&tmp, &config_path) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        }
    }
    clear_session_entries(dir);
    Ok(())
}

/// Snapshots auth keys (DPAPI-encrypted) and Chromium session storage from `data_dir` into
/// `snap_dir`. Never touches unrelated config files (like `claude_desktop_config.json`).
fn save_dir_snapshot(data_dir: &std::path::Path, snap_dir: &std::path::Path, config_name: &str, is_auth: fn(&str) -> bool) -> std::io::Result<bool> {
    if !data_dir.is_dir() {
        return Ok(false);
    }
    let mut saved_any = false;
    let config_path = data_dir.join(config_name);
    if let Ok(text) = std::fs::read_to_string(&config_path) {
        if let Some(keys) = extract_auth_keys(&text, is_auth) {
            std::fs::create_dir_all(snap_dir)?;
            let bytes = serde_json::to_vec(&serde_json::Value::Object(keys))
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            crate::private_store::save_secret(&snap_dir.join("auth.bin"), &bytes)?;
            saved_any = true;
        }
    }
    let session_root = snap_dir.join("session");
    for rel in SESSION_RELS {
        let src = data_dir.join(rel);
        if src.exists() {
            let _ = std::fs::create_dir_all(&session_root);
            let dst = session_root.join(rel);
            if copy_entry(&src, &dst).is_ok() {
                saved_any = true;
            }
        }
    }
    Ok(saved_any)
}

/// Restores a saved snapshot from `snap_dir` into `data_dir`. Returns `Ok(false)` when no
/// snapshot exists. Preserves all non-auth keys in `config_name` and never touches MCP config.
fn restore_dir_snapshot(data_dir: &std::path::Path, snap_dir: &std::path::Path, config_name: &str, is_auth: fn(&str) -> bool) -> std::io::Result<bool> {
    if !snap_dir.is_dir() {
        return Ok(false);
    }
    let auth_path = snap_dir.join("auth.bin");
    let has_auth = auth_path.is_file();
    let session_root = snap_dir.join("session");
    let has_session = session_root.is_dir();
    if !has_auth && !has_session {
        return Ok(false);
    }
    std::fs::create_dir_all(data_dir)?;
    if has_session {
        clear_session_entries(data_dir);
        for rel in SESSION_RELS {
            let src = session_root.join(rel);
            if src.exists() {
                let _ = copy_entry(&src, &data_dir.join(rel));
            }
        }
    }
    if has_auth {
        let bytes = crate::private_store::load_secret(&auth_path)?;
        let keys: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&bytes)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let config_path = data_dir.join(config_name);
        let existing = std::fs::read_to_string(&config_path).ok();
        if let Some(updated) = merge_auth_keys(existing.as_deref(), &keys, is_auth) {
            let tmp = data_dir.join(format!(".{config_name}.slopbar-tmp"));
            std::fs::write(&tmp, updated)?;
            if let Err(e) = std::fs::rename(&tmp, &config_path) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        }
    }
    Ok(true)
}

fn sessions_root(app: &str) -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("desktop-sessions").join(app))
}

fn claude_data_dir_entries() -> Vec<(String, PathBuf)> {
    let mut out = vec![];
    if let Some(roaming) = std::env::var_os("APPDATA") {
        out.push(("classic-roaming".into(), PathBuf::from(roaming).join("Claude")));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        out.push(("classic-local".into(), local.join("Claude")));
        let packages = local.join("Packages");
        if let Ok(entries) = std::fs::read_dir(&packages) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with("Claude_") {
                    out.push((format!("msix-roaming-{name}"), e.path().join("LocalCache").join("Roaming").join("Claude")));
                    out.push((format!("msix-local-{name}"), e.path().join("LocalCache").join("Local").join("Claude")));
                }
            }
        }
    }
    out
}

fn antigravity_data_dir_entries() -> Vec<(String, PathBuf)> {
    let mut out = vec![];
    if let Some(roaming) = std::env::var_os("APPDATA") {
        out.push(("classic-roaming".into(), PathBuf::from(roaming).join("Antigravity")));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        out.push(("classic-local".into(), PathBuf::from(local).join("Antigravity")));
    }
    out
}

/// Clears Claude Desktop auth/session state inside `dir` while preserving `claude_desktop_config.json`
/// and all non-auth keys in `config.json`. Missing files and folders are ignored.
pub fn clear_claude_dir(dir: &std::path::Path) -> std::io::Result<()> {
    clear_app_dir(dir, "config.json", is_claude_auth_key)
}

/// Saves the current Claude Desktop session snapshot for `uuid` (local DPAPI-encrypted).
pub fn save_claude_snapshot(uuid: &str) -> std::io::Result<bool> {
    if !cfg!(windows) || !valid_claude_uuid(uuid) {
        return Ok(false);
    }
    let Some(root) = sessions_root("claude") else { return Ok(false) };
    let base = root.join(uuid.trim());
    let mut saved = false;
    for (slot, dir) in claude_data_dir_entries() {
        if save_dir_snapshot(&dir, &base.join(slot), "config.json", is_claude_auth_key)? {
            saved = true;
        }
    }
    Ok(saved)
}

/// Saves the outgoing Claude Desktop account snapshot, restores `target_uuid`'s snapshot if one
/// exists (auto-switch with zero manual auth), or clears auth/session state for first-time login,
/// then relaunches Claude Desktop. Returns `Ok(true)` when a saved session was restored.
pub fn switch_claude_account(target_uuid: &str) -> std::io::Result<bool> {
    #[cfg(windows)]
    {
        if !valid_claude_uuid(target_uuid) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid claude uuid"));
        }
        let current = read_claude().and_then(|s| match s {
            Signed::ClaudeAccount(u) => Some(u),
            _ => None,
        });
        let _ = stop_claude();
        if let Some(cur) = current {
            if valid_claude_uuid(&cur) {
                let _ = save_claude_snapshot(&cur);
            }
        }
        let entries = claude_data_dir_entries();
        let mut restored = false;
        if let Some(root) = sessions_root("claude") {
            let base = root.join(target_uuid.trim());
            if base.is_dir() {
                for (slot, dir) in &entries {
                    if restore_dir_snapshot(dir, &base.join(slot), "config.json", is_claude_auth_key)? {
                        restored = true;
                    }
                }
            }
        }
        if !restored {
            let mut last_err = None;
            for (_, dir) in &entries {
                if let Err(e) = clear_claude_dir(dir) {
                    last_err = Some(e);
                }
            }
            let open = open_claude();
            if let Some(err) = last_err {
                return Err(err);
            }
            open?;
            return Ok(false);
        }
        open_claude()?;
        Ok(true)
    }
    #[cfg(not(windows))]
    {
        let _ = target_uuid;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Stops running Antigravity Desktop GUI processes (never touches `agy.exe` CLI).
#[cfg(windows)]
fn stop_antigravity() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = r#"
$procs = Get-CimInstance Win32_Process -Filter "Name='Antigravity.exe' OR Name='antigravity.exe'" | Where-Object {
    $_.ExecutablePath -and $_.ExecutablePath -notmatch '\\agy\.exe$'
}
if (-not $procs) { exit 0 }
foreach ($p in $procs) {
    $gp = Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue
    if ($gp) { [void]$gp.CloseMainWindow() }
}
Start-Sleep -Milliseconds 1200
foreach ($p in $procs) {
    Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
}
for ($i = 0; $i -lt 10; $i++) {
    $alive = $procs | Where-Object { Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue }
    if (-not $alive) { break }
    Start-Sleep -Milliseconds 200
}
Write-Output 'stopped'
"#;
    std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("stopped"))
        .unwrap_or(false)
}

/// Saves the current Antigravity Desktop session snapshot for `email` (local DPAPI-encrypted).
pub fn save_antigravity_snapshot(email: &str) -> std::io::Result<bool> {
    if !cfg!(windows) || email.trim().is_empty() {
        return Ok(false);
    }
    let Some(root) = sessions_root("antigravity") else { return Ok(false) };
    let base = root.join(antigravity_key(email));
    let mut saved = false;
    for (slot, dir) in antigravity_data_dir_entries() {
        if save_dir_snapshot(&dir, &base.join(slot), "app_storage.json", is_antigravity_auth_key)? {
            saved = true;
        }
    }
    Ok(saved)
}

/// Saves the outgoing Antigravity Desktop account snapshot, restores `target_email`'s snapshot
/// if one exists (auto-switch with zero manual auth), or clears auth/session state for first-time
/// login, then relaunches Antigravity. Returns `Ok(true)` when a saved session was restored.
pub fn switch_antigravity_account(target_email: &str) -> std::io::Result<bool> {
    #[cfg(windows)]
    {
        if target_email.trim().is_empty() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid antigravity email"));
        }
        let current = read_antigravity_email();
        let _ = stop_antigravity();
        if let Some(cur) = current {
            let _ = save_antigravity_snapshot(&cur);
        }
        let entries = antigravity_data_dir_entries();
        let mut restored = false;
        if let Some(root) = sessions_root("antigravity") {
            let base = root.join(antigravity_key(target_email));
            if base.is_dir() {
                for (slot, dir) in &entries {
                    if restore_dir_snapshot(dir, &base.join(slot), "app_storage.json", is_antigravity_auth_key)? {
                        restored = true;
                    }
                }
            }
        }
        if !restored {
            for (_, dir) in &entries {
                let _ = clear_app_dir(dir, "app_storage.json", is_antigravity_auth_key);
            }
            open_gemini()?;
            return Ok(false);
        }
        open_gemini()?;
        Ok(true)
    }
    #[cfg(not(windows))]
    {
        let _ = target_email;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Stops running Claude Desktop GUI processes (matching its install paths so the standalone
/// `claude.exe` CLI is never touched). Returns `true` if any were found.
#[cfg(windows)]
fn stop_claude() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = r#"
$procs = Get-CimInstance Win32_Process -Filter "Name='Claude.exe' OR Name='claude.exe'" | Where-Object {
    $_.ExecutablePath -and (
        $_.ExecutablePath -match 'AnthropicClaude' -or
        $_.ExecutablePath -match 'WindowsApps\\Claude_' -or
        $_.ExecutablePath -match '\\Programs\\Claude\\'
    )
}
if (-not $procs) { exit 0 }
foreach ($p in $procs) {
    $gp = Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue
    if ($gp) { [void]$gp.CloseMainWindow() }
}
Start-Sleep -Milliseconds 1200
foreach ($p in $procs) {
    Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
}
for ($i = 0; $i -lt 10; $i++) {
    $alive = $procs | Where-Object { Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue }
    if (-not $alive) { break }
    Start-Sleep -Milliseconds 200
}
Write-Output 'stopped'
"#;
    std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("stopped"))
        .unwrap_or(false)
}

/// Signs Claude Desktop out by closing it, clearing its auth/session state (preserving
/// `claude_desktop_config.json`), and relaunching it to trigger re-auth.
pub fn sign_out_claude() -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let _ = stop_claude();
        let mut last_err = None;
        for (_, dir) in claude_data_dir_entries() {
            if let Err(e) = clear_claude_dir(&dir) {
                last_err = Some(e);
            }
        }
        let open = open_claude();
        if let Some(err) = last_err {
            return Err(err);
        }
        open
    }
    #[cfg(not(windows))]
    {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Restarts the running Codex desktop GUI app so it picks up the newly switched
/// `~/.codex/auth.json`. Never touches a standalone `codex.exe` CLI process.
/// Returns `true` if the Codex desktop app was running and was restarted.
pub fn restart_codex() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let script = r#"
$procs = Get-CimInstance Win32_Process -Filter "Name='Codex.exe' OR Name='codex.exe'" | Where-Object {
    $_.ExecutablePath -and (
        $_.ExecutablePath -match 'WindowsApps\\OpenAI\.Codex_' -or
        ($_.ExecutablePath -match 'OpenAI\\Codex\\' -and $_.ExecutablePath -notmatch '\\bin\\codex\.exe$')
    )
}
if (-not $procs) { exit 0 }
$main = $procs | ForEach-Object { Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue } | Where-Object { $_ -and $_.MainWindowHandle -ne 0 } | Select-Object -First 1
$exe = if ($main -and $main.Path) { $main.Path } else { ($procs | Select-Object -First 1).ExecutablePath }
foreach ($p in $procs) {
    $gp = Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue
    if ($gp) { [void]$gp.CloseMainWindow() }
}
Start-Sleep -Milliseconds 1200
foreach ($p in $procs) {
    Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
}
for ($i = 0; $i -lt 10; $i++) {
    $alive = $procs | Where-Object { Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue }
    if (-not $alive) { break }
    Start-Sleep -Milliseconds 200
}
if ($exe -match 'WindowsApps\\(OpenAI\.Codex_[^\\]+)') {
    $pkg = Get-AppxPackage -Name 'OpenAI.Codex' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($pkg) {
        $appId = (Get-AppxPackageManifest $pkg -ErrorAction SilentlyContinue).Package.Applications.Application | Select-Object -First 1 -ExpandProperty Id -ErrorAction SilentlyContinue
        if (-not $appId) { $appId = 'App' }
        Start-Process explorer.exe "shell:AppsFolder\$($pkg.PackageFamilyName)!$appId"
        Write-Output 'restarted'
        exit 0
    }
}
if ($exe -and (Test-Path $exe)) {
    Start-Process -FilePath $exe
    Write-Output 'restarted'
}
"#;
        std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains("restarted"))
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Opens Claude Desktop through its documented `claude://` link (a new chat), the one supported
/// way another program brings it up. It cannot open its sign-in page: the user signs out from
/// its account menu and signs in again.
pub fn open_claude() -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", "claude://claude.ai/new"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
    }
    #[cfg(not(windows))]
    {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// How long a guided switch is watched for before SlopBar stops waiting.
pub const GUIDE_FOR: Duration = Duration::from_secs(15 * 60);
/// How often the watch rereads the app's config.
pub const GUIDE_EVERY: Duration = Duration::from_secs(5);

/// Opens Antigravity Desktop on Windows (`%LOCALAPPDATA%\Programs\Antigravity\Antigravity.exe`)
/// so the user can sign in with the target Google account.
pub fn open_gemini() -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let exe = PathBuf::from(local).join("Programs").join("Antigravity").join("Antigravity.exe");
            if exe.is_file() {
                return std::process::Command::new(exe)
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                    .map(|_| ());
            }
        }
        std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", "antigravity://"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
    }
    #[cfg(not(windows))]
    {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Waits (blocking) for Antigravity Desktop to report `email`. True once it does, false when
/// `GUIDE_FOR` passes or `cancelled` says a newer switch took over.
pub fn wait_for_gemini(email: &str, cancelled: &dyn Fn() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < GUIDE_FOR {
        if cancelled() {
            return false;
        }
        if let Some(Signed::GeminiEmail(current)) = read_gemini() {
            if current.eq_ignore_ascii_case(email) {
                return true;
            }
        }
        std::thread::sleep(GUIDE_EVERY);
    }
    false
}

/// Waits (blocking) for Claude Desktop to report account `uuid`. True once it does, false when
/// `GUIDE_FOR` passes or `cancelled` says a newer switch took over.
pub fn wait_for_claude(uuid: &str, cancelled: &dyn Fn() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < GUIDE_FOR {
        if cancelled() {
            return false;
        }
        if read_claude() == Some(Signed::ClaudeAccount(uuid.to_string())) {
            return true;
        }
        std::thread::sleep(GUIDE_EVERY);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(provider: Provider, id: &str, email: &str, sources: &[&str]) -> AccountUsage {
        let mut a: AccountUsage = serde_json::from_value(serde_json::json!({
            "id": id, "provider": provider, "email": email, "alias": null, "plan": null, "org": null,
            "active": !sources.is_empty(), "sources": sources, "windows": [], "credits": null, "resets": [],
            "error": null, "stale": false, "fetched_at": null, "monitor_connected": false,
        })).unwrap();
        a.active = !sources.is_empty();
        a
    }

    #[test]
    fn desktop_follow_requires_a_stable_change_and_respects_a_newer_use() {
        let a = Some(Signed::ClaudeAccount("a".into()));
        let b = Some(Signed::ClaudeAccount("b".into()));
        let mut w = follow::Watch::default();
        for sample in [a.clone(), a.clone(), None, a.clone(), b.clone(), a.clone(), b.clone()] {
            assert_eq!(w.observe(sample, None), None);
        }
        assert_eq!(w.observe(b.clone(), None), b);
        assert_eq!(w.observe(b.clone(), None), None);
        assert_eq!(w.observe(a.clone(), None), None);
        let newer = Some(Instant::now());
        assert_eq!(w.observe(a.clone(), newer), None);
        assert_eq!(w.observe(a, newer), None);
        assert_eq!(w.observe(None, newer), None);
        assert_eq!(w.observe(b.clone(), newer), None);
        assert_eq!(w.observe(b.clone(), newer), b);
    }

    #[test]
    fn follow_only_selects_one_unleased_usable_native_account() {
        let p = Provider::Claude;
        let target = Signed::ClaudeAccount("b".into());
        let base = [account(p, "a:one", "a@example.invalid", &["Windows"]), account(p, "b:one", "b@example.invalid", &[])];
        assert_eq!(follow::selection(&base, p, &target), Some(("a:one", "b:one")));
        assert_eq!(follow::selection(&base, p, &Signed::ClaudeAccount("a".into())), None);
        for reason in ["unknown", "ambiguous", "ended", "reserved", "busy", "WSL", "signed out"] {
            let mut rows = base.to_vec();
            match reason {
                "unknown" => { rows.pop(); }
                "ambiguous" => rows.push(account(p, "b:two", "b@example.invalid", &[])),
                "ended" => rows[1].cli_renewal = Some(crate::model::RenewalKind::Ended),
                "reserved" => rows[1].leased = Some("job".into()),
                "busy" => rows[0].leased = Some("job".into()),
                "WSL" => rows[0].sources = vec!["WSL: Linux".into()],
                _ => rows[0].active = false,
            }
            assert_eq!(follow::selection(&rows, p, &target), None, "{reason}");
        }
    }

    #[test]
    fn desktop_follow_needs_a_saved_gemini_cli_account_and_skips_codex() {
        let p = Provider::Gemini;
        let mut settings = crate::settings::Settings::default();
        assert!(!follow::enabled(&settings, p));
        use crate::settings::DesktopMode;
        settings.desktop.claude_desktop.mode = DesktopMode::Follow;
        settings.desktop.gemini_desktop.mode = DesktopMode::Separate;
        assert!(follow::enabled(&settings, Provider::Claude));
        assert!(!follow::enabled(&settings, p));
        settings.desktop.gemini_desktop.mode = DesktopMode::Follow;
        assert!(follow::enabled(&settings, p));
        assert!(!follow::enabled(&settings, Provider::Codex));
        settings.desktop.gemini_desktop.mode = DesktopMode::Separate;
        assert!(follow::enabled(&settings, Provider::Claude));
        assert!(!follow::enabled(&settings, p));
        let mut list = vec![account(p, "old", "a@example.invalid", &["Windows"]),
            account(p, "antigravity:b@example.invalid", "b@example.invalid", &[])];
        let desktop = Signed::GeminiEmail("B@example.invalid".into());
        assert_eq!(follow::selection(&list, p, &desktop), None);
        list.push(account(p, "new", "b@example.invalid", &[]));
        assert_eq!(follow::selection(&list, p, &desktop), Some(("old", "new")));
        assert_eq!(follow::selection(&list, p, &Signed::SharesCli), None);
    }

    #[test]
    fn reads_only_the_account_uuid() {
        assert_eq!(claude_uuid_in(r#"{"oauth:tokenCache":"x","lastKnownAccountUuid":"ab-12"}"#).as_deref(), Some("ab-12"));
        assert_eq!(claude_uuid_in(r#"{"lastKnownAccountUuid":""}"#), None);
        assert_eq!(claude_uuid_in(r#"{"lastKnownAccountUuid":"not a uuid!"}"#), None);
        assert_eq!(claude_uuid_in("{broken"), None);
    }

    #[test]
    fn same_account_marks_desktop_without_drift() {
        let mut list = vec![account(Provider::Claude, "u1:o1", "a@example.invalid", &["Windows"]), account(Provider::Claude, "u2:o2", "b@example.invalid", &[])];
        apply(&mut list, &Apps { claude: Some(Signed::ClaudeAccount("u1".into())), ..Default::default() });
        assert!(list[0].desktop && list[0].seats.is_none());
        assert!(!list[1].desktop);
    }

    #[test]
    fn different_accounts_flag_drift_on_both() {
        let mut list = vec![account(Provider::Claude, "u1:o1", "a@example.invalid", &["Windows"]), account(Provider::Claude, "u2:o2", "b@example.invalid", &[])];
        apply(&mut list, &Apps { claude: Some(Signed::ClaudeAccount("u2".into())), ..Default::default() });
        assert!(list[1].desktop && !list[0].desktop);
        let d = list[0].seats.clone().unwrap();
        assert_eq!((d.cli.as_deref(), d.desktop.as_deref()), (Some("a@example.invalid"), Some("b@example.invalid")));
        assert_eq!(list[1].seats, list[0].seats);
    }

    #[test]
    fn unknown_desktop_account_flags_the_cli_account() {
        let mut list = vec![account(Provider::Claude, "u1:o1", "a@example.invalid", &["Windows"])];
        apply(&mut list, &Apps { claude: Some(Signed::ClaudeAccount("zz".into())), ..Default::default() });
        assert_eq!(list[0].seats.as_ref().unwrap().desktop, None);
    }

    #[test]
    fn independent_chatgpt_identity_can_differ_from_codex_and_ambiguous_targets_are_skipped() {
        let p = Provider::Codex;
        let mut rows = vec![account(p, "one", "one@example.invalid", &["Windows"]),
            account(p, "two", "two@example.invalid", &[])];
        apply(&mut rows, &Apps { codex: Some(Signed::ChatGptEmail("two@example.invalid".into())), ..Default::default() });
        assert!(!rows[0].desktop && rows[1].desktop && rows[0].seats.is_some());
        assert!(automatic::Target::new(p, "one", &rows).is_some());
        assert!(automatic::Target::new(p, "two", &rows).is_none());
        rows[1].email = Some("ONE@example.invalid".into());
        assert!(automatic::Target::new(p, "one", &rows).is_none());
        rows[1].email = None;
        rows[0].sources = vec!["WSL: Ubuntu".into()];
        assert!(automatic::Target::new(p, "one", &rows).is_none());
    }

    #[test]
    fn codex_app_follows_the_windows_cli() {
        let mut list = vec![account(Provider::Codex, "c1", "a@example.invalid", &["Windows"]), account(Provider::Codex, "c2", "b@example.invalid", &["WSL: Ubuntu"])];
        apply(&mut list, &Apps { codex: Some(Signed::SharesCli), ..Default::default() });
        assert!(list[0].desktop && !list[1].desktop);
        assert!(list.iter().all(|a| a.seats.is_none()));
    }

    /// A desktop app on an account SlopBar does not have is told whatever the CLI here: a
    /// computer with no CLI sign-in on Windows (WSL only, or the desktop app only) too.
    #[test]
    fn a_desktop_app_on_an_account_slopbar_does_not_have_is_told_whatever_the_cli() {
        let claude = |uuid: &str| Apps { claude: Some(Signed::ClaudeAccount(uuid.into())), ..Default::default() };
        for sources in [&["Windows"][..], &["WSL: Ubuntu"], &[]] {
            let mut list = vec![account(Provider::Claude, "u1:o1", "a@example.invalid", sources)];
            apply(&mut list, &claude("zz"));
            assert_eq!(unseen(&list, &claude("zz")), [Provider::Claude], "{sources:?}");
            apply(&mut list, &claude("u1"));
            assert!(unseen(&list, &claude("u1")).is_empty(), "{sources:?}");
        }
        assert_eq!(unseen(&[], &claude("zz")), [Provider::Claude], "no account here at all");
        // The Codex app on its own home while CODEX_HOME points the CLI elsewhere.
        let elsewhere = Apps { codex_elsewhere: true, ..Default::default() };
        assert_eq!(unseen(&[account(Provider::Codex, "c1", "a@example.invalid", &["Windows"])], &elsewhere), [Provider::Codex]);
        assert!(unseen(&[], &Apps::default()).is_empty(), "no desktop app");
    }

    #[test]
    fn a_wsl_organization_does_not_hide_the_windows_one() {
        let mut list = vec![account(Provider::Claude, "u1:o1", "a@example.invalid", &["WSL: Ubuntu"]), account(Provider::Claude, "u1:o2", "a@example.invalid", &["Windows"])];
        apply(&mut list, &Apps { claude: Some(Signed::ClaudeAccount("u1".into())), ..Default::default() });
        assert!(list[1].desktop && !list[0].desktop);
        assert!(list.iter().all(|a| a.seats.is_none()));
    }

    #[test]
    fn prefers_the_cli_organization_of_a_shared_account() {
        let mut list = vec![account(Provider::Claude, "u1:o1", "a@example.invalid", &[]), account(Provider::Claude, "u1:o2", "a@example.invalid", &["Windows"])];
        apply(&mut list, &Apps { claude: Some(Signed::ClaudeAccount("u1".into())), ..Default::default() });
        assert!(list[1].desktop && !list[0].desktop && list[1].seats.is_none());
    }

    #[test]
    fn reads_only_antigravity_login_username() {
        assert_eq!(
            antigravity_email_in(r#"{"other":"secret","agy.onboarding.lastLoginUsername":"dev@example.invalid"}"#).as_deref(),
            Some("dev@example.invalid")
        );
        assert_eq!(antigravity_email_in(r#"{"agy.onboarding.lastLoginUsername":""}"#), None);
        assert_eq!(antigravity_email_in(r#"{"agy.onboarding.lastLoginUsername":"not-an-email"}"#), None);
        assert_eq!(antigravity_email_in("{broken"), None);
    }

    #[test]
    fn antigravity_marks_desktop_and_flags_drift() {
        let mut list = vec![
            account(Provider::Gemini, "sub-1", "a@example.invalid", &["Windows"]),
            account(Provider::Gemini, "sub-2", "b@example.invalid", &[]),
        ];
        apply(&mut list, &Apps { gemini: Some(Signed::GeminiEmail("A@EXAMPLE.INVALID".into())), ..Default::default() });
        assert!(list[0].desktop && list[0].seats.is_none());
        assert!(!list[1].desktop);

        apply(&mut list, &Apps { gemini: Some(Signed::GeminiEmail("b@example.invalid".into())), ..Default::default() });
        assert!(list[1].desktop && !list[0].desktop);
        let d = list[0].seats.as_ref().unwrap();
        assert_eq!(d.app, "Antigravity");
        assert_eq!((d.cli.as_deref(), d.desktop.as_deref()), (Some("a@example.invalid"), Some("b@example.invalid")));

        let unseen_apps = Apps { gemini: Some(Signed::GeminiEmail("other@example.invalid".into())), ..Default::default() };
        apply(&mut list, &unseen_apps);
        assert_eq!(unseen(&list, &unseen_apps), [Provider::Gemini]);
    }

    #[test]
    fn strips_only_auth_keys_from_claude_config() {
        let raw = r#"{"lastKnownAccountUuid":"abc-123","oauth:tokenCache":"secret","theme":"dark","locale":"en"}"#;
        let updated = strip_claude_auth_keys(raw).expect("should strip auth keys");
        let v: serde_json::Value = serde_json::from_str(&updated).unwrap();
        assert!(v.get("lastKnownAccountUuid").is_none());
        assert!(v.get("oauth:tokenCache").is_none());
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["locale"], "en");
        assert!(strip_claude_auth_keys(r#"{"theme":"dark"}"#).is_none());
    }

    #[test]
    fn clear_claude_dir_preserves_mcp_config_and_removes_session_files() {
        let dir = std::env::temp_dir().join(format!("slopbar-claude-clear-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Network")).unwrap();
        std::fs::create_dir_all(dir.join("Local Storage/leveldb")).unwrap();
        std::fs::write(dir.join("config.json"), r#"{"lastKnownAccountUuid":"u1","oauth:x":"t","keep":true}"#).unwrap();
        std::fs::write(dir.join("claude_desktop_config.json"), r#"{"mcpServers":{"demo":{}}}"#).unwrap();
        std::fs::write(dir.join("Network/Cookies"), "fake").unwrap();
        std::fs::write(dir.join("Local Storage/leveldb/0001.ldb"), "fake").unwrap();

        clear_claude_dir(&dir).unwrap();

        assert!(!dir.join("Network/Cookies").exists());
        assert!(!dir.join("Local Storage").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("claude_desktop_config.json")).unwrap(),
            r#"{"mcpServers":{"demo":{}}}"#
        );
        let cfg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
        assert!(cfg.get("lastKnownAccountUuid").is_none());
        assert!(cfg.get("oauth:x").is_none());
        assert_eq!(cfg["keep"], true);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round_trips_claude_and_antigravity_session_snapshots() {
        let root = std::env::temp_dir().join(format!("slopbar-snap-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let data = root.join("live");
        let snap_a = root.join("snap_a");
        std::fs::create_dir_all(data.join("Network")).unwrap();
        std::fs::write(data.join("config.json"), r#"{"lastKnownAccountUuid":"uuid-a","oauth:tokenCache":"tok-a","theme":"dark"}"#).unwrap();
        std::fs::write(data.join("claude_desktop_config.json"), r#"{"mcpServers":{"keep":{}}}"#).unwrap();
        std::fs::write(data.join("Network/Cookies"), "cookies-a").unwrap();

        assert!(save_dir_snapshot(&data, &snap_a, "config.json", is_claude_auth_key).unwrap());
        clear_claude_dir(&data).unwrap();
        std::fs::write(data.join("config.json"), r#"{"lastKnownAccountUuid":"uuid-b","oauth:tokenCache":"tok-b","theme":"light"}"#).unwrap();
        std::fs::write(data.join("Network/Cookies"), "cookies-b").unwrap();

        assert!(restore_dir_snapshot(&data, &snap_a, "config.json", is_claude_auth_key).unwrap());
        let cfg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(data.join("config.json")).unwrap()).unwrap();
        assert_eq!(cfg["lastKnownAccountUuid"], "uuid-a");
        assert_eq!(cfg["oauth:tokenCache"], "tok-a");
        assert_eq!(cfg["theme"], "light", "non-auth keys stay intact");
        assert_eq!(std::fs::read_to_string(data.join("Network/Cookies")).unwrap(), "cookies-a");
        assert_eq!(std::fs::read_to_string(data.join("claude_desktop_config.json")).unwrap(), r#"{"mcpServers":{"keep":{}}}"#);

        // Antigravity round-trip
        let agy_live = root.join("agy-live");
        let agy_snap = root.join("agy-snap");
        std::fs::create_dir_all(agy_live.join("Local Storage")).unwrap();
        std::fs::write(agy_live.join("app_storage.json"), r#"{"agy.onboarding.lastLoginUsername":"a@example.invalid","theme":"dark"}"#).unwrap();
        std::fs::write(agy_live.join("Local Storage/state"), "agy-a").unwrap();
        assert!(save_dir_snapshot(&agy_live, &agy_snap, "app_storage.json", is_antigravity_auth_key).unwrap());
        clear_app_dir(&agy_live, "app_storage.json", is_antigravity_auth_key).unwrap();
        assert!(restore_dir_snapshot(&agy_live, &agy_snap, "app_storage.json", is_antigravity_auth_key).unwrap());
        let acfg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(agy_live.join("app_storage.json")).unwrap()).unwrap();
        assert_eq!(acfg["agy.onboarding.lastLoginUsername"], "a@example.invalid");
        assert_eq!(std::fs::read_to_string(agy_live.join("Local Storage/state")).unwrap(), "agy-a");

        let _ = std::fs::remove_dir_all(&root);
    }
}
