//! Installation counts. No account, hostname, device ID, event log or retry queue.
//! Only explicit UI activity reaches this module. The reporting choice never roams.
use chrono::{Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::{io::{self, Read, Write}, path::{Path, PathBuf}, sync::{Mutex, atomic::{AtomicBool, Ordering}}, time::Duration};
use tauri::{AppHandle, Manager};

const URL: &str = "https://slopbar-ultra-activity.slopbar-ultra.workers.dev/v1/active";
const STATE: &str = "anonymous-usage.json";
const EXCLUDED: &str = "usage-excluded";
static LOCK: Mutex<()> = Mutex::new(());
static BUSY: AtomicBool = AtomicBool::new(false);

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Local {
    enabled: bool,
    announced: bool,
    last: Option<NaiveDate>,
}
impl Default for Local {
    fn default() -> Self { Self { enabled: true, announced: false, last: None } }
}

fn available(app: &AppHandle) -> Option<PathBuf> {
    if !cfg!(all(windows, feature = "ultra-updates", not(debug_assertions)))
        || crate::settings::isolated()
        || !crate::ultra_release::is_ultra_version(&app.package_info().version.to_string()) {
        return None;
    }
    crate::settings::local_dir()
}

fn excluded(dir: &Path) -> bool {
    std::env::var_os("SLOPBAR_DISABLE_USAGE").is_some() ||
        !matches!(std::fs::symlink_metadata(dir.join(EXCLUDED)), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

fn regular(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && m.len() <= 1024 => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => Err(io::Error::other("unsafe usage state")),
    }
}

fn load(dir: &Path) -> io::Result<Local> {
    let path = dir.join(STATE);
    // A crash before the rename may have interrupted an opt-out. Stay off
    // until the user explicitly chooses again, even if the previous state was on.
    if regular(&path.with_extension("pending"))? {
        return Ok(Local { enabled: false, announced: true, ..Local::default() });
    }
    if !regular(&path)? { return Ok(Local::default()); }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(1025).read_to_end(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

fn save(dir: &Path, state: &Local) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(STATE);
    let pending = path.with_extension("pending");
    if regular(&pending)? {
        // Restoring an explicit choice after an interrupted write. Removing
        // this exact file only occurs while the app's single-writer lock is held.
        std::fs::remove_file(&pending)?;
    }
    let mut file = std::fs::File::create_new(&pending)?;
    file.write_all(&serde_json::to_vec(state)?)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(pending, path)
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status { Unavailable, Excluded, On, Off }

pub fn status(app: &AppHandle, choice: Option<bool>) -> Result<Status, ()> {
    let Some(dir) = available(app) else { return Ok(Status::Unavailable) };
    let _lock = LOCK.lock().map_err(|_| ())?;
    if excluded(&dir) { return Ok(Status::Excluded); }
    let mut local = load(&dir).map_err(|_| ())?;
    if let Some(enabled) = choice {
        local.enabled = enabled;
        local.announced = true;
        save(&dir, &local).map_err(|_| ())?;
    }
    Ok(if local.enabled { Status::On } else { Status::Off })
}

fn claim(dir: &Path, today: NaiveDate) -> Option<String> {
    if excluded(dir) { return None; }
    let mut state = load(dir).ok()?;
    if !state.enabled || !state.announced || state.last.is_some_and(|last| last >= today) { return None; }
    let week = state.last.is_none_or(|last| last.iso_week() != today.iso_week());
    let month = state.last.is_none_or(|last| (last.year(), last.month()) != (today.year(), today.month()));
    // Reserve locally before sending. A lost response must never double count.
    state.last = Some(today);
    save(dir, &state).ok()?;
    Some(format!("{today},{},{}", u8::from(week), u8::from(month)))
}

fn prepare(app: &AppHandle, dir: &Path) -> Option<bool> {
    let _lock = LOCK.lock().ok()?;
    if excluded(dir) { return None; }
    let mut local = load(dir).ok()?;
    if !local.enabled || local.last.is_some_and(|last| last >= Utc::now().date_naive()) { return None; }
    if local.announced { return Some(false); }
    let language = app.state::<crate::app::AppState>().settings.lock().ok()?.language.clone();
    let lang = crate::i18n::resolve(&language);
    crate::notify::notify(app.clone(), crate::i18n::t(&lang, "anonymousTitle", &[]),
        crate::i18n::t(&lang, "anonymousNotice", &[]), Some("general".into()), None).ok()?;
    local.announced = true;
    save(dir, &local).ok()?;
    Some(true)
}

fn report(client: &reqwest::Client, body: String) -> reqwest::RequestBuilder {
    client.post(URL)
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .body(body)
}

pub fn activity(app: &AppHandle) {
    let Some(dir) = available(app) else { return };
    if BUSY.swap(true, Ordering::AcqRel) { return; }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        struct Finish;
        impl Drop for Finish { fn drop(&mut self) { BUSY.store(false, Ordering::Release); } }
        let _reset = Finish;
        let profile = dir.clone();
        let Ok(Some(first)) = tauri::async_runtime::spawn_blocking(move || prepare(&app, &profile)).await else { return };
        if first { tokio::time::sleep(Duration::from_secs(60)).await; }
        let Ok(client) = crate::net::builder().timeout(Duration::from_secs(5))
            .https_only(true).retry(reqwest::retry::never()).redirect(reqwest::redirect::Policy::none()).build() else { return };
        let Ok(Some(body)) = tauri::async_runtime::spawn_blocking(move || {
            let _lock = LOCK.lock().ok()?;
            claim(&dir, Utc::now().date_naive())
        }).await else { return };
        let _ = report(&client, body).send().await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_request_discloses_no_installation_or_version() {
        let client = crate::net::builder().no_proxy().build().unwrap();
        let req = report(&client, "2026-12-27,1,1".into()).build().unwrap();
        assert_eq!(req.method(), reqwest::Method::POST);
        assert_eq!(req.url().scheme(), "https");
        assert_eq!(req.url().host_str(), Some("slopbar-ultra-activity.slopbar-ultra.workers.dev"));
        assert_eq!(req.url().path(), "/v1/active");
        assert!(req.url().query().is_none());
        assert_eq!(req.headers().len(), 1);
        assert_eq!(req.headers()["content-type"], "application/octet-stream");
        assert_eq!(req.body().unwrap().as_bytes().unwrap(), b"2026-12-27,1,1");
    }

    #[test]
    fn only_one_report_per_utc_date_and_calendar_period_start() {
        let dir = std::env::temp_dir().join(format!("slopbar-count-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let send = |date: &str| claim(&dir, date.parse().unwrap());
        let mut local = load(&dir).unwrap();
        assert!(local.enabled);
        assert_eq!(send("2026-12-27"), None);
        local.announced = true;
        save(&dir, &local).unwrap();
        assert_eq!(send("2026-12-27").as_deref(), Some("2026-12-27,1,1"));
        assert_eq!(send("2026-12-27"), None);
        assert_eq!(send("2026-12-26"), None);
        assert_eq!(send("2026-12-28").as_deref(), Some("2026-12-28,1,0"));
        assert_eq!(send("2027-01-01").as_deref(), Some("2027-01-01,0,1"));
        assert_eq!(send("2027-01-02").as_deref(), Some("2027-01-02,0,0"));
        local = load(&dir).unwrap();
        local.enabled = false;
        save(&dir, &local).unwrap();
        assert_eq!(send("2027-01-04"), None);
        local.enabled = true;
        save(&dir, &local).unwrap();
        assert_eq!(send("2027-01-02"), None);
        std::fs::write(dir.join(EXCLUDED), []).unwrap();
        assert_eq!(send("2027-01-04"), None);
        assert_eq!(load(&dir).unwrap(), local);
        std::fs::remove_file(dir.join(EXCLUDED)).unwrap();
        let path = dir.join(STATE);
        std::fs::write(path.with_extension("pending"), b"{").unwrap();
        assert_eq!(send("2027-01-04"), None);
        save(&dir, &local).unwrap();
        std::fs::write(&path, b"broken").unwrap();
        assert_eq!(send("2027-01-04"), None);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
