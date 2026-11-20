//! Token lifecycle, translated from grokcli's `auth/tokens.py`: JWT expiry,
//! proactive refresh under the store lock, and the runtime bearer.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::{Map, Value};

use crate::auth::oauth::{self, ACCESS_TOKEN_REFRESH_SKEW_SECONDS};
use crate::auth::store::{now_iso, AuthErrorRecord, AuthState, Store};
use crate::config::Settings;
use crate::errors::{Error, Result};
use crate::transport::HttpClient;

/// A JWT's payload claims, decoded without verifying; empty on failure.
pub fn decode_jwt_claims(token: &str) -> Map<String, Value> {
    if token.matches('.').count() < 2 {
        return Map::new();
    }
    token
        .split('.')
        .nth(1)
        .and_then(|part| URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

/// The JWT `exp` (epoch seconds), or None when the token isn't a dated JWT.
pub fn access_token_expiry(token: &str) -> Option<f64> {
    decode_jwt_claims(token).get("exp").and_then(Value::as_f64)
}

fn parse_iso(value: &str) -> Option<f64> {
    humantime::parse_rfc3339_weak(value)
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// True if the access token is missing, expired or expiring soon; false
/// when the expiry is unknown (a reactive 401 refresh covers that).
pub fn is_expiring_at(state: &AuthState, now: f64, skew: u64) -> bool {
    let access = state.tokens.access_token.trim();
    if access.is_empty() {
        return true;
    }
    let deadline = now + skew as f64;
    if let Some(exp) = access_token_expiry(access) {
        return exp <= deadline;
    }
    match (parse_iso(&state.last_refresh), state.tokens.expires_in) {
        (Some(last), Some(expires_in)) => last + expires_in <= deadline,
        _ => false,
    }
}

pub fn is_expiring(state: &AuthState) -> bool {
    is_expiring_at(state, now_secs(), ACCESS_TOKEN_REFRESH_SKEW_SECONDS)
}

fn refresh_client(settings: &Settings) -> Result<HttpClient> {
    HttpClient::new(20.0, settings.proxy.as_deref(), 1, settings.verbose)
}

/// Refreshes the access token if it is expiring (or `force`), persists it and
/// returns `(state, refreshed)`. The read-recheck-refresh-write cycle runs
/// under the store lock, so a second process re-reads the fresh token instead
/// of spending the refresh token again. Unlike grokcli, a forced refresh is
/// also skipped when another process replaced the token while we waited.
pub fn ensure_fresh(
    settings: &Settings,
    state: AuthState,
    force: bool,
) -> Result<(AuthState, bool)> {
    if !force && !is_expiring(&state) {
        return Ok((state, false));
    }
    let store = Store::new(settings);
    let _lock = store.lock()?;
    let current = store.read_unlocked().unwrap_or_else(|| state.clone());
    let replaced_meanwhile = current.tokens.access_token != state.tokens.access_token;
    if (!force || replaced_meanwhile) && !is_expiring(&current) {
        return Ok((current, false));
    }
    let client = refresh_client(settings)?;
    let mut current = current;
    let discovery = match current
        .discovery
        .clone()
        .filter(|d| !d.token_endpoint.trim().is_empty())
    {
        Some(discovery) => discovery,
        None => oauth::discover(&client)?,
    };
    match oauth::refresh(
        &client,
        &discovery.token_endpoint,
        current.tokens.refresh_token.trim(),
    ) {
        Ok(payload) => {
            current.tokens = oauth::normalize_tokens(&payload, Some(&current.tokens));
            current.discovery = Some(discovery);
            current.last_refresh = now_iso();
            current.last_auth_error = None;
            store.write_unlocked(&current)?;
            Ok((current, true))
        }
        Err(error) if error.is_auth() => {
            current.last_auth_error = Some(AuthErrorRecord {
                code: error
                    .code
                    .clone()
                    .unwrap_or_else(|| "xai_refresh_failed".into()),
                message: error.message.clone(),
                relogin_required: error.relogin_required,
                entitlement_denied: error.entitlement_denied,
                at: now_iso(),
            });
            store.write_unlocked(&current)?;
            Err(error)
        }
        Err(error) => Err(error),
    }
}

pub struct Credentials {
    pub access_token: String,
    pub token_type: String,
}

/// Loads the sign-in, refreshes it if needed, and returns the usable bearer.
pub fn resolve_runtime_credentials(
    settings: &Settings,
    force_refresh: bool,
) -> Result<Credentials> {
    let state = Store::new(settings).load()?.ok_or_else(|| {
        Error::auth("Not logged in. Run `imagine login` to authenticate with your SuperGrok / X Premium+ subscription.")
            .code("not_logged_in")
            .relogin()
    })?;
    let (state, _) = ensure_fresh(settings, state, force_refresh)?;
    Ok(Credentials {
        access_token: state.tokens.access_token.trim().to_string(),
        token_type: Some(state.tokens.token_type.trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "Bearer".into()),
    })
}

pub fn expiry_time(state: &AuthState) -> Option<SystemTime> {
    access_token_expiry(&state.tokens.access_token)
        .map(|exp| UNIX_EPOCH + Duration::from_secs_f64(exp.max(0.0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::store::tests::{sample, settings_in};

    fn jwt(claims: &str) -> String {
        format!("h.{}.s", URL_SAFE_NO_PAD.encode(claims))
    }

    #[test]
    fn expiry_from_exp_then_last_refresh_plus_expires_in() {
        let mut state = sample();
        state.tokens.access_token = jwt(r#"{"exp":1000}"#);
        assert!(is_expiring_at(&state, 800.0, 300));
        assert!(!is_expiring_at(&state, 600.0, 300));
        state.tokens.access_token = "opaque".into();
        state.last_refresh = "1970-01-01T00:00:00Z".into();
        state.tokens.expires_in = Some(1000.0);
        assert!(is_expiring_at(&state, 800.0, 300));
        state.last_refresh = String::new();
        assert!(!is_expiring_at(&state, 1e12, 300));
        state.tokens.access_token = String::new();
        assert!(is_expiring_at(&state, 0.0, 300));
        assert_eq!(decode_jwt_claims("a.b").len(), 0);
    }

    #[test]
    fn a_fresh_token_needs_no_network_and_a_missing_login_says_so() {
        let settings = settings_in("tokens");
        let store = Store::new(&settings);
        let mut state = sample();
        state.tokens.access_token = jwt(r#"{"exp":4102444800}"#);
        store.save(&state).unwrap();
        let creds = resolve_runtime_credentials(&settings, false).unwrap();
        assert_eq!(creds.access_token, state.tokens.access_token);
        assert_eq!(creds.token_type, "Bearer");
        let empty = settings_in("tokens-empty");
        let error = resolve_runtime_credentials(&empty, false).err().unwrap();
        assert_eq!(error.code.as_deref(), Some("not_logged_in"));
        assert!(error.relogin_required);
    }

    #[test]
    fn a_token_replaced_while_waiting_is_used_without_refreshing() {
        let settings = settings_in("replaced");
        let store = Store::new(&settings);
        let mut fresh = sample();
        fresh.tokens.access_token = jwt(r#"{"exp":4102444800}"#);
        store.save(&fresh).unwrap();
        let mut stale = sample();
        stale.tokens.access_token = jwt(r#"{"exp":1}"#);
        let (state, refreshed) = ensure_fresh(&settings, stale, true).unwrap();
        assert!(!refreshed);
        assert_eq!(state.tokens.access_token, fresh.tokens.access_token);
    }
}
