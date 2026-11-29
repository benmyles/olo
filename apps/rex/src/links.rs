//! The links of a terminal's text: an address a program named for its
//! text (OSC 8), addresses and paths found in it, each found whole
//! over the rows it lies on ([`hover`]); and where an address of this
//! computer's own on a far host leads ([`parse_localhost_url`]).

use std::sync::OnceLock;

use regex::Regex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    Url(String),
    FilePath { path: String, line: Option<u32>, col: Option<u32> },
}

/// A link under the pointer: its cells (viewport row, column), which
/// are underlined while the key that opens it is held, and where it
/// goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hover {
    pub cells: Vec<(u32, u16)>,
    pub target: LinkTarget,
    /// A program named the address for this text (OSC 8): the text
    /// doesn't say where it goes, so a tip does.
    pub named: bool,
}

/// An address with a scheme of its own (`vscode://…`, `olo://…`, `file:/…`):
/// the kit's finder takes the web's and mail's.
fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)\b(?:[a-z][a-z0-9+.-]{1,15}://|file:/)[^\s<>"'`\)\]\}]+"#).unwrap())
}

fn file_path_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?:^|[\s(\['"])((?:/|~\/|\.\.?\/)[\w./@+-]+(?::(\d+)(?::(\d+))?)?)"#).unwrap())
}

/// The link at character `at` of `text`: an address (the kit's finder:
/// a full stop or a bracket after it isn't part of it), one with a
/// scheme of its own, or a path on the host (`/…`, `~/…`, `./…`, with
/// `:line[:column]`). Its characters' range, and where it goes.
fn found(text: &str, at: usize) -> Option<(std::ops::Range<usize>, LinkTarget)> {
    let chars = |bytes: std::ops::Range<usize>| text[..bytes.start].chars().count()..text[..bytes.end].chars().count();
    for link in olo_kit::links::find(text) {
        let range = chars(link.range.clone());
        if range.contains(&at) && link.kind != olo_kit::links::Kind::Phone {
            return Some((range, LinkTarget::Url(link.target)));
        }
    }
    for m in url_regex().find_iter(text) {
        let trimmed = m.as_str().trim_end_matches(['.', ',', ';', ':', '!', '?']);
        let range = chars(m.start()..m.start() + trimmed.len());
        if range.contains(&at) {
            return Some((range, LinkTarget::Url(trimmed.to_owned())));
        }
    }
    for cap in file_path_regex().captures_iter(text) {
        let Some(m) = cap.get(1) else { continue };
        let range = chars(m.range());
        if range.contains(&at) {
            let line = cap.get(2).and_then(|v| v.as_str().parse::<u32>().ok());
            let col = cap.get(3).and_then(|v| v.as_str().parse::<u32>().ok());
            let path = m.as_str().split(':').next().unwrap_or(m.as_str()).to_owned();
            return Some((range, LinkTarget::FilePath { path, line, col }));
        }
    }
    None
}

/// The link under the pointer at (`row`, `col`) of a terminal's view.
/// `rows`: its rows from the top, each a character for every column
/// (`'\0'` for the second half of a wide one) and whether the row is
/// wrapped onto the next; `osc8`: the address a program gave a cell
/// (OSC 8), if it gave one.
///
/// Found as Terminal finds them: an address a program named for its
/// text, over every cell of that address around the pointer; else in
/// the text, on the whole line (one line of the program's may lie over
/// several rows), and a word a program broke over rows itself put
/// together again (`olo_kit::links::broken`: Claude Code's long
/// addresses, the rest indented on the next rows). A click on the last
/// row's half of an address opens the address, not that half.
pub fn hover(rows: &[(Vec<char>, bool)], row: usize, col: usize, osc8: &dyn Fn(usize, usize) -> Option<String>) -> Option<Hover> {
    let line = rows.get(row)?;
    // The program's line the row is of: the rows wrapped into it.
    let first = (0..row).rev().take_while(|&r| rows[r].1).last().unwrap_or(row);
    let last = (row..rows.len()).find(|&r| !rows[r].1).unwrap_or(rows.len() - 1);
    if let Some(uri) = osc8(row, col) {
        // Every cell of that address on the line, joined to the one
        // under the pointer.
        let cells: Vec<(usize, usize)> = (first..=last).flat_map(|r| (0..rows[r].0.len()).map(move |c| (r, c))).collect();
        let here = cells.iter().position(|&at| at == (row, col))?;
        let same = |&(r, c): &(usize, usize)| osc8(r, c).as_deref() == Some(uri.as_str());
        let from = (0..here).rev().take_while(|&i| same(&cells[i])).last().unwrap_or(here);
        let to = (here..cells.len()).take_while(|&i| same(&cells[i])).last().unwrap_or(here);
        return Some(Hover { cells: cells[from..=to].iter().map(|&(r, c)| (r as u32, c as u16)).collect(), target: LinkTarget::Url(uri), named: true });
    }
    if line.0.get(col).is_none_or(|c| *c == ' ' || *c == '\0') {
        return None;
    }
    // A word a program broke over rows.
    let chars: Vec<Vec<char>> = rows.iter().map(|r| r.0.clone()).collect();
    let cols = line.0.len();
    if let Some((joined, at, cells)) = olo_kit::links::broken(&chars, row, col, cols)
        && let Some((range, target)) = found(&joined, at)
        && cells[range.start].0 != cells[range.end - 1].0
    {
        return Some(Hover { cells: cells[range].iter().map(|&(r, c)| (r as u32, c as u16)).collect(), target, named: false });
    }
    // The line, over its rows (the second halves of wide characters
    // aren't text).
    let (mut text, mut cells, mut at) = (String::new(), Vec::new(), None);
    for r in first..=last {
        for (c, ch) in rows[r].0.iter().enumerate().filter(|(_, ch)| **ch != '\0') {
            if (r, c) == (row, col) {
                at = Some(cells.len());
            }
            text.push(*ch);
            cells.push((r as u32, c as u16));
        }
    }
    let (range, target) = found(&text, at?)?;
    Some(Hover { cells: cells[range].to_vec(), target, named: false })
}

/// Parse `http://localhost:<port>...` or `http://127.0.0.1:<port>...` to extract `(host, port)`
/// for automatic remote localhost tunneling!
pub fn parse_localhost_url(url: &str) -> Option<(String, u16, String)> {
    let lower = url.to_ascii_lowercase();
    let (scheme, rest) = if lower.starts_with("http://") {
        ("http", &url[7..])
    } else if lower.starts_with("https://") {
        ("https", &url[8..])
    } else {
        return None;
    };
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let (host, port_s) = authority.rsplit_once(':')?;
    let host_clean = host.trim_matches(['[', ']']);
    if !matches!(host_clean, "localhost" | "127.0.0.1" | "::1" | "0.0.0.0") {
        return None;
    }
    let port: u16 = port_s.parse().ok()?;
    let target_host = if host_clean == "0.0.0.0" { "127.0.0.1" } else { host_clean };
    // (Here, the page is at the name it was given: `localhost` stays
    // `localhost`, as its cookies and the address a sign-in sends the
    // browser back to name it; the forward listens on 127.0.0.1, which
    // a browser reaches by either. ::1 and 0.0.0.0, not listened on
    // here, become `localhost`.)
    let here = if host_clean == "127.0.0.1" { "127.0.0.1" } else { "localhost" };
    Some((target_host.to_owned(), port, format!("{scheme}://{here}:{{PORT}}{path_and_query}")))
}

/// True when `raw` starts with the `file:` scheme (case-insensitive).
pub fn is_file_url(raw: &str) -> bool {
    raw.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:"))
}

/// Validate a non-empty RFC 8089 / RFC 3986 file URI host authority: accepts
/// bracketed IPv6 literals or strict reg-name syntax (ASCII unreserved,
/// sub-delims, and exact two-hex-digit `%XX` escapes), rejecting dot-only
/// names (`.`, `..`), userinfo (`@`), ports (`:` outside `[…]`), illegal
/// characters (`|`, whitespace, controls), and malformed `%` escapes.
fn is_valid_file_authority(auth: &str) -> bool {
    if auth.is_empty() {
        return true;
    }
    if let Some(inner) = auth.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return inner.parse::<std::net::Ipv6Addr>().is_ok();
    }
    let b = auth.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let ch = b[i];
        if ch == b'%' {
            if i + 2 >= b.len() || !b[i + 1].is_ascii_hexdigit() || !b[i + 2].is_ascii_hexdigit() {
                return false;
            }
            i += 3;
            continue;
        }
        let ok = ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'.' | b'_' | b'~' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=');
        if !ok {
            return false;
        }
        i += 1;
    }
    let norm = auth.strip_suffix('.').unwrap_or(auth);
    !norm.is_empty() && !norm.bytes().all(|c| c == b'.')
}

/// Parse an RFC 8089 `file:` URI (`file:///path`, `file://host/path`, or
/// minimal single-slash `file:/path`), stripping `?query`/`#fragment` before
/// strict percent-decoding and rejecting malformed authorities, invalid `%`
/// escapes, NUL bytes, non-UTF-8 sequences, or non-absolute paths. Returns
/// `(authority, decoded_abs_path)`.
pub fn parse_file_url(raw: &str) -> Option<(&str, String)> {
    if !is_file_url(raw) {
        return None;
    }
    let rest = &raw[5..];
    let (authority, path_and_tail) = if let Some(after) = rest.strip_prefix("//") {
        if after.starts_with('/') {
            ("", after)
        } else {
            let slash = after.find('/')?;
            let auth = &after[..slash];
            if !is_valid_file_authority(auth) {
                return None;
            }
            (auth, &after[slash..])
        }
    } else if rest.starts_with('/') {
        ("", rest)
    } else {
        return None;
    };
    let path_encoded = match path_and_tail.find(['?', '#']) {
        Some(i) => &path_and_tail[..i],
        None => path_and_tail,
    };
    let bytes = percent_decode_bytes_strict(path_encoded)?;
    if bytes.is_empty() || bytes[0] != b'/' || bytes.contains(&0) {
        return None;
    }
    let path = String::from_utf8(bytes).ok()?;
    Some((authority, path))
}

/// Whether a `file:` URI authority refers to this local desktop (empty,
/// `localhost`, or this machine's hostname, with at most one optional trailing
/// DNS root dot).
pub fn is_local_hostname(authority: &str) -> bool {
    if authority.is_empty() {
        return true;
    }
    if !is_valid_file_authority(authority) {
        return false;
    }
    let a = authority.strip_suffix('.').unwrap_or(authority);
    if a.is_empty() {
        return false;
    }
    if a.eq_ignore_ascii_case("localhost") {
        return true;
    }
    local_hostname().is_some_and(|h| a.eq_ignore_ascii_case(h.strip_suffix('.').unwrap_or(&h)))
}

/// Whether a `file:` URI authority refers to a remote Rex host identified by
/// `known_names` (its SSH hostname, short hostname, label, or key). Empty
/// authority and `localhost` always refer to the pane's own host.
pub fn authority_matches_host(authority: &str, known_names: &[&str]) -> bool {
    if authority.is_empty() {
        return true;
    }
    if !is_valid_file_authority(authority) {
        return false;
    }
    let a = authority.strip_suffix('.').unwrap_or(authority);
    if a.is_empty() {
        return false;
    }
    if a.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Some(ip6) = a.strip_prefix('[').and_then(|s| s.strip_suffix(']')).and_then(|s| s.parse::<std::net::Ipv6Addr>().ok()) {
        return known_names.iter().any(|name| {
            let n = name.trim();
            let n = n.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(n);
            n.parse::<std::net::Ipv6Addr>().is_ok_and(|k| k == ip6)
        });
    }
    if let Ok(ip4) = a.parse::<std::net::Ipv4Addr>() {
        return known_names.iter().any(|name| name.trim().parse::<std::net::Ipv4Addr>().is_ok_and(|k| k == ip4));
    }
    known_names.iter().any(|name| {
        let n = name.trim();
        let n = n.strip_suffix('.').unwrap_or(n);
        !n.is_empty() && a.eq_ignore_ascii_case(n)
    })
}

/// Normalize an explicit remote absolute filesystem path for `RexPath::new`,
/// rejecting any path that starts with raw `/~` / `/~/` or normalizes to `/~`
/// / `/~/…` (which `rex://HOST/~/…` reserves for `$HOME` rather than a literal
/// root-level `~` directory). Preserves exact trailing spaces and newlines.
pub fn canonical_remote_abs_for_rex(path: &str) -> Option<String> {
    if !path.starts_with('/') || path == "/~" || path.starts_with("/~/") {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if parts.first().copied() == Some("~") {
        return None;
    }
    if parts.is_empty() { Some("/".to_owned()) } else { Some(format!("/{}", parts.join("/"))) }
}

fn local_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is valid writable memory of length `buf.len()`.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return None;
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let s = std::str::from_utf8(&buf[..len]).ok()?.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

/// What the Cmd+hover tooltip displays for an OSC 8 link in a pane: remote
/// `file:` URIs that target this pane's host are shown as canonical
/// `rex://HOST/PATH` so the user sees the remote host they open on. Foreign
/// host authorities or unrepresentable paths keep the raw URL untouched.
pub fn pane_link_tip(is_local: bool, host_authority: Option<&str>, known_names: &[&str], url: &str) -> String {
    if !is_local
        && let Some(auth) = host_authority.filter(|a| !a.is_empty())
        && let Some((file_auth, path)) = parse_file_url(url)
        && authority_matches_host(file_auth, known_names)
        && let Some(canon) = canonical_remote_abs_for_rex(&path)
    {
        return olo_kit_base::tracker::RexPath::new(auth, &canon).to_uri();
    }
    url.to_owned()
}

fn percent_decode_bytes_strict(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if i + 2 >= b.len() || !b[i + 1].is_ascii_hexdigit() || !b[i + 2].is_ascii_hexdigit() {
                return None;
            }
            let hi = (b[i + 1] as char).to_digit(16)? as u8;
            let lo = (b[i + 2] as char).to_digit(16)? as u8;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(lines: &[(&str, bool)], cols: usize) -> Vec<(Vec<char>, bool)> {
        lines.iter().map(|(l, wrap)| (l.chars().chain(std::iter::repeat(' ')).take(cols).collect(), *wrap)).collect()
    }

    fn url(h: &Hover) -> &str {
        match &h.target {
            LinkTarget::Url(u) => u,
            LinkTarget::FilePath { path, .. } => path,
        }
    }

    /// A page of a host's own is opened here at the name it was given
    /// (a cookie for localhost isn't one for 127.0.0.1), at the port its
    /// forward has here.
    #[test]
    fn a_hosts_page_keeps_its_name_here() {
        let at = |url: &str| parse_localhost_url(url).map(|(host, port, tmpl)| (host, port, tmpl.replace("{PORT}", "5173")));
        assert_eq!(at("http://localhost:5173/sign-in?next=/"), Some(("localhost".into(), 5173, "http://localhost:5173/sign-in?next=/".into())));
        assert_eq!(at("http://127.0.0.1:8000/a"), Some(("127.0.0.1".into(), 8000, "http://127.0.0.1:5173/a".into())));
        assert_eq!(at("http://0.0.0.0:3000"), Some(("127.0.0.1".into(), 3000, "http://localhost:5173".into())));
        assert_eq!(at("https://[::1]:9000/x"), Some(("::1".into(), 9000, "https://localhost:5173/x".into())));
        assert_eq!(at("http://example.com:80/"), None);
    }

    #[test]
    fn an_address_is_found_whole_wherever_it_is_pointed_at() {
        let none = |_: usize, _: usize| None;
        // On one row: the address without the full stop after it.
        let one = rows(&[("see https://example.com/a(b)c. ok", false)], 40);
        let h = hover(&one, 0, 8, &none).unwrap();
        assert!(!h.named);
        assert_eq!(url(&h), "https://example.com/a(b)c");
        assert_eq!((h.cells.first(), h.cells.last(), h.cells.len()), (Some(&(0, 4)), Some(&(0, 28)), 25));
        assert!(hover(&one, 0, 1, &none).is_none(), "a word isn't one");
        assert!(hover(&one, 0, 3, &none).is_none(), "nor a space");
        // A line of the program's wrapped by the terminal over two
        // rows: the whole address from either row.
        let wrapped = rows(&[("open https://example.com/a/very/long/pa", true), ("th/to/a/page?q=1 now", false)], 39);
        for (r, c) in [(0, 10), (1, 3)] {
            let h = hover(&wrapped, r, c, &none).unwrap();
            assert_eq!(url(&h), "https://example.com/a/very/long/path/to/a/page?q=1");
            assert_eq!((h.cells[0], *h.cells.last().unwrap()), ((0, 5), (1, 15)));
        }
        assert!(hover(&wrapped, 1, 18, &none).is_none());
        // A word the program broke over rows itself (Claude Code's way).
        let broken = rows(&[("⏺ See https://github.com/anthropics/claude-", false), ("  code/issues/1234?q=a and more.", false)], 44);
        for (r, c) in [(0, 10), (1, 4)] {
            let h = hover(&broken, r, c, &none).unwrap();
            assert_eq!(url(&h), "https://github.com/anthropics/claude-code/issues/1234?q=a");
            assert_eq!((h.cells[0], *h.cells.last().unwrap()), ((0, 6), (1, 21)));
        }
        // A scheme of its own, and a path on the host with its line.
        let other = rows(&[("vscode://file/x.rs:3 and ./src/main.rs:12:5 ok", false)], 60);
        assert_eq!(url(&hover(&other, 0, 3, &none).unwrap()), "vscode://file/x.rs:3");
        assert_eq!(hover(&other, 0, 30, &none).unwrap().target, LinkTarget::FilePath { path: "./src/main.rs".into(), line: Some(12), col: Some(5) });
        // A telephone number in a log isn't one here.
        assert!(hover(&rows(&[("call +1 650-555-0100 now", false)], 40), 0, 10, &none).is_none());
    }

    #[test]
    fn an_address_a_program_named_covers_its_cells_and_no_more() {
        // "docs" (columns 4 to 7) and "home" (9 to 12) are two links
        // side by side; the first goes on over the wrap.
        let view = rows(&[("see docs home and mo", true), ("re", false)], 20);
        let osc8 = |r: usize, c: usize| match (r, c) {
            (0, 4..=7) => Some("https://docs.example".to_owned()),
            (0, 9..=12) => Some("https://home.example".to_owned()),
            (0, 18..=19) | (1, 0..=1) => Some("https://more.example".to_owned()),
            _ => None,
        };
        let h = hover(&view, 0, 5, &osc8).unwrap();
        assert!(h.named, "its text doesn't say where it goes");
        assert_eq!((url(&h), h.cells.clone()), ("https://docs.example", vec![(0, 4), (0, 5), (0, 6), (0, 7)]));
        assert_eq!(url(&hover(&view, 0, 10, &osc8).unwrap()), "https://home.example");
        let h = hover(&view, 1, 1, &osc8).unwrap();
        assert_eq!((url(&h), h.cells.clone()), ("https://more.example", vec![(0, 18), (0, 19), (1, 0), (1, 1)]));
        assert!(hover(&view, 0, 1, &osc8).is_none());
    }

    #[test]
    fn file_urls_parse_rfc8089_and_format_remote_tips() {
        // Claude Code OSC 8 file URI on a remote host (triple-slash and minimal single-slash).
        assert_eq!(parse_file_url("file:///var/tmp/olo-agents/opus-mail/search-light-1.png"), Some(("", "/var/tmp/olo-agents/opus-mail/search-light-1.png".into())));
        assert_eq!(parse_file_url("file:/var/tmp/olo-agents/opus-mail/search-light-1.png"), Some(("", "/var/tmp/olo-agents/opus-mail/search-light-1.png".into())));
        // Host authority (e.g. `ls --hyperlink` or VTE OSC 8), uppercase scheme, percent encoding, trailing space, query/fragment.
        assert_eq!(parse_file_url("FILE://build-box/var/tmp/my%20shot%231.png?v=2#L10"), Some(("build-box", "/var/tmp/my shot#1.png".into())));
        assert_eq!(parse_file_url("file:///var/tmp/report%20"), Some(("", "/var/tmp/report ".into())));
        assert_eq!(parse_file_url("file://localhost/home/dev/caf%C3%A9.txt"), Some(("localhost", "/home/dev/café.txt".into())));
        // Malformed, relative, dot-only, userinfo/port, invalid-%-escape, or NUL file URIs are rejected.
        for bad in [
            "file://",
            "file:relative.png",
            "file://host-only",
            "file://./var/tmp/a.png",
            "file://../var/tmp/a.png",
            "file://user@build-box/var/tmp/a.png",
            "file://build-box:22/var/tmp/a.png",
            "file://build%2G/var/tmp/a.png",
            "file://build|pipe/var/tmp/a.png",
            "file://host\0bad/var/tmp/a.png",
            "file:///var/tmp/bad%00.png",
            "file:///var/tmp/bad%2G.png",
            "file:///var/tmp/delta%+0.png",
            "file:///var/tmp/gain%+1.png",
            "file:///var/tmp/trunc%",
            "https://example.com/a",
        ] {
            assert_eq!(parse_file_url(bad), None, "expected None for {bad}");
        }

        // Plain-text single-slash `file:/…` reaches the link finder without OSC 8.
        let line = "see file:/srv/report.pdf here";
        assert_eq!(found(line, 6).map(|(_, t)| t), Some(LinkTarget::Url("file:/srv/report.pdf".into())));

        // Local hostname check accepts empty and localhost (with at most one dot), rejects dot-only and unrelated hosts.
        assert!(is_local_hostname(""));
        assert!(is_local_hostname("localhost"));
        assert!(is_local_hostname("LOCALHOST."));
        assert!(!is_local_hostname("localhost.."));
        assert!(!is_local_hostname("."));
        assert!(!is_local_hostname(".."));
        assert!(!is_local_hostname("definitely-not-this-desktop.invalid"));

        // Remote host authority matching accepts empty, localhost, known aliases, and bracketed IPv6 literals.
        assert!(authority_matches_host("", &["build-a"]));
        assert!(authority_matches_host("localhost", &["build-a"]));
        assert!(authority_matches_host("build-a", &["build-a", "build-a.example.com"]));
        assert!(authority_matches_host("BUILD-A.", &["build-a"]));
        assert!(authority_matches_host("[fd7a::1]", &["fd7a::1"]));
        assert!(authority_matches_host("[FD7A:0::1]", &["fd7a::1"]));
        assert!(!authority_matches_host("[fd7a::2]", &["fd7a::1"]));
        assert!(!authority_matches_host("build-b", &["build-a", "build-a.example.com"]));
        assert!(!authority_matches_host(".", &["build-a"]));

        // Literal root `/~`, `/~/…`, `/~/../…`, `/~/..`, and normalized `/tmp/../~` are rejected;
        // exact trailing spaces and newlines on normal paths are preserved.
        for bad_abs in ["/~", "/~/notes", "/~/../etc/hosts", "/~/..", "/tmp/../~/notes", "/tmp/../~"] {
            assert_eq!(canonical_remote_abs_for_rex(bad_abs), None, "expected None for {bad_abs}");
        }
        assert_eq!(canonical_remote_abs_for_rex("/var/tmp/~backup"), Some("/var/tmp/~backup".into()));
        assert_eq!(canonical_remote_abs_for_rex("/var/tmp/report "), Some("/var/tmp/report ".into()));
        assert_eq!(canonical_remote_abs_for_rex("/var/tmp/report\n"), Some("/var/tmp/report\n".into()));

        // Remote OSC 8 file: tooltip displays canonical rex://HOST/PATH (preserving trailing space & newline) only for same host.
        assert_eq!(pane_link_tip(false, Some("build-a"), &["build-a"], "file:///var/tmp/report%20"), "rex://build-a/var/tmp/report%20");
        assert_eq!(pane_link_tip(false, Some("build-a"), &["build-a"], "file:///var/tmp/report%0A"), "rex://build-a/var/tmp/report%0A");
        assert_eq!(pane_link_tip(false, Some("build-a"), &["build-a"], "file:/var/tmp/shot.png"), "rex://build-a/var/tmp/shot.png");
        assert_eq!(pane_link_tip(false, Some("build-a"), &["build-a"], "file://build-a/var/tmp/shot.png#L3"), "rex://build-a/var/tmp/shot.png");
        assert_eq!(pane_link_tip(false, Some("gpu"), &["fd7a::1"], "file://[FD7A:0::1]/var/tmp/shot.png"), "rex://gpu/var/tmp/shot.png");
        // Foreign host authority or unrepresentable /~ (including /~/../etc/hosts) is NOT rewritten to build-a.
        assert_eq!(pane_link_tip(false, Some("build-a"), &["build-a"], "file://build-b/srv/report.pdf"), "file://build-b/srv/report.pdf");
        assert_eq!(pane_link_tip(false, Some("build-a"), &["build-a"], "file:///~/notes"), "file:///~/notes");
        assert_eq!(pane_link_tip(false, Some("build-a"), &["build-a"], "file:///~/../etc/hosts"), "file:///~/../etc/hosts");
        assert_eq!(pane_link_tip(false, Some("build-a"), &["build-a"], "file:///~%0A"), "rex://build-a/~%0A");
        // Non-file links and local links keep their URL as-is.
        assert_eq!(pane_link_tip(false, Some("build-a"), &["build-a"], "https://example.com"), "https://example.com");
        assert_eq!(pane_link_tip(true, None, &[], "file:///tmp/a.png"), "file:///tmp/a.png");
    }
}
