//! Signed feature flags from the Crafthost site.
//!
//! The Worker reads the flags from its database and signs the answer with an
//! ECDSA P-256 key (`ES256`). The app verifies that signature with the public
//! key below before it shows any feature. Anything else fails closed: a
//! missing, malformed, wrongly signed or stale response leaves every feature
//! off. A valid signed answer is cached on disk so a feature that was allowed
//! once stays visible while the device is offline; the cached answer is
//! verified again on every load and is bound to the update channel it was
//! issued for.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};
use serde::{Deserialize, Serialize};

use crate::update::Channel;

/// Public half of the feature signing key (raw uncompressed P-256 point,
/// base64url). The private key lives only in the site's Worker secret
/// `FEATURES_SIGNING_KEY`.
pub const FEATURE_PUBLIC_KEY: &str =
    "BJCem6_AOi9IE3BfoSsmmAHkT3b-J7NEWuOuIaueW7ycrvaDUyX8hq7v_p0Wg51ueUjq141SJJBdpdmCkBdaTyU";
pub const KEY_ID: &str = "crafthost-features-1";
pub const ALG: &str = "ES256";
pub const CACHE_FILE: &str = "feature-flags-cache.json";
const MAX_RESPONSE_BYTES: u64 = 64 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const USER_AGENT: &str = concat!("Crafthost/", env!("CARGO_PKG_VERSION"));

/// One flag as the server signed it. Only the key decides behaviour; title,
/// description and stage are shown in the settings list.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct FeatureFlag {
    pub key: String,
    pub title: String,
    pub description: String,
    pub stage: String,
}

/// The allowed features for this app. `source` and `status` are UI hints, the
/// only thing that matters is `flags`, which is always verified.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Features {
    pub flags: Vec<FeatureFlag>,
    /// "server", "cache" or empty.
    pub source: String,
    pub status: String,
}

impl Features {
    /// True only when a verified signed answer names this flag. No answer or a
    /// bad answer means false.
    pub fn enabled(&self, key: &str) -> bool {
        self.flags.iter().any(|flag| flag.key == key)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Envelope {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    alg: String,
    #[serde(default)]
    key_id: String,
    #[serde(default)]
    payload: String,
    #[serde(default)]
    signature: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Payload {
    #[serde(default)]
    v: u32,
    #[serde(default)]
    channel: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    issued_at: String,
    #[serde(default)]
    flags: Vec<FeatureFlag>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct CacheFile {
    channel: String,
    envelope: Envelope,
}

/// Decodes a base64url string with or without padding.
fn decode_base64url(text: &str) -> Result<Vec<u8>, String> {
    let trimmed = text.trim();
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed.trim_end_matches('='))
        .map_err(|_| "invalid base64url".to_string())
}

/// Verifies one envelope with a caller supplied public key and returns the
/// payload only when the signature, algorithm, key id and channel match.
fn verify_with_key(
    envelope_json: &str,
    expected_channel: &str,
    public_key_b64: &str,
) -> Result<Payload, String> {
    let envelope: Envelope = serde_json::from_str(envelope_json)
        .map_err(|_| "feature answer is not valid JSON".to_string())?;
    if !envelope.ok {
        return Err("the server did not allow features".to_string());
    }
    if envelope.alg != ALG || envelope.key_id != KEY_ID {
        return Err("feature answer uses an unknown signature".to_string());
    }
    let payload_bytes = decode_base64url(&envelope.payload)?;
    let signature = decode_base64url(&envelope.signature)?;
    if signature.len() != 64 {
        return Err("feature signature has the wrong length".to_string());
    }
    let public_key = decode_base64url(public_key_b64)?;
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, public_key)
        .verify(&payload_bytes, &signature)
        .map_err(|_| "feature signature is not valid".to_string())?;
    let payload: Payload = serde_json::from_slice(&payload_bytes)
        .map_err(|_| "feature payload is not valid JSON".to_string())?;
    if payload.v != 1 {
        return Err("feature payload has an unknown version".to_string());
    }
    if payload.channel != expected_channel {
        return Err("feature answer is for another channel".to_string());
    }
    if payload
        .flags
        .iter()
        .any(|flag| flag.key.is_empty() || flag.key.len() > 80)
    {
        return Err("feature payload has an invalid flag".to_string());
    }
    Ok(payload)
}

/// Verifies an envelope from the Crafthost server with the production key.
pub fn verify_envelope(
    envelope_json: &str,
    expected_channel: &str,
) -> Result<Vec<FeatureFlag>, String> {
    verify_with_key(envelope_json, expected_channel, FEATURE_PUBLIC_KEY)
        .map(|payload| payload.flags)
}

/// Builds the features URL for a channel from the update manifest URL, so the
/// app talks to the same site as the updater (and debug builds can point both
/// at a local test server with `CRAFTHOST_UPDATE_MANIFEST_URL`).
pub fn features_url(manifest_url: &str, channel: Channel, version: &str) -> Result<String, String> {
    let base = manifest_url.trim().trim_end_matches('/');
    let origin = base
        .strip_suffix("/updates.json")
        .or_else(|| base.rsplit_once('/').map(|(head, _)| head))
        .unwrap_or(base)
        .trim_end_matches('/');
    let url = format!(
        "{origin}/api/features?channel={}&version={version}",
        channel.as_str()
    );
    validate_url(&url)?;
    Ok(url)
}

fn validate_url(url: &str) -> Result<(), String> {
    if url.len() > 2048 || url.chars().any(char::is_whitespace) {
        return Err("feature URL is not valid".to_string());
    }
    if url.starts_with("https://") && url.len() > "https://".len() {
        return Ok(());
    }
    // Loopback test servers only. The Android emulator reaches the host at
    // 10.0.2.2; debug builds may use that address for local tests too.
    let local = url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://localhost:")
        || url.starts_with("http://[::1]:");
    #[cfg(debug_assertions)]
    let local = local || url.starts_with("http://10.0.2.2:");
    if local {
        return Ok(());
    }
    Err("feature URL must use HTTPS (or loopback in tests)".to_string())
}

fn fetch_envelope(url: &str) -> Result<String, String> {
    let mut response = ureq::get(url)
        .config()
        .timeout_connect(Some(HTTP_TIMEOUT))
        .timeout_recv_response(Some(HTTP_TIMEOUT))
        .timeout_global(Some(HTTP_TIMEOUT))
        .build()
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|error| format!("could not reach the Crafthost site: {error}"))?;
    response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE_BYTES)
        .read_to_string()
        .map_err(|error| format!("could not read the feature answer: {error}"))
}

/// Fetches and verifies the signed flags for a channel. Fails closed: any
/// problem returns an error and no flags.
pub fn fetch(manifest_url: &str, channel: Channel) -> Result<(Vec<FeatureFlag>, String), String> {
    let url = features_url(manifest_url, channel, crate::version::VERSION)?;
    let text = fetch_envelope(&url)?;
    let flags = verify_envelope(&text, channel.as_str())?;
    Ok((flags, text))
}

fn cache_path(dir: &Path) -> PathBuf {
    dir.join(CACHE_FILE)
}

/// Loads the verified cached flags for a channel. A missing, corrupt, tampered
/// or other-channel cache gives an empty set.
pub fn load_cache(dir: &Path, channel: Channel) -> Features {
    load_cache_with_key(dir, channel, FEATURE_PUBLIC_KEY)
}

fn load_cache_with_key(dir: &Path, channel: Channel, public_key: &str) -> Features {
    let Ok(text) = fs::read_to_string(cache_path(dir)) else {
        return Features::default();
    };
    let Ok(cache) = serde_json::from_str::<CacheFile>(&text) else {
        return Features::default();
    };
    if cache.channel != channel.as_str() {
        return Features::default();
    }
    let envelope = match serde_json::to_string(&cache.envelope) {
        Ok(value) => value,
        Err(_) => return Features::default(),
    };
    match verify_with_key(&envelope, channel.as_str(), public_key) {
        Ok(payload) => Features {
            flags: payload.flags,
            source: "cache".to_string(),
            status: "Saved signed copy. Used while offline.".to_string(),
        },
        Err(_) => Features::default(),
    }
}

/// Saves a verified signed answer for offline use.
pub fn save_cache(dir: &Path, channel: Channel, envelope_json: &str) -> Result<(), String> {
    save_cache_with_key(dir, channel, envelope_json, FEATURE_PUBLIC_KEY)
}

fn save_cache_with_key(
    dir: &Path,
    channel: Channel,
    envelope_json: &str,
    public_key: &str,
) -> Result<(), String> {
    // Re-verify before writing so only a valid signed answer can ever land on disk.
    verify_with_key(envelope_json, channel.as_str(), public_key)?;
    let envelope: Envelope = serde_json::from_str(envelope_json)
        .map_err(|_| "feature answer is not valid JSON".to_string())?;
    let cache = CacheFile {
        channel: channel.as_str().to_string(),
        envelope,
    };
    let text = serde_json::to_string_pretty(&cache)
        .map_err(|error| format!("could not encode feature cache: {error}"))?;
    fs::create_dir_all(dir)
        .map_err(|error| format!("could not create the app data folder: {error}"))?;
    let path = cache_path(dir);
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, text)
        .map_err(|error| format!("could not write the feature cache: {error}"))?;
    fs::rename(&temp, &path).map_err(|error| format!("could not save the feature cache: {error}"))
}

/// Fetches fresh flags, saves the valid signed answer and returns the allowed
/// flags. On any failure nothing is overwritten, so the old cache stays.
pub fn refresh(dir: &Path, manifest_url: &str, channel: Channel) -> Result<Features, String> {
    let (flags, envelope) = fetch(manifest_url, channel)?;
    save_cache(dir, channel, &envelope)?;
    Ok(Features {
        flags,
        source: "server".to_string(),
        status: "Fresh signed answer from the Crafthost server.".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Test-only P-256 key pair. Nothing in production uses it; the matching
    // public key is embedded below and signs a fixed fixed test payload.
    const TEST_PUBLIC_KEY: &str =
        "BEF31UlPIttpr0cuH3EbhVeT1nIPl1rYV3cHKN1k1U-DbOeQmjLjO-qGAJp4FFhxy2HH-M4QNiG36q6Ks9zLx1M";
    const TEST_PAYLOAD: &str = "eyJ2IjoxLCJjaGFubmVsIjoiYmV0YSIsInZlcnNpb24iOiIwLjUuMCIsImlzc3VlZF9hdCI6IjIwMjYtMTItMzFUMDA6MDA6MDBaIiwiZmxhZ3MiOlt7ImtleSI6InBsYXllcl9wZWFrc19oaXN0b3J5IiwidGl0bGUiOiJQbGF5ZXIgcGVha3Mgd2l0aCBkYXRlIGFuZCB0aW1lIiwiZGVzY3JpcHRpb24iOiJEZXNjIiwic3RhZ2UiOiJiZXRhIn1dfQ";
    const TEST_SIGNATURE: &str =
        "blXXbH1QZTUuprNB9fc5ug3YipJKEULiCLUEUE16dKbzQGtPW5f8S2tVgwRccQrFmm6DoVdeqkrl3MrpVCoajg";

    fn test_envelope() -> String {
        format!(
            r#"{{"ok":true,"alg":"ES256","key_id":"crafthost-features-1","payload":"{TEST_PAYLOAD}","signature":"{TEST_SIGNATURE}"}}"#
        )
    }

    #[test]
    fn features_url_follows_the_manifest_origin() {
        let url = features_url(
            "https://crafthost.freebuff.site/updates.json",
            Channel::Stable,
            "0.5.0",
        )
        .unwrap();
        assert_eq!(
            url,
            "https://crafthost.freebuff.site/api/features?channel=stable&version=0.5.0"
        );
        let url = features_url(
            "https://crafthost.freebuff.site/updates.json",
            Channel::Beta,
            "0.5.0",
        )
        .unwrap();
        assert_eq!(
            url,
            "https://crafthost.freebuff.site/api/features?channel=beta&version=0.5.0"
        );
        let local =
            features_url("http://127.0.0.1:8787/updates.json", Channel::Beta, "0.5.0").unwrap();
        assert_eq!(
            local,
            "http://127.0.0.1:8787/api/features?channel=beta&version=0.5.0"
        );
        assert!(features_url("http://example.org/updates.json", Channel::Stable, "0.5.0").is_err());
    }

    #[test]
    fn production_public_key_is_a_p256_point() {
        let key = decode_base64url(FEATURE_PUBLIC_KEY).unwrap();
        assert_eq!(key.len(), 65);
        assert_eq!(key[0], 0x04);
    }

    #[test]
    fn signed_answer_verifies_and_names_the_allowed_feature() {
        let payload = verify_with_key(&test_envelope(), "beta", TEST_PUBLIC_KEY).unwrap();
        assert_eq!(payload.channel, "beta");
        assert_eq!(payload.version, "0.5.0");
        assert_eq!(payload.flags.len(), 1);
        assert_eq!(payload.flags[0].key, "player_peaks_history");
        assert_eq!(payload.flags[0].stage, "beta");
        // The same answer is not valid for Stable.
        assert!(verify_with_key(&test_envelope(), "stable", TEST_PUBLIC_KEY).is_err());
        // The production key must reject the test key signature.
        assert!(verify_envelope(&test_envelope(), "beta").is_err());
    }

    #[test]
    fn tampered_or_broken_answers_fail_closed() {
        assert!(verify_envelope("not json", "beta").is_err());
        assert!(verify_envelope(r#"{"ok":false}"#, "beta").is_err());
        assert!(verify_envelope(
            r#"{"ok":true,"alg":"ES256","key_id":"crafthost-features-1","payload":"e30","signature":"AAAA"}"#,
            "beta"
        )
        .is_err());
        let tampered = test_envelope().replace("eyJ2IjoxLCJjaGFubmVsIjoiYmV0YSIsInZlcnNpb24iOiIwLjUuMCIsImlzc3VlZF9hdCI6IjIwMjYtMTItMzFUMDA6MDA6MDBaIiwiZmxhZ3MiOlt7ImtleSI6InBsYXllcl9wZWFrc19oaXN0b3J5IiwidGl0bGUiOiJQbGF5ZXIgcGVha3Mgd2l0aCBkYXRlIGFuZCB0aW1lIiwiZGVzY3JpcHRpb24iOiJEZXNjIiwic3RhZ2UiOiJiZXRhIn1dfQ", "eyJ2IjoxLCJjaGFubmVsIjoiYmV0YSIsInZlcnNpb24iOiIwLjUuMCIsImlzc3VlZF9hdCI6IjIwMjYtMTItMzFUMDA6MDA6MDBaIiwiZmxhZ3MiOltdfQ");
        assert!(verify_with_key(&tampered, "beta", TEST_PUBLIC_KEY).is_err());
        let wrong_key_id = test_envelope().replace("crafthost-features-1", "other");
        assert!(verify_with_key(&wrong_key_id, "beta", TEST_PUBLIC_KEY).is_err());
    }

    #[test]
    fn cache_keeps_a_signed_answer_offline_and_is_bound_to_the_channel() {
        let dir =
            std::env::temp_dir().join(format!("crafthost-features-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // A broken or unsigned cache stays empty on load.
        fs::write(
            cache_path(&dir),
            r#"{"channel":"beta","envelope":{"ok":true,"alg":"ES256","key_id":"crafthost-features-1","payload":"e30","signature":"AAAA"}}"#,
        )
        .unwrap();
        assert!(load_cache(&dir, Channel::Beta).flags.is_empty());
        assert!(load_cache(&dir, Channel::Stable).flags.is_empty());
        assert!(save_cache(&dir, Channel::Beta, r#"{"ok":true}"#).is_err());

        // Only a valid signed answer can be saved, and it stays for offline use.
        // The production key rejects the test signature; the test key accepts it.
        assert!(save_cache(&dir, Channel::Beta, &test_envelope()).is_err());
        assert!(
            save_cache_with_key(&dir, Channel::Beta, &test_envelope(), TEST_PUBLIC_KEY).is_ok()
        );
        let cached = load_cache_with_key(&dir, Channel::Beta, TEST_PUBLIC_KEY);
        assert_eq!(cached.source, "cache");
        assert!(cached.enabled("player_peaks_history"));
        assert!(!cached.enabled("other_feature"));
        // A Stable app must not pick up a Beta cache, and the production key rejects it.
        assert!(load_cache_with_key(&dir, Channel::Stable, TEST_PUBLIC_KEY)
            .flags
            .is_empty());
        assert!(load_cache(&dir, Channel::Beta).flags.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
