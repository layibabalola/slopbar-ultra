//! Google Gemini usage from Gemini CLI OAuth credentials (`cloudcode-pa.googleapis.com`)
//! or from the local Antigravity CLI (`agy usage --json`).

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use crate::model::{BillingHints, UsageWindow};

const LOAD_CODE_ASSIST_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";
const RETRIEVE_QUOTA_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota";

const FIVE_HOURS: i64 = 18_000;
const ONE_DAY: i64 = 86_400;
const ONE_WEEK: i64 = 604_800;

pub struct GeminiUsage {
    pub windows: Vec<UsageWindow>,
    pub billing: Option<BillingHints>,
}

/// Maps Google Cloud Code Assist / Gemini tier IDs and names to a normalized plan key.
pub(crate) fn plan_from_tier(tier_id: Option<&str>, tier_name: Option<&str>) -> Option<String> {
    let raw = tier_id
        .filter(|s| !s.trim().is_empty())
        .or_else(|| tier_name.filter(|s| !s.trim().is_empty()))?
        .trim()
        .to_ascii_lowercase();
    if raw.contains("ultra") {
        Some("ultra".into())
    } else if raw.contains("pro") {
        Some("pro".into())
    } else if raw.contains("enterprise") {
        Some("enterprise".into())
    } else if raw.contains("standard") {
        Some("standard".into())
    } else if raw.contains("free") || raw.contains("legacy") || raw.contains("individual") {
        Some("free".into())
    } else {
        Some(raw)
    }
}

/// Extracts `(cloudaicompanionProject, BillingHints)` from a `loadCodeAssist` response.
pub(crate) fn parse_code_assist(raw: &Value) -> (Option<String>, Option<BillingHints>) {
    let project = raw["cloudaicompanionProject"]
        .as_str()
        .or_else(|| raw["cloudaicompanionProject"]["id"].as_str())
        .filter(|s| !s.trim().is_empty())
        .map(String::from);
    // Prefer paidTier over currentTier (matching @google/gemini-cli's _doSetupUser),
    // falling back to currentTier if paidTier is null or an empty object without id/name.
    let has_tier_fields = |t: &Value| {
        t["id"].as_str().is_some_and(|s| !s.trim().is_empty())
            || t["name"].as_str().is_some_and(|s| !s.trim().is_empty())
    };
    let tier_obj = raw.get("paidTier").filter(|t| has_tier_fields(t)).or_else(|| raw.get("currentTier"));
    let tier_id = tier_obj
        .and_then(|t| t["id"].as_str())
        .or_else(|| raw["currentTier"].as_str())
        .filter(|s| !s.trim().is_empty());
    let tier_name = tier_obj
        .and_then(|t| t["name"].as_str())
        .filter(|s| !s.trim().is_empty());
    let plan_type = plan_from_tier(tier_id, tier_name);
    let billing = if tier_id.is_some() || plan_type.is_some() {
        Some(BillingHints {
            tier: tier_id.map(String::from),
            plan_type,
            plan_code: tier_id.map(String::from),
            fetched_at: Some(Utc::now()),
            ..Default::default()
        })
    } else {
        None
    };
    (project, billing)
}

fn parse_reset_time(v: Option<&Value>) -> Option<DateTime<Utc>> {
    let s = v?.as_str()?;
    let dt = DateTime::parse_from_rfc3339(s).ok()?.with_timezone(&Utc);
    // Antigravity/Cloud Code emit 1970-01-01T00:00:00Z for untouched buckets.
    (dt.timestamp() > 86_400).then_some(dt)
}

fn remaining_fraction(bucket: &Value) -> Option<f64> {
    let v = bucket.get("remainingFraction").or_else(|| bucket.get("remaining_fraction"));
    match v {
        Some(val) => val.as_f64().filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 1.0)),
        // In proto3 JSON, a zero remainingFraction (fully exhausted) may be omitted when resetTime is present.
        None if parse_reset_time(bucket.get("resetTime").or_else(|| bucket.get("reset_time"))).is_some() => Some(0.0),
        None => None,
    }
}

fn used_from_remaining(remaining: f64) -> f64 {
    ((1.0 - remaining.clamp(0.0, 1.0)) * 100.0).clamp(0.0, 100.0)
}

fn upsert_window(out: &mut Vec<UsageWindow>, candidate: UsageWindow) {
    if let Some(existing) = out.iter_mut().find(|w| w.kind == candidate.kind) {
        if candidate.used_percent > existing.used_percent {
            existing.used_percent = candidate.used_percent;
            existing.resets_at = candidate.resets_at.or(existing.resets_at);
        } else if existing.resets_at.is_none() {
            existing.resets_at = candidate.resets_at;
        }
    } else {
        out.push(candidate);
    }
}

/// Parses a `retrieveUserQuota` JSON payload (either top-level `buckets` or `groups[].buckets`).
pub(crate) fn parse_quota(raw: &Value) -> Result<Vec<UsageWindow>, String> {
    let mut all_buckets: Vec<(Option<&str>, &Value)> = Vec::new();
    if let Some(buckets) = raw.get("buckets").and_then(Value::as_array) {
        for b in buckets {
            all_buckets.push((None, b));
        }
    }
    if let Some(groups) = raw.get("groups").and_then(Value::as_array) {
        for g in groups {
            let group_name = g.get("group").or_else(|| g.get("name")).and_then(Value::as_str);
            if let Some(buckets) = g.get("buckets").and_then(Value::as_array) {
                for b in buckets {
                    all_buckets.push((group_name, b));
                }
            }
        }
    }
    if all_buckets.is_empty() && raw.get("buckets").is_none() && raw.get("groups").is_none() {
        return Err("bad_response".into());
    }
    let mut windows = Vec::new();
    for (group_name, bucket) in all_buckets {
        let Some(rem) = remaining_fraction(bucket) else { continue };
        let used_percent = used_from_remaining(rem);
        let resets_at = parse_reset_time(bucket.get("resetTime").or_else(|| bucket.get("reset_time")));
        if let Some(win) = bucket.get("window").and_then(Value::as_str) {
            let secondary = group_name.is_some_and(|n| !n.to_ascii_lowercase().contains("gemini"));
            let (kind, secs) = match (win.to_ascii_lowercase().as_str(), secondary) {
                ("5h" | "five_hour" | "session", false) => ("session", Some(FIVE_HOURS)),
                ("weekly" | "7d" | "seven_day", false) => ("weekly", Some(ONE_WEEK)),
                ("5h" | "five_hour" | "session", true) => ("session_other", Some(FIVE_HOURS)),
                ("weekly" | "7d" | "seven_day", true) => ("weekly_other", Some(ONE_WEEK)),
                _ => ("window", None),
            };
            if secondary && used_percent <= 0.0 && resets_at.is_none() {
                continue;
            }
            upsert_window(&mut windows, UsageWindow { kind: kind.into(), window_seconds: secs, used_percent, resets_at });
            continue;
        }
        let model = bucket
            .get("modelId")
            .or_else(|| bucket.get("model_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let kind = if model.contains("pro") {
            "gemini_pro"
        } else if model.contains("flash") {
            "gemini_flash"
        } else {
            "daily"
        };
        upsert_window(
            &mut windows,
            UsageWindow {
                kind: kind.into(),
                window_seconds: Some(ONE_DAY),
                used_percent,
                resets_at,
            },
        );
    }
    // Consistent order: session, weekly, gemini_pro, gemini_flash, daily, others.
    windows.sort_by_key(|w| match w.kind.as_str() {
        "session" => 0,
        "weekly" => 1,
        "gemini_pro" => 2,
        "gemini_flash" => 3,
        "daily" => 4,
        "session_other" => 5,
        "weekly_other" => 6,
        _ => 7,
    });
    Ok(windows)
}

/// Parses the JSON output of `agy usage --json`.
pub(crate) fn parse_agy_usage(raw: &Value) -> Result<Vec<UsageWindow>, String> {
    let data = raw
        .get("command")
        .and_then(|c| c.get("data"))
        .filter(|d| d.is_object())
        .ok_or_else(|| "bad_response".to_string())?;
    parse_quota(data)
}

/// Fetches Gemini CLI quota using a Google OAuth2 access token (`cloudcode-pa.googleapis.com`).
pub async fn fetch(
    client: &reqwest::Client,
    token: &str,
    _slot: &crate::accounts::Slot,
    observe: &super::evidence::Observer<'_>,
) -> Result<GeminiUsage, String> {
    let mut project: Option<String> = None;
    let mut billing = None;

    let load_resp = client
        .post(LOAD_CODE_ASSIST_URL)
        .bearer_auth(token)
        .json(&json!({
            "metadata": {
                "ideType": "IDE_UNSPECIFIED",
                "platform": "PLATFORM_UNSPECIFIED",
                "pluginType": "GEMINI"
            }
        }))
        .send()
        .await;
    match load_resp {
        Ok(resp) => {
            let status = resp.status().as_u16();
            if status == 401 {
                observe(super::evidence::Evidence::outcome(super::evidence::Endpoint::GeminiLoadCodeAssist, Some(status)));
                return Err("token_invalid".into());
            }
            if status == 429 {
                observe(super::evidence::Evidence::outcome(super::evidence::Endpoint::GeminiLoadCodeAssist, Some(status)));
                return Err(super::rate_limited(&resp));
            }
            if resp.status().is_success() {
                match resp.json::<Value>().await {
                    Ok(raw) => {
                        observe(super::evidence::capture(super::evidence::Endpoint::GeminiLoadCodeAssist, status, &raw));
                        let (p, b) = parse_code_assist(&raw);
                        project = p;
                        billing = b;
                    }
                    Err(_) => observe(super::evidence::Evidence::outcome(super::evidence::Endpoint::GeminiLoadCodeAssist, Some(status))),
                }
            } else {
                observe(super::evidence::Evidence::outcome(super::evidence::Endpoint::GeminiLoadCodeAssist, Some(status)));
            }
        }
        Err(_) => observe(super::evidence::Evidence::outcome(super::evidence::Endpoint::GeminiLoadCodeAssist, None)),
    }

    // Only fall back to GOOGLE_CLOUD_PROJECT if loadCodeAssist did not return a per-account project.
    if project.is_none() {
        project = std::env::var("GOOGLE_CLOUD_PROJECT")
            .ok()
            .filter(|s| !s.trim().is_empty());
    }
    let body = match &project {
        Some(p) => json!({ "project": p }),
        None => json!({}),
    };
    let resp = client
        .post(RETRIEVE_QUOTA_URL)
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .map_err(|e| crate::net::failure_text(&e))?;
    let status = resp.status().as_u16();
    if status == 401 {
        return Err("token_invalid".into());
    }
    if status == 429 {
        return Err(super::rate_limited(&resp));
    }
    if !resp.status().is_success() {
        return Err(format!("http_{status}"));
    }
    let raw: Value = match resp.json().await {
        Ok(raw) => raw,
        Err(_) => {
            observe(super::evidence::Evidence::outcome(super::evidence::Endpoint::GeminiQuota, Some(status)));
            return Err("bad_response".into());
        }
    };
    observe(super::evidence::capture(super::evidence::Endpoint::GeminiQuota, status, &raw));
    let windows = parse_quota(&raw)?;
    Ok(GeminiUsage { windows, billing })
}

// A background refresh must never start a prompt (`agy -p /usage` can open Google sign-in).
// Desktop's last login does not establish that the CLI is signed in to the same account.
#[derive(Default)]
struct AgyPoll {
    timed_out: Option<String>,
}

impl AgyPoll {
    fn read(&mut self, email: &str, mut run: impl FnMut(&[&str]) -> Result<Vec<u8>, &'static str>) -> Result<Vec<u8>, &'static str> {
        let version = run(&["--version"])?;
        let version = std::str::from_utf8(&version).unwrap_or_default().trim();
        let parts: Vec<_> = version.split('.').map(|s| s.parse::<u32>().ok()).collect();
        match parts.as_slice() {
            [Some(1), Some(6..), Some(_)] => self.check_login(email, run(&["login", "--status"]))?,
            // These builds support the quota subcommand but have no status-only login.
            // Allow only that command, inside the single-process Windows job.
            [Some(1), Some(5), Some(25 | 26)] if cfg!(windows) => {}
            _ => return Err("monitor_setup"),
        }
        if self.timed_out.as_deref().is_some_and(|e| e.eq_ignore_ascii_case(email)) {
            return Err("timeout");
        }
        let result = run(&["usage", "--json"]);
        self.timed_out = matches!(result, Err("timeout")).then(|| email.to_owned());
        result
    }

    fn check_login(&mut self, email: &str, status: Result<Vec<u8>, &'static str>) -> Result<(), &'static str> {
        let status = match status {
            Ok(status) => status,
            Err("token_invalid") => {
                self.timed_out = None;
                return Err("monitor_setup");
            }
            Err(error) => return Err(error),
        };
        let signed_in = std::str::from_utf8(&status).ok()
            .and_then(|s| s.trim().strip_prefix("Signed in as "))
            .and_then(|s| s.split_whitespace().next());
        if !signed_in.is_some_and(|user| user.eq_ignore_ascii_case(email)) {
            return Err("monitor_setup");
        }
        Ok(())
    }
}

pub async fn fetch_antigravity(email: Option<&str>, observe: &super::evidence::Observer<'_>) -> Result<GeminiUsage, String> {
    let email = email.filter(|s| !s.is_empty()).ok_or("monitor_setup")?.to_owned();
    let Some(exe) = crate::cli::find_antigravity() else {
        return Err("CLI not found".into());
    };
    let out = tokio::task::spawn_blocking(move || {
        static POLL: std::sync::Mutex<AgyPoll> = std::sync::Mutex::new(AgyPoll { timed_out: None });
        let mut poll = POLL.lock().unwrap_or_else(|e| e.into_inner());
        poll.read(&email, |args| {
            let mut cmd = crate::sources::command(&exe.to_string_lossy());
            cmd.args(args)
                .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
            let out = crate::sources::single_process_output(&mut cmd, std::time::Duration::from_secs(15)).ok_or("timeout")?;
            out.status.success().then_some(out.stdout).ok_or("token_invalid")
        })
    })
    .await
    .unwrap_or(Err("bad_response"))
    .map_err(|error| {
        observe(super::evidence::Evidence::outcome(super::evidence::Endpoint::GeminiAgyUsage, None));
        error.to_string()
    })?;
    let raw: Value = serde_json::from_slice(&out).map_err(|_| {
        observe(super::evidence::Evidence::outcome(super::evidence::Endpoint::GeminiAgyUsage, Some(200)));
        "bad_response".to_string()
    })?;
    observe(super::evidence::capture(super::evidence::Endpoint::GeminiAgyUsage, 200, &raw));
    let windows = parse_agy_usage(&raw)?;
    Ok(GeminiUsage { windows, billing: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMAIL: &str = "person@example.invalid";
    const STATUS: &[u8] = b"Signed in as Person@example.invalid (test plan)\r\n";

    #[test]
    fn agy_never_asks_legacy_or_unknown_clis_to_log_in() {
        for version in ["1.5.20", "", "unknown", "1.6.unknown"] {
            let result = AgyPoll::default().read(EMAIL, |args| {
                assert_eq!(args, ["--version"]);
                Ok(version.as_bytes().to_vec())
            });
            assert_eq!(result, Err("monitor_setup"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn agy_legacy_quota_subcommand_never_enters_login_or_prompt_mode() {
        for version in ["1.5.25", "1.5.26"] {
            let mut poll = AgyPoll::default();
            for result in [Ok(b"{}".to_vec()), Err("token_invalid"), Err("timeout")] {
                let mut calls = Vec::new();
                let actual = poll.read(EMAIL, |args| {
                    calls.push(args.join(" "));
                    if args == ["--version"] { Ok(version.as_bytes().to_vec()) } else { result.clone() }
                });
                assert_eq!(actual, result);
                assert_eq!(calls, ["--version", "usage --json"]);
            }
            assert_eq!(poll.read(EMAIL, |args| {
                assert_eq!(args, ["--version"]);
                Ok(version.as_bytes().to_vec())
            }), Err("timeout"));
        }
    }

    #[test]
    fn agy_skips_usage_without_a_matching_signed_in_cli() {
        let mut poll = AgyPoll::default();
        for status in [
            Err("token_invalid"), Err("timeout"), Ok(Vec::new()),
            Ok(b"Signed in as other@example.invalid".to_vec()),
            Ok(b"Signed in as person@example.invalid.extra".to_vec()),
            Ok(b"Sign in as person@example.invalid".to_vec()),
        ] {
            let mut calls = 0;
            let result = poll.read(EMAIL, |args| {
                if args == ["--version"] { return Ok(b"1.6.0\r\n".to_vec()); }
                calls += 1;
                assert_eq!(args, ["login", "--status"]);
                status.clone()
            });
            assert!(result.is_err());
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn agy_does_not_start_prompt_mode_or_repeat_a_stalled_usage_check() {
        let mut poll = AgyPoll::default();
        let mut calls = Vec::new();
        for outcome in [Ok(b"{}".to_vec()), Err("token_invalid"), Err("timeout")] {
            let result = poll.read(EMAIL, |args| {
                if args == ["--version"] { return Ok(b"1.6.0".to_vec()); }
                calls.push(args.join(" "));
                if args == ["login", "--status"] { Ok(STATUS.to_vec()) } else { outcome.clone() }
            });
            assert_eq!(result, outcome);
            assert_eq!(std::mem::take(&mut calls), ["login --status", "usage --json"]);
        }
        for _ in 0..32 {
            assert_eq!(poll.read(EMAIL, |args| {
                if args == ["--version"] { return Ok(b"1.6.0".to_vec()); }
                assert_eq!(args, ["login", "--status"]);
                Ok(STATUS.to_vec())
            }), Err("timeout"));
        }
        assert_eq!(poll.read(EMAIL, |args| match args {
            ["--version"] => Ok(b"1.6.0".to_vec()),
            ["login", "--status"] => Err("token_invalid"),
            _ => panic!("unexpected CLI command"),
        }), Err("monitor_setup"));
        assert_eq!(poll.read(EMAIL, |args| match args {
            ["--version"] => Ok(b"1.6.0".to_vec()),
            ["login", "--status"] => Ok(STATUS.to_vec()),
            ["usage", "--json"] => Ok(b"{}".to_vec()),
            _ => panic!("unexpected CLI command"),
        }), Ok(b"{}".to_vec()));
    }

    #[test]
    fn parses_gemini_cli_retrieve_user_quota_buckets() {
        let raw = json!({
            "buckets": [
                {
                    "modelId": "gemini-2.5-pro",
                    "tokenType": "REQUESTS",
                    "remainingFraction": 0.72,
                    "resetTime": "2026-12-08T00:00:00Z"
                },
                {
                    "modelId": "gemini-3.1-pro-preview",
                    "tokenType": "REQUESTS",
                    "remainingFraction": 0.40,
                    "resetTime": "2026-12-08T02:00:00Z"
                },
                {
                    "modelId": "gemini-2.5-flash",
                    "tokenType": "REQUESTS",
                    "remainingFraction": 0.90,
                    "resetTime": "2026-12-08T00:00:00Z"
                }
            ]
        });
        let windows = parse_quota(&raw).unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].kind, "gemini_pro");
        assert!((windows[0].used_percent - 60.0).abs() < 0.01);
        assert_eq!(windows[0].window_seconds, Some(ONE_DAY));
        assert_eq!(windows[1].kind, "gemini_flash");
        assert!((windows[1].used_percent - 10.0).abs() < 0.01);
    }

    #[test]
    fn parses_exhausted_proto3_omitted_remaining_fraction() {
        let raw = json!({
            "buckets": [
                {
                    "modelId": "gemini-2.5-pro",
                    "resetTime": "2026-12-08T00:00:00Z"
                }
            ]
        });
        let windows = parse_quota(&raw).unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].kind, "gemini_pro");
        assert_eq!(windows[0].used_percent, 100.0);
    }

    #[test]
    fn parses_antigravity_agy_usage_json() {
        let raw = json!({
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {
                                    "window": "weekly",
                                    "remaining_fraction": 0.94,
                                    "reset_time": "2026-12-14T19:37:28Z"
                                },
                                {
                                    "window": "5h",
                                    "remaining_fraction": 0.78,
                                    "reset_time": "2026-12-08T05:37:28Z"
                                }
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {
                                    "window": "weekly",
                                    "remaining_fraction": 1.0,
                                    "reset_time": "1970-01-01T00:00:00Z"
                                },
                                {
                                    "window": "5h",
                                    "remaining_fraction": 0.5,
                                    "reset_time": "2026-12-08T04:00:00Z"
                                }
                            ]
                        }
                    ]
                }
            }
        });
        let windows = parse_agy_usage(&raw).unwrap();
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].kind, "session");
        assert!((windows[0].used_percent - 22.0).abs() < 0.01);
        assert_eq!(windows[0].window_seconds, Some(FIVE_HOURS));
        assert_eq!(windows[1].kind, "weekly");
        assert!((windows[1].used_percent - 6.0).abs() < 0.01);
        assert_eq!(windows[1].window_seconds, Some(ONE_WEEK));
        assert_eq!(windows[2].kind, "session_other");
        assert!((windows[2].used_percent - 50.0).abs() < 0.01);
    }

    #[test]
    fn code_assist_prefers_paid_tier_and_accepts_object_project() {
        let raw = json!({
            "cloudaicompanionProject": { "id": "synth-obj-project" },
            "currentTier": { "id": "standard-tier", "name": "Standard" },
            "paidTier": { "id": "g1-ultra-tier", "name": "Google AI Ultra" }
        });
        let (project, billing) = parse_code_assist(&raw);
        assert_eq!(project.as_deref(), Some("synth-obj-project"));
        assert_eq!(billing.unwrap().plan_type.as_deref(), Some("ultra"));
    }

    #[test]
    fn parses_load_code_assist_project_and_tiers() {
        let raw = json!({
            "cloudaicompanionProject": "synth-proj-123",
            "currentTier": { "id": "g1-pro-tier", "name": "Google AI Pro" }
        });
        let (proj, billing) = parse_code_assist(&raw);
        assert_eq!(proj.as_deref(), Some("synth-proj-123"));
        let b = billing.unwrap();
        assert_eq!(b.plan_type.as_deref(), Some("pro"));
        assert_eq!(b.tier.as_deref(), Some("g1-pro-tier"));
        assert_eq!(plan_from_tier(Some("g1-ultra-tier"), None).as_deref(), Some("ultra"));
        assert_eq!(plan_from_tier(Some("standard-tier"), None).as_deref(), Some("standard"));
        assert_eq!(plan_from_tier(Some("enterprise-tier"), None).as_deref(), Some("enterprise"));
        assert_eq!(plan_from_tier(Some("free-tier"), None).as_deref(), Some("free"));
    }
}
