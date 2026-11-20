//! HTTP transport, translated from grokcli's `transport.py`: JSON requests and
//! downloads, retries for idempotent requests only, and one mapping from HTTP
//! status to errors. Auth-agnostic: callers pass the `Authorization` header.
//! ureq never forwards `Authorization` on a redirect, which covers grokcli's
//! strip-on-cross-host-redirect handler.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::errors::{Error, Result};

pub const USER_AGENT: &str = concat!("imagine/", env!("CARGO_PKG_VERSION"));
const RETRYABLE_STATUS: [u16; 4] = [500, 502, 503, 504];
/// A 5xx after a POST means the server may already have acted, so replaying
/// it could duplicate an image or video job.
const IDEMPOTENT_METHODS: [&str; 5] = ["GET", "HEAD", "PUT", "DELETE", "OPTIONS"];
const MAX_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ERROR_BYTES: u64 = 64 * 1024;
const QUOTA_KEYWORDS: [&str; 4] = ["quota", "usage limit", "rate limit", "too many requests"];
const BILLING_KEYWORDS: [&str; 5] = ["billing", "balance", "credits", "spend cap", "payment"];
const MODERATION_KEYWORDS: [&str; 4] = ["content policy", "moderation", "safety", "blocked"];

pub type Headers = Vec<(String, String)>;

pub struct HttpClient {
    agent: ureq::Agent,
    max_retries: u32,
    verbose: bool,
}

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn json(&self) -> Result<Value> {
        serde_json::from_slice(&self.body).map_err(|_| {
            let preview: String = String::from_utf8_lossy(&self.body)
                .chars()
                .take(200)
                .collect();
            Error::api(
                format!("Expected a JSON reply from xAI, got: {preview}"),
                Some(self.status),
            )
            .code("invalid_json")
        })
    }
}

/// A human message from an OpenAI-style error body, else the raw text.
pub fn extract_api_message(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body).trim().to_string();
    if text.is_empty() {
        return String::new();
    }
    let clip = |s: &str| s.chars().take(500).collect::<String>();
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return clip(&text);
    };
    match data.get("error") {
        Some(Value::Object(error)) => clip(
            error
                .get("message")
                .or_else(|| error.get("code"))
                .and_then(Value::as_str)
                .unwrap_or(&text),
        ),
        Some(Value::String(error)) => clip(error),
        _ => match data.get("message") {
            Some(Value::String(message)) => clip(message),
            Some(other) => clip(&other.to_string()),
            None => clip(&text),
        },
    }
}

fn unauthorized(status: u16, message: &str) -> Error {
    Error::auth(format!("Authentication failed (HTTP {status}): {message}"))
        .code("unauthorized")
        .status(Some(status))
        .relogin()
        .hint("Run `imagine login` to re-authenticate.")
}

pub fn map_status(status: u16, body: &[u8], retry_after: Option<&str>) -> Error {
    let extracted = extract_api_message(body);
    let message = if extracted.is_empty() {
        format!("HTTP {status}")
    } else {
        extracted
    };
    let lowered = message.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lowered.contains(w));
    match status {
        // api.x.ai answers an unusable bearer with 400 "Incorrect API key provided".
        401 => unauthorized(status, &message),
        400 if has(&["incorrect api key"]) => unauthorized(status, &message),
        403 if has(&QUOTA_KEYWORDS) => {
            Error::quota(format!("Quota exceeded (HTTP 403): {message}"))
                .status(Some(403))
                .code("quota")
        }
        403 if has(&BILLING_KEYWORDS) => {
            Error::quota(format!("Billing problem (HTTP 403): {message}"))
                .status(Some(403))
                .code("billing")
                .hint("Resolve billing/credits at https://x.ai/grok.")
        }
        403 => Error::tier_denied(format!("Access denied (HTTP 403): {message}")).status(Some(403)),
        429 => {
            let wait = retry_after
                .map(|s| format!(" Retry after {s}s."))
                .unwrap_or_default();
            Error::quota(format!("Rate limited (HTTP 429): {message}"))
                .code("rate_limited")
                .status(Some(429))
                .hint(format!(
                    "You hit a rate or usage limit.{wait} Check your plan if it persists."
                ))
        }
        400 | 422 if has(&MODERATION_KEYWORDS) => {
            Error::content_filter(format!("Content blocked (HTTP {status}): {message}"))
                .status(Some(status))
                .code("content_filter")
        }
        _ => Error::api(
            format!("xAI API error (HTTP {status}): {message}"),
            Some(status),
        ),
    }
}

pub fn map_transport(error: &ureq::Transport) -> Error {
    let text = error.to_string();
    let lowered = text.to_ascii_lowercase();
    if lowered.contains("timed out") || lowered.contains("timeout") {
        Error::timeout("Request timed out.").code("timeout")
    } else if lowered.contains("tls") || lowered.contains("certificate") {
        Error::network(format!("TLS error: {text}")).code("tls_error")
    } else {
        Error::network(format!("Could not reach xAI: {text}"))
            .code("network")
            .hint("Check your internet connection or proxy settings.")
    }
}

/// Redacts a bearer for verbose logs, showing at most 4 characters of it.
pub fn mask_auth(auth: Option<&str>) -> String {
    match auth {
        None | Some("") => "(none)".into(),
        Some(value) => match value.strip_prefix("Bearer ") {
            Some(token) if token.len() > 8 => {
                format!("Bearer {}…({} chars)", &token[..4], token.len())
            }
            Some(_) => "Bearer [REDACTED]".into(),
            None => "[REDACTED]".into(),
        },
    }
}

fn backoff_delay(attempt: u32, retry_after: Option<&str>) -> Duration {
    if let Some(seconds) = retry_after.and_then(|s| s.trim().parse::<f64>().ok()) {
        return Duration::from_secs_f64(seconds.clamp(0.1, 30.0));
    }
    Duration::from_secs_f64(0.3 * 2f64.powi(attempt as i32))
}

fn read_capped(response: ureq::Response, cap: u64) -> std::io::Result<Vec<u8>> {
    let mut body = Vec::new();
    response
        .into_reader()
        .take(cap + 1)
        .read_to_end(&mut body)?;
    Ok(body)
}

impl HttpClient {
    pub fn new(timeout: f64, proxy: Option<&str>, max_retries: u32, verbose: bool) -> Result<Self> {
        let mut builder = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs_f64(timeout))
            .user_agent(USER_AGENT);
        builder = match proxy {
            Some(url) => builder.proxy(
                ureq::Proxy::new(url)
                    .map_err(|e| Error::usage(format!("Invalid proxy {url}: {e}")))?,
            ),
            None => builder.try_proxy_from_env(true),
        };
        Ok(HttpClient {
            agent: builder.build(),
            max_retries,
            verbose,
        })
    }

    fn log_request(&self, method: &str, url: &str, headers: &Headers) {
        if self.verbose {
            let auth = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .map(|(_, v)| v.as_str());
            eprintln!("> {method} {url}\n> Authorization: {}", mask_auth(auth));
        }
    }

    /// One request, retrying transient failures for idempotent methods.
    pub fn request(
        &self,
        method: &str,
        url: &str,
        headers: &Headers,
        body: Option<&[u8]>,
    ) -> Result<Response> {
        let method = method.to_ascii_uppercase();
        let idempotent = IDEMPOTENT_METHODS.contains(&method.as_str());
        let mut attempt = 0;
        loop {
            self.log_request(&method, url, headers);
            let mut request = self.agent.request(&method, url);
            for (key, value) in headers {
                request = request.set(key, value);
            }
            let outcome = match body {
                Some(bytes) => request.send_bytes(bytes),
                None => request.call(),
            };
            let can_retry = idempotent && attempt < self.max_retries;
            match outcome {
                Ok(response) => {
                    let status = response.status();
                    let body = read_capped(response, MAX_RESPONSE_BYTES).map_err(|e| {
                        Error::network(format!("Could not read the reply from xAI: {e}"))
                    })?;
                    if body.len() as u64 > MAX_RESPONSE_BYTES {
                        return Err(Error::general(format!(
                            "Response exceeded {MAX_RESPONSE_BYTES} bytes; refusing to buffer."
                        ))
                        .code("response_too_large"));
                    }
                    if self.verbose {
                        eprintln!("< {status} ({} bytes)", body.len());
                    }
                    return Ok(Response { status, body });
                }
                Err(ureq::Error::Status(status, response)) => {
                    let retry_after = response.header("retry-after").map(str::to_string);
                    let body = read_capped(response, MAX_ERROR_BYTES).unwrap_or_default();
                    if self.verbose {
                        eprintln!("< {status} ({} bytes)", body.len());
                    }
                    if RETRYABLE_STATUS.contains(&status) && can_retry {
                        std::thread::sleep(backoff_delay(attempt, retry_after.as_deref()));
                        attempt += 1;
                        continue;
                    }
                    return Err(map_status(status, &body, retry_after.as_deref()));
                }
                Err(ureq::Error::Transport(transport)) => {
                    // A POST may have reached the server before the connection dropped.
                    if can_retry {
                        std::thread::sleep(backoff_delay(attempt, None));
                        attempt += 1;
                        continue;
                    }
                    return Err(map_transport(&transport));
                }
            }
        }
    }

    pub fn request_json(
        &self,
        method: &str,
        url: &str,
        json_body: Option<&Value>,
        headers: &Headers,
    ) -> Result<Value> {
        let mut merged = headers.clone();
        let body = json_body.map(|value| value.to_string().into_bytes());
        if body.is_some()
            && !merged
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            merged.push(("Content-Type".into(), "application/json".into()));
        }
        self.request(method, url, &merged, body.as_deref())?.json()
    }

    /// Streams `url` to `dest` through a temp file and a rename.
    pub fn download(&self, url: &str, dest: &Path) -> Result<PathBuf> {
        if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| {
                Error::general(format!("Could not create {}: {e}", parent.display()))
            })?;
        }
        self.log_request("GET", url, &Vec::new());
        let response = match self.agent.get(url).call() {
            Ok(response) => response,
            Err(ureq::Error::Status(status, response)) => {
                let retry_after = response.header("retry-after").map(str::to_string);
                let body = read_capped(response, MAX_ERROR_BYTES).unwrap_or_default();
                return Err(map_status(status, &body, retry_after.as_deref()));
            }
            Err(ureq::Error::Transport(transport)) => return Err(map_transport(&transport)),
        };
        let name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let temp = dest.with_file_name(format!("{name}.part.{}", std::process::id()));
        let copied = std::fs::File::create(&temp)
            .and_then(|mut file| std::io::copy(&mut response.into_reader(), &mut file).map(|_| ()))
            .and_then(|()| std::fs::rename(&temp, dest));
        if let Err(e) = copied {
            let _ = std::fs::remove_file(&temp);
            return Err(Error::network(format!("Could not download {url}: {e}")));
        }
        Ok(dest.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_like_grokcli() {
        assert!(map_status(401, b"", None).relogin_required);
        let bad_key = map_status(
            400,
            br#"{"error":"Incorrect API key provided: in***ey."}"#,
            None,
        );
        assert_eq!(bad_key.code.as_deref(), Some("unauthorized"));
        assert_eq!(bad_key.exit_code, crate::errors::ExitCode::Auth);
        assert_ne!(
            map_status(400, b"bad aspect", None).code.as_deref(),
            Some("unauthorized")
        );
        assert_eq!(
            map_status(401, b"", None).message,
            "Authentication failed (HTTP 401): HTTP 401"
        );
        let quota = map_status(403, br#"{"error":{"message":"Usage limit reached"}}"#, None);
        assert_eq!(quota.exit_code, crate::errors::ExitCode::Quota);
        assert_eq!(
            map_status(403, b"payment required", None).code.as_deref(),
            Some("billing")
        );
        assert!(map_status(403, b"nope", None).entitlement_denied);
        let limited = map_status(429, b"", Some("7"));
        assert!(limited.hint.unwrap().contains("Retry after 7s."));
        let blocked = map_status(400, br#"{"error":"Blocked by moderation"}"#, None);
        assert_eq!(blocked.exit_code, crate::errors::ExitCode::ContentFilter);
        let other = map_status(400, br#"{"message":"bad aspect"}"#, None);
        assert_eq!(other.message, "xAI API error (HTTP 400): bad aspect");
        assert_eq!(other.status_code, Some(400));
    }

    #[test]
    fn messages_bearers_and_backoff() {
        assert_eq!(extract_api_message(br#"{"error":{"code":"x1"}}"#), "x1");
        assert_eq!(extract_api_message(b"  plain  "), "plain");
        assert_eq!(extract_api_message(b""), "");
        assert_eq!(
            mask_auth(Some("Bearer abcdefghijkl")),
            "Bearer abcd…(12 chars)"
        );
        assert_eq!(mask_auth(Some("Bearer short")), "Bearer [REDACTED]");
        assert_eq!(mask_auth(None), "(none)");
        assert_eq!(backoff_delay(2, None), Duration::from_secs_f64(1.2));
        assert_eq!(backoff_delay(0, Some("99")), Duration::from_secs(30));
    }
}
