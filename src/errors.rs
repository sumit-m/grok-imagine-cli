//! Error taxonomy and exit-code contract, translated from grokcli's
//! `errors.py`. Every expected failure carries an exit code and an optional
//! next-step hint.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCode {
    General = 1,
    Usage = 2,
    Auth = 3,
    Quota = 4,
    Timeout = 5,
    Network = 6,
    ContentFilter = 10,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub exit_code: ExitCode,
    pub message: String,
    pub hint: Option<String>,
    pub code: Option<String>,
    pub status_code: Option<u16>,
    pub relogin_required: bool,
    pub entitlement_denied: bool,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(exit_code: ExitCode, message: impl Into<String>) -> Self {
        Error {
            exit_code,
            message: message.into(),
            hint: None,
            code: None,
            status_code: None,
            relogin_required: false,
            entitlement_denied: false,
        }
    }

    pub fn general(message: impl Into<String>) -> Self {
        Self::new(ExitCode::General, message)
    }
    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(ExitCode::Usage, message)
    }
    pub fn auth(message: impl Into<String>) -> Self {
        Self::new(ExitCode::Auth, message)
    }
    pub fn quota(message: impl Into<String>) -> Self {
        Self::new(ExitCode::Quota, message)
    }
    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(ExitCode::Timeout, message)
    }
    pub fn network(message: impl Into<String>) -> Self {
        Self::new(ExitCode::Network, message)
    }
    pub fn content_filter(message: impl Into<String>) -> Self {
        Self::new(ExitCode::ContentFilter, message)
    }
    /// A non-2xx reply that maps to nothing more specific.
    pub fn api(message: impl Into<String>, status: Option<u16>) -> Self {
        Self::general(message).status(status)
    }

    /// A 403 caused by the subscription tier, not a stale token.
    pub fn tier_denied(message: impl Into<String>) -> Self {
        let mut error = Self::auth(message)
            .code("xai_oauth_tier_denied")
            .hint("Your account is not entitled to this xAI API surface. Re-login will not help; upgrade at https://x.ai/grok.");
        error.entitlement_denied = true;
        error
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
    pub fn code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }
    pub fn status(mut self, status: Option<u16>) -> Self {
        self.status_code = status;
        self
    }
    pub fn relogin(mut self) -> Self {
        self.relogin_required = true;
        self.hint
            .get_or_insert_with(|| "Run `imagine login` to sign in again.".into());
        self
    }

    pub fn is_auth(&self) -> bool {
        self.exit_code == ExitCode::Auth
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_match_grokcli() {
        assert_eq!(ExitCode::Usage as u8, 2);
        assert_eq!(ExitCode::Auth as u8, 3);
        assert_eq!(ExitCode::ContentFilter as u8, 10);
        let denied = Error::tier_denied("Access denied (HTTP 403): no");
        assert!(denied.entitlement_denied && !denied.relogin_required);
        assert_eq!(denied.exit_code, ExitCode::Auth);
        assert_eq!(denied.code.as_deref(), Some("xai_oauth_tier_denied"));
    }
}
