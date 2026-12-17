//! Optional time-based one-time passwords (TOTP) for web panel sign-in.
//!
//! The secret is a standard base32 string, compatible with common
//! authenticator apps. Codes are six digits and change every 30 seconds.
//! Only RFC 6238 SHA-1 is implemented, because that is what authenticator apps
//! expect. The HMAC comes from `ring`; no extra crypto crate is added.

use ring::hmac;

pub const STEP_SECS: i64 = 30;
pub const DIGITS: u32 = 6;
const SECRET_BYTES: usize = 20;

fn base32_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for &byte in bytes {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = text
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace() && *byte != b'=')
        .map(|byte| byte.to_ascii_uppercase())
        .collect();
    let mut out = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for byte in cleaned {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'2'..=b'7' => byte - b'2' + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | u32::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Creates a new random base32 secret for one account.
pub fn generate_secret() -> String {
    use rand_core::{OsRng, RngCore};
    let mut bytes = [0u8; SECRET_BYTES];
    OsRng.fill_bytes(&mut bytes);
    base32_encode(&bytes)
}

/// Builds the `otpauth://` URI that authenticator apps scan or accept by hand.
pub fn otpauth_uri(issuer: &str, account: &str, secret: &str) -> String {
    let label = format!("{}:{}", encode_component(issuer), encode_component(account));
    format!(
        "otpauth://totp/{label}?secret={secret}&issuer={}&algorithm=SHA1&digits={DIGITS}&period={STEP_SECS}",
        encode_component(issuer)
    )
}

fn encode_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn code_for_counter(key: &[u8], counter: u64) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
    let tag = hmac::sign(&key, &counter.to_be_bytes());
    let bytes = tag.as_ref();
    let offset = usize::from(bytes[bytes.len() - 1] & 0x0f);
    let binary = (u32::from(bytes[offset] & 0x7f) << 24)
        | (u32::from(bytes[offset + 1]) << 16)
        | (u32::from(bytes[offset + 2]) << 8)
        | u32::from(bytes[offset + 3]);
    let modulo = 10u32.pow(DIGITS);
    format!("{:0width$}", binary % modulo, width = DIGITS as usize)
}

/// Returns the current six-digit code for a secret at a Unix time.
pub fn code_at(secret: &str, unix_secs: i64) -> Option<String> {
    let key = base32_decode(secret)?;
    let counter = u64::try_from(unix_secs.max(0) / STEP_SECS).ok()?;
    Some(code_for_counter(&key, counter))
}

/// Checks one code with a one-step clock window on both sides.
pub fn verify(secret: &str, code: &str, unix_secs: i64) -> bool {
    let code = code.trim();
    if code.len() != DIGITS as usize || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let Some(key) = base32_decode(secret) else {
        return false;
    };
    let Ok(base) = u64::try_from(unix_secs.max(0) / STEP_SECS) else {
        return false;
    };
    (-1i64..=1).any(|delta| {
        let Some(counter) = base.checked_add_signed(delta) else {
            return false;
        };
        code_for_counter(&key, counter) == code
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_6238_sha1_vector_gives_six_digits() {
        // Base32 of the RFC 6238 SHA-1 test key "12345678901234567890".
        let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        assert_eq!(code_at(secret, 59).as_deref(), Some("287082"));
        assert!(verify(secret, "287082", 59));
        assert!(!verify(secret, "000000", 59));
    }

    #[test]
    fn generated_secrets_are_base32_and_verification_accepts_one_step_skew() {
        let secret = generate_secret();
        assert!(secret.len() >= 32);
        assert!(secret
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || (b'2'..=b'7').contains(&byte)));
        let now = 1_800_000_000;
        let code = code_at(&secret, now).unwrap();
        assert!(verify(&secret, &code, now));
        assert!(verify(&secret, &code, now + STEP_SECS));
        assert!(verify(&secret, &code, now - STEP_SECS));
        assert!(!verify(&secret, &code, now + STEP_SECS * 3));
        assert!(!verify(&secret, "abcdef", now));
    }

    #[test]
    fn uri_encodes_the_account_label() {
        let uri = otpauth_uri("Crafthost", "owner name", "ABC234");
        assert!(uri.starts_with("otpauth://totp/Crafthost:owner%20name?"));
        assert!(uri.contains("secret=ABC234"));
        assert!(uri.contains("issuer=Crafthost"));
    }
}
