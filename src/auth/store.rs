//! Persisted OAuth state, translated from grokcli's `auth/store.py`. grokcli
//! keeps it as JSON in `~/.config/grokcli/auth.json`; imagine keeps the same
//! fields, flattened, in the `[login]` section of `config.ini` next to the
//! exe, rewriting only that section.

use std::time::SystemTime;

use crate::auth::oauth::{Discovery, TokenBlock};
use crate::config::Settings;
use crate::errors::{Error, Result};
use crate::{fsutil, ini};

pub const STORE_VERSION: u32 = 1;
pub const PROVIDER: &str = "xai-oauth";
const SECTION: &str = "login";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Account {
    pub email: String,
    pub user_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuthErrorRecord {
    pub code: String,
    pub message: String,
    pub relogin_required: bool,
    pub entitlement_denied: bool,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuthState {
    pub version: u32,
    pub provider: String,
    pub auth_mode: String,
    pub base_url: String,
    pub tokens: TokenBlock,
    pub discovery: Option<Discovery>,
    pub redirect_uri: String,
    pub last_refresh: String,
    pub last_auth_error: Option<AuthErrorRecord>,
    pub account: Account,
}

/// UTC in RFC 3339 form (`...Z`), as Python's `isoformat()` writes it.
pub fn now_iso() -> String {
    humantime::format_rfc3339_micros(SystemTime::now()).to_string()
}

pub fn new_state(
    tokens: TokenBlock,
    discovery: Discovery,
    redirect_uri: &str,
    base_url: &str,
    account: Account,
) -> AuthState {
    AuthState {
        version: STORE_VERSION,
        provider: PROVIDER.into(),
        auth_mode: "oauth_pkce".into(),
        base_url: base_url.into(),
        tokens,
        discovery: Some(discovery),
        redirect_uri: redirect_uri.into(),
        last_refresh: now_iso(),
        last_auth_error: None,
        account,
    }
}

fn to_fields(state: &AuthState) -> Vec<(&'static str, String)> {
    let mut fields = vec![
        ("version", state.version.to_string()),
        ("provider", state.provider.clone()),
        ("auth-mode", state.auth_mode.clone()),
        ("base-url", state.base_url.clone()),
        ("access-token", state.tokens.access_token.clone()),
        ("refresh-token", state.tokens.refresh_token.clone()),
        ("id-token", state.tokens.id_token.clone()),
        ("token-type", state.tokens.token_type.clone()),
        (
            "expires-in",
            state
                .tokens
                .expires_in
                .map(|v| v.to_string())
                .unwrap_or_default(),
        ),
        (
            "authorization-endpoint",
            state
                .discovery
                .as_ref()
                .map(|d| d.authorization_endpoint.clone())
                .unwrap_or_default(),
        ),
        (
            "token-endpoint",
            state
                .discovery
                .as_ref()
                .map(|d| d.token_endpoint.clone())
                .unwrap_or_default(),
        ),
        ("redirect-uri", state.redirect_uri.clone()),
        ("last-refresh", state.last_refresh.clone()),
        ("updated-at", now_iso()),
        ("email", state.account.email.clone()),
        ("user-id", state.account.user_id.clone()),
        ("name", state.account.name.clone()),
    ];
    if let Some(error) = &state.last_auth_error {
        fields.extend([
            ("last-auth-error-code", error.code.clone()),
            (
                "last-auth-error-message",
                error.message.replace(['\r', '\n'], " "),
            ),
            (
                "last-auth-error-relogin-required",
                error.relogin_required.to_string(),
            ),
            (
                "last-auth-error-entitlement-denied",
                error.entitlement_denied.to_string(),
            ),
            ("last-auth-error-at", error.at.clone()),
        ]);
    }
    fields
}

fn from_fields(fields: &ini::Fields) -> AuthState {
    let get = |key: &str| ini::get(fields, key).unwrap_or_default().to_string();
    let discovery = match (get("authorization-endpoint"), get("token-endpoint")) {
        (_, token) if token.is_empty() => None,
        (authorize, token) => Some(Discovery {
            authorization_endpoint: authorize,
            token_endpoint: token,
        }),
    };
    let last_auth_error = Some(get("last-auth-error-code"))
        .filter(|code| !code.is_empty())
        .map(|code| AuthErrorRecord {
            code,
            message: get("last-auth-error-message"),
            relogin_required: get("last-auth-error-relogin-required") == "true",
            entitlement_denied: get("last-auth-error-entitlement-denied") == "true",
            at: get("last-auth-error-at"),
        });
    AuthState {
        version: get("version").parse().unwrap_or(STORE_VERSION),
        provider: Some(get("provider"))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| PROVIDER.into()),
        auth_mode: Some(get("auth-mode"))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "oauth_pkce".into()),
        base_url: get("base-url"),
        tokens: TokenBlock {
            access_token: get("access-token"),
            refresh_token: get("refresh-token"),
            id_token: get("id-token"),
            token_type: Some(get("token-type"))
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "Bearer".into()),
            expires_in: get("expires-in").parse().ok(),
        },
        discovery,
        redirect_uri: get("redirect-uri"),
        last_refresh: get("last-refresh"),
        last_auth_error,
        account: Account {
            email: get("email"),
            user_id: get("user-id"),
            name: get("name"),
        },
    }
}

pub struct Store<'a> {
    settings: &'a Settings,
}

impl<'a> Store<'a> {
    pub fn new(settings: &'a Settings) -> Self {
        Store { settings }
    }

    fn text(&self) -> String {
        std::fs::read_to_string(self.settings.config_path()).unwrap_or_default()
    }

    /// The stored state WITHOUT taking the lock (the caller holds it); None
    /// when there is no `[login]` section.
    pub fn read_unlocked(&self) -> Option<AuthState> {
        ini::section(&ini::parse(&self.text()), SECTION).map(from_fields)
    }

    pub fn write_unlocked(&self, state: &AuthState) -> Result<()> {
        let text = ini::replace_section(&self.text(), SECTION, Some(&to_fields(state)));
        fsutil::atomic_write(&self.settings.config_path(), text.as_bytes())
    }

    pub fn lock(&self) -> Result<fsutil::FileLock> {
        fsutil::file_lock(&self.settings.lock_path())
    }

    pub fn load(&self) -> Result<Option<AuthState>> {
        let _lock = self.lock()?;
        Ok(self.read_unlocked())
    }

    pub fn save(&self, state: &AuthState) -> Result<()> {
        let _lock = self.lock()?;
        self.write_unlocked(state)
    }

    /// Removes the sign-in (logout); true when there was one.
    pub fn clear(&self) -> Result<bool> {
        let _lock = self.lock()?;
        if self.read_unlocked().is_none() {
            return Ok(false);
        }
        let text = ini::replace_section(&self.text(), SECTION, None);
        let path = self.settings.config_path();
        if text.is_empty() {
            std::fs::remove_file(&path)
                .map_err(|e| Error::general(format!("Could not remove {}: {e}", path.display())))?;
        } else {
            fsutil::atomic_write(&path, text.as_bytes())?;
        }
        Ok(true)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::path::PathBuf;

    pub fn settings_in(name: &str) -> Settings {
        let home =
            std::env::temp_dir().join(format!("imagine-store-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let _ = std::fs::remove_file(home.join("config.ini"));
        crate::config::resolve(
            &Default::default(),
            &|_: &str| None,
            "",
            PathBuf::from(&home),
        )
    }

    pub fn sample() -> AuthState {
        let mut state = new_state(
            TokenBlock {
                access_token: "a1".into(),
                refresh_token: "r1".into(),
                id_token: "i1".into(),
                token_type: "Bearer".into(),
                expires_in: Some(21600.0),
            },
            crate::auth::oauth::default_discovery(),
            "http://127.0.0.1:56121/callback",
            "https://api.x.ai/v1",
            Account {
                email: "me@example.com".into(),
                user_id: "u1".into(),
                name: "Ada".into(),
            },
        );
        state.last_auth_error = Some(AuthErrorRecord {
            code: "xai_grant_invalid".into(),
            message: "dead\ngrant".into(),
            relogin_required: true,
            entitlement_denied: false,
            at: "2026-11-21T00:00:00Z".into(),
        });
        state
    }

    #[test]
    fn state_round_trips_and_other_sections_survive() {
        let settings = settings_in("roundtrip");
        std::fs::write(settings.config_path(), "[settings]\ntimeout=20\n").unwrap();
        let store = Store::new(&settings);
        let saved = sample();
        store.save(&saved).unwrap();
        let mut expected = saved.clone();
        expected.last_auth_error.as_mut().unwrap().message = "dead grant".into();
        assert_eq!(store.load().unwrap(), Some(expected));
        assert!(std::fs::read_to_string(settings.config_path())
            .unwrap()
            .starts_with("[settings]\ntimeout=20\n"));
        assert!(store.clear().unwrap());
        assert_eq!(
            std::fs::read_to_string(settings.config_path()).unwrap(),
            "[settings]\ntimeout=20\n"
        );
        assert!(!store.clear().unwrap());
    }

    #[test]
    fn the_first_version_login_section_still_reads() {
        let settings = settings_in("legacy");
        std::fs::write(
            settings.config_path(),
            "[login]\naccess-token=a\nrefresh-token=r\ntoken-type=Bearer\nexpires-in=21600\n\
             last-refresh=2026-11-21T00:00:00Z\ntoken-endpoint=https://auth.x.ai/oauth2/token\nemail=e\n",
        )
        .unwrap();
        let state = Store::new(&settings).load().unwrap().unwrap();
        assert_eq!(state.tokens.access_token, "a");
        assert_eq!(
            state.discovery.unwrap().token_endpoint,
            "https://auth.x.ai/oauth2/token"
        );
        assert_eq!(state.account.email, "e");
        assert_eq!(state.provider, PROVIDER);
    }
}
