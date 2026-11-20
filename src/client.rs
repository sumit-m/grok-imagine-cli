//! The authenticated xAI client, translated from grokcli's `client.py`: every
//! call carries a (proactively refreshed) bearer, and a rejected bearer (401, or
//! api.x.ai's 400 "Incorrect API key") forces one
//! refresh and a retry.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::auth::tokens;
use crate::config::Settings;
use crate::errors::Result;
use crate::transport::{Headers, HttpClient};

pub struct GrokClient<'a> {
    pub settings: &'a Settings,
    http: HttpClient,
}

impl<'a> GrokClient<'a> {
    pub fn new(settings: &'a Settings) -> Result<Self> {
        Ok(GrokClient {
            settings,
            http: HttpClient::new(
                settings.timeout,
                settings.proxy.as_deref(),
                2,
                settings.verbose,
            )?,
        })
    }

    fn auth_headers(&self, force_refresh: bool) -> Result<Headers> {
        let creds = tokens::resolve_runtime_credentials(self.settings, force_refresh)?;
        Ok(vec![(
            "Authorization".into(),
            format!("{} {}", creds.token_type, creds.access_token),
        )])
    }

    /// Absolute URLs (service constants such as the billing proxy) pass
    /// through; paths join the pinned base URL.
    pub fn url(&self, path: &str) -> String {
        if path.starts_with("http://") || path.starts_with("https://") {
            return path.to_string();
        }
        format!(
            "{}/{}",
            self.settings.base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    fn with_refresh_retry<T>(
        &self,
        headers: &Headers,
        call: impl Fn(&Headers) -> Result<T>,
    ) -> Result<T> {
        let merged = |force| -> Result<Headers> {
            let mut all = self.auth_headers(force)?;
            all.extend(headers.iter().cloned());
            Ok(all)
        };
        match call(&merged(false)?) {
            Err(error) if error.code.as_deref() == Some("unauthorized") => call(&merged(true)?),
            other => other,
        }
    }

    pub fn request_json(
        &self,
        method: &str,
        path: &str,
        json_body: Option<&Value>,
        headers: &Headers,
    ) -> Result<Value> {
        let url = self.url(path);
        self.with_refresh_retry(headers, |h| {
            self.http.request_json(method, &url, json_body, h)
        })
    }

    /// Downloads a result URL (pre-signed, so sent without the bearer).
    pub fn download(&self, url: &str, dest: &Path) -> Result<PathBuf> {
        self.http.download(url, dest)
    }
}
