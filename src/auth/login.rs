//! Login, logout and status, translated from grokcli's `auth/login.py`.

use std::io::IsTerminal;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::auth::loopback::{self, CallbackResult, CallbackServer};
use crate::auth::oauth::{self, Discovery, REDIRECT_HOST, REDIRECT_PATH, REDIRECT_PORT};
use crate::auth::store::{self, Account, Store};
use crate::auth::tokens;
use crate::config::Settings;
use crate::errors::{Error, Result};
use crate::transport::HttpClient;

pub const WAIT_SECONDS: u64 = 180;

fn progress(message: &str) {
    eprintln!("{message}");
}

fn client(settings: &Settings) -> Result<HttpClient> {
    HttpClient::new(20.0, settings.proxy.as_deref(), 1, settings.verbose)
}

/// Runs the OAuth PKCE login and stores the credentials.
pub fn do_login(
    settings: &Settings,
    env: &dyn Fn(&str) -> Option<String>,
    no_browser: bool,
    manual_paste: bool,
) -> Result<Value> {
    let client = client(settings)?;
    progress("Signing in to xAI Grok (SuperGrok / X Premium+)...");
    let discovery = oauth::discover(&client)?;
    let verifier = oauth::generate_code_verifier();
    let challenge = oauth::code_challenge(&verifier);
    let state_token = oauth::random_state();
    let nonce = oauth::random_state();

    let use_manual = manual_paste || loopback::is_remote_session(env);
    let (callback, redirect_uri) = collect_callback(
        &discovery,
        &challenge,
        &state_token,
        &nonce,
        no_browser,
        use_manual,
        env,
    )?;

    let code = validate_callback(&callback, &state_token, use_manual)?;
    progress("Exchanging authorization code for tokens...");
    let payload = oauth::exchange_code(
        &client,
        &discovery.token_endpoint,
        &code,
        &redirect_uri,
        &verifier,
        &challenge,
    )?;
    let token_block = oauth::normalize_tokens(&payload, None);
    verify_nonce(&token_block, &nonce)?;
    let account = account_from_tokens(&token_block);
    let state = store::new_state(
        token_block,
        discovery,
        &redirect_uri,
        &settings.base_url,
        account.clone(),
    );
    Store::new(settings).save(&state)?;
    Ok(json!({
        "status": "ok",
        "method": "oauth",
        "account": {"email": account.email, "user_id": account.user_id, "name": account.name},
        "home": settings.home.display().to_string(),
    }))
}

fn collect_callback(
    discovery: &Discovery,
    challenge: &str,
    state_token: &str,
    nonce: &str,
    no_browser: bool,
    use_manual: bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(CallbackResult, String)> {
    if use_manual {
        let redirect_uri = format!("http://{REDIRECT_HOST}:{REDIRECT_PORT}{REDIRECT_PATH}");
        loopback::validate_loopback_redirect(&redirect_uri)?;
        let url = oauth::build_authorize_url(
            &discovery.authorization_endpoint,
            &redirect_uri,
            challenge,
            state_token,
            nonce,
        );
        progress(&format!(
            "\nOpen this URL in a browser to authorize imagine:\n{url}"
        ));
        return Ok((loopback::prompt_manual_paste(&redirect_uri), redirect_uri));
    }
    let server = CallbackServer::bind()?;
    let redirect_uri = server.redirect_uri.clone();
    loopback::validate_loopback_redirect(&redirect_uri)?;
    let url = oauth::build_authorize_url(
        &discovery.authorization_endpoint,
        &redirect_uri,
        challenge,
        state_token,
        nonce,
    );
    progress(&format!(
        "\nOpen this URL in a browser to authorize imagine:\n{url}"
    ));
    progress(&format!("\nWaiting for the callback on {redirect_uri} ..."));
    if !no_browser && loopback::can_open_browser(env) && loopback::open_browser(&url) {
        progress("Opened your browser for authorization.");
    }
    match server.wait(Duration::from_secs(WAIT_SECONDS)) {
        Ok(result) => Ok((result, redirect_uri)),
        // Timed out: offer the manual paste when there is an interactive stdin.
        Err(_) if std::io::stdin().is_terminal() => {
            progress("\nTimed out. If the browser reached a failed 127.0.0.1 page,");
            Ok((loopback::prompt_manual_paste(&redirect_uri), redirect_uri))
        }
        Err(error) => Err(error),
    }
}

fn validate_callback(
    callback: &CallbackResult,
    expected_state: &str,
    manual: bool,
) -> Result<String> {
    if let Some(error) = &callback.error {
        let detail = callback.error_description.as_deref().unwrap_or(error);
        return Err(
            Error::auth(format!("Authorization failed: {detail}")).code("authorization_failed")
        );
    }
    // A bare pasted code (no state) is still bound by PKCE, so it is accepted.
    let incoming = match (&callback.state, manual) {
        (None, true) => Some(expected_state),
        (state, _) => state.as_deref(),
    };
    if incoming != Some(expected_state) {
        return Err(
            Error::auth("Authorization failed: state mismatch (possible CSRF).")
                .code("state_mismatch"),
        );
    }
    callback
        .code
        .clone()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| {
            Error::auth("Authorization failed: no code in the callback.").code("no_code")
        })
}

/// Rejects a replayed id_token whose nonce doesn't match the one sent.
fn verify_nonce(token_block: &oauth::TokenBlock, expected_nonce: &str) -> Result<()> {
    let claims = tokens::decode_jwt_claims(&token_block.id_token);
    match claims.get("nonce").and_then(Value::as_str) {
        Some(actual) if !actual.is_empty() && actual != expected_nonce => Err(Error::auth(
            "Authorization failed: id_token nonce mismatch (possible replay).",
        )
        .code("oidc_nonce_mismatch")),
        _ => Ok(()),
    }
}

fn account_from_tokens(token_block: &oauth::TokenBlock) -> Account {
    let mut claims = tokens::decode_jwt_claims(&token_block.id_token);
    if claims.is_empty() {
        claims = tokens::decode_jwt_claims(&token_block.access_token);
    }
    let text = |key: &str| {
        claims
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    Account {
        email: text("email"),
        user_id: text("sub"),
        name: text("name"),
    }
}

pub fn do_logout(settings: &Settings) -> Result<Value> {
    let removed = Store::new(settings).clear()?;
    Ok(json!({"status": "ok", "removed": removed}))
}

/// The login state, without a network refresh.
pub fn do_status(settings: &Settings) -> Result<Value> {
    let Some(state) = Store::new(settings).load()? else {
        return Ok(json!({"logged_in": false, "home": settings.home.display().to_string()}));
    };
    let mut result = json!({
        "logged_in": true,
        "home": settings.home.display().to_string(),
        "provider": state.provider,
        "base_url": state.base_url,
        "account": {"email": state.account.email, "user_id": state.account.user_id, "name": state.account.name},
        "expiring": tokens::is_expiring(&state),
        "last_refresh": state.last_refresh,
    });
    if let Some(exp) = tokens::access_token_expiry(&state.tokens.access_token) {
        let at = UNIX_EPOCH + Duration::from_secs_f64(exp.max(0.0));
        result["expires_at"] = humantime::format_rfc3339_seconds(at).to_string().into();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        result["expires_in_seconds"] = ((exp - now).max(0.0) as u64).into();
    }
    if let Some(error) = &state.last_auth_error {
        result["last_auth_error"] = json!({
            "code": error.code, "message": error.message,
            "relogin_required": error.relogin_required, "entitlement_denied": error.entitlement_denied,
            "at": error.at,
        });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

    #[test]
    fn callbacks_need_a_matching_state_unless_pasted_bare() {
        let ok = CallbackResult {
            code: Some("c".into()),
            state: Some("s".into()),
            ..Default::default()
        };
        assert_eq!(validate_callback(&ok, "s", false).unwrap(), "c");
        let forged = CallbackResult {
            state: Some("x".into()),
            ..ok.clone()
        };
        assert_eq!(
            validate_callback(&forged, "s", false)
                .unwrap_err()
                .code
                .as_deref(),
            Some("state_mismatch")
        );
        let bare = CallbackResult {
            code: Some("c".into()),
            ..Default::default()
        };
        assert!(validate_callback(&bare, "s", true).is_ok());
        assert!(validate_callback(&bare, "s", false).is_err());
        let refused = CallbackResult {
            error: Some("access_denied".into()),
            error_description: Some("no plan".into()),
            ..Default::default()
        };
        assert!(validate_callback(&refused, "s", false)
            .unwrap_err()
            .message
            .contains("no plan"));
    }

    #[test]
    fn nonce_and_account_come_from_the_id_token() {
        let id = format!(
            "h.{}.s",
            URL_SAFE_NO_PAD.encode(r#"{"nonce":"n1","email":"e","sub":"u","name":"Ada"}"#)
        );
        let block = oauth::TokenBlock {
            id_token: id,
            ..Default::default()
        };
        assert!(verify_nonce(&block, "n1").is_ok());
        assert_eq!(
            verify_nonce(&block, "n2").unwrap_err().code.as_deref(),
            Some("oidc_nonce_mismatch")
        );
        let account = account_from_tokens(&block);
        assert_eq!(
            (
                account.email.as_str(),
                account.user_id.as_str(),
                account.name.as_str()
            ),
            ("e", "u", "Ada")
        );
    }
}
