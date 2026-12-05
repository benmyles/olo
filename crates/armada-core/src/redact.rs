//! Secret & PII redaction for `oa read` and durable event payloads.

/// Redact obvious secrets (API keys, bearer tokens, private key blocks) and
/// optionally email addresses before returning read output or persisting payloads.
pub fn redact_text(input: &str, redact_emails: bool) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_pem_key = false;
    for (idx, line) in input.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if line.contains("BEGIN") && line.contains("PRIVATE KEY") {
            in_pem_key = true;
            out.push_str("[REDACTED PRIVATE KEY]");
            continue;
        }
        if in_pem_key {
            if line.contains("END") && line.contains("PRIVATE KEY") {
                in_pem_key = false;
            }
            continue;
        }
        out.push_str(&redact_line(line, redact_emails));
    }
    out
}

fn redact_line(line: &str, redact_emails: bool) -> String {
    let mut result = String::with_capacity(line.len());
    let mut chars = line.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        let rest = &line[i..];
        if let Some(prefix) = secret_prefix(rest) {
            // Consume token characters after prefix.
            let token_end = rest[prefix.len()..].find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | ']' | '}')).map(|off| prefix.len() + off).unwrap_or(rest.len());
            if token_end > prefix.len() + 6 {
                result.push_str(prefix);
                result.push_str("[REDACTED]");
                let target = i + token_end;
                while let Some(&(next_i, _)) = chars.peek() {
                    if next_i >= target {
                        break;
                    }
                    chars.next();
                }
                continue;
            }
        }
        if redact_emails
            && is_email_start(line, i)
            && let Some(end) = match_email_end(rest)
        {
            result.push_str("[REDACTED_EMAIL]");
            let target = i + end;
            while let Some(&(next_i, _)) = chars.peek() {
                if next_i >= target {
                    break;
                }
                chars.next();
            }
            continue;
        }
        result.push(ch);
    }
    result
}

fn secret_prefix(s: &str) -> Option<&'static str> {
    const PREFIXES: &[&str] = &["sk-ant-", "sk-proj-", "sk-", "ghp_", "gho_", "ghu_", "ghs_", "github_pat_", "xoxb-", "xoxp-", "AIza", "AKIA", "Bearer "];
    PREFIXES.iter().copied().find(|p| s.starts_with(p))
}

fn is_email_start(line: &str, idx: usize) -> bool {
    let b = line.as_bytes()[idx];
    if !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-')) {
        return false;
    }
    if idx == 0 {
        return true;
    }
    let prev = line.as_bytes()[idx - 1];
    !(prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'.' | b'+' | b'-' | b'@' | b'/'))
}

fn match_email_end(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_' | b'%' | b'+' | b'-')) {
        i += 1;
    }
    if i == 0 || i >= bytes.len() || bytes[i] != b'@' {
        return None;
    }
    let at = i;
    i += 1;
    let domain_start = i;
    let mut dots = 0;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'-')) {
        if bytes[i] == b'.' {
            dots += 1;
        }
        i += 1;
    }
    // Trim trailing dot if sentence punctuation.
    while i > domain_start && bytes[i - 1] == b'.' {
        i -= 1;
        dots -= 1;
    }
    if dots >= 1 && i > at + 4 { Some(i) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secrets_private_keys_and_emails() {
        let src = "token=sk-ant-api03-abcdef1234567890 user alice@example.com\n-----BEGIN OPENSSH PRIVATE KEY-----\nabcdef\n-----END OPENSSH PRIVATE KEY-----\nok";
        let r = redact_text(src, true);
        assert!(r.contains("sk-ant-[REDACTED]"));
        assert!(!r.contains("abcdef1234567890"));
        assert!(r.contains("[REDACTED_EMAIL]"));
        assert!(!r.contains("alice@example.com"));
        assert!(r.contains("[REDACTED PRIVATE KEY]"));
        assert!(!r.contains("abcdef\n"));
        assert!(r.ends_with("ok"));
    }
}
