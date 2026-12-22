//! Verify the login written by Use. A running Claude can flush its old account back
//! to disk during startup. Repair that specific rollback once, never a new login.
use super::*;
use sha2::{Digest, Sha256};

type Fingerprint = [u8; 32];

fn fingerprint(slot: &Slot) -> Fingerprint {
    Sha256::digest(slot.data["credentials"].to_string().as_bytes()).into()
}

struct Written {
    source: Source,
    previous: Option<(String, Fingerprint)>,
    fixed_metadata: bool,
    fixed_login: bool,
}

pub struct SwitchCheck {
    provider: Provider,
    id: String,
    target: Fingerprint,
    manual: bool,
    written: Vec<Written>,
}

impl SwitchCheck {
    pub(super) fn new(slot: &Slot, manual: bool) -> Self {
        Self { provider: slot.provider, id: slot.id.clone(), target: fingerprint(slot), manual, written: vec![] }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.written.is_empty()
    }

    pub(super) fn write(&mut self, target: &Slot, source: &Source, slots: &[Slot]) -> Result<(), String> {
        let previous = if self.manual && self.provider == Provider::Claude && source.distro.is_none() {
            read_login(self.provider, source, slots)
                .filter(|s| s.id != target.id && !s.id.starts_with("token:"))
                .map(|s| (s.id.clone(), fingerprint(&s)))
        } else {
            None
        };
        write_login(target, source).map_err(|e| format!("{}: {e}", source.label))?;
        // Read every source back, including WSL. A write is not confirmation.
        let actual = read_login(self.provider, source, std::slice::from_ref(target));
        if !actual.is_some_and(|s| s.id == self.id
            && (self.provider != Provider::Claude || fingerprint(&s) == self.target)) {
            return Err("switch_not_held".into());
        }
        self.written.push(Written { source: source.clone(), previous, fixed_metadata: false, fixed_login: false });
        Ok(())
    }

    /// Follow only the native Claude login. Do not wake WSL or poll a network share.
    pub fn needs_watch(&self) -> bool {
        self.written.iter().any(|w| w.previous.is_some())
    }

    pub fn verify(&mut self) -> Result<bool, ()> {
        let _guard = VAULT.lock().unwrap();
        self.verify_with(&load_slots())
    }

    fn verify_with(&mut self, slots: &[Slot]) -> Result<bool, ()> {
        let target = slots.iter().find(|s| s.provider == self.provider && s.id == self.id).ok_or(())?;
        let mut repaired = false;
        for written in &mut self.written {
            let Some((previous, before)) = &written.previous else { continue };
            let source = &written.source;
            let live = read_login(self.provider, source, slots).ok_or(())?;
            let path = source.claude_json();
            let mut config = read_json(&path).ok_or(())?;
            let meta = config["oauthAccount"]["accountUuid"].as_str().ok_or(())?;
            let requested = target.data["oauth_account"]["accountUuid"].as_str().ok_or(())?;
            let org = config["oauthAccount"]["organizationUuid"].as_str();
            if org.is_some_and(|o| Some(o) != target.data["oauth_account"]["organizationUuid"].as_str()
                && Some((meta, o)) != previous.split_once(':')) {
                return Err(());
            }
            if live.id == self.id && meta == requested {
                // A renewal on the selected account ends our authority to restore the older login.
                if fingerprint(&live) != self.target { written.previous = None; }
                continue;
            }
            // Never resurrect a removed, updated or expired sign-in. A third identity,
            // sign-out, or a newer login for the previous account must also win.
            if fingerprint(target) != self.target || target.ends_at().is_some_and(|t| t <= chrono::Utc::now())
                || (meta != requested && Some(meta) != previous.split(':').next()) {
                return Err(());
            }
            if live.id == self.id && fingerprint(&live) == self.target && !written.fixed_metadata {
                // Only .claude.json reverted. Keep the live login and every unrelated setting.
                config["oauthAccount"] = target.data["oauth_account"].clone();
                write_json(&path, &config).map_err(|_| ())?;
                written.fixed_metadata = true;
            } else if live.id == *previous && fingerprint(&live) == *before && !written.fixed_login {
                write_login(target, source).map_err(|_| ())?;
                written.fixed_login = true;
            } else {
                return Err(());
            }
            if !read_login(self.provider, source, slots).is_some_and(|s| s.id == self.id)
                || read_json(&path).and_then(|v| v["oauthAccount"]["accountUuid"].as_str().map(String::from)).as_deref() != Some(requested) {
                return Err(());
            }
            repaired = true;
        }
        Ok(repaired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    fn account(name: &str) -> Slot {
        claude_slot(
            json!({"claudeAiOauth":{"accessToken":format!("access-{name}"),"refreshToken":format!("refresh-{name}")},"organizationUuid":"org"}),
            Some(json!({"accountUuid":name,"organizationUuid":"org","emailAddress":format!("{name}@example.invalid")})),
        ).unwrap()
    }

    fn switched(dir: &Path) -> (Source, Vec<Slot>, SwitchCheck) {
        let source = profile_source(dir);
        let slots = vec![account("before"), account("requested")];
        write_login(&slots[0], &source).unwrap();
        let mut check = SwitchCheck::new(&slots[1], true);
        check.write(&slots[1], &source, &slots).unwrap();
        assert!(check.needs_watch());
        assert_eq!(check.verify_with(&slots), Ok(false));
        (source, slots, check)
    }

    #[test]
    fn follow_rechecks_the_saved_cli_identity_and_expiration_before_writing() {
        use crate::desktop_apps::{follow::usable, Signed};
        let mut target = account("requested");
        let desktop = Signed::ClaudeAccount("requested".into());
        assert!(usable(&target, &desktop));
        assert!(!usable(&target, &Signed::ClaudeAccount("other".into())));
        target.data["credentials"]["claudeAiOauth"]["refreshTokenExpiresAt"] = json!(1_704_067_200_000_i64);
        assert!(!usable(&target, &desktop));
        let google = Signed::GeminiEmail("google@example.invalid".into());
        assert!(!usable(&antigravity_slot("google@example.invalid"), &google));
        let mut cli = gemini_slot(json!({"access_token":"synthetic","expiry_date":1}),
            Some(json!({"active":"google@example.invalid"}))).unwrap();
        assert!(!usable(&cli, &google));
        cli.data["oauth_creds"]["refresh_token"] = json!("synthetic");
        assert!(usable(&cli, &google));
    }

    #[test]
    fn use_reads_back_codex_and_gemini_and_rejects_desktop_only_accounts() {
        let dir = TempDir::new();
        let source = profile_source(&dir.0);
        for name in ["one", "two"] {
            let codex = codex_slot(json!({"tokens": {"access_token": "synthetic", "account_id": name}})).unwrap();
            let gemini = gemini_slot(json!({"access_token":"synthetic"}), Some(json!({"active":format!("{name}@example.invalid")}))).unwrap();
            for slot in [codex, gemini] {
                let mut check = SwitchCheck::new(&slot, true);
                check.write(&slot, &source, &[]).unwrap();
                assert!(!check.needs_watch());
                assert_eq!(read_login(slot.provider, &source, &[]).unwrap().id, slot.id);
            }
        }
        let desktop = antigravity_slot("desktop@example.invalid");
        let mut check = SwitchCheck::new(&desktop, true);
        assert!(check.write(&desktop, &source, &[]).is_err());
        assert_eq!(read_login(Provider::Gemini, &source, &[]).unwrap().id, "two@example.invalid");
    }

    #[test]
    fn invalid_config_does_not_replace_the_existing_login() {
        let dir = TempDir::new();
        let source = profile_source(&dir.0);
        write_login(&account("before"), &source).unwrap();
        let path = source.claude_dir().join(".credentials.json");
        let before = std::fs::read(&path).unwrap();
        std::fs::write(source.claude_json(), b"{").unwrap();
        assert!(write_login(&account("after"), &source).is_err());
        assert_eq!(std::fs::read(path).unwrap(), before);
        assert_eq!(std::fs::read(source.claude_json()).unwrap(), b"{");
    }

    #[test]
    fn bachelor_use_repairs_only_the_reverted_account_block() {
        let dir = TempDir::new();
        let (source, slots, mut check) = switched(&dir.0);
        let path = source.claude_json();
        let login = source.claude_dir().join(".credentials.json");
        let before = std::fs::read(&login).unwrap();
        write_json(&path, &json!({"oauthAccount": slots[0].data["oauth_account"], "history":["keep"]})).unwrap();
        assert_eq!(check.verify_with(&slots), Ok(true));
        assert_eq!(read_json(&path).unwrap(), json!({"oauthAccount":slots[1].data["oauth_account"],"history":["keep"]}));
        assert_eq!(std::fs::read(login).unwrap(), before);
        assert_eq!(check.verify_with(&slots), Ok(false));
    }

    #[test]
    fn bachelor_use_repairs_an_exact_rollback_once() {
        let dir = TempDir::new();
        let (source, slots, mut check) = switched(&dir.0);
        write_login(&slots[0], &source).unwrap();
        assert_eq!(check.verify_with(&slots), Ok(true));
        assert_eq!(read_login(Provider::Claude, &source, &slots).unwrap().id, slots[1].id);
        write_login(&slots[0], &source).unwrap();
        assert!(check.verify_with(&slots).is_err());
        assert_eq!(read_login(Provider::Claude, &source, &slots).unwrap().id, slots[0].id);
    }

    #[test]
    fn bachelor_use_leaves_new_logins_sign_out_and_changed_vault_alone() {
        for change in ["third", "signout", "renewed", "removed", "replaced", "expired", "missing_config", "other_org"] {
            let dir = TempDir::new();
            let (source, mut slots, mut check) = switched(&dir.0);
            let login = source.claude_dir().join(".credentials.json");
            write_login(&slots[0], &source).unwrap();
            match change {
                "third" => write_login(&account("other"), &source).unwrap(),
                "other_org" => write_json(&source.claude_json(), &json!({"oauthAccount":{"accountUuid":"before","organizationUuid":"other"}})).unwrap(),
                "signout" => std::fs::remove_file(&login).unwrap(),
                "renewed" => {
                    let mut old = slots[0].clone();
                    old.data["credentials"]["claudeAiOauth"]["refreshToken"] = json!("new");
                    write_login(&old, &source).unwrap();
                }
                "removed" => { slots.pop(); }
                "replaced" => slots[1].data["credentials"]["claudeAiOauth"]["accessToken"] = json!("new"),
                "expired" => slots[1].data["credentials"]["claudeAiOauth"]["refreshTokenExpiresAt"] = json!(1_704_067_200_000_i64),
                _ => std::fs::remove_file(source.claude_json()).unwrap(),
            }
            let files = || (std::fs::read(&login).ok(), std::fs::read(source.claude_json()).ok());
            let before = files();
            assert!(check.verify_with(&slots).is_err(), "{change}");
            assert_eq!(files(), before, "{change}");
        }
    }

    #[test]
    fn bachelor_use_ends_watch_after_rotation_and_never_watches_auto_switches() {
        let dir = TempDir::new();
        let (source, mut slots, mut check) = switched(&dir.0);
        slots[1].data["credentials"]["claudeAiOauth"]["refreshToken"] = json!("rotated");
        write_login(&slots[1], &source).unwrap();
        assert_eq!(check.verify_with(&slots), Ok(false));
        assert!(!check.needs_watch());
        let mut auto = SwitchCheck::new(&slots[0], false);
        auto.write(&slots[0], &source, &slots).unwrap();
        assert!(!auto.needs_watch());
    }
}
