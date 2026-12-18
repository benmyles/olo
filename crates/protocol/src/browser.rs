//! Preferences for Browser. No setting grants access to a device.
//! The desktop's handler for links belongs to Default Apps.

use super::OmittedFlag;
use serde::{Deserialize, Serialize};

/// The providers every version of Browser knows. Add a new one to
/// [`Provider`] instead: a settings file naming a variant that an older
/// Olo lacks fails to parse there, and every setting goes back to its
/// default.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Search {
    #[default]
    DuckDuckGo,
    Google,
    Bing,
    Brave,
}

impl Search {
    pub const ALL: [Self; 4] = [Self::DuckDuckGo, Self::Google, Self::Bing, Self::Brave];

    pub fn name(self) -> &'static str {
        match self {
            Self::DuckDuckGo => "DuckDuckGo",
            Self::Google => "Google",
            Self::Bing => "Bing",
            Self::Brave => "Brave Search",
        }
    }

    fn address(self) -> &'static str {
        match self {
            Self::DuckDuckGo => "https://duckduckgo.com/?q=%s",
            Self::Google => "https://www.google.com/search?q=%s",
            Self::Bing => "https://www.bing.com/search?q=%s",
            Self::Brave => "https://search.brave.com/search?q=%s",
        }
    }
}

/// A search engine the person added.
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchEngine {
    /// Stays the same when the engine is renamed.
    pub id: String,
    pub name: String,
    /// A web address with `%s` where the search words go.
    pub address: String,
}

impl SearchEngine {
    /// The web site in its address, once the address can be searched with:
    /// `http` or `https`, a host, then `%s` somewhere after the host.
    pub fn host(&self) -> Option<&str> {
        let address = self.address.trim();
        let (scheme, rest) = address.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
            return None;
        }
        let (host, words) = rest.split_at(rest.find(['/', '?', '#'])?);
        let plain = !address.contains(|c: char| c.is_whitespace() || c.is_control() || c == '\\');
        (plain && !host.is_empty() && !host.contains(['%', '@']) && words.contains("%s")).then_some(host)
    }

    /// Its name, or its web site while it has none.
    pub fn title(&self) -> &str {
        let name = self.name.trim();
        if name.is_empty() { self.host().unwrap_or_default() } else { name }
    }
}

/// What Search in Browser uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider<'a> {
    Known(Search),
    Kagi,
    Custom(&'a SearchEngine),
}

impl<'a> Provider<'a> {
    pub fn name(self) -> &'a str {
        match self {
            Self::Known(search) => search.name(),
            Self::Kagi => "Kagi",
            Self::Custom(engine) => engine.title(),
        }
    }

    /// Where a search for `words` goes.
    pub fn url(self, words: &str) -> String {
        let address = match self {
            Self::Known(search) => search.address(),
            Self::Kagi => "https://kagi.com/search?q=%s",
            Self::Custom(engine) => engine.address.trim(),
        };
        // `%20` for a space reads the same in a path and in a query.
        let mut escaped = String::with_capacity(words.len());
        for byte in words.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => escaped.push(byte.into()),
                _ => escaped.push_str(&format!("%{byte:02X}")),
            }
        }
        address.replace("%s", &escaped)
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sleep {
    OneMinute,
    #[default]
    FiveMinutes,
    FifteenMinutes,
}

impl Sleep {
    pub const ALL: [Self; 3] = [Self::OneMinute, Self::FiveMinutes, Self::FifteenMinutes];

    pub fn minutes(self) -> u64 {
        match self {
            Self::OneMinute => 1,
            Self::FiveMinutes => 5,
            Self::FifteenMinutes => 15,
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Blocks {
    pub camera: bool,
    pub microphone: bool,
    pub location: bool,
    pub notifications: bool,
    pub clipboard: bool,
    pub display: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserSettings {
    /// What an older Olo searches with, and what Browser uses when
    /// `search_engine` names nothing it can use. Read [`Self::provider`].
    pub search: Search,
    /// `kagi` or the id of one of `search_engines`. Empty means `search`.
    /// Older clients omit it and `search_engines`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_engine: Option<String>,
    /// The search engines the person added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_engines: Option<Vec<SearchEngine>>,
    pub local_suggestions: bool,
    pub sleep: Sleep,
    pub release_sleepers: bool,
    /// Zero means Automatic. Older clients send no page limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_limit_mib: Option<u32>,
    /// Darken pages that have no dark style when Olo uses its dark theme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_dark: Option<bool>,
    pub visits: bool,
    pub accounts: bool,
    pub save_logins: bool,
    pub blocks: Blocks,
    pub show_downloads: bool,
    pub download_notifications: bool,
    #[serde(skip)]
    #[doc(hidden)]
    pub omitted: OmittedFlag,
}

impl Default for BrowserSettings {
    fn default() -> Self {
        Self {
            search: Search::default(),
            search_engine: Some(String::new()),
            search_engines: Some(Vec::new()),
            local_suggestions: true,
            sleep: Sleep::default(),
            release_sleepers: true,
            page_limit_mib: Some(0),
            auto_dark: Some(true),
            visits: true,
            accounts: true,
            save_logins: true,
            blocks: Blocks::default(),
            show_downloads: false,
            download_notifications: true,
            omitted: OmittedFlag(false),
        }
    }
}

impl BrowserSettings {
    const KAGI: &str = "kagi";

    pub(crate) fn omitted() -> Self {
        Self { omitted: OmittedFlag(true), ..Self::default() }
    }

    pub fn engines(&self) -> &[SearchEngine] {
        self.search_engines.as_deref().unwrap_or_default()
    }

    /// What Search uses now. An engine whose address isn't finished
    /// leaves Search with the last provider chosen from `Search`.
    pub fn provider(&self) -> Provider<'_> {
        match self.search_engine.as_deref().unwrap_or_default() {
            "" => Provider::Known(self.search),
            Self::KAGI => Provider::Kagi,
            id => self.engines().iter().find(|e| e.id == id && e.host().is_some()).map_or(Provider::Known(self.search), Provider::Custom),
        }
    }

    /// Every provider that can be chosen, the person's own last.
    pub fn providers(&self) -> impl Iterator<Item = Provider<'_>> {
        let own = self.engines().iter().filter(|e| e.host().is_some()).map(Provider::Custom);
        Search::ALL.into_iter().map(Provider::Known).chain([Provider::Kagi]).chain(own)
    }

    pub fn choose(&mut self, provider: Provider<'_>) {
        self.search_engine = Some(match provider {
            Provider::Known(search) => {
                self.search = search;
                String::new()
            }
            Provider::Kagi => Self::KAGI.to_owned(),
            Provider::Custom(engine) => engine.id.clone(),
        });
    }

    /// Take from `current` what an older client's save left out. Its
    /// panel lists only `Search`: a change there is a choice of provider.
    pub fn keep_omitted_search(&mut self, current: &Self) {
        if self.search_engine.is_none() {
            self.search_engine = if self.search == current.search { current.search_engine.clone() } else { Some(String::new()) };
        }
        if self.search_engines.is_none() {
            self.search_engines.clone_from(&current.search_engines);
        }
    }
}

/// Browser and Preferences use the same ceiling. Only the engine group
/// can be stopped by the kernel, so leave room to display and reload a page.
#[derive(Clone, Copy, Debug)]
pub struct MemoryLimits {
    pub browser_bytes: u64,
    pub page_mib: u32,
    pub maximum_mib: u32,
}

impl MemoryLimits {
    pub const UI_BYTES: u64 = 96 << 20;
    pub const RECOVERY_BYTES: u64 = 64 << 20;

    /// The ceiling includes any tighter limit on the login session.
    pub fn new(ceiling_bytes: u64, choice_mib: Option<u32>) -> Self {
        let browser_bytes = (ceiling_bytes / 2).min(32 << 30);
        let content_mib = browser_bytes.saturating_sub(Self::UI_BYTES + Self::RECOVERY_BYTES) >> 20;
        let maximum_mib = (content_mib * 3 / 4).clamp(96, 16 * 1024) as u32;
        let automatic = ((browser_bytes / 2) >> 20).min(8 * 1024) as u32;
        let page_mib = choice_mib.filter(|&mib| mib != 0).unwrap_or(automatic).clamp(96, maximum_mib);
        Self { browser_bytes, page_mib, maximum_mib }
    }

    /// Browser holds a lock on this display's reading until it exits.
    pub fn path() -> std::path::PathBuf {
        olo_xdg::state_runtime_dir().join(format!("browser-{}.limit", olo_xdg::display_name()))
    }

    pub fn display(mib: u32, decimal: fn(f64) -> String) -> String {
        if mib < 1024 {
            format!("{mib} MiB")
        } else if mib.is_multiple_of(1024) {
            format!("{} GiB", mib / 1024)
        } else {
            format!("{} GiB", decimal(f64::from(mib) / 1024.))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(address: &str) -> SearchEngine {
        SearchEngine { id: "1".into(), name: String::new(), address: address.into() }
    }

    #[test]
    fn search_words_stay_inside_the_address() {
        let words = "c++ & café/#1?";
        let escaped = "c%2B%2B%20%26%20caf%C3%A9%2F%231%3F";
        assert_eq!(Provider::Kagi.url(words), format!("https://kagi.com/search?q={escaped}"));
        assert_eq!(Provider::Known(Search::DuckDuckGo).url(words), format!("https://duckduckgo.com/?q={escaped}"));
        assert_eq!(Provider::Custom(&engine(" https://docs.rs/find/%s?again=%s ")).url(words), format!("https://docs.rs/find/{escaped}?again={escaped}"));
    }

    #[test]
    fn an_unusable_engine_leaves_search_with_the_last_known_provider() {
        let mut b = BrowserSettings { search: Search::Brave, search_engine: Some("1".into()), ..Default::default() };
        assert_eq!(b.provider(), Provider::Known(Search::Brave), "an engine that was removed");
        for bad in [
            "",
            "example.org/?q=%s",
            "https://example.org/?q=",
            "https://%s.example.org/",
            "https://?q=%s",
            "javascript://x/%s",
            "file:///%s",
            "https://example.org/a b?q=%s",
            "https://bank.example@example.org/?q=%s",
        ] {
            b.search_engines = Some(vec![engine(bad)]);
            assert_eq!(b.provider(), Provider::Known(Search::Brave), "{bad}");
            assert_eq!(b.providers().count(), Search::ALL.len() + 1, "{bad}");
        }
        for (good, host) in [("http://localhost:8888/search?q=%s", "localhost:8888"), ("HTTPS://example.org?q=%s", "example.org")] {
            b.search_engines = Some(vec![engine(good)]);
            assert_eq!(b.provider().name(), host);
        }
    }

    #[test]
    fn automatic_and_saved_page_limits_leave_room_for_other_apps() {
        for (ram, browser, page) in [(4, 2, 1), (8, 4, 2), (16, 8, 4), (32, 16, 8), (64, 32, 8), (256, 32, 8)] {
            for choice in [None, BrowserSettings::default().page_limit_mib] {
                let limits = MemoryLimits::new(ram << 30, choice);
                assert_eq!(limits.browser_bytes, browser << 30);
                assert_eq!(limits.page_mib, page * 1024);
            }
        }
        // A saved choice from a larger computer follows the new ceiling.
        let choice = Some(16 * 1024);
        assert_eq!(MemoryLimits::new(64 << 30, choice).page_mib, 16 * 1024);
        assert_eq!(MemoryLimits::new(16 << 30, choice).page_mib, 6024);
        assert_eq!(MemoryLimits::new(16 << 30, Some(512)).page_mib, 512);
    }
}
