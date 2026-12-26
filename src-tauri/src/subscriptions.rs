//! Whether each paid plan earns its keep: a small history of every completed weekly window per
//! account (how far it got before resetting, and how much of it we actually saw), a verdict from
//! that history, and the next renewal with where that date came from.
//!
//! Nothing here guesses usage. A week we did not watch is missing, never 0%: an account is only
//! called unused after several weeks of real readings near zero. SlopBar cannot cancel a plan;
//! the report only says which ones look unneeded and links to the provider's own billing page.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Datelike, Months, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::accounts::Provider;
use crate::model::{AccountUsage, Snapshot};
use crate::settings::Settings;

pub(crate) const VERSION: u8 = 1;
/// Completed weeks kept per account and window kind (about three months).
const KEEP: usize = 12;
/// The verdict looks at this many of the latest completed weeks.
const RECENT: usize = 4;
/// A week counts toward a verdict only when we watched it this long, on this many days.
const MIN_HOURS: u16 = 24;
const MIN_DAYS: u8 = 3;
const LIMIT_PERCENT: f64 = 99.5;
const UNUSED_PERCENT: f64 = 5.0;
const UNDERUSED_PERCENT: f64 = 25.0;
pub(crate) const WEEK_SECONDS: i64 = 7 * 86400;
/// Two readings of one window can report a reset a little apart.
pub(crate) const SAME_WINDOW_SECONDS: i64 = 3600;
const MAX_FILE: u64 = 4 << 20;
/// An unused window's reset sits this close to a full week ahead.
pub(crate) const IDLE_SLACK_SECONDS: i64 = 15 * 60;
const FORGET_DAYS: i64 = 14;

/// Weekly windows the history records. Session windows say nothing about a plan's value.
pub(crate) const KINDS: [&str; 3] = ["weekly", "weekly_opus", "weekly_sonnet"];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    pub version: u8,
    /// Keyed by `monitoring::key` (provider and slot id), never by email.
    pub accounts: HashMap<String, AccountHistory>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountHistory {
    pub first_seen: Option<DateTime<Utc>>,
    /// The last poll that listed this account, readable or not.
    pub last_seen: Option<DateTime<Utc>>,
    pub windows: Vec<WindowRecord>,
    /// Codex: the purchased credit balance last read, and what has been spent since SlopBar first
    /// read one (see `note_credits`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits: Option<CreditMark>,
    /// The weekly window's share used over the last `TRAIL_DAYS` days, at most one reading per
    /// clock hour (the latest), for the sparklines in the flyout and Settings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trail: Vec<TrailPoint>,
    /// The plan last seen on the account (`plan_label`), and when it changed to it: weeks before
    /// that are shares of another tier's allowance. None while it has not changed since SlopBar
    /// first noted the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_since: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TrailPoint {
    pub at: DateTime<Utc>,
    pub used: f64,
}

/// Days of readings the sparklines show.
pub const TRAIL_DAYS: i64 = 7;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreditMark {
    pub balance: f64,
    pub at: DateTime<Utc>,
    /// Every drop in the balance since `since`. A top-up raises the balance without resetting it.
    pub spent: f64,
    pub since: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowRecord {
    pub kind: String,
    /// When this window resets: its identity.
    pub resets_at: DateTime<Utc>,
    /// The highest share used among fresh readings.
    pub peak: f64,
    pub first_obs: DateTime<Utc>,
    pub last_obs: DateTime<Utc>,
    /// Distinct clock hours and calendar days (UTC) with a fresh reading.
    pub hours: u16,
    pub days: u8,
    /// An idle stretch rather than a provider window: an unused week has no fixed reset (Codex
    /// reports one a full week ahead on every poll, Claude none), so it is cut into weeks from
    /// when SlopBar started watching it, and ends early when usage begins.
    #[serde(default)]
    pub idle: bool,
    /// Read from the Codex CLI's rollouts on this PC rather than polled by SlopBar. Never stored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local: bool,
}

impl WindowRecord {
    pub(crate) fn hit_limit(&self) -> bool { self.peak >= LIMIT_PERCENT }
    fn counts(&self) -> bool { self.hours >= MIN_HOURS && self.days >= MIN_DAYS }
}

pub fn load() -> History {
    crate::settings::app_dir().map(|d| load_from(&d.join("usage-history.json"))).unwrap_or_default()
}

fn load_from(path: &std::path::Path) -> History {
    let fresh = || History { version: VERSION, ..Default::default() };
    if std::fs::metadata(path).map_or(true, |m| m.len() > MAX_FILE) { return fresh(); }
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<History>(&b).ok())
        .filter(|h| h.version == VERSION).unwrap_or_else(fresh)
}

pub fn save(history: &History) -> Result<(), String> {
    let dir = crate::settings::app_dir().ok_or("history_storage")?;
    save_to(&dir.join("usage-history.json"), history)
}

fn save_to(path: &std::path::Path, history: &History) -> Result<(), String> {
    let bytes = serde_json::to_vec(history).map_err(|_| "history_storage")?;
    crate::private_store::write(path, &bytes).map_err(|_| "history_storage".into())
}

/// Folds one poll's reading into the account's history. Only fresh, successful readings count:
/// a stale or failed one, or a reset that passed unseen, leaves the history as it was.
pub fn observe(h: &mut AccountHistory, acc: &AccountUsage, now: DateTime<Utc>) {
    if acc.stale || acc.error.is_some() { return; }
    h.first_seen.get_or_insert(now);
    // Only plans of known size: a login read without its tier says "Max", which is no change of plan.
    if let Some(label) = plan_label(acc).filter(|_| plan_weight(acc).is_some()) {
        if h.plan.as_ref().is_some_and(|p| *p != label) { h.plan_since = Some(now); }
        h.plan = Some(label);
    }
    if let Some(balance) = acc.credits.as_deref().and_then(parse_balance) { note_credits(h, balance, now); }
    note_trail(h, acc, now);
    for w in &acc.windows {
        if !KINDS.contains(&w.kind.as_str()) { continue; }
        // Codex says how long a window is; only a true week is a weekly record.
        if w.window_seconds.is_some_and(|s| s != WEEK_SECONDS) { continue; }
        let week_ahead = w.resets_at.map_or(true, |r| (r - now).num_seconds() > WEEK_SECONDS - IDLE_SLACK_SECONDS);
        if w.used_percent <= 0.0 && week_ahead {
            observe_idle(h, &w.kind, now);
            continue;
        }
        let Some(resets_at) = w.resets_at else { continue };
        // A window whose reset has passed belongs to the next poll's numbers, not this one.
        if resets_at <= now { continue; }
        // Usage began: the idle stretch before it ends here.
        if let Some(r) = h.windows.iter_mut().find(|r| r.kind == w.kind && r.idle && r.resets_at > now) {
            r.resets_at = now;
        }
        let current = h.windows.iter_mut().rev().find(|r| r.kind == w.kind && !r.idle
            && (r.resets_at - resets_at).num_seconds().abs() < SAME_WINDOW_SECONDS);
        match current {
            Some(r) => {
                seen(r, now);
                r.peak = r.peak.max(w.used_percent);
            }
            None => push(h, WindowRecord { kind: w.kind.clone(), resets_at, peak: w.used_percent,
                first_obs: now, last_obs: now, hours: 1, days: 1, idle: false, local: false }, now),
        }
    }
}

/// Adds this reading of the overall weekly window (or, without one, the fullest weekly window)
/// to the sparkline trail, replacing an earlier reading from the same clock hour.
fn note_trail(h: &mut AccountHistory, acc: &AccountUsage, now: DateTime<Utc>) {
    let weekly = |w: &&crate::model::UsageWindow| KINDS.contains(&w.kind.as_str()) && w.window_seconds.map_or(true, |s| s == WEEK_SECONDS);
    let window = acc.windows.iter().filter(weekly).find(|w| w.kind == "weekly")
        .or_else(|| acc.windows.iter().filter(weekly).max_by(|a, b| a.used_percent.total_cmp(&b.used_percent)));
    let Some(w) = window else { return };
    let used = w.used_percent.clamp(0.0, 100.0);
    let hour = |t: DateTime<Utc>| t.timestamp().div_euclid(3600);
    match h.trail.last_mut() {
        Some(last) if hour(last.at) == hour(now) => *last = TrailPoint { at: now, used },
        _ => h.trail.push(TrailPoint { at: now, used }),
    }
    let cutoff = now - chrono::Duration::days(TRAIL_DAYS);
    h.trail.retain(|p| p.at > cutoff);
}

/// Every account's trail as `[milliseconds since 1970, percent used]` pairs, keyed the way the
/// pages name accounts (`claude:id`). The history keys accounts by the provider's display name
/// (`Claude:id`), so the provider part is lowercased here: looked up under the history's own
/// keys, every sparkline found nothing and drew only its empty baseline.
pub fn sparklines(history: &History, now: DateTime<Utc>) -> HashMap<String, Vec<(i64, f64)>> {
    let cutoff = now - chrono::Duration::days(TRAIL_DAYS);
    let page_key = |k: &str| match k.split_once(':') {
        Some((provider, id)) => format!("{}:{id}", provider.to_ascii_lowercase()),
        None => k.to_string(),
    };
    history.accounts.iter()
        .map(|(k, h)| (page_key(k), h.trail.iter().filter(|p| p.at > cutoff).map(|p| (p.at.timestamp_millis(), p.used)).collect::<Vec<_>>()))
        .filter(|(_, v)| !v.is_empty())
        .collect()
}

fn observe_idle(h: &mut AccountHistory, kind: &str, now: DateTime<Utc>) {
    match h.windows.iter_mut().find(|r| r.kind == kind && r.resets_at > now) {
        // An open window already holds this week: a 0% reading leaves its peak alone.
        Some(r) => seen(r, now),
        None => push(h, WindowRecord { kind: kind.into(), resets_at: now + chrono::Duration::seconds(WEEK_SECONDS),
            peak: 0.0, first_obs: now, last_obs: now, hours: 1, days: 1, idle: true, local: false }, now),
    }
}

fn seen(r: &mut WindowRecord, now: DateTime<Utc>) {
    if now.format("%Y%m%d%H").to_string() != r.last_obs.format("%Y%m%d%H").to_string() { r.hours = r.hours.saturating_add(1); }
    if now.date_naive() != r.last_obs.date_naive() { r.days = r.days.saturating_add(1); }
    r.last_obs = r.last_obs.max(now);
}

/// Adds a record, then drops the oldest completed ones of its kind beyond `KEEP`. A window still
/// open is never dropped.
fn push(h: &mut AccountHistory, record: WindowRecord, now: DateTime<Utc>) {
    let kind = record.kind.clone();
    h.windows.push(record);
    loop {
        let done: Vec<usize> = h.windows.iter().enumerate().filter(|(_, r)| r.kind == kind && r.resets_at <= now).map(|(i, _)| i).collect();
        let total = h.windows.iter().filter(|r| r.kind == kind).count();
        if total <= KEEP || done.is_empty() { break; }
        let oldest = *done.iter().min_by_key(|i| h.windows[**i].resets_at).unwrap();
        h.windows.remove(oldest);
    }
}

/// Records every account of a snapshot. An account that is no longer saved is forgotten only
/// after `FORGET_DAYS` unseen: one unreadable login file must not erase weeks of history.
pub fn record(history: &mut History, snapshot: &Snapshot, valid: &std::collections::HashSet<String>, now: DateTime<Utc>) {
    history.version = VERSION;
    for acc in &snapshot.accounts {
        let h = history.accounts.entry(history_key(acc.provider, &acc.id)).or_default();
        h.last_seen = Some(now);
        observe(h, acc, now);
    }
    let cutoff = now - chrono::Duration::days(FORGET_DAYS);
    history.accounts.retain(|k, h| valid.contains(k) || h.last_seen.is_some_and(|t| t > cutoff));
}

/// Same as `monitoring::key`, from a reading rather than a slot.
fn history_key(provider: Provider, id: &str) -> String {
    format!("{}:{id}", provider.name())
}

/// Whether a window was used on the account's present plan: it reset after the plan last changed
/// (`AccountHistory::plan_since`). A week before the change was a share of another allowance, so
/// the verdict and pool sizing leave it out, as `room` does. (Pro 200's allowance cut is no change
/// of plan: the weeks before it stay, and pool sizing counts them against the new allowance.)
fn on_this_plan(h: &AccountHistory, r: &WindowRecord) -> bool {
    h.plan_since.is_none_or(|t| r.resets_at > t)
}

/// Settings keys per account, as aliases use (`providers::alias_key`).
pub(crate) fn pref_key(provider: Provider, id: &str) -> String {
    crate::providers::alias_key(provider, id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Fewer than two weeks we watched closely enough to judge.
    InsufficientData,
    /// Ran into its weekly limit in most recent weeks.
    ExhaustedWeekly,
    Healthy,
    /// Mostly idle: a smaller plan might do.
    Underused,
    /// Weeks of readings near zero.
    Unused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence { Low, High }

/// What the verdict rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// Weeks SlopBar polled itself.
    Observed,
    /// Partly or wholly the Codex CLI's history on this PC, which misses use anywhere else.
    LocalCodex,
}

#[derive(Debug, Clone, Serialize)]
pub struct Assessment {
    pub verdict: Verdict,
    pub confidence: Confidence,
    /// Recent completed weeks watched closely enough to count, out of `RECENT`.
    pub weeks_counted: u8,
    pub weeks_needed: u8,
    /// Average and median of those weeks' highest usage, in percent.
    pub average_peak: Option<f64>,
    pub median_peak: Option<f64>,
    /// How many of them reached the limit.
    pub limit_weeks: u8,
    /// A model-specific weekly window that reached its limit ("weekly_opus").
    pub sub_window_limited: Option<String>,
    /// Paying for another period of this plan as it is looks unneeded: exactly when the plan Advisor
    /// cancels, shares or downgrades it (`Entry::advised`), set by `report`. Never from one plan's
    /// verdict alone (`assess` leaves it false): the Advisor keeps some unused or underused plans to
    /// cover the busiest weeks, and calling those unneeded would contradict it.
    pub renew_wasteful: bool,
    pub basis: Basis,
}

/// One plan's verdict from its latest completed weeks, each at face value: a Codex Pro 200 week
/// begun before its allowance cut is read against the allowance it had then, unlike pool sizing and
/// shares (`week_peaks`, `busiest`), which count it against the new one. A verdict describes use;
/// what to change is the Advisor's.
pub fn assess(h: &AccountHistory, now: DateTime<Utc>) -> Assessment {
    let recent = |kind: &str| -> Vec<&WindowRecord> {
        let mut done: Vec<&WindowRecord> = h.windows.iter().filter(|r| r.kind == kind && r.resets_at <= now && r.counts() && on_this_plan(h, r)).collect();
        done.sort_by_key(|r| std::cmp::Reverse(r.resets_at));
        done.truncate(RECENT);
        done
    };
    let weeks = recent("weekly");
    let counted = weeks.len() as u8;
    let peaks: Vec<f64> = weeks.iter().map(|r| r.peak).collect();
    let average_peak = (!peaks.is_empty()).then(|| peaks.iter().sum::<f64>() / peaks.len() as f64);
    let median_peak = median(&peaks);
    // A model-specific cap that keeps running out binds just like the overall one.
    let sub_window_limited = ["weekly_opus", "weekly_sonnet"].into_iter()
        .find(|k| recent(k).iter().filter(|r| r.hit_limit()).count() >= 2).map(String::from);
    let limit_weeks = weeks.iter().filter(|r| r.hit_limit()).count() as u8;
    let confidence = if counted as usize >= RECENT && weeks.iter().map(|r| r.hours as u32).sum::<u32>() >= 72 * RECENT as u32 {
        Confidence::High
    } else {
        Confidence::Low
    };
    let verdict = if counted < 2 {
        Verdict::InsufficientData
    } else if limit_weeks >= 2 || limit_weeks * 2 >= counted && limit_weeks > 0 || sub_window_limited.is_some() {
        Verdict::ExhaustedWeekly
    } else if counted >= 3 && peaks.iter().all(|p| *p <= UNUSED_PERCENT) {
        Verdict::Unused
    } else if median_peak.is_some_and(|m| m <= UNDERUSED_PERCENT) {
        Verdict::Underused
    } else {
        Verdict::Healthy
    };
    let basis = if weeks.iter().any(|r| r.local) { Basis::LocalCodex } else { Basis::Observed };
    Assessment { verdict, confidence, weeks_counted: counted, weeks_needed: 2, average_peak, median_peak,
        limit_weeks, sub_window_limited, renew_wasteful: false, basis }
}

fn median(values: &[f64]) -> Option<f64> {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(v[n / 2]),
        _ => Some((v[n / 2 - 1] + v[n / 2]) / 2.0),
    }
}

/// Where a renewal date comes from, so the window never presents a guess as a fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateSource {
    /// The user typed the billing day.
    Entered,
    /// The provider's own subscription end, current as of its last check.
    Provider,
    /// Counted forward from when the subscription started or last ended.
    Estimated,
}

#[derive(Debug, Clone, Serialize)]
pub struct Renewal {
    pub at: DateTime<Utc>,
    pub source: DateSource,
}

/// What kind of plan this is, for what the window offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanKind {
    Free,
    /// Paid by the user: they can cancel it themselves.
    Personal,
    /// Paid by an organization (team, business, enterprise, edu).
    Organization,
    Unknown,
}

pub fn plan_kind(plan: Option<&str>) -> PlanKind {
    match plan.map(str::to_ascii_lowercase).as_deref() {
        None | Some("") => PlanKind::Unknown,
        Some("free") => PlanKind::Free,
        Some("pro" | "prolite" | "promax" | "max" | "plus" | "go") => PlanKind::Personal,
        Some("team" | "enterprise" | "business" | "edu" | "education") => PlanKind::Organization,
        Some(_) => PlanKind::Unknown,
    }
}

/// The plan's name as the window shows it, including Claude Max's size.
pub fn plan_label(acc: &AccountUsage) -> Option<String> {
    let plan = acc.plan.as_deref()?;
    let tier = acc.billing.tier.as_deref().unwrap_or("");
    Some(match (acc.provider, plan) {
        (Provider::Claude, "max") if tier.ends_with("_20x") => "Max 20x".into(),
        (Provider::Claude, "max") if tier.ends_with("_5x") => "Max 5x".into(),
        // The Codex CLI's own names for the three ChatGPT Pro tiers.
        (Provider::Codex, "prolite") => "Pro 100".into(),
        (Provider::Codex, "pro") => "Pro 200".into(),
        (Provider::Codex, "promax") => "Pro 500".into(),
        // Google Gemini / AI One & Code Assist tiers.
        (Provider::Gemini, "pro") => "AI Pro".into(),
        (Provider::Gemini, "ultra") => "AI Ultra".into(),
        (Provider::Gemini, "standard") => "Standard".into(),
        (Provider::Gemini, "enterprise") => "Enterprise".into(),
        (_, p) => { let mut c = p.chars(); c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default() }
    })
}

/// US list price per month, when the plan name settles it. Codex reports ChatGPT Pro's tier as its
/// plan type (prolite, pro, promax), so each Pro tier has its price.
pub fn list_price(acc: &AccountUsage) -> Option<f64> {
    Some(match (acc.provider, plan_label(acc)?.as_str()) {
        (Provider::Claude, "Pro") => 20.0,
        (Provider::Claude, "Max 5x") => 100.0,
        (Provider::Claude, "Max 20x") => 200.0,
        (Provider::Codex, "Plus") => 20.0,
        (Provider::Codex, "Pro 100") => 100.0,
        (Provider::Codex, "Pro 200") => 200.0,
        (Provider::Codex, "Pro 500") => 500.0,
        (Provider::Gemini, "AI Pro") => 20.0,
        (Provider::Gemini, "AI Ultra") => 250.0,
        (Provider::Gemini, "Standard") => 19.0,
        (Provider::Gemini, "Enterprise") => 45.0,
        _ => return None,
    })
}

/// The next renewal after `now`: the user's billing day first, then the provider's own next
/// charge (Codex's account record), then the end of the paid period while it is still ahead,
/// then a monthly count from the last known date. A plan set to cancel has no renewal.
pub fn next_renewal(acc: &AccountUsage, prefs: &crate::settings::Subscription, now: DateTime<Utc>) -> Option<Renewal> {
    if ends_at(acc, now).is_some() { return None; }
    if let Some(date) = prefs.next_billing {
        // A corrected date stays right for later periods too: count on from it.
        let step = Months::new(if matches!(acc.billing.billing_period.as_deref(), Some("yearly" | "annual" | "year")) { 12 } else { 1 });
        let mut d = date;
        while d < now.date_naive() { d = d.checked_add_months(step)?; }
        return Some(Renewal { at: Utc.from_utc_datetime(&d.and_hms_opt(0, 0, 0)?), source: DateSource::Entered });
    }
    if let Some(day) = prefs.billing_day.filter(|d| (1..=31).contains(d)) {
        return Some(Renewal { at: next_day_of_month(day, now)?, source: DateSource::Entered });
    }
    let b = &acc.billing;
    if let Some(at) = b.renews_at.filter(|t| *t > now) {
        return Some(Renewal { at, source: DateSource::Provider });
    }
    if let Some(until) = b.active_until.filter(|t| *t > now) {
        return Some(Renewal { at: until, source: DateSource::Provider });
    }
    let anchor = b.renews_at.or(b.active_until).or(b.started_at)?;
    let mut at = anchor;
    for months in 1..=240u32 {
        if at > now { break; }
        at = anchor.checked_add_months(Months::new(months))?;
    }
    (at > now).then_some(Renewal { at, source: DateSource::Estimated })
}

/// When a plan the provider says will not renew stops being paid for.
pub fn ends_at(acc: &AccountUsage, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let b = &acc.billing;
    let ending = b.cancels_at.is_some() || b.will_renew == Some(false);
    ending.then(|| b.cancels_at.or(b.active_until).or(b.renews_at)).flatten().filter(|t| *t > now)
}

fn next_day_of_month(day: u8, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let on = |y: i32, m: u32| -> Option<DateTime<Utc>> {
        // A billing day past the month's end falls on its last day, as card billing does.
        let last = (28..=31u32).rev().find(|d| NaiveDate::from_ymd_opt(y, m, *d).is_some())?;
        let date = NaiveDate::from_ymd_opt(y, m, (day as u32).min(last))?;
        Some(Utc.from_utc_datetime(&date.and_hms_opt(0, 0, 0)?))
    };
    let this = on(now.year(), now.month())?;
    if this > now { return Some(this); }
    let next = now.date_naive().with_day(1)?.checked_add_months(Months::new(1))?;
    on(next.year(), next.month())
}

/// The week in progress, from the live reading: how far it got and how much of it remains.
#[derive(Debug, Clone, Serialize)]
pub struct ThisWeek {
    pub used_percent: f64,
    pub resets_at: Option<DateTime<Utc>>,
    /// Usage so far divided by the share of the week that has passed: above 100 runs out early.
    pub pace_percent: Option<f64>,
    /// When the week reaches its limit at the current pace, when that is before it resets
    /// (`headroom::runs_out_at`).
    pub runs_out_at: Option<DateTime<Utc>>,
}

fn this_week(acc: &AccountUsage, now: DateTime<Utc>) -> Option<ThisWeek> {
    let w = acc.windows.iter().find(|w| w.kind == "weekly")?;
    let elapsed = w.resets_at.map(|r| WEEK_SECONDS - (r - now).num_seconds()).filter(|e| *e > 6 * 3600 && *e <= WEEK_SECONDS);
    Some(ThisWeek {
        used_percent: w.used_percent,
        resets_at: w.resets_at,
        pace_percent: if acc.stale { None } else { elapsed.map(|e| w.used_percent * WEEK_SECONDS as f64 / e as f64) },
        runs_out_at: if acc.stale { None } else { acc.runs_out_at },
    })
}

/// What a paid plan's next renewal deserves a warning for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RenewalWarning {
    /// Renews within `WASTEFUL_DAYS` while the plan Advisor advises changing it (`Entry::advised`).
    Wasteful,
    /// Renews within `WASTEFUL_DAYS` while the user is letting it lapse and that renewal is the
    /// charge they meant to stop (`Entry::lapsing_charge`): a reminder of their own choice, in case
    /// it was not cancelled at the provider yet. Never a claim that the plan is unneeded.
    Lapsing,
    /// Renews within a day.
    Soon,
}

pub const WASTEFUL_DAYS: i64 = 3;

/// OpenAI: grandfathered ChatGPT Pro 200 subscribers keep the previous Codex allowance through
/// this day; after it Pro 200 includes a lower allowance at the same price.
/// https://help.openai.com/en/articles/9793128-about-chatgpt-pro-tiers
pub const PRO_200_LAST_DAY: (i32, u32, u32) = (2026, 10, 29);
/// The new allowance as a share of the old. OpenAI gives no figure; third-party estimates put it
/// at about half.
pub const PRO_200_NEW_ALLOWANCE: f64 = 0.5;

/// Pro 200's coming allowance cut, for one account on it.
#[derive(Debug, Clone, Serialize)]
pub struct AllowanceChange {
    /// The last day of the previous allowance.
    pub last_day: NaiveDate,
    /// The highest weekly usage in recent weeks, the week in progress included.
    pub peak_percent: f64,
    /// That peak measured against the new allowance.
    pub projected_percent: f64,
    /// That week would reach the limit under the new allowance.
    pub would_hit_limit: bool,
}

/// For a Codex account on Pro 200 before the cut: whether its recent weeks would fit the smaller
/// allowance. None for other plans, after the cut, or with no week to go on.
pub fn allowance_change(acc: &AccountUsage, h: &AccountHistory, now: DateTime<Utc>) -> Option<AllowanceChange> {
    let (y, m, d) = PRO_200_LAST_DAY;
    let last_day = NaiveDate::from_ymd_opt(y, m, d)?;
    if acc.provider != Provider::Codex || acc.plan.as_deref() != Some("pro") || now.date_naive() > last_day { return None; }
    let mut done: Vec<&WindowRecord> = h.windows.iter().filter(|r| r.kind == "weekly" && r.resets_at <= now && (r.counts() || r.local)).collect();
    done.sort_by_key(|r| std::cmp::Reverse(r.resets_at));
    let live = acc.windows.iter().filter(|w| w.kind == "weekly" && !acc.stale && acc.error.is_none()).map(|w| w.used_percent);
    let peak = done.iter().take(RECENT).map(|r| r.peak).chain(live).reduce(f64::max)?;
    let projected = peak / PRO_200_NEW_ALLOWANCE;
    Some(AllowanceChange { last_day, peak_percent: peak, projected_percent: (projected * 10.0).round() / 10.0, would_hit_limit: projected >= 100.0 })
}

/// `advised`: the plan Advisor cancels, shares or downgrades the plan; `lapsing`: the renewal is the
/// charge a plan the user is letting lapse was meant to stop. A verdict alone never makes a renewal
/// wasteful.
fn renewal_warning(renewal: Option<&Renewal>, ends_at: Option<DateTime<Utc>>, advised: bool, lapsing: bool, now: DateTime<Utc>) -> Option<RenewalWarning> {
    let left = renewal?.at - now;
    if ends_at.is_some() || left <= chrono::Duration::zero() { return None; }
    let soon = left <= chrono::Duration::days(WASTEFUL_DAYS);
    if advised && soon {
        Some(RenewalWarning::Wasteful)
    } else if lapsing && soon {
        Some(RenewalWarning::Lapsing)
    } else if left <= chrono::Duration::hours(24) {
        Some(RenewalWarning::Soon)
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub provider: Provider,
    pub id: String,
    pub email: Option<String>,
    pub alias: Option<String>,
    pub plan: Option<String>,
    pub plan_kind: PlanKind,
    pub active: bool,
    pub stale: bool,
    pub this_week: Option<ThisWeek>,
    pub assessment: Assessment,
    /// Days since SlopBar first saw this account.
    pub days_tracked: i64,
    pub renewal: Option<Renewal>,
    /// The renewal is close enough to warn about (see `RenewalWarning`).
    pub renewal_warning: Option<RenewalWarning>,
    /// The plan Advisor's move for this plan (cancel, share or downgrade, as `advisor` lists it),
    /// which every per-plan line follows; None when it advises no change to it.
    pub advised: Option<crate::advisor::Move>,
    /// Judged unused or underused, but the Advisor keeps it, and why.
    pub kept: Option<crate::advisor::KeptBecause>,
    /// The provider's subscription end, and when it last checked it.
    pub provider_until: Option<DateTime<Utc>>,
    pub provider_checked: Option<DateTime<Utc>>,
    /// Bought in an app store: cancelled there, not on the provider's site.
    pub store_billed: bool,
    pub monthly_cost: Option<f64>,
    /// The cost came from the user rather than the list price.
    pub cost_entered: bool,
    pub cancel_after: Option<NaiveDate>,
    /// The provider says this plan is cancelled and ends then: it will not charge again.
    pub ends_at: Option<DateTime<Utc>>,
    /// A payment failed and the provider is waiting for it.
    pub delinquent: bool,
    /// The provider's own plan name ("chatgptpro"), when it reported one.
    pub plan_code: Option<String>,
    /// The live weekly reading shows no use in the past seven days: 0% with its reset a full week out.
    pub idle_now: bool,
    /// Codex only: what the Codex CLI on this PC shows for this account.
    pub local: Option<crate::codex_local::LocalActivity>,
    /// Codex Pro 200 only, until its allowance is cut (see `allowance_change`).
    pub allowance_change: Option<AllowanceChange>,
    /// This plan's weekly allowance in plans of the provider's reference tier (`plan_weight`).
    pub plan_weight: Option<f64>,
    /// What the plan costs per use, when its cost is known (`cost_per_use`).
    pub cost_per_use: Option<CostPerUse>,
    /// Codex only: purchased credits and their trend.
    pub credits: Option<CreditInfo>,
    /// Claude only: extra usage beyond the plan this month, when the provider reported it.
    pub extra_usage: Option<crate::model::ExtraUsage>,
    /// Inputs for the provider's pool sizing; not part of the report. Each counted week's peak as
    /// `week_peaks` counts it for this plan: a Codex Pro 200 week begun before its allowance cut
    /// against the new allowance.
    #[serde(skip)]
    pool_weeks: BTreeMap<NaiveDate, f64>,
    /// The same weeks as read, without that conversion.
    #[serde(skip)]
    pool_measured: BTreeMap<NaiveDate, f64>,
    /// Weeks of `pool_weeks` read from this PC's Codex rollouts.
    #[serde(skip)]
    pool_local: BTreeSet<NaiveDate>,
    /// The week SlopBar started watching the account.
    #[serde(skip)]
    pool_since: Option<NaiveDate>,
    /// The week the plan last changed (`AccountHistory::plan_since`): its weeks before it are left out
    /// of `pool_weeks`, being shares of another allowance.
    #[serde(skip)]
    pool_changed: Option<NaiveDate>,
    /// What sharing this plan rests on (`advisor`).
    #[serde(skip)]
    pub(crate) share: ShareBasis,
}

impl Entry {
    /// The next renewal is the charge the user meant to stop: they are letting the plan lapse with
    /// a last paid day on or before it (`cancel_after`, which Settings sets to the day before the
    /// renewal), and the provider shows no end yet, so it may not have been cancelled there.
    pub fn lapsing_charge(&self) -> bool {
        self.ends_at.is_none() && self.cancel_after.zip(self.renewal.as_ref()).is_some_and(|(last, r)| r.at.date_naive() >= last)
    }

    /// The busiest recent week in percent of this plan's allowance: the latest `RECENT` weeks that
    /// count, and the week in progress. A Codex Pro 200 week begun before its allowance cut counts
    /// against the new allowance (`week_peaks`), so a downgrade never rests on room it no longer has.
    pub(crate) fn recent_peak(&self) -> Option<f64> {
        let live = self.this_week.as_ref().filter(|_| !self.stale).map(|w| w.used_percent);
        self.pool_weeks.values().rev().take(RECENT).copied().chain(live).reduce(f64::max)
    }

    /// Renews as it is: neither ending at the provider nor being let lapse. The Advisor's capacity
    /// counts only these plans (`advisor`), and so does how far an estimate may size the pool (`pool`).
    pub(crate) fn renews(&self) -> bool {
        self.ends_at.is_none() && self.cancel_after.is_none()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderSummary {
    pub provider: Provider,
    pub paid: usize,
    pub exhausted: usize,
    pub unused: usize,
    /// Monthly cost of the paid plans whose cost is known.
    pub monthly_total: f64,
    /// Plans whose cost is not known, so the total leaves them out.
    pub unpriced: usize,
    /// What the plan Advisor's moves save a month (`advisor::ProviderAdvice::monthly_saving`): the
    /// one figure of what could be saved, so no screen offers savings the Advisor would not make.
    pub possible_savings: f64,
    /// How many plans the provider's usage needs (`pool`).
    pub pool: Pool,
    /// Blended cost per use across its paid plans (`blended_cost`).
    pub cost_per_use: BlendedCost,
    /// Codex: purchased credits across its accounts, when any reported a balance.
    pub credit_balance: Option<f64>,
    /// Claude: extra usage spent this month across the accounts that have it turned on, in
    /// dollars, on top of `monthly_total`; None when none has.
    pub extra_usage_spent: Option<f64>,
    pub extra_usage_limit: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub accounts: Vec<Entry>,
    pub providers: Vec<ProviderSummary>,
    pub generated_at: DateTime<Utc>,
    /// Plan changes per provider (`advisor`).
    #[serde(default)]
    pub advice: Vec<crate::advisor::ProviderAdvice>,
    /// What the plans have cost month by month (`ledger`), when the app has a ledger.
    pub spend: Option<crate::ledger::Summary>,
    /// Which of the user's computers could share one plan (`machine_load`), set by the app while
    /// in-use status is shared; empty otherwise.
    pub machines: Vec<crate::machine_load::MachineAdvice>,
}

/// A Codex plan with no use in the live week and none on this PC for this long reads as unused
/// while SlopBar's own history is still too short, labelled as resting on local history.
const LOCAL_IDLE_DAYS: i64 = 14;

/// Whether the live weekly window shows nothing used in the past week.
fn idle_now(acc: &AccountUsage, now: DateTime<Utc>) -> bool {
    if acc.stale || acc.error.is_some() { return false; }
    let read_at = acc.fetched_at.unwrap_or(now);
    acc.windows.iter().any(|w| w.kind == "weekly" && w.used_percent <= 0.0 && w.window_seconds.map_or(true, |s| s == WEEK_SECONDS)
        && w.resets_at.is_some_and(|r| ((r - read_at).num_seconds() - WEEK_SECONDS).abs() <= IDLE_SLACK_SECONDS))
}

/// Adds the weeks read from local rollouts that SlopBar did not watch itself. A week it watched
/// wins: its own readings span the whole week, the rollouts only the hours Codex ran here.
fn with_local(h: &AccountHistory, extra: &[WindowRecord]) -> AccountHistory {
    let span = |r: &WindowRecord| (if r.idle { r.first_obs } else { r.resets_at - chrono::Duration::seconds(WEEK_SECONDS) }, r.resets_at);
    let mut merged = h.clone();
    for w in extra {
        let (s, e) = span(w);
        let watched = h.windows.iter().filter(|r| r.kind == w.kind).any(|r| {
            let (rs, re) = span(r);
            (e.min(re) - s.max(rs)).num_hours() >= 24
        });
        if !watched { merged.windows.push(w.clone()); }
    }
    merged
}

pub fn report(snapshot: &Snapshot, history: &History, settings: &Settings, local: Option<&crate::codex_local::Local>, now: DateTime<Utc>) -> Report {
    let empty = AccountHistory::default();
    let mut accounts: Vec<Entry> = snapshot.accounts.iter().map(|acc| {
        let prefs = settings.subscriptions.get(&pref_key(acc.provider, &acc.id)).cloned().unwrap_or_default();
        let h = history.accounts.get(&history_key(acc.provider, &acc.id)).unwrap_or(&empty);
        // Before this PC's Codex rollouts fill gaps: a share rests on weeks SlopBar watched.
        let share = ShareBasis::of(acc, h, now);
        let kind = plan_kind(acc.plan.as_deref());
        let paid = kind == PlanKind::Personal;
        let monthly_cost = prefs.monthly_cost.or_else(|| list_price(acc).filter(|_| paid));
        let local = local.filter(|_| acc.provider == Provider::Codex);
        let merged = local.map(|l| with_local(h, l.weeks_for(&acc.id)));
        let h = merged.as_ref().unwrap_or(h);
        let activity = local.and_then(|l| l.activity(&acc.id, now));
        let idle_now = idle_now(acc, now);
        let mut assessment = assess(h, now);
        // This PC's history cannot see other machines: an account another SlopBar reports in use,
        // or whose usage rose while not in use here, is not called unused on local evidence.
        let seen_elsewhere = !acc.remote.is_empty() || acc.used_outside;
        if paid && assessment.verdict == Verdict::InsufficientData && idle_now && !seen_elsewhere
            && activity.as_ref().is_some_and(|a| a.days_idle.is_some_and(|d| d >= LOCAL_IDLE_DAYS)) {
            assessment.verdict = Verdict::Unused;
            assessment.confidence = Confidence::Low;
            assessment.basis = Basis::LocalCodex;
        }
        let renewal = if paid { next_renewal(acc, &prefs, now) } else { None };
        let ends_at = if paid { ends_at(acc, now) } else { None };
        let cost_per_use = monthly_cost.map(|c| cost_per_use(c, &assessment, activity.as_ref()));
        let (pool_weeks, pool_local) = week_peaks(h, pro_200(acc), now);
        // The same weeks as read, for what only measured weeks may ask for (`Pool::measured_demand_p90`).
        let (pool_measured, _) = week_peaks(h, false, now);
        // Only from when SlopBar watched it: before then, rollout weeks exist only for the accounts
        // used on this PC, and leaving the rest out would make the fleet look less busy.
        let pool_since = h.first_seen.map(|t| monday(t.date_naive()));
        let pool_changed = h.plan_since.map(|t| monday(t.date_naive()));
        let credits = (acc.provider == Provider::Codex).then(|| credit_info(acc.credits.as_deref(), h.credits.as_ref())).flatten();
        Entry {
            // Once the Advisor has run (below).
            renewal_warning: None,
            advised: None,
            kept: None,
            provider: acc.provider,
            id: acc.id.clone(),
            email: acc.email.clone(),
            alias: acc.alias.clone(),
            plan: plan_label(acc),
            plan_kind: kind,
            active: acc.active,
            stale: acc.stale,
            this_week: this_week(acc, now),
            assessment,
            days_tracked: h.first_seen.map_or(0, |t| (now - t).num_days().max(0)),
            renewal,
            provider_until: acc.billing.active_until,
            provider_checked: acc.billing.checked_at,
            store_billed: acc.billing.billing_type.as_deref().is_some_and(|t| t.contains("apple") || t.contains("google") || t.contains("app_store") || t.contains("play")),
            cost_entered: prefs.monthly_cost.is_some(),
            monthly_cost,
            cancel_after: prefs.cancel_after,
            ends_at,
            delinquent: acc.billing.delinquent == Some(true),
            plan_code: acc.billing.plan_code.clone(),
            idle_now,
            local: activity,
            allowance_change: allowance_change(acc, h, now),
            plan_weight: plan_weight(acc),
            cost_per_use,
            credits,
            extra_usage: acc.extra_usage.clone().filter(|_| acc.provider == Provider::Claude),
            pool_weeks,
            pool_measured,
            pool_local,
            pool_since,
            pool_changed,
            share,
        }
    }).collect();
    let mut providers: Vec<ProviderSummary> = Provider::ALL.into_iter().filter(|p| accounts.iter().any(|a| a.provider == *p)).map(|provider| {
        let paid: Vec<&Entry> = accounts.iter().filter(|a| a.provider == provider && a.plan_kind == PlanKind::Personal).collect();
        let exhausted = paid.iter().filter(|a| a.assessment.verdict == Verdict::ExhaustedWeekly).count();
        ProviderSummary {
            provider,
            paid: paid.len(),
            exhausted,
            unused: paid.iter().filter(|a| a.assessment.verdict == Verdict::Unused).count(),
            monthly_total: paid.iter().filter_map(|a| a.monthly_cost).sum(),
            unpriced: paid.iter().filter(|a| a.monthly_cost.is_none()).count(),
            // Once the Advisor has run (below).
            possible_savings: 0.0,
            pool: pool(provider, &paid, pool_buffer(exhausted), now),
            cost_per_use: blended_cost(&paid),
            credit_balance: accounts.iter().filter(|a| a.provider == provider).filter_map(|a| a.credits.as_ref()?.balance)
                .fold(None, |t, b| Some(t.unwrap_or(0.0) + b)),
            extra_usage_spent: sum_extra(&accounts, provider, |x| x.used),
            extra_usage_limit: sum_extra(&accounts, provider, |x| x.monthly_limit),
        }
    }).collect();
    let advice = crate::advisor::advise(&accounts, &providers);
    follow_advice(&mut accounts, &mut providers, &advice, now);
    Report { accounts, providers, generated_at: now, advice, spend: None, machines: vec![] }
}

/// Every per-plan claim follows the plan Advisor, which weighs each plan against the whole pool: a
/// plan it does not cancel, share or downgrade is never called unneeded or warned about as a
/// wasteful renewal (it may keep an unused plan to cover the busiest weeks), and what could be
/// saved is what its moves save.
fn follow_advice(accounts: &mut [Entry], providers: &mut [ProviderSummary], advice: &[crate::advisor::ProviderAdvice], now: DateTime<Utc>) {
    for e in accounts.iter_mut() {
        let a = advice.iter().find(|a| a.provider == e.provider);
        e.advised = a.and_then(|a| a.moves.iter().find(|m| m.id == e.id)).cloned();
        e.kept = a.and_then(|a| a.kept.iter().find(|k| k.id == e.id)).map(|k| k.because);
        e.assessment.renew_wasteful = e.advised.is_some();
        e.renewal_warning = renewal_warning(e.renewal.as_ref(), e.ends_at, e.advised.is_some(), e.lapsing_charge(), now);
    }
    for p in providers.iter_mut() {
        let a = advice.iter().find(|a| a.provider == p.provider);
        p.possible_savings = a.map_or(0.0, |a| a.monthly_saving);
        // While even 20% over the busiest weeks as measured is more than the plans hold, the
        // Advisor's shortage asks for that first: the pool says the same, not the 40% its floor keeps
        // for cuts.
        if a.and_then(|a| a.shortage.as_ref()).is_some_and(|s| s.cause == crate::advisor::ShortageCause::OverCapacity) {
            (p.pool.plans_needed, p.pool.spare_percent, p.pool.buffer_percent) = sizing(p.pool.measured_demand_p90, POOL_BUFFER);
        }
    }
}

fn sum_extra(accounts: &[Entry], provider: Provider, f: impl Fn(&crate::model::ExtraUsage) -> Option<f64>) -> Option<f64> {
    accounts.iter().filter(|a| a.provider == provider).filter_map(|a| a.extra_usage.as_ref().filter(|x| x.active()).and_then(&f))
        .fold(None, |t, v| Some(t.unwrap_or(0.0) + v))
}

/// The provider pages where a plan is managed or cancelled. Fixed here, so nothing the window or
/// an agent passes can choose where the browser goes.
pub fn billing_page(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "https://claude.ai/settings/billing",
        Provider::Codex => "https://chatgpt.com/#settings/Account",
        Provider::Gemini => "https://one.google.com/settings",
    }
}

/// Claude's usage page, where claude.ai (and Claude Desktop, which shows claude.ai) lists the plan's
/// usage and the banked resets of the account signed in there: Claude lists those to its own
/// clients only, not to SlopBar. Fixed here, as the billing pages; Claude Code itself points there.
pub const CLAUDE_USAGE_PAGE: &str = "https://claude.ai/settings/usage";

/// Accounts whose plan the user is letting lapse, past its last paid day: automatic switching
/// must not move onto them.
pub fn lapsed(settings: &Settings, provider: Provider, id: &str, now: DateTime<Utc>) -> bool {
    settings.subscriptions.get(&pref_key(provider, id)).and_then(|p| p.cancel_after).is_some_and(|d| d < now.date_naive())
}

// ---------------------------------------------------------------------------------------------
// Pool sizing, cost per use and purchased credits

/// The plan pool sizing counts in for each provider: its largest common tier.
pub fn reference_plan(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "Max 20x",
        Provider::Codex => "Pro 200",
        Provider::Gemini => "AI Ultra",
    }
}

/// One week of this plan's allowance in weeks of the reference plan ("plan-weeks"), so usage on
/// different tiers adds up. Assumptions, since neither provider publishes absolute allowances:
/// where the provider states the multiple, that multiple (Claude sells Max as 5x and 20x Pro's
/// usage, so Pro = 1/20 and Max 5x = 1/4 of Max 20x); otherwise the list price ratio (ChatGPT
/// Plus = 0.1, Pro 100 = 0.5 and Pro 500 = 2.5 of Pro 200; Google AI Pro = 0.08 of AI Ultra).
pub fn plan_weight(acc: &AccountUsage) -> Option<f64> {
    tier_weight(acc.provider, &plan_label(acc)?)
}

/// Every tier with a known weight (`plan_weight`): its provider, its name as `plan_label` gives it,
/// and its weight. Each provider's weights differ, so a weight names its tier (`tier_of`).
const TIER_WEIGHTS: [(Provider, &str, f64); 9] = [
    (Provider::Claude, "Pro", 0.05),
    (Provider::Claude, "Max 5x", 0.25),
    (Provider::Claude, "Max 20x", 1.0),
    (Provider::Codex, "Plus", 0.1),
    (Provider::Codex, "Pro 100", 0.5),
    (Provider::Codex, "Pro 200", 1.0),
    (Provider::Codex, "Pro 500", 2.5),
    (Provider::Gemini, "AI Pro", 0.08),
    (Provider::Gemini, "AI Ultra", 1.0),
];

/// The weight of the provider's tier named `label` (`plan_label`), when it is known.
pub(crate) fn tier_weight(provider: Provider, label: &str) -> Option<f64> {
    TIER_WEIGHTS.iter().find(|(p, l, _)| *p == provider && *l == label).map(|(_, _, w)| *w)
}

/// The provider's tier of this weight (`tier_weight`).
pub(crate) fn tier_of(provider: Provider, weight: f64) -> Option<&'static str> {
    TIER_WEIGHTS.iter().find(|(p, _, w)| *p == provider && (w - weight).abs() < 1e-9).map(|(_, l, _)| *l)
}

/// Pool sizing looks at this many of the latest weeks, needs `POOL_MIN_WEEKS` of them, takes the
/// `POOL_PERCENTILE` busiest and adds `POOL_BUFFER` on top.
pub const POOL_WEEKS: usize = 8;
pub const POOL_MIN_WEEKS: u8 = 2;
pub const POOL_PERCENTILE: f64 = 0.9;
pub const POOL_BUFFER: f64 = 0.2;

/// The spare kept over the busiest weeks: `POOL_BUFFER`, doubled while any of the provider's paid
/// plans keeps running out (its use is cut short, so real demand is higher than measured). The
/// pool's size and the Advisor's floor both use it, so a plan the Advisor keeps for the busiest
/// weeks never reads as one to spare in "your usage fits in N plans".
pub fn pool_buffer(exhausted: usize) -> f64 {
    if exhausted > 0 { 2.0 * POOL_BUFFER } else { POOL_BUFFER }
}

/// A week counts only when accounts holding at least this share of the plans were watched in it.
const POOL_COVERAGE: f64 = 0.5;

fn monday(d: NaiveDate) -> NaiveDate {
    d - chrono::Duration::days(d.weekday().num_days_from_monday() as i64)
}

/// Each completed weekly window watched closely enough to count, by the Monday of the UTC week
/// it reset in: accounts reset on different days, but each has one window ending per week. When
/// an idle stretch and a real window end in the same week, the higher peak. With `pro_200`, a week
/// that began before Pro 200's allowance cut counts against the new, smaller allowance
/// (`PRO_200_NEW_ALLOWANCE`), exactly as `busiest` counts it; without, every week as read.
fn week_peaks(h: &AccountHistory, pro_200: bool, now: DateTime<Utc>) -> (BTreeMap<NaiveDate, f64>, BTreeSet<NaiveDate>) {
    let cut = pro_200_cut();
    let mut out = BTreeMap::new();
    let mut local = BTreeSet::new();
    for r in h.windows.iter().filter(|r| r.kind == "weekly" && r.resets_at <= now && r.counts() && on_this_plan(h, r)) {
        let began = r.resets_at - chrono::Duration::seconds(WEEK_SECONDS);
        let counted = if pro_200 && began < cut { r.peak / PRO_200_NEW_ALLOWANCE } else { r.peak };
        let week = monday((r.resets_at - chrono::Duration::seconds(1)).date_naive());
        let peak = out.entry(week).or_insert(0.0);
        *peak = f64::max(*peak, counted);
        if r.local { local.insert(week); }
    }
    (out, local)
}

/// How many plans a provider's usage needs: "your usage fits in N plans; you hold M".
#[derive(Debug, Clone, Serialize)]
pub struct Pool {
    /// The plan the numbers count in (`reference_plan`).
    pub unit: &'static str,
    /// Paid plans held, in that unit.
    pub plans_held: f64,
    /// Paid plans whose tier has no known weight, left out of every number.
    pub unweighted: usize,
    /// Recent completed weeks the demand rests on, out of `POOL_WEEKS`.
    pub weeks_used: u8,
    pub weeks_needed: u8,
    /// Of those, weeks where an account not watched was filled in from its own typical week.
    pub weeks_estimated: u8,
    /// The busiest weeks' total use (90th percentile), in plan-weeks, or this week's so far when
    /// that is already higher, each week as `week_peaks` counts it: a Codex Pro 200 week begun
    /// before its allowance cut against the new allowance, about double what it read. None with
    /// fewer than `POOL_MIN_WEEKS` weeks: not enough history. The Advisor's floor rests on it, so no
    /// cancel, share or downgrade leaves less than those weeks need.
    pub demand_p90: Option<f64>,
    /// The same percentile with every week as read, without that conversion: equal to `demand_p90`
    /// unless a Pro 200 week before the cut is among them. Advice to add or upgrade (the Advisor's
    /// shortage) rests on it alone: the new allowance is a third-party estimate
    /// (`PRO_200_NEW_ALLOWANCE`) and weeks since the cut are measured, so the estimate may keep a
    /// plan but never asks for one (the one-way rule).
    pub measured_demand_p90: Option<f64>,
    /// This week's use so far across the plans, in plan-weeks.
    pub live_demand: Option<f64>,
    /// Plans that cover `demand_p90` with `buffer_percent` to spare, as the floor does; beyond the
    /// whole plans that renew, only as many as `measured_demand_p90` needs (`pool_sizing`).
    pub plans_needed: Option<u32>,
    /// The spare `plans_needed` keeps, in percent: 20, or 40 while any paid plan keeps running out,
    /// as the Advisor's floor (`pool_buffer`); 20 again while the plans hold less than even that,
    /// as the Advisor's shortage asks for first (`follow_advice`).
    pub buffer_percent: f64,
    /// How far `plans_needed` exceeds the busiest weeks, in percent: `demand_p90`, used up to
    /// `plans_needed` at most, or `measured_demand_p90` when that is higher (`one_way`).
    pub spare_percent: Option<f64>,
    pub confidence: Confidence,
    /// `LocalCodex` when a counted week includes one read from this PC's Codex rollouts.
    pub basis: Basis,
}

/// Sums each recent week's peak across the paid plans, weighted by `plan_weight`, and sizes the
/// pool from its 90th percentile. A week counts when accounts holding at least half the plans
/// (of those SlopBar knew by then) were watched in it; an account missing from a counted week is
/// filled in with the median of its own counted weeks, and the confidence says so. Every week is
/// summed twice, from the same weeks and fill-ins: as `week_peaks` counts it for each plan
/// (`demand_p90`), and as read (`measured_demand_p90`).
fn pool(provider: Provider, paid: &[&Entry], buffer: f64, now: DateTime<Utc>) -> Pool {
    let weighted: Vec<(&Entry, f64)> = paid.iter().filter_map(|e| Some((*e, e.plan_weight?))).collect();
    let plans_held = weighted.iter().map(|(_, w)| w).sum::<f64>();
    let renewing = weighted.iter().filter(|(e, _)| e.renews()).map(|(_, w)| w).sum::<f64>();
    let median_of = |weeks: &BTreeMap<NaiveDate, f64>| median(&weeks.values().copied().collect::<Vec<_>>());
    let medians: Vec<(Option<f64>, Option<f64>)> = weighted.iter().map(|(e, _)| (median_of(&e.pool_weeks), median_of(&e.pool_measured))).collect();
    let all: BTreeSet<NaiveDate> = weighted.iter().flat_map(|(e, _)| e.pool_weeks.keys().copied()).collect();
    // Each counted week's total: as counted, and as read.
    let mut demands: Vec<(f64, f64)> = Vec::new();
    let mut estimated = 0u8;
    let mut local = false;
    for week in all.iter().rev().take(POOL_WEEKS) {
        let known: Vec<usize> = (0..weighted.len()).filter(|&i| weighted[i].0.pool_since.is_some_and(|s| s <= *week)).collect();
        let held: f64 = known.iter().map(|&i| weighted[i].1).sum();
        let watched: f64 = known.iter().filter(|&&i| weighted[i].0.pool_weeks.contains_key(week)).map(|&i| weighted[i].1).sum();
        if held <= 0.0 || watched < held * POOL_COVERAGE { continue; }
        let mut filled = false;
        let demand = known.iter().map(|&i| {
            let (e, w) = weighted[i];
            match (e.pool_weeks.get(week), e.pool_measured.get(week)) {
                (Some(p), Some(m)) => (p / 100.0 * w, m / 100.0 * w),
                _ => {
                    filled = true;
                    // A week before the plan changed was a share of another allowance and is left out:
                    // counted as the whole plan, so no cut rests on the gap (its median would read the
                    // weeks on the new plan only, or nothing yet).
                    if e.pool_changed.is_some_and(|c| *week < c) { (w, w) } else {
                        let (p, m) = medians[i];
                        (p.unwrap_or(0.0) / 100.0 * w, m.unwrap_or(0.0) / 100.0 * w)
                    }
                }
            }
        }).fold((0.0, 0.0), |(d, m), (x, y)| (d + x, m + y));
        estimated += filled as u8;
        local |= known.iter().any(|&i| weighted[i].0.pool_local.contains(week));
        demands.push(demand);
    }
    let weeks_used = demands.len() as u8;
    let live: Vec<f64> = weighted.iter().filter(|(e, _)| !e.stale)
        .filter_map(|(e, w)| e.this_week.as_ref().filter(|t| t.resets_at.map_or(true, |r| r > now)).map(|t| t.used_percent / 100.0 * w)).collect();
    let live_demand = (!live.is_empty()).then(|| live.iter().sum::<f64>());
    let p90 = |pick: fn(&(f64, f64)) -> f64| (weeks_used >= POOL_MIN_WEEKS).then(|| {
        let p = percentile(&demands.iter().map(pick).collect::<Vec<_>>(), POOL_PERCENTILE);
        live_demand.map_or(p, |l| p.max(l))
    });
    let (demand_p90, measured_demand_p90) = (p90(|d| d.0), p90(|d| d.1));
    let (plans_needed, spare_percent, buffer_percent) = pool_sizing(demand_p90, measured_demand_p90, renewing, buffer);
    let confidence = if weeks_used >= RECENT as u8 && estimated == 0 { Confidence::High } else { Confidence::Low };
    Pool { unit: reference_plan(provider), plans_held, unweighted: paid.len() - weighted.len(), weeks_used,
        weeks_needed: POOL_MIN_WEEKS, weeks_estimated: estimated, demand_p90, measured_demand_p90, live_demand, plans_needed, buffer_percent, spare_percent, confidence,
        basis: if local { Basis::LocalCodex } else { Basis::Observed } }
}

/// Plans of the reference tier that cover `demand` with `buffer` to spare, how far they exceed it
/// in percent, and the buffer in percent.
fn sizing(demand: Option<f64>, buffer: f64) -> (Option<u32>, Option<f64>, f64) {
    let needed = demand.map(|d| ((d * (1.0 + buffer) - 1e-9).ceil() as u32).max(1));
    let spare = demand.zip(needed).filter(|(d, _)| *d > 0.0).map(|(d, n)| (n as f64 / d - 1.0) * 100.0);
    (needed, spare, (buffer * 100.0).round())
}

/// The pool's size, by the one-way rule (`Pool::measured_demand_p90`): the plans that cover
/// `demand` (the busiest weeks as counted) with `buffer` to spare, as the Advisor's floor keeps
/// them, so a plan kept for those weeks never reads as one to spare; but the estimate alone never
/// needs more than the whole plans that renew (`renewing`), so beyond them only as many as
/// `measured` needs. The spare is over the demand those plans are set against (`one_way`).
fn pool_sizing(demand: Option<f64>, measured: Option<f64>, renewing: f64, buffer: f64) -> (Option<u32>, Option<f64>, f64) {
    let (needed, _, buffer_percent) = sizing(demand, buffer);
    let (least, _, _) = sizing(measured, buffer);
    let whole = (renewing + 1e-9).floor() as u32;
    let needed = needed.zip(least).map(|(n, l)| n.min(l.max(whole)));
    let over = demand.zip(measured).zip(needed).map(|((d, m), n)| one_way(m, d, n as f64));
    let spare = over.zip(needed).filter(|(d, _)| *d > 0.0).map(|(d, n)| (n as f64 / d - 1.0) * 100.0);
    (needed, spare, buffer_percent)
}

/// The busiest weeks to set against `room` (plans, in the reference tier) by the one-way rule
/// (`Pool::measured_demand_p90`): as `counted` (Codex Pro 200's weeks before its allowance cut against
/// the new allowance) as far as `room` goes, which may use up the spare but never shows a shortfall
/// of its own; past `room`, only as far as `measured`, the weeks as read.
pub(crate) fn one_way(measured: f64, counted: f64, room: f64) -> f64 {
    measured.max(counted.min(room))
}

/// Nearest-rank percentile: with fewer than ten weeks the 90th is the busiest week.
fn percentile(values: &[f64], p: f64) -> f64 {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let rank = ((p * v.len() as f64).ceil() as usize).clamp(1, v.len().max(1));
    v.get(rank - 1).copied().unwrap_or(0.0)
}

// ---------------------------------------------------------------------------------------------
// Room to share

/// The week in progress counts toward a share at its pace only once this many days of it have
/// passed: read sooner, a busy morning's pace reads as a week that runs out.
const PACE_DAYS: i64 = 3;

/// A Codex Pro 200 plan, whose weeks before its allowance cut (`PRO_200_LAST_DAY`) were measured
/// against the previous, larger allowance.
pub(crate) fn pro_200(acc: &AccountUsage) -> bool {
    acc.provider == Provider::Codex && acc.plan.as_deref() == Some("pro")
}

/// The first moment of Pro 200's new allowance: the day after `PRO_200_LAST_DAY`, UTC.
pub(crate) fn pro_200_cut() -> DateTime<Utc> {
    let (y, m, d) = PRO_200_LAST_DAY;
    NaiveDate::from_ymd_opt(y, m, d).and_then(|d| d.succ_opt()).and_then(|d| d.and_hms_opt(0, 0, 0))
        .map_or(DateTime::<Utc>::MIN_UTC, |t| Utc.from_utc_datetime(&t))
}

/// An account's busiest recent week for each weekly window kind it has ("weekly" first, then
/// Claude's model caps), in percent of its plan's allowance: the latest `POOL_WEEKS` completed
/// weeks this computer watched closely enough to count, one per UTC week as pool sizing reads them
/// (`week_peaks`). Weeks read from this PC's Codex rollouts are left out, as they miss use anywhere
/// else. A Codex Pro 200 week that began before the allowance cut counts against the new, smaller
/// allowance (`PRO_200_NEW_ALLOWANCE`), as pool sizing counts it too, so a week that fit the old one
/// is not taken for room it no longer has.
pub(crate) fn busiest(h: &AccountHistory, pro_200: bool, now: DateTime<Utc>) -> Vec<(String, f64)> {
    let cut = pro_200_cut();
    KINDS.iter().filter_map(|kind| {
        let mut weeks: BTreeMap<NaiveDate, f64> = BTreeMap::new();
        for r in h.windows.iter().filter(|r| r.kind == *kind && !r.local && r.resets_at <= now && r.counts()) {
            let began = r.resets_at - chrono::Duration::seconds(WEEK_SECONDS);
            let peak = if pro_200 && began < cut { r.peak / PRO_200_NEW_ALLOWANCE } else { r.peak };
            let week = weeks.entry(monday((r.resets_at - chrono::Duration::seconds(1)).date_naive())).or_insert(0.0);
            *week = week.max(peak);
        }
        weeks.values().rev().take(POOL_WEEKS).copied().reduce(f64::max).map(|p| (kind.to_string(), p))
    }).collect()
}

/// A week's peak is the week's own only when this computer read it this close to its reset: use
/// after the last reading (this PC asleep, its SlopBar closed) is missing from it.
pub(crate) const END_READ_SECONDS: i64 = 12 * 3600;

/// Never ran out: in every one of its busiest recent weeks (`busiest`, model caps included) the
/// account stayed under its limits, whichever computers its use came from, and there are enough
/// weeks to go on: `assess`'s high confidence (the latest `RECENT` completed weeks, watched for most
/// of their hours), and at least `RECENT` distinct weeks among the latest `POOL_WEEKS` whose end was
/// read within `END_READ_SECONDS` of their reset (idle stretches end when use begins, so they are
/// no evidence), so a week whose end went unread cannot pass for a light one. Any reading at a limit
/// in those weeks, however briefly watched, ends it, and so does a change of plan within them (their
/// shares were of another allowance). Only such accounts are paired by the plan advisor. `h` must
/// be the history SlopBar polled itself, without weeks from this PC's Codex rollouts.
pub(crate) fn room(h: &AccountHistory, busiest: &[(String, f64)], now: DateTime<Utc>) -> bool {
    let since = now - chrono::Duration::weeks(POOL_WEEKS as i64);
    let ends_read: BTreeSet<NaiveDate> = h.windows.iter()
        .filter(|r| r.kind == "weekly" && !r.local && !r.idle && r.resets_at <= now && r.resets_at > since && r.counts()
            && (r.resets_at - r.last_obs).num_seconds() <= END_READ_SECONDS)
        .map(|r| monday((r.resets_at - chrono::Duration::seconds(1)).date_naive()))
        .collect();
    let limited = h.windows.iter().any(|r| KINDS.contains(&r.kind.as_str()) && r.resets_at > since && r.hit_limit());
    assess(h, now).confidence == Confidence::High && ends_read.len() >= RECENT && !limited
        && h.plan_since.is_none_or(|t| t <= since)
        && !busiest.is_empty() && busiest.iter().all(|(_, p)| *p < LIMIT_PERCENT)
}

/// Sets each account's `room_to_share`: it never ran out (`room`: no reading at a limit, no change
/// of plan, enough weeks whose end was read, all in the latest 8 weeks), and its busiest recent
/// weeks, or the week in progress at its use so far or its pace once `PACE_DAYS` have passed, leave
/// the 20% spare every share keeps (`POOL_BUFFER`) in every weekly limit. The computers on such an
/// account share it within its limits; one that came close to a limit is no planned share. The
/// run-out forecast (`runs_out_at`) is left out: it follows the last hours' pace, so a burst would
/// make a share a conflict for an hour, and the week's own pace already counts from day 3.
pub fn attach_room(snapshot: &mut Snapshot, history: &History, now: DateTime<Utc>) {
    for acc in snapshot.accounts.iter_mut() {
        acc.room_to_share = history.accounts.get(&history_key(acc.provider, &acc.id)).is_some_and(|h| {
            let basis = ShareBasis::of(acc, h, now);
            basis.room && basis.load().iter().all(|(_, p)| p * (1.0 + POOL_BUFFER) <= 100.0 + 1e-9)
        });
    }
}

/// The week in progress for each weekly window kind, in percent: its use so far, or its pace (use
/// over the share of the week gone) once `PACE_DAYS` have passed when that is higher. A stale or
/// failed reading keeps its last windows, read when they were (`fetched_at`): they are the least
/// this week has used, and a share must not look roomier for a reading that failed.
fn live_weeks(acc: &AccountUsage, now: DateTime<Utc>) -> Vec<(String, f64)> {
    let read_at = acc.fetched_at.unwrap_or(now).min(now);
    acc.windows.iter()
        .filter(|w| KINDS.contains(&w.kind.as_str()) && w.window_seconds.is_none_or(|s| s == WEEK_SECONDS))
        .filter_map(|w| Some((w.kind.clone(), live_week(w.used_percent, w.resets_at?, read_at, now)?)))
        .collect()
}

/// One weekly window still running at `now`, read at `read_at` with `used` percent gone: that use,
/// or its pace (use over the share of the week gone by the reading) once `PACE_DAYS` have passed
/// when that is higher. None for a window that has reset.
pub(crate) fn live_week(used: f64, resets_at: DateTime<Utc>, read_at: DateTime<Utc>, now: DateTime<Utc>) -> Option<f64> {
    if resets_at <= now { return None; }
    let elapsed = WEEK_SECONDS - (resets_at - read_at.min(now)).num_seconds();
    let pace = (PACE_DAYS * 86400..=WEEK_SECONDS).contains(&elapsed).then(|| used * WEEK_SECONDS as f64 / elapsed as f64);
    Some(pace.map_or(used, |p| p.max(used)))
}

/// What sharing this account rests on, for the plan advisor (`advisor`): its busiest recent weeks,
/// the week in progress, and whether it may be shared at all. Not part of the report.
#[derive(Debug, Clone, Default)]
pub(crate) struct ShareBasis {
    /// `busiest`, per weekly window kind.
    pub busiest: Vec<(String, f64)>,
    /// `live_weeks`, per weekly window kind.
    pub live: Vec<(String, f64)>,
    /// `room`.
    pub room: bool,
    /// The reading is fresh: neither stale nor failed.
    pub fresh: bool,
    /// Use came from where none of the user's computers had it signed in (`used_outside`,
    /// `unexpected`): moving the computers on it would not move that use.
    pub outside: bool,
}

impl ShareBasis {
    fn of(acc: &AccountUsage, observed: &AccountHistory, now: DateTime<Utc>) -> ShareBasis {
        let busiest = busiest(observed, pro_200(acc), now);
        ShareBasis {
            room: room(observed, &busiest, now),
            busiest,
            live: live_weeks(acc, now),
            fresh: !acc.stale && acc.error.is_none(),
            outside: acc.used_outside || acc.unexpected.is_some(),
        }
    }

    /// The share of the plan to plan for, per weekly window kind: the busiest recent week, or the
    /// week in progress when that is already higher.
    pub(crate) fn load(&self) -> Vec<(String, f64)> {
        let mut out = self.busiest.clone();
        for (kind, p) in &self.live {
            match out.iter_mut().find(|(k, _)| k == kind) {
                Some((_, q)) => *q = q.max(*p),
                None => out.push((kind.clone(), *p)),
            }
        }
        out
    }
}

/// A month in weeks and days, for spreading a monthly price over use.
const WEEKS_PER_MONTH: f64 = 4.35;
const DAYS_PER_MONTH: f64 = 30.44;

/// What a plan costs for the use it gets.
#[derive(Debug, Clone, Serialize)]
pub struct CostPerUse {
    /// Dollars per 1% of this plan's weekly allowance used: the monthly cost over a month
    /// (`WEEKS_PER_MONTH`) of its average weekly peak. None until the verdict has its weeks, or
    /// when nothing was used.
    pub per_percent: Option<f64>,
    /// Codex: dollars per thread the Codex CLI on this PC ran for it in the last 28 days, the
    /// monthly cost scaled to 28 days. This PC only: threads elsewhere are not counted.
    pub per_local_thread: Option<f64>,
}

fn cost_per_use(monthly: f64, a: &Assessment, local: Option<&crate::codex_local::LocalActivity>) -> CostPerUse {
    let used = a.average_peak.filter(|p| *p > 0.0 && a.verdict != Verdict::InsufficientData);
    CostPerUse {
        per_percent: used.map(|p| monthly / (WEEKS_PER_MONTH * p)),
        per_local_thread: local.filter(|l| l.threads_28d > 0).map(|l| monthly * 28.0 / DAYS_PER_MONTH / l.threads_28d as f64),
    }
}

/// Cost per use across a provider's paid plans.
#[derive(Debug, Clone, Default, Serialize)]
pub struct BlendedCost {
    /// Dollars per 1% of one reference plan's week used (`Pool::unit`): the cost of every plan
    /// with a verdict over their weighted use, so idle plans raise it.
    pub per_plan_percent: Option<f64>,
    /// Codex: dollars per thread on this PC over the plans it has threads for. This PC only.
    pub per_local_thread: Option<f64>,
}

fn blended_cost(paid: &[&Entry]) -> BlendedCost {
    let judged: Vec<(f64, f64)> = paid.iter().filter(|e| e.assessment.verdict != Verdict::InsufficientData)
        .filter_map(|e| Some((e.monthly_cost?, e.assessment.average_peak? * e.plan_weight?))).collect();
    let used: f64 = judged.iter().map(|(_, u)| u).sum();
    let local: Vec<(f64, u32)> = paid.iter().filter_map(|e| Some((e.monthly_cost?, e.local.as_ref()?.threads_28d))).collect();
    let threads: u32 = local.iter().map(|(_, t)| t).sum();
    BlendedCost {
        per_plan_percent: (used > 0.0).then(|| judged.iter().map(|(c, _)| c).sum::<f64>() / (WEEKS_PER_MONTH * used)),
        per_local_thread: (threads > 0).then(|| local.iter().map(|(c, _)| c).sum::<f64>() * 28.0 / DAYS_PER_MONTH / threads as f64),
    }
}

/// Purchased Codex credits as the report shows them. No dollar value: OpenAI's Codex pricing page
/// (https://learn.chatgpt.com/docs/pricing, checked 2026-10-21) says credit purchase prices
/// "depend on your plan or agreement", and the $40 per 1,000 credits seen in third-party posts is
/// not confirmed by OpenAI, so a balance is never priced here.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CreditInfo {
    /// The live balance, when the provider reported a number.
    pub balance: Option<f64>,
    pub unlimited: bool,
    /// Spent since `since`, from the balances SlopBar has read.
    pub spent: Option<f64>,
    pub since: Option<DateTime<Utc>>,
}

fn parse_balance(raw: &str) -> Option<f64> {
    raw.trim().replace(',', "").parse::<f64>().ok().filter(|b| b.is_finite() && *b >= 0.0)
}

/// Keeps the latest balance and adds every drop to what was spent. A rise is a purchase: it is
/// not spending, and the count carries on from the new balance. Credits that expire count as spent.
fn note_credits(h: &mut AccountHistory, balance: f64, now: DateTime<Utc>) {
    match &mut h.credits {
        Some(m) => {
            if balance < m.balance { m.spent += m.balance - balance; }
            m.balance = balance;
            m.at = now;
        }
        None => h.credits = Some(CreditMark { balance, at: now, spent: 0.0, since: now }),
    }
}

fn credit_info(live: Option<&str>, mark: Option<&CreditMark>) -> Option<CreditInfo> {
    let unlimited = live == Some("unlimited");
    let balance = live.and_then(parse_balance);
    if !unlimited && balance.is_none() && mark.is_none() { return None; }
    Some(CreditInfo {
        // Only the live figure: Codex reports none once the credits run out.
        balance,
        unlimited,
        spent: mark.filter(|_| !unlimited).map(|m| m.spent),
        since: mark.filter(|_| !unlimited).map(|m| m.since),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BillingHints, UsageWindow};
    use crate::test_support::TempDir;
    use chrono::Duration;

    fn days(n: i64) -> Duration { Duration::days(n) }
    fn day(billing_day: Option<u8>) -> crate::settings::Subscription { crate::settings::Subscription { billing_day, ..Default::default() } }

    fn at(s: &str) -> DateTime<Utc> { DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc) }

    fn reading(kind: &str, percent: f64, resets_at: DateTime<Utc>) -> AccountUsage {
        AccountUsage {
            id: "a1".into(), provider: Provider::Claude, email: Some("test@example.invalid".into()), alias: None,
            plan: Some("pro".into()), org: None, active: false, sources: vec![],
            windows: vec![UsageWindow { kind: kind.into(), window_seconds: None, used_percent: percent, resets_at: Some(resets_at) }],
            credits: None, resets: vec![], error: None, monitor_error: None, stale: false, fetched_at: None,
            monitor_connected: true, monitor_ends_at: None, monitor_renewal: None, billing: BillingHints::default(), remote: vec![], overlap: vec![], shared: None, covered_by: None, used_outside: false, runs_out_at: None, unexpected: None, cli_rejected: false, cli_access_expired: false, cli_ends_at: None, cli_renewal: None, extra_usage: None, leased: None, desktop: false, seats: None, resets_withheld: false, resets_read_at: None, room_to_share: false,
        }
    }

    /// A week watched every hour for `hours` hours (spread over the days they span), peaking at `peak`.
    fn week(h: &mut AccountHistory, kind: &str, end: DateTime<Utc>, peak: f64, hours: i64) {
        let start = end - days(7);
        for i in 0..hours {
            let now = start + Duration::hours(i * 7 * 24 / hours.max(1));
            observe(h, &reading(kind, peak * (i + 1) as f64 / hours as f64, end), now);
        }
    }

    fn weeks(peaks: &[f64], hours: i64) -> (AccountHistory, DateTime<Utc>) {
        let mut h = AccountHistory::default();
        let mut end = at("2026-09-07T00:00:00Z");
        for p in peaks { week(&mut h, "weekly", end, *p, hours); end += days(7); }
        (h, end - days(7) + Duration::hours(1))
    }

    #[test]
    fn the_sparkline_trail_keeps_one_reading_per_hour_for_a_week() {
        let mut h = AccountHistory::default();
        let start = at("2026-10-01T10:05:00Z");
        let resets = start + days(5);
        observe(&mut h, &reading("weekly", 10.0, resets), start);
        // A later reading in the same hour replaces the first; a session window is ignored.
        observe(&mut h, &reading("weekly", 12.0, resets), start + Duration::minutes(30));
        observe(&mut h, &reading("session", 80.0, resets), start + Duration::minutes(40));
        observe(&mut h, &reading("weekly", 20.0, resets), start + Duration::hours(2));
        assert_eq!(h.trail.iter().map(|p| p.used).collect::<Vec<_>>(), [12.0, 20.0]);
        // Stale readings add nothing; a week later the old points are gone.
        observe(&mut h, &AccountUsage { stale: true, ..reading("weekly", 50.0, resets) }, start + Duration::hours(3));
        assert_eq!(h.trail.len(), 2);
        let later = start + days(7) + Duration::hours(1);
        observe(&mut h, &reading("weekly", 3.0, later + days(6)), later);
        assert_eq!(h.trail.iter().map(|p| p.used).collect::<Vec<_>>(), [20.0, 3.0]);
        let mut history = History::default();
        // The history keys accounts as `Claude:id`; the pages look them up as `claude:id`.
        history.accounts.insert(history_key(Provider::Claude, "a1"), h);
        assert_eq!(sparklines(&history, later)["claude:a1"].len(), 2);
        assert!(sparklines(&history, later + days(8)).is_empty());
    }

    #[test]
    fn too_little_history_never_reads_as_unused() {
        assert_eq!(assess(&AccountHistory::default(), Utc::now()).verdict, Verdict::InsufficientData);
        let (one, now) = weeks(&[0.0], 100);
        let a = assess(&one, now);
        assert_eq!((a.verdict, a.weeks_counted, a.renew_wasteful), (Verdict::InsufficientData, 1, false));
        // Four idle weeks glimpsed for three hours each prove nothing.
        let (sparse, now) = weeks(&[0.0; 4], 3);
        assert_eq!(assess(&sparse, now).verdict, Verdict::InsufficientData);
    }

    #[test]
    fn weeks_watched_near_zero_are_unused() {
        let (h, now) = weeks(&[2.0, 0.0, 4.0, 1.0], 100);
        let a = assess(&h, now);
        // Whether renewing is wasteful is the Advisor's call, never one plan's verdict.
        assert_eq!((a.verdict, a.confidence, a.renew_wasteful), (Verdict::Unused, Confidence::High, false));
    }

    #[test]
    fn weeks_at_the_limit_are_exhausted_on_either_side_of_the_boundary() {
        let (h, now) = weeks(&[100.0, 40.0, 99.5, 60.0], 100);
        let a = assess(&h, now);
        assert_eq!((a.verdict, a.limit_weeks, a.renew_wasteful), (Verdict::ExhaustedWeekly, 2, false));
        let (h, now) = weeks(&[99.4, 40.0, 99.4, 60.0], 100);
        assert_eq!(assess(&h, now).verdict, Verdict::Healthy);
    }

    #[test]
    fn a_model_cap_that_runs_out_counts_but_never_makes_an_account_unused() {
        let (mut h, now) = weeks(&[60.0, 55.0, 70.0, 65.0], 100);
        let mut end = at("2026-09-07T00:00:00Z");
        for _ in 0..4 { week(&mut h, "weekly_opus", end, 100.0, 100); end += days(7); }
        let a = assess(&h, now);
        assert_eq!((a.verdict, a.sub_window_limited.as_deref()), (Verdict::ExhaustedWeekly, Some("weekly_opus")));
        let (mut h, now) = weeks(&[50.0, 45.0, 50.0, 55.0], 100);
        let mut end = at("2026-09-07T00:00:00Z");
        for _ in 0..4 { week(&mut h, "weekly_sonnet", end, 0.0, 100); end += days(7); }
        assert_eq!(assess(&h, now).verdict, Verdict::Healthy);
    }

    #[test]
    fn session_windows_and_odd_lengths_are_not_weekly_records() {
        let mut h = AccountHistory::default();
        let now = at("2026-09-01T00:00:00Z");
        observe(&mut h, &reading("session", 100.0, now + Duration::hours(3)), now);
        let mut odd = reading("weekly", 50.0, now + days(3));
        odd.windows[0].window_seconds = Some(18000);
        observe(&mut h, &odd, now);
        assert!(h.windows.is_empty());
    }

    #[test]
    fn a_low_median_is_underused_with_confidence_from_the_weeks_watched() {
        let (h, now) = weeks(&[20.0, 10.0, 22.0, 30.0], 100);
        let a = assess(&h, now);
        assert_eq!((a.verdict, a.confidence, a.renew_wasteful), (Verdict::Underused, Confidence::High, false));
        let (h, now) = weeks(&[20.0, 10.0, 22.0], 100);
        let a = assess(&h, now);
        assert_eq!((a.verdict, a.confidence, a.renew_wasteful), (Verdict::Underused, Confidence::Low, false));
    }

    #[test]
    fn stale_failed_and_unseen_readings_leave_history_alone() {
        let now = at("2026-09-01T00:00:00Z");
        let mut h = AccountHistory::default();
        let mut stale = reading("weekly", 80.0, now + days(3));
        stale.stale = true;
        observe(&mut h, &stale, now);
        let mut failed = reading("weekly", 80.0, now + days(3));
        failed.error = Some("http_500".into());
        observe(&mut h, &failed, now);
        assert!(h.first_seen.is_none());
        // A reset that has already passed is not a reading of the next window, let alone 0%.
        observe(&mut h, &reading("weekly", 0.0, now - Duration::hours(1)), now);
        assert!(h.windows.is_empty());
    }

    #[test]
    fn readings_of_one_window_fold_into_one_record_by_hour_and_day() {
        let start = at("2026-09-01T10:00:00Z");
        let end = start + days(5);
        let mut h = AccountHistory::default();
        for (minutes, percent) in [(0, 10.0), (20, 15.0), (50, 12.0), (70, 30.0), (60 * 25, 40.0)] {
            // Jitter in the reported reset must not split the window.
            observe(&mut h, &reading("weekly", percent, end + Duration::seconds(minutes)), start + Duration::minutes(minutes));
        }
        assert_eq!(h.windows.len(), 1);
        let r = &h.windows[0];
        assert_eq!((r.peak, r.hours, r.days), (40.0, 3, 2));
        observe(&mut h, &reading("weekly", 1.0, end + days(7)), end + Duration::hours(1));
        assert_eq!(h.windows.len(), 2);
        assert_eq!(h.windows[0].peak, 40.0);
    }

    /// Polls an idle account hourly for `hours` hours, the way each provider reports it.
    fn idle_polls(h: &mut AccountHistory, start: DateTime<Utc>, hours: i64, codex: bool) {
        for i in 0..hours {
            let now = start + Duration::hours(i);
            let mut acc = reading("weekly", 0.0, now + days(7));
            if codex { acc.windows[0].window_seconds = Some(WEEK_SECONDS); } else { acc.windows[0].resets_at = None; }
            observe(h, &acc, now);
        }
    }

    #[test]
    fn idle_weeks_are_recorded_and_judged_unused() {
        for codex in [true, false] {
            let mut h = AccountHistory::default();
            let start = at("2026-09-01T00:00:00Z");
            idle_polls(&mut h, start, 24 * 28, codex);
            let now = start + days(28) + Duration::hours(1);
            assert_eq!(h.windows.iter().filter(|r| r.resets_at <= now).count(), 4, "four idle weeks, not a record per poll");
            assert_eq!(assess(&h, now).verdict, Verdict::Unused);
        }
    }

    #[test]
    fn idle_polls_never_evict_real_weeks_and_usage_ends_the_idle_stretch() {
        let (mut h, now) = weeks(&[90.0; 12], 100);
        idle_polls(&mut h, now, 12, true);
        // Twelve polls make one idle record, which replaces only the single oldest week.
        assert_eq!(h.windows.iter().filter(|r| r.idle).count(), 1);
        assert_eq!(h.windows.iter().filter(|r| !r.idle).count(), KEEP - 1, "idle polls do not churn real weeks out");
        let later = now + Duration::hours(13);
        observe(&mut h, &reading("weekly", 3.0, later + days(7)), later);
        let idle = h.windows.iter().find(|r| r.idle).unwrap();
        assert_eq!(idle.resets_at, later);
        assert!(h.windows.iter().any(|r| !r.idle && r.resets_at > later && r.peak == 3.0));
    }

    #[test]
    fn only_the_latest_weeks_are_kept() {
        let (h, _) = weeks(&[10.0; 13], 2);
        assert_eq!(h.windows.len(), KEEP);
        assert_eq!(h.windows[0].resets_at, at("2026-09-14T00:00:00Z"));
    }

    #[test]
    fn the_store_round_trips_holds_no_identity_and_refuses_what_it_cannot_trust() {
        let dir = TempDir::new();
        let path = dir.0.join("usage-history.json");
        let mut history = History::default();
        let snapshot = Snapshot { accounts: vec![reading("weekly", 42.0, at("2026-09-08T00:00:00Z"))], updated_at: None };
        let valid = ["Claude:a1".to_string()].into_iter().collect();
        record(&mut history, &snapshot, &valid, at("2026-09-02T00:00:00Z"));
        save_to(&path, &history).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains('@'), "{text}");
        assert_eq!(load_from(&path).accounts["Claude:a1"].windows[0].peak, 42.0);
        std::fs::write(&path, br#"{"version":9,"accounts":{"x":{}}}"#).unwrap();
        assert!(load_from(&path).accounts.is_empty());
        record(&mut history, &Snapshot::default(), &Default::default(), at("2026-09-10T00:00:00Z"));
        assert_eq!(history.accounts.len(), 1, "a login missing for a while keeps its history");
        record(&mut history, &Snapshot::default(), &Default::default(), at("2026-09-17T00:00:01Z"));
        assert!(history.accounts.is_empty(), "removed accounts are forgotten after two weeks");
    }

    #[test]
    fn renewal_prefers_the_billing_day_then_the_provider_then_an_estimate() {
        let now = at("2026-10-20T12:00:00Z");
        let mut acc = reading("weekly", 0.0, now);
        assert!(next_renewal(&acc, &day(None), now).is_none());
        acc.billing.started_at = Some(at("2026-08-03T09:00:00Z"));
        let r = next_renewal(&acc, &day(None), now).unwrap();
        assert_eq!((r.at, r.source), (at("2026-11-03T09:00:00Z"), DateSource::Estimated));
        acc.billing.active_until = Some(at("2026-10-28T00:00:00Z"));
        assert_eq!(next_renewal(&acc, &day(None), now).unwrap().source, DateSource::Provider);
        // A provider date that has passed is stale: count on from it, labelled as an estimate.
        acc.billing.active_until = Some(at("2026-10-18T21:26:13Z"));
        let r = next_renewal(&acc, &day(None), now).unwrap();
        assert_eq!((r.at, r.source), (at("2026-11-18T21:26:13Z"), DateSource::Estimated));
        let r = next_renewal(&acc, &day(Some(31)), now).unwrap();
        assert_eq!((r.at, r.source), (at("2026-10-31T00:00:00Z"), DateSource::Entered));
        assert_eq!(next_renewal(&acc, &day(Some(5)), now).unwrap().at, at("2026-11-05T00:00:00Z"));
        assert_eq!(next_renewal(&acc, &day(Some(20)), now).unwrap().at, at("2026-11-20T00:00:00Z"), "today's billing has passed");
        assert_eq!(next_day_of_month(31, at("2027-02-10T00:00:00Z")).unwrap(), at("2027-02-28T00:00:00Z"));
    }

    #[test]
    fn a_corrected_date_wins_and_rolls_on_by_the_plan_period() {
        let now = at("2026-10-20T12:00:00Z");
        let mut acc = reading("weekly", 0.0, now);
        acc.billing.renews_at = Some(at("2026-11-18T21:26:13Z"));
        let fix = |d: &str| crate::settings::Subscription { next_billing: Some(d.parse().unwrap()), ..Default::default() };
        let r = next_renewal(&acc, &fix("2026-11-07"), now).unwrap();
        assert_eq!((r.at, r.source), (at("2026-11-07T00:00:00Z"), DateSource::Entered));
        assert_eq!(next_renewal(&acc, &fix("2026-09-07"), now).unwrap().at, at("2026-11-07T00:00:00Z"), "a past correction counts on monthly");
        assert_eq!(next_renewal(&acc, &fix("2026-10-20"), now).unwrap().at, at("2026-10-20T00:00:00Z"), "billing today");
        acc.billing.billing_period = Some("yearly".into());
        assert_eq!(next_renewal(&acc, &fix("2026-03-01"), now).unwrap().at, at("2027-03-01T00:00:00Z"));
    }

    #[test]
    fn codex_account_record_gives_the_next_charge_and_a_cancellation() {
        let now = at("2026-10-20T12:00:00Z");
        let mut acc = reading("weekly", 0.0, now);
        acc.billing.active_until = Some(at("2026-10-18T21:26:13Z"));
        let record = serde_json::json!({ "accounts": { "acct": {
            "entitlement": { "renews_at": "2026-11-18T21:26:13+00:00", "expires_at": "2026-11-19T03:26:13+00:00", "cancels_at": null,
                "is_delinquent": false, "billing_period": "monthly", "subscription_id": "secret" },
            "last_active_subscription": { "will_renew": true, "cancellation_outcome": null } } } });
        let b = crate::providers::codex::billing(&record, Some("acct")).unwrap();
        acc.billing = acc.billing.clone().overlay(&b);
        let r = next_renewal(&acc, &day(None), now).unwrap();
        assert_eq!((r.at, r.source), (at("2026-11-18T21:26:13Z"), DateSource::Provider));
        assert!(ends_at(&acc, now).is_none());
        assert!(!serde_json::to_string(&acc.billing).unwrap().contains("secret"));
        // The default entry answers when the token's account is not listed by id.
        let fallback = serde_json::json!({ "accounts": { "default": record["accounts"]["acct"].clone() } });
        assert!(crate::providers::codex::billing(&fallback, Some("other")).unwrap().renews_at.is_some());

        let mut cancelled = record.clone();
        cancelled["accounts"]["acct"]["entitlement"]["cancels_at"] = "2026-11-18T21:26:13+00:00".into();
        cancelled["accounts"]["acct"]["last_active_subscription"]["will_renew"] = false.into();
        acc.billing = acc.billing.clone().overlay(&crate::providers::codex::billing(&cancelled, Some("acct")).unwrap());
        assert_eq!(ends_at(&acc, now), Some(at("2026-11-18T21:26:13Z")));
        assert!(next_renewal(&acc, &day(Some(5)), now).is_none(), "a cancelled plan does not renew, whatever day was entered");
    }

    #[test]
    fn plans_prices_and_the_report_totals() {
        let now = at("2026-10-20T12:00:00Z");
        let mut max = reading("weekly", 0.0, now + days(2));
        max.plan = Some("max".into());
        max.billing.tier = Some("default_claude_max_20x".into());
        assert_eq!(plan_label(&max).as_deref(), Some("Max 20x"));
        assert_eq!(list_price(&max), Some(200.0));
        let mut pro = reading("weekly", 0.0, now + days(2));
        pro.provider = Provider::Codex;
        assert_eq!((plan_label(&pro).as_deref(), list_price(&pro)), (Some("Pro 200"), Some(200.0)));
        for (plan, label, price) in [("prolite", "Pro 100", 100.0), ("promax", "Pro 500", 500.0), ("plus", "Plus", 20.0)] {
            pro.plan = Some(plan.into());
            assert_eq!((plan_label(&pro).as_deref(), list_price(&pro), plan_kind(pro.plan.as_deref())), (Some(label), Some(price), PlanKind::Personal));
        }
        let mut team = reading("weekly", 0.0, now + days(2));
        team.id = "t".into();
        team.plan = Some("team".into());
        assert_eq!(plan_kind(team.plan.as_deref()), PlanKind::Organization);

        let mut settings = Settings::default();
        settings.subscriptions.insert("claude:a1".into(), crate::settings::Subscription { monthly_cost: Some(180.0), ..Default::default() });
        let (h, _) = weeks(&[0.0; 4], 100);
        let mut history = History::default();
        history.accounts.insert("Claude:a1".into(), h);
        // The verdict uses completed weeks only; the report runs after them.
        let report = report(&Snapshot { accounts: vec![max, team], updated_at: None }, &history, &settings, None, at("2026-10-02T00:00:00Z"));
        let a = &report.accounts[0];
        assert_eq!((a.monthly_cost, a.cost_entered, a.assessment.verdict), (Some(180.0), true, Verdict::Unused));
        assert!(report.accounts[1].renewal.is_none() && report.accounts[1].monthly_cost.is_none());
        let s = &report.providers[0];
        // Unused, and the provider's last plan: the Advisor keeps the provider but moves it to the
        // smallest tier that covers its use, and that is what could be saved.
        assert_eq!((s.paid, s.unused, s.monthly_total, s.possible_savings), (1, 1, 180.0, 160.0));
        assert_eq!((a.advised.as_ref().and_then(|m| m.to.as_deref()), a.kept, a.assessment.renew_wasteful), (Some("Pro"), None, true));
    }

    fn codex_pro(id: &str, used: f64, resets_in: Duration, now: DateTime<Utc>) -> AccountUsage {
        let mut acc = reading("weekly", used, now + resets_in);
        acc.id = id.into();
        acc.provider = Provider::Codex;
        acc.windows[0].window_seconds = Some(WEEK_SECONDS);
        acc.fetched_at = Some(now);
        acc
    }

    fn local_codex(now: DateTime<Utc>) -> crate::codex_local::Local {
        let mut local = crate::codex_local::Local { attributed_since: Some(now - days(26)), ..Default::default() };
        let busy = crate::codex_local::Activity { threads: 5, tokens: 9000, last: Some(now - days(1)),
            days: [((now - days(1)).date_naive(), (5, 9000))].into_iter().collect() };
        local.accounts.insert("acct-busy".into(), busy);
        local
    }

    #[test]
    fn a_long_idle_codex_plan_reads_unused_from_local_history_and_says_so() {
        let now = at("2026-10-21T12:00:00Z");
        let local = local_codex(now);
        let snapshot = Snapshot { accounts: vec![
            codex_pro("u1:acct-idle", 0.0, days(7), now),
            codex_pro("u2:acct-busy", 0.0, days(7), now),
            codex_pro("u3:acct-elsewhere", 12.0, days(3), now),
        ], updated_at: None };
        let r = report(&snapshot, &History::default(), &Settings::default(), Some(&local), now);
        let idle = &r.accounts[0];
        assert!(idle.idle_now);
        let l = idle.local.as_ref().unwrap();
        assert_eq!((l.never_seen, l.days_idle, l.threads_28d), (true, Some(26), 0));
        let a = &idle.assessment;
        assert_eq!((a.verdict, a.basis, a.confidence, a.renew_wasteful), (Verdict::Unused, Basis::LocalCodex, Confidence::Low, true));
        // The same quiet account, but its usage rose while not in use here: local history is blind.
        let mut elsewhere = snapshot.clone();
        elsewhere.accounts[0].used_outside = true;
        let seen = report(&elsewhere, &History::default(), &Settings::default(), Some(&local), now);
        assert_eq!((seen.accounts[0].assessment.verdict, seen.accounts[0].assessment.renew_wasteful), (Verdict::InsufficientData, false));
        // Ran here yesterday: not idle locally, however quiet the live week looks.
        assert_eq!(r.accounts[1].assessment.verdict, Verdict::InsufficientData);
        assert_eq!(r.accounts[1].local.as_ref().unwrap().threads_7d, 5);
        // Used this week somewhere this PC cannot see: never called unused.
        assert!(!r.accounts[2].idle_now);
        assert_eq!(r.accounts[2].assessment.verdict, Verdict::InsufficientData);
        // Without local history there is no such verdict at all.
        let r = report(&snapshot, &History::default(), &Settings::default(), None, now);
        assert!(r.accounts[0].local.is_none());
        assert_eq!(r.accounts[0].assessment.verdict, Verdict::InsufficientData);
    }

    #[test]
    fn rollout_weeks_fill_gaps_but_never_replace_watched_weeks() {
        let now = at("2026-10-21T12:00:00Z");
        let rec = |end: &str, peak: f64, local: bool| WindowRecord { kind: "weekly".into(), resets_at: at(end), peak,
            first_obs: at(end) - days(6), last_obs: at(end) - days(1), hours: 40, days: 5, idle: false, local };
        let mut local = local_codex(now);
        local.weeks.insert("acct-busy".into(), vec![rec("2026-10-03T00:00:00Z", 100.0, true), rec("2026-10-10T00:00:00Z", 100.0, true), rec("2026-10-17T00:00:00Z", 100.0, true)]);
        let mut history = History::default();
        history.accounts.insert("Codex:u2:acct-busy".into(), AccountHistory { windows: vec![rec("2026-10-17T00:20:00Z", 30.0, false)], ..Default::default() });
        let snapshot = Snapshot { accounts: vec![codex_pro("u2:acct-busy", 50.0, days(3), now)], updated_at: None };
        let a = &report(&snapshot, &history, &Settings::default(), Some(&local), now).accounts[0].assessment;
        assert_eq!((a.weeks_counted, a.limit_weeks, a.verdict, a.basis), (3, 2, Verdict::ExhaustedWeekly, Basis::LocalCodex));
        let text = serde_json::to_string(&history).unwrap();
        assert!(!text.contains("local"), "local weeks are never written to the history file");
    }

    #[test]
    fn pace_compares_usage_with_the_share_of_the_week_gone() {
        let now = at("2026-10-20T12:00:00Z");
        let acc = reading("weekly", 50.0, now + Duration::hours(84));
        assert_eq!(this_week(&acc, now).unwrap().pace_percent, Some(100.0));
        let mut stale = acc.clone();
        stale.stale = true;
        assert_eq!(this_week(&stale, now).unwrap().pace_percent, None);
    }

    /// A fresh weekly reading taken `now`, `elapsed_hours` into its week.
    fn live(used: f64, elapsed_hours: i64, now: DateTime<Utc>) -> AccountUsage {
        let mut acc = reading("weekly", used, now + Duration::hours(7 * 24 - elapsed_hours));
        acc.fetched_at = Some(now);
        acc
    }

    /// The one forecast (`headroom::runs_out_at`), with no recent readings unless given.
    fn forecast(acc: &AccountUsage, recent: Option<&crate::headroom::Recent>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        crate::headroom::runs_out_at(acc, &Settings::default(), recent.unwrap_or(&Default::default()), now)
    }

    #[test]
    fn the_forecast_runs_out_before_the_reset_only_on_a_fast_pace() {
        let now = at("2026-10-20T12:00:00Z");
        // 60% two days in: 1.25%/h, so the last 40% lasts 32 h, well before the reset in 5 days.
        let f = forecast(&live(60.0, 48, now), None, now).unwrap();
        assert_eq!(f, now + Duration::hours(32));
        // 30% four days in is on pace to finish under 100%: no forecast.
        assert!(forecast(&live(30.0, 96, now), None, now).is_none());
        // The first hours of a week, an empty week and a spent one say nothing.
        assert!(forecast(&live(20.0, 3, now), None, now).is_none());
        assert!(forecast(&live(0.0, 48, now), None, now).is_none());
        assert!(forecast(&live(100.0, 48, now), None, now).is_none());
        // Session windows are not the week.
        let mut session = live(60.0, 48, now);
        session.windows[0].kind = "session".into();
        assert!(forecast(&session, None, now).is_none());
    }

    #[test]
    fn recent_readings_override_the_week_average_in_a_burst() {
        let start = at("2026-10-20T08:00:00Z");
        let resets = start + Duration::hours(4 * 24 + 2);
        let mut recent = crate::headroom::Recent::default();
        // Three days in at 30%, then 10 points in the last two hours: 5%/h now against 0.56%/h overall.
        for (minutes, used) in [(0, 30.0), (60, 35.0), (120, 40.0)] {
            let mut acc = reading("weekly", used, resets);
            acc.fetched_at = Some(start + Duration::minutes(minutes));
            recent.record(&[acc], start + Duration::minutes(minutes));
        }
        let now = start + Duration::hours(2);
        let mut acc = reading("weekly", 40.0, resets);
        acc.fetched_at = Some(now);
        assert!(forecast(&acc, None, now).is_none(), "the weekly average alone finishes in time");
        // The recent pace wins outright: 60 points at 5%/h is 12 hours.
        let f = forecast(&acc, Some(&recent), now).unwrap();
        assert_eq!(f, now + Duration::hours(12));
    }

    #[test]
    fn stale_failed_and_old_readings_never_forecast() {
        let now = at("2026-10-20T12:00:00Z");
        let mut stale = live(60.0, 48, now);
        stale.stale = true;
        stale.runs_out_at = Some(now + Duration::hours(3));
        assert!(forecast(&stale, None, now).is_none());
        assert!(this_week(&stale, now).unwrap().runs_out_at.is_none(), "a stale reading shows no stored forecast either");
        let mut failed = live(60.0, 48, now);
        failed.error = Some("http_500".into());
        assert!(forecast(&failed, None, now).is_none());
        let mut old = live(60.0, 48, now - Duration::hours(1));
        assert!(forecast(&old, None, now).is_none(), "read an hour ago");
        old.fetched_at = None;
        assert!(forecast(&old, None, now).is_none(), "never read");
        // The forecast reaches get_usage and the report.
        let mut snapshot = Snapshot { accounts: vec![live(60.0, 48, now)], updated_at: Some(now) };
        crate::headroom::attach_forecasts(&mut snapshot, &Settings::default(), &Default::default(), now);
        assert_eq!(snapshot.accounts[0].runs_out_at, Some(now + Duration::hours(32)));
        let r = report(&snapshot, &History::default(), &Settings::default(), None, now);
        assert_eq!(r.accounts[0].this_week.as_ref().unwrap().runs_out_at, Some(now + Duration::hours(32)));
    }

    #[test]
    fn renewal_warnings_name_plans_the_advisor_changes_three_days_out_and_any_plan_a_day_out() {
        let now = at("2026-10-20T12:00:00Z");
        let r = |hours: i64| Renewal { at: now + Duration::hours(hours), source: DateSource::Provider };
        assert_eq!(renewal_warning(Some(&r(70)), None, true, false, now), Some(RenewalWarning::Wasteful));
        assert_eq!(renewal_warning(Some(&r(73)), None, true, false, now), None);
        // A plan the Advisor keeps, however idle, only gets the reminder the day before.
        assert_eq!(renewal_warning(Some(&r(70)), None, false, false, now), None);
        assert_eq!(renewal_warning(Some(&r(20)), None, false, false, now), Some(RenewalWarning::Soon));
        // One the user is letting lapse is reminded of three days out, in case it was not cancelled.
        assert_eq!(renewal_warning(Some(&r(70)), None, false, true, now), Some(RenewalWarning::Lapsing));
        assert_eq!(renewal_warning(Some(&r(73)), None, false, true, now), None);
        assert_eq!(renewal_warning(Some(&r(20)), Some(now + Duration::hours(20)), true, true, now), None, "cancelled");
        assert_eq!(renewal_warning(None, None, true, true, now), None);
    }

    /// Claude plans ("20x" or "5x" for Max, "pro" for Pro, "max" for a Max of unknown size), each
    /// with four watched weeks peaking at the given share, renewing on the same day.
    fn claude_parts(fleet: &[(&str, &str, f64)], renews: DateTime<Utc>, now: DateTime<Utc>) -> (Snapshot, History, Settings) {
        let mut history = History::default();
        let mut settings = Settings::default();
        let accounts = fleet.iter().map(|(id, tier, peak)| {
            let mut acc = reading("weekly", 1.0, now + days(3));
            acc.id = (*id).into();
            acc.email = Some(format!("{id}@example.invalid"));
            acc.plan = Some(if *tier == "pro" { "pro" } else { "max" }.into());
            acc.billing.tier = matches!(*tier, "20x" | "5x").then(|| format!("default_claude_max_{tier}"));
            acc.fetched_at = Some(now);
            history.accounts.insert(format!("Claude:{id}"), crate::plan_alerts::tests::watched(*peak, now));
            settings.subscriptions.insert(format!("claude:{id}"), crate::settings::Subscription { next_billing: Some(renews.date_naive()), ..Default::default() });
            acc
        }).collect();
        (Snapshot { accounts, updated_at: Some(now) }, history, settings)
    }

    /// Claude Max 20x plans, as `claude_parts`, reported.
    fn claude_fleet(fleet: &[(&str, f64)], renews: DateTime<Utc>, now: DateTime<Utc>) -> Report {
        let fleet: Vec<(&str, &str, f64)> = fleet.iter().map(|(id, peak)| (*id, "20x", *peak)).collect();
        let (snapshot, history, settings) = claude_parts(&fleet, renews, now);
        report(&snapshot, &history, &settings, None, now)
    }

    /// No per-plan claim contradicts the Advisor: renewing looks wasteful, and a renewal is warned
    /// about as wasteful, exactly for the plans it moves, and what could be saved is what it saves.
    fn agrees_with_the_advisor(r: &Report) {
        for e in &r.accounts {
            let moved = r.advice.iter().flat_map(|a| &a.moves).find(|m| m.provider == e.provider && m.id == e.id);
            assert_eq!(e.advised.as_ref().map(|m| (m.action, m.to.clone())), moved.map(|m| (m.action, m.to.clone())), "{}", e.id);
            assert_eq!(e.assessment.renew_wasteful, moved.is_some(), "{}", e.id);
            if e.renewal_warning == Some(RenewalWarning::Wasteful) { assert!(moved.is_some(), "{}", e.id); }
            assert!(e.kept.is_none() || moved.is_none(), "{} is kept and moved", e.id);
        }
        for p in &r.providers {
            let advice = r.advice.iter().find(|a| a.provider == p.provider);
            assert_eq!(p.possible_savings, advice.map_or(0.0, |a| a.monthly_saving), "{:?}", p.provider);
            // Each plan says it is kept, and why, exactly as the advice lists it.
            let mut listed: Vec<(&str, crate::advisor::KeptBecause)> = advice.map_or(vec![], |a| a.kept.iter().map(|k| (k.id.as_str(), k.because)).collect());
            let mut said: Vec<(&str, crate::advisor::KeptBecause)> = r.accounts.iter().filter(|e| e.provider == p.provider).filter_map(|e| Some((e.id.as_str(), e.kept?))).collect();
            listed.sort_by_key(|(id, _)| *id);
            said.sort_by_key(|(id, _)| *id);
            assert_eq!(said, listed, "{:?}", p.provider);
            assert_eq!(said.iter().filter(|(_, b)| b.for_capacity()).count(), advice.map_or(0, |a| a.kept_for_capacity), "{:?}", p.provider);
        }
    }

    #[test]
    fn a_plan_the_advisor_keeps_is_never_called_unneeded_nor_counted_as_a_saving() {
        use crate::advisor::{Action, KeptBecause};
        let now = at("2026-10-21T09:00:00Z");
        let renews = at("2026-10-23T00:00:00Z");
        // Two plans run out most weeks and one is idle: the busiest weeks (2 plans) plus 40% need
        // all three, so the idle one is kept, and nothing could be saved.
        let r = claude_fleet(&[("full1", 100.0), ("full2", 100.0), ("idle", 0.0)], renews, now);
        let idle = r.accounts.iter().find(|e| e.id == "idle").unwrap();
        assert_eq!(idle.assessment.verdict, Verdict::Unused);
        assert_eq!((idle.advised.is_none(), idle.kept, idle.assessment.renew_wasteful), (true, Some(KeptBecause::BusiestWeeks), false));
        assert_eq!(idle.renewal_warning, None, "renews in under three days, but the Advisor keeps it");
        assert_eq!(r.providers[0].possible_savings, 0.0);
        agrees_with_the_advisor(&r);
        // The day before, it gets the reminder every paid plan gets, never the wasteful one.
        let r = claude_fleet(&[("full1", 100.0), ("full2", 100.0), ("idle", 0.0)], renews, renews - Duration::hours(10));
        assert_eq!(r.accounts.iter().find(|e| e.id == "idle").unwrap().renewal_warning, Some(RenewalWarning::Soon));
        agrees_with_the_advisor(&r);

        // With room to spare, the idle plan is cancelled and a light one downgraded: those are
        // called wasteful to renew, and the saving is the Advisor's, the downgrade's price gap included.
        let r = claude_fleet(&[("busy", 75.0), ("idle", 0.0), ("light", 15.0)], renews, now);
        let by = |id: &str| r.accounts.iter().find(|e| e.id == id).unwrap();
        assert_eq!(by("idle").advised.as_ref().map(|m| m.action), Some(Action::Cancel));
        assert_eq!(by("light").advised.as_ref().map(|m| (m.action, m.to.as_deref())), Some((Action::Downgrade, Some("Max 5x"))));
        assert!(by("idle").assessment.renew_wasteful && by("light").assessment.renew_wasteful && !by("busy").assessment.renew_wasteful);
        assert_eq!((by("idle").renewal_warning, by("light").renewal_warning, by("busy").renewal_warning), (Some(RenewalWarning::Wasteful), Some(RenewalWarning::Wasteful), None));
        assert_eq!(r.providers[0].possible_savings, 300.0);
        agrees_with_the_advisor(&r);
        // Every idle plan of a fleet with nothing busy: all but one go, and the provider's last
        // moves to the smallest tier that covers its use (1% this week).
        let r = claude_fleet(&[("x", 0.0), ("y", 0.0), ("z", 0.0)], renews, now);
        assert_eq!(r.accounts.iter().map(|e| e.advised.as_ref().map(|m| (m.action, m.to.clone()))).collect::<Vec<_>>(),
            [Some((Action::Cancel, None)), Some((Action::Cancel, None)), Some((Action::Downgrade, Some("Pro".to_string())))]);
        assert_eq!(r.providers[0].possible_savings, 580.0);
        agrees_with_the_advisor(&r);
        // Alone, unused for weeks but busy again this week: nothing smaller covers this week, and the
        // provider's last plan is never cancelled, so it is kept as the last.
        let (mut snapshot, history, settings) = claude_parts(&[("solo", "20x", 0.0)], renews, now);
        snapshot.accounts[0].windows[0].used_percent = 60.0;
        let r = report(&snapshot, &history, &settings, None, now);
        assert_eq!((r.accounts[0].assessment.verdict, r.accounts[0].kept, r.providers[0].possible_savings), (Verdict::Unused, Some(KeptBecause::LastPlan), 0.0));
        agrees_with_the_advisor(&r);
        // The kept plans are named in the advice too, with why.
        let json = serde_json::to_value(&r.advice[0]).unwrap();
        assert_eq!((json["kept_for_capacity"].as_u64(), json["kept"][0]["because"].as_str()), (Some(0), Some("last_plan")), "the last plan is not kept for capacity");
        assert_eq!(serde_json::to_value(&r.accounts[0]).unwrap()["kept"].as_str(), Some("last_plan"));
    }

    #[test]
    fn every_plan_says_what_the_advisor_does_with_it_and_why_it_keeps_one() {
        use crate::advisor::{Action, KeptBecause};
        let now = at("2026-10-21T09:00:00Z");
        let renews = at("2026-10-30T00:00:00Z");
        // Two light Max 20x plans: the lighter one's use moves onto the other, which carries it and
        // is kept as it is (no smaller tier fits both plus 20%).
        let r = claude_fleet(&[("light", 20.0), ("lighter", 15.0)], renews, now);
        let by = |id: &str| r.accounts.iter().find(|e| e.id == id).unwrap().clone();
        let guest = by("lighter").advised.unwrap();
        assert_eq!((guest.action, guest.share.map(|s| s.id)), (Action::Share, Some("light".to_string())));
        assert_eq!((by("light").advised.is_none(), by("light").kept), (true, Some(KeptBecause::Carries)));
        assert_eq!((r.providers[0].possible_savings, r.advice[0].kept_for_capacity), (200.0, 0));
        agrees_with_the_advisor(&r);

        // An underused Pro beside a busy Max: nothing smaller to move it to.
        let (snapshot, history, settings) = claude_parts(&[("busy", "20x", 75.0), ("small", "pro", 10.0)], renews, now);
        let r = report(&snapshot, &history, &settings, None, now);
        let small = r.accounts.iter().find(|e| e.id == "small").unwrap();
        assert_eq!((small.assessment.verdict, small.advised.is_none(), small.kept), (Verdict::Underused, true, Some(KeptBecause::Smallest)));
        agrees_with_the_advisor(&r);

        // A Max of unknown size, unused, and a plan being let lapse, idle too: neither is the
        // Advisor's to judge, so neither is called unneeded.
        let (mut snapshot, history, mut settings) = claude_parts(&[("busy", "20x", 60.0), ("odd", "max", 0.0), ("lapsing", "20x", 0.0)], renews, now);
        settings.subscriptions.get_mut("claude:lapsing").unwrap().cancel_after = Some(renews.date_naive());
        // ...and a Codex plan idle for weeks on this PC beside one busy this week, with too little
        // history for the pool: cancelling the idle one would leave less than this week's use plus 20%.
        snapshot.accounts.push(codex_pro("u1:acct-idle", 0.0, days(7), now));
        snapshot.accounts.push(codex_pro("u2:acct-busy", 90.0, days(3), now));
        let r = report(&snapshot, &history, &settings, Some(&local_codex(now)), now);
        let by = |id: &str| r.accounts.iter().find(|e| e.id == id).unwrap().clone();
        for id in ["odd", "lapsing"] {
            let e = by(id);
            assert_eq!((e.assessment.verdict, e.advised.is_none(), e.kept, e.assessment.renew_wasteful), (Verdict::Unused, true, None, false), "{id}");
        }
        // Nine days before the charge it was meant to stop, the lapsing plan has no warning yet.
        assert!(by("lapsing").lapsing_charge() && by("lapsing").renewal_warning.is_none());
        assert_eq!(by("u1:acct-idle").assessment.verdict, Verdict::Unused);
        assert_eq!((by("u1:acct-idle").advised.is_none(), by("u1:acct-idle").kept), (true, Some(KeptBecause::ThisWeek)));
        let codex = r.advice.iter().find(|a| a.provider == Provider::Codex).unwrap();
        assert_eq!((codex.evidence, codex.kept_for_capacity), (crate::advisor::Evidence::ClearOnly, 1));
        assert!(r.providers.iter().all(|p| p.possible_savings == 0.0), "{:?}", r.providers.iter().map(|p| p.possible_savings).collect::<Vec<_>>());
        agrees_with_the_advisor(&r);
    }

    #[test]
    fn a_plan_being_let_lapse_is_reminded_of_three_days_before_the_charge_it_was_meant_to_stop() {
        let renews = at("2026-10-23T00:00:00Z");
        let now = at("2026-10-21T09:00:00Z");
        let (snapshot, history, mut settings) = claude_parts(&[("busy", "20x", 90.0), ("going", "20x", 60.0)], renews, now);
        // As Settings writes it: the last paid day is the day before the renewal.
        settings.subscriptions.get_mut("claude:going").unwrap().cancel_after = Some(renews.date_naive() - days(1));
        let r = report(&snapshot, &history, &settings, None, now);
        let going = r.accounts.iter().find(|e| e.id == "going").unwrap();
        // Busy or not, it is the user's own choice: never called wasteful, never counted as a saving.
        assert_eq!((going.renewal_warning, going.assessment.renew_wasteful, going.advised.is_none()), (Some(RenewalWarning::Lapsing), false, true));
        assert_eq!(r.providers[0].possible_savings, 0.0);
        agrees_with_the_advisor(&r);
        // A last paid day after this renewal: one more period is paid for on purpose.
        settings.subscriptions.get_mut("claude:going").unwrap().cancel_after = Some(renews.date_naive() + days(30));
        let r = report(&snapshot, &history, &settings, None, now);
        assert_eq!(r.accounts.iter().find(|e| e.id == "going").unwrap().renewal_warning, None);
    }

    #[test]
    fn the_pool_keeps_the_advisors_spare_so_a_plan_kept_for_the_busiest_weeks_is_not_shown_as_spare() {
        let now = at("2026-10-21T09:00:00Z");
        // One plan runs out every week, one is busy, one idle: the busiest weeks are 1.65 plans.
        // Plus 20% would fit in 2 of the 3 held; while a plan runs out the Advisor keeps 40%
        // (2.31), so it keeps the idle plan (a Max 5x would leave 2.25), and the pool says all 3
        // are needed.
        let r = claude_fleet(&[("full", 100.0), ("busy", 65.0), ("idle", 0.0)], at("2026-10-30T00:00:00Z"), now);
        let p = &r.providers[0].pool;
        assert_eq!((p.plans_needed, p.buffer_percent), (Some(3), 40.0));
        assert_eq!(r.advice[0].floor, Some(2.31));
        assert_eq!(r.accounts.iter().find(|e| e.id == "idle").unwrap().kept, Some(crate::advisor::KeptBecause::BusiestWeeks));
        agrees_with_the_advisor(&r);
        // With nothing running out, both keep 20%.
        let r = claude_fleet(&[("busy", 60.0), ("idle", 0.0)], at("2026-10-30T00:00:00Z"), now);
        assert_eq!((r.providers[0].pool.plans_needed, r.providers[0].pool.buffer_percent), (Some(1), 20.0));
        // Three plans that run out every week hold less than even 20% over the busiest weeks (3.6):
        // the Advisor's shortage asks for one more plan first, and the pool says 4 too, not the 5
        // that 40% would need.
        let r = claude_fleet(&[("a", 100.0), ("b", 100.0), ("c", 100.0)], at("2026-10-30T00:00:00Z"), now);
        let s = r.advice[0].shortage.as_ref().unwrap();
        assert_eq!((s.cause, s.fix.count, s.fix.capacity_after), (crate::advisor::ShortageCause::OverCapacity, 1, 4.0));
        assert_eq!((r.providers[0].pool.plans_needed, r.providers[0].pool.buffer_percent), (Some(4), 20.0));
    }

    #[test]
    fn only_a_passed_last_paid_day_takes_an_account_out_of_rotation() {
        let mut settings = Settings::default();
        settings.subscriptions.insert("claude:a1".into(), crate::settings::Subscription {
            cancel_after: NaiveDate::from_ymd_opt(2026, 10, 28), ..Default::default() });
        assert!(!lapsed(&settings, Provider::Claude, "a1", at("2026-10-28T12:00:00Z")));
        assert!(lapsed(&settings, Provider::Claude, "a1", at("2026-10-29T00:00:00Z")));
        assert!(!lapsed(&settings, Provider::Codex, "a1", at("2026-12-01T00:00:00Z")));
    }

    fn max(id: &str, tier: &str, now: DateTime<Utc>, used: f64) -> AccountUsage {
        let mut acc = reading("weekly", used, now + days(2));
        acc.id = id.into();
        acc.plan = Some("max".into());
        acc.billing.tier = Some(format!("default_claude_max_{tier}"));
        acc
    }

    /// A Claude fleet: each account's weekly peaks, aligned on the same weeks.
    fn fleet(plans: &[(&str, &str, &[f64])]) -> (Snapshot, History, DateTime<Utc>) {
        let mut history = History::default();
        let mut now = at("2000-01-01T00:00:00Z");
        let mut accounts = vec![];
        for (id, tier, peaks) in plans {
            let (h, end) = weeks(peaks, 100);
            now = now.max(end);
            history.accounts.insert(format!("Claude:{id}"), h);
            accounts.push(max(id, tier, end, 0.0));
        }
        (Snapshot { accounts, updated_at: None }, history, now)
    }

    #[test]
    fn the_pool_fits_the_busiest_week_of_the_fleet_with_a_buffer() {
        let (snapshot, history, now) = fleet(&[
            ("a", "20x", &[50.0, 60.0, 40.0, 70.0]),
            ("b", "20x", &[10.0, 20.0, 10.0, 30.0]),
            ("c", "20x", &[0.0, 0.0, 0.0, 0.0]),
        ]);
        let p = &report(&snapshot, &history, &Settings::default(), None, now).providers[0].pool;
        // Weekly totals 0.6, 0.8, 0.5 and 1.0 plans: the busiest of four is the 90th percentile.
        assert_eq!((p.unit, p.plans_held, p.weeks_used, p.weeks_estimated), ("Max 20x", 3.0, 4, 0));
        assert!((p.demand_p90.unwrap() - 1.0).abs() < 1e-9);
        assert_eq!((p.plans_needed, p.confidence), (Some(2), Confidence::High));
        assert!((p.spare_percent.unwrap() - 100.0).abs() < 1e-9);
        assert_eq!(p.live_demand, Some(0.0));
    }

    #[test]
    fn weeks_before_a_change_of_plan_count_as_the_whole_plan_in_the_pool() {
        let (snapshot, mut history, now) = fleet(&[("a", "20x", &[50.0, 60.0, 40.0, 70.0]), ("b", "5x", &[20.0; 4])]);
        // b changed plan three days ago: its three earlier weeks were shares of another allowance.
        history.accounts.get_mut("Claude:b").unwrap().plan_since = Some(now - days(3));
        let p = &report(&snapshot, &history, &Settings::default(), None, now).providers[0].pool;
        // Those weeks count as b's whole plan (0.25), not as its one week on the new plan (0.05):
        // 0.5 + 0.25, 0.6 + 0.25, 0.4 + 0.25, then 0.7 + 0.05; the busiest is 0.85.
        assert!((p.demand_p90.unwrap() - 0.85).abs() < 1e-9, "{p:?}");
        assert_eq!((p.weeks_estimated, p.confidence), (3, Confidence::Low));
        // With no Pro 200 week before its cut, the weeks as read are the same, those filled in too.
        assert_eq!(p.measured_demand_p90, p.demand_p90);
    }

    #[test]
    fn the_pool_says_not_enough_history_below_two_weeks() {
        let (snapshot, history, now) = fleet(&[("a", "20x", &[90.0]), ("b", "20x", &[90.0])]);
        let p = &report(&snapshot, &history, &Settings::default(), None, now).providers[0].pool;
        assert_eq!((p.weeks_used, p.demand_p90, p.plans_needed, p.spare_percent), (1, None, None, None));
        assert_eq!((p.plans_held, p.confidence), (2.0, Confidence::Low));
        let p = &report(&snapshot, &History::default(), &Settings::default(), None, now).providers[0].pool;
        assert_eq!((p.weeks_used, p.plans_needed), (0, None));
    }

    #[test]
    fn tiers_count_in_plans_of_the_largest_and_unknown_tiers_stay_out() {
        assert_eq!(plan_weight(&max("a", "5x", Utc::now(), 0.0)), Some(0.25));
        assert_eq!(plan_weight(&reading("weekly", 0.0, Utc::now())), Some(0.05));
        let now = Utc::now();
        for (plan, w) in [("prolite", 0.5), ("pro", 1.0), ("promax", 2.5), ("plus", 0.1)] {
            let mut c = codex_pro("u:a", 0.0, days(2), now);
            c.plan = Some(plan.into());
            assert_eq!(plan_weight(&c), Some(w));
        }
        // A Max 5x running out every week is a quarter of a Max 20x: one plan covers it.
        let (mut snapshot, history, now) = fleet(&[("small", "5x", &[100.0, 100.0, 100.0]), ("big", "20x", &[0.0, 0.0, 0.0])]);
        let mut odd = max("odd", "20x", now, 0.0);
        odd.billing.tier = Some("default_claude_max_7x".into());
        snapshot.accounts.push(odd);
        let p = &report(&snapshot, &history, &Settings::default(), None, now).providers[0].pool;
        assert_eq!((p.plans_held, p.unweighted, p.plans_needed), (1.25, 1, Some(1)));
        assert!((p.demand_p90.unwrap() - 0.25).abs() < 1e-9);
    }

    #[test]
    fn a_missed_week_is_filled_from_the_accounts_own_weeks_and_lowers_confidence() {
        let (snapshot, mut history, now) = fleet(&[("a", "20x", &[80.0; 4]), ("b", "20x", &[20.0, 40.0, 30.0, 60.0]), ("c", "20x", &[10.0; 4])]);
        let second = at("2026-09-14T00:00:00Z");
        // b was not watched in the second week: filled in with its median (30%).
        history.accounts.get_mut("Claude:b").unwrap().windows.retain(|r| r.resets_at != second);
        let p = &report(&snapshot, &history, &Settings::default(), None, now).providers[0].pool;
        assert_eq!((p.weeks_used, p.weeks_estimated, p.confidence), (4, 1, Confidence::Low));
        assert!((p.demand_p90.unwrap() - 1.5).abs() < 1e-9 && p.measured_demand_p90 == p.demand_p90, "{p:?}");
        // With c missing too, fewer than half the plans were watched: the week does not count.
        history.accounts.get_mut("Claude:c").unwrap().windows.retain(|r| r.resets_at != second);
        let p = &report(&snapshot, &history, &Settings::default(), None, now).providers[0].pool;
        assert_eq!((p.weeks_used, p.weeks_estimated), (3, 0));
    }

    #[test]
    fn weeks_before_slopbar_watched_the_fleet_do_not_count_and_local_weeks_say_so() {
        let (snapshot, mut history, now) = fleet(&[("a", "20x", &[80.0, 80.0, 80.0]), ("b", "20x", &[10.0, 10.0, 10.0])]);
        // b was only first seen in the last week: the two before it cannot size the pool.
        history.accounts.get_mut("Claude:b").unwrap().first_seen = Some(at("2026-09-15T00:00:00Z"));
        let p = &report(&snapshot, &history, &Settings::default(), None, now).providers[0].pool;
        assert_eq!((p.weeks_used, p.basis), (3, Basis::Observed));
        for h in history.accounts.values_mut() { h.first_seen = Some(at("2026-09-15T00:00:00Z")); }
        let p = &report(&snapshot, &history, &Settings::default(), None, now).providers[0].pool;
        assert_eq!((p.weeks_used, p.plans_needed), (1, None));
        // A week read from this PC's rollouts counts, and the pool says it rests on them.
        for h in history.accounts.values_mut() { h.first_seen = Some(at("2026-08-31T00:00:00Z")); }
        history.accounts.get_mut("Claude:a").unwrap().windows[0].local = true;
        let p = &report(&snapshot, &history, &Settings::default(), None, now).providers[0].pool;
        assert_eq!((p.weeks_used, p.basis), (3, Basis::LocalCodex));
    }

    #[test]
    fn a_busier_week_in_progress_raises_the_demand() {
        let (mut snapshot, history, now) = fleet(&[("a", "20x", &[30.0, 30.0]), ("b", "20x", &[30.0, 30.0])]);
        snapshot.accounts[0].windows[0].used_percent = 95.0;
        snapshot.accounts[1].windows[0].used_percent = 90.0;
        let p = &report(&snapshot, &history, &Settings::default(), None, now).providers[0].pool;
        assert!((p.live_demand.unwrap() - 1.85).abs() < 1e-9 && (p.demand_p90.unwrap() - 1.85).abs() < 1e-9);
        assert_eq!(p.plans_needed, Some(3));
        // A stale reading is not this week's use.
        snapshot.accounts[0].stale = true;
        let p = &report(&snapshot, &history, &Settings::default(), None, now).providers[0].pool;
        assert!((p.demand_p90.unwrap() - 0.9).abs() < 1e-9);
    }

    #[test]
    fn percentiles_rank_to_the_nearest_week() {
        assert_eq!(percentile(&[], 0.9), 0.0);
        assert_eq!(percentile(&[3.0, 1.0, 2.0], 0.9), 3.0);
        let ten: Vec<f64> = (1..=10).map(f64::from).collect();
        assert_eq!(percentile(&ten, 0.9), 9.0);
    }

    fn weekly(p: f64) -> Vec<(String, f64)> { vec![("weekly".to_string(), p)] }

    #[test]
    fn the_busiest_weeks_are_the_latest_eight_of_each_kind() {
        // Ten weeks, oldest first: the full week and the one after it fall out behind eight later ones.
        let (mut h, now) = weeks(&[100.0, 90.0, 20.0, 30.0, 40.0, 35.0, 25.0, 15.0, 5.0, 12.0], 100);
        assert_eq!(busiest(&h, false, now), weekly(40.0));
        assert!(room(&h, &busiest(&h, false, now), now), "never at a limit in the latest eight, and watched closely");
        // A model cap at its limit in one of those weeks leaves no room, though the week overall did not run out.
        week(&mut h, "weekly_opus", now - Duration::hours(1) - days(14), 99.6, 100);
        let b = busiest(&h, false, now);
        assert_eq!(b, [("weekly".to_string(), 40.0), ("weekly_opus".to_string(), 99.6)]);
        assert!(!room(&h, &b, now));
        // A week at the limit within the latest eight leaves no room, even behind four quiet weeks.
        let (h, now) = weeks(&[30.0, 100.0, 30.0, 30.0, 30.0, 30.0], 100);
        assert_eq!(assess(&h, now).limit_weeks, 0, "the verdict's four weeks are quiet");
        assert!(!room(&h, &busiest(&h, false, now), now));
        // Too few weeks, or weeks glimpsed for a day or so each, are not enough to judge.
        let (h, now) = weeks(&[20.0; 3], 100);
        assert!(!room(&h, &busiest(&h, false, now), now));
        let (h, now) = weeks(&[20.0; 6], 30);
        assert!(!room(&h, &busiest(&h, false, now), now));
        assert!(!room(&AccountHistory::default(), &[], now));
        // Weeks whose last reading came two days before their reset may hide use after it.
        let (mut h, now) = weeks(&[20.0; 5], 100);
        assert!(room(&h, &busiest(&h, false, now), now));
        for r in h.windows.iter_mut().skip(2) { r.last_obs = r.resets_at - days(2); }
        assert!(!room(&h, &busiest(&h, false, now), now), "two of five ends read");
        // Idle stretches end when use begins, so their end is always "read": they are no evidence.
        let (mut h, now) = weeks(&[20.0; 5], 100);
        for r in h.windows.iter_mut().skip(2) { r.last_obs = r.resets_at - days(2); }
        for i in 0..3 {
            let end = now - Duration::hours(1) - days(7 * i) - days(3);
            h.windows.push(WindowRecord { kind: "weekly".into(), resets_at: end, peak: 0.0, first_obs: end - days(3), last_obs: end,
                hours: 72, days: 3, idle: true, local: false });
        }
        assert!(!room(&h, &busiest(&h, false, now), now), "idle stretches do not stand in for unread week ends");
        // A reading at a limit ends room, however briefly the week was watched.
        let (mut h, now) = weeks(&[20.0; 5], 100);
        let end = now - Duration::hours(1) - days(21);
        h.windows.push(WindowRecord { kind: "weekly_sonnet".into(), resets_at: end, peak: 100.0, first_obs: end - Duration::hours(2), last_obs: end - Duration::hours(1),
            hours: 2, days: 1, idle: false, local: false });
        assert!(!room(&h, &busiest(&h, false, now), now), "a glimpse at a limit is proof enough");
    }

    #[test]
    fn a_change_of_plan_leaves_no_room_until_its_weeks_are_on_the_new_plan() {
        let (mut h, now) = weeks(&[20.0; 5], 100);
        // A history from before SlopBar noted plans.
        h.plan = None;
        // Noted on Max 20x, then read on Max 5x: its weeks were shares of the bigger allowance.
        let read = |tier: &str| AccountUsage { billing: BillingHints { tier: Some(format!("default_claude_max_{tier}")), ..Default::default() },
            plan: Some("max".into()), fetched_at: Some(now), ..reading("weekly", 10.0, now + days(3)) };
        observe(&mut h, &read("20x"), now - days(60));
        assert_eq!((h.plan.as_deref(), h.plan_since), (Some("Max 20x"), None), "the first plan noted is no change");
        assert!(room(&h, &busiest(&h, false, now), now));
        observe(&mut h, &read("5x"), now - days(2));
        assert_eq!((h.plan.as_deref(), h.plan_since), (Some("Max 5x"), Some(now - days(2))));
        assert!(!room(&h, &busiest(&h, false, now), now));
        // The verdict leaves out the weeks before the change too: none are left to judge by.
        assert_eq!(assess(&h, now).verdict, Verdict::InsufficientData);
        // A login read without its tier says "Max": no change of plan.
        let untiered = AccountUsage { plan: Some("max".into()), fetched_at: Some(now), ..reading("weekly", 10.0, now + days(3)) };
        observe(&mut h, &untiered, now - days(1));
        assert_eq!((h.plan.as_deref(), h.plan_since), (Some("Max 5x"), Some(now - days(2))));
        // Eight weeks on, the change is behind every week that counts, and room is judged again.
        let later = now + days(57);
        let mut fresh = h.clone();
        let mut end = now + days(1);
        for _ in 0..8 { week(&mut fresh, "weekly", end, 20.0, 100); end += days(7); }
        assert!(room(&fresh, &busiest(&fresh, false, later), later), "{:?}", fresh.plan_since);
    }

    #[test]
    fn pro_200_weeks_begun_before_the_allowance_cut_count_against_the_new_allowance() {
        // Weeks ending 2026-09-07 to 2026-10-26 began before the cut: 45% of the old allowance is 90% of the new.
        let (h, now) = weeks(&[45.0; 8], 100);
        assert_eq!(busiest(&h, true, now), weekly(90.0));
        assert_eq!(busiest(&h, false, now), weekly(45.0));
        // Weeks begun after it count as read.
        let mut later = AccountHistory::default();
        for i in 0..4 { week(&mut later, "weekly", at("2026-11-10T00:00:00Z") + days(7 * i), 45.0, 100); }
        assert_eq!(busiest(&later, true, at("2026-12-02T00:00:00Z")), weekly(45.0));
        // A week that straddles the cut counts against the new allowance whole.
        let mut straddle = AccountHistory::default();
        week(&mut straddle, "weekly", at("2026-11-02T00:00:00Z"), 30.0, 100);
        assert_eq!(busiest(&straddle, true, at("2026-11-03T00:00:00Z")), weekly(60.0));
        // Pool sizing counts every week exactly as `busiest` does, and as read without `pro_200`.
        let peaks = |h: &AccountHistory, pro_200: bool, now: DateTime<Utc>| week_peaks(h, pro_200, now).0.into_values().collect::<Vec<_>>();
        assert_eq!(peaks(&h, true, now), [90.0; 8]);
        assert_eq!(peaks(&h, false, now), [45.0; 8]);
        assert_eq!(peaks(&later, true, at("2026-12-02T00:00:00Z")), [45.0; 4]);
        assert_eq!(peaks(&straddle, true, at("2026-11-03T00:00:00Z")), [60.0]);
        // A week begun a second before the cut counts against the new allowance; one begun at the cut
        // itself is a week of the new allowance, read as it is.
        let edge = |end: DateTime<Utc>| {
            let mut h = AccountHistory::default();
            week(&mut h, "weekly", end, 30.0, 100);
            peaks(&h, true, end + days(1))
        };
        assert_eq!((edge(pro_200_cut() + days(7) - Duration::seconds(1)), edge(pro_200_cut() + days(7))), (vec![60.0], vec![30.0]));
    }

    /// A Codex plan (`plan` as the Codex CLI names it: "pro" is Pro 200) read at `now`, 1% into a
    /// week resetting in three days, with completed weeks resetting at the given times, each watched
    /// for most of its hours.
    fn codex_plan(id: &str, plan: &str, weeks: &[(&str, f64)], now: DateTime<Utc>) -> (AccountUsage, AccountHistory) {
        let mut acc = codex_pro(id, 1.0, days(3), now);
        acc.plan = Some(plan.into());
        acc.email = Some(format!("{id}@x"));
        let windows = weeks.iter().map(|(end, peak)| {
            let end = at(end);
            WindowRecord { kind: "weekly".into(), resets_at: end, peak: *peak, first_obs: end - days(7), last_obs: end - Duration::hours(1),
                hours: 120, days: 7, idle: false, local: false }
        }).collect();
        (acc, AccountHistory { first_seen: Some(at("2026-10-01T00:00:00Z")), windows, ..Default::default() })
    }

    /// Plans reported at `now`, each renewing on 2026-12-07.
    fn fleet_report(fleet: Vec<(AccountUsage, AccountHistory)>, now: DateTime<Utc>) -> Report {
        let mut history = History::default();
        let mut settings = Settings::default();
        let accounts = fleet.into_iter().map(|(acc, h)| {
            history.accounts.insert(history_key(acc.provider, &acc.id), h);
            settings.subscriptions.insert(pref_key(acc.provider, &acc.id), crate::settings::Subscription { next_billing: "2026-12-07".parse().ok(), ..Default::default() });
            acc
        }).collect();
        report(&Snapshot { accounts, updated_at: Some(now) }, &history, &settings, None, now)
    }

    /// Weeks resetting on 2026-11-04 (begun 2026-10-28, before Pro 200's allowance cut) and on the
    /// next three Wednesdays, after it, at these peaks.
    fn across_the_cut(peaks: [f64; 4]) -> Vec<(&'static str, f64)> {
        ["2026-11-04T08:00:00Z", "2026-11-11T08:00:00Z", "2026-11-18T08:00:00Z", "2026-11-25T08:00:00Z"].into_iter().zip(peaks).collect()
    }

    #[test]
    fn a_pro_200_week_before_the_cut_sizes_the_pool_against_the_new_allowance_and_keeps_the_plan_it_needs() {
        use crate::advisor::KeptBecause;
        let now = at("2026-11-26T12:00:00Z");
        // 85% of the old allowance in the week begun 2026-10-28 is 170% of the new one; after the cut,
        // 50, 20 and 98% as read. Beside it, an unused Pro 200 that renews.
        let r = fleet_report(vec![codex_plan("busy", "pro", &across_the_cut([85.0, 50.0, 20.0, 98.0]), now),
            codex_plan("idle", "pro", &across_the_cut([0.0; 4]), now)], now);
        let p = &r.providers[0].pool;
        assert!((p.demand_p90.unwrap() - 1.70).abs() < 1e-9 && (p.measured_demand_p90.unwrap() - 0.98).abs() < 1e-9, "{p:?}");
        // Plus 20% the busiest weeks need 2.04 plans of the 2 that renew: moving the unused plan to
        // Pro 100 would leave 1.5, so it is kept for them, and nothing is saved.
        let a = &r.advice[0];
        assert_eq!((a.floor, a.capacity_now, a.moves.len(), a.shortage.is_none()), (Some(2.04), 2.0, 0, true), "{a:?}");
        let idle = r.accounts.iter().find(|e| e.id == "idle").unwrap();
        assert_eq!((idle.advised.is_none(), idle.kept, idle.assessment.renew_wasteful), (true, Some(KeptBecause::BusiestWeeks), false));
        assert_eq!((r.providers[0].possible_savings, a.kept_for_capacity), (0.0, 1));
        // The estimate keeps both plans, never asks for a third: the pool fits in the 2 that renew.
        assert_eq!((p.plans_needed, p.buffer_percent), (Some(2), 20.0));
        assert!((p.spare_percent.unwrap() - (2.0 / 1.7 - 1.0) * 100.0).abs() < 1e-9, "{p:?}");
        assert_eq!((a.spare_after, a.spare_after_percent), (Some(0.3), Some(17.65)));
        // Its busiest recent week, which a smaller tier would have to fit, is that 170%; its own
        // verdict reads the weeks at face value.
        let busy = r.accounts.iter().find(|e| e.id == "busy").unwrap();
        assert_eq!(busy.recent_peak(), Some(170.0));
        assert_eq!((busy.assessment.verdict, busy.assessment.limit_weeks, busy.assessment.average_peak), (Verdict::Healthy, 0, Some(63.25)));
        agrees_with_the_advisor(&r);
        // Two more plans the provider is ending add to what is held, not to what the estimate may
        // ask for: the pool still needs only the 2 that renew.
        let ending = |id: &str| {
            let (mut acc, h) = codex_plan(id, "pro", &across_the_cut([0.0; 4]), now);
            acc.billing.cancels_at = Some(at("2026-12-06T00:00:00Z"));
            (acc, h)
        };
        let r = fleet_report(vec![codex_plan("busy", "pro", &across_the_cut([85.0, 50.0, 20.0, 98.0]), now),
            codex_plan("idle", "pro", &across_the_cut([0.0; 4]), now), ending("gone1"), ending("gone2")], now);
        let p = &r.providers[0].pool;
        assert_eq!((p.plans_held, r.advice[0].capacity_now, p.plans_needed), (4.0, 2.0, Some(2)), "{p:?}");
        assert!(r.advice[0].moves.is_empty() && r.advice[0].shortage.is_none());
        agrees_with_the_advisor(&r);
    }

    #[test]
    fn a_week_an_account_was_not_watched_is_filled_in_as_counted_and_as_read() {
        let now = at("2026-11-26T12:00:00Z");
        // Weeks resetting from 2026-10-28 on, the first two begun before Pro 200's allowance cut.
        let ends = ["2026-10-28T08:00:00Z", "2026-11-04T08:00:00Z", "2026-11-11T08:00:00Z", "2026-11-18T08:00:00Z", "2026-11-25T08:00:00Z"];
        // a was not watched in the week to 2026-11-18. Its weeks count 90, 90, 50 and 50% (median 70)
        // and read 45, 45, 50 and 50% (median 47.5): each sum is filled in from its own.
        let a: Vec<(&str, f64)> = ends.into_iter().zip([45.0, 45.0, 50.0, 0.0, 50.0]).filter(|(end, _)| !end.starts_with("2026-11-18")).collect();
        let b: Vec<(&str, f64)> = ends.into_iter().zip([5.0, 5.0, 5.0, 40.0, 5.0]).collect();
        let r = fleet_report(vec![codex_plan("a", "pro", &a, now), codex_plan("b", "pro", &b, now)], now);
        let p = &r.providers[0].pool;
        assert_eq!((p.weeks_used, p.weeks_estimated, p.confidence), (5, 1, Confidence::Low));
        // As counted: 0.7 + 0.4, the busiest of 1.0, 1.0, 0.55, 1.1 and 0.55; as read, 0.475 + 0.4.
        assert!((p.demand_p90.unwrap() - 1.1).abs() < 1e-9 && (p.measured_demand_p90.unwrap() - 0.875).abs() < 1e-9, "{p:?}");
    }

    #[test]
    fn the_estimate_may_keep_a_plan_but_never_asks_for_one() {
        use crate::advisor::{FixAction, KeptBecause, ShortageCause};
        let now = at("2026-11-26T12:00:00Z");
        // Before the cut a and b read 85% and 75%: 1.6 plans as read, 3.2 of the new allowance. Plus 20%,
        // as read they leave the unused plan to cancel (1.92 of 2); as counted they would need 3.84 of
        // the 3 held, a shortage of the estimate's own, which is never advised.
        let r = fleet_report(vec![codex_plan("a", "pro", &across_the_cut([85.0, 50.0, 45.0, 55.0]), now),
            codex_plan("b", "pro", &across_the_cut([75.0, 40.0, 35.0, 30.0]), now), codex_plan("c", "pro", &across_the_cut([0.0; 4]), now)], now);
        let (a, p) = (&r.advice[0], &r.providers[0].pool);
        assert!((a.demand_p90.unwrap() - 3.2).abs() < 1e-9 && (a.measured_demand_p90.unwrap() - 1.6).abs() < 1e-9, "{a:?}");
        assert!(a.moves.is_empty() && a.shortage.is_none(), "the cut stays blocked, and nothing is asked for: {a:?}");
        assert_eq!(r.accounts.iter().find(|e| e.id == "c").unwrap().kept, Some(KeptBecause::BusiestWeeks));
        // Nor do the pool or what is left say otherwise: the estimate uses up the spare, no more.
        assert_eq!((p.plans_needed, p.spare_percent), (Some(3), Some(0.0)), "{p:?}");
        assert_eq!((a.spare_after, a.spare_after_percent), (Some(0.0), Some(0.0)));
        agrees_with_the_advisor(&r);
        // Short on the weeks as read, the shortage is what they need, never enlarged by the estimate:
        // 2 plans plus 20% need 0.4 more, not the 2.8 that counting the first week double would.
        let full = |id: &str| codex_plan(id, "pro", &across_the_cut([100.0; 4]), now);
        let r = fleet_report(vec![full("full1"), full("full2")], now);
        let (a, p) = (&r.advice[0], &r.providers[0].pool);
        assert!((a.demand_p90.unwrap() - 4.0).abs() < 1e-9 && (a.measured_demand_p90.unwrap() - 2.0).abs() < 1e-9, "{a:?}");
        let s = a.shortage.as_ref().unwrap();
        assert_eq!((s.cause, s.shortfall, s.fix.action, s.fix.to.as_str(), s.fix.monthly_cost), (ShortageCause::OverCapacity, 0.4, FixAction::Add, "Pro 100", 100.0));
        // The pool says the same, as the shortage asks for it first, and what is left is short only as
        // read: nothing to spare, not the 2 plans missing that the estimate would read.
        assert_eq!((p.plans_needed, p.buffer_percent, p.spare_percent), (Some(3), 20.0, Some(50.0)), "{p:?}");
        assert_eq!((a.spare_after, a.spare_after_percent), (Some(0.0), Some(0.0)));
        agrees_with_the_advisor(&r);
    }

    #[test]
    fn the_estimate_sizes_the_pool_to_the_whole_plans_that_renew_at_most() {
        let now = at("2026-11-26T12:00:00Z");
        // A Pro 200 that read 45% before the cut (90% of the new allowance) and 30% since, beside a Pro
        // 100 at 20%: 1.0 plans as counted, 0.55 as read, and 1.5 that renew. Plus 20%, as counted the
        // busiest weeks would need 2 plans, as read 1. The estimate may need the one whole plan among
        // those that renew, never a second: 2 would read as a shortage the Advisor does not advise.
        let r = fleet_report(vec![codex_plan("busy", "pro", &across_the_cut([45.0, 30.0, 30.0, 30.0]), now),
            codex_plan("lite", "prolite", &across_the_cut([20.0; 4]), now)], now);
        let (a, p) = (&r.advice[0], &r.providers[0].pool);
        assert!((p.demand_p90.unwrap() - 1.0).abs() < 1e-9 && (p.measured_demand_p90.unwrap() - 0.55).abs() < 1e-9, "{p:?}");
        assert_eq!((a.capacity_now, a.shortage.is_none(), p.plans_needed), (1.5, true, Some(1)), "{p:?}");
        agrees_with_the_advisor(&r);
    }

    #[test]
    fn weeks_since_the_cut_and_plans_other_than_pro_200_count_as_read() {
        use crate::advisor::Action;
        let now = at("2026-11-26T12:00:00Z");
        // The same weeks, the first begun at the cut itself: nothing to convert, and the unused plan
        // moves to Pro 100 before its renewal, as before.
        let after = |peaks: [f64; 4]| -> Vec<(&'static str, f64)> {
            ["2026-11-06T00:00:00Z", "2026-11-11T08:00:00Z", "2026-11-18T08:00:00Z", "2026-11-25T08:00:00Z"].into_iter().zip(peaks).collect()
        };
        let r = fleet_report(vec![codex_plan("busy", "pro", &after([85.0, 50.0, 20.0, 98.0]), now), codex_plan("idle", "pro", &after([0.0; 4]), now)], now);
        let (a, p) = (&r.advice[0], &r.providers[0].pool);
        assert_eq!((p.demand_p90, p.measured_demand_p90, a.floor), (Some(0.98), Some(0.98), Some(1.18)));
        assert_eq!(a.moves.iter().map(|m| (m.id.as_str(), m.action, m.to.as_deref())).collect::<Vec<_>>(), [("idle", Action::Downgrade, Some("Pro 100"))]);
        assert_eq!((r.providers[0].possible_savings, p.plans_needed), (100.0, Some(2)));
        agrees_with_the_advisor(&r);
        // Pro 100 plans kept their allowance: weeks before the cut count as read, and the unused one
        // moves to Plus.
        let r = fleet_report(vec![codex_plan("busy", "prolite", &across_the_cut([85.0, 50.0, 20.0, 98.0]), now), codex_plan("idle", "prolite", &across_the_cut([0.0; 4]), now)], now);
        let (a, p) = (&r.advice[0], &r.providers[0].pool);
        assert_eq!((p.demand_p90, p.measured_demand_p90), (Some(0.49), Some(0.49)));
        assert_eq!(a.moves.iter().map(|m| (m.id.as_str(), m.action, m.to.as_deref())).collect::<Vec<_>>(), [("idle", Action::Downgrade, Some("Plus"))]);
        agrees_with_the_advisor(&r);
        // Claude's Pro is "pro" too, but no Codex plan: 98% of a Pro is 0.049 plans, as read.
        let claude = |id: &str, peaks: [f64; 4]| {
            let (mut acc, h) = codex_plan(id, "pro", &across_the_cut(peaks), now);
            acc.provider = Provider::Claude;
            acc.windows[0].window_seconds = None;
            (acc, h)
        };
        let r = fleet_report(vec![claude("busy", [85.0, 50.0, 20.0, 98.0]), claude("idle", [0.0; 4])], now);
        let p = &r.providers[0].pool;
        assert_eq!(r.providers[0].provider, Provider::Claude);
        assert!((p.demand_p90.unwrap() - 0.049).abs() < 1e-9 && p.measured_demand_p90 == p.demand_p90, "{p:?}");
    }

    #[test]
    fn the_week_in_progress_counts_at_its_pace_after_three_days() {
        let now = at("2026-11-20T00:00:00Z");
        // Two days in, 40% so far is a burst, not a pace.
        let acc = AccountUsage { fetched_at: Some(now), ..reading("weekly", 40.0, now + days(5)) };
        assert_eq!(live_weeks(&acc, now), weekly(40.0));
        // Four days in, 40% is a pace of 70%.
        let acc = AccountUsage { fetched_at: Some(now), ..reading("weekly", 40.0, now + days(3)) };
        assert_eq!(live_weeks(&acc, now), weekly(70.0));
        // A stale reading keeps its last windows: the least this week has used, never nothing.
        let stale = live_weeks(&AccountUsage { stale: true, ..acc.clone() }, now);
        assert_eq!(ShareBasis { busiest: weekly(50.0), live: stale, ..Default::default() }.load(), weekly(70.0));
        assert_eq!(ShareBasis { busiest: weekly(50.0), live: live_weeks(&acc, now), ..Default::default() }.load(), weekly(70.0));
        assert_eq!(ShareBasis { busiest: weekly(50.0), live: vec![], ..Default::default() }.load(), weekly(50.0));
        // A window whose reset has passed belongs to the next reading.
        let passed = AccountUsage { fetched_at: Some(now), ..reading("weekly", 40.0, now - Duration::minutes(1)) };
        assert!(live_weeks(&passed, now).is_empty());
    }

    #[test]
    fn every_account_says_whether_it_has_room_to_share() {
        let mut history = History::default();
        for (id, peak) in [("a1", 30.0), ("near", 90.0)] {
            history.accounts.insert(history_key(Provider::Claude, id), weeks(&[peak; 4], 100).0);
        }
        let now = weeks(&[30.0; 4], 100).1;
        let read = |id: &str, used: f64, resets_in: Duration| AccountUsage { id: id.into(), fetched_at: Some(now), ..reading("weekly", used, now + resets_in) };
        let mut snapshot = Snapshot { accounts: vec![
            read("a1", 10.0, days(3)),
            // Never ran out, but 90% leaves less than the 20% spare a share keeps.
            read("near", 10.0, days(3)),
            // No history here.
            read("a2", 10.0, days(3)),
        ], updated_at: Some(now) };
        attach_room(&mut snapshot, &history, now);
        assert_eq!(snapshot.accounts.iter().map(|a| (a.id.as_str(), a.room_to_share)).collect::<Vec<_>>(), [("a1", true), ("near", false), ("a2", false)]);
        // Four days in at 50%, its pace (87.5%) leaves no spare this week either.
        let mut busy = Snapshot { accounts: vec![read("a1", 50.0, days(3))], updated_at: Some(now) };
        attach_room(&mut busy, &history, now);
        assert!(!busy.accounts[0].room_to_share);
        // A run-out forecast follows the last hours' pace: alone it does not end room (the week's use
        // and its pace do, above).
        let mut burst = Snapshot { accounts: vec![AccountUsage { runs_out_at: Some(now + days(1)), ..read("a1", 10.0, days(3)) }], updated_at: Some(now) };
        attach_room(&mut burst, &history, now);
        assert!(burst.accounts[0].room_to_share);
        // A failed reading is judged on its last windows, not as a week with nothing used.
        let mut failed = Snapshot { accounts: vec![AccountUsage { stale: true, error: Some("http_429".into()), ..read("a1", 50.0, days(3)) }], updated_at: Some(now) };
        attach_room(&mut failed, &history, now);
        assert!(!failed.accounts[0].room_to_share);
    }

    #[test]
    fn cost_per_use_spreads_the_price_over_what_was_used() {
        let (snapshot, history, now) = fleet(&[("a", "20x", &[50.0, 50.0]), ("b", "5x", &[0.0, 0.0]), ("new", "20x", &[10.0])]);
        let r = report(&snapshot, &history, &Settings::default(), None, now);
        let per = |i: usize| r.accounts[i].cost_per_use.as_ref().unwrap().per_percent;
        assert!((per(0).unwrap() - 200.0 / (4.35 * 50.0)).abs() < 1e-9);
        // Nothing used, or too little history to have an average: no figure.
        assert_eq!((per(1), per(2)), (None, None));
        // Blended over the plans with a verdict, in percent of one Max 20x week: the idle Max 5x adds cost, not use.
        let blended = r.providers[0].cost_per_use.per_plan_percent.unwrap();
        assert!((blended - 300.0 / (4.35 * 50.0)).abs() < 1e-9);
        assert!(r.providers[0].cost_per_use.per_local_thread.is_none());
        // Free and unpriced plans have no cost per use.
        let mut free = max("f", "20x", now, 0.0);
        free.plan = Some("free".into());
        let r = report(&Snapshot { accounts: vec![free], updated_at: None }, &History::default(), &Settings::default(), None, now);
        assert!(r.accounts[0].cost_per_use.is_none() && r.providers[0].cost_per_use.per_plan_percent.is_none());
    }

    #[test]
    fn codex_cost_per_thread_counts_this_pcs_threads_only() {
        let now = at("2026-10-21T12:00:00Z");
        let local = local_codex(now);
        let snapshot = Snapshot { accounts: vec![codex_pro("u1:acct-idle", 0.0, days(7), now), codex_pro("u2:acct-busy", 5.0, days(3), now)], updated_at: None };
        let r = report(&snapshot, &History::default(), &Settings::default(), Some(&local), now);
        assert_eq!(r.accounts[0].cost_per_use.as_ref().unwrap().per_local_thread, None);
        let busy = r.accounts[1].cost_per_use.as_ref().unwrap().per_local_thread.unwrap();
        assert!((busy - 200.0 * 28.0 / 30.44 / 5.0).abs() < 1e-9);
        let blended = r.providers[0].cost_per_use.per_local_thread.unwrap();
        assert!((blended - 400.0 * 28.0 / 30.44 / 5.0).abs() < 1e-9);
        // Without this PC's history there is nothing to count.
        let r = report(&snapshot, &History::default(), &Settings::default(), None, now);
        assert!(r.providers[0].cost_per_use.per_local_thread.is_none());
    }

    #[test]
    fn credits_track_what_was_spent_across_a_top_up() {
        let start = at("2026-10-01T00:00:00Z");
        let mut acc = codex_pro("u:a", 10.0, days(3), start);
        let mut h = AccountHistory::default();
        for (i, balance) in ["100", "80", "1,120", "1,110"].into_iter().enumerate() {
            acc.credits = Some(balance.into());
            observe(&mut h, &acc, start + Duration::hours(i as i64));
        }
        // A stale reading or none at all changes nothing.
        acc.stale = true;
        acc.credits = Some("5".into());
        observe(&mut h, &acc, start + days(1));
        let m = h.credits.clone().unwrap();
        assert_eq!((m.balance, m.spent, m.since), (1110.0, 30.0, start));
        let info = credit_info(Some("1110"), Some(&m)).unwrap();
        assert_eq!((info.balance, info.unlimited, info.spent, info.since), (Some(1110.0), false, Some(30.0), Some(start)));
        // Unlimited has no balance and nothing to spend; no credits ever and none now is no entry.
        let info = credit_info(Some("unlimited"), None).unwrap();
        assert_eq!((info.balance, info.unlimited, info.spent), (None, true, None));
        assert_eq!(credit_info(None, None), None);
        assert_eq!(credit_info(Some("n/a"), None), None);
        // The report shows them for Codex accounts and totals the balances.
        let now = start + days(2);
        let mut acc = codex_pro("u:a", 10.0, days(3), now);
        acc.credits = Some("1110".into());
        let mut history = History::default();
        history.accounts.insert("Codex:u:a".into(), h);
        let r = report(&Snapshot { accounts: vec![acc], updated_at: None }, &history, &Settings::default(), None, now);
        assert_eq!(r.accounts[0].credits.as_ref().and_then(|c| c.spent), Some(30.0));
        assert_eq!(r.providers[0].credit_balance, Some(1110.0));
        // The trend survives a save.
        let json = serde_json::to_string(&history).unwrap();
        let back: History = serde_json::from_str(&json).unwrap();
        assert_eq!(back.accounts["Codex:u:a"].credits.as_ref().map(|c| c.spent), Some(30.0));
    }
}
