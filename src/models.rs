//! Models: grokcli's capability limits (`models.py`) plus the `models.ini`
//! catalog, which holds the menus and each model's valid aspects and
//! resolutions (edit the file to add a model; no rebuild).

use serde_json::{json, Value};

use crate::ini;

/// Rendering effort; `auto` resolves to low for generation, medium for edits.
pub const IMAGE_QUALITIES: [&str; 3] = ["low", "medium", "auto"];
/// "Up to 10 images per request" (generation and edits).
pub const IMAGE_COUNT_MAX: u32 = 10;
pub const VIDEO_DURATION_MIN: u32 = 1;
pub const VIDEO_DURATION_MAX: u32 = 15;
pub const VIDEO_EXTEND_DURATION_MIN: u32 = 2;
pub const VIDEO_EXTEND_DURATION_MAX: u32 = 10;
/// The API refuses to extend a shorter video ("Input video must be at least 2 seconds long").
pub const VIDEO_EXTEND_SOURCE_MIN_SECONDS: f64 = 2.0;
pub const MAX_REFERENCE_IMAGES: usize = 14;
pub const MAX_REFERENCE_AUDIOS: usize = 3;
/// Reference-to-video is capped at 720p on grok-imagine-video-1.5.
pub const R2V_MAX_RESOLUTION: &str = "720p";

/// Orders video resolutions for the R2V cap; unknown values rank highest.
pub fn resolution_rank(resolution: &str) -> u8 {
    match resolution.to_ascii_lowercase().as_str() {
        "480p" => 0,
        "720p" => 1,
        "1080p" => 2,
        _ => 10,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub id: String,
    pub architecture: String,
    pub display: String,
    pub media: String,
    pub aspects: Vec<String>,
    pub aspect_default: Option<String>,
    pub resolutions: Vec<String>,
    pub res_default: Option<String>,
    pub speed: Option<String>,
    /// The API's `input_modalities` (text, image, video, audio); empty when unlisted.
    pub inputs: Vec<String>,
    /// Source images one request may take (`max_refs`); unchecked when unlisted.
    pub max_refs: Option<u32>,
}

pub fn parse(text: &str) -> Vec<Model> {
    ini::parse(text)
        .into_iter()
        .map(|(id, fields)| {
            let get = |key: &str| ini::get(&fields, key).map(str::to_string);
            let aspects = get("aspects").map(|v| ini::list(&v)).unwrap_or_default();
            let resolutions = get("resolutions")
                .map(|v| ini::list(&v))
                .unwrap_or_default();
            Model {
                architecture: get("architecture").unwrap_or_else(|| "grok".into()),
                display: get("display").unwrap_or_else(|| id.clone()),
                media: get("media").unwrap_or_else(|| "image".into()),
                aspect_default: get("aspect_default").or_else(|| aspects.first().cloned()),
                res_default: get("res_default").or_else(|| resolutions.first().cloned()),
                speed: get("speed"),
                inputs: get("inputs").map(|v| ini::list(&v)).unwrap_or_default(),
                max_refs: get("max_refs")
                    .and_then(|n| n.trim().parse().ok())
                    .filter(|n| *n > 0),
                id,
                aspects,
                resolutions,
            }
        })
        .collect()
}

/// A model of `media` by id or display name, ignoring case.
pub fn find<'a>(models: &'a [Model], wanted: &str, media: &str) -> Option<&'a Model> {
    let of_media = || models.iter().filter(|m| m.media == media);
    of_media()
        .find(|m| m.id.eq_ignore_ascii_case(wanted))
        .or_else(|| of_media().find(|m| m.display.eq_ignore_ascii_case(wanted)))
}

/// The first video model that takes a video as input (for extend and edit).
pub fn video_input_model(models: &[Model]) -> Option<&Model> {
    models
        .iter()
        .find(|m| m.media == "video" && m.inputs.iter().any(|i| i == "video"))
}

impl Model {
    /// The listed aspect matching `wanted` (case-insensitive).
    pub fn aspect(&self, wanted: &str) -> Option<&str> {
        self.aspects
            .iter()
            .find(|a| a.eq_ignore_ascii_case(wanted.trim()))
            .map(String::as_str)
    }

    /// The listed resolution matching `wanted` (case-insensitive).
    pub fn resolution(&self, wanted: &str) -> Option<&str> {
        self.resolutions
            .iter()
            .find(|r| r.eq_ignore_ascii_case(wanted.trim()))
            .map(String::as_str)
    }

    /// Whether the model accepts `input`; a model without `inputs` is not checked.
    pub fn takes(&self, input: &str) -> bool {
        self.inputs.is_empty() || self.inputs.iter().any(|i| i == input)
    }

    /// The listed aspect closest to a `width`x`height` result.
    pub fn nearest_aspect(&self, width: usize, height: usize) -> Option<&str> {
        let ratio = |a: &str| {
            let (w, h) = a.split_once(':')?;
            Some(w.parse::<f64>().ok()? / h.parse::<f64>().ok()?)
        };
        let actual = width as f64 / height.max(1) as f64;
        self.aspects
            .iter()
            .filter_map(|a| Some((a.as_str(), (ratio(a)? / actual).ln().abs())))
            .min_by(|x, y| x.1.total_cmp(&y.1))
            .map(|(a, _)| a)
    }

    /// `imagine models`: `arch  model_id  display  [resolutions]  speed`.
    pub fn line(&self) -> String {
        format!(
            "{}  {}  {}  [{}]  {}",
            self.architecture,
            self.id,
            self.display,
            self.resolutions.join(","),
            self.speed.as_deref().unwrap_or("")
        )
        .trim_end()
        .to_string()
    }

    /// `imagine models --json` keys.
    pub fn to_json(&self) -> Value {
        json!({
            "model_id": self.id,
            "architecture": self.architecture,
            "display": self.display,
            "media": self.media,
            "aspects": self.aspects,
            "aspect_default": self.aspect_default,
            "resolutions": self.resolutions,
            "res_default": self.res_default,
            "speed": self.speed,
            "inputs": self.inputs,
            "max_refs": self.max_refs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "[grok-imagine-image-2.0]\narchitecture=grok\ndisplay=Quality 2.0\nmedia=image\n\
        aspects=1:1,16:9,auto\naspect_default=1:1\nresolutions=1K,2K\nres_default=2K\nspeed=~13s\nmax_refs=5\n\
        [grok-imagine-video-1.5]\ndisplay=Video 1.5\nmedia=video\naspects=16:9,3:2,2:3\nresolutions=480p,720p\n\
        inputs=text,image,audio\n[grok-imagine-video]\nmedia=video\ninputs=text,image,video\n";

    #[test]
    fn the_catalog_reads_its_keys() {
        let models = parse(TEXT);
        assert_eq!(models.len(), 3);
        let image = find(&models, "quality 2.0", "image").unwrap();
        assert_eq!(image.aspect("AUTO"), Some("auto"));
        assert_eq!(image.resolution("2k"), Some("2K"));
        assert_eq!(image.resolution("4K"), None);
        assert_eq!(
            image.line(),
            "grok  grok-imagine-image-2.0  Quality 2.0  [1K,2K]  ~13s"
        );
        assert_eq!(image.to_json()["model_id"], "grok-imagine-image-2.0");
        assert_eq!(image.max_refs, Some(5));
        assert_eq!(image.to_json()["max_refs"], 5);
        let video = find(&models, "grok-imagine-video-1.5", "video").unwrap();
        assert_eq!(video.res_default.as_deref(), Some("480p"));
        assert_eq!(video.architecture, "grok");
        assert!(find(&models, "grok-imagine-video-1.5", "image").is_none());
        assert!(resolution_rank("1080p") > resolution_rank(R2V_MAX_RESOLUTION));
        assert!(video.takes("audio") && !video.takes("video"));
        assert!(image.takes("anything"));
        assert_eq!(video.nearest_aspect(672, 448), Some("3:2"));
        assert_eq!(video.nearest_aspect(1920, 1088), Some("16:9"));
        assert_eq!(video_input_model(&models).unwrap().id, "grok-imagine-video");
    }
}
