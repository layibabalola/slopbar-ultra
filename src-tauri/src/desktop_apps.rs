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
//! - **The Codex app** runs the Codex CLI's own app server on `~/.codex`, so it shares the CLI's
//!   `auth.json`: it is signed in to whatever the CLI on Windows is. Switching the CLI switches
//!   it too, once the app reloads its sign-in (restarting it does).
//!
//! Neither app offers a documented command-line flag to sign in to a specific account, so when
//! switching accounts with `switch_desktop` enabled:
//! - **Claude Desktop** is closed cleanly, its auth/session artifacts (`lastKnownAccountUuid` and
//!   `oauth:*` keys in `config.json`, plus Chromium `Cookies`, `Local Storage`, `Session Storage`,
//!   `IndexedDB`, and `WebStorage` — never `claude_desktop_config.json`) are cleared, and the app
//!   is relaunched straight to its sign-in screen. SlopBar never logs, stores, or transmits any
//!   cookie/token value, and watches `lastKnownAccountUuid` until the user completes sign-in.
//! - **The Codex app** shares `~/.codex/auth.json` with the Windows CLI, so SlopBar restarts the
//!   running Codex desktop GUI app (never a terminal's standalone `codex.exe` CLI) so it picks up
//!   the new account immediately.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::accounts::Provider;
use crate::model::{AccountUsage, SeatDrift};

/// How remote machines (through presence) and the UI name the desktop app as a place in use.
pub const PLACE: &str = "Desktop app";

/// What one provider's desktop app on this machine is signed in to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signed {
    /// A Claude account, by its account uuid (several organizations can share one).
    ClaudeAccount(String),
    /// The Codex app shares the CLI's sign-in on Windows.
    SharesCli,
}

/// Each provider's desktop app on this machine, when installed and readable.
#[derive(Debug, Clone, Default)]
pub struct Apps {
    pub claude: Option<Signed>,
    pub codex: Option<Signed>,
    /// The Codex app is installed while `CODEX_HOME` points the CLI SlopBar reads elsewhere: the
    /// app keeps its own sign-in in `~/.codex`, which SlopBar does not see (`unseen`).
    pub codex_elsewhere: bool,
}

impl Apps {
    pub fn get(&self, provider: Provider) -> Option<&Signed> {
        match provider {
            Provider::Claude => self.claude.as_ref(),
            Provider::Codex => self.codex.as_ref(),
        }
    }
}

/// The desktop app's display name, for notices and the API.
pub fn app_name(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "Claude Desktop",
        Provider::Codex => "Codex app",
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
fn codex_installed() -> bool {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else { return false };
    let local = PathBuf::from(local);
    if local.join("OpenAI").join("Codex").join("bin").is_dir() {
        return true;
    }
    std::fs::read_dir(local.join("Packages"))
        .map(|d| d.flatten().any(|e| e.file_name().to_string_lossy().starts_with("OpenAI.Codex_")))
        .unwrap_or(false)
}

/// Reads both apps. Cheap: one small file and a few directory checks.
pub fn read() -> Apps {
    if !cfg!(windows) {
        return Apps::default();
    }
    // With CODEX_HOME set, the CLI SlopBar sees may not use the home the app does.
    let shares = std::env::var_os("CODEX_HOME").is_none_or(|h| h.is_empty());
    let codex = codex_installed();
    Apps { claude: read_claude(), codex: (shares && codex).then_some(Signed::SharesCli), codex_elsewhere: !shares && codex }
}

/// The providers whose desktop app here is signed in to an account SlopBar does not have, as
/// `apply` left `list`: Claude Desktop's account is no slot's (no account is marked `desktop`),
/// or the Codex app keeps a sign-in SlopBar does not see (`Apps::codex_elsewhere`). Whatever the
/// CLI here is signed in to, if anything. Use there cannot be counted (`machine_load`).
pub fn unseen(list: &[AccountUsage], apps: &Apps) -> Vec<Provider> {
    let mut out = vec![];
    if matches!(apps.claude, Some(Signed::ClaudeAccount(_))) && !list.iter().any(|a| a.provider == Provider::Claude && a.desktop) {
        out.push(Provider::Claude);
    }
    if apps.codex_elsewhere {
        out.push(Provider::Codex);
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
}

/// Removes only authentication/session keys (`lastKnownAccountUuid` and `oauth:*`) from Claude
/// Desktop's `config.json` text. Returns `Some(updated)` only when at least one key was removed.
/// Never logs or returns secret values.
pub fn strip_claude_auth_keys(text: &str) -> Option<String> {
    let mut value: serde_json::Value = serde_json::from_str(text).ok()?;
    let obj = value.as_object_mut()?;
    let to_remove: Vec<String> = obj
        .keys()
        .filter(|k| k.as_str() == "lastKnownAccountUuid" || k.starts_with("oauth:"))
        .cloned()
        .collect();
    if to_remove.is_empty() {
        return None;
    }
    for key in to_remove {
        obj.remove(&key);
    }
    serde_json::to_string_pretty(&value).ok()
}

/// Classic and MSIX data directories where Claude Desktop stores `config.json` and Chromium
/// session storage (roaming and local).
fn claude_data_dirs() -> Vec<PathBuf> {
    let mut out = vec![];
    if let Some(roaming) = std::env::var_os("APPDATA") {
        out.push(PathBuf::from(roaming).join("Claude"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        out.push(local.join("Claude"));
        let packages = local.join("Packages");
        if let Ok(entries) = std::fs::read_dir(&packages) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with("Claude_") {
                    out.push(e.path().join("LocalCache").join("Roaming").join("Claude"));
                    out.push(e.path().join("LocalCache").join("Local").join("Claude"));
                }
            }
        }
    }
    out
}

/// Clears Claude Desktop auth/session state inside `dir` while preserving `claude_desktop_config.json`
/// and all non-auth keys in `config.json`. Missing files and folders are ignored.
pub fn clear_claude_dir(dir: &std::path::Path) -> std::io::Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let config_path = dir.join("config.json");
    if let Ok(text) = std::fs::read_to_string(&config_path) {
        if let Some(updated) = strip_claude_auth_keys(&text) {
            let tmp = dir.join(".config.json.slopbar-tmp");
            std::fs::write(&tmp, updated)?;
            if let Err(e) = std::fs::rename(&tmp, &config_path) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        }
    }
    // Chromium session & cookie stores only; never touch claude_desktop_config.json or logs.
    for rel in [
        "Network/Cookies",
        "Network/Cookies-journal",
        "Cookies",
        "Cookies-journal",
        "Local Storage",
        "Session Storage",
        "IndexedDB",
        "WebStorage",
    ] {
        let path = dir.join(rel);
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        } else if path.is_file() {
            let _ = std::fs::remove_file(&path);
        }
    }
    Ok(())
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
        for dir in claude_data_dirs() {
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
    fn reads_only_the_account_uuid() {
        assert_eq!(claude_uuid_in(r#"{"oauth:tokenCache":"x","lastKnownAccountUuid":"ab-12"}"#).as_deref(), Some("ab-12"));
        assert_eq!(claude_uuid_in(r#"{"lastKnownAccountUuid":""}"#), None);
        assert_eq!(claude_uuid_in(r#"{"lastKnownAccountUuid":"not a uuid!"}"#), None);
        assert_eq!(claude_uuid_in("{broken"), None);
    }

    #[test]
    fn same_account_marks_desktop_without_drift() {
        let mut list = vec![account(Provider::Claude, "u1:o1", "a@example.invalid", &["Windows"]), account(Provider::Claude, "u2:o2", "b@example.invalid", &[])];
        apply(&mut list, &Apps { claude: Some(Signed::ClaudeAccount("u1".into())), codex: None, codex_elsewhere: false });
        assert!(list[0].desktop && list[0].seats.is_none());
        assert!(!list[1].desktop);
    }

    #[test]
    fn different_accounts_flag_drift_on_both() {
        let mut list = vec![account(Provider::Claude, "u1:o1", "a@example.invalid", &["Windows"]), account(Provider::Claude, "u2:o2", "b@example.invalid", &[])];
        apply(&mut list, &Apps { claude: Some(Signed::ClaudeAccount("u2".into())), codex: None, codex_elsewhere: false });
        assert!(list[1].desktop && !list[0].desktop);
        let d = list[0].seats.clone().unwrap();
        assert_eq!((d.cli.as_deref(), d.desktop.as_deref()), (Some("a@example.invalid"), Some("b@example.invalid")));
        assert_eq!(list[1].seats, list[0].seats);
    }

    #[test]
    fn unknown_desktop_account_flags_the_cli_account() {
        let mut list = vec![account(Provider::Claude, "u1:o1", "a@example.invalid", &["Windows"])];
        apply(&mut list, &Apps { claude: Some(Signed::ClaudeAccount("zz".into())), codex: None, codex_elsewhere: false });
        assert_eq!(list[0].seats.as_ref().unwrap().desktop, None);
    }

    #[test]
    fn codex_app_follows_the_windows_cli() {
        let mut list = vec![account(Provider::Codex, "c1", "a@example.invalid", &["Windows"]), account(Provider::Codex, "c2", "b@example.invalid", &["WSL: Ubuntu"])];
        apply(&mut list, &Apps { claude: None, codex: Some(Signed::SharesCli), codex_elsewhere: false });
        assert!(list[0].desktop && !list[1].desktop);
        assert!(list.iter().all(|a| a.seats.is_none()));
    }

    /// A desktop app on an account SlopBar does not have is told whatever the CLI here: a
    /// computer with no CLI sign-in on Windows (WSL only, or the desktop app only) too.
    #[test]
    fn a_desktop_app_on_an_account_slopbar_does_not_have_is_told_whatever_the_cli() {
        let claude = |uuid: &str| Apps { claude: Some(Signed::ClaudeAccount(uuid.into())), codex: None, codex_elsewhere: false };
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
        apply(&mut list, &Apps { claude: Some(Signed::ClaudeAccount("u1".into())), codex: None, codex_elsewhere: false });
        assert!(list[1].desktop && !list[0].desktop);
        assert!(list.iter().all(|a| a.seats.is_none()));
    }

    #[test]
    fn prefers_the_cli_organization_of_a_shared_account() {
        let mut list = vec![account(Provider::Claude, "u1:o1", "a@example.invalid", &[]), account(Provider::Claude, "u1:o2", "a@example.invalid", &["Windows"])];
        apply(&mut list, &Apps { claude: Some(Signed::ClaudeAccount("u1".into())), codex: None, codex_elsewhere: false });
        assert!(list[1].desktop && !list[0].desktop && list[1].seats.is_none());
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
}
