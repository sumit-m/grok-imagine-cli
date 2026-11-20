//! Image generation (`POST /images/generations`) and edits
//! (`POST /images/edits`), translated from grokcli's `media/image.py`.
//! Each `data[]` item carries `b64_json`/`b64`/`base64` or a short-lived
//! `url`; both are handled. The extension follows the item's `mime_type`.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::client::GrokClient;
use crate::errors::{Error, Result};
use crate::media::files;
use crate::models::{IMAGE_COUNT_MAX, IMAGE_QUALITIES, MAX_EDIT_SOURCES};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImageRequest {
    pub prompt: String,
    pub model: String,
    pub aspect_ratio: Option<String>,
    pub resolution: Option<String>,
    pub n: u32,
    pub quality: Option<String>,
    pub response_format: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImageItem {
    pub b64: Option<String>,
    pub url: Option<String>,
    pub mime_type: Option<String>,
}

pub fn ext_for(mime_type: Option<&str>) -> &'static str {
    match mime_type {
        Some("image/jpeg" | "image/jpg") => "jpg",
        Some("image/webp") => "webp",
        _ => "png",
    }
}

fn check_count(n: u32) -> Result<()> {
    if n > IMAGE_COUNT_MAX {
        return Err(Error::usage(format!(
            "The image API accepts at most {IMAGE_COUNT_MAX} images per request."
        ))
        .hint(format!("You asked for {n}.")));
    }
    Ok(())
}

fn check_quality(quality: &str) -> Result<()> {
    if !IMAGE_QUALITIES.contains(&quality) {
        let mut valid = IMAGE_QUALITIES.to_vec();
        valid.sort_unstable();
        return Err(Error::usage(format!("Invalid quality {quality:?}."))
            .hint(format!("Choose from: {}", valid.join(", "))));
    }
    Ok(())
}

fn check_response_format(format: &str) -> Result<()> {
    if !["url", "b64_json"].contains(&format) {
        return Err(Error::usage(format!("Invalid response format {format:?}."))
            .hint("Choose from: b64_json, url"));
    }
    Ok(())
}

fn add_options(payload: &mut Value, request: &ImageRequest) -> Result<()> {
    if let Some(quality) = &request.quality {
        check_quality(quality)?;
        payload["quality"] = quality.as_str().into();
    }
    if let Some(format) = &request.response_format {
        check_response_format(format)?;
        payload["response_format"] = format.as_str().into();
    }
    Ok(())
}

pub fn items_from(data: &Value, what: &str) -> Result<Vec<ImageItem>> {
    let items = data
        .get("data")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .ok_or_else(|| Error::general(format!("The {what} API returned no image data.")))?;
    Ok(items
        .iter()
        .map(|item| {
            let text = |key: &str| {
                item.get(key)
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
            };
            ImageItem {
                b64: text("b64_json")
                    .or_else(|| text("b64"))
                    .or_else(|| text("base64")),
                url: text("url"),
                mime_type: text("mime_type"),
            }
        })
        .collect())
}

pub fn generation_payload(request: &ImageRequest) -> Result<Value> {
    check_count(request.n)?;
    let mut payload = json!({
        "model": request.model,
        "prompt": request.prompt,
        "n": request.n.max(1),
        "aspect_ratio": request.aspect_ratio,
        "resolution": request.resolution,
    });
    add_options(&mut payload, request)?;
    Ok(payload)
}

/// Local sources become data URIs; http(s) URLs pass through. Aspect and
/// resolution are sent only when given; omitted, the result follows the input.
pub fn edit_payload(request: &ImageRequest, sources: &[String]) -> Result<Value> {
    if sources.is_empty() {
        return Err(Error::usage("edit needs at least one source image.")
            .hint("Pass one with --src: imagine edit --src photo.png \"make it night\""));
    }
    if sources.len() > MAX_EDIT_SOURCES {
        return Err(Error::usage(format!(
            "edit accepts at most {MAX_EDIT_SOURCES} source images."
        )));
    }
    check_count(request.n)?;
    let images: Vec<Value> = sources
        .iter()
        .map(|s| json!({"url": files::image_to_data_uri(s)}))
        .collect();
    let mut payload = json!({
        "model": request.model,
        "prompt": request.prompt,
        "images": images,
        "n": request.n.max(1),
    });
    if let Some(aspect) = &request.aspect_ratio {
        payload["aspect_ratio"] = aspect.as_str().into();
    }
    if let Some(resolution) = &request.resolution {
        payload["resolution"] = resolution.as_str().into();
    }
    add_options(&mut payload, request)?;
    Ok(payload)
}

pub fn generate_images(client: &GrokClient, request: &ImageRequest) -> Result<Vec<ImageItem>> {
    let payload = generation_payload(request)?;
    let data = client.request_json("POST", "/images/generations", Some(&payload), &Vec::new())?;
    items_from(&data, "image")
}

pub fn edit_image(
    client: &GrokClient,
    request: &ImageRequest,
    sources: &[String],
) -> Result<Vec<ImageItem>> {
    let payload = edit_payload(request, sources)?;
    let data = client.request_json("POST", "/images/edits", Some(&payload), &Vec::new())?;
    items_from(&data, "image-edit")
}

pub fn save_item(client: &GrokClient, item: &ImageItem, path: &Path) -> Result<PathBuf> {
    if let Some(b64) = &item.b64 {
        return files::save_bytes(path, &files::decode_b64(b64)?);
    }
    if let Some(url) = &item.url {
        return client.download(url, path);
    }
    Err(Error::general(
        "Image item had neither base64 data nor a URL.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> ImageRequest {
        ImageRequest {
            prompt: "a fox".into(),
            model: "grok-imagine-image-2.0".into(),
            aspect_ratio: Some("1:1".into()),
            resolution: Some("2k".into()),
            n: 1,
            ..Default::default()
        }
    }

    #[test]
    fn generation_sends_what_grokcli_sends() {
        assert_eq!(
            generation_payload(&request()).unwrap(),
            json!({"model": "grok-imagine-image-2.0", "prompt": "a fox", "n": 1, "aspect_ratio": "1:1", "resolution": "2k"})
        );
        let with = ImageRequest {
            quality: Some("medium".into()),
            n: 3,
            ..request()
        };
        assert_eq!(generation_payload(&with).unwrap()["quality"], "medium");
        assert!(generation_payload(&ImageRequest { n: 11, ..request() }).is_err());
        assert!(generation_payload(&ImageRequest {
            quality: Some("high".into()),
            ..request()
        })
        .is_err());
    }

    #[test]
    fn edits_send_images_and_only_the_options_given() {
        let edit = ImageRequest {
            aspect_ratio: None,
            resolution: None,
            ..request()
        };
        let payload = edit_payload(&edit, &["https://x/a.png".into()]).unwrap();
        assert_eq!(payload["images"], json!([{"url": "https://x/a.png"}]));
        assert!(payload.get("aspect_ratio").is_none() && payload.get("resolution").is_none());
        assert!(edit_payload(&edit, &[]).is_err());
        assert!(edit_payload(&edit, &vec!["a".to_string(); 6]).is_err());
    }

    #[test]
    fn items_and_extensions() {
        let data = json!({"data": [{"b64_json": "aGk=", "mime_type": "image/jpeg"}, {"url": "https://u", "base64": ""}]});
        let items = items_from(&data, "image").unwrap();
        assert_eq!(items[0].b64.as_deref(), Some("aGk="));
        assert_eq!(items[1].url.as_deref(), Some("https://u"));
        assert!(items[1].b64.is_none());
        assert!(items_from(&json!({"data": []}), "image").is_err());
        assert_eq!(ext_for(Some("image/jpeg")), "jpg");
        assert_eq!(ext_for(Some("image/png")), "png");
        assert_eq!(ext_for(None), "png");
    }
}
