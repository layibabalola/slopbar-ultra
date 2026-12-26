//! Which accounts are in use on the user's other machines.
//!
//! Neither Anthropic nor OpenAI tells a token where else its account is signed in, so SlopBar
//! learns it two ways:
//!
//! - **Presence records** (opt-in). Every SlopBar keeps one record in a `PresenceStore`: today a
//!   folder the user already syncs (OneDrive, Dropbox, Google Drive, iCloud Drive, Box), as
//!   `<folder>/SlopBar/presence/<machine id>.json`; later, possibly a cloud API (`CloudApi`). The
//!   record lists which accounts the machine has signed in. Accounts appear there only as a unsalted SHA-256 prefix of
//!   `provider|slot id`, which every machine computes the same way; no emails, tokens or
//!   organization names are written. While readings are shared (`Settings::share_readings`) the
//!   record also carries the computer's own weekly use (`load`, see `machine_load`): per provider,
//!   totals in plans and the plan tiers they were on, never an account code or id. Readers take it
//!   leniently: a `load` they
//!   cannot read (another version, a malformed value, a number out of range, nesting too deep) is
//!   dropped, never the record.
//! - **Inference**, for monitored accounts nobody claims: usage that keeps rising while the
//!   account is signed in nowhere SlopBar can see means it is used outside this PC (another
//!   machine, the web or the desktop app).
//!
//! `AccountUsage::active` and `sources` keep meaning *this machine*: switching, the remove guard
//! and the balancer depend on that. Other machines are reported in `remote` only.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::accounts::Provider;
use crate::model::{AccountUsage, RemoteSeat};

/// Presence files live here, under the folder the user picked.
const SUBDIR: [&str; 2] = ["SlopBar", "presence"];
/// A machine counts as live for at least this long after it last wrote.
const MIN_LIVE: i64 = 15 * 60;
/// Machines that stopped writing are shown dimmed ("seen 3h ago") this long.
const SHOW_FOR: i64 = 24 * 3600;
/// Files older than this are ignored altogether.
pub(crate) const IGNORE_AFTER: i64 = 7 * 24 * 3600;
/// A clock this far ahead of ours is not trusted; the file's modification time is used instead,
/// and the record's `load` is dropped.
const SKEW: i64 = 5 * 60;
/// Machine names longer than this are cut (they come from other machines).
const NAME_MAX: usize = 63;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Seat {
    pub p: Provider,
    /// `hash(provider, slot id)`.
    pub h: String,
    #[serde(rename = "where", default)]
    pub where_: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Presence {
    pub v: u32,
    pub machine_id: String,
    pub machine: String,
    pub written_at: DateTime<Utc>,
    pub interval_s: u64,
    #[serde(default)]
    pub seats: Vec<Seat>,
    /// The machine's own weekly use (`machine_load::Load`), while it shares readings. Read from
    /// whatever JSON is there (`lenient_load`): one of another `load.v`, or malformed, is None and
    /// the record stands, so `v` stays 1 and older SlopBars, which ignore it, read the rest.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "lenient_load")]
    pub load: Option<crate::machine_load::Load>,
}

/// A record's `load`, taken as raw JSON (which checks its syntax only) and then read on its own: a
/// number out of range or nesting too deep fails that second read, which drops the load and keeps
/// the record.
fn lenient_load<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<crate::machine_load::Load>, D::Error> {
    let raw = <Box<serde_json::value::RawValue>>::deserialize(d)?;
    Ok(serde_json::from_str::<serde_json::Value>(raw.get()).ok().and_then(|v| crate::machine_load::Load::from_value(&v)))
}

impl Presence {
    /// This record with the machine's load (None: no load, as while readings are not shared).
    pub fn with_load(self, load: Option<crate::machine_load::Load>) -> Presence {
        Presence { load, ..self }
    }
}

/// How another machine's account appears on every machine: the first 32 hex digits of
/// SHA-256(`provider|slot id`). Stable across versions and platforms (unlike `DefaultHasher`).
pub fn hash(provider: Provider, id: &str) -> String {
    let digest = Sha256::digest(format!("{}|{id}", provider.key()).as_bytes());
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

pub fn dir(folder: &Path) -> PathBuf {
    SUBDIR.iter().fold(folder.to_path_buf(), |p, s| p.join(s))
}

/// This installation's id: random, kept in the app's data folder, never derived from the user.
pub fn machine_id() -> Option<String> {
    let path = crate::settings::app_dir()?.join("machine-id");
    if let Ok(id) = std::fs::read_to_string(&path) {
        let id = id.trim();
        if uuid::Uuid::parse_str(id).is_ok() {
            return Some(id.to_string());
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    crate::private_store::write(&path, id.as_bytes()).ok()?;
    Some(id)
}

/// This machine's id and name, read once.
pub fn identity() -> Option<&'static (String, String)> {
    static IDENTITY: std::sync::OnceLock<Option<(String, String)>> = std::sync::OnceLock::new();
    IDENTITY.get_or_init(|| Some((machine_id()?, machine_name()))).as_ref()
}

/// Says this machine has nothing signed in any more: on quit, or when sharing moves elsewhere.
pub fn withdraw(store: &dyn PresenceStore, interval_s: u64) {
    if let Some((id, name)) = identity() {
        let _ = store.clear(id, name, interval_s);
    }
}

/// The computer's name, as other machines will show it.
pub fn machine_name() -> String {
    this_machine().unwrap_or_else(|| "?".into())
}

/// This computer's name, as other machines show it (the one its presence record carries), so
/// the UI can tell it apart from them; None when the system has none.
pub fn this_machine() -> Option<String> {
    let name = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_default();
    clean_name(&name)
}

/// A machine name as shown: one line, without control characters or the invisible ones that would
/// let "DESK-1" with a zero-width space pass for another computer than "DESK-1"
/// (`roster::invisible`), trimmed and bounded.
fn clean_name(name: &str) -> Option<String> {
    let visible: String = name.chars().filter(|c| !c.is_control() && !crate::roster::invisible(*c)).collect();
    let name: String = visible.trim().chars().take(NAME_MAX).collect();
    (!name.is_empty()).then_some(name)
}

// ---------------------------------------------------------------------------------------------
// Storage

/// Where presence records are kept. The reader, staleness rules and UI only see this trait, so a
/// cloud API backend (see `CloudApi` and docs/presence-cloud-backends.md) plugs in beside the
/// synced folder without touching them.
pub trait PresenceStore: Send + Sync {
    /// Every record there, with when the storage last modified it (when it knows).
    fn list(&self) -> std::io::Result<Vec<(Presence, Option<DateTime<Utc>>)>>;
    /// The records a refresh reads: `list`, less what costs a download for nothing where reading
    /// costs one (an rclone process per file). This machine's own file, the one named after `own_id`,
    /// is not read: this machine's record is never used (`peers` and `Recall` leave it out), and only
    /// a forgery puts another machine's record there. On a cloud that lists a content hash this
    /// computer checks, a record listed with the hash of the copy `kept` holds of it is not read
    /// again: that copy is the record. A store whose reads cost no process (a folder) reads every
    /// record and leaves `kept` alone.
    fn others(&self, own_id: &str, kept: &Kept) -> std::io::Result<Vec<(Presence, Option<DateTime<Utc>>)>> {
        let _ = (own_id, kept);
        self.list()
    }
    /// Replaces this machine's record.
    fn write(&self, own: &Presence) -> std::io::Result<()>;
    /// Says this machine has nothing signed in.
    fn clear(&self, machine_id: &str, machine: &str, interval_s: u64) -> std::io::Result<()> {
        self.write(&own(machine_id, machine, interval_s, &[], Utc::now()))
    }
}

/// The records the last read downloaded or kept (`PresenceStore::others`), by file name, each under
/// the content hash it was listed with and its bytes have: what stands in for downloading it again
/// while it is listed with that hash. Every entry's bytes have the hash they are kept under: they
/// were checked against it when downloaded (`rclone::holds`), or `get` gave them back for that same
/// hash. Held between refreshes, in memory only; locked only to look up or replace, never while the
/// storage is read.
#[derive(Debug, Default)]
pub struct Kept(std::sync::Mutex<HashMap<String, (String, Vec<u8>)>>);

/// A record is kept for the next read only up to this size, and at most this many records: one is
/// about 1-2 KB (some 130 bytes per account, and a few hundred for its load), and whoever can write the folder could otherwise
/// have this computer hold `MAX_RECORD` bytes between refreshes for every file they put there. Any
/// other record is downloaded at every read, as every record was.
const KEEP_BYTES: usize = 16 * 1024;
const KEEP_RECORDS: usize = 64;

impl Kept {
    /// The bytes kept of the file `name`, when it is listed with this hash and size.
    pub fn get(&self, name: &str, size: u64, hash: &str) -> Option<Vec<u8>> {
        let kept = self.0.lock().unwrap_or_else(|e| e.into_inner());
        kept.get(name).filter(|(h, bytes)| h == hash && bytes.len() as u64 == size).map(|(_, bytes)| bytes.clone())
    }

    /// What the latest read had the bytes of (name, the hash they have, bytes), in place of what was
    /// kept, up to `KEEP_RECORDS` of at most `KEEP_BYTES`: a file it did not list or read is
    /// forgotten.
    pub fn replace(&self, files: Vec<(String, String, Vec<u8>)>) {
        let kept = files.into_iter().filter(|(_, _, bytes)| bytes.len() <= KEEP_BYTES).take(KEEP_RECORDS);
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = kept.map(|(name, hash, bytes)| (name, (hash, bytes))).collect();
    }
}

/// The store the settings choose, if sharing is on.
pub fn store(settings: &crate::settings::Settings) -> Option<Box<dyn PresenceStore>> {
    if let Some(remote) = &settings.presence_remote {
        // A chosen remote never falls back to a folder: rclone missing means no sharing.
        return crate::rclone::Rclone::open(remote).map(|s| Box::new(s) as Box<dyn PresenceStore>);
    }
    settings.presence_folder.as_ref().map(|f| Box::new(SyncedFolder(PathBuf::from(f))) as Box<dyn PresenceStore>)
}

/// A folder a sync client (OneDrive, Dropbox, Google Drive…) mirrors between machines: records are
/// plain files in `<folder>/SlopBar/presence/`, one per machine.
pub struct SyncedFolder(pub PathBuf);

impl PresenceStore for SyncedFolder {
    fn list(&self) -> std::io::Result<Vec<(Presence, Option<DateTime<Utc>>)>> {
        let entries = match std::fs::read_dir(dir(&self.0)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e),
        };
        Ok(entries
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                if path.extension().and_then(|x| x.to_str()) != Some("json") {
                    return None;
                }
                let meta = e.metadata().ok()?;
                // Presence files are small; anything large is not one.
                if meta.len() > 256 * 1024 {
                    return None;
                }
                let presence: Presence = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
                Some((presence, meta.modified().ok().map(DateTime::<Utc>::from)))
            })
            .collect())
    }

    /// Atomic (temp file and rename), so a sync client never uploads half a file.
    fn write(&self, presence: &Presence) -> std::io::Result<()> {
        if !self.0.is_dir() {
            return Err(std::io::Error::other("presence folder missing"));
        }
        let safe: String = presence.machine_id.chars().filter(|c| c.is_ascii_hexdigit() || *c == '-').collect();
        let bytes = serde_json::to_vec_pretty(presence)?;
        crate::private_store::write(&dir(&self.0).join(format!("{safe}.json")), &bytes)
    }
}

/// A cloud provider's own API, for machines without its sync client. Each would keep the records
/// in an app-private folder only (Dropbox App folder, Google Drive `appDataFolder`, OneDrive
/// `approot`), with its OAuth tokens in DPAPI storage (`private_store::save_secret`), never in
/// settings.json. None is configured yet: each needs an app registered by the owner (see
/// docs/presence-cloud-backends.md), so for now every call reports `not_configured`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub enum CloudProvider {
    Dropbox,
    GoogleDrive,
    OneDrive,
}

#[allow(dead_code)] // Selectable once an app is registered for the provider.
pub struct CloudApi(pub CloudProvider);

#[allow(dead_code)]
impl CloudApi {
    /// The OAuth client id registered for this provider; none is, yet.
    fn client_id(&self) -> Option<&'static str> {
        None
    }

    fn not_configured(&self) -> std::io::Error {
        std::io::Error::other("not_configured")
    }
}

impl PresenceStore for CloudApi {
    fn list(&self) -> std::io::Result<Vec<(Presence, Option<DateTime<Utc>>)>> {
        self.client_id().map(|_| vec![]).ok_or_else(|| self.not_configured())
    }

    fn write(&self, _own: &Presence) -> std::io::Result<()> {
        self.client_id().map(|_| ()).ok_or_else(|| self.not_configured())
    }
}

/// A folder a sync client keeps the same on every machine.
#[derive(Debug, Clone, Serialize)]
pub struct SyncFolder {
    /// The provider, as Settings shows it.
    pub name: &'static str,
    pub path: String,
}

/// Every sync-client folder on this machine that SlopBar can offer.
pub fn sync_folders() -> Vec<SyncFolder> {
    let home = dirs::home_dir();
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let mut candidates: Vec<(&'static str, PathBuf)> = vec![];
    // OneDrive: personal and work accounts each have their own folder.
    for var in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        candidates.extend(env(var).map(|p| ("OneDrive", p)));
    }
    // Dropbox records where its folders are; ~/Dropbox is only the default.
    for base in [dirs::config_dir(), dirs::data_local_dir()].into_iter().flatten() {
        let info = std::fs::read_to_string(base.join("Dropbox").join("info.json")).unwrap_or_default();
        candidates.extend(dropbox_paths(&info).into_iter().map(|p| ("Dropbox", p)));
    }
    candidates.extend(home.as_ref().map(|h| ("Dropbox", h.join("Dropbox"))));
    // Google Drive for desktop: "My Drive" on its virtual drive (often G:), and folders it mirrors.
    for letter in 'D'..='Z' {
        candidates.push(("Google Drive", PathBuf::from(format!("{letter}:\\My Drive"))));
    }
    candidates.extend(home.as_ref().map(|h| ("Google Drive", h.join("My Drive"))));
    if let Some(local) = dirs::data_local_dir() {
        let config = std::fs::read(local.join("Google").join("DriveFS").join("root_preference_sqlite.db")).unwrap_or_default();
        candidates.extend(paths_in(&config).into_iter().map(|p| ("Google Drive", p)));
    }
    candidates.extend(home.as_ref().map(|h| ("iCloud Drive", h.join("iCloudDrive"))));
    candidates.extend(home.as_ref().map(|h| ("Box", h.join("Box"))));

    let mut out: Vec<SyncFolder> = vec![];
    for (name, path) in candidates {
        if !path.is_dir() {
            continue;
        }
        let path = path.to_string_lossy().trim_end_matches('\\').to_string();
        if !out.iter().any(|f| f.path.eq_ignore_ascii_case(&path)) {
            out.push(SyncFolder { name, path });
        }
    }
    out
}

/// The folders Dropbox's info.json names (`{"personal": {"path": …}, "business": {…}}`).
fn dropbox_paths(info: &str) -> Vec<PathBuf> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(info) else { return vec![] };
    v.as_object()
        .into_iter()
        .flat_map(|o| o.values())
        .filter_map(|account| account["path"].as_str().map(PathBuf::from))
        .collect()
}

/// Absolute Windows folder paths spelled out in a binary config file (Google Drive keeps its
/// mirrored folders in SQLite); only ones that exist are offered later.
fn paths_in(bytes: &[u8]) -> Vec<PathBuf> {
    let text = String::from_utf8_lossy(bytes);
    let mut out = vec![];
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i + 3 < chars.len() {
        if chars[i].is_ascii_alphabetic() && chars[i + 1] == ':' && chars[i + 2] == '\\' && (i == 0 || !chars[i - 1].is_ascii_alphanumeric()) {
            let end = (i..chars.len()).find(|&j| chars[j].is_control() || chars[j] == '\u{fffd}' || chars[j] == '"').unwrap_or(chars.len());
            let path: String = chars[i..end].iter().collect();
            if path.len() > 3 && path.len() < 260 {
                out.push(PathBuf::from(path.trim_end()));
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// What this machine says about itself. Logins SlopBar could only identify by token
/// (`token:` slot ids) are left out: their id would change with the token.
pub fn own(machine_id: &str, machine: &str, interval_s: u64, accounts: &[AccountUsage], now: DateTime<Utc>) -> Presence {
    let mut seats: Vec<Seat> = accounts
        .iter()
        .filter(|a| (a.active || a.desktop) && !a.id.starts_with("token:"))
        .map(|a| {
            // The desktop app is a place like the CLI's sources ("Windows", "WSL: Ubuntu"), so
            // older SlopBars show it without knowing about it.
            let mut where_ = if a.active { a.sources.clone() } else { vec![] };
            if a.desktop {
                where_.push(crate::desktop_apps::PLACE.into());
            }
            Seat { p: a.provider, h: hash(a.provider, &a.id), where_ }
        })
        .collect();
    seats.sort_by(|a, b| (a.p.key(), &a.h).cmp(&(b.p.key(), &b.h)));
    Presence { v: 1, machine_id: machine_id.into(), machine: machine.into(), written_at: now, interval_s, seats, load: None }
}

/// Another machine, as of its newest file.
#[derive(Debug, Clone)]
pub struct Peer {
    pub machine_id: String,
    pub machine: String,
    pub seen_at: DateTime<Utc>,
    pub live: bool,
    pub seats: Vec<Seat>,
    /// Its newest record's `load`, unless that record was written more than `SKEW` ahead of this
    /// machine's clock. None says nothing about its use (`machine_load::Peers`).
    pub load: Option<crate::machine_load::Load>,
}

/// Every other machine in `store` that wrote within the last week (the refresh lists the store
/// itself, to tell a failed read apart from an empty folder).
#[cfg(test)]
pub fn read(store: &dyn PresenceStore, own_id: &str, now: DateTime<Utc>) -> Vec<Peer> {
    peers(store.list().unwrap_or_default(), own_id, now)
}

/// When a record was written, as far as this machine trusts it. A clock running ahead would keep
/// a dead machine "live" forever: the file's own modification time is trusted then, and never a
/// moment after now.
fn seen(presence: &Presence, modified: Option<DateTime<Utc>>, now: DateTime<Utc>) -> DateTime<Utc> {
    if ahead(presence, now) {
        modified.unwrap_or(now - Duration::seconds(IGNORE_AFTER + 1)).min(now)
    } else {
        presence.written_at.min(now)
    }
}

/// Written by a clock more than `SKEW` ahead of this machine's.
fn ahead(presence: &Presence, now: DateTime<Utc>) -> bool {
    presence.written_at > now + Duration::seconds(SKEW)
}

/// The record's `load`, unless its clock runs ahead: a load is dated by that clock, so one from the
/// future could stand for this week long after the machine stopped writing.
fn trusted_load(presence: &Presence, now: DateTime<Utc>) -> Option<crate::machine_load::Load> {
    if ahead(presence, now) { None } else { presence.load.clone() }
}

/// How long after writing a record its machine counts as live.
fn live_for(presence: &Presence) -> i64 {
    (presence.interval_s.min(24 * 3600) as i64 * 3).max(MIN_LIVE)
}

/// Another machine's record, as opposed to junk or this machine's own.
fn of_peer(presence: &Presence, own_id: &str) -> bool {
    presence.v == 1 && !presence.machine_id.is_empty() && presence.machine_id != own_id
}

/// Sync clients leave conflict copies ("<id> (1).json", "<id>-LAPTOP.json"), so records are
/// grouped by the machine id inside them and the newest wins.
pub fn peers(files: impl IntoIterator<Item = (Presence, Option<DateTime<Utc>>)>, own_id: &str, now: DateTime<Utc>) -> Vec<Peer> {
    let mut newest: HashMap<String, (Presence, DateTime<Utc>)> = HashMap::new();
    for (presence, modified) in files {
        if !of_peer(&presence, own_id) {
            continue;
        }
        let seen = seen(&presence, modified, now);
        match newest.get(&presence.machine_id) {
            Some((_, at)) if *at >= seen => {}
            _ => {
                newest.insert(presence.machine_id.clone(), (presence, seen));
            }
        }
    }
    let mut out: Vec<Peer> = newest
        .into_values()
        .filter_map(|(p, seen)| {
            let age = (now - seen).num_seconds();
            if age > IGNORE_AFTER {
                return None;
            }
            Some(Peer {
                load: trusted_load(&p, now),
                machine: clean_name(&p.machine).unwrap_or_else(|| "?".into()),
                seen_at: seen,
                live: age <= live_for(&p),
                machine_id: p.machine_id,
                seats: p.seats,
            })
        })
        .collect();
    out.sort_by(|a, b| a.machine.cmp(&b.machine));
    out
}

/// Each other machine's record as last read, so that one read missing it does not make the machine
/// vanish for a refresh. A read misses a record when its machine is replacing the file at that
/// moment (earlier SlopBars uploaded a temporary file and moved it over the record, and rclone
/// deletes the record before such a move), when a sync client is mid-update, or when the listing
/// fails. A remembered record fills in only for a machine the read brought nothing of,
/// and only while it is live by the time it was read with, so nothing is shown longer than a read
/// would have shown it; whatever a read brings of a machine (a clean quit's empty record too)
/// replaces it. Remembered records keep what accounts show; alarms come from what was read
/// (`apply`).
#[derive(Debug, Default)]
pub struct Recall {
    /// The place the records were read from (`sharing::Place::same_location`).
    place: Option<crate::sharing::Place>,
    /// By machine id, with `written_at` replaced by when this machine trusted it was written
    /// (`seen`), so a clock running ahead cannot keep it live once its file is gone.
    records: HashMap<String, Presence>,
}

impl Recall {
    /// The records to work out every peer from: those `read` from `place` now (None when the
    /// listing failed), and the remembered record of each machine the read brought nothing of,
    /// while it is still live.
    pub fn fill(&mut self, place: &crate::sharing::Place, read: Option<&[(Presence, Option<DateTime<Utc>>)]>, own_id: &str, now: DateTime<Utc>) -> Vec<(Presence, Option<DateTime<Utc>>)> {
        if !self.place.as_ref().is_some_and(|p| p.same_location(place)) {
            self.records.clear();
            self.place = Some(place.clone());
        }
        let read = read.unwrap_or_default();
        // The newest of each machine the read brought (sync clients leave conflict copies).
        let mut brought: HashMap<&str, Presence> = HashMap::new();
        for (presence, modified) in read.iter().filter(|(p, _)| of_peer(p, own_id)) {
            let at = seen(presence, *modified, now);
            if brought.get(presence.machine_id.as_str()).is_none_or(|kept| at > kept.written_at) {
                // Its time replaced, a record from a clock running ahead no longer looks it: its load
                // goes now, as `peers` would drop it.
                brought.insert(&presence.machine_id, Presence { written_at: at, load: trusted_load(presence, now), ..presence.clone() });
            }
        }
        let missed: Vec<(Presence, Option<DateTime<Utc>>)> = self.records.iter()
            .filter(|(id, kept)| !brought.contains_key(id.as_str()) && (now - kept.written_at).num_seconds() <= live_for(kept))
            .map(|(_, kept)| (kept.clone(), None))
            .collect();
        for (id, presence) in brought {
            self.records.insert(id.to_string(), presence);
        }
        self.records.retain(|_, kept| (now - kept.written_at).num_seconds() <= live_for(kept));
        read.iter().cloned().chain(missed).collect()
    }
}

/// Fills each account's `remote` and `overlap` from a read: `remote` from every machine, remembered
/// ones included (`Recall`); `overlap`, which raises notifications and Health warnings, from the
/// machines the read itself `found` only, as before there was a memory.
pub fn apply(accounts: &mut [AccountUsage], found: &[Peer], every: &[Peer], me: &str, now: DateTime<Utc>) {
    attach(accounts, found, now);
    overlap(accounts, me);
    attach(accounts, every, now);
}

/// Fills each account's `remote` from the other machines' files: live ones, and ones that
/// stopped writing within the last day (dimmed).
pub fn attach(accounts: &mut [AccountUsage], peers: &[Peer], now: DateTime<Utc>) {
    for a in accounts.iter_mut() {
        let h = hash(a.provider, &a.id);
        a.remote = peers
            .iter()
            .filter(|p| p.live || (now - p.seen_at).num_seconds() <= SHOW_FOR)
            .filter_map(|p| {
                let seat = p.seats.iter().find(|s| s.p == a.provider && s.h == h)?;
                Some(RemoteSeat {
                    machine: p.machine.clone(),
                    where_: seat.where_.iter().filter_map(|w| clean_name(w)).take(8).collect(),
                    seen_at: p.seen_at,
                    live: p.live,
                })
            })
            .collect();
    }
}

/// Fills each account's `overlap`: the machines it is in use on at once, when there are two or
/// more. Here counts when it is the account signed in on this machine (`me` names it); another
/// machine counts only while live, so one that shut down or stopped writing drops out by the same
/// expiry as everywhere else (`peers`). Names are compared without case, so a second install on
/// a machine with the same name is not a second machine.
pub fn overlap(accounts: &mut [AccountUsage], me: &str) {
    for a in accounts.iter_mut() {
        let mut names: Vec<String> = vec![];
        let mut add = |n: &str| {
            if !n.is_empty() && !names.iter().any(|m| m.eq_ignore_ascii_case(n)) {
                names.push(n.to_string());
            }
        };
        // The desktop app here draws on the account like the CLI does.
        if a.active || a.desktop {
            add(me);
        }
        let mut live: Vec<&str> = a.remote.iter().filter(|r| r.live).map(|r| r.machine.as_str()).collect();
        live.sort_unstable();
        for n in live {
            add(n);
        }
        a.overlap = if names.len() > 1 { names } else { vec![] };
    }
}

// ---------------------------------------------------------------------------------------------
// Inference: used outside this PC

/// What the last fresh reading of one account looked like.
#[derive(Debug, Clone, Default)]
pub struct Track {
    fetched_at: Option<DateTime<Utc>>,
    /// (window kind, reset time, percent used)
    windows: Vec<(String, Option<DateTime<Utc>>, f64)>,
    /// Whether the account was unclaimed (not in use here or on a live peer) when read.
    unclaimed: bool,
    last_rise: Option<DateTime<Utc>>,
}

pub type Tracks = HashMap<(Provider, String), Track>;

/// What counts as a surge: a weekly window rising by `min_rise` points or more between two
/// fresh readings at most `max_gap` apart. Weekly windows move slowly, so a few points in one
/// refresh is real work being done somewhere, not rounding.
#[derive(Debug, Clone, Copy)]
pub struct Surge {
    pub min_rise: f64,
    pub max_gap: Duration,
}

/// Flags monitored accounts that nobody SlopBar can see is using, yet whose usage rose between
/// two consecutive fresh readings of the same window (same reset time) by at least one point.
/// The flag clears once `hold` passes without another rise. Returns the accounts whose weekly
/// window surged (see `Surge`) in this reading, for `unexpected`.
pub fn infer(tracks: &mut Tracks, accounts: &mut [AccountUsage], hold: Duration, surge: Surge, now: DateTime<Utc>) -> Vec<(Provider, String)> {
    tracks.retain(|(p, id), _| accounts.iter().any(|a| a.provider == *p && a.id == *id));
    let mut surged = vec![];
    for a in accounts.iter_mut() {
        let unclaimed = a.monitor_connected && !a.active && !a.desktop && !a.remote.iter().any(|r| r.live);
        let track = tracks.entry((a.provider, a.id.clone())).or_default();
        let fresh = !a.stale && a.error.is_none() && a.monitor_error.is_none() && a.fetched_at.is_some();
        if fresh && a.fetched_at != track.fetched_at {
            let rise = |w: &crate::model::UsageWindow| {
                track.windows.iter().find_map(|(kind, resets, before)| {
                    (*kind == w.kind && resets.is_some() && *resets == w.resets_at).then(|| w.used_percent - before)
                })
            };
            let comparable = unclaimed && track.unclaimed;
            let rose = comparable && a.windows.iter().any(|w| rise(w).is_some_and(|r| r >= 1.0));
            let close = match (track.fetched_at, a.fetched_at) {
                (Some(before), Some(after)) => after - before <= surge.max_gap,
                _ => false,
            };
            if comparable && close && a.windows.iter().any(|w| w.kind.starts_with("weekly") && rise(w).is_some_and(|r| r >= surge.min_rise)) {
                surged.push((a.provider, a.id.clone()));
            }
            if rose {
                track.last_rise = a.fetched_at;
            }
            track.fetched_at = a.fetched_at;
            track.windows = a.windows.iter().map(|w| (w.kind.clone(), w.resets_at, w.used_percent)).collect();
            track.unclaimed = unclaimed;
        } else if !fresh {
            // A failed reading breaks the chain: the next fresh one has nothing to compare with.
            track.windows.clear();
        } else if !unclaimed {
            track.unclaimed = false;
        }
        if !unclaimed {
            track.last_rise = None;
        }
        a.used_outside = track.last_rise.is_some_and(|t| now - t <= hold);
    }
    surged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::UsageWindow;
    use crate::test_support::TempDir;

    fn at(minutes: i64) -> DateTime<Utc> {
        // Real time: `PresenceStore::clear` stamps records with the clock.
        static BASE: std::sync::OnceLock<DateTime<Utc>> = std::sync::OnceLock::new();
        *BASE.get_or_init(Utc::now) + Duration::minutes(minutes)
    }

    fn account(id: &str, active: bool) -> AccountUsage {
        AccountUsage {
            id: id.into(),
            provider: Provider::Claude,
            email: Some(format!("{id}@example.invalid")),
            alias: None,
            plan: Some("max".into()),
            org: Some("Synthetic Org".into()),
            active,
            sources: if active { vec!["Windows".into(), "WSL: Ubuntu".into()] } else { vec![] },
            windows: vec![],
            credits: None,
            resets: vec![],
            error: None,
            monitor_error: None,
            stale: false,
            fetched_at: None,
            monitor_connected: true,
            monitor_ends_at: None,
            monitor_renewal: None,
            billing: Default::default(),
            remote: vec![], overlap: vec![], shared: None, covered_by: None,
            used_outside: false,
            runs_out_at: None, unexpected: None, cli_rejected: false, cli_access_expired: false, cli_ends_at: None, cli_renewal: None, extra_usage: None, leased: None, desktop: false, seats: None, resets_withheld: false, resets_read_at: None, room_to_share: false,
        }
    }

    fn file(id: &str, machine: &str, written: DateTime<Utc>, seats: Vec<Seat>) -> Presence {
        Presence { v: 1, machine_id: id.into(), machine: machine.into(), written_at: written, interval_s: 300, seats, load: None }
    }

    fn seat(id: &str) -> Seat {
        Seat { p: Provider::Claude, h: hash(Provider::Claude, id), where_: vec!["Windows".into()] }
    }

    #[test]
    fn hashing_is_stable_and_provider_specific() {
        // Fixed vector (printf "claude|synthetic-account:synthetic-org" | sha256sum): every machine
        // and every future version must compute the same value.
        assert_eq!(hash(Provider::Claude, "synthetic-account:synthetic-org"), "95ebf9717011b553004c8c1c6a6241f1");
        assert_eq!(hash(Provider::Claude, "a").len(), 32);
        assert_ne!(hash(Provider::Claude, "a"), hash(Provider::Codex, "a"));
    }

    #[test]
    fn conflict_copies_resolve_to_the_newest_and_own_file_is_ignored() {
        let now = at(0);
        let peers = peers(
            [
                (file("peer", "LAPTOP-2", at(-30), vec![seat("old")]), None),
                (file("peer", "LAPTOP-2", at(-2), vec![seat("new")]), None),
                (file("peer", "LAPTOP-2", at(-10), vec![seat("mid")]), None),
                (file("me", "DESK-1", at(-1), vec![seat("new")]), None),
            ],
            "me",
            now,
        );
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].seats, vec![seat("new")]);
        assert!(peers[0].live);
    }

    #[test]
    fn staleness_windows() {
        let now = at(0);
        let list = peers(
            [
                (file("a", "A", at(-14), vec![]), None),          // within 15 min floor
                (file("b", "B", at(-16), vec![]), None),          // past 3 × 5 min and 15 min
                (Presence { interval_s: 1800, ..file("c", "C", at(-80), vec![]) }, None), // 3 × 30 min
                (file("d", "D", at(-6 * 24 * 60), vec![]), None), // kept, not live
                (file("e", "E", at(-8 * 24 * 60), vec![]), None), // ignored
            ],
            "me",
            now,
        );
        let live: HashMap<_, _> = list.iter().map(|p| (p.machine.as_str(), p.live)).collect();
        assert_eq!(live, HashMap::from([("A", true), ("B", false), ("C", true), ("D", false)]));

        let mut accounts = vec![account("x", false)];
        let shown = |minutes: i64| {
            let mut accounts = accounts.clone();
            let p = peers([(file("p", "P", at(-minutes), vec![seat("x")]), None)], "me", now);
            attach(&mut accounts, &p, now);
            accounts[0].remote.first().map(|r| r.live)
        };
        assert_eq!(shown(5), Some(true));
        assert_eq!(shown(3 * 60), Some(false), "dimmed: seen 3h ago");
        assert_eq!(shown(25 * 60), None, "older than a day is not shown");
        attach(&mut accounts, &[], now);
        assert!(accounts[0].remote.is_empty());
    }

    type Read = Vec<(Presence, Option<DateTime<Utc>>)>;

    /// What an account shows after a read through `recall`: (machine, live) of each remote seat.
    fn through(recall: &mut Recall, place: &crate::sharing::Place, read: Option<Read>, now: DateTime<Utc>) -> Vec<(String, bool)> {
        let mut accounts = vec![account("x", false)];
        attach(&mut accounts, &peers(recall.fill(place, read.as_deref(), "me", now), "me", now), now);
        accounts[0].remote.iter().map(|r| (r.machine.clone(), r.live)).collect()
    }

    fn remote(name: &str) -> crate::sharing::Place {
        crate::sharing::Place { remote: Some(name.into()), ..Default::default() }
    }

    fn laptop(written: i64, seats: Vec<Seat>) -> (Presence, Option<DateTime<Utc>>) {
        (file("b", "LAPTOP-2", at(written), seats), None)
    }

    #[test]
    fn a_record_one_read_misses_counts_while_it_is_live() {
        let (mut recall, place) = (Recall::default(), remote("cloud"));
        let live = || vec![("LAPTOP-2".to_string(), true)];
        assert_eq!(through(&mut recall, &place, Some(vec![laptop(0, vec![seat("x")])]), at(0)), live());
        // LAPTOP-2 was replacing its file while this read listed the folder.
        assert_eq!(through(&mut recall, &place, Some(vec![]), at(5)), live(), "still in use there");
        assert_eq!(through(&mut recall, &place, None, at(10)), live(), "a failed listing as well");
        assert_eq!(through(&mut recall, &place, Some(vec![laptop(11, vec![seat("x")])]), at(11)), live());
        // Live for 15 minutes after it last wrote, like a record that was read; then forgotten, not
        // shown dimmed, since nothing says its file is still there.
        assert_eq!(through(&mut recall, &place, Some(vec![]), at(26)), live());
        assert!(through(&mut recall, &place, Some(vec![]), at(27)).is_empty());
        assert!(recall.records.is_empty());
    }

    #[test]
    fn whatever_a_read_brings_of_a_machine_replaces_the_remembered_record() {
        let (mut recall, place) = (Recall::default(), remote("cloud"));
        through(&mut recall, &place, Some(vec![laptop(0, vec![seat("x")])]), at(0));
        // A clean quit empties the record: the account is in use nowhere, and stays so on a miss.
        assert!(through(&mut recall, &place, Some(vec![laptop(2, vec![])]), at(2)).is_empty());
        assert!(through(&mut recall, &place, Some(vec![]), at(4)).is_empty());
        // Even when the machine's clock stepped back: what the read brought is what it says now.
        through(&mut recall, &place, Some(vec![laptop(6, vec![seat("x")])]), at(6));
        assert!(through(&mut recall, &place, Some(vec![laptop(3, vec![])]), at(8)).is_empty());
        // Of several copies one read brings (a sync client's conflict copies), the newest.
        let copies = vec![laptop(9, vec![seat("x")]), laptop(1, vec![])];
        assert_eq!(through(&mut recall, &place, Some(copies), at(10)), [("LAPTOP-2".to_string(), true)]);
    }

    #[test]
    fn a_clock_running_ahead_is_remembered_by_when_the_file_changed() {
        let (mut recall, place) = (Recall::default(), remote("cloud"));
        // Written by a clock 10 minutes ahead: the file's own time decides, as in `peers`.
        let ahead = (file("b", "LAPTOP-2", at(10), vec![seat("x")]), Some(at(0)));
        assert_eq!(through(&mut recall, &place, Some(vec![ahead]), at(0)), [("LAPTOP-2".to_string(), true)]);
        assert_eq!(through(&mut recall, &place, Some(vec![]), at(15)), [("LAPTOP-2".to_string(), true)]);
        // Its own `written_at` would no longer look ahead now, and would keep it live until 25.
        assert!(through(&mut recall, &place, Some(vec![]), at(16)).is_empty());
    }

    #[test]
    fn remembered_records_stay_with_their_place_and_skip_this_machine() {
        let mut recall = Recall::default();
        through(&mut recall, &remote("cloud"), Some(vec![laptop(0, vec![seat("x")])]), at(0));
        assert!(through(&mut recall, &remote("other"), Some(vec![]), at(1)).is_empty(), "sharing moved: nothing from the old place");
        assert!(through(&mut recall, &remote("cloud"), Some(vec![]), at(2)).is_empty(), "nor when it moves back");
        let mut recall = Recall::default();
        let place = remote("cloud");
        through(&mut recall, &place, Some(vec![(file("me", "DESK-1", at(0), vec![seat("x")]), None)]), at(0));
        assert!(recall.records.is_empty(), "this machine's own record is not a peer");
        // Roster on or off is the same place.
        let mut recall = Recall::default();
        through(&mut recall, &place, Some(vec![laptop(0, vec![seat("x")])]), at(0));
        let with_roster = crate::sharing::Place { roster: true, ..place.clone() };
        assert_eq!(through(&mut recall, &with_roster, Some(vec![]), at(1)), [("LAPTOP-2".to_string(), true)]);
    }

    #[test]
    fn remembered_records_keep_what_accounts_show_but_raise_no_overlap() {
        let (mut recall, place) = (Recall::default(), remote("cloud"));
        let mut accounts = vec![account("x", true)];
        let read = |recall: &mut Recall, accounts: &mut Vec<AccountUsage>, files: Read, now| {
            let found = peers(files.clone(), "me", now);
            let every = peers(recall.fill(&place, Some(&files), "me", now), "me", now);
            apply(accounts, &found, &every, "DESK-1", now);
        };
        read(&mut recall, &mut accounts, vec![laptop(0, vec![seat("x")])], at(0));
        assert_eq!(accounts[0].overlap, ["DESK-1", "LAPTOP-2"], "in use here and there at once");
        // The next read misses LAPTOP-2: the account still shows it, but an overlap is only ever
        // what was read, so a notification never settles on a record that may be out of date.
        read(&mut recall, &mut accounts, vec![], at(5));
        assert_eq!(accounts[0].remote.iter().map(|r| r.machine.as_str()).collect::<Vec<_>>(), ["LAPTOP-2"]);
        assert!(accounts[0].overlap.is_empty());
    }

    #[test]
    fn future_timestamps_are_clamped() {
        let now = at(0);
        // Slightly ahead: treated as now.
        let p = peers([(file("a", "A", at(3), vec![]), None)], "me", now);
        assert_eq!(p[0].seen_at, now);
        // Far ahead: the file's modification time decides, so a dead machine goes stale.
        let p = peers([(file("a", "A", at(600), vec![]), Some(at(-120)))], "me", now);
        assert_eq!(p[0].seen_at, at(-120));
        assert!(!p[0].live);
        let p = peers([(file("a", "A", at(600), vec![]), None)], "me", now);
        assert!(p.is_empty(), "no trustworthy time at all");
    }

    #[test]
    fn writes_only_hashes_and_round_trips_through_the_folder() {
        let dir_ = TempDir::new();
        let store = SyncedFolder(dir_.0.clone());
        let now = at(0);
        let mut accounts = vec![account("synthetic-user:synthetic-org", true), account("token:abcdef", true), account("idle", false)];
        accounts[0].email = Some("someone@example.invalid".into());
        let mine = own("11111111-1111-4111-8111-111111111111", "DESK-1", 300, &accounts, now);
        assert_eq!(mine.seats.len(), 1, "token: logins and idle accounts are left out");
        store.write(&mine).unwrap();
        let other = own("22222222-2222-4222-8222-222222222222", "LAPTOP-2", 300, &accounts, now);
        store.write(&other).unwrap();
        // A sync client's conflict copy of the other machine, older.
        let stale = Presence { written_at: at(-60), seats: vec![], ..other.clone() };
        std::fs::write(dir(&dir_.0).join("22222222-2222-4222-8222-222222222222 (1).json"), serde_json::to_vec(&stale).unwrap()).unwrap();

        for entry in std::fs::read_dir(dir(&dir_.0)).unwrap() {
            let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            assert!(!text.contains('@'), "no emails: {text}");
            assert!(!text.contains("synthetic-user") && !text.contains("Synthetic Org") && !text.contains("abcdef"), "{text}");
        }

        let peers = read(&store, &mine.machine_id, now);
        assert_eq!(peers.len(), 1);
        let mut idle = vec![account("synthetic-user:synthetic-org", false)];
        attach(&mut idle, &peers, now);
        assert_eq!(idle[0].remote.len(), 1);
        assert_eq!(idle[0].remote[0].machine, "LAPTOP-2");
        assert_eq!(idle[0].remote[0].where_, vec!["Windows", "WSL: Ubuntu"]);
        assert!(idle[0].remote[0].live);
        assert!(!idle[0].active, "another machine never makes an account active here");

        // A clean quit empties the seats.
        store.clear(&other.machine_id, "LAPTOP-2", 300).unwrap();
        let peers = read(&store, &mine.machine_id, now + Duration::minutes(1));
        attach(&mut idle, &peers, now);
        assert!(idle[0].remote.is_empty());
    }

    /// A folder costs no process per file: a refresh reads every record there, this machine's own
    /// too (`peers` leaves it out), and keeps nothing.
    #[test]
    fn a_folder_reads_every_record_for_a_refresh() {
        let dir_ = TempDir::new();
        let store = SyncedFolder(dir_.0.clone());
        let now = at(0);
        let (me, other) = ("11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222");
        store.write(&file(me, "DESK-1", now, vec![seat("x")])).unwrap();
        store.write(&file(other, "LAPTOP-2", now, vec![seat("x")])).unwrap();
        let kept = Kept::default();
        let read = store.others(me, &kept).unwrap();
        assert_eq!(read.len(), 2);
        assert_eq!(peers(read, me, now).iter().map(|p| p.machine.as_str()).collect::<Vec<_>>(), ["LAPTOP-2"]);
        assert_eq!(format!("{kept:?}"), format!("{:?}", Kept::default()), "nothing kept");
    }

    /// What a read kept stands in for a file only at the hash and size it was kept under; each read
    /// replaces what was kept.
    #[test]
    fn kept_bytes_stand_in_only_at_their_hash_and_size() {
        let kept = Kept::default();
        kept.replace(vec![("a.json".into(), "dropbox:aa".into(), b"{}".to_vec()), ("b.json".into(), "dropbox:bb".into(), b"[1]".to_vec())]);
        assert_eq!(kept.get("a.json", 2, "dropbox:aa"), Some(b"{}".to_vec()));
        assert_eq!(kept.get("a.json", 3, "dropbox:aa"), None, "another size");
        assert_eq!(kept.get("a.json", 2, "dropbox:ab"), None, "another hash");
        assert_eq!(kept.get("c.json", 2, "dropbox:aa"), None, "another name");
        kept.replace(vec![("a.json".into(), "dropbox:ab".into(), b"{ }".to_vec())]);
        assert_eq!((kept.get("a.json", 2, "dropbox:aa"), kept.get("b.json", 3, "dropbox:bb")), (None, None));
        assert_eq!(kept.get("a.json", 3, "dropbox:ab"), Some(b"{ }".to_vec()));
        // Bounded, whatever the folder holds: records up to KEEP_BYTES...
        let big = vec![b' '; KEEP_BYTES + 1];
        kept.replace(vec![("big.json".into(), "dropbox:big".into(), big.clone()), ("edge.json".into(), "dropbox:edge".into(), vec![b' '; KEEP_BYTES])]);
        assert_eq!(kept.get("big.json", big.len() as u64, "dropbox:big"), None, "too big to keep");
        assert!(kept.get("edge.json", KEEP_BYTES as u64, "dropbox:edge").is_some(), "KEEP_BYTES itself is kept");
        // ...and KEEP_RECORDS of them.
        let many: Vec<_> = (0..KEEP_RECORDS + 36).map(|n| (format!("{n:03}.json"), format!("dropbox:{n}"), b"{}".to_vec())).collect();
        kept.replace(many);
        let held = (0..KEEP_RECORDS + 36).filter(|n| kept.get(&format!("{n:03}.json"), 2, &format!("dropbox:{n}")).is_some()).count();
        assert_eq!(held, KEEP_RECORDS, "the first KEEP_RECORDS only");
    }

    #[test]
    fn the_desktop_app_is_shared_as_a_place_and_counts_for_overlap() {
        let now = at(0);
        let mut desk_only = account("d", false);
        desk_only.desktop = true;
        let mut both = account("b", true);
        both.desktop = true;
        let mine = own("me", "DESK-1", 300, &[desk_only.clone(), both, account("n", false)], now);
        let wheres: Vec<_> = mine.seats.iter().map(|s| (s.h.clone(), s.where_.clone())).collect();
        assert_eq!(wheres.len(), 2, "the desktop-only account is shared, the unused one is not");
        assert!(wheres.contains(&(hash(Provider::Claude, "d"), vec![crate::desktop_apps::PLACE.to_string()])));
        assert!(wheres.contains(&(hash(Provider::Claude, "b"), vec!["Windows".into(), "WSL: Ubuntu".into(), crate::desktop_apps::PLACE.into()])));

        let peers = peers(vec![(file("p1", "LAPTOP-2", now - Duration::minutes(1), vec![seat("d")]), None)], "me", now);
        let mut list = vec![desk_only];
        attach(&mut list, &peers, now);
        overlap(&mut list, "DESK-1");
        assert_eq!(list[0].overlap, ["DESK-1", "LAPTOP-2"], "the desktop app here and the CLI there drain one account");
    }

    #[test]
    fn overlap_names_every_machine_using_the_account_at_once() {
        let now = at(0);
        let files = vec![
            (file("p1", "LAPTOP-2", now - Duration::minutes(2), vec![seat("x"), seat("y")]), None),
            (file("p2", "DESK-3", now - Duration::minutes(4), vec![seat("y")]), None),
            // Shut down an hour ago without withdrawing: past 3 × 300 s and 15 min, not live.
            (file("p3", "OLD-PC", now - Duration::minutes(60), vec![seat("x"), seat("z")]), None),
        ];
        let peers = peers(files, "me", now);
        let mut list = vec![account("x", true), account("y", false), account("z", true), account("w", true)];
        attach(&mut list, &peers, now);
        overlap(&mut list, "DESK-1");
        // Here and on a live peer.
        assert_eq!(list[0].overlap, ["DESK-1", "LAPTOP-2"]);
        // Not here, but on two live peers: still on two machines at once.
        assert_eq!(list[1].overlap, ["DESK-3", "LAPTOP-2"]);
        // The only other machine went quiet: shown dimmed, never an overlap.
        assert_eq!(list[2].remote.len(), 1);
        assert!(list[2].overlap.is_empty());
        // Only here.
        assert!(list[3].overlap.is_empty());

        // A second install with this machine's own name is the same machine.
        let same = peers_of(vec![(file("p4", "desk-1", now, vec![seat("w")]), None)], now);
        attach(&mut list, &same, now);
        overlap(&mut list, "DESK-1");
        assert!(list[3].overlap.is_empty());

        // Once LAPTOP-2 stops writing, x is only in use here again.
        let later = now + Duration::minutes(16);
        let quiet = peers_of(vec![(file("p1", "LAPTOP-2", now - Duration::minutes(2), vec![seat("x")]), None)], later);
        attach(&mut list, &quiet, later);
        overlap(&mut list, "DESK-1");
        assert!(list[0].overlap.is_empty());
    }

    fn peers_of(files: Vec<(Presence, Option<DateTime<Utc>>)>, now: DateTime<Utc>) -> Vec<Peer> {
        peers(files, "me", now)
    }

    /// A backend other than a folder, as a cloud API store would be.
    struct Memory(std::sync::Mutex<HashMap<String, Presence>>);
    impl PresenceStore for Memory {
        fn list(&self) -> std::io::Result<Vec<(Presence, Option<DateTime<Utc>>)>> {
            Ok(self.0.lock().unwrap().values().map(|p| (p.clone(), None)).collect())
        }
        fn write(&self, own: &Presence) -> std::io::Result<()> {
            self.0.lock().unwrap().insert(own.machine_id.clone(), own.clone());
            Ok(())
        }
    }

    #[test]
    fn any_store_backs_the_same_reader() {
        let store = Memory(Default::default());
        let now = at(0);
        store.write(&file("peer", "LAPTOP-2", now, vec![seat("x")])).unwrap();
        store.write(&file("me", "DESK-1", now, vec![seat("x")])).unwrap();
        let mut list = vec![account("x", false)];
        attach(&mut list, &read(&store, "me", now), now);
        assert_eq!(list[0].remote.iter().map(|r| r.machine.as_str()).collect::<Vec<_>>(), ["LAPTOP-2"]);
        store.clear("peer", "LAPTOP-2", 300).unwrap();
        attach(&mut list, &read(&store, "me", now), now);
        assert!(list[0].remote.is_empty());
    }

    #[test]
    fn cloud_backends_report_not_configured() {
        for provider in [CloudProvider::Dropbox, CloudProvider::GoogleDrive, CloudProvider::OneDrive] {
            let store = CloudApi(provider);
            assert_eq!(store.list().unwrap_err().to_string(), "not_configured");
            assert_eq!(store.write(&file("me", "DESK-1", at(0), vec![])).unwrap_err().to_string(), "not_configured");
            assert!(read(&store, "me", at(0)).is_empty(), "an unconfigured backend shows nothing");
        }
    }

    #[test]
    fn sync_client_configs_name_their_folders() {
        let info = r#"{"personal":{"path":"C:\\Users\\Someone\\Dropbox","host":1},"business":{"path":"D:\\Dropbox (Synthetic Co)"}}"#;
        assert_eq!(dropbox_paths(info), [PathBuf::from("C:\\Users\\Someone\\Dropbox"), PathBuf::from("D:\\Dropbox (Synthetic Co)")]);
        assert!(dropbox_paths("not json").is_empty());
        // As Google Drive's SQLite config holds them: text among binary bytes.
        let mut db = b"SQLite format 3\x00\x01\x02mirror_root\x05E:\\Synced\\Work\x00\x07".to_vec();
        db.extend_from_slice(b"\x03x C:\\Users\\Someone\\My Drive\x01tail");
        assert_eq!(paths_in(&db), [PathBuf::from("E:\\Synced\\Work"), PathBuf::from("C:\\Users\\Someone\\My Drive")]);
    }

    fn reading(a: &mut AccountUsage, minute: i64, percent: f64, resets: i64) {
        a.fetched_at = Some(at(minute));
        a.windows = vec![UsageWindow { kind: "session".into(), window_seconds: Some(18000), used_percent: percent, resets_at: Some(at(resets)) }];
    }

    const SURGE: Surge = Surge { min_rise: 2.0, max_gap: Duration::minutes(16) };

    fn weekly(a: &mut AccountUsage, minute: i64, percent: f64, resets: i64) {
        a.fetched_at = Some(at(minute));
        a.windows = vec![
            UsageWindow { kind: "session".into(), window_seconds: Some(18000), used_percent: 50.0, resets_at: Some(at(300)) },
            UsageWindow { kind: "weekly".into(), window_seconds: Some(604800), used_percent: percent, resets_at: Some(at(resets)) },
        ];
    }

    #[test]
    fn surges_are_weekly_rises_between_close_fresh_readings() {
        let hold = Duration::minutes(11);
        let mut tracks = Tracks::new();
        let mut list = vec![account("x", false)];
        weekly(&mut list[0], 0, 10.0, 9000);
        assert!(infer(&mut tracks, &mut list, hold, SURGE, at(0)).is_empty(), "one reading");
        weekly(&mut list[0], 5, 11.0, 9000);
        assert!(infer(&mut tracks, &mut list, hold, SURGE, at(5)).is_empty(), "under two points");
        weekly(&mut list[0], 10, 13.0, 9000);
        assert_eq!(infer(&mut tracks, &mut list, hold, SURGE, at(10)), [(Provider::Claude, "x".to_string())]);
        // Only the session window rising is not a surge.
        reading(&mut list[0], 15, 90.0, 300);
        infer(&mut tracks, &mut list, hold, SURGE, at(15));
        reading(&mut list[0], 20, 99.0, 300);
        assert!(infer(&mut tracks, &mut list, hold, SURGE, at(20)).is_empty(), "session window only");

        // The weekly window resetting is not a rise, even when the new one starts higher.
        let mut tracks = Tracks::new();
        weekly(&mut list[0], 0, 1.0, 9000);
        infer(&mut tracks, &mut list, hold, SURGE, at(0));
        weekly(&mut list[0], 5, 6.0, 19000);
        assert!(infer(&mut tracks, &mut list, hold, SURGE, at(5)).is_empty(), "new window");

        // Readings too far apart (the PC slept) say nothing about how fast it was used.
        let mut tracks = Tracks::new();
        weekly(&mut list[0], 0, 10.0, 9000);
        infer(&mut tracks, &mut list, hold, SURGE, at(0));
        weekly(&mut list[0], 60, 30.0, 9000);
        assert!(infer(&mut tracks, &mut list, hold, SURGE, at(60)).is_empty(), "gap");

        // In use here or claimed by a live peer: not a surge. A stale peer claims nothing.
        for (active, live) in [(true, false), (false, true), (false, false)] {
            let mut tracks = Tracks::new();
            let mut list = vec![account("x", active)];
            list[0].remote = vec![RemoteSeat { machine: "P".into(), where_: vec![], seen_at: at(0), live }];
            weekly(&mut list[0], 0, 10.0, 9000);
            infer(&mut tracks, &mut list, hold, SURGE, at(0));
            weekly(&mut list[0], 5, 20.0, 9000);
            let surged = !infer(&mut tracks, &mut list, hold, SURGE, at(5)).is_empty();
            assert_eq!(surged, !active && !live, "active {active}, live peer {live}");
        }
    }

    #[test]
    fn inference_flags_a_rise_and_clears_after_two_intervals() {
        let hold = Duration::minutes(10) + Duration::seconds(30);
        let mut tracks = Tracks::new();
        let mut list = vec![account("x", false)];
        reading(&mut list[0], 0, 10.0, 300);
        infer(&mut tracks, &mut list, hold, SURGE, at(0));
        assert!(!list[0].used_outside, "one reading is not a rise");
        reading(&mut list[0], 5, 10.5, 300);
        infer(&mut tracks, &mut list, hold, SURGE, at(5));
        assert!(!list[0].used_outside, "under one point");
        reading(&mut list[0], 10, 12.0, 300);
        infer(&mut tracks, &mut list, hold, SURGE, at(10));
        assert!(list[0].used_outside);
        reading(&mut list[0], 15, 12.0, 300);
        infer(&mut tracks, &mut list, hold, SURGE, at(15));
        assert!(list[0].used_outside, "still within two intervals");
        reading(&mut list[0], 21, 12.0, 300);
        infer(&mut tracks, &mut list, hold, SURGE, at(21));
        assert!(!list[0].used_outside, "cleared after two intervals without a rise");
    }

    #[test]
    fn inference_ignores_what_it_cannot_attribute() {
        let hold = Duration::minutes(11);
        // A new window (different reset time) is not a rise.
        let mut tracks = Tracks::new();
        let mut list = vec![account("x", false)];
        reading(&mut list[0], 0, 80.0, 60);
        infer(&mut tracks, &mut list, hold, SURGE, at(0));
        reading(&mut list[0], 5, 90.0, 360);
        infer(&mut tracks, &mut list, hold, SURGE, at(5));
        assert!(!list[0].used_outside);

        // A stale or failed reading in between does not count as consecutive fresh readings.
        reading(&mut list[0], 10, 95.0, 360);
        list[0].stale = true;
        list[0].error = Some("http_500".into());
        infer(&mut tracks, &mut list, hold, SURGE, at(10));
        assert!(!list[0].used_outside);
        list[0].stale = false;
        list[0].error = None;
        reading(&mut list[0], 15, 99.0, 360);
        infer(&mut tracks, &mut list, hold, SURGE, at(15));
        assert!(!list[0].used_outside, "the reading before the failure is not compared");
        reading(&mut list[0], 20, 100.0, 360);
        infer(&mut tracks, &mut list, hold, SURGE, at(20));
        assert!(list[0].used_outside, "two fresh readings in a row again");

        // In use here, or on a live machine that says so: not "outside".
        for claimed in [true, false] {
            let mut tracks = Tracks::new();
            let mut list = vec![account("x", claimed)];
            if !claimed {
                list[0].remote = vec![RemoteSeat { machine: "P".into(), where_: vec![], seen_at: at(0), live: true }];
            }
            reading(&mut list[0], 0, 10.0, 300);
            infer(&mut tracks, &mut list, hold, SURGE, at(0));
            reading(&mut list[0], 5, 20.0, 300);
            infer(&mut tracks, &mut list, hold, SURGE, at(5));
            assert!(!list[0].used_outside);
        }

        // Usage from this PC just before switching away is not counted against the next reading.
        let mut tracks = Tracks::new();
        let mut list = vec![account("x", true)];
        reading(&mut list[0], 0, 10.0, 300);
        infer(&mut tracks, &mut list, hold, SURGE, at(0));
        list[0].active = false;
        list[0].sources.clear();
        reading(&mut list[0], 5, 20.0, 300);
        infer(&mut tracks, &mut list, hold, SURGE, at(5));
        assert!(!list[0].used_outside);

        // Not monitored: SlopBar only reads it when it is in use, so nothing to infer.
        let mut tracks = Tracks::new();
        let mut list = vec![account("x", false)];
        list[0].monitor_connected = false;
        reading(&mut list[0], 0, 10.0, 300);
        infer(&mut tracks, &mut list, hold, SURGE, at(0));
        reading(&mut list[0], 5, 20.0, 300);
        infer(&mut tracks, &mut list, hold, SURGE, at(5));
        assert!(!list[0].used_outside);
    }
}
