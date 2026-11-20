//! `imagine doctor`: auth, connectivity and entitlement checked end to end,
//! translated from grokcli's `doctor.py`. Every check runs; the exit code
//! reflects the most severe failure.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::auth::oauth::ISSUER;
use crate::auth::store::{AuthState, Store};
use crate::auth::tokens;
use crate::client::GrokClient;
use crate::config::Settings;
use crate::errors::{ExitCode, Result};
use crate::transport::HttpClient;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub name: String,
    pub level: Level,
    pub detail: String,
    pub hint: String,
    pub exit_code: Option<ExitCode>,
}

fn check(name: &str, level: Level, detail: impl Into<String>) -> Check {
    Check {
        name: name.into(),
        level,
        detail: detail.into(),
        hint: String::new(),
        exit_code: None,
    }
}

fn fail(name: &str, error: &crate::errors::Error, hint: Option<String>) -> Check {
    Check {
        name: name.into(),
        level: Level::Fail,
        detail: error.message.clone(),
        hint: hint.or_else(|| error.hint.clone()).unwrap_or_default(),
        exit_code: Some(error.exit_code),
    }
}

pub struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.level != Level::Fail)
    }

    /// The first failure's code, else 0.
    pub fn exit_code(&self) -> i32 {
        self.checks
            .iter()
            .find(|c| c.level == Level::Fail)
            .map(|c| c.exit_code.unwrap_or(ExitCode::General) as i32)
            .unwrap_or(0)
    }

    pub fn to_json(&self) -> Value {
        let checks: Vec<Value> = self
            .checks
            .iter()
            .map(|c| {
                let level = match c.level {
                    Level::Ok => "ok",
                    Level::Warn => "warn",
                    Level::Fail => "fail",
                };
                let mut out = json!({"name": c.name, "level": level, "detail": c.detail});
                if !c.hint.is_empty() {
                    out["hint"] = c.hint.clone().into();
                }
                out
            })
            .collect();
        json!({"ok": self.ok(), "checks": checks})
    }

    pub fn to_text(&self) -> String {
        let mut lines = vec!["imagine doctor".to_string()];
        for c in &self.checks {
            let symbol = match c.level {
                Level::Ok => "✓",
                Level::Warn => "⚠",
                Level::Fail => "✗",
            };
            lines.push(format!("  {symbol} {}: {}", c.name, c.detail));
            if !c.hint.is_empty() {
                lines.push(format!("      → {}", c.hint));
            }
        }
        lines.push(String::new());
        lines.push(
            if self.ok() {
                "All checks passed."
            } else {
                "Some checks failed."
            }
            .into(),
        );
        lines.join("\n")
    }
}

fn check_version() -> Check {
    check("imagine version", Level::Ok, env!("CARGO_PKG_VERSION"))
}

fn check_home(settings: &Settings) -> Check {
    if settings.config_path().exists() {
        check(
            "Config home",
            Level::Ok,
            settings.home.display().to_string(),
        )
    } else {
        check(
            "Config home",
            Level::Warn,
            format!(
                "{} (config.ini created on first login)",
                settings.home.display()
            ),
        )
    }
}

fn check_credentials(state: Option<&AuthState>) -> Check {
    match state {
        None => Check {
            hint:
                "Run `imagine login` to authenticate with your SuperGrok / X Premium+ subscription."
                    .into(),
            exit_code: Some(ExitCode::Auth),
            ..check("Credentials", Level::Fail, "not logged in")
        },
        Some(state) => {
            let who = [&state.account.email, &state.account.user_id]
                .into_iter()
                .find(|v| !v.is_empty())
                .cloned()
                .unwrap_or_else(|| "stored".into());
            check("Credentials", Level::Ok, format!("present ({who})"))
        }
    }
}

fn check_token(state: &AuthState) -> Check {
    let Some(exp) = tokens::access_token_expiry(&state.tokens.access_token) else {
        return check(
            "Access token",
            Level::Ok,
            "opaque token (expiry checked on use)",
        );
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let remaining = (exp - now) as i64;
    let when = tokens::expiry_time(state)
        .map(|at| {
            humantime::format_rfc3339_seconds(at)
                .to_string()
                .replace('T', " ")
        })
        .unwrap_or_default();
    if remaining <= 0 {
        check(
            "Access token",
            Level::Warn,
            format!("expired {when} (will refresh on next call)"),
        )
    } else if tokens::is_expiring(state) {
        check(
            "Access token",
            Level::Warn,
            format!("expiring soon ({when}); a refresh is due"),
        )
    } else {
        check(
            "Access token",
            Level::Ok,
            format!("valid until {when} ({} min)", remaining / 60),
        )
    }
}

fn check_network(settings: &Settings) -> Check {
    let name = "Network (auth.x.ai)";
    let client = match HttpClient::new(15.0, settings.proxy.as_deref(), 2, settings.verbose) {
        Ok(client) => client,
        Err(error) => return fail(name, &error, None),
    };
    match client.request_json(
        "GET",
        &format!("{ISSUER}/.well-known/openid-configuration"),
        None,
        &Vec::new(),
    ) {
        Ok(_) => check(name, Level::Ok, "reachable"),
        Err(error) if error.exit_code == ExitCode::Network => fail(name, &error, None),
        Err(error) => check(
            name,
            Level::Warn,
            format!("unexpected response: {}", error.message),
        ),
    }
}

fn check_refresh(settings: &Settings) -> Check {
    match tokens::resolve_runtime_credentials(settings, false) {
        Ok(_) => check("Token refresh", Level::Ok, "valid access token available"),
        Err(error) => {
            let hint = error.hint.clone().or_else(|| {
                error
                    .relogin_required
                    .then(|| "Run `imagine login` again.".to_string())
            });
            fail("Token refresh", &error, hint)
        }
    }
}

fn count_models(data: &Value) -> usize {
    data.get("data")
        .or_else(|| data.get("models"))
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0)
}

fn check_api(settings: &Settings) -> Check {
    let name = "API (/v1/models)";
    let result = GrokClient::new(settings)
        .and_then(|client| client.request_json("GET", "/models", None, &Vec::new()));
    match result {
        Ok(data) => {
            let count = count_models(&data);
            let suffix = if count > 0 {
                format!("; {count} models")
            } else {
                String::new()
            };
            check(name, Level::Ok, format!("authorized{suffix}"))
        }
        Err(error) => fail(name, &error, None),
    }
}

pub fn run_doctor(settings: &Settings, online: bool) -> Result<Report> {
    let mut report = Report {
        checks: vec![check_version(), check_home(settings)],
    };
    let state = Store::new(settings).load()?;
    report.checks.push(check_credentials(state.as_ref()));
    let Some(state) = state else {
        return Ok(report);
    };
    report.checks.push(check_token(&state));
    if !online {
        return Ok(report);
    }
    report.checks.push(check_network(settings));
    let refresh = check_refresh(settings);
    let refresh_failed = refresh.level == Level::Fail;
    report.checks.push(refresh);
    if !refresh_failed {
        report.checks.push(check_api(settings));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::store::tests::settings_in;

    #[test]
    fn an_offline_doctor_without_a_login_fails_on_credentials() {
        let settings = settings_in("doctor");
        let report = run_doctor(&settings, false).unwrap();
        assert_eq!(report.checks.len(), 3);
        assert_eq!(report.exit_code(), 3);
        assert!(report
            .to_text()
            .contains("✗ Credentials: not logged in\n      → Run `imagine login`"));
        assert_eq!(report.to_json()["ok"], false);
    }
}
