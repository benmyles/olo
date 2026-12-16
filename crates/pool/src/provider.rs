//! Provider keys and what the pool knows about each one.
//!
//! The pool's accounts, scheduler, gateway and store speak an open
//! [`Provider`] key (a string), not a closed enum. A provider is described
//! by a [`ProviderDescriptor`] in the registry: its name, order, whether
//! it is served, how it authenticates, its route and its meter parsing.
//! Built-in subscription providers keep their legacy OAuth/client code
//! behind [`Builtin`]; API-key providers are served by the generic
//! [`crate::apikey`] code driven by the descriptor. Adding another
//! OpenAI-compatible API-key provider means adding a descriptor entry and
//! its parser, never touching the gateway, scheduler or UI.

use std::{
    collections::HashSet,
    sync::{Mutex, OnceLock},
};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::model::{ResetCredit, Window, now};

/// A provider's stable key ("claude", "codex", "agy", "openrouter"). Any
/// string is accepted when reading stored data so a newer build's accounts
/// survive an older one reading the sidecar. Keys are interned to a static
/// string so `Provider` stays `Copy`, as the old enum was.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Provider(&'static str);

fn intern(key: &str) -> &'static str {
    // Built-in keys are already static literals; unknown keys from a newer
    // build are kept for the process's lifetime (bounded by stored providers).
    if let Some(d) = DESCRIPTORS.iter().find(|d| d.key == key) {
        return d.key;
    }
    static SEEN: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut seen = SEEN.get_or_init(|| Mutex::new(HashSet::new())).lock().unwrap();
    if let Some(s) = seen.get(key) {
        return s;
    }
    let leaked: &'static str = Box::leak(key.to_owned().into_boxed_str());
    seen.insert(leaked);
    leaked
}

/// The built-in subscription providers (legacy code paths). New providers
/// have `None` here and are served from their descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Builtin {
    Claude,
    Codex,
    Antigravity,
}

/// How a provider's credential is sent and renewed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AuthKind {
    /// OAuth subscription: refreshable access token, browser sign-in.
    OAuth,
    /// Static API key (bearer): no refresh, no expiry, no client capture.
    ApiKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetPolicy {
    /// A refill refills the bucket while keeping its reset cadence (Claude,
    /// Antigravity, API-key budgets).
    Cadence,
    /// A reset pulls the window forward, losing what was left (Codex).
    PullForward,
}

/// Everything core code needs to know about one provider without a
/// provider-specific `match`.
pub type UsageParser = fn(&Value) -> (Vec<Window>, Option<String>);
pub type CreditsParser = fn(&Value) -> Vec<ResetCredit>;

#[derive(Debug)]
pub struct ProviderDescriptor {
    pub key: &'static str,
    pub aliases: &'static [&'static str],
    /// Display name ("Claude Code", "Codex", "OpenRouter").
    pub name: &'static str,
    pub company: &'static str,
    pub order: u8,
    pub served: bool,
    pub auth: AuthKind,
    pub builtin: Option<Builtin>,
    /// Proxy/cookie host for subscription clients (`None` for gateway-only
    /// API-key providers).
    pub host: Option<&'static str>,
    /// Route prefix on the pool's gateway: `/claude/v1`, `/codex/v1`, `/agy`,
    /// `/openrouter/api`.
    pub gateway_prefix: Option<&'static str>,
    /// Paths under `gateway_prefix` an API-key gateway forwards; empty lets
    /// every path through (only for built-in proxied routes).
    pub gateway_paths: &'static [&'static str],
    /// Public upstream API base for gateway-only providers
    /// (`https://openrouter.ai/api`).
    pub api_base: Option<&'static str>,
    /// Path of the key/quota endpoint after `api_base` (`/v1/key`).
    pub usage_path: Option<&'static str>,
    /// Identity colour name for the app's palette ("orange", "blue", "purple",
    /// "teal").
    pub hue: &'static str,
    pub reset_policy: ResetPolicy,
    /// Parse a provider's usage report JSON into windows and an optional plan.
    pub parse_usage: Option<UsageParser>,
    /// Parse a provider's reset credit report JSON.
    pub parse_credits: Option<CreditsParser>,
    /// Per-model family used for meters, cooldowns and stickiness.
    pub family: Option<fn(&str) -> String>,
}

impl ProviderDescriptor {
    pub fn path_for(&self, rest: &str) -> String {
        match self.api_base {
            Some(base) => format!("{}/{}", base.trim_end_matches('/'), rest.trim_start_matches('/')),
            None => rest.to_owned(),
        }
    }
}

#[allow(non_upper_case_globals)]
impl Provider {
    pub const Claude: Provider = Provider("claude");
    pub const Codex: Provider = Provider("codex");
    pub const Antigravity: Provider = Provider("agy");
    pub const OpenRouter: Provider = Provider("openrouter");

    /// Every provider the pool knows, including dormant ones (reading old
    /// vaults, ownership records, status reports).
    pub const ALL: [Provider; 4] = [Provider::Claude, Provider::Codex, Provider::Antigravity, Provider::OpenRouter];

    /// Providers the pool offers and shows, in display order.
    pub const SERVED: [Provider; 3] = [Provider::Claude, Provider::Codex, Provider::OpenRouter];

    /// Providers with a first-party client integration (local program,
    /// proxy settings, sign-in flows, process scan).
    pub const CLIENTS: [Provider; 2] = [Provider::Claude, Provider::Codex];

    pub fn key(self) -> &'static str {
        self.0
    }

    pub fn descriptor(&self) -> Option<&'static ProviderDescriptor> {
        descriptor(self.0)
    }

    pub fn builtin(&self) -> Option<Builtin> {
        self.descriptor().and_then(|d| d.builtin)
    }

    pub fn auth(&self) -> AuthKind {
        self.descriptor().map_or(AuthKind::ApiKey, |d| d.auth)
    }

    pub fn is_api_key(&self) -> bool {
        self.auth() == AuthKind::ApiKey
    }

    /// Whether the pool has a first-party client integration to point at its
    /// proxy or run its own sign-in for.
    pub fn has_client(&self) -> bool {
        self.builtin().is_some()
    }

    pub fn client(&self) -> &'static str {
        self.descriptor().map_or(self.0, |d| d.name)
    }

    pub fn company(&self) -> &str {
        self.descriptor().map_or("", |d| d.company)
    }

    pub fn host(&self) -> Option<&'static str> {
        self.descriptor().and_then(|d| d.host)
    }

    /// Parse a stored/CLI name or one of its aliases.
    pub fn parse(s: &str) -> Option<Provider> {
        let low = s.trim().to_ascii_lowercase();
        DESCRIPTORS.iter().find(|d| d.key == low || d.aliases.contains(&low.as_str())).map(|d| Provider(d.key))
    }

    /// Any key, including one from a newer build without a descriptor here.
    pub fn from_key(key: &str) -> Provider {
        Provider(intern(key))
    }

    /// A provider a person may add, sign in or put back: served, and no
    /// dormant one.
    pub fn offered(s: &str) -> Option<Provider> {
        Provider::parse(s).filter(|p| p.is_served())
    }

    pub fn is_served(&self) -> bool {
        self.descriptor().is_some_and(|d| d.served)
    }

    pub fn order(&self) -> u8 {
        self.descriptor().map_or(u8::MAX, |d| d.order)
    }

    pub fn family(&self, model: &str) -> String {
        match self.descriptor().and_then(|d| d.family) {
            Some(f) => f(model),
            None => match self.builtin() {
                Some(Builtin::Antigravity) => crate::model::agy_family(model),
                _ => crate::model::model_family(model),
            },
        }
    }
}

impl Serialize for Provider {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0)
    }
}

impl<'de> Deserialize<'de> for Provider {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(Provider::parse(&s).unwrap_or_else(|| Provider::from_key(&s)))
    }
}

impl std::fmt::Display for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::str::FromStr for Provider {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Provider::parse(s).ok_or(())
    }
}

/// The provider registry. New providers are added here with their descriptor
/// and parser module; core modules read this table.
pub static DESCRIPTORS: &[ProviderDescriptor] = &[
    ProviderDescriptor {
        key: "claude",
        aliases: &["claude-code", "anthropic"],
        name: "Claude Code",
        company: "Anthropic",
        order: 0,
        served: true,
        auth: AuthKind::OAuth,
        builtin: Some(Builtin::Claude),
        host: Some("api.anthropic.com"),
        gateway_prefix: Some("/claude/v1"),
        gateway_paths: &[],
        api_base: None,
        usage_path: None,
        hue: "orange",
        reset_policy: ResetPolicy::Cadence,
        parse_usage: None,
        parse_credits: None,
        family: None,
    },
    ProviderDescriptor {
        key: "codex",
        aliases: &["chatgpt", "openai"],
        name: "Codex",
        company: "OpenAI",
        order: 1,
        served: true,
        auth: AuthKind::OAuth,
        builtin: Some(Builtin::Codex),
        host: Some("chatgpt.com"),
        gateway_prefix: Some("/codex/v1"),
        gateway_paths: &[],
        api_base: None,
        usage_path: None,
        hue: "blue",
        reset_policy: ResetPolicy::PullForward,
        parse_usage: None,
        parse_credits: None,
        family: None,
    },
    ProviderDescriptor {
        key: "agy",
        aliases: &["antigravity", "gemini", "google"],
        name: "Antigravity",
        company: "Google",
        order: 2,
        served: false,
        auth: AuthKind::OAuth,
        builtin: Some(Builtin::Antigravity),
        host: Some("daily-cloudcode-pa.googleapis.com"),
        gateway_prefix: Some("/agy"),
        gateway_paths: &[],
        api_base: None,
        usage_path: None,
        hue: "purple",
        reset_policy: ResetPolicy::Cadence,
        parse_usage: None,
        parse_credits: None,
        family: None,
    },
    ProviderDescriptor {
        key: "openrouter",
        aliases: &[],
        name: "OpenRouter",
        company: "OpenRouter",
        order: 3,
        served: true,
        auth: AuthKind::ApiKey,
        builtin: None,
        host: Some("openrouter.ai"),
        gateway_prefix: Some("/openrouter/api"),
        gateway_paths: &["/v1/messages", "/v1/responses", "/v1/chat/completions", "/v1/models"],
        api_base: Some("https://openrouter.ai/api"),
        usage_path: Some("/v1/key"),
        hue: "teal",
        reset_policy: ResetPolicy::Cadence,
        parse_usage: Some(parse_openrouter_usage),
        parse_credits: Some(|_| Vec::new()),
        family: Some(openrouter_family),
    },
];

/// Look up a provider descriptor. Open keys from a newer build have `None`;
/// core code treats them as unknown API-key providers with no descriptor.
pub fn descriptor(key: &str) -> Option<&'static ProviderDescriptor> {
    DESCRIPTORS.iter().find(|d| d.key == key)
}

/// Every served provider, in display order.
pub fn served() -> Vec<Provider> {
    let mut out: Vec<Provider> = DESCRIPTORS.iter().filter(|d| d.served).map(|d| Provider(d.key)).collect();
    out.sort_by_key(Provider::order);
    out
}

/// Model family for an OpenAI-compatible aggregator: the normalized model
/// slug with its vendor prefix, so a model-scoped cooldown does not block
/// another model.
pub fn openrouter_family(model: &str) -> String {
    let m = model.trim().to_ascii_lowercase();
    let m = m.split('[').next().unwrap_or("").trim();
    let mut base = m.to_owned();
    // Strip a trailing date suffix ("-20250929") without touching vendor names.
    if let Some((rest, last)) = base.rsplit_once('-')
        && !rest.is_empty()
        && last.len() == 8
        && last.bytes().all(|b| b.is_ascii_digit())
    {
        base = rest.to_owned();
    }
    base
}

/// Parse an OpenRouter `GET /api/v1/key` response into blocking meters:
/// key/workspace budgets (`budgets[]` or `effective_budget`), the legacy
/// `limit`/`limit_remaining`/`limit_reset` fields, and the daily free-model
/// request cap. Unlimited keys report no blocking window.
pub fn parse_openrouter_usage(d: &Value) -> (Vec<Window>, Option<String>) {
    let data = d.get("data").filter(|v| v.is_object()).unwrap_or(d);
    let mut out: Vec<Window> = Vec::new();
    let t = now();
    let make_budget = |b: &Value| -> Option<Window> {
        let limit = b["limit_usd"].as_f64().filter(|&l| l > 0.0)?;
        let spend = b["spend_usd"].as_f64().or_else(|| b["remaining_usd"].as_f64().map(|r| (limit - r).max(0.0))).unwrap_or(0.0);
        let remaining = b["remaining_usd"].as_f64();
        let scope = b["scope"].as_str().unwrap_or("key");
        let interval = b["reset_interval"].as_str();
        let name = format!("budget:{}:{}", scope, interval.unwrap_or("total"));
        let used = if let Some(r) = remaining { ((limit - r) / limit * 100.0).clamp(0.0, 100.0 + 1.0) } else { (spend / limit * 100.0).clamp(0.0, 100.0 + 1.0) };
        let resets_at = b["resets_at"].as_str().and_then(iso_ts).or_else(|| interval.and_then(|i| next_reset(i, t)));
        Some(Window { name, label: budget_label(scope, interval), used, resets_at, models: Vec::new(), detail: format!("${:.2} of ${:.2}", spend, limit) })
    };
    if let Some(list) = data["budgets"].as_array() {
        for b in list {
            if let Some(w) = make_budget(b)
                && !out.iter().any(|o| o.name == w.name)
            {
                out.push(w);
            }
        }
    }
    if out.is_empty()
        && let Some(b) = data.get("effective_budget").filter(|v| v.is_object())
        && let Some(w) = make_budget(b)
    {
        out.push(w);
    }
    if out.is_empty()
        && let Some(limit) = data["limit"].as_f64().filter(|&l| l > 0.0)
    {
        let remaining = data["limit_remaining"].as_f64().unwrap_or(0.0);
        let used = ((limit - remaining) / limit * 100.0).clamp(0.0, 100.0 + 1.0);
        let reset = data["limit_reset"].as_str().filter(|r| !r.is_empty() && *r != "null");
        out.push(Window {
            name: "key_limit".into(),
            label: budget_label("key", reset),
            used,
            resets_at: reset.and_then(|r| next_reset(r, t)),
            models: Vec::new(),
            detail: format!("${:.2} of ${:.2}", (limit - remaining).max(0.0), limit),
        });
    }
    if let Some(free) = data.get("free_model_daily_requests").filter(|v| v.is_object())
        && let (Some(used), Some(limit)) = (free["used"].as_u64(), free["limit"].as_u64())
        && limit > 0
    {
        out.push(Window {
            name: "free_daily".into(),
            label: "Free models today".into(),
            used: (used as f64 / limit as f64 * 100.0).clamp(0.0, 100.0 + 1.0),
            resets_at: Some(next_utc_midnight(t)),
            models: Vec::new(),
            detail: format!("{used} / {limit} today"),
        });
    }
    let plan = data["is_free_tier"].as_bool().and_then(|free| free.then(|| "free".to_owned()));
    (out, plan)
}

fn budget_label(scope: &str, interval: Option<&str>) -> String {
    let period = match interval {
        Some("daily") => "Daily",
        Some("weekly") => "Weekly",
        Some("monthly") => "Monthly",
        _ => "Total",
    };
    match scope {
        "api_key" | "key_limit" | "key" => format!("{period} limit"),
        "workspace" => format!("{period} workspace"),
        "workspace_default_key" => format!("{period} workspace key"),
        "workspace_default_member" => format!("{period} workspace member"),
        "member" => format!("{period} member"),
        _ => format!("{period} budget"),
    }
}

fn iso_ts(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp())
}

fn next_utc_midnight(t: i64) -> i64 {
    (t / 86_400 + 1) * 86_400
}

fn next_reset(interval: &str, t: i64) -> Option<i64> {
    use chrono::{Datelike, TimeZone, Utc};
    let now = Utc.timestamp_opt(t, 0).single()?;
    match interval {
        "daily" => Some(next_utc_midnight(t)),
        "weekly" => {
            // Weeks start Monday in OpenRouter (and UTC).
            let days = now.weekday().num_days_from_monday() as i64;
            Some(next_utc_midnight(t + (7 - days - 1) * 86_400))
        }
        "monthly" => {
            let (y, m) = if now.month() == 12 { (now.year() + 1, 1) } else { (now.year(), now.month() + 1) };
            Utc.with_ymd_and_hms(y, m, 1, 0, 0, 0).single().map(|d| d.timestamp())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn provider_keys_are_open_and_parse_aliases() {
        assert_eq!(Provider::parse("claude-code"), Some(Provider::Claude));
        assert_eq!(Provider::parse("antigravity"), Some(Provider::Antigravity));
        assert_eq!(Provider::parse("openrouter"), Some(Provider::OpenRouter));
        assert_eq!(Provider::parse("nope"), None);
        // An open key from a newer build round-trips without a descriptor.
        let future = Provider::parse("future").unwrap_or_else(|| serde_json::from_str::<Provider>("\"future\"").unwrap());
        assert_eq!(serde_json::to_string(&future).unwrap(), "\"future\"");
        assert!(!future.is_served());
        assert_eq!(Provider::OpenRouter.auth(), AuthKind::ApiKey);
        assert_eq!(Provider::Claude.auth(), AuthKind::OAuth);
        assert_eq!(Provider::OpenRouter.family("Anthropic/Claude-Opus-4.5"), "anthropic/claude-opus-4.5");
    }

    #[test]
    fn openrouter_budgets_become_blocking_meters() {
        let d = json!({"data": {
            "label": "team-key",
            "budgets": [{
                "scope": "api_key", "limit_usd": 50.0, "spend_usd": 18.2, "remaining_usd": 31.8,
                "reset_interval": "monthly", "resets_at": "2027-01-01T00:00:00.000Z"
            }],
            "free_model_daily_requests": {"used": 12, "limit": 50, "remaining": 38},
            "is_free_tier": false
        }});
        let (ws, plan) = parse_openrouter_usage(&d);
        assert_eq!(plan, None);
        let budget = ws.iter().find(|w| w.name == "budget:api_key:monthly").unwrap();
        assert_eq!(budget.label, "Monthly limit");
        assert!((budget.used - 36.4).abs() < 0.01);
        assert_eq!(budget.resets_at, Some(1_798_761_600)); // 2027-01-01T00:00:00Z
        assert_eq!(budget.detail, "$18.20 of $50.00");
        let free = ws.iter().find(|w| w.name == "free_daily").unwrap();
        assert!((free.used - 24.0).abs() < 0.01);
        assert_eq!(free.detail, "12 / 50 today");
        assert!(free.resets_at.is_some());
    }

    #[test]
    fn openrouter_unlimited_key_has_no_blocking_window_and_legacy_limit_works() {
        let unlimited = json!({"data": {"limit": null, "usage_daily": 1.2}});
        assert!(parse_openrouter_usage(&unlimited).0.is_empty());
        let limited = json!({"data": {"limit": 100.0, "limit_remaining": 74.5, "limit_reset": "daily"}});
        let (ws, _) = parse_openrouter_usage(&limited);
        assert_eq!(ws.len(), 1);
        assert_eq!(ws[0].name, "key_limit");
        assert_eq!(ws[0].label, "Daily limit");
        assert!((ws[0].used - 25.5).abs() < 0.01);
        assert!(ws[0].resets_at.is_some());
    }
}
