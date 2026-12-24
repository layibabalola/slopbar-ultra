// An account in words, shared by the flyout and Settings so both say the same thing the same way:
// the plan's renewal, verdict and advice (from get_subscriptions), and the flyout's full tooltip,
// which carries everything the full card shows for an account in the one-line layout.
import { t, duration, shortDate, shortDay, dayTime, windowLabel, windowResetText, visibleResetWindows,
  placesText, overlapText, seatsText, accountErrorText, creditsText, groupResets, resetText, shownReading } from "./i18n.js";
import { sparklineText } from "./sparkline.js";

// Both affected rows carry the same mismatch. Show it once, even in compact mode.
export function driftLines(accounts) {
  const lines = new Map();
  for (const a of accounts) {
    if (!a.seats) continue;
    const { chip, line } = seatsText(a);
    lines.set(a.provider, `${chip ? a.seats.app + " · " + chip : a.seats.app}\n${line}`);
  }
  return [...lines.values()].join("\n");
}

export function switchFeedback(reply, provider, id) {
  const account = reply.accounts.find(a => a.provider === provider && a.id === id);
  if (reply.switched_to_requested === false) return t("switch_not_held");
  if (reply.cli_signin_ended_at) return t("cliSignInEnded");
  if (reply.switched_to_requested !== true || !account?.active) return t("switch_unverified");
  const name = account.alias || account.email || t("unknownAccount");
  if (["switching", "sign_in_required"].includes(reply.desktop?.status)) {
    const app = { claude: "Claude Desktop", codex: "ChatGPT", gemini: "Antigravity" }[provider];
    return t(reply.desktop.status === "switching" ? "desktopChecking" : "desktopConfirm", { app, name: account.email || name });
  }
  if (account.seats) return seatsText(account).chip ? seatsText(account).line : "";
  if (provider === "codex" && reply.desktop?.status === "shared") {
    return t("codexRestartTitle", { name });
  }
  if (reply.desktop?.status === "guided") {
    return t("desktopGuideTitle", { app: provider === "gemini" ? "Antigravity" : "Claude Desktop", name });
  }
  return "";
}

export const money = (v) => (v == null ? "" : `$${Number(v).toLocaleString(undefined, { maximumFractionDigits: 2 })}`);
export const pct = (v) => `${Math.round(v)}%`;
export const amount = (v) => Number(v).toLocaleString(undefined, { maximumFractionDigits: 2 });

export function renewalText(e) {
  if (e.ends_at) return t("subEnds", { d: shortDate(e.ends_at) });
  if (!e.renewal) return e.plan_kind === "personal" ? t("subRenewUnknown") : "";
  // An entered billing day is a calendar day; the others are moments.
  const when = e.renewal.source === "entered" ? shortDay(e.renewal.at) : shortDate(e.renewal.at);
  // Calendar days, as people count them: tomorrow is 1 day away whatever the hour.
  const midnight = (d) => { const x = new Date(d); x.setHours(0, 0, 0, 0); return x; };
  const days = Math.max(0, Math.round((midnight(e.renewal.at) - midnight(Date.now())) / 86400000));
  const source = t({ entered: "subSourceEntered", provider: "subSourceProvider", estimated: "subSourceEstimated" }[e.renewal.source]);
  return t(days === 0 ? "subRenewsToday" : days === 1 ? "subRenewsTomorrow" : "subRenews", { d: when, n: days, source });
}

const KEPT = { busiest_weeks: "subAdviceKept", this_week: "subAdviceKeptNow", last_plan: "subAdviceKeptLast", carries: "subAdviceKeptCarries", smallest: "subAdviceKeptSmallest" };

/** A renewal's day as the plan's own line says it: an entered billing day is a calendar day. */
export const renewalDay = (renewal) => (renewal ? (renewal.source === "entered" ? shortDay : shortDate)(renewal.at) : "");

/**
 * What to do about a plan, as the plan Advisor says it (`advised`, its move, and `kept`, why it
 * keeps a plan that looks idle): a plan the Advisor does not cancel, share or downgrade is never
 * called unneeded here, whatever its own verdict.
 */
export function adviceText(e) {
  const a = e.assessment;
  if (e.ends_at) return t("subAdviceEnding", { d: shortDate(e.ends_at) });
  if (e.cancel_after) return t("subLapsing", { d: shortDay(e.cancel_after) });
  if (e.plan_kind !== "personal") return "";
  const m = e.advised;
  // Worth doing before the next renewal.
  const d = renewalDay(e.renewal);
  if (m?.action === "cancel") return t(d ? "subAdviceUnused" : "subAdviceUnusedNoDate", { d });
  if (m?.action === "share") {
    const account = m.share?.alias || m.share?.email || t("unknownAccount");
    return t(d ? "subAdviceShare" : "subAdviceShareNoDate", { account, d });
  }
  if (m?.action === "downgrade" && m.to) return t(d ? "subAdviceDowngrade" : "subAdviceDowngradeNoDate", { plan: m.to, d });
  if (KEPT[e.kept]) return t(KEPT[e.kept]);
  if (a.verdict === "unused" || a.verdict === "underused") {
    // Of unknown size or price, a plan the Advisor cannot weigh; otherwise too little history yet.
    return t(e.plan_weight == null || e.monthly_cost == null ? "subAdviceUnsized" : "subAdviceUnderusedMaybe");
  }
  if (a.verdict === "exhausted_weekly") return t("subAdviceExhausted");
  return "";
}

// Purchased Codex credits, never priced: OpenAI does not publish one credit price.
export function creditsLine(c) {
  if (!c) return "";
  if (c.unlimited) return t("subCreditsUnlimited");
  const parts = [];
  if (c.balance != null) parts.push(t("subCredits", { v: amount(c.balance) }));
  if (c.spent && c.since) parts.push(t("subCreditsSpent", { n: amount(c.spent), d: shortDate(c.since) }));
  return parts.join(" · ");
}

// Claude extra usage this month, when turned on: "Extra usage: $73.47 of $400 (18%)".
export function extraUsageLine(x) {
  if (!x || x.enabled !== true) return "";
  const used = x.used != null ? money(x.used) : "—";
  return x.monthly_limit != null
    ? t("subExtraUsage", { v: used, limit: money(x.monthly_limit), p: x.utilization != null ? pct(x.utilization) : "—" })
    : t("subExtraUsageNoLimit", { v: used });
}

const PROVIDER_NAME = { claude: "Claude", codex: "Codex", gemini: "Gemini" };
const ago = (iso, now) => duration(Math.max(1, Math.round((now - new Date(iso)) / 60000)));

/** How long before its end a saved CLI sign-in is said to end soon (`monitoring::WARN_DAYS`). */
const CLI_WARN_MS = 3 * 86_400_000;

/**
 * The saved CLI sign-in of an account not in use that ended, or ends within 3 days (from
 * `cli_ends_at`, as `accounts::cli_renewal` judges it): a short label and the hint that says why
 * using it would stop the CLI and what signs it in again. Null when there is nothing to say,
 * always for the account in use, whose sign-in the CLI manages (`active` may be newer than
 * `cli_renewal` after a switch).
 */
export function cliSignInText(a, now = Date.now()) {
  if (a.active || !a.cli_ends_at) return null;
  const left = new Date(a.cli_ends_at) - now;
  const d = shortDate(a.cli_ends_at);
  // An account known only by its token cannot be signed in again by Sign in all accounts, so its
  // hint never offers that.
  const unknown = String(a.id ?? "").startsWith("token:");
  if (left <= 0) {
    return { ended: true, label: t("cliSignInEnded"), hint: unknown ? t("cliRejectedHint", { cli: "claude /login" }) : t("cliSignInEndedHint", { d }) };
  }
  if (left > CLI_WARN_MS) return null;
  const label = t("cliSignInEnding", { t: duration(Math.max(1, Math.round(left / 60000))) });
  return { ended: false, label, hint: unknown ? label : t("cliSignInEndingHint", { d }) };
}

/**
 * Everything known about an account, as groups of lines (empty groups and fields left out):
 * who it is, where it is in use, each usage window with its reset, the forecast, how current the
 * reading is and whether monitoring works, credits and resets held, and the plan's renewal,
 * cost and verdict. `sub` is the account's get_subscriptions entry, `trail` its sparkline
 * readings and `creditAdvice` the spend-or-switch line, when there are any.
 */
export function accountTipLines(a, { sub = null, trail = null, creditAdvice = "", now = Date.now() } = {}) {
  const provider = PROVIDER_NAME[a.provider] ?? a.provider;
  const groups = [];

  const name = a.alias || a.email || t("unknownAccount");
  const places = placesText(a);
  groups.push([
    a.alias && a.email ? `${name} (${a.email})` : name,
    [provider, a.plan, a.org].filter(Boolean).join(" · "),
    // Every machine it is in use on, by name: this one first and marked, then the others.
    places.inUse,
    seatsText(a).line,
    ...overlapText(a).lines,
    ...places.seen,
    a.used_outside ? t("usedOutside") : "",
    a.leased ? t("leased", { purpose: a.leased }) : "",
  ]);

  // Every window with its reset, model-specific ones included, worded as on the full card: of the
  // reading shown, which is another computer's while this one has no fresh reading of its own.
  const reading = shownReading(a, now);
  const timed = new Set(visibleResetWindows(reading.windows));
  const week = sub?.this_week;
  groups.push([
    ...reading.windows.map((w) => `${windowLabel(w)}: ${Math.round(w.used_percent)}% ${t("used")}`
      + (timed.has(w) ? ` · ${windowResetText(w, reading.stale, reading.at, reading.shared)}` : "")),
    a.runs_out_at && !a.stale ? t("runsOut", { at: dayTime(a.runs_out_at) }) : "",
    week?.pace_percent != null && !a.stale ? t("tipPace", { p: Math.round(week.pace_percent) }) : "",
    // This computer's own trail, never beside another computer's numbers.
    trail?.length && !reading.shared ? sparklineText(trail) : "",
  ]);

  const cli = cliSignInText(a, now);
  groups.push([
    reading.from,
    // This computer's own reading, said to be its own while another's shows.
    a.fetched_at ? t(reading.shared ? "lastObservedHere" : "lastObserved", { t: ago(a.fetched_at, now) }) + (a.stale ? ` · ${t("lastReading")}` : "") : "",
    accountErrorText(provider, a),
    a.monitor_connected && (a.monitor_renewal === "ended" || a.monitor_renewal === "refused")
      ? (a.monitor_renewal === "ended" ? t("monitorEndedChip") : t("monitorRejected"))
      : t(a.monitor_connected ? "tipMonitorOn" : "tipMonitorOff"),
    cli ? `${cli.label}: ${cli.hint}` : "",
  ]);

  groups.push([
    a.credits ? creditsText(a.credits) : "",
    sub ? creditsLine(sub.credits) : "",
    ...groupResets(a.resets).map(resetText),
    creditAdvice,
    extraUsageLine(sub?.extra_usage ?? a.extra_usage),
  ]);

  if (sub) {
    const paid = sub.plan_kind === "personal";
    const cost = sub.monthly_cost != null ? t(sub.cost_entered ? "subCostEntered" : "subCostList", { v: money(sub.monthly_cost) }) : "";
    const renewal = paid || sub.ends_at ? renewalText(sub) : "";
    const verdict = sub.assessment?.verdict;
    groups.push([
      [renewal, cost].filter(Boolean).join(" · "),
      verdict && verdict !== "insufficient_data" ? t("tipVerdict", { v: t(`subVerdict_${verdict}`) }) : "",
      sub.idle_now ? t("subIdleNow") : "",
      sub.delinquent ? t("subDelinquent") : "",
      adviceText(sub),
    ]);
  }
  return groups.map((g) => g.filter(Boolean)).filter((g) => g.length);
}

/** The tooltip itself: one line each, a blank line between groups. */
export const accountTip = (a, extra) => accountTipLines(a, extra).map((g) => g.join("\n")).join("\n\n");
