//! Only an explicit local Use may interact with an app's account controls.
//! Never type into a window or interact with browser tabs, credentials or consent.
use super::{on_windows, AccountUsage, Provider};
use std::time::Instant;

#[cfg(windows)]
mod native;

#[derive(Clone)]
pub struct Target {
    pub provider: Provider,
    pub email: String,
    pub id: String,
}

impl Target {
    pub fn new(provider: Provider, id: &str, rows: &[AccountUsage]) -> Option<Self> {
        let row = rows.iter().find(|a| a.provider == provider && a.id == id && on_windows(a))?;
        let email = row.email.as_deref()?.trim();
        if id.starts_with("token:") || id.starts_with("antigravity:") || email.len() > 254
            || email.chars().any(|c| c.is_whitespace() || c.is_control())
            || !matches!(email.split_once('@'), Some((u, d)) if !u.is_empty() && !d.is_empty() && !d.contains('@'))
            || rows.iter().filter(|a| a.provider == provider && !a.id.starts_with("antigravity:")
                && a.email.as_ref().is_some_and(|e| e.eq_ignore_ascii_case(email))).count() != 1 {
            return None;
        }
        Some(Self { provider, email: email.into(), id: id.into() })
    }

    pub fn reported(&self) -> bool {
        match self.provider {
            Provider::Claude => matches!(super::read_claude(), Some(super::Signed::ClaudeAccount(uuid))
                if self.id.split(':').next() == Some(uuid.as_str())),
            Provider::Gemini => super::read_antigravity_email().is_some_and(|e| e.eq_ignore_ascii_case(&self.email)),
            // A shared CLI login is not evidence that a running app has reloaded.
            Provider::Codex => false,
        }
    }
}

/// A new target supersedes the observer but must not open another pending login.
#[derive(Default)]
pub struct Pending(Option<Instant>);

impl Pending {
    pub fn begin(&mut self, now: Instant) -> bool {
        if self.0.is_some_and(|start| now.duration_since(start) < super::GUIDE_FOR) {
            return false;
        }
        self.0 = Some(now);
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome { Verified, Waiting, Manual }

pub fn confirmed(target: &Target) -> bool {
    #[cfg(windows)]
    return native::confirmed(target);
    #[cfg(not(windows))]
    false
}

pub fn run(target: &Target, current: &dyn Fn() -> bool) -> Outcome {
    #[cfg(windows)]
    if current() {
        return native::drive(target, current);
    }
    Outcome::Manual
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step { Profile, Switch, Select, Login, Logout, Current }

#[derive(Default)]
struct Flow {
    profile: bool,
    switch: bool,
    logout: bool,
}

impl Flow {
    // A label is actionable only for a recognized app and UI control type. Never
    // use fuzzy matches, initials, the user's SlopBar alias, or a default tile.
    fn classify(&self, label: &str, menu: bool, selected: bool, target: &Target) -> Option<Step> {
        let text = label.trim().to_ascii_lowercase();
        let email = target.email.to_ascii_lowercase();
        if text == format!("signed in as {email}") || text == format!("account menu, {email}") {
            return Some(Step::Current);
        }
        if text == email && (menu || self.switch) {
            return Some(if selected { Step::Current } else { Step::Select });
        }
        match text.as_str() {
            "account menu" | "open account menu" | "profile" | "profile menu" | "open profile menu"
                | "user menu" | "account" | "accounts" | "manage account" if !menu && !self.profile => Some(Step::Profile),
            "switch account" | "switch accounts" | "change account" if !self.switch && (menu || self.profile) => Some(Step::Switch),
            "log out" | "sign out" if menu && self.profile && !self.logout && !self.switch => Some(Step::Logout),
            "add account" | "use another account" if self.switch || (menu && self.profile) => Some(Step::Login),
            "sign in" | "log in" | "sign in with google" | "continue with google" if !menu => Some(Step::Login),
            "continue" if !menu && target.provider == Provider::Codex && self.logout => Some(Step::Login),
            _ => None,
        }
    }

    fn next(&self, items: &[Step]) -> Option<(usize, Step)> {
        for action in [Step::Current, Step::Select, Step::Switch, Step::Profile, Step::Login, Step::Logout] {
            let mut matching = items.iter().enumerate().filter(|(_, s)| **s == action);
            if let Some((index, _)) = matching.next() {
                return matching.next().is_none().then_some((index, action));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_menu_switches_only_a_unique_exact_account() {
        for provider in Provider::ALL {
            let target = Target { provider, id: "fake".into(), email: "new@example.invalid".into() };
            let mut flow = Flow::default();
            assert_eq!(flow.classify("Open profile menu", false, false, &target), Some(Step::Profile));
            assert_eq!(flow.classify("Log out", true, false, &target), None);
            flow.profile = true;
            assert_eq!(flow.classify("Switch accounts", true, false, &target), Some(Step::Switch));
            assert_eq!(flow.next(&[Step::Logout, Step::Switch]), Some((1, Step::Switch)));
            flow.switch = true;
            assert_eq!(flow.classify("NEW@example.invalid", true, false, &target), Some(Step::Select));
            assert_eq!(flow.classify("new@example.invalid", true, true, &target), Some(Step::Current));
            assert_eq!(flow.next(&[Step::Select, Step::Login, Step::Select]), None);
            for label in ["other@example.invalid", "new@example.invalid.bad", "Allow", "Approve", "Password", "Log out"] {
                assert_eq!(flow.classify(label, true, false, &target), None);
            }
            assert_eq!(flow.classify("Sign in", false, false, &target), Some(Step::Login));
        }
    }

    #[test]
    fn repeated_use_cannot_launch_another_pending_sign_in() {
        let mut pending = Pending::default();
        let now = Instant::now();
        assert!(pending.begin(now));
        assert!(!pending.begin(now));
        assert!(pending.begin(now + super::super::GUIDE_FOR));
        pending = Pending::default();
        assert!(pending.begin(Instant::now()));
    }
}
