//! Redaction for log lines, audit details and user-facing error messages.
//!
//! Secrets must never reach `crafthost.log`, `audit.jsonl`, exported audit
//! files or web API error bodies. Home folder paths are shortened so a log line
//! cannot reveal the local account name. The scanner is deliberately simple
//! and has no third-party dependency: it looks for secret-like keys, known
//! token shapes, Argon2 hashes and common home-folder prefixes.

/// Masks secrets and home folder user names in `input`.
pub fn text(input: &str) -> String {
    let home = redact_home_paths(input);
    let pairs = redact_pairs(&home);
    redact_standalone(&pairs)
}

fn redact_home_paths(input: &str) -> String {
    const PATTERNS: [(&str, bool); 7] = [
        ("c:\\documents and settings\\", false),
        ("c:/documents and settings/", false),
        ("c:\\users\\", false),
        ("c:/users/", false),
        ("\\users\\", true),
        ("/users/", false),
        ("/home/", false),
    ];
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut index = 0;
    while index < bytes.len() {
        let mut matched = None;
        for (pattern, backslash_users) in PATTERNS {
            if input
                .get(index..index + pattern.len())
                .is_some_and(|slice| slice.eq_ignore_ascii_case(pattern))
            {
                let mut start = index;
                if backslash_users
                    && index >= 2
                    && bytes[index - 1] == b':'
                    && bytes[index - 2].is_ascii_alphabetic()
                {
                    start = index - 2;
                }
                matched = Some((start, index + pattern.len()));
                break;
            }
        }
        let Some((start, marker_end)) = matched else {
            let ch = input[index..].chars().next().unwrap_or(' ');
            out.push(ch);
            index += ch.len_utf8();
            continue;
        };
        if start < index {
            // The two bytes of a drive prefix (`C:`) were already copied.
            let keep = out.len().saturating_sub(index - start);
            out.truncate(keep);
        }
        let mut end = marker_end;
        while end < bytes.len() {
            let ch = input[end..].chars().next().unwrap_or(' ');
            // Windows account folders can contain spaces (`C:\\Users\\John Doe`),
            // so only a path separator or punctuation ends the user name.
            if matches!(
                ch,
                '\\' | '/'
                    | '"'
                    | '\''
                    | ','
                    | ';'
                    | ':'
                    | ')'
                    | ']'
                    | '}'
                    | '<'
                    | '>'
                    | '\n'
                    | '\r'
            ) {
                break;
            }
            end += ch.len_utf8();
        }
        out.push_str("[home]");
        index = end;
    }
    out
}

fn is_key_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    if lower == "key"
        || lower == "pass"
        || lower == "pwd"
        || lower.ends_with(" key")
        || lower.ends_with("_key")
        || lower.ends_with("-key")
    {
        return true;
    }
    [
        "password",
        "passwd",
        "passwort",
        "secret",
        "token",
        "cookie",
        "authorization",
        "api_key",
        "api-key",
        "apikey",
        "csrf",
        "totp",
        "recovery",
        "session",
        "hash",
        "seed",
        "pin",
    ]
    .iter()
    .any(|word| lower.contains(word))
}

fn key_end(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && is_key_char(bytes[index]) {
        index += 1;
    }
    index
}

/// Tries to match `key=value`, `key: value`, JSON-style `"key":"value"` or a
/// short phrase such as `api key: value` at `index`. Returns the end offset
/// and the masked replacement.
fn pair_at(input: &str, index: usize) -> Option<(usize, String)> {
    let bytes = input.as_bytes();
    let mut cursor = index;
    let mut quote = None;
    if cursor < bytes.len() && (bytes[cursor] == b'"' || bytes[cursor] == b'\'') {
        quote = Some(bytes[cursor]);
        cursor += 1;
    }
    if cursor >= bytes.len() || !is_key_char(bytes[cursor]) {
        return None;
    }
    let key_start = cursor;
    cursor = key_end(bytes, cursor);
    let mut words = 1;
    while words < 3 && cursor < bytes.len() && bytes[cursor] == b' ' {
        let next = cursor + 1;
        if next >= bytes.len() || !is_key_char(bytes[next]) {
            break;
        }
        cursor = key_end(bytes, next);
        words += 1;
    }
    let key = input.get(key_start..cursor)?;
    if let Some(closing) = quote {
        if cursor >= bytes.len() || bytes[cursor] != closing {
            return None;
        }
        cursor += 1;
    }
    if !is_sensitive_key(key) {
        return None;
    }
    while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
        cursor += 1;
    }
    if cursor >= bytes.len() || !matches!(bytes[cursor], b'=' | b':') {
        return None;
    }
    cursor += 1;
    while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
        cursor += 1;
    }
    let value_start = cursor;
    if input
        .get(value_start..)
        .is_some_and(|rest| rest.starts_with("[redacted]"))
    {
        let end = value_start + "[redacted]".len();
        let mut replacement = String::with_capacity(input.len());
        replacement.push_str(&input[index..value_start]);
        replacement.push_str("[redacted]");
        return Some((end, replacement));
    }
    let lower_key = key.trim().to_ascii_lowercase();
    if matches!(
        lower_key.as_str(),
        "cookie" | "set-cookie" | "authorization"
    ) {
        let mut end = value_start;
        while end < bytes.len() && !matches!(bytes[end], b'\n' | b'\r') {
            end += 1;
        }
        let mut replacement = String::with_capacity(input.len());
        replacement.push_str(&input[index..value_start]);
        replacement.push_str("[redacted]");
        return Some((end, replacement));
    }
    if value_start < bytes.len() && matches!(bytes[value_start], b'"' | b'\'') {
        let closing = bytes[value_start];
        let mut end = value_start + 1;
        while end < bytes.len() && bytes[end] != closing {
            end += 1;
        }
        let mut replacement = String::with_capacity(input.len());
        replacement.push_str(&input[index..=value_start]);
        replacement.push_str("[redacted]");
        if end < bytes.len() {
            replacement.push(closing as char);
            end += 1;
        }
        return Some((end, replacement));
    }
    let mut end = value_start;
    while end < bytes.len() {
        let byte = bytes[end];
        if byte.is_ascii_whitespace()
            || matches!(
                byte,
                b'&' | b',' | b';' | b')' | b']' | b'}' | b'"' | b'\'' | b'<' | b'>'
            )
        {
            break;
        }
        end += 1;
    }
    let mut replacement = String::with_capacity(input.len());
    replacement.push_str(&input[index..value_start]);
    replacement.push_str("[redacted]");
    Some((end, replacement))
}

fn redact_pairs(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut index = 0;
    while index < bytes.len() {
        let previous_key = index > 0 && is_key_char(bytes[index - 1]);
        let starts_key = bytes[index] == b'"'
            || bytes[index] == b'\''
            || (is_key_char(bytes[index]) && !previous_key);
        if starts_key {
            if let Some((end, replacement)) = pair_at(input, index) {
                out.push_str(&replacement);
                index = end;
                continue;
            }
        }
        let ch = input[index..].chars().next().unwrap_or(' ');
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

fn is_token_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn redact_standalone(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut index = 0;
    while index < bytes.len() {
        if input
            .get(index..)
            .and_then(|rest| rest.get(..7))
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("bearer "))
        {
            let mut token_start = index + 7;
            while token_start < bytes.len() && matches!(bytes[token_start], b' ' | b'\t') {
                token_start += 1;
            }
            let mut end = token_start;
            while end < bytes.len()
                && !bytes[end].is_ascii_whitespace()
                && !matches!(
                    bytes[end],
                    b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b'<'
                )
            {
                end += 1;
            }
            if end > token_start {
                out.push_str(&input[index..token_start]);
                out.push_str("[redacted]");
                index = end;
                continue;
            }
        }
        if input
            .get(index..)
            .and_then(|rest| rest.get(..7))
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("$argon2"))
        {
            let mut end = index;
            while end < bytes.len()
                && !bytes[end].is_ascii_whitespace()
                && !matches!(bytes[end], b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}')
            {
                end += 1;
            }
            out.push_str("[redacted]");
            index = end;
            continue;
        }
        let previous_token = index > 0 && is_token_char(bytes[index - 1]);
        if is_token_char(bytes[index]) && !previous_token {
            let mut end = index;
            while end < bytes.len() && is_token_char(bytes[end]) {
                end += 1;
            }
            let run = &input[index..end];
            let has_letter = run.bytes().any(|byte| byte.is_ascii_alphabetic());
            let has_digit = run.bytes().any(|byte| byte.is_ascii_digit());
            let hex = run.len() >= 32
                && run.bytes().all(|byte| byte.is_ascii_hexdigit())
                && has_letter
                && has_digit;
            let upper_base32 = run.len() >= 16
                && run.bytes().all(|byte| {
                    byte.is_ascii_uppercase() || (b'2'..=b'7').contains(&byte) || byte == b'='
                })
                && has_letter
                && has_digit;
            let api_key = run.starts_with("ck_") && run.len() >= 8;
            if hex || upper_base32 || api_key {
                out.push_str("[redacted]");
                index = end;
                continue;
            }
        }
        let ch = input[index..].chars().next().unwrap_or(' ');
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_passwords_tokens_cookies_and_hashes() {
        let raw = concat!(
            "password=hunter2 token=abc123secret join_token=deadbeef ",
            "api_key=ck_abcdef1234567890 admin_key=superadmin ",
            "totp_seed=JBSWY3DPEHPK3PXP Cookie: crafthost_panel_session=rawcookie ",
            "Authorization: Bearer bearer-secret ",
            "hash=$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA"
        );
        let masked = text(raw);
        for secret in [
            "hunter2",
            "abc123secret",
            "deadbeef",
            "ck_abcdef1234567890",
            "superadmin",
            "JBSWY3DPEHPK3PXP",
            "rawcookie",
            "bearer-secret",
            "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA",
        ] {
            assert!(!masked.contains(secret), "{secret:?} leaked in {masked:?}");
        }
        assert!(masked.contains("[redacted]"));
        assert_eq!(text(&masked), masked, "redaction must be idempotent");
    }

    #[test]
    fn masks_standalone_tokens_and_plain_quoted_values() {
        let hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let masked = text(&format!(
            "node failed with {hex} and {{\"password\":\"pa ss\",\"note\":\"ok\"}}"
        ));
        assert!(!masked.contains(hex), "{masked:?}");
        assert!(!masked.contains("pa ss"), "{masked:?}");
        assert!(masked.contains("\"note\":\"ok\""), "{masked:?}");
    }

    #[test]
    fn masks_home_folder_user_names_but_keeps_other_text() {
        let masked = text(
            "could not write C:\\Users\\Joris\\AppData\\Crafthost\\config.json or /home/alice/.config/file",
        );
        assert!(!masked.contains("Joris"), "{masked:?}");
        assert!(!masked.contains("alice"), "{masked:?}");
        assert!(masked.contains("[home]"), "{masked:?}");
        assert!(masked.contains("config.json"), "{masked:?}");
        assert_eq!(text(&masked), masked, "redaction must be idempotent");
        let spaced = text(
            "could not write C:\\Users\\John Doe\\AppData\\file or /Users/Jane Roe/Library/file or C:\\Users\\Max Mustermann",
        );
        for name in ["John", "Doe", "Jane", "Roe", "Max", "Mustermann"] {
            assert!(!spaced.contains(name), "{name:?} leaked in {spaced:?}");
        }
        assert!(spaced.contains("[home]\\AppData\\file"), "{spaced:?}");
        assert!(spaced.ends_with("[home]"), "{spaced:?}");
        assert_eq!(
            text("update check: feed 0.4.2, newer=true"),
            "update check: feed 0.4.2, newer=true"
        );
    }
}
