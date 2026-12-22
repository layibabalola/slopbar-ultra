//! Desktop identity changes are signals to select a saved CLI account. No desktop
//! sign-in is imported. A stale mismatch at startup or after Use is not a signal.
use super::{matches, on_windows, read_claude, read_gemini, Signed};
use crate::accounts::{Provider, Slot};
use crate::model::{AccountUsage, RenewalKind};
use crate::settings::Settings;
use std::time::Instant;

pub fn enabled(s: &Settings, provider: Provider) -> bool {
    s.desktop.mode(provider) == crate::settings::DesktopMode::Follow && match provider {
        Provider::Claude => s.providers.claude,
        Provider::Gemini => s.providers.gemini,
        Provider::Codex => false,
    }
}

pub fn read(provider: Provider) -> Option<Signed> {
    match provider {
        Provider::Claude => read_claude(),
        Provider::Gemini => read_gemini().map(|mut identity| {
            if let Signed::GeminiEmail(email) = &mut identity { email.make_ascii_lowercase(); }
            identity
        }),
        Provider::Codex => None,
    }
}

#[derive(Default)]
pub struct Watch {
    settled: Option<Signed>,
    pending: Option<(Signed, Option<Instant>)>,
}

impl Watch {
    /// Require two consecutive samples. Keep the last known identity through a
    /// sign-out or partial file write. Never queue a switch across a newer Use.
    pub fn observe(&mut self, current: Option<Signed>, last_switch: Option<Instant>) -> Option<Signed> {
        let Some(current) = current else { self.pending = None; return None };
        if self.settled.as_ref() == Some(&current) {
            self.pending = None;
            return None;
        }
        let Some((pending, stamp)) = self.pending.take().filter(|(id, _)| id == &current) else {
            self.pending = Some((current, last_switch));
            return None;
        };
        let changed = self.settled.replace(current).is_some();
        (changed && stamp == last_switch).then_some(pending)
    }
}

pub struct Change {
    pub identity: Signed,
    pub previous: String,
    pub stamp: Option<Instant>,
}

/// The desktop UUID does not select an organization. Never guess between two
/// organizations, two CLI accounts with the same email, or two active CLI sources.
pub fn selection<'a>(rows: &'a [AccountUsage], provider: Provider, identity: &Signed) -> Option<(&'a str, &'a str)> {
    if !matches!((provider, identity), (Provider::Claude, Signed::ClaudeAccount(_)) | (Provider::Gemini, Signed::GeminiEmail(_))) {
        return None;
    }
    let mut active = rows.iter().filter(|a| a.provider == provider && a.active);
    let from = active.next()?;
    if active.next().is_some() || !on_windows(from) || from.leased.is_some()
        || from.id.starts_with("antigravity:") || from.id.starts_with("token:") || matches(from, identity) {
        return None;
    }
    let mut targets = rows.iter().filter(|a| a.provider == provider && !a.id.starts_with("antigravity:")
        && !a.id.starts_with("token:") && matches(a, identity));
    let to = targets.next()?;
    if targets.next().is_some() || to.leased.is_some()
        || matches!(to.cli_renewal, Some(RenewalKind::Ended | RenewalKind::Refused))
        || to.cli_ends_at.is_some_and(|end| end <= chrono::Utc::now()) {
        return None;
    }
    Some((&from.id, &to.id))
}

/// Check the live vault again under the switch lock. An expired access token
/// can still be renewed by the CLI if its saved sign-in has not ended.
pub fn usable(slot: &Slot, identity: &Signed) -> bool {
    if slot.ends_at().is_some_and(|end| end <= chrono::Utc::now()) { return false; }
    let refresh = match (slot.provider, identity) {
        (Provider::Claude, Signed::ClaudeAccount(uuid))
            if slot.data["oauth_account"]["accountUuid"].as_str() == Some(uuid.as_str()) =>
            slot.data["credentials"]["claudeAiOauth"]["refreshToken"].as_str(),
        (Provider::Gemini, Signed::GeminiEmail(email))
            if !slot.is_antigravity() && slot.email.as_deref().is_some_and(|e| e.eq_ignore_ascii_case(email)) =>
            slot.data["oauth_creds"]["refresh_token"].as_str(),
        _ => return false,
    };
    slot.access().is_some_and(|(access, _)| !access.is_empty())
        && (!slot.expired() || refresh.is_some_and(|v| !v.is_empty()))
}
