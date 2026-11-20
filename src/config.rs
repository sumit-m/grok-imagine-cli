//! Settings, translated from grokcli's `config.py`. Precedence for each
//! setting: command-line flag > environment variable > `config.ini`
//! `[settings]` > built-in default. Unlike grokcli (`~/.config/grokcli`),
//! every file lives next to imagine.exe, as mage's do.

use std::path::{Path, PathBuf};

use crate::ini;

pub const DEFAULT_BASE_URL: &str = "https://api.x.ai/v1";
pub const DEFAULT_IMAGE_MODEL: &str = "grok-imagine-image-2.0";
pub const DEFAULT_VIDEO_MODEL: &str = "grok-imagine-video-1.5";
pub const DEFAULT_TIMEOUT_SECONDS: f64 = 300.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Overrides {
    pub base_url: Option<String>,
    pub timeout: Option<String>,
    pub proxy: Option<String>,
    pub verbose: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub home: PathBuf,
    pub base_url: String,
    pub image_model: String,
    pub video_model: String,
    pub timeout: f64,
    pub proxy: Option<String>,
    pub verbose: bool,
}

impl Settings {
    pub fn config_path(&self) -> PathBuf {
        self.home.join("config.ini")
    }
    pub fn lock_path(&self) -> PathBuf {
        self.home.join("config.ini.lock")
    }
    pub fn models_path(&self) -> PathBuf {
        self.home.join("models.ini")
    }
    pub fn presets_path(&self) -> PathBuf {
        self.home.join("presets.ini")
    }
}

/// The folder holding imagine.exe and its files.
pub fn home_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Pins the base URL to HTTPS on x.ai or a subdomain: the OAuth bearer must
/// never go to another host. A bad override falls back to the default.
pub fn validate_base_url(candidate: &str) -> String {
    let value = candidate.trim().trim_end_matches('/');
    let Some(rest) = value.strip_prefix("https://") else {
        return DEFAULT_BASE_URL.to_string();
    };
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if host == "x.ai" || host.ends_with(".x.ai") {
        value.to_string()
    } else {
        DEFAULT_BASE_URL.to_string()
    }
}

fn first(values: &[Option<String>]) -> Option<String> {
    values
        .iter()
        .flatten()
        .find(|v| !v.trim().is_empty())
        .map(|v| v.trim().to_string())
}

fn truthy(value: Option<String>) -> bool {
    !matches!(
        value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "" | "0" | "false" | "no" | "off"
    )
}

pub fn resolve(
    overrides: &Overrides,
    env: &dyn Fn(&str) -> Option<String>,
    file_text: &str,
    home: PathBuf,
) -> Settings {
    let sections = ini::parse(file_text);
    let file = |key: &str| {
        ini::section(&sections, "settings")
            .and_then(|fields| ini::get(fields, key))
            .map(str::to_string)
    };
    let base_url = validate_base_url(
        &first(&[
            overrides.base_url.clone(),
            env("IMAGINE_BASE_URL"),
            env("XAI_BASE_URL"),
            file("base-url"),
        ])
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_string()),
    );
    let timeout = first(&[
        overrides.timeout.clone(),
        env("IMAGINE_TIMEOUT"),
        file("timeout"),
    ])
    .and_then(|v| v.parse::<f64>().ok())
    .map(|v| v.max(1.0))
    .unwrap_or(DEFAULT_TIMEOUT_SECONDS);
    let proxy = first(&[
        overrides.proxy.clone(),
        env("HTTPS_PROXY"),
        env("https_proxy"),
        env("ALL_PROXY"),
        file("proxy"),
    ]);
    Settings {
        home,
        base_url,
        image_model: file("image-model").unwrap_or_else(|| DEFAULT_IMAGE_MODEL.to_string()),
        video_model: file("video-model").unwrap_or_else(|| DEFAULT_VIDEO_MODEL.to_string()),
        timeout,
        proxy,
        verbose: overrides.verbose || truthy(env("IMAGINE_VERBOSE")),
    }
}

pub fn load(overrides: &Overrides) -> Settings {
    let home = home_dir();
    let text = std::fs::read_to_string(home.join("config.ini")).unwrap_or_default();
    resolve(overrides, &|key| std::env::var(key).ok(), &text, home)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_urls_off_x_ai_fall_back() {
        assert_eq!(
            validate_base_url("https://api.x.ai/v1/"),
            "https://api.x.ai/v1"
        );
        assert_eq!(validate_base_url("http://api.x.ai/v1"), DEFAULT_BASE_URL);
        assert_eq!(
            validate_base_url("https://api.x.ai.evil.com/v1"),
            DEFAULT_BASE_URL
        );
        assert_eq!(validate_base_url("https://evil.com/x.ai"), DEFAULT_BASE_URL);
        assert_eq!(validate_base_url(""), DEFAULT_BASE_URL);
    }

    #[test]
    fn flags_beat_env_beat_the_file() {
        let file =
            "[settings]\ntimeout=20\nproxy=http://file\nimage-model=m1\n[login]\ntimeout=99\n";
        let env = |key: &str| (key == "IMAGINE_TIMEOUT").then(|| "40".to_string());
        let none = Overrides::default();
        let from_env = resolve(&none, &env, file, PathBuf::from("h"));
        assert_eq!(from_env.timeout, 40.0);
        assert_eq!(from_env.proxy.as_deref(), Some("http://file"));
        assert_eq!(from_env.image_model, "m1");
        assert_eq!(from_env.video_model, DEFAULT_VIDEO_MODEL);
        let flagged = Overrides {
            timeout: Some("0.5".into()),
            verbose: true,
            ..none
        };
        let from_flag = resolve(&flagged, &env, file, PathBuf::from("h"));
        assert_eq!(from_flag.timeout, 1.0);
        assert!(from_flag.verbose);
        assert_eq!(
            from_flag.config_path(),
            PathBuf::from("h").join("config.ini")
        );
    }
}
