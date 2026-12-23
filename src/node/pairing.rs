//! Short one-time pairing codes for nodes.
//!
//! A node creates an 8-character code that is easy to read aloud and valid
//! for 10 minutes. The code adds the node to the panel as a token node; the
//! node then connects outbound to the panel without opening a port. Only hashes
//! of the code and the derived one-time join token are stored. The legacy
//! pinned-TLS enrollment remains for `crafthost node serve` setups.

use std::fmt;
use std::fs;
use std::path::Path;

use argon2::password_hash::rand_core::{OsRng, RngCore};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::node::enroll::{
    accept_panel_enrollment_with_hash, panel_enrollment_request, NodeEnrollmentResult, NodeTarget,
    NodeTransport,
};
use crate::node::identity::NodeIdentity;
use crate::node::nodes::{NodeRecord, NodeRegistry, NodeStatus};
use crate::node::tls::{self, validate_remote_endpoint};
use crate::node::token::{hash_matches, hash_token, NodeToken};
use crate::node::wire::PROTOCOL_VERSION;

pub const PAIRING_FILE: &str = "node_pairing.json";
/// Panel-side codes created by the main computer. Only the newest 64 hashes
/// are kept; raw codes are never written to disk.
pub const PANEL_PAIRING_FILE: &str = "panel_pairing.json";
/// One HTTPS listener on the main computer serves the node endpoints and the
/// pairing exchange. Nodes only connect outbound to it and open no port.
pub const PAIR_GATEWAY_PORT: u16 = 38413;
pub const NODE_PAIR_PATH: &str = "/api/nodes/pair";
pub const PAIRING_CODE_LEN: usize = 8;
pub const PAIRING_TTL_SECS: i64 = 10 * 60;
pub const PAIRING_MAX_FAILURES: u32 = 5;
pub const PAIRING_LOCK_SECS: i64 = 5 * 60;
/// Upper-case letters and digits that are easy to tell apart when read aloud.
/// `0`, `O`, `1` and `I` are left out, and there are 32 symbols so each random
/// symbol maps to exactly five bits.
pub const PAIRING_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const PAIRING_LINK_PREFIX: &str = "crafthost-pair:";
const PAIRING_LINK_VERSION: u8 = 1;
const INVALID_CODE: &str = "That pairing code is not valid or has expired.";
const USED_CODE: &str = "This pairing code was already used. Create a new code on the node.";
const PANEL_USED_CODE: &str =
    "This pairing code was already used. Create a new code on the main computer.";
const LOCKED: &str = "Too many pairing attempts. Wait 5 minutes and try again.";

/// Formats and normalizes a pairing code. Input is case-insensitive and may
/// contain dashes or spaces; the stored and hashed value is 8 upper-case
/// characters from [`PAIRING_ALPHABET`].
pub fn normalize_pairing_code(input: &str) -> Option<String> {
    let mut code = String::with_capacity(PAIRING_CODE_LEN);
    for character in input.trim().chars() {
        if character == '-' || character.is_whitespace() {
            continue;
        }
        let upper = character.to_ascii_uppercase();
        if !upper.is_ascii() || !PAIRING_ALPHABET.contains(&(upper as u8)) {
            return None;
        }
        code.push(upper);
    }
    (code.len() == PAIRING_CODE_LEN).then_some(code)
}

/// Displays a canonical pairing code in two groups of four, for example
/// `ABCD-EFGH`. Input can be normalized or already dashed.
pub fn format_pairing_code(code: &str) -> String {
    let normalized = normalize_pairing_code(code).unwrap_or_else(|| {
        code.chars()
            .filter(|character| *character != '-' && !character.is_whitespace())
            .collect()
    });
    if normalized.chars().count() == PAIRING_CODE_LEN {
        let first = normalized.chars().take(4).collect::<String>();
        let second = normalized.chars().skip(4).collect::<String>();
        format!("{first}-{second}")
    } else {
        normalized
    }
}

/// Generates a random 8-character pairing code (40 bits from the operating
/// system random generator, mapped onto the 32-symbol unambiguous alphabet).
pub fn generate_pairing_code() -> String {
    let mut bytes = [0u8; PAIRING_CODE_LEN];
    OsRng.fill_bytes(&mut bytes);
    bytes
        .iter()
        .map(|byte| PAIRING_ALPHABET[(byte & 31) as usize] as char)
        .collect()
}

/// Derives the one-time join token the panel sends during pairing enrollment.
/// Both sides can derive it from the short code, so the raw token never has to
/// be stored in the pairing offer.
pub fn pairing_join_token(code: &str) -> Result<String, String> {
    let code = normalize_pairing_code(code).ok_or_else(|| INVALID_CODE.to_string())?;
    Ok(hash_token(&format!("crafthost-pairing-v1:{code}")))
}

fn pairing_code_hash(code: &str) -> Result<String, String> {
    let code = normalize_pairing_code(code).ok_or_else(|| INVALID_CODE.to_string())?;
    Ok(hash_token(&code))
}

fn pairing_token_hash(code: &str) -> Result<String, String> {
    Ok(hash_token(&pairing_join_token(code)?))
}

/// One pairing offer created on the node. It never contains the raw code or
/// the raw join token; both are stored as SHA-256 hashes only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PairingOffer {
    pub code_hash: String,
    pub join_token_hash: String,
    pub node_id: String,
    pub node_name: String,
    /// Full HTTPS address including the port, for example
    /// `https://node.example.test:38412`.
    pub address: String,
    pub port: u16,
    pub certificate_fingerprint: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub used_at: Option<i64>,
}

/// A fresh code and the matching offer, returned once to the node operator.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedPairing {
    pub code: String,
    pub offer: PairingOffer,
}

impl fmt::Debug for IssuedPairing {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IssuedPairing")
            .field("code", &"<redacted>")
            .field("offer", &self.offer)
            .finish()
    }
}

impl IssuedPairing {
    pub fn display_code(&self) -> String {
        format_pairing_code(&self.code)
    }

    /// One-line pairing link for the case where the node and desktop do not
    /// share a data folder (another machine). It carries the code, address,
    /// port and certificate fingerprint, and is accepted by the same field as
    /// the short code.
    pub fn pairing_link(&self) -> Result<String, String> {
        let payload = PairingLinkPayload {
            v: PAIRING_LINK_VERSION,
            code: normalize_pairing_code(&self.code).ok_or_else(|| INVALID_CODE.to_string())?,
            node_name: self.offer.node_name.clone(),
            address: self.offer.address.clone(),
            port: self.offer.port,
            certificate_fingerprint: self.offer.certificate_fingerprint.clone(),
            expires_at: self.offer.expires_at,
        };
        let json = serde_json::to_vec(&payload)
            .map_err(|error| format!("could not encode the pairing link: {error}"))?;
        Ok(format!(
            "{PAIRING_LINK_PREFIX}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)
        ))
    }
}

#[derive(Serialize, Deserialize)]
struct PairingLinkPayload {
    v: u8,
    code: String,
    node_name: String,
    address: String,
    port: u16,
    certificate_fingerprint: String,
    expires_at: i64,
}

/// Pairing data carried by a one-line pairing link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingLink {
    pub code: String,
    pub node_name: String,
    pub address: String,
    pub port: u16,
    pub certificate_fingerprint: String,
    pub expires_at: i64,
}

/// Input accepted by the pairing field: a short code or a pairing link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingInput {
    Code(String),
    Link(PairingLink),
}

fn validate_pairing_endpoint(address: &str, fingerprint: &str) -> Result<tls::Endpoint, String> {
    let endpoint = validate_remote_endpoint(address, fingerprint)?;
    if endpoint.scheme != "https" || endpoint.fingerprint.is_empty() {
        return Err(
            "Pairing needs an HTTPS node address with a certificate fingerprint; plain HTTP is refused."
                .to_string(),
        );
    }
    Ok(endpoint)
}

fn validate_offer_endpoint(offer: &PairingOffer) -> Result<tls::Endpoint, String> {
    let endpoint = validate_pairing_endpoint(&offer.address, &offer.certificate_fingerprint)?;
    if endpoint.port != offer.port {
        return Err("The pairing offer's port does not match its address.".to_string());
    }
    Ok(endpoint)
}

/// Parses a pairing link produced by [`IssuedPairing::pairing_link`].
pub fn parse_pairing_link(input: &str) -> Result<PairingLink, String> {
    let trimmed = input.trim();
    let encoded = trimmed
        .strip_prefix(PAIRING_LINK_PREFIX)
        .ok_or_else(|| INVALID_CODE.to_string())?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded.trim())
        .map_err(|_| INVALID_CODE.to_string())?;
    let payload: PairingLinkPayload =
        serde_json::from_slice(&bytes).map_err(|_| INVALID_CODE.to_string())?;
    if payload.v != PAIRING_LINK_VERSION {
        return Err(INVALID_CODE.to_string());
    }
    let code = normalize_pairing_code(&payload.code).ok_or_else(|| INVALID_CODE.to_string())?;
    let node_name = payload.node_name.trim().to_string();
    if node_name.is_empty() || node_name.chars().count() > 64 {
        return Err(INVALID_CODE.to_string());
    }
    let endpoint = validate_pairing_endpoint(&payload.address, &payload.certificate_fingerprint)
        .map_err(|_| INVALID_CODE.to_string())?;
    if endpoint.port != payload.port {
        return Err(INVALID_CODE.to_string());
    }
    Ok(PairingLink {
        code,
        node_name,
        address: payload.address,
        port: payload.port,
        certificate_fingerprint: payload.certificate_fingerprint,
        expires_at: payload.expires_at,
    })
}

/// Parses the pairing field: either a short 8-character code (with optional
/// dash and any letter case) or a `crafthost-pair:` link.
pub fn parse_pairing_input(input: &str) -> Result<PairingInput, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Enter a pairing code.".to_string());
    }
    if trimmed.starts_with(PAIRING_LINK_PREFIX) {
        return parse_pairing_link(trimmed).map(PairingInput::Link);
    }
    normalize_pairing_code(trimmed)
        .map(PairingInput::Code)
        .ok_or_else(|| INVALID_CODE.to_string())
}

/// Node-side list of pairing offers, persisted in `node_pairing.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PairingOffers {
    pub offers: Vec<PairingOffer>,
}

impl PairingOffers {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = dir.join(PAIRING_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|error| format!("could not read {}: {error}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("could not read {}: {error}", path.display())),
        }
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        crate::node::nodes::write_json(&dir.join(PAIRING_FILE), self)
    }

    /// Creates a fresh code and stores its hashes together with the node's
    /// HTTPS address, port and certificate fingerprint.
    #[allow(clippy::too_many_arguments)]
    pub fn issue(
        &mut self,
        identity: &NodeIdentity,
        address: &str,
        port: u16,
        certificate_fingerprint: &str,
        now: i64,
        ttl_secs: i64,
    ) -> Result<IssuedPairing, String> {
        if ttl_secs <= 0 || ttl_secs > PAIRING_TTL_SECS {
            return Err(format!(
                "the pairing code lifetime must be between 1 and {PAIRING_TTL_SECS} seconds"
            ));
        }
        let endpoint = validate_pairing_endpoint(address, certificate_fingerprint)?;
        if endpoint.port != port {
            return Err(format!(
                "the HTTPS address uses port {} but {port} was given as the node port",
                endpoint.port
            ));
        }
        if identity.id.trim().is_empty() || identity.name.trim().is_empty() {
            return Err("the node needs a name and id before it can pair".to_string());
        }
        let code = generate_pairing_code();
        let offer = PairingOffer {
            code_hash: pairing_code_hash(&code)?,
            join_token_hash: pairing_token_hash(&code)?,
            node_id: identity.id.clone(),
            node_name: identity.name.clone(),
            address: endpoint.url(),
            port,
            certificate_fingerprint: endpoint.fingerprint,
            created_at: now,
            expires_at: now.saturating_add(ttl_secs),
            used_at: None,
        };
        self.offers.push(offer.clone());
        // Keep the file bounded: old entries are only needed to remember that
        // a code was used or expired, so the newest 64 are enough.
        if self.offers.len() > 64 {
            let excess = self.offers.len() - 64;
            self.offers.drain(0..excess);
        }
        Ok(IssuedPairing { code, offer })
    }

    fn matching_index(&self, code: &str) -> Option<usize> {
        let normalized = normalize_pairing_code(code)?;
        self.offers
            .iter()
            .position(|offer| hash_matches(&offer.code_hash, &normalized))
    }

    fn validate_offer(&self, code: &str, index: usize, now: i64) -> Result<PairingOffer, String> {
        let offer = &self.offers[index];
        if offer.used_at.is_some() {
            return Err(USED_CODE.to_string());
        }
        if now >= offer.expires_at {
            return Err(INVALID_CODE.to_string());
        }
        if !hash_matches(&offer.join_token_hash, &pairing_join_token(code)?) {
            return Err(INVALID_CODE.to_string());
        }
        validate_offer_endpoint(offer).map_err(|_| INVALID_CODE.to_string())?;
        Ok(offer.clone())
    }

    /// Checks a short code without consuming it.
    pub fn check_code(&self, code: &str, now: i64) -> Result<PairingOffer, String> {
        let normalized = normalize_pairing_code(code).ok_or_else(|| INVALID_CODE.to_string())?;
        let index = self
            .matching_index(&normalized)
            .ok_or_else(|| INVALID_CODE.to_string())?;
        self.validate_offer(&normalized, index, now)
    }

    /// Consumes a code once. Missing, expired and already used codes are
    /// refused.
    pub fn redeem_code(&mut self, code: &str, now: i64) -> Result<PairingOffer, String> {
        let normalized = normalize_pairing_code(code).ok_or_else(|| INVALID_CODE.to_string())?;
        let index = self
            .matching_index(&normalized)
            .ok_or_else(|| INVALID_CODE.to_string())?;
        let offer = self.validate_offer(&normalized, index, now)?;
        self.offers[index].used_at = Some(now);
        Ok(offer)
    }

    fn resolve(&self, input: &str, now: i64) -> Result<(String, PairingOffer, usize), String> {
        match parse_pairing_input(input)? {
            PairingInput::Code(code) => {
                let index = self
                    .matching_index(&code)
                    .ok_or_else(|| INVALID_CODE.to_string())?;
                let offer = self.validate_offer(&code, index, now)?;
                Ok((code, offer, index))
            }
            PairingInput::Link(link) => {
                if let Some(index) = self.matching_index(&link.code) {
                    // A local offer is authoritative for used/expired state.
                    let offer = self.validate_offer(&link.code, index, now)?;
                    return Ok((link.code, offer, index));
                }
                if now >= link.expires_at {
                    return Err(INVALID_CODE.to_string());
                }
                let endpoint =
                    validate_pairing_endpoint(&link.address, &link.certificate_fingerprint)
                        .map_err(|_| INVALID_CODE.to_string())?;
                if endpoint.port != link.port {
                    return Err(INVALID_CODE.to_string());
                }
                let offer = PairingOffer {
                    code_hash: pairing_code_hash(&link.code)?,
                    join_token_hash: pairing_token_hash(&link.code)?,
                    node_id: String::new(),
                    node_name: link.node_name,
                    address: endpoint.url(),
                    port: link.port,
                    certificate_fingerprint: endpoint.fingerprint,
                    created_at: link.expires_at.saturating_sub(PAIRING_TTL_SECS),
                    expires_at: link.expires_at,
                    used_at: None,
                };
                Ok((link.code, offer, usize::MAX))
            }
        }
    }

    fn mark_used(&mut self, offer: &PairingOffer, index: usize, now: i64) {
        if index < self.offers.len() {
            self.offers[index].used_at = Some(now);
        } else {
            let mut used = offer.clone();
            used.used_at = Some(now);
            self.offers.push(used);
            if self.offers.len() > 64 {
                let excess = self.offers.len() - 64;
                self.offers.drain(0..excess);
            }
        }
    }
}

/// One pairing code created by the main computer (panel). Only the SHA-256
/// hash of the short code is persisted. `used_at` marks a redeemed code so a
/// second device cannot reuse it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelPairingCode {
    pub code_hash: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub used_at: Option<i64>,
}

impl PanelPairingCode {
    pub fn is_used(&self) -> bool {
        self.used_at.is_some()
    }

    pub fn is_expired(&self, now: i64) -> bool {
        now >= self.expires_at
    }

    pub fn remaining_secs(&self, now: i64) -> i64 {
        self.expires_at.saturating_sub(now).max(0)
    }
}

/// A fresh panel pairing code and its expiry. The raw code is returned once
/// and never stored.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedPanelPairing {
    pub code: String,
    pub created_at: i64,
    pub expires_at: i64,
}

impl fmt::Debug for IssuedPanelPairing {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IssuedPanelPairing")
            .field("code", &"<redacted>")
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl IssuedPanelPairing {
    pub fn display_code(&self) -> String {
        format_pairing_code(&self.code)
    }

    pub fn remaining_secs(&self, now: i64) -> i64 {
        self.expires_at.saturating_sub(now).max(0)
    }

    pub fn is_expired(&self, now: i64) -> bool {
        now >= self.expires_at
    }
}

/// Status of a panel pairing code as shown on the main computer. `Active`
/// carries the remaining seconds. `Missing` means the code was replaced by a
/// newer one or is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelPairingStatus {
    Active { remaining_secs: i64 },
    Used,
    Expired,
    Missing,
}

/// Panel-side list of short pairing codes, persisted in `panel_pairing.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelPairingCodes {
    pub codes: Vec<PanelPairingCode>,
}

impl PanelPairingCodes {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = dir.join(PANEL_PAIRING_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|error| format!("could not read {}: {error}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("could not read {}: {error}", path.display())),
        }
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        crate::node::nodes::write_json(&dir.join(PANEL_PAIRING_FILE), self)
    }

    /// Creates a new code. Unused older codes stop working at once, so
    /// `New code` really replaces the previous code. The raw code is returned
    /// once; storage keeps only hashes.
    pub fn issue(&mut self, now: i64, ttl_secs: i64) -> Result<IssuedPanelPairing, String> {
        if ttl_secs <= 0 || ttl_secs > PAIRING_TTL_SECS {
            return Err(format!(
                "the pairing code lifetime must be between 1 and {PAIRING_TTL_SECS} seconds"
            ));
        }
        for code in &mut self.codes {
            if code.used_at.is_none() && code.expires_at > now {
                code.expires_at = now;
            }
        }
        let code = generate_pairing_code();
        let entry = PanelPairingCode {
            code_hash: pairing_code_hash(&code)?,
            created_at: now,
            expires_at: now.saturating_add(ttl_secs),
            used_at: None,
        };
        self.codes.push(entry);
        if self.codes.len() > 64 {
            let excess = self.codes.len() - 64;
            self.codes.drain(0..excess);
        }
        Ok(IssuedPanelPairing {
            code,
            created_at: now,
            expires_at: now.saturating_add(ttl_secs),
        })
    }

    fn matching_index(&self, code: &str) -> Option<usize> {
        let normalized = normalize_pairing_code(code)?;
        self.codes
            .iter()
            .position(|entry| hash_matches(&entry.code_hash, &normalized))
    }

    /// Reports the code state without consuming it.
    pub fn status(&self, code: &str, now: i64) -> PanelPairingStatus {
        let Some(index) = self.matching_index(code) else {
            return PanelPairingStatus::Missing;
        };
        let entry = &self.codes[index];
        if entry.is_used() {
            return PanelPairingStatus::Used;
        }
        if entry.is_expired(now) {
            return PanelPairingStatus::Expired;
        }
        PanelPairingStatus::Active {
            remaining_secs: entry.remaining_secs(now),
        }
    }

    /// Ends one unused code early, for example when the owner closes the
    /// pairing dialog. Used codes keep their used timestamp.
    pub fn expire(&mut self, code: &str, now: i64) {
        if let Some(index) = self.matching_index(code) {
            let entry = &mut self.codes[index];
            if entry.used_at.is_none() && entry.expires_at > now {
                entry.expires_at = now;
            }
        }
    }

    /// Checks a code without consuming it. Returns the clear message for a
    /// wrong, expired or already used code.
    pub fn check(&self, code: &str, now: i64) -> Result<PanelPairingCode, String> {
        let index = self
            .matching_index(code)
            .ok_or_else(|| INVALID_CODE.to_string())?;
        let entry = &self.codes[index];
        if entry.is_used() {
            return Err(PANEL_USED_CODE.to_string());
        }
        if entry.is_expired(now) {
            return Err(INVALID_CODE.to_string());
        }
        Ok(entry.clone())
    }

    /// Consumes a code once. The caller saves the list only after the node
    /// record was stored, so a failed pairing does not burn the code.
    pub fn redeem(&mut self, code: &str, now: i64) -> Result<PanelPairingCode, String> {
        let index = self
            .matching_index(code)
            .ok_or_else(|| INVALID_CODE.to_string())?;
        let entry = &self.codes[index];
        if entry.is_used() {
            return Err(PANEL_USED_CODE.to_string());
        }
        if entry.is_expired(now) {
            return Err(INVALID_CODE.to_string());
        }
        self.codes[index].used_at = Some(now);
        Ok(self.codes[index].clone())
    }
}

/// Request sent by a node that enters a pairing code from the main computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairNodeRequest {
    pub code: String,
    /// Stable node identity reported by the node for diagnostics and audit.
    #[serde(default)]
    pub node_id: String,
    pub name: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub agent_version: String,
    /// Panel URL the node reached; kept as the label on the node record.
    #[serde(default)]
    pub panel_url: String,
}

/// Successful pairing answer. The long-lived node token is returned once and
/// stored only as a SHA-256 hash on the panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairNodeResponse {
    pub ok: bool,
    pub node_id: String,
    pub name: String,
    pub token: String,
    pub heartbeat_seconds: u32,
    pub timeout_seconds: i64,
}

/// Small in-memory brute-force guard for the pairing field. After five wrong
/// codes the field is locked for five minutes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PairingLimiter {
    pub failures: u32,
    pub locked_until: i64,
}

impl PairingLimiter {
    pub fn ensure_allowed(&mut self, now: i64) -> Result<(), String> {
        if self.locked_until > now {
            return Err(LOCKED.to_string());
        }
        if self.locked_until != 0 && now >= self.locked_until {
            self.locked_until = 0;
            self.failures = 0;
        }
        Ok(())
    }

    pub fn record_failure(&mut self, now: i64) {
        self.failures = self.failures.saturating_add(1);
        if self.failures >= PAIRING_MAX_FAILURES {
            self.failures = 0;
            self.locked_until = now.saturating_add(PAIRING_LOCK_SECS);
        }
    }

    pub fn record_success(&mut self) {
        self.failures = 0;
        self.locked_until = 0;
    }

    pub fn is_locked(&self, now: i64) -> bool {
        self.locked_until > now
    }
}

/// Panel-side pairing without a listener. The entered short code (or pairing
/// link) resolves the node offer, derives the one-time join token and stores a
/// token-only node record. The outbound node agent registers with that token
/// later; no connection to the node is made and no node port must be open.
/// The code is consumed once and a derived token can only exist once.
pub fn register_pairing_token_node(
    registry: &mut NodeRegistry,
    offers: &mut PairingOffers,
    input: &str,
    now: i64,
) -> Result<NodeRecord, String> {
    let (code, offer, index) = offers.resolve(input, now)?;
    let join_token = pairing_join_token(&code)?;
    if !hash_matches(&offer.join_token_hash, &join_token) {
        return Err(INVALID_CODE.to_string());
    }
    if registry
        .nodes
        .iter()
        .any(|record| record.verify_token(&join_token))
    {
        return Err(USED_CODE.to_string());
    }
    let id = loop {
        let candidate = format!("node-{}", &crate::node::token::generate()[..12]);
        if registry.find(&candidate).is_none() && candidate != crate::node::LOCAL_NODE_ID {
            break candidate;
        }
    };
    let record = NodeRecord {
        id,
        name: offer.node_name.clone(),
        address: offer.address.clone(),
        certificate_fingerprint: String::new(),
        agent_version: String::new(),
        protocol_version: PROTOCOL_VERSION,
        last_seen: 0,
        status: NodeStatus::Unknown,
        token_hash: hash_token(&join_token),
        ..Default::default()
    };
    registry.add(record.clone())?;
    offers.mark_used(&offer, index, now);
    Ok(record)
}

/// Panel-side pairing enrollment over the legacy node listener. The entered
/// short code (or pairing link) resolves the node's HTTPS address, port and
/// certificate fingerprint, then runs the regular pinned-TLS enrollment. The
/// code is consumed once.
#[allow(clippy::too_many_arguments)]
pub fn enroll_panel_with_pairing(
    transport: &dyn NodeTransport,
    registry: &mut NodeRegistry,
    offers: &mut PairingOffers,
    panel_token: &NodeToken,
    panel_certificate_fingerprint: &str,
    input: &str,
    now: i64,
) -> Result<NodeRecord, String> {
    let (code, offer, index) = offers.resolve(input, now)?;
    let join_token = pairing_join_token(&code)?;
    if !hash_matches(&offer.join_token_hash, &join_token) {
        return Err(INVALID_CODE.to_string());
    }
    let request = panel_enrollment_request(
        &offer.node_name,
        &offer.address,
        &offer.certificate_fingerprint,
        &join_token,
        panel_token,
        panel_certificate_fingerprint,
    )?;
    let target = NodeTarget {
        address: request.address.clone(),
        certificate_fingerprint: request.certificate_fingerprint.clone(),
    };
    let response = transport.enroll(&target, &request)?;
    if response.protocol_version != PROTOCOL_VERSION {
        return Err(format!(
            "unsupported node protocol version {}; expected {PROTOCOL_VERSION}",
            response.protocol_version
        ));
    }
    if !response.ok {
        return Err(response
            .error
            .unwrap_or_else(|| "the node refused pairing".to_string()));
    }
    let enrolled = response
        .node
        .ok_or_else(|| "the node returned no identity".to_string())?;
    if enrolled.id.trim().is_empty() || enrolled.name.trim().is_empty() {
        return Err("the node returned an invalid identity".to_string());
    }
    let returned_fingerprint = tls::normalize_fingerprint(&enrolled.certificate_fingerprint)?;
    if returned_fingerprint != request.certificate_fingerprint {
        return Err("the node certificate fingerprint changed during enrollment".to_string());
    }
    if registry.find(&enrolled.id).is_some() {
        return Err("a node with that id is already enrolled".to_string());
    }
    offers.mark_used(&offer, index, now);
    let record = NodeRecord {
        id: enrolled.id,
        name: enrolled.name,
        address: request.address,
        certificate_fingerprint: returned_fingerprint,
        agent_version: enrolled.agent_version,
        protocol_version: response.protocol_version,
        last_seen: now,
        status: NodeStatus::Online,
        token_hash: hash_token(&join_token),
        ..Default::default()
    };
    registry.add(record.clone())?;
    Ok(record)
}

/// Node side of a pairing enrollment: finds the matching unused offer by the
/// derived one-time token hash, checks expiry, accepts the enrollment and
/// marks the offer used.
pub fn accept_panel_pairing(
    offers: &mut PairingOffers,
    request: &crate::node::enroll::EnrollmentRequest,
    identity: &NodeIdentity,
    now: i64,
) -> Result<NodeEnrollmentResult, String> {
    let index = offers
        .offers
        .iter()
        .position(|offer| hash_matches(&offer.join_token_hash, &request.join_token))
        .ok_or_else(|| "the pairing code does not match this node".to_string())?;
    let offer = &offers.offers[index];
    if offer.used_at.is_some() {
        return Err(USED_CODE.to_string());
    }
    if now >= offer.expires_at {
        return Err(INVALID_CODE.to_string());
    }
    let expected_hash = offer.join_token_hash.clone();
    let result = accept_panel_enrollment_with_hash(request, identity, &expected_hash)?;
    offers.offers[index].used_at = Some(now);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::enroll::{EnrolledNode, EnrollmentRequest, EnrollmentResponse};
    use crate::node::tls::TlsIdentity;
    use crate::node::wire::{WireRequest, WireResponse};
    use std::sync::Mutex;

    const NOW: i64 = 1_800_000_000;
    const ADDRESS: &str = "https://node.example.test:38412";
    const FINGERPRINT: &str = "abababababababababababababababababababababababababababababababab";

    struct FakeTransport {
        response: Mutex<Option<Result<EnrollmentResponse, String>>>,
        targets: Mutex<Vec<NodeTarget>>,
        requests: Mutex<Vec<EnrollmentRequest>>,
    }

    impl FakeTransport {
        fn ok(node_id: &str, name: &str) -> Self {
            Self {
                response: Mutex::new(Some(Ok(EnrollmentResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    node: Some(EnrolledNode {
                        id: node_id.to_string(),
                        name: name.to_string(),
                        agent_version: crate::version::VERSION.to_string(),
                        certificate_fingerprint: FINGERPRINT.to_string(),
                    }),
                    error: None,
                }))),
                targets: Mutex::new(Vec::new()),
                requests: Mutex::new(Vec::new()),
            }
        }

        fn failing(error: &str) -> Self {
            Self {
                response: Mutex::new(Some(Err(error.to_string()))),
                targets: Mutex::new(Vec::new()),
                requests: Mutex::new(Vec::new()),
            }
        }
    }

    impl NodeTransport for FakeTransport {
        fn enroll(
            &self,
            target: &NodeTarget,
            request: &EnrollmentRequest,
        ) -> Result<EnrollmentResponse, String> {
            self.targets.lock().unwrap().push(target.clone());
            self.requests.lock().unwrap().push(request.clone());
            self.response
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| Err("no fake response".to_string()))
        }

        fn call(
            &self,
            _target: &NodeTarget,
            _node_token_hash: &str,
            _panel_token: &str,
            _request: &WireRequest,
        ) -> Result<WireResponse, String> {
            Err("no fake call".to_string())
        }
    }

    fn identity() -> NodeIdentity {
        NodeIdentity {
            id: "node-1".to_string(),
            name: "Build machine".to_string(),
        }
    }

    fn panel_token() -> NodeToken {
        NodeToken::from_value(&"aa".repeat(32))
    }

    fn panel_fingerprint() -> String {
        "cd".repeat(32)
    }

    #[test]
    fn pairing_code_is_eight_readable_random_characters() {
        let first = generate_pairing_code();
        let second = generate_pairing_code();
        assert_eq!(first.len(), 8);
        assert_eq!(second.len(), 8);
        assert_ne!(first, second, "codes must come from random bytes");
        for character in first.chars() {
            assert!(PAIRING_ALPHABET.contains(&(character as u8)));
            assert!(!"0O1I".contains(character));
        }
        assert_eq!(
            normalize_pairing_code("abcd-efgh"),
            Some("ABCDEFGH".to_string())
        );
        assert_eq!(
            normalize_pairing_code("abcd efgh"),
            Some("ABCDEFGH".to_string())
        );
        assert_eq!(format_pairing_code("ABCDEFGH"), "ABCD-EFGH");
        assert_eq!(normalize_pairing_code("ABCD-EFG"), None);
        assert_eq!(normalize_pairing_code("ABCD-EFG0"), None);
        assert_eq!(normalize_pairing_code("ABCD-EFGI"), None);
        assert_eq!(normalize_pairing_code("ABCD-EFGO"), None);
        assert_eq!(normalize_pairing_code("ABCD-EFG1"), None);
        let token = pairing_join_token("ABCD-EFGH").unwrap();
        assert_eq!(token.len(), 64);
        assert_eq!(token, pairing_join_token("abcdefgh").unwrap());
    }

    #[test]
    fn offer_carries_address_port_and_fingerprint_but_never_the_raw_code() {
        let mut offers = PairingOffers::default();
        let issued = offers
            .issue(
                &identity(),
                ADDRESS,
                38412,
                FINGERPRINT,
                NOW,
                PAIRING_TTL_SECS,
            )
            .unwrap();
        assert_eq!(issued.offer.address, ADDRESS);
        assert_eq!(issued.offer.port, 38412);
        assert_eq!(issued.offer.certificate_fingerprint, FINGERPRINT);
        assert_eq!(issued.offer.expires_at, NOW + 600);
        assert_eq!(issued.offer.node_name, "Build machine");
        assert!(!issued.offer.code_hash.contains(&issued.code));
        assert!(!issued.offer.join_token_hash.contains(&issued.code));
        assert!(!format!("{issued:?}").contains(&issued.code));
        let json = serde_json::to_string(&offers).unwrap();
        assert!(
            !json.contains(&issued.code),
            "raw pairing code must not be stored"
        );
        assert!(offers
            .check_code(
                &format!("{}-{}", &issued.code[..4], &issued.code[4..]),
                NOW + 1
            )
            .is_ok());
    }

    #[test]
    fn code_expires_after_ten_minutes_and_is_single_use() {
        let mut offers = PairingOffers::default();
        let issued = offers
            .issue(
                &identity(),
                ADDRESS,
                38412,
                FINGERPRINT,
                NOW,
                PAIRING_TTL_SECS,
            )
            .unwrap();
        assert_eq!(
            offers.check_code(&issued.code, NOW + 599).unwrap().used_at,
            None
        );
        assert_eq!(
            offers.check_code(&issued.code, NOW + 600).unwrap_err(),
            INVALID_CODE
        );
        assert!(offers.redeem_code(&issued.code, NOW + 10).is_ok());
        assert_eq!(
            offers.redeem_code(&issued.code, NOW + 11).unwrap_err(),
            USED_CODE
        );
        assert_eq!(
            offers.check_code("ZZZZ-ZZZZ", NOW).unwrap_err(),
            INVALID_CODE
        );
        assert!(offers
            .issue(
                &identity(),
                "http://192.168.1.20:38412",
                38412,
                FINGERPRINT,
                NOW,
                PAIRING_TTL_SECS
            )
            .unwrap_err()
            .contains("plain HTTP"));
        assert!(offers
            .issue(
                &identity(),
                ADDRESS,
                38412,
                FINGERPRINT,
                NOW,
                PAIRING_TTL_SECS + 1
            )
            .is_err());
        assert!(offers
            .issue(
                &identity(),
                "https://[::1]:38412",
                38412,
                FINGERPRINT,
                NOW,
                PAIRING_TTL_SECS
            )
            .is_ok());
    }

    #[test]
    fn pairing_link_round_trips_and_can_only_be_used_once() {
        let mut offers = PairingOffers::default();
        let issued = offers
            .issue(
                &identity(),
                ADDRESS,
                38412,
                FINGERPRINT,
                NOW,
                PAIRING_TTL_SECS,
            )
            .unwrap();
        let link = issued.pairing_link().unwrap();
        let parsed = parse_pairing_link(&link).unwrap();
        assert_eq!(parsed.code, issued.code);
        assert_eq!(parsed.address, ADDRESS);
        assert_eq!(parsed.port, 38412);
        assert_eq!(parsed.certificate_fingerprint, FINGERPRINT);
        assert_eq!(parsed.expires_at, NOW + 600);
        assert_eq!(
            parse_pairing_link("crafthost-pair:not-base64").unwrap_err(),
            INVALID_CODE
        );
        // Tampering with the fingerprint or dropping HTTPS must not parse.
        let tampered = link.replace("crafthost-pair:", "crafthost-pair:AAAA");
        assert!(parse_pairing_link(&tampered).is_err());

        let transport = FakeTransport::ok("node-1", "Build machine");
        let mut registry = NodeRegistry::default();
        // A link resolves without a local pairing file and consumes the code.
        let record = enroll_panel_with_pairing(
            &transport,
            &mut registry,
            &mut offers,
            &panel_token(),
            &panel_fingerprint(),
            &link,
            NOW + 20,
        )
        .unwrap();
        assert_eq!(record.id, "node-1");
        assert_eq!(record.address, ADDRESS);
        assert_eq!(record.certificate_fingerprint, FINGERPRINT);
        let again = enroll_panel_with_pairing(
            &transport,
            &mut registry,
            &mut offers,
            &panel_token(),
            &panel_fingerprint(),
            &link,
            NOW + 21,
        )
        .unwrap_err();
        assert_eq!(again, USED_CODE);
        assert_eq!(transport.requests.lock().unwrap().len(), 1);

        // A fresh link in a clean panel store cannot be replayed twice.
        let mut fresh_offers = PairingOffers::default();
        let issued = PairingOffers::default()
            .issue(
                &identity(),
                ADDRESS,
                38412,
                FINGERPRINT,
                NOW,
                PAIRING_TTL_SECS,
            )
            .unwrap();
        let link = issued.pairing_link().unwrap();
        let mut registry = NodeRegistry::default();
        enroll_panel_with_pairing(
            &transport,
            &mut registry,
            &mut fresh_offers,
            &panel_token(),
            &panel_fingerprint(),
            &link,
            NOW + 1,
        )
        .unwrap();
        let replay = enroll_panel_with_pairing(
            &transport,
            &mut registry,
            &mut fresh_offers,
            &panel_token(),
            &panel_fingerprint(),
            &link,
            NOW + 2,
        )
        .unwrap_err();
        assert_eq!(replay, USED_CODE);
    }

    #[test]
    fn enroll_panel_with_pairing_uses_pinned_tls_and_derived_token() {
        let mut offers = PairingOffers::default();
        let issued = offers
            .issue(
                &identity(),
                ADDRESS,
                38412,
                FINGERPRINT,
                NOW,
                PAIRING_TTL_SECS,
            )
            .unwrap();
        let transport = FakeTransport::ok("node-1", "Build machine");
        let mut registry = NodeRegistry::default();
        let record = enroll_panel_with_pairing(
            &transport,
            &mut registry,
            &mut offers,
            &panel_token(),
            &panel_fingerprint(),
            &format_pairing_code(&issued.code),
            NOW + 10,
        )
        .unwrap();
        assert_eq!(record.status, NodeStatus::Online);
        let expected_token = pairing_join_token(&issued.code).unwrap();
        assert_eq!(record.token_hash, hash_token(&expected_token));
        assert!(record.verify_token(&expected_token));
        let targets = transport.targets.lock().unwrap();
        assert_eq!(targets[0].address, ADDRESS);
        assert_eq!(targets[0].certificate_fingerprint, FINGERPRINT);
        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests[0].join_token, expected_token);
        assert_eq!(requests[0].address, ADDRESS);
        assert_eq!(requests[0].certificate_fingerprint, FINGERPRINT);
        assert_eq!(requests[0].node_name, "Build machine");
        drop(targets);
        drop(requests);
        let again = enroll_panel_with_pairing(
            &transport,
            &mut registry,
            &mut offers,
            &panel_token(),
            &panel_fingerprint(),
            &issued.code,
            NOW + 11,
        )
        .unwrap_err();
        assert_eq!(again, USED_CODE);
    }

    #[test]
    fn plain_http_pairing_offer_is_refused_before_transport() {
        let mut offers = PairingOffers::default();
        // Simulate a tampered offer file with plain HTTP loopback and no pin.
        let code = generate_pairing_code();
        offers.offers.push(PairingOffer {
            code_hash: pairing_code_hash(&code).unwrap(),
            join_token_hash: pairing_token_hash(&code).unwrap(),
            node_id: "node-1".to_string(),
            node_name: "Build machine".to_string(),
            address: "http://127.0.0.1:38412".to_string(),
            port: 38412,
            certificate_fingerprint: String::new(),
            created_at: NOW,
            expires_at: NOW + PAIRING_TTL_SECS,
            used_at: None,
        });
        let transport = FakeTransport::ok("node-1", "Build machine");
        let mut registry = NodeRegistry::default();
        let error = enroll_panel_with_pairing(
            &transport,
            &mut registry,
            &mut offers,
            &panel_token(),
            &panel_fingerprint(),
            &code,
            NOW,
        )
        .err()
        .unwrap();
        assert_eq!(error, INVALID_CODE);
        assert!(transport.targets.lock().unwrap().is_empty());
        assert!(registry.nodes.is_empty());
        // A fresh in-memory offer with the right endpoint is still refused if
        // the caller tries to use HTTP directly.
        assert!(
            validate_pairing_endpoint("http://127.0.0.1:38412", FINGERPRINT)
                .unwrap_err()
                .contains("plain HTTP")
        );
    }

    #[test]
    fn node_side_accepts_pairing_once_and_rejects_expired_or_reused_codes() {
        let mut offers = PairingOffers::default();
        let issued = offers
            .issue(
                &identity(),
                ADDRESS,
                38412,
                FINGERPRINT,
                NOW,
                PAIRING_TTL_SECS,
            )
            .unwrap();
        let join = pairing_join_token(&issued.code).unwrap();
        let request = panel_enrollment_request(
            "Build machine",
            ADDRESS,
            FINGERPRINT,
            &join,
            &panel_token(),
            &panel_fingerprint(),
        )
        .unwrap();
        assert!(accept_panel_pairing(&mut offers, &request, &identity(), NOW + 600).is_err());
        let accepted = accept_panel_pairing(&mut offers, &request, &identity(), NOW + 5).unwrap();
        assert!(accepted.response.ok);
        assert_eq!(accepted.node_token.as_str(), join);
        let reused = accept_panel_pairing(&mut offers, &request, &identity(), NOW + 6).unwrap_err();
        assert_eq!(reused, USED_CODE);
        let error = accept_panel_pairing(&mut offers, &request, &identity(), NOW + 1)
            .err()
            .unwrap();
        assert_eq!(error, USED_CODE);
    }

    #[test]
    fn limiter_locks_after_five_wrong_codes_and_unlocks_later() {
        let mut limiter = PairingLimiter::default();
        for attempt in 0..PAIRING_MAX_FAILURES {
            let now = NOW + attempt as i64;
            limiter.ensure_allowed(now).unwrap();
            limiter.record_failure(now);
        }
        let last_failure = NOW + (PAIRING_MAX_FAILURES as i64 - 1);
        let unlock_at = last_failure + PAIRING_LOCK_SECS;
        assert!(limiter.is_locked(NOW + 10));
        assert_eq!(limiter.ensure_allowed(NOW + 10).unwrap_err(), LOCKED);
        assert!(limiter.ensure_allowed(unlock_at - 1).is_err());
        assert!(limiter.ensure_allowed(unlock_at).is_ok());
        limiter.record_success();
        assert!(!limiter.is_locked(NOW + 999));
        assert_eq!(limiter.failures, 0);
    }

    #[test]
    fn token_pairing_adds_a_node_without_contacting_a_listener() {
        let mut offers = PairingOffers::default();
        let issued = offers
            .issue(
                &identity(),
                ADDRESS,
                38412,
                FINGERPRINT,
                NOW,
                PAIRING_TTL_SECS,
            )
            .unwrap();
        let mut registry = NodeRegistry::default();
        let record =
            register_pairing_token_node(&mut registry, &mut offers, &issued.code, NOW + 1).unwrap();
        assert_eq!(record.name, "Build machine");
        assert_eq!(record.address, ADDRESS);
        assert!(record.certificate_fingerprint.is_empty());
        assert_eq!(record.status, NodeStatus::Unknown);
        let join_token = pairing_join_token(&issued.code).unwrap();
        assert!(record.verify_token(&join_token));
        assert!(!record.token_hash.contains(&join_token));
        let reuse = register_pairing_token_node(&mut registry, &mut offers, &issued.code, NOW + 2)
            .unwrap_err();
        assert_eq!(reuse, USED_CODE);

        // A pairing link resolves without a local offer and cannot be replayed
        // in a clean panel store either because its token already exists.
        let link_issued = PairingOffers::default()
            .issue(
                &identity(),
                ADDRESS,
                38412,
                FINGERPRINT,
                NOW,
                PAIRING_TTL_SECS,
            )
            .unwrap();
        let link = link_issued.pairing_link().unwrap();
        let mut fresh_offers = PairingOffers::default();
        let mut fresh_registry = NodeRegistry::default();
        let from_link =
            register_pairing_token_node(&mut fresh_registry, &mut fresh_offers, &link, NOW + 3)
                .unwrap();
        assert_eq!(from_link.name, "Build machine");
        let replay =
            register_pairing_token_node(&mut fresh_registry, &mut fresh_offers, &link, NOW + 4)
                .unwrap_err();
        assert_eq!(replay, USED_CODE);
    }

    #[test]
    fn failed_transport_does_not_consume_the_code() {
        let mut offers = PairingOffers::default();
        let issued = offers
            .issue(
                &identity(),
                ADDRESS,
                38412,
                FINGERPRINT,
                NOW,
                PAIRING_TTL_SECS,
            )
            .unwrap();
        let transport = FakeTransport::failing("node is offline");
        let mut registry = NodeRegistry::default();
        let error = enroll_panel_with_pairing(
            &transport,
            &mut registry,
            &mut offers,
            &panel_token(),
            &panel_fingerprint(),
            &issued.code,
            NOW + 1,
        )
        .unwrap_err();
        assert_eq!(error, "node is offline");
        assert!(registry.nodes.is_empty());
        assert!(offers.check_code(&issued.code, NOW + 2).is_ok());
    }

    #[test]
    fn issue_uses_the_node_tls_fingerprint() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-pairing-tls-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let tls = TlsIdentity::load_or_create(&dir, "node", "crafthost-node").unwrap();
        let mut offers = PairingOffers::default();
        let issued = offers
            .issue(
                &identity(),
                "https://127.0.0.1:38412",
                38412,
                &tls.fingerprint,
                NOW,
                PAIRING_TTL_SECS,
            )
            .unwrap();
        assert_eq!(issued.offer.certificate_fingerprint, tls.fingerprint);
        offers.save(&dir).unwrap();
        let loaded = PairingOffers::load(&dir).unwrap();
        assert_eq!(loaded, offers);
        let text = fs::read_to_string(dir.join(PAIRING_FILE)).unwrap();
        assert!(!text.contains(&issued.code));
        let _ = fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod panel_pairing_tests {
    use super::*;

    #[test]
    fn panel_code_is_created_readable_short_lived_and_single_use() {
        let now = 1_700_000_000;
        let mut codes = PanelPairingCodes::default();
        let issued = codes.issue(now, PAIRING_TTL_SECS).unwrap();
        assert_eq!(issued.display_code().len(), 9, "ABCD-EFGH");
        assert!(issued.display_code().contains('-'));
        assert_eq!(issued.remaining_secs(now), PAIRING_TTL_SECS);
        assert_eq!(
            codes.status(&issued.code, now),
            PanelPairingStatus::Active {
                remaining_secs: PAIRING_TTL_SECS
            }
        );
        assert!(codes.check(&issued.code, now).is_ok());
        let redeemed = codes.redeem(&issued.code, now).unwrap();
        assert!(redeemed.is_used());
        assert_eq!(codes.status(&issued.code, now), PanelPairingStatus::Used);
        assert_eq!(
            codes.redeem(&issued.code, now).unwrap_err(),
            PANEL_USED_CODE
        );
        assert_eq!(codes.check(&issued.code, now).unwrap_err(), PANEL_USED_CODE);
        assert_eq!(codes.check("AAAA-BBBB", now).unwrap_err(), INVALID_CODE);
    }

    #[test]
    fn panel_code_expires_and_a_new_code_replaces_old_unused_codes() {
        let now = 1_700_000_000;
        let mut codes = PanelPairingCodes::default();
        let first = codes.issue(now, 60).unwrap();
        assert_eq!(
            codes.status(&first.code, now + 30),
            PanelPairingStatus::Active { remaining_secs: 30 }
        );
        assert_eq!(
            codes.status(&first.code, now + 60),
            PanelPairingStatus::Expired
        );
        assert!(codes.redeem(&first.code, now + 60).is_err());
        let second = codes.issue(now, PAIRING_TTL_SECS).unwrap();
        let third = codes.issue(now, PAIRING_TTL_SECS).unwrap();
        assert_ne!(second.code, third.code);
        assert!(
            codes.check(&second.code, now).is_err(),
            "new code invalidates older unused codes"
        );
        assert!(codes.check(&third.code, now).is_ok());
        codes.expire(&third.code, now + 1);
        assert_eq!(
            codes.status(&third.code, now + 1),
            PanelPairingStatus::Expired
        );
        assert!(codes.issue(now, 0).is_err());
        assert!(codes.issue(now, PAIRING_TTL_SECS + 1).is_err());
    }
}
