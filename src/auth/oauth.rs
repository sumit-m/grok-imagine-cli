//! The xAI Grok OAuth 2.0 (PKCE) protocol, translated from grokcli's
//! `auth/oauth.py`: constants, discovery, code exchange, refresh. Its quirks:
//! `plan=generic` on the authorize request is mandatory, and the token
//! exchange must echo `code_challenge` + `code_challenge_method`.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::errors::{Error, ExitCode, Result};
use crate::transport::HttpClient;

pub const CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
pub const ISSUER: &str = "https://auth.x.ai";
pub const SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";
pub const REDIRECT_HOST: &str = "127.0.0.1";
pub const REDIRECT_PORT: u16 = 56121;
pub const REDIRECT_PATH: &str = "/callback";
const AUTHORIZE_PLAN: &str = "generic";
const AUTHORIZE_REFERRER: &str = "imagine";
/// Refresh the access token this many seconds before its stated expiry.
pub const ACCESS_TOKEN_REFRESH_SKEW_SECONDS: u64 = 300;

#[derive(Debug, Clone, PartialEq)]
pub struct Discovery {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TokenBlock {
    pub access_token: String,
    pub refresh_token: String,
    pub id_token: String,
    pub token_type: String,
    pub expires_in: Option<f64>,
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("the system random source failed");
    bytes
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A high-entropy PKCE `code_verifier` (RFC 7636): Python's `token_urlsafe(64)`.
pub fn generate_code_verifier() -> String {
    let verifier = URL_SAFE_NO_PAD.encode(random_bytes::<64>());
    verifier.chars().take(128).collect()
}

pub fn code_challenge(code_verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(code_verifier.as_bytes()))
}

pub fn random_state() -> String {
    hex(&random_bytes::<16>())
}

/// Python's `urllib.parse.quote_plus`.
pub fn quote_plus(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn urlencode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", quote_plus(k), quote_plus(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Python's `unquote_plus`.
pub fn unquote_plus(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match std::str::from_utf8(&bytes[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                {
                    Some(byte) => {
                        out.push(byte);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Python's `parse_qs`, keeping the first value of each key.
pub fn parse_qs_first(query: &str, key: &str) -> Option<String> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('=').or(Some((pair, ""))))
        .find(|(k, v)| unquote_plus(k) == key && !v.is_empty())
        .map(|(_, v)| unquote_plus(v))
}

pub fn host_of(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest
        .split(['/', '?', '#'])
        .next()?
        .rsplit('@')
        .next()?
        .split(':')
        .next()?
        .to_ascii_lowercase();
    Some((scheme.to_ascii_lowercase(), host))
}

/// Rejects any OIDC endpoint that is not HTTPS on x.ai: the token endpoint
/// later receives the refresh token on every refresh.
pub fn validate_endpoint(url: &str, field: &str) -> Result<String> {
    match host_of(url) {
        Some((scheme, host))
            if scheme == "https" && (host == "x.ai" || host.ends_with(".x.ai")) =>
        {
            Ok(url.to_string())
        }
        _ => Err(Error::auth(format!(
            "xAI OIDC {field} is not on the xAI origin: {url:?}."
        ))
        .code("xai_discovery_invalid")),
    }
}

pub fn default_discovery() -> Discovery {
    Discovery {
        authorization_endpoint: format!("{ISSUER}/oauth2/authorize"),
        token_endpoint: format!("{ISSUER}/oauth2/token"),
    }
}

/// The OIDC discovery document's endpoints, else the hardcoded defaults.
pub fn discover(client: &HttpClient) -> Result<Discovery> {
    let url = format!("{ISSUER}/.well-known/openid-configuration");
    let Ok(payload) = client.request_json("GET", &url, None, &Vec::new()) else {
        return Ok(default_discovery());
    };
    let field = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    match (field("authorization_endpoint"), field("token_endpoint")) {
        (Some(authorize), Some(token)) => Ok(Discovery {
            authorization_endpoint: validate_endpoint(authorize, "authorization_endpoint")?,
            token_endpoint: validate_endpoint(token, "token_endpoint")?,
        }),
        _ => Ok(default_discovery()),
    }
}

pub fn build_authorize_url(
    endpoint: &str,
    redirect_uri: &str,
    challenge: &str,
    state: &str,
    nonce: &str,
) -> String {
    let query = urlencode(&[
        ("response_type", "code"),
        ("client_id", CLIENT_ID),
        ("redirect_uri", redirect_uri),
        ("scope", SCOPE),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
        ("state", state),
        ("nonce", nonce),
        ("plan", AUTHORIZE_PLAN),
        ("referrer", AUTHORIZE_REFERRER),
    ]);
    format!("{endpoint}?{query}")
}

fn post_token_form(
    client: &HttpClient,
    token_endpoint: &str,
    form: &[(&str, &str)],
    action: &str,
) -> Result<Value> {
    let headers = vec![
        (
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        ),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let body = urlencode(form).into_bytes();
    let response = client
        .request("POST", token_endpoint, &headers, Some(&body))
        .map_err(|error| {
            if error.is_auth() && error.status_code == Some(401) {
                // A 401 from the token endpoint means the grant is dead.
                return Error::auth(format!("xAI {action} failed (HTTP 401): {}", error.message))
                    .code("xai_grant_invalid")
                    .relogin();
            }
            if error.exit_code == ExitCode::General && error.status_code.is_some() {
                let relogin = matches!(error.status_code, Some(400 | 422))
                    || error.message.to_ascii_lowercase().contains("invalid_grant");
                let mapped = Error::auth(format!("xAI {action} failed: {}", error.message))
                    .code("xai_grant_invalid")
                    .status(error.status_code);
                return if relogin { mapped.relogin() } else { mapped };
            }
            error
        })?;
    match response.json()? {
        payload @ Value::Object(_) => Ok(payload),
        _ => Err(
            Error::auth(format!("xAI {action} returned a non-object response."))
                .code("xai_token_invalid"),
        ),
    }
}

fn require_tokens(payload: &Value, require_refresh: bool, action: &str) -> Result<()> {
    let present = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|v| !v.trim().is_empty())
    };
    if !present("access_token") {
        return Err(
            Error::auth(format!("xAI {action} did not return an access_token."))
                .code("xai_token_invalid"),
        );
    }
    if require_refresh && !present("refresh_token") {
        return Err(
            Error::auth(format!("xAI {action} did not return a refresh_token."))
                .code("xai_token_invalid"),
        );
    }
    Ok(())
}

pub fn exchange_code(
    client: &HttpClient,
    token_endpoint: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
    challenge: &str,
) -> Result<Value> {
    if code_verifier.is_empty() {
        return Err(
            Error::auth("PKCE code_verifier is empty (internal error).").code("xai_pkce_missing")
        );
    }
    let payload = post_token_form(
        client,
        token_endpoint,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", CLIENT_ID),
            ("code_verifier", code_verifier),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
        ],
        "token exchange",
    )?;
    require_tokens(&payload, true, "token exchange")?;
    Ok(payload)
}

/// A refresh reply may omit `refresh_token`; the caller keeps the old one.
pub fn refresh(client: &HttpClient, token_endpoint: &str, refresh_token: &str) -> Result<Value> {
    if refresh_token.is_empty() {
        return Err(
            Error::auth("Stored credentials have no refresh_token; run `imagine login`.")
                .code("xai_refresh_missing")
                .relogin(),
        );
    }
    let payload = post_token_form(
        client,
        token_endpoint,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", CLIENT_ID),
            ("refresh_token", refresh_token),
        ],
        "token refresh",
    )?;
    require_tokens(&payload, false, "token refresh")?;
    Ok(payload)
}

/// The stored token block, keeping the previous refresh and id tokens when
/// the reply omits them.
pub fn normalize_tokens(payload: &Value, previous: Option<&TokenBlock>) -> TokenBlock {
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let previous = previous.cloned().unwrap_or_default();
    TokenBlock {
        access_token: text("access_token").unwrap_or_default(),
        refresh_token: text("refresh_token").unwrap_or(previous.refresh_token),
        id_token: text("id_token").unwrap_or(previous.id_token),
        token_type: text("token_type").unwrap_or_else(|| "Bearer".to_string()),
        expires_in: payload
            .get("expires_in")
            .and_then(Value::as_f64)
            .or(previous.expires_in),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pkce_matches_rfc_7636_appendix_b() {
        assert_eq!(
            code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let verifier = generate_code_verifier();
        assert_eq!(verifier.len(), 86);
        assert_eq!(random_state().len(), 32);
    }

    #[test]
    fn the_authorize_url_matches_grokcli() {
        let url = build_authorize_url(
            "https://auth.x.ai/oauth2/authorize",
            "http://127.0.0.1:56121/callback",
            "chal",
            "st",
            "no",
        );
        assert_eq!(
            url,
            "https://auth.x.ai/oauth2/authorize?response_type=code&client_id=b1a00492-073a-47ea-816f-4c329264a828\
             &redirect_uri=http%3A%2F%2F127.0.0.1%3A56121%2Fcallback\
             &scope=openid+profile+email+offline_access+grok-cli%3Aaccess+api%3Aaccess\
             &code_challenge=chal&code_challenge_method=S256&state=st&nonce=no&plan=generic&referrer=imagine"
        );
    }

    #[test]
    fn endpoints_are_pinned_to_x_ai() {
        assert!(validate_endpoint("https://auth.x.ai/oauth2/token", "t").is_ok());
        assert!(validate_endpoint("https://x.ai/t", "t").is_ok());
        assert!(validate_endpoint("http://auth.x.ai/t", "t").is_err());
        assert!(validate_endpoint("https://auth.x.ai.evil.com/t", "t").is_err());
        assert!(validate_endpoint("https://evil.com/?x.ai", "t").is_err());
        assert_eq!(
            validate_endpoint("https://e.com", "t")
                .unwrap_err()
                .code
                .as_deref(),
            Some("xai_discovery_invalid")
        );
    }

    #[test]
    fn normalize_keeps_previous_tokens() {
        let previous = TokenBlock {
            refresh_token: "r1".into(),
            id_token: "i1".into(),
            expires_in: Some(10.0),
            ..TokenBlock::default()
        };
        let block = normalize_tokens(
            &json!({"access_token": " a2 ", "expires_in": 21600}),
            Some(&previous),
        );
        assert_eq!(block.access_token, "a2");
        assert_eq!(block.refresh_token, "r1");
        assert_eq!(block.id_token, "i1");
        assert_eq!(block.token_type, "Bearer");
        assert_eq!(block.expires_in, Some(21600.0));
        assert!(require_tokens(&json!({"access_token": "a"}), true, "x").is_err());
        assert!(require_tokens(&json!({"access_token": "a"}), false, "x").is_ok());
    }

    #[test]
    fn query_helpers_match_python() {
        assert_eq!(quote_plus("a b/c~:"), "a+b%2Fc~%3A");
        assert_eq!(unquote_plus("a+b%2Fc%zz"), "a b/c%zz");
        assert_eq!(
            parse_qs_first("code=abc%2B1&state=s&x=", "code").as_deref(),
            Some("abc+1")
        );
        assert_eq!(parse_qs_first("x=", "x"), None);
        assert_eq!(
            host_of("https://u@Auth.X.ai:443/p").unwrap(),
            ("https".into(), "auth.x.ai".into())
        );
    }
}
