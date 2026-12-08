//! Loopback OAuth2 + PKCE sign-in for Google Gemini (CLI and independent monitoring).
//!
//! Works both locally (opening in the email's fresh browser profile, private window, or default
//! browser) and headlessly on remote fleet computers via SSH tunneling (`relay`):
//!
//! 1. Binds a loopback HTTP listener on `127.0.0.1:<port>` (choosing a port >= 1024 that browsers
//!    never refuse, see `signin::browser_refuses`).
//! 2. Builds Google's official OAuth2 authorization URL (`accounts.google.com/o/oauth2/v2/auth`)
//!    with PKCE `S256`, random `state`, `access_type=offline`, `prompt=consent`, and optional
//!    `login_hint`, and hands it to `open` (`signin::open` / `relay::SLOT`).
//! 3. Answers non-callback paths (such as `/slopbar-relay-check`) with `404 Not Found` so
//!    `relay::Tunnel::open` verifies the SSH forward without consuming the callback.
//! 4. On `/oauth2callback?code=...&state=...`, verifies `state`, exchanges the authorization code
//!    directly at `https://oauth2.googleapis.com/token` on this computer (tokens never leave this
//!    machine), writes `<dir>/.gemini/oauth_creds.json` (and `google_accounts.json`), and signals
//!    completion.

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const SCOPES: &str = "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile openid";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// A running Gemini OAuth2 sign-in. Dropping it cancels the loopback listener immediately.
pub struct Started {
    pub done: mpsc::Receiver<bool>,
    port: u16,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Started {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, self.port).into(), Duration::from_millis(100));
    }
}

/// Binds a loopback listener on an ephemeral port browsers allow (>= 1024 and not in
/// `signin::browser_refuses`).
fn bind_loopback() -> std::io::Result<(TcpListener, u16)> {
    let mut held = Vec::new();
    for _ in 0..32 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        if port >= 1024 && !crate::signin::browser_refuses(port) {
            return Ok((listener, port));
        }
        held.push(listener);
    }
    Err(std::io::Error::other("no usable loopback port"))
}

fn random_base64url() -> String {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

/// Builds the Google OAuth2 authorization URL for `client_id` and `redirect_uri`.
pub(crate) fn auth_url(
    client_id: &str,
    redirect_uri: &str,
    challenge: &str,
    state: &str,
    email: Option<&str>,
) -> Result<String, String> {
    let mut params: Vec<(&str, &str)> = vec![
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("response_type", "code"),
        ("scope", SCOPES),
        ("access_type", "offline"),
        ("prompt", "consent"),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
        ("state", state),
    ];
    if let Some(hint) = crate::signin::prefill_email(email) {
        params.push(("login_hint", hint));
    }
    url::Url::parse_with_params(AUTH_URL, &params)
        .map(|u| u.to_string())
        .map_err(|_| "monitor_login_failed".to_string())
}

/// Starts a loopback OAuth2 + PKCE sign-in writing credentials into `<dir>/.gemini/`.
pub fn start(
    dir: &Path,
    email: Option<&str>,
    open: impl FnOnce(&str) -> Result<(), String>,
) -> Result<Started, String> {
    let (client_id, client_secret) = crate::cli::gemini_oauth_client();
    // Never run a multi-minute npm install synchronously inside a sign-in start (which would
    // breach RelayStart's 40s/60s timeout); startup background preflight installs @google/gemini-cli.
    if client_secret.is_none() && client_id == crate::cli::DEFAULT_GEMINI_CLIENT_ID {
        return Err("CLI not found".into());
    }
    start_with(dir, email, client_id, client_secret, TOKEN_URL.to_string(), open)
}

pub(crate) fn start_with(
    dir: &Path,
    email: Option<&str>,
    client_id: String,
    client_secret: Option<String>,
    token_url: String,
    open: impl FnOnce(&str) -> Result<(), String>,
) -> Result<Started, String> {
    let (listener, port) = bind_loopback().map_err(|_| "monitor_login_failed".to_string())?;
    listener
        .set_nonblocking(true)
        .map_err(|_| "monitor_login_failed".to_string())?;
    let redirect_uri = format!("http://127.0.0.1:{port}/oauth2callback");
    let verifier = random_base64url();
    let challenge = pkce_challenge(&verifier);
    let state = uuid::Uuid::new_v4().simple().to_string();
    let url = auth_url(&client_id, &redirect_uri, &challenge, &state, email)?;
    open(&url)?;

    let (done_tx, done) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_flag = cancelled.clone();
    let dir = dir.to_path_buf();
    std::thread::spawn(move || {
        let ok = serve_and_exchange(
            listener,
            &dir,
            &token_url,
            &client_id,
            client_secret.as_deref(),
            &redirect_uri,
            &verifier,
            &state,
            &cancel_flag,
        );
        let _ = done_tx.send(ok);
    });
    Ok(Started { done, port, cancelled })
}

#[allow(clippy::too_many_arguments)]
fn serve_and_exchange(
    listener: TcpListener,
    dir: &Path,
    token_url: &str,
    client_id: &str,
    client_secret: Option<&str>,
    redirect_uri: &str,
    verifier: &str,
    expected_state: &str,
    cancelled: &AtomicBool,
) -> bool {
    let deadline = Instant::now() + LOGIN_TIMEOUT;
    loop {
        if cancelled.load(Ordering::SeqCst) || Instant::now() >= deadline {
            return false;
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                if cancelled.load(Ordering::SeqCst) {
                    return false;
                }
                // Winsock2 inherits FIONBIO (non-blocking) from the listener onto accepted sockets.
                // Restore blocking mode before reading so SSH-tunneled requests that arrive a few
                // milliseconds after TCP accept never fail with WSAEWOULDBLOCK.
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                let Some(target) = read_request_target(&stream) else {
                    write_http(&mut stream, "400 Bad Request", "text/plain; charset=utf-8", "Bad request");
                    continue;
                };
                let parsed = match url::Url::parse(&format!("http://127.0.0.1{target}")) {
                    Ok(u) => u,
                    Err(_) => {
                        write_http(&mut stream, "400 Bad Request", "text/plain; charset=utf-8", "Bad request");
                        continue;
                    }
                };
                if parsed.path() != "/oauth2callback" {
                    write_http(&mut stream, "404 Not Found", "text/plain; charset=utf-8", "Not found");
                    continue;
                }
                let mut code = None;
                let mut state = None;
                let mut error = None;
                for (k, v) in parsed.query_pairs() {
                    match k.as_ref() {
                        "code" => code = Some(v.into_owned()),
                        "state" => state = Some(v.into_owned()),
                        "error" => error = Some(v.into_owned()),
                        _ => {}
                    }
                }
                if error.is_some() {
                    write_http(&mut stream, "200 OK", "text/html; charset=utf-8", ERROR_HTML);
                    return false;
                }
                if state.as_deref() != Some(expected_state) {
                    write_http(&mut stream, "400 Bad Request", "text/html; charset=utf-8", ERROR_HTML);
                    continue;
                }
                let Some(code) = code.filter(|c| !c.is_empty()) else {
                    write_http(&mut stream, "400 Bad Request", "text/html; charset=utf-8", ERROR_HTML);
                    return false;
                };
                match exchange_and_save(dir, token_url, client_id, client_secret, redirect_uri, verifier, &code) {
                    Ok(()) => {
                        write_http(&mut stream, "200 OK", "text/html; charset=utf-8", SUCCESS_HTML);
                        return true;
                    }
                    Err(()) => {
                        write_http(&mut stream, "500 Internal Server Error", "text/html; charset=utf-8", ERROR_HTML);
                        return false;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return false,
        }
    }
}

fn read_request_target(stream: &TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line).ok()?;
    if n == 0 || line.len() > 8192 {
        return None;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    (method == "GET" && target.starts_with('/')).then(|| target.to_string())
}

fn write_http(stream: &mut TcpStream, status: &str, content_type: &str, body: &str) {
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes());
    let _ = stream.flush();
}

const SUCCESS_HTML: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>SlopBar</title><style>body{font-family:'Segoe UI',system-ui,sans-serif;max-width:32em;margin:14vh auto;padding:0 24px;color-scheme:light dark}</style></head><body><h2>Gemini sign-in complete</h2><p>You can close this tab and return to SlopBar.</p></body></html>";
const ERROR_HTML: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>SlopBar</title><style>body{font-family:'Segoe UI',system-ui,sans-serif;max-width:32em;margin:14vh auto;padding:0 24px;color-scheme:light dark}</style></head><body><h2>Sign-in did not complete</h2><p>You can close this tab and retry in SlopBar.</p></body></html>";

fn exchange_and_save(
    dir: &Path,
    token_url: &str,
    client_id: &str,
    client_secret: Option<&str>,
    redirect_uri: &str,
    verifier: &str,
    code: &str,
) -> Result<(), ()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| ())?;
    let mut body = json!({
        "grant_type": "authorization_code",
        "code": code,
        "redirect_uri": redirect_uri,
        "client_id": client_id,
        "code_verifier": verifier,
    });
    if let Some(secret) = client_secret.filter(|s| !s.is_empty()) {
        body["client_secret"] = json!(secret);
    }
    let payload: Value = rt.block_on(async {
        let client = crate::net::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| ())?;
        let resp = client
            .post(token_url)
            .header("Accept", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|_| ())?;
        if !resp.status().is_success() {
            return Err(());
        }
        resp.json::<Value>().await.map_err(|_| ())
    })?;
    let access_token = payload["access_token"].as_str().filter(|s| !s.is_empty()).ok_or(())?;
    let mut creds = json!({
        "access_token": access_token,
        "token_type": payload["token_type"].as_str().unwrap_or("Bearer"),
    });
    if let Some(refresh) = payload["refresh_token"].as_str().filter(|s| !s.is_empty()) {
        creds["refresh_token"] = json!(refresh);
    }
    if let Some(id_token) = payload["id_token"].as_str().filter(|s| !s.is_empty()) {
        creds["id_token"] = json!(id_token);
    }
    if let Some(scope) = payload["scope"].as_str().filter(|s| !s.is_empty()) {
        creds["scope"] = json!(scope);
    }
    if let Some(expires_in) = payload["expires_in"].as_i64().filter(|s| *s > 0) {
        let expiry_date = chrono::Utc::now().timestamp_millis() + expires_in * 1000;
        creds["expiry_date"] = json!(expiry_date);
    }

    let gdir = dir.join(".gemini");
    std::fs::create_dir_all(&gdir).map_err(|_| ())?;
    write_json_atomic(&gdir.join("oauth_creds.json"), &creds)?;
    if let Some(email) = email_from_id_token(creds["id_token"].as_str()) {
        let _ = write_json_atomic(&gdir.join("google_accounts.json"), &json!({ "active": email, "old": [] }));
    }
    Ok(())
}

fn email_from_id_token(id_token: Option<&str>) -> Option<String> {
    let payload = id_token?.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    claims["email"].as_str().filter(|s| !s.is_empty()).map(String::from)
}

fn write_json_atomic(path: &Path, value: &Value) -> Result<(), ()> {
    let tmp: PathBuf = path.with_extension("slopbar-tmp");
    let text = serde_json::to_string_pretty(value).map_err(|_| ())?;
    std::fs::write(&tmp, text).map_err(|_| ())?;
    std::fs::rename(&tmp, path).map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    #[test]
    fn loopback_oauth_exchanges_code_passes_relay_check_and_saves_credentials() {
        // Local mock Google token endpoint.
        let token_server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let token_port = token_server.local_addr().unwrap().port();
        let id_payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"sub":"synth-sub-42","email":"fleet@example.invalid"}"#);
        let id_token = format!("eyJhbGciOiJSUzI1NiJ9.{id_payload}.sig");
        let server_thread = std::thread::spawn(move || {
            let (mut conn, _) = token_server.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = std::io::Read::read(&mut conn, &mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.contains("synth-code-99") && req.contains("code_verifier"));
            let body = json!({
                "access_token": "synth-access-1",
                "refresh_token": "synth-refresh-1",
                "id_token": id_token,
                "expires_in": 3600,
                "token_type": "Bearer",
                "scope": SCOPES
            })
            .to_string();
            write_http(&mut conn, "200 OK", "application/json", &body);
        });

        let dir = TempDir::new();
        let mut captured_url = String::new();
        let started = start_with(
            &dir.0,
            Some("fleet@example.invalid"),
            "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com".into(),
            None,
            format!("http://127.0.0.1:{token_port}/token"),
            |u| {
                captured_url = u.to_string();
                Ok(())
            },
        )
        .unwrap();

        // Relay page validation accepts the generated Google OAuth URL.
        let page = crate::relay::check_page(&captured_url, crate::accounts::Provider::Gemini, Some("fleet@example.invalid")).unwrap();
        assert_eq!(page.port, started.port);

        // The tunnel health probe gets a 404 without ending the listener.
        let mut probe = TcpStream::connect((Ipv4Addr::LOCALHOST, started.port)).unwrap();
        probe.write_all(b"GET /slopbar-relay-check HTTP/1.0\r\nHost: localhost\r\n\r\n").unwrap();
        let mut reply = String::new();
        std::io::Read::read_to_string(&mut probe, &mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 404"));

        // Send the OAuth callback with matching state, simulating SSH tunnel latency between TCP
        // accept and the HTTP request arriving (Winsock2 FIONBIO inheritance regression test).
        let parsed = url::Url::parse(&captured_url).unwrap();
        let state = parsed.query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned();
        let mut cb = TcpStream::connect((Ipv4Addr::LOCALHOST, started.port)).unwrap();
        std::thread::sleep(Duration::from_millis(120));
        cb.write_all(format!("GET /oauth2callback?code=synth-code-99&state={state} HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n").as_bytes()).unwrap();
        let mut cb_reply = String::new();
        std::io::Read::read_to_string(&mut cb, &mut cb_reply).unwrap();
        assert!(cb_reply.starts_with("HTTP/1.1 200"));

        assert_eq!(started.done.recv_timeout(Duration::from_secs(5)), Ok(true));
        server_thread.join().unwrap();

        let creds: Value = serde_json::from_str(&std::fs::read_to_string(dir.0.join(".gemini").join("oauth_creds.json")).unwrap()).unwrap();
        assert_eq!(creds["access_token"], "synth-access-1");
        assert_eq!(creds["refresh_token"], "synth-refresh-1");
        let accts: Value = serde_json::from_str(&std::fs::read_to_string(dir.0.join(".gemini").join("google_accounts.json")).unwrap()).unwrap();
        assert_eq!(accts["active"], "fleet@example.invalid");
    }
}
