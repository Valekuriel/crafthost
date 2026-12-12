//! In-app feedback that uses the Crafthost site's public feedback form.
//!
//! The site owns the only feedback API. It accepts a URL-encoded form at
//! `POST /api/feedback`, requires a category from `bug|idea|praise` and a 1-5
//! rating, and answers with `{"ok":true,"id":...}` or
//! `{"ok":false,"error":"..."}`. This module speaks that exact contract; it
//! does not add a desktop-only endpoint or a second inbox.

use std::fmt::Write as _;
use std::time::Duration;

use serde::Deserialize;

use crate::app::Async;

/// The production feedback route, on the same site the updater uses.
pub const FEEDBACK_URL: &str = "https://crafthost-ra09ml.freebuff.site/api/feedback";
/// The site's real message limits. They are enforced in the form so the user
/// sees the problem before a round trip.
pub const MIN_MESSAGE_CHARS: usize = 10;
pub const MAX_MESSAGE_CHARS: usize = 2000;
pub const MAX_CONTACT_CHARS: usize = 200;

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_BYTES: u64 = 16 * 1024;

/// The three choices the feature asks for. The site's third stored category is
/// `praise`; "Other" uses it because the website accepts no fourth value and
/// the site must not be changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Category {
    #[default]
    Bug,
    Idea,
    Other,
}

impl Category {
    pub const ALL: [Self; 3] = [Self::Bug, Self::Idea, Self::Other];

    pub fn label(self) -> &'static str {
        match self {
            Self::Bug => "Bug",
            Self::Idea => "Idea",
            Self::Other => "Other",
        }
    }

    /// The exact value the website stores. `other` is not an accepted value.
    pub fn site_value(self) -> &'static str {
        match self {
            Self::Bug => "bug",
            Self::Idea => "idea",
            Self::Other => "praise",
        }
    }
}

/// What the user typed. No system details, server state or identifiers are
/// added on the way out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub category: Category,
    /// The website form requires this. The app asks for it so every entry is
    /// honest instead of carrying an invented value.
    pub rating: u8,
    pub message: String,
    pub email: String,
}

impl Draft {
    pub fn message_units(&self) -> usize {
        message_units(&self.message)
    }

    pub fn message_is_valid(&self) -> bool {
        message_is_valid(&self.message)
    }

    pub fn can_send(&self) -> bool {
        self.message_is_valid() && (1..=5).contains(&self.rating)
    }
}

pub fn message_is_valid(message: &str) -> bool {
    let units = message_units(message);
    (MIN_MESSAGE_CHARS..=MAX_MESSAGE_CHARS).contains(&units)
}

/// The site trims the message and then checks JavaScript's `String.length`,
/// which counts UTF-16 code units. Use the same count so an emoji cannot make
/// the app accept a message the site rejects.
pub fn message_units(message: &str) -> usize {
    message.trim().encode_utf16().count()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub id: Option<i64>,
}

#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    id: Option<i64>,
}

/// State for the small feedback panel. The request runs on an `Async` slot so
/// the UI thread never waits for the network.
pub struct FeedbackUi {
    pub open: bool,
    pub category: Category,
    /// Zero means no rating has been chosen yet.
    pub rating: u8,
    pub message: String,
    pub email: String,
    pub success: bool,
    pub error: Option<String>,
    pub send: Async<Receipt>,
    /// Production uses `FEEDBACK_URL`; tests point this at a loopback server.
    pub endpoint: String,
}

impl Default for FeedbackUi {
    fn default() -> Self {
        Self {
            open: false,
            category: Category::default(),
            rating: 0,
            message: String::new(),
            email: String::new(),
            success: false,
            error: None,
            send: Async::new(),
            endpoint: FEEDBACK_URL.to_string(),
        }
    }
}

impl FeedbackUi {
    pub fn sending(&self) -> bool {
        self.send.running()
    }

    pub fn draft(&self) -> Draft {
        Draft {
            category: self.category,
            rating: self.rating,
            message: self.message.clone(),
            email: self.email.clone(),
        }
    }

    pub fn message_units(&self) -> usize {
        message_units(&self.message)
    }

    pub fn message_is_valid(&self) -> bool {
        message_is_valid(&self.message)
    }

    pub fn can_send(&self) -> bool {
        !self.sending() && self.message_is_valid() && (1..=5).contains(&self.rating)
    }

    /// A new edit replaces the result of the last attempt; an old "sent" or
    /// error must not describe text the user has already changed.
    pub fn clear_result(&mut self) {
        if !self.sending() {
            self.success = false;
            self.error = None;
        }
    }
}

/// Send one feedback entry through the same route the website uses.
pub fn submit(endpoint: &str, draft: &Draft) -> Result<Receipt, String> {
    if !draft.message_is_valid() {
        return Err(format!(
            "Write a message of at least {MIN_MESSAGE_CHARS} and at most {MAX_MESSAGE_CHARS} characters."
        ));
    }
    if !(1..=5).contains(&draft.rating) {
        return Err("Choose a rating from 1 to 5 stars.".to_string());
    }
    let origin = origin_of(endpoint)?;
    let body = form_body(draft);

    let mut response = ureq::post(endpoint)
        .config()
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_recv_response(Some(HTTP_TIMEOUT))
        .timeout_global(Some(HTTP_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .header("User-Agent", "Crafthost")
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        // The website's worker accepts a same-origin form post only. A native
        // client must state the site origin exactly as the browser does.
        .header("Origin", &origin)
        .send(body)
        .map_err(|_| {
            "Could not reach the Crafthost site. Check your internet connection and try again."
                .to_string()
        })?;

    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE_BYTES)
        .read_to_string()
        .map_err(|_| {
            "The Crafthost site closed the connection before it confirmed the message. Try again."
                .to_string()
        })?;
    let reply: Option<Reply> = serde_json::from_str(&text).ok();

    if (200..300).contains(&status) && reply.as_ref().is_some_and(|reply| reply.ok) {
        return Ok(Receipt {
            id: reply.and_then(|reply| reply.id),
        });
    }

    if let Some(error) = reply
        .and_then(|reply| reply.error)
        .map(|error| error.trim().to_string())
        .filter(|error| !error.is_empty())
    {
        return Err(error);
    }

    let reason = match status {
        400 => "The site rejected the message. Check the fields and try again.",
        403 => "The site refused the request.",
        429 => "Too many messages were sent. Try again later.",
        500..=599 => "The site had a problem saving the message. Try again later.",
        _ => "The site did not accept the message.",
    };
    Err(format!("{reason} (HTTP {status})"))
}

fn origin_of(endpoint: &str) -> Result<String, String> {
    let (scheme, rest) = endpoint
        .split_once("://")
        .ok_or_else(|| "The feedback address is not a full URL.".to_string())?;
    if scheme != "http" && scheme != "https" {
        return Err("The feedback address must start with http:// or https://.".to_string());
    }
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty() {
        return Err("The feedback address has no host.".to_string());
    }
    Ok(format!("{scheme}://{host}"))
}

/// Serialize the same fields the website's `FormData` sends, including the
/// empty honeypot field. The app has no name field, so `name` stays empty.
pub fn form_body(draft: &Draft) -> String {
    let mut body = String::new();
    push_field(&mut body, "name", "");
    push_field(&mut body, "email", &draft.email);
    push_field(&mut body, "category", draft.category.site_value());
    push_field(&mut body, "rating", &draft.rating.to_string());
    push_field(&mut body, "message", &draft.message);
    push_field(&mut body, "website", "");
    body
}

fn push_field(body: &mut String, name: &str, value: &str) {
    if !body.is_empty() {
        body.push('&');
    }
    body.push_str(name);
    body.push('=');
    body.push_str(&form_encode(value));
}

fn form_encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(*byte as char)
            }
            b' ' => encoded.push('+'),
            other => {
                let _ = write!(&mut encoded, "%{other:02X}");
            }
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> Draft {
        Draft {
            category: Category::Bug,
            rating: 4,
            message: "The Help screen is hard to read.".to_string(),
            email: "alex@example.com".to_string(),
        }
    }

    #[test]
    fn the_third_category_uses_the_only_valid_site_value() {
        assert_eq!(Category::Bug.site_value(), "bug");
        assert_eq!(Category::Idea.site_value(), "idea");
        assert_eq!(Category::Other.site_value(), "praise");
        assert_eq!(Category::ALL.map(Category::label), ["Bug", "Idea", "Other"]);
    }

    #[test]
    fn the_form_body_has_the_website_fields_and_encoding() {
        let body = form_body(&draft());
        assert_eq!(
            body,
            "name=&email=alex%40example.com&category=bug&rating=4&message=The+Help+screen+is+hard+to+read.&website="
        );
        assert_eq!(form_body(&draft()).matches('&').count(), 5);
    }

    #[test]
    fn the_origin_is_taken_from_the_real_endpoint() {
        assert_eq!(
            origin_of(FEEDBACK_URL).unwrap(),
            "https://crafthost-ra09ml.freebuff.site"
        );
        assert_eq!(
            origin_of("http://127.0.0.1:1234/api/feedback").unwrap(),
            "http://127.0.0.1:1234"
        );
        assert!(origin_of("not a url").is_err());
    }

    #[test]
    fn message_length_matches_the_site_and_rejects_short_text() {
        let mut draft = draft();
        draft.message = "123456789".to_string();
        assert!(!draft.message_is_valid());
        draft.message = "1234567890".to_string();
        assert!(draft.message_is_valid());
        draft.message = "\u{1F980}".repeat(1000);
        assert_eq!(draft.message_units(), 2000);
        assert!(draft.message_is_valid());
        draft.message.push('\u{1F980}');
        assert!(!draft.message_is_valid());
        draft.rating = 0;
        assert!(!draft.can_send());
    }
}
