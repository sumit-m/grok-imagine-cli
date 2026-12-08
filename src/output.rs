//! What imagine prints and writes: the result lines
//! (`model: …`, `history_id: …`, `url: …`), the `.json` sidecar beside each
//! saved file, and grokcli's error rendering (`Error: …` and `→ hint`).

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::SystemTime;

use serde_json::{Map, Value};

use crate::errors::Error;

/// `model: <id>, <aspect>, <res> (<w>x<h>), <n>s`, leaving out what's unknown.
pub fn model_line(
    model: &str,
    aspect: Option<&str>,
    resolution: Option<&str>,
    size: Option<(usize, usize)>,
    extra: Option<&str>,
    seconds: f64,
) -> String {
    let mut parts = vec![model.to_string()];
    parts.extend(aspect.map(str::to_string));
    if let Some(res) = resolution {
        parts.push(match size {
            Some((w, h)) => format!("{res} ({w}x{h})"),
            None => res.to_string(),
        });
    } else if let Some((w, h)) = size {
        parts.push(format!("{w}x{h}"));
    }
    parts.extend(extra.map(str::to_string));
    parts.push(format!("{}s", seconds.round() as u64));
    format!("model: {}", parts.join(", "))
}

/// The job's estimated cost at the rates `quota` uses; imagine-agent reads
/// it for the server's dashboard.
pub fn cost_line(usd: f64) -> String {
    format!("cost: ${usd:.2} (estimate)")
}

pub fn saved_line(path: &Path) -> String {
    let shown = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    format!("saved: {}", shown.display())
}

pub struct Record<'a> {
    pub history_id: Option<&'a str>,
    pub prompt: &'a str,
    pub model_id: &'a str,
    pub aspect_ratio: Option<&'a str>,
    pub resolution: Option<&'a str>,
    pub size: Option<(usize, usize)>,
    pub kind: &'a str,
    pub duration_sec: f64,
    pub created_at: SystemTime,
    pub result_url: Option<&'a str>,
    pub extra: Vec<(&'a str, Value)>,
}

/// The sidecar's fixed keys, then the request fields used.
pub fn sidecar(media: &Path, record: &Record) -> Value {
    let mut map = Map::new();
    let mut put = |key: &str, value: Value| {
        if !value.is_null() {
            map.insert(key.to_string(), value);
        }
    };
    put(
        "name",
        media
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .into(),
    );
    put("history_id", record.history_id.into());
    put("prompt", record.prompt.into());
    put("architecture", "grok".into());
    put("model_id", record.model_id.into());
    put("aspect_ratio", record.aspect_ratio.into());
    put("resolution", record.resolution.into());
    put("width", record.size.map(|(w, _)| w).into());
    put("height", record.size.map(|(_, h)| h).into());
    put("type", record.kind.into());
    put(
        "duration_sec",
        ((record.duration_sec * 10.0).round() / 10.0).into(),
    );
    put("status", "success".into());
    put(
        "created_at",
        humantime::format_rfc3339_seconds(record.created_at)
            .to_string()
            .into(),
    );
    put("result_url", record.result_url.into());
    // Grok's result URLs are ephemeral with no stated lifetime, so the link is
    // marked expired at creation and the saved file stands as the result.
    if record.result_url.is_some() {
        put(
            "expires_at",
            humantime::format_rfc3339_seconds(record.created_at)
                .to_string()
                .into(),
        );
    }
    for (key, value) in &record.extra {
        put(key, value.clone());
    }
    Value::Object(map)
}

pub fn render_error(error: &Error, as_json: bool) {
    if as_json {
        let mut payload =
            serde_json::json!({"code": error.exit_code as i32, "message": error.message});
        if let Some(code) = &error.code {
            payload["error_code"] = code.as_str().into();
        }
        if let Some(hint) = &error.hint {
            payload["hint"] = hint.as_str().into();
        }
        if let Some(status) = error.status_code {
            payload["status_code"] = status.into();
        }
        if error.relogin_required {
            payload["relogin_required"] = true.into();
        }
        if error.entitlement_denied {
            payload["entitlement_denied"] = true.into();
        }
        eprintln!("{}", serde_json::json!({ "error": payload }));
        return;
    }
    eprintln!("Error: {}", error.message);
    if let Some(hint) = &error.hint {
        eprintln!("  → {hint}");
    }
}

/// A one-line progress status on stderr, only when stderr is a terminal.
pub struct Status {
    enabled: bool,
    shown: bool,
}

impl Status {
    pub fn new() -> Self {
        Status {
            enabled: std::io::stderr().is_terminal(),
            shown: false,
        }
    }

    pub fn update(&mut self, text: &str) {
        if self.enabled {
            eprint!("\r\x1b[2K{text}");
            let _ = std::io::stderr().flush();
            self.shown = true;
        }
    }

    pub fn finish(&mut self) {
        if self.shown {
            eprint!("\r\x1b[2K");
            let _ = std::io::stderr().flush();
            self.shown = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn result_lines_and_sidecar_keys() {
        assert_eq!(
            model_line(
                "grok-imagine-image-2.0",
                Some("1:1"),
                Some("2K"),
                Some((2048, 2048)),
                None,
                13.6
            ),
            "model: grok-imagine-image-2.0, 1:1, 2K (2048x2048), 14s"
        );
        assert_eq!(
            model_line("m", None, None, Some((10, 20)), None, 1.2),
            "model: m, 10x20, 1s"
        );
        assert_eq!(
            model_line(
                "v",
                Some("16:9"),
                Some("720p"),
                None,
                Some("8s video"),
                95.0
            ),
            "model: v, 16:9, 720p, 8s video, 95s"
        );
    }

    #[test]
    fn sidecars_use_the_fixed_keys() {
        let record = Record {
            history_id: None,
            prompt: "a fox",
            model_id: "grok-imagine-image-2.0",
            aspect_ratio: Some("1:1"),
            resolution: None,
            size: Some((1024, 1024)),
            kind: "generate",
            duration_sec: 12.34,
            created_at: UNIX_EPOCH + Duration::from_secs(1_795_000_000),
            result_url: Some("https://u"),
            extra: vec![("sources", serde_json::json!(["a.jpg"]))],
        };
        let json = sidecar(Path::new("out/fox.jpg"), &record);
        assert_eq!(json["name"], "fox.jpg");
        assert_eq!(json["architecture"], "grok");
        assert_eq!(json["status"], "success");
        assert_eq!(json["duration_sec"], 12.3);
        assert_eq!(json["created_at"], "2026-11-18T11:06:40Z");
        assert_eq!(json["sources"][0], "a.jpg");
        assert_eq!(json["expires_at"], json["created_at"]);
        assert!(json.get("history_id").is_none() && json.get("resolution").is_none());
        let unsaved = Record {
            result_url: None,
            ..record
        };
        assert!(sidecar(Path::new("x.jpg"), &unsaved)
            .get("expires_at")
            .is_none());
    }
}
