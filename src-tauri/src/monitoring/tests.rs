use super::*;
use crate::test_support::{slot, TempDir};
use std::collections::VecDeque;
use std::sync::Mutex as SyncMutex;

struct Scripted {
    replies: SyncMutex<VecDeque<Result<Reply, Failure>>>,
    refreshes: SyncMutex<Vec<String>>,
}

impl Scripted {
    fn new(replies: impl IntoIterator<Item = Result<Reply, Failure>>) -> Self {
        Self {
            replies: SyncMutex::new(replies.into_iter().collect()),
            refreshes: SyncMutex::new(vec![]),
        }
    }
    fn calls(&self) -> Vec<String> {
        self.refreshes.lock().unwrap().clone()
    }
}

impl Refresh for Scripted {
    async fn refresh(&self, session: &Session) -> Result<Reply, Failure> {
        self.refreshes
            .lock()
            .unwrap()
            .push(session.refresh_token.clone());
        // Allow a competing poll to enter while this simulated network call is in flight.
        tokio::task::yield_now().await;
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected refresh")
    }
}

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).unwrap()
}
fn reply(access: &str, refresh: Option<&str>) -> Result<Reply, Failure> {
    Ok(Reply {
        access_token: access.into(),
        refresh_token: refresh.map(String::from),
        expires_in: Some(3600),
        token_type: Some("Bearer".into()),
        scope: None,
        refresh_token_expires_in: None,
    })
}
fn cli() -> Slot {
    slot("account:org", "cli-access", "cli-refresh", 0)
}
fn login() -> Slot {
    slot("account:org", "monitor-access-1", "monitor-refresh-1", 0)
}

#[test]
fn health_names_the_site_sign_ins_are_renewed_at() {
    assert!(CLAUDE_TOKEN_URL.starts_with(&format!("https://{}/", token_host(Provider::Claude))));
    assert!(CODEX_TOKEN_URL.starts_with(&format!("https://{}/", token_host(Provider::Codex))));
}

#[tokio::test]
async fn diagnostic_refresh_trace_is_secret_free_and_recording_failure_cannot_break_renewal() {
    let dir = TempDir::new();
    let journal = dir.0.join("journal");
    // A directory at the journal-file path simulates storage failure.
    std::fs::create_dir(&journal).unwrap();
    let recorder = std::sync::Arc::new(crate::diagnostics::Recorder::new(journal));
    recorder.start();
    let monitor = Monitor::new(dir.0.join("sessions")).with_diagnostics(recorder.clone());
    let expected = cli();
    let transport = Scripted::new([Err(Failure::Transient), reply("PRIVATE-new-access", Some("PRIVATE-new-refresh"))]);
    monitor.connect(&expected, &login(), &[]).await.unwrap();
    assert_eq!(monitor.token_with(&expected, &transport, None, now()).await.err().as_deref(), Some("monitor_network"));
    assert_eq!(monitor.token_with(&expected, &transport, None, now() + chrono::Duration::minutes(6)).await.unwrap().0, "PRIVATE-new-access");
    // Storage failures are recorded asynchronously; wait for this write before
    // asserting its result rather than racing the diagnostic worker. A flush waits
    // FLUSH_WAIT at most, which a starved run can outlast, so drain.
    recorder.drain();
    let report = String::from_utf8(recorder.report(&crate::model::Snapshot::default(), &crate::settings::Settings::default()).unwrap()).unwrap();
    for private in ["PRIVATE", "monitor-access-1", "monitor-refresh-1", "cli-refresh", "account:org", "test@example.invalid"] { assert!(!report.contains(private)); }
    let data: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert!(data["storage_errors"].as_u64().unwrap() > 0);
    let outcomes: Vec<_> = data["events"].as_array().unwrap().iter().filter_map(|r| r["event"]["outcome"].as_str()).collect();
    assert_eq!(outcomes, ["started", "transient", "started", "success"]);
}

#[tokio::test]
async fn inactive_account_renews_repeatedly_across_restart_without_using_cli_session() {
    let dir = TempDir::new();
    let expected = cli();
    let original = serde_json::to_vec(&expected).unwrap();
    let transport = Scripted::new([
        reply("access-2", Some("refresh-2")),
        reply("access-3", Some("refresh-3")),
    ]);
    let monitor = Monitor::new(dir.0.clone());
    monitor.connect(&expected, &login(), &[]).await.unwrap();
    assert_eq!(
        monitor
            .token_with(&expected, &transport, None, now())
            .await
            .unwrap()
            .0,
        "access-2"
    );
    drop(monitor);
    // Neither a recent CLI login nor a running CLI exists. Use the saved rotated token.
    let restarted = Monitor::new(dir.0.clone());
    assert_eq!(
        restarted
            .token_with(
                &expected,
                &transport,
                None,
                now() + chrono::Duration::days(30)
            )
            .await
            .unwrap()
            .0,
        "access-3"
    );
    assert_eq!(transport.calls(), ["monitor-refresh-1", "refresh-2"]);
    assert_eq!(serde_json::to_vec(&expected).unwrap(), original);
    let saved: Session =
        serde_json::from_slice(&private_store::load_secret(&restarted.path(&expected)).unwrap())
            .unwrap();
    assert_eq!(saved.refresh_token, "refresh-3");
}

#[tokio::test]
async fn concurrent_unauthorized_polls_rotate_only_once() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    let mut fresh = login();
    fresh.data["credentials"]["claudeAiOauth"]["expiresAt"] =
        json!((now() + chrono::Duration::hours(1)).timestamp_millis());
    let expected = cli();
    monitor.connect(&expected, &fresh, &[]).await.unwrap();
    let transport = Scripted::new([reply("access-2", Some("refresh-2"))]);
    let (a, b) = tokio::join!(
        monitor.token_with(&expected, &transport, Some("monitor-access-1"), now()),
        monitor.token_with(&expected, &transport, Some("monitor-access-1"), now()),
    );
    assert_eq!(a.unwrap().0, "access-2");
    assert_eq!(b.unwrap().0, "access-2");
    assert_eq!(transport.calls().len(), 1);
}

#[tokio::test]
async fn still_valid_monitor_token_needs_no_refresh() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    let fresh = slot(
        "account:org",
        "monitor-access",
        "monitor-refresh",
        (now() + chrono::Duration::hours(1)).timestamp_millis(),
    );
    monitor.connect(&cli(), &fresh, &[]).await.unwrap();
    let transport = Scripted::new([]);
    assert_eq!(
        monitor
            .token_with(&cli(), &transport, None, now())
            .await
            .unwrap()
            .0,
        "monitor-access"
    );
    assert!(transport.calls().is_empty());
}

#[tokio::test]
async fn rejects_shared_cli_tokens_and_wrong_account_or_provider() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    assert_eq!(
        monitor.connect(&cli(), &cli(), &[]).await,
        Err("monitor_shared_login".into())
    );
    assert_eq!(
        monitor.connect(&cli(), &login(), &[login()]).await,
        Err("monitor_shared_login".into())
    );
    let mut wrong = login();
    wrong.id = "different:org".into();
    assert_eq!(
        monitor.connect(&cli(), &wrong, &[]).await,
        Err("monitor_wrong_account".into())
    );
    wrong.id = cli().id;
    wrong.provider = Provider::Codex;
    assert_eq!(
        monitor.connect(&cli(), &wrong, &[]).await,
        Err("monitor_wrong_account".into())
    );
    assert!(!monitor.connected(&cli()));
}

#[tokio::test]
async fn revoked_refresh_requires_reconnect_even_after_restart() {
    for failure in [Failure::Revoked] {
        let dir = TempDir::new();
        let monitor = Monitor::new(dir.0.clone());
        monitor.connect(&cli(), &login(), &[]).await.unwrap();
        let transport = Scripted::new([Err(failure)]);
        assert_eq!(
            monitor.token_with(&cli(), &transport, None, now()).await,
            Err("monitor_reconnect".into())
        );
        let restarted = Monitor::new(dir.0.clone());
        assert_eq!(
            restarted
                .token_with(&cli(), &transport, None, now() + chrono::Duration::days(1))
                .await,
            Err("monitor_reconnect".into())
        );
        assert_eq!(transport.calls().len(), 1);
    }
}

#[tokio::test]
async fn rate_limit_and_network_failure_back_off_then_recover() {
    for (failure, delay, code) in [
        (Failure::RateLimited(900), 900, "rate_limited"),
        (Failure::Transient, 300, "monitor_network"),
        // The network's proxy: the same wait as any connection failure, with its own reason.
        (Failure::Proxy("proxy_script"), 300, "proxy_script"),
    ] {
        let dir = TempDir::new();
        let monitor = Monitor::new(dir.0.clone());
        monitor.connect(&cli(), &login(), &[]).await.unwrap();
        let transport = Scripted::new([Err(failure), reply("access-2", None)]);
        assert_eq!(
            monitor.token_with(&cli(), &transport, None, now()).await,
            Err(code.into())
        );
        assert_eq!(
            monitor
                .token_with(
                    &cli(),
                    &transport,
                    None,
                    now() + chrono::Duration::seconds(delay - 1)
                )
                .await,
            Err(code.into())
        );
        assert_eq!(transport.calls().len(), 1);
        assert_eq!(
            monitor
                .token_with(
                    &cli(),
                    &transport,
                    None,
                    now() + chrono::Duration::seconds(delay)
                )
                .await
                .unwrap()
                .0,
            "access-2"
        );
        assert_eq!(transport.calls().len(), 2);
    }
}

#[tokio::test]
async fn failed_disk_write_keeps_rotated_refresh_token_and_never_replays_old_one() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    monitor.connect(&cli(), &login(), &[]).await.unwrap();
    let path = monitor.path(&cli());
    // Force the atomic rename to fail even when tests run as an administrator.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let transport = Scripted::new([
        reply("access-2", Some("refresh-2")),
        reply("access-3", Some("refresh-3")),
    ]);
    assert_eq!(
        monitor.token_with(&cli(), &transport, None, now()).await,
        Err("monitor_storage".into())
    );
    assert_eq!(
        monitor.token_with(&cli(), &transport, None, now()).await,
        Err("monitor_storage".into())
    );
    assert_eq!(transport.calls(), ["monitor-refresh-1"]);
    std::fs::remove_dir(&path).unwrap();
    assert_eq!(
        monitor
            .token_with(&cli(), &transport, None, now())
            .await
            .unwrap()
            .0,
        "access-2"
    );
    assert_eq!(
        monitor
            .token_with(&cli(), &transport, None, now() + chrono::Duration::hours(2))
            .await
            .unwrap()
            .0,
        "access-3"
    );
    assert_eq!(transport.calls(), ["monitor-refresh-1", "refresh-2"]);
}

#[tokio::test]
async fn rejection_of_renewed_token_is_terminal_but_old_poll_cannot_invalidate_new_login() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    monitor.connect(&cli(), &login(), &[]).await.unwrap();
    monitor.reject(&cli(), "monitor-access-1").await.unwrap();
    let restarted = Monitor::new(dir.0.clone());
    let transport = Scripted::new([reply("access-2", None)]);
    assert_eq!(
        restarted.token_with(&cli(), &transport, None, now()).await,
        Err("monitor_reconnect".into())
    );
    let fresh = slot("account:org", "new-login", "new-login-refresh", 0);
    restarted.connect(&cli(), &fresh, &[]).await.unwrap();
    restarted.reject(&cli(), "monitor-access-1").await.unwrap();
    assert_eq!(
        restarted
            .token_with(&cli(), &transport, None, now())
            .await
            .unwrap()
            .0,
        "access-2"
    );
    assert_eq!(transport.calls(), ["new-login-refresh"]);
}

#[tokio::test]
async fn codex_renews_from_jwt_expiry_and_preserves_account_routing() {
    let dir = TempDir::new();
    let mut expected = cli();
    expected.provider = Provider::Codex;
    expected.data = json!({"auth":{"tokens":{"access_token":"cli", "refresh_token":"cli-refresh", "account_id":"workspace"}}});
    let mut fresh = expected.clone();
    let jwt = format!(
        "header.{}.signature",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"exp":1}"#)
    );
    fresh.data["auth"]["tokens"]["access_token"] = json!(jwt);
    fresh.data["auth"]["tokens"]["refresh_token"] = json!("codex-monitor-refresh");
    let monitor = Monitor::new(dir.0.clone());
    monitor.connect(&expected, &fresh, &[]).await.unwrap();
    let transport = Scripted::new([reply("codex-access", None)]);
    assert_eq!(
        monitor
            .token_with(&expected, &transport, None, now())
            .await
            .unwrap(),
        ("codex-access".into(), Some("workspace".into()))
    );
    assert_eq!(transport.calls(), ["codex-monitor-refresh"]);
}

#[tokio::test]
async fn mismatched_or_corrupt_persisted_session_is_never_sent() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    monitor.connect(&cli(), &login(), &[]).await.unwrap();
    let mut wrong = cli();
    wrong.id = "other:org".into();
    std::fs::copy(monitor.path(&cli()), monitor.path(&wrong)).unwrap();
    let transport = Scripted::new([]);
    assert_eq!(
        monitor.token_with(&wrong, &transport, None, now()).await,
        Err("monitor_wrong_account".into())
    );
    std::fs::write(monitor.path(&wrong), b"corrupt").unwrap();
    assert_eq!(
        monitor.token_with(&wrong, &transport, None, now()).await,
        Err("monitor_storage".into())
    );
    assert!(transport.calls().is_empty());
}

#[tokio::test]
async fn removal_deletes_persisted_session_and_in_memory_refresh_token() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    monitor.connect(&cli(), &login(), &[]).await.unwrap();
    monitor.remove(&cli()).await.unwrap();
    assert!(!monitor.connected(&cli()));
    assert_eq!(
        monitor
            .token_with(&cli(), &Scripted::new([]), None, now())
            .await,
        Err("monitor_setup".into())
    );
}

#[test]
fn connect_remove_and_disconnect_share_a_reservation_until_mutations_finish() {
    let operations = Operations::default();
    let connect = operations.begin(Provider::Claude, "one").unwrap();
    assert!(operations.begin(Provider::Claude, "one").is_err());
    let other = operations.begin(Provider::Claude, "two").unwrap();
    drop(connect);
    let remove = operations.begin(Provider::Claude, "one").unwrap();
    assert!(operations.begin(Provider::Claude, "one").is_err());
    drop(remove);
    drop(other);
    assert!(operations.begin(Provider::Claude, "one").is_ok());
}

/// Whether a sign-in is open is asked before every install: a lock a panic poisoned still answers,
/// rather than panicking every install until SlopBar restarts.
#[test]
fn a_poisoned_reservation_lock_still_answers_busy() {
    let operations = Operations::default();
    operations.0.lock().unwrap().insert(SIGN_IN.to_string());
    let lock = operations.0.clone();
    let _ = std::thread::spawn(move || {
        let _held = lock.lock().unwrap();
        panic!("a panic while the lock is held poisons it (synthetic)");
    })
    .join();
    assert!(operations.0.is_poisoned());
    assert!(operations.busy(SIGN_IN), "a monitoring sign-in still shows");
    assert!(!operations.busy("Claude:synthetic-id"));
}

/// An `OpenSignIn` that is taken and not held counts for nothing: `#[must_use]` makes that a warning
/// where it is taken.
#[test]
fn a_sign_in_s_mark_must_be_held() {
    let code = crate::source_guard::tokens(include_str!("../monitoring.rs"));
    let marked = "#[must_use = \"a sign-in counts as open only while this is held\"] pub struct OpenSignIn(";
    assert!(crate::source_guard::has(&code, marked),
        "{}", crate::source_guard::lost("monitoring.rs", marked, "monitoring::tests::a_sign_in_s_mark_must_be_held (src-tauri/src/monitoring/tests.rs)"));
}

#[test]
fn sign_ins_are_counted_and_none_is_refused() {
    let sign_ins = SignIns::default();
    assert!(!sign_ins.any());
    let first = sign_ins.open();
    let second = sign_ins.open();
    assert!(sign_ins.any(), "two sign-ins at once: neither is refused");
    drop(first);
    assert!(sign_ins.any(), "one is still open");
    drop(second);
    assert!(!sign_ins.any());
}

/// A sign-in's mark goes however the sign-in ends: it finishes, it fails, it is stopped (its
/// future dropped while it waits on the user, as a stopped "Sign in all accounts" drops its step,
/// or its task aborted) or its task panics.
#[tokio::test]
async fn a_sign_in_lets_go_of_its_mark_however_it_ends() {
    // As an entry point does: the mark first, then the sign-in, which can fail.
    async fn sign_in(sign_ins: &SignIns, ends: Result<(), &str>) -> Result<(), String> {
        let _open = sign_ins.open();
        tokio::task::yield_now().await;
        ends?;
        Ok(())
    }
    let sign_ins = SignIns::default();
    for ends in [Ok(()), Err("monitor_login_failed")] {
        assert_eq!(sign_in(&sign_ins, ends).await.is_ok(), ends.is_ok());
        assert!(!sign_ins.any(), "{ends:?}");
    }
    let mut waiting = Box::pin(async {
        let _open = sign_ins.open();
        std::future::pending::<()>().await
    });
    assert!(futures::poll!(waiting.as_mut()).is_pending());
    assert!(sign_ins.any(), "open while it waits on the user");
    drop(waiting);
    assert!(!sign_ins.any(), "stopped");
    let open = sign_ins.open();
    let task = tokio::spawn(async move {
        let _open = open;
        std::future::pending::<()>().await
    });
    tokio::task::yield_now().await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(!sign_ins.any(), "its task aborted");
    let open = sign_ins.open();
    let task = tokio::spawn(async move {
        let _open = open;
        tokio::task::yield_now().await;
        panic!("a sign-in's task panics (synthetic)");
    });
    assert!(task.await.unwrap_err().is_panic());
    assert!(!sign_ins.any(), "its task panicked");
}

#[tokio::test]
async fn reconnect_saves_new_login_before_revoking_old_chain_and_never_revokes_after_failed_save() {
    struct Inspect {
        path: PathBuf,
        revoked: SyncMutex<Vec<String>>,
    }
    impl Revoke for Inspect {
        async fn revoke(&self, old: &Session) -> bool {
            let saved: Session =
                serde_json::from_slice(&private_store::load_secret(&self.path).unwrap()).unwrap();
            assert_eq!(saved.refresh_token, "new-monitor-refresh");
            self.revoked.lock().unwrap().push(old.refresh_token.clone());
            true
        }
    }
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    monitor.connect(&cli(), &login(), &[]).await.unwrap();
    let inspector = Inspect {
        path: monitor.path(&cli()),
        revoked: SyncMutex::new(vec![]),
    };
    let fresh = slot(
        "account:org",
        "new-monitor-access",
        "new-monitor-refresh",
        0,
    );
    std::fs::remove_file(&inspector.path).unwrap();
    std::fs::create_dir(&inspector.path).unwrap();
    assert_eq!(
        monitor.connect_with(&cli(), &fresh, &[], &inspector).await,
        Err("monitor_storage".into())
    );
    assert!(inspector.revoked.lock().unwrap().is_empty());
    std::fs::remove_dir(&inspector.path).unwrap();
    monitor
        .connect_with(&cli(), &fresh, &[], &inspector)
        .await
        .unwrap();
    assert_eq!(*inspector.revoked.lock().unwrap(), ["monitor-refresh-1"]);
}

#[tokio::test]
async fn one_uncertain_replay_is_allowed_after_backoff_and_budget_survives_restart() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    monitor.connect(&cli(), &login(), &[]).await.unwrap();
    let transport = Scripted::new([Err(Failure::Ambiguous), Err(Failure::Ambiguous)]);
    assert_eq!(
        monitor.token_with(&cli(), &transport, None, now()).await,
        Err("monitor_network".into())
    );
    drop(monitor);
    let monitor = Monitor::new(dir.0.clone());
    assert_eq!(
        monitor
            .token_with(
                &cli(),
                &transport,
                None,
                now() + chrono::Duration::seconds(299)
            )
            .await,
        Err("monitor_network".into())
    );
    assert_eq!(transport.calls().len(), 1);
    assert_eq!(
        monitor
            .token_with(
                &cli(),
                &transport,
                None,
                now() + chrono::Duration::minutes(5)
            )
            .await,
        Err("monitor_uncertain".into())
    );
    drop(monitor);
    let monitor = Monitor::new(dir.0.clone());
    assert_eq!(
        monitor
            .token_with(&cli(), &transport, None, now() + chrono::Duration::days(1))
            .await,
        Err("monitor_uncertain".into())
    );
    assert_eq!(transport.calls().len(), 2);
}

#[tokio::test]
async fn scopes_and_refresh_lifetime_are_persisted_without_inventing_a_lifetime() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    let mut fresh = login();
    fresh.data["credentials"]["claudeAiOauth"]["scopes"] =
        json!(["user:profile", "user:inference"]);
    monitor.connect(&cli(), &fresh, &[]).await.unwrap();
    let mut result = reply("access-2", Some("refresh-2")).unwrap();
    result.scope = Some("user:profile user:inference".into());
    result.refresh_token_expires_in = Some(7200);
    monitor
        .token_with(&cli(), &Scripted::new([Ok(result)]), None, now())
        .await
        .unwrap();
    let saved: Session =
        serde_json::from_slice(&private_store::load_secret(&monitor.path(&cli())).unwrap())
            .unwrap();
    assert_eq!(saved.scopes, ["user:profile", "user:inference"]);
    assert_eq!(
        saved.refresh_expires_at,
        Some(now() + chrono::Duration::hours(2))
    );
    assert_eq!(
        Monitor::new(dir.0.clone())
            .token_with(
                &cli(),
                &Scripted::new([reply("access-3", Some("refresh-3"))]),
                None,
                now() + chrono::Duration::hours(2)
            )
            .await,
        Ok(("access-3".into(), None))
    );
    let restarted = Monitor::new(dir.0.clone());
    let saved: Session =
        serde_json::from_slice(&private_store::load_secret(&restarted.path(&cli())).unwrap())
            .unwrap();
    assert_eq!(saved.refresh_expires_at, None);
}

// These tests exercise the production reqwest encoder, response parser and state
// machine over a real socket. Only synthetic tokens are sent, to localhost.
#[tokio::test]
async fn imported_cli_expiry_hint_requests_one_refresh_instead_of_forcing_reconnect() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    let mut fresh = login();
    fresh.data["credentials"]["claudeAiOauth"]["expiresAt"] =
        json!((now() + chrono::Duration::days(40)).timestamp_millis());
    fresh.data["credentials"]["claudeAiOauth"]["refreshTokenExpiresAt"] =
        json!((now() + chrono::Duration::days(30)).timestamp_millis());
    monitor.connect(&cli(), &fresh, &[]).await.unwrap();
    let transport = Scripted::new([reply("access-after-deadline", Some("new-chain"))]);
    assert_eq!(
        monitor
            .token_with(&cli(), &transport, None, now() + chrono::Duration::days(31))
            .await
            .unwrap()
            .0,
        "access-after-deadline"
    );
    assert_eq!(transport.calls(), ["monitor-refresh-1"]);
    let saved: Session =
        serde_json::from_slice(&private_store::load_secret(&monitor.path(&cli())).unwrap())
            .unwrap();
    assert!(!saved.reconnect);
    assert_eq!(saved.refresh_expires_at, None);
}

fn hinted_login() -> Slot {
    let mut fresh = login();
    fresh.data["credentials"]["claudeAiOauth"]["expiresAt"] =
        json!((now() + chrono::Duration::days(9)).timestamp_millis());
    fresh.data["credentials"]["claudeAiOauth"]["refreshTokenExpiresAt"] =
        json!((now() - chrono::Duration::days(1)).timestamp_millis());
    fresh
}

#[tokio::test]
async fn hint_failures_keep_valid_access_and_backoff_but_never_return_rejected_or_expired_access() {
    for (failure, delay, code) in [
        (Failure::Transient, 300, "monitor_network"),
        (Failure::Proxy("proxy_unsupported"), 300, "proxy_unsupported"),
        (Failure::RateLimited(900), 900, "rate_limited"),
        (Failure::Ambiguous, 300, "monitor_network"),
    ] {
        let dir = TempDir::new();
        let monitor = Monitor::new(dir.0.clone());
        monitor.connect(&cli(), &hinted_login(), &[]).await.unwrap();
        let transport = Scripted::new([Err(failure), reply("renewed", Some("rotated"))]);
        assert_eq!(
            monitor
                .token_with(&cli(), &transport, None, now())
                .await
                .unwrap()
                .0,
            "monitor-access-1"
        );
        let backoff = now() + chrono::Duration::seconds(delay - 1);
        assert_eq!(
            monitor
                .token_with(&cli(), &transport, None, backoff)
                .await
                .unwrap()
                .0,
            "monitor-access-1"
        );
        assert_eq!(
            monitor
                .token_with(&cli(), &transport, Some("monitor-access-1"), backoff)
                .await,
            Err(code.into())
        );
        assert_eq!(
            monitor.token_with(&cli(), &transport, None, backoff).await,
            Err(code.into())
        );
        // The access-token grace does not disable renewal backoff or rate limits.
        assert_eq!(transport.calls().len(), 1);
        assert_eq!(
            monitor
                .token_with(
                    &cli(),
                    &transport,
                    None,
                    now() + chrono::Duration::seconds(delay)
                )
                .await
                .unwrap()
                .0,
            "renewed"
        );
        assert_eq!(transport.calls().len(), 2);
    }
}

#[tokio::test]
async fn usage_rejection_survives_restart_during_hint_backoff_and_clears_after_rotation() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    monitor.connect(&cli(), &hinted_login(), &[]).await.unwrap();
    let transport = Scripted::new([Err(Failure::Ambiguous), reply("renewed", Some("rotated"))]);
    assert!(monitor
        .token_with(&cli(), &transport, None, now())
        .await
        .is_ok());
    assert_eq!(
        monitor
            .token_with(&cli(), &transport, Some("monitor-access-1"), now())
            .await,
        Err("monitor_network".into())
    );
    drop(monitor);
    let restarted = Monitor::new(dir.0.clone());
    assert_eq!(
        restarted
            .token_with(
                &cli(),
                &transport,
                None,
                now() + chrono::Duration::seconds(299)
            )
            .await,
        Err("monitor_network".into())
    );
    assert_eq!(transport.calls().len(), 1);
    assert_eq!(
        restarted
            .token_with(
                &cli(),
                &transport,
                None,
                now() + chrono::Duration::minutes(5)
            )
            .await
            .unwrap()
            .0,
        "renewed"
    );
    assert_eq!(
        restarted
            .token_with(
                &cli(),
                &transport,
                None,
                now() + chrono::Duration::minutes(6)
            )
            .await
            .unwrap()
            .0,
        "renewed"
    );
    assert_eq!(transport.calls().len(), 2);
}

#[tokio::test]
async fn hint_ambiguity_keeps_access_across_restart_without_expanding_replay_budget() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    monitor.connect(&cli(), &hinted_login(), &[]).await.unwrap();
    let transport = Scripted::new([Err(Failure::Ambiguous), Err(Failure::Ambiguous)]);
    assert_eq!(
        monitor
            .token_with(&cli(), &transport, None, now())
            .await
            .unwrap()
            .0,
        "monitor-access-1"
    );
    drop(monitor);
    let monitor = Monitor::new(dir.0.clone());
    assert_eq!(
        monitor
            .token_with(
                &cli(),
                &transport,
                None,
                now() + chrono::Duration::seconds(299)
            )
            .await
            .unwrap()
            .0,
        "monitor-access-1"
    );
    assert_eq!(transport.calls().len(), 1);
    assert_eq!(
        monitor
            .token_with(
                &cli(),
                &transport,
                None,
                now() + chrono::Duration::minutes(5)
            )
            .await
            .unwrap()
            .0,
        "monitor-access-1"
    );
    drop(monitor);
    let monitor = Monitor::new(dir.0.clone());
    assert_eq!(
        monitor
            .token_with(&cli(), &transport, None, now() + chrono::Duration::days(1))
            .await
            .unwrap()
            .0,
        "monitor-access-1"
    );
    assert_eq!(
        monitor
            .token_with(
                &cli(),
                &transport,
                Some("monitor-access-1"),
                now() + chrono::Duration::days(1)
            )
            .await,
        Err("monitor_uncertain".into())
    );
    assert_eq!(
        monitor
            .token_with(&cli(), &transport, None, now() + chrono::Duration::days(9))
            .await,
        Err("monitor_uncertain".into())
    );
    assert_eq!(transport.calls().len(), 2);
}

#[tokio::test]
async fn hint_never_grants_access_after_rejection_or_an_accepted_unreadable_rotation() {
    for failure in [Failure::Revoked, Failure::RotatedUnreadable] {
        let dir = TempDir::new();
        let monitor = Monitor::new(dir.0.clone());
        monitor.connect(&cli(), &hinted_login(), &[]).await.unwrap();
        let transport = Scripted::new([Err(failure)]);
        assert_eq!(
            monitor.token_with(&cli(), &transport, None, now()).await,
            Err("monitor_reconnect".into())
        );
        assert_eq!(
            Monitor::new(dir.0.clone())
                .token_with(&cli(), &transport, None, now() + chrono::Duration::days(1))
                .await,
            Err("monitor_reconnect".into())
        );
        assert_eq!(transport.calls().len(), 1);
    }
}

#[derive(Default)]
struct RecordedRevocations(SyncMutex<Vec<String>>);
impl Revoke for RecordedRevocations {
    async fn revoke(&self, session: &Session) -> bool {
        self.0.lock().unwrap().push(session.refresh_token.clone());
        true
    }
}

#[tokio::test]
async fn rejected_handoff_is_revoked_only_when_no_cli_or_monitor_owns_its_token() {
    for mode in 0..6 {
        let dir = TempDir::new();
        let monitor = Monitor::new(dir.0.clone());
        let mut wrong = login();
        wrong.id = "different:org".into();
        let mut known = vec![];
        if mode == 1 {
            known.push(wrong.clone());
        }
        if mode == 2 {
            wrong.data = cli().data;
        }
        if mode == 3 {
            monitor.connect(&cli(), &login(), &[]).await.unwrap();
            // Force the ownership check to load the stored monitor from disk.
            monitor.sessions.lock().await.clear();
        }
        if mode == 4 {
            monitor.connect(&cli(), &login(), &[]).await.unwrap();
            private_store::save_secret(&monitor.path(&cli()), b"corrupt").unwrap();
        }
        if mode == 5 {
            wrong.id = cli().id;
            wrong.data = cli().data;
        }
        let revoked = RecordedRevocations::default();
        let result = monitor
            .connect_or_discard_with(&cli(), &wrong, &known, &revoked)
            .await;
        assert_eq!(
            result,
            Err(if mode == 5 {
                "monitor_shared_login"
            } else {
                "monitor_wrong_account"
            }
            .into())
        );
        let calls = revoked.0.lock().unwrap();
        if mode == 0 {
            assert_eq!(*calls, ["monitor-refresh-1"]);
        } else {
            assert!(calls.is_empty(), "mode {mode}");
        }
    }
}

#[cfg(windows)]
#[tokio::test]
async fn failed_replacement_revokes_only_new_handoff_and_preserves_old_monitor() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    monitor.connect(&cli(), &login(), &[]).await.unwrap();
    let path = monitor.path(&cli());
    // Permit reading the protected old session but deny replacement/deletion.
    let locked = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let fresh = slot("account:org", "new-access", "new-refresh", 0);
    let revoked = RecordedRevocations::default();
    assert_eq!(
        monitor
            .connect_or_discard_with(&cli(), &fresh, &[], &revoked)
            .await,
        Err("monitor_storage".into())
    );
    assert_eq!(*revoked.0.lock().unwrap(), ["new-refresh"]);
    let saved: Session =
        serde_json::from_slice(&private_store::load_secret(&path).unwrap()).unwrap();
    assert_eq!(saved.refresh_token, "monitor-refresh-1");
    assert_eq!(
        monitor.sessions.lock().await[&key(&cli())]
            .session
            .refresh_token,
        "monitor-refresh-1"
    );
    drop(locked);
    monitor
        .connect_or_discard_with(&cli(), &fresh, &[], &revoked)
        .await
        .unwrap();
    assert_eq!(
        *revoked.0.lock().unwrap(),
        ["new-refresh", "monitor-refresh-1"]
    );
}

#[tokio::test]
async fn cleanup_protects_vault_and_persisted_monitor_tokens_and_fails_closed_on_corruption() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    monitor.connect(&cli(), &login(), &[]).await.unwrap();
    drop(monitor);
    let monitor = Monitor::new(dir.0.clone());
    let protected = monitor.protected_tokens(&[cli()]).await.unwrap();
    assert!(protected.contains(&(Provider::Claude, "cli-refresh".into())));
    assert!(protected.contains(&(Provider::Claude, "monitor-refresh-1".into())));
    private_store::save_secret(&monitor.path(&cli()), b"corrupt-session").unwrap();
    assert!(monitor.protected_tokens(&[cli()]).await.is_none());
}

mod http {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    struct Response {
        status: u16,
        body: &'static str,
        delay: Duration,
        // Send the headers, then withhold the body until the client gives up and hangs up.
        hold_body: bool,
        header: &'static str,
    }
    fn response(status: u16, body: &'static str) -> Response {
        Response {
            status,
            body,
            delay: Duration::ZERO,
            hold_body: false,
            header: "",
        }
    }
    struct Server {
        url: String,
        requests: std::sync::mpsc::Receiver<String>,
        thread: Option<std::thread::JoinHandle<()>>,
    }
    impl Server {
        fn new(responses: Vec<Response>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/token", listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let (send, requests) = std::sync::mpsc::channel();
            let thread = std::thread::spawn(move || {
                for reply in responses {
                    let start = std::time::Instant::now();
                    let mut stream = loop {
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(e)
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    && start.elapsed() < Duration::from_secs(3) =>
                            {
                                std::thread::sleep(Duration::from_millis(2))
                            }
                            _ => return,
                        }
                    };
                    // Winsock accepts inherit the listener's nonblocking mode.
                    // Read the entire request before responding on every platform.
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut request = vec![];
                    loop {
                        let mut buf = [0; 4096];
                        let Ok(n) = stream.read(&mut buf) else { return };
                        if n == 0 {
                            return;
                        }
                        request.extend_from_slice(&buf[..n]);
                        if let Some(end) = request.windows(4).position(|b| b == b"\r\n\r\n") {
                            let headers = String::from_utf8_lossy(&request[..end]).to_lowercase();
                            let len = headers
                                .lines()
                                .find_map(|l| {
                                    l.strip_prefix("content-length: ")
                                        .and_then(|s| s.parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if request.len() >= end + 4 + len {
                                break;
                            }
                        }
                    }
                    let _ = send.send(String::from_utf8(request).unwrap());
                    std::thread::sleep(reply.delay);
                    let data = format!("HTTP/1.1 {} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n", reply.status, reply.body.len(), reply.header);
                    let _ = stream.write_all(data.as_bytes());
                    if reply.hold_body {
                        // Nothing races the client's timeout here: the body never comes, so the
                        // timeout can only fire while reading it, however long the headers took.
                        let _ = stream.read(&mut [0; 1]);
                        continue;
                    }
                    let _ = stream.write_all(reply.body.as_bytes());
                }
            });
            Self {
                url,
                requests,
                thread: Some(thread),
            }
        }
        /// The next request the server read. It is sent before the reply, so it is there at once
        /// for a client that got one; a starved run may only be slow to get it here, so the wait
        /// is long, and a server that gave up ends it at once.
        fn request(&self) -> String {
            self.requests.recv_timeout(crate::diagnostics::PATIENT).unwrap_or_else(|e| panic!("the server never got the request: {e}"))
        }
    }
    impl Drop for Server {
        fn drop(&mut self) {
            if let Some(thread) = self.thread.take() {
                thread.join().unwrap();
            }
        }
    }
    struct Local<'a>(&'a reqwest::Client, &'a str);
    impl Refresh for Local<'_> {
        async fn refresh(&self, session: &Session) -> Result<Reply, Failure> {
            Api(self.0, None).refresh_at(session, self.1, "test-client").await
        }
    }
    impl Revoke for Local<'_> {
        async fn revoke(&self, session: &Session) -> bool {
            Api(self.0, None).revoke_at(session, self.1, "test-client").await
        }
    }
    fn client(timeout_ms: u64) -> reqwest::Client {
        crate::net::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_millis(timeout_ms))
            .build()
            .unwrap()
    }
    fn session(provider: Provider) -> Session {
        Session {
            version: 1,
            provider,
            id: "test".into(),
            access_token: "test-access".into(),
            refresh_token: "test-refresh".into(),
            account_id: None,
            expires_at: None,
            scopes: vec!["user:profile".into(), "user:inference".into()],
            refresh_expires_at: None,
            ends_at: None,
            uncertain_attempts: 0,
            uncertain_retry_at: None,
            reconnect: false,
            access_rejected: false,
        }
    }
    #[tokio::test]
    async fn http_diagnostics_keep_status_and_timeout_but_never_requests_or_bodies() {
        let dir = TempDir::new();
        let recorder = crate::diagnostics::Recorder::new(dir.0.join("journal")); recorder.start();
        // Only the last request may time out. The first two get a generous timeout, so a machine
        // loaded by parallel tests cannot turn them into timeouts as well (they used to share 20ms).
        let mut slow = response(200, "PRIVATE-provider-body"); slow.delay = Duration::from_millis(1500);
        let server = Server::new(vec![response(503, "PRIVATE-provider-body"), response(200, "PRIVATE-revoke-body"), slow]);
        let (http, fast) = (client(10_000), client(100));
        let api = Api(&http, Some(&recorder));
        let mut s = session(Provider::Claude); s.id = "PRIVATE-account-id".into(); s.refresh_token = "PRIVATE-refresh-token".into();
        assert!(matches!(api.refresh_at(&s, &server.url, "PRIVATE-client-id").await, Err(Failure::Transient)));
        assert!(api.revoke_at(&s, &server.url, "PRIVATE-client-id").await);
        assert!(matches!(Api(&fast, Some(&recorder)).refresh_at(&s, &server.url, "PRIVATE-client-id").await, Err(Failure::Ambiguous)));
        let report = String::from_utf8(recorder.report(&crate::model::Snapshot::default(), &crate::settings::Settings::default()).unwrap()).unwrap();
        assert!(!report.contains("PRIVATE")); assert!(!report.contains(&server.url));
        let data: Value = serde_json::from_str(&report).unwrap();
        let events: Vec<_> = data["events"].as_array().unwrap().iter().filter(|r| r["event"]["type"] == "http").collect();
        assert_eq!(events.len(), 3); assert_eq!(events[0]["event"]["status"], 503);
        assert_eq!(events[1]["event"]["status"], 200); assert_eq!(events[2]["event"]["network"], "timeout");
    }
    /// The token request through routes that refuse it: nothing leaves this computer, the failure
    /// is the proxy's with its code (never an uncertain send), and the monitor waits as after any
    /// connection failure, saying why meanwhile.
    #[tokio::test]
    async fn a_refresh_the_networks_proxy_stops_says_why_and_waits_as_any_connection_failure() {
        use crate::proxy::Refusal;
        struct Counted<'a>(Local<'a>, std::sync::atomic::AtomicUsize);
        impl Refresh for Counted<'_> {
            async fn refresh(&self, session: &Session) -> Result<Reply, Failure> {
                self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.0.refresh(session).await
            }
        }
        // Not on this computer, so it is routed; a refusal stops it before any name lookup.
        let url = "https://token.example.test/token";
        for (refusal, env, code) in [
            (Some(Refusal::Script), &[][..], "proxy_script"),
            (Some(Refusal::Unsupported), &[][..], "proxy_unsupported"),
            (None, &[("HTTPS_PROXY", "socks5://socks.example.test:1080")][..], "proxy_environment"),
        ] {
            let client = crate::net::with_router(crate::net::builder().no_proxy(), crate::test_support::router(refusal, env))
                .timeout(Duration::from_secs(30)).build().unwrap();
            assert_eq!(Api(&client, None).refresh_at(&session(Provider::Claude), url, "test-client").await.err(), Some(Failure::Proxy(code)), "{code}");
            let dir = TempDir::new();
            let monitor = Monitor::new(dir.0.clone());
            monitor.connect(&cli(), &login(), &[]).await.unwrap();
            let transport = Counted(Local(&client, url), Default::default());
            let calls = || transport.1.load(std::sync::atomic::Ordering::SeqCst);
            assert_eq!(monitor.token_with(&cli(), &transport, None, now()).await, Err(code.into()));
            assert_eq!(monitor.token_with(&cli(), &transport, None, now() + chrono::Duration::seconds(299)).await, Err(code.into()), "the reason stays while it waits");
            assert_eq!(calls(), 1, "as long as after any connection failure");
            assert_eq!(monitor.token_with(&cli(), &transport, None, now() + chrono::Duration::seconds(300)).await, Err(code.into()));
            assert_eq!(calls(), 2);
            // Its refresh token was never sent, so nothing is uncertain.
            let saved: Session = serde_json::from_slice(&private_store::load_secret(&monitor.path(&cli())).unwrap()).unwrap();
            assert_eq!((saved.uncertain_attempts, saved.reconnect, saved.refresh_token.as_str()), (0, false, "monitor-refresh-1"));
        }
    }
    /// A proxy (on this computer, named by the environment) that answers the tunnel with `reply`
    /// and hangs up, for every connection; its port.
    fn tunnel_answering(reply: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut asked = vec![];
                let mut buf = [0; 1024];
                while !asked.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) { Ok(n) if n > 0 => asked.extend_from_slice(&buf[..n]), _ => break }
                }
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        port
    }

    /// A proxy that wants a sign-in SlopBar cannot give, or refuses the tunnel: its code, retried as
    /// a connection failure (the journal says transient); a proxy that is not there at all is a
    /// plain connection failure, as before.
    #[tokio::test]
    async fn a_proxy_that_answers_the_tunnel_with_no_is_named() {
        let url = "https://token.example.test/token";
        let through = |port: u16| crate::net::with_router(crate::net::builder().no_proxy(),
            crate::test_support::router(None, &[("HTTPS_PROXY", &format!("http://127.0.0.1:{port}"))])).timeout(Duration::from_secs(30)).build().unwrap();
        for (reply, code) in [
            ("HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Negotiate\r\nContent-Length: 0\r\n\r\n", "proxy_auth"),
            ("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n", "proxy_refused"),
        ] {
            let client = through(tunnel_answering(reply));
            assert_eq!(Api(&client, None).refresh_at(&session(Provider::Codex), url, "test-client").await.err(), Some(Failure::Proxy(code)), "{reply}");
            let dir = TempDir::new();
            let recorder = std::sync::Arc::new(crate::diagnostics::Recorder::new(dir.0.join("journal")));
            recorder.start();
            let monitor = Monitor::new(dir.0.join("sessions")).with_diagnostics(recorder.clone());
            monitor.connect(&cli(), &login(), &[]).await.unwrap();
            assert_eq!(monitor.token_with(&cli(), &Local(&client, url), None, now()).await, Err(code.into()));
            recorder.drain();
            let report: Value = serde_json::from_slice(&recorder.report(&crate::model::Snapshot::default(), &crate::settings::Settings::default()).unwrap()).unwrap();
            let outcomes: Vec<&str> = report["events"].as_array().unwrap().iter()
                .filter(|r| r["event"]["type"] == "refresh").filter_map(|r| r["event"]["outcome"].as_str()).collect();
            assert_eq!(outcomes, ["started", "transient"], "{code}");
        }
        let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert_eq!(Api(&through(closed), None).refresh_at(&session(Provider::Codex), url, "test-client").await.err(), Some(Failure::Transient),
            "no proxy listening: a connection failure, with no proxy's reason");
    }
    #[tokio::test]
    async fn real_hint_failures_allow_usage_without_repeating_refresh_during_backoff() {
        for (status, delay, retry_after) in [
            (503, 0, ""),
            (429, 0, "Retry-After: 900\r\n"),
            (200, 150, ""),
        ] {
            let mut failed = response(status, "{}");
            failed.delay = Duration::from_millis(delay);
            failed.header = retry_after;
            let server = Server::new(vec![failed]);
            let dir = TempDir::new();
            let monitor = Monitor::new(dir.0.clone());
            monitor.connect(&cli(), &hinted_login(), &[]).await.unwrap();
            let client = client(if delay == 0 { 1000 } else { 40 });
            let local = Local(&client, &server.url);
            assert_eq!(
                monitor
                    .token_with(&cli(), &local, None, now())
                    .await
                    .unwrap()
                    .0,
                "monitor-access-1"
            );
            assert_eq!(
                monitor
                    .token_with(&cli(), &local, None, now() + chrono::Duration::seconds(299))
                    .await
                    .unwrap()
                    .0,
                "monitor-access-1"
            );
            assert!(server.request().contains("monitor-refresh-1"));
            assert!(server.requests.try_recv().is_err());
            let code = if status == 429 {
                "rate_limited"
            } else {
                "monitor_network"
            };
            assert_eq!(
                monitor
                    .token_with(
                        &cli(),
                        &local,
                        Some("monitor-access-1"),
                        now() + chrono::Duration::seconds(299)
                    )
                    .await,
                Err(code.into())
            );
        }
    }
    #[tokio::test]
    async fn refresh_requests_use_json_and_claude_sends_saved_scopes() {
        for provider in [Provider::Claude, Provider::Codex] {
            let server = Server::new(vec![response(
                200,
                r#"{"access_token":"renewed","refresh_token":"rotated","expires_in":3600}"#,
            )]);
            let reply = Local(&client(1000), &server.url)
                .refresh(&session(provider))
                .await
                .unwrap();
            assert_eq!(reply.access_token, "renewed");
            let request = server.request();
            assert!(request
                .to_lowercase()
                .contains("content-type: application/json"));
            let body: Value =
                serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
            assert_eq!(body["grant_type"], "refresh_token");
            assert_eq!(body["client_id"], "test-client");
            assert_eq!(body["refresh_token"], "test-refresh");
            if provider == Provider::Claude {
                assert_eq!(body["scope"], "user:profile user:inference");
            } else {
                assert!(body.get("scope").is_none());
            }
        }
    }
    #[tokio::test]
    async fn real_http_error_shapes_reject_dead_tokens_and_keep_other_failures_transient() {
        for (status, body, expected) in [
            (400, r#"{"error":"invalid_grant"}"#, Failure::Revoked),
            (
                400,
                r#"{"error":{"type":"invalid_grant"}}"#,
                Failure::Revoked,
            ),
            (
                400,
                r#"{"error":{"code":"refresh_token_reused"}}"#,
                Failure::Revoked,
            ),
            (400, r#"{"code":"refresh_token_expired"}"#, Failure::Revoked),
            (
                403,
                r#"{"error":{"code":"REFRESH_TOKEN_INVALIDATED"}}"#,
                Failure::Revoked,
            ),
            (401, "not-json", Failure::Revoked),
            (400, r#"{"error":"invalid_client"}"#, Failure::Transient),
            (400, "not-json", Failure::Transient),
            (503, r#"{"error":"unavailable"}"#, Failure::Transient),
            (200, "not-json", Failure::RotatedUnreadable),
        ] {
            let server = Server::new(vec![response(status, body)]);
            assert_eq!(
                Local(&client(1000), &server.url)
                    .refresh(&session(Provider::Claude))
                    .await
                    .err(),
                Some(expected),
                "{status} {body}"
            );
        }
        let mut limited = response(429, "{}");
        limited.header = "Retry-After: 900\r\n";
        let server = Server::new(vec![limited]);
        assert_eq!(
            Local(&client(1000), &server.url)
                .refresh(&session(Provider::Codex))
                .await
                .err(),
            Some(Failure::RateLimited(900))
        );
    }
    #[tokio::test]
    async fn accepted_but_unreadable_refresh_never_replays_even_after_restart() {
        // The last case times out reading the body of an accepted refresh. Its server holds the
        // body until the client hangs up, so the timeout cannot fire before the headers arrive.
        // (A 40 ms timeout racing a 150 ms body delay failed when a loaded machine took longer
        // than 40 ms to deliver the headers: that is a network failure, not an accepted refresh.)
        for (body, hold_body) in [
            ("not-json", false),
            (r#"{"refresh_token":"new","expires_in":"invalid-type"}"#, false),
            (r#"{"refresh_token":"lost"}"#, true),
        ] {
            let mut accepted = response(200, body);
            accepted.hold_body = hold_body;
            let server = Server::new(vec![accepted]);
            let dir = TempDir::new();
            let monitor = Monitor::new(dir.0.clone());
            monitor.connect(&cli(), &login(), &[]).await.unwrap();
            assert_eq!(
                monitor
                    .token_with(
                        &cli(),
                        &Local(&client(1000), &server.url),
                        None,
                        now()
                    )
                    .await,
                Err("monitor_reconnect".into())
            );
            assert!(server.request().contains("monitor-refresh-1"));
            drop(monitor);
            let replay = Scripted::new([]);
            assert_eq!(
                Monitor::new(dir.0.clone())
                    .token_with(&cli(), &replay, None, now() + chrono::Duration::days(1))
                    .await,
                Err("monitor_reconnect".into())
            );
            assert!(replay.calls().is_empty());
        }
    }
    #[tokio::test]
    async fn real_timeout_recovers_once_without_marking_account_revoked() {
        let mut late = response(200, r#"{"access_token":"lost-response"}"#);
        late.delay = Duration::from_millis(150);
        let server = Server::new(vec![
            late,
            response(
                200,
                r#"{"access_token":"recovered","refresh_token":"rotated","expires_in":3600}"#,
            ),
        ]);
        let dir = TempDir::new();
        let monitor = Monitor::new(dir.0.clone());
        monitor.connect(&cli(), &login(), &[]).await.unwrap();
        assert_eq!(
            monitor
                .token_with(&cli(), &Local(&client(40), &server.url), None, now())
                .await,
            Err("monitor_network".into())
        );
        drop(monitor);
        let monitor = Monitor::new(dir.0.clone());
        let recovered = monitor
            .token_with(
                &cli(),
                &Local(&client(1000), &server.url),
                None,
                now() + chrono::Duration::minutes(5),
            )
            .await
            .unwrap();
        assert_eq!(recovered.0, "recovered");
        for _ in 0..2 {
            assert!(server.request().contains("monitor-refresh-1"));
        }
        let saved: Session =
            serde_json::from_slice(&private_store::load_secret(&monitor.path(&cli())).unwrap())
                .unwrap();
        assert!(!saved.reconnect);
        assert_eq!(saved.uncertain_attempts, 0);
        assert_eq!(saved.refresh_token, "rotated");
    }
    #[tokio::test]
    async fn explicit_reuse_rejection_after_timeout_requires_reconnect_without_more_replays() {
        let mut late = response(200, "{}");
        late.delay = Duration::from_millis(150);
        let server = Server::new(vec![
            late,
            response(400, r#"{"error":{"code":"refresh_token_reused"}}"#),
        ]);
        let dir = TempDir::new();
        let monitor = Monitor::new(dir.0.clone());
        monitor.connect(&cli(), &login(), &[]).await.unwrap();
        assert_eq!(
            monitor
                .token_with(&cli(), &Local(&client(40), &server.url), None, now())
                .await,
            Err("monitor_network".into())
        );
        assert_eq!(
            monitor
                .token_with(
                    &cli(),
                    &Local(&client(1000), &server.url),
                    None,
                    now() + chrono::Duration::minutes(5)
                )
                .await,
            Err("monitor_reconnect".into())
        );
        assert_eq!(
            Monitor::new(dir.0.clone())
                .token_with(
                    &cli(),
                    &Scripted::new([]),
                    None,
                    now() + chrono::Duration::days(1)
                )
                .await,
            Err("monitor_reconnect".into())
        );
    }
    #[tokio::test]
    async fn disconnect_revokes_only_monitoring_chain_and_deletes_locally_when_offline() {
        for status in [200, 503] {
            let server = Server::new(vec![response(status, "{}")]);
            let dir = TempDir::new();
            let monitor = Monitor::new(dir.0.clone());
            monitor.connect(&cli(), &login(), &[]).await.unwrap();
            let revoked = monitor
                .disconnect_with(&cli(), &Local(&client(1000), &server.url))
                .await
                .unwrap();
            assert_eq!(revoked, status == 200);
            let request = server.request();
            let body: Value =
                serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
            assert_eq!(
                body,
                json!({"token":"monitor-refresh-1", "token_type_hint":"refresh_token", "client_id":"test-client"})
            );
            assert!(!monitor.connected(&cli()));
            assert_eq!(
                monitor
                    .token_with(&cli(), &Scripted::new([]), None, now())
                    .await,
                Err("monitor_setup".into())
            );
        }
    }
}

#[test]
fn renewal_tells_an_ended_sign_in_from_a_refused_or_ending_one() {
    use crate::health::MonitorState;
    let hours = |h: i64| now() + chrono::Duration::hours(h);
    let state = |reconnect: bool, ends: Option<i64>| MonitorState { reconnect, uncertain: false, ends_at: ends.map(hours) };
    // Refused once the end the provider gave had passed, or up to EARLY_DAYS before it: its fixed
    // limit, not a fault.
    assert_eq!(renewal(Some(&state(true, Some(-2))), None, now()), Renewal::Ended(hours(-2)));
    assert_eq!(renewal(Some(&state(true, Some(24 * EARLY_DAYS))), None, now()), Renewal::Ended(hours(24 * EARLY_DAYS)));
    // Refused well before that end, or with none given (Codex gives none): a refusal.
    assert_eq!(renewal(Some(&state(true, Some(24 * EARLY_DAYS + 1))), None, now()), Renewal::Refused);
    assert_eq!(renewal(Some(&state(true, None)), None, now()), Renewal::Refused);
    // The errors only a new sign-in clears count the same, with or without a saved state.
    for e in SIGN_IN_ERRORS {
        assert_eq!(renewal(None, Some(e), now()), Renewal::Refused, "{e}");
    }
    // Two uncertain renewals stopped replay: as good as refused.
    let uncertain = MonitorState { uncertain: true, ..state(false, Some(-1)) };
    assert_eq!(renewal(Some(&uncertain), None, now()), Renewal::Ended(hours(-1)));
    // A saved state wins over the last refresh's error, which outlives a sign-in until the next
    // refresh: a just-reconnected account is fine, not refused.
    assert_eq!(renewal(Some(&state(false, Some(24 * 30))), Some("monitor_reconnect"), now()), Renewal::Fine);
    // Ending within RENEW_DAYS is due; later, or with no end, is fine.
    assert_eq!(renewal(Some(&state(false, Some(24 * RENEW_DAYS))), None, now()), Renewal::Ending(hours(24 * RENEW_DAYS)));
    assert_eq!(renewal(Some(&state(false, Some(24 * RENEW_DAYS + 1))), None, now()), Renewal::Fine);
    assert_eq!(renewal(Some(&state(false, None)), None, now()), Renewal::Fine);
    // A passed end the provider has not refused yet is left to the next renewal, which it decides.
    assert_eq!(renewal(Some(&state(false, Some(-1))), None, now()), Renewal::Fine);
    assert_eq!(renewal(None, Some("monitor_network"), now()), Renewal::Fine, "a network failure is retried, not signed in again");
    assert!(Renewal::Ending(now()).due() && Renewal::Ended(now()).due() && Renewal::Refused.due() && !Renewal::Fine.due());
    assert_eq!(Renewal::Fine.kind(), None);
    assert_eq!(Renewal::Ended(now()).kind(), Some(crate::model::RenewalKind::Ended));
}

async fn ends_at(monitor: &Monitor) -> Option<DateTime<Utc>> {
    monitor.health(&[(Provider::Claude, cli().id)]).await.into_values().next().and_then(|s| s.ends_at)
}

#[tokio::test]
async fn a_sign_in_s_end_only_moves_earlier_and_survives_renewals_that_give_none() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    let days = |d: i64| now() + chrono::Duration::days(d);
    let mut fresh = login();
    fresh.data["credentials"]["claudeAiOauth"]["refreshTokenExpiresAt"] = json!(days(30).timestamp_millis());
    monitor.connect(&cli(), &fresh, &[]).await.unwrap();
    assert_eq!(ends_at(&monitor).await, Some(days(30)), "the end the sign-in was given");
    let renew = |access: &str, refresh: &str, left_days: Option<i64>| {
        let mut r = reply(access, Some(refresh)).unwrap();
        r.refresh_token_expires_in = left_days.map(|d| (d * 86400) as u64);
        Scripted::new([Ok(r)])
    };
    // Each renewal's access token lasts an hour, so each of these renews once.
    monitor.token_with(&cli(), &renew("access-2", "refresh-2", Some(20)), None, now()).await.unwrap();
    assert_eq!(ends_at(&monitor).await, Some(days(20)), "an earlier end moves it");
    let later = now() + chrono::Duration::hours(2);
    monitor.token_with(&cli(), &renew("access-3", "refresh-3", Some(40)), None, later).await.unwrap();
    assert_eq!(ends_at(&monitor).await, Some(days(20)), "a later one does not");
    let later = now() + chrono::Duration::hours(4);
    monitor.token_with(&cli(), &renew("access-4", "refresh-4", None), None, later).await.unwrap();
    assert_eq!(ends_at(&monitor).await, Some(days(20)), "a renewal that gives none keeps it");
    assert_eq!(ends_at(&Monitor::new(dir.0.clone())).await, Some(days(20)), "and so does a restart");
}

#[test]
fn an_end_the_provider_renewed_past_gives_way_and_only_claude_s_end_is_kept() {
    let at = |d: i64| Some(now() + chrono::Duration::days(d));
    assert_eq!(next_end(Provider::Claude, at(20), at(40), now()), at(20), "a later end does not move it");
    assert_eq!(next_end(Provider::Claude, at(20), at(10), now()), at(10), "an earlier one does");
    assert_eq!(next_end(Provider::Claude, at(20), None, now()), at(20), "a reply without one keeps it");
    assert_eq!(next_end(Provider::Claude, None, at(30), now()), at(30));
    // Renewed on or after the end it had: that end was not the provider's.
    assert_eq!(next_end(Provider::Claude, at(-1), at(29), now()), at(29));
    assert_eq!(next_end(Provider::Claude, at(-1), None, now()), None);
    // Codex: whatever its latest reply said, if it ever says.
    assert_eq!(next_end(Provider::Codex, at(20), at(40), now()), at(40));
    assert_eq!(next_end(Provider::Codex, at(20), None, now()), None);
}

#[tokio::test]
async fn antigravity_discovered_account_connects_independent_gemini_monitoring_by_verified_email() {
    let dir = TempDir::new();
    let monitor = Monitor::new(dir.0.clone());
    let expected = Slot {
        id: "antigravity:fleet@example.invalid".into(),
        provider: Provider::Gemini,
        email: Some("fleet@example.invalid".into()),
        plan: None,
        org: None,
        data: json!({ "source": "antigravity" }),
    };
    let wrong_email = Slot {
        id: "google-sub-999".into(),
        provider: Provider::Gemini,
        email: Some("other@example.invalid".into()),
        plan: None,
        org: None,
        data: json!({ "oauth_creds": { "access_token": "gm-wrong-access", "refresh_token": "gm-wrong-refresh", "expiry_date": 0 } }),
    };
    assert_eq!(
        monitor.connect(&expected, &wrong_email, &[]).await.unwrap_err(),
        "monitor_wrong_account",
        "a Google sign-in for a different email must never attach to an Antigravity slot"
    );
    let verified = Slot {
        id: "google-sub-123".into(),
        provider: Provider::Gemini,
        email: Some("Fleet@Example.invalid".into()),
        plan: None,
        org: None,
        data: json!({ "oauth_creds": { "access_token": "gm-mon-access-1", "refresh_token": "gm-mon-refresh-1", "expiry_date": 0 } }),
    };
    monitor.connect(&expected, &verified, &[]).await.unwrap();
    let transport = Scripted::new([reply("gm-mon-access-2", Some("gm-mon-refresh-2"))]);
    assert_eq!(
        monitor.token_with(&expected, &transport, None, now()).await.unwrap().0,
        "gm-mon-access-2",
        "independent Gemini monitoring session is saved under the Antigravity slot id and renews cleanly"
    );
}
