//! Video generation via `POST /videos/generations` + polling, translated from
//! grokcli's `media/video.py`. Submit returns a `request_id`; poll
//! `GET /videos/{request_id}` every few seconds until the status is terminal,
//! then download the result. Text-to-video, image-to-video (first frame),
//! reference-to-video (with preset-voice narration), extension and editing.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::auth::oauth::{hex, random_bytes};
use crate::client::GrokClient;
use crate::errors::{Error, Result};
use crate::media::files;
use crate::models::{
    resolution_rank, MAX_REFERENCE_AUDIOS, MAX_REFERENCE_IMAGES, R2V_MAX_RESOLUTION,
    VIDEO_DURATION_MAX, VIDEO_DURATION_MIN, VIDEO_EXTEND_DURATION_MAX, VIDEO_EXTEND_DURATION_MIN,
};

pub const POLL_INTERVAL: Duration = Duration::from_secs(5);
pub const POLL_TIMEOUT: Duration = Duration::from_secs(600);
const DONE: [&str; 4] = ["done", "succeeded", "success", "completed"];
const FAILED: [&str; 5] = ["failed", "error", "expired", "cancelled", "canceled"];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoRequest {
    pub prompt: String,
    pub model: String,
    pub aspect_ratio: String,
    pub resolution: String,
    pub duration: u32,
    pub image: Option<String>,
    pub reference_images: Vec<String>,
    pub reference_audios: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoResult {
    pub request_id: String,
    pub url: String,
    pub result: Value,
}

pub fn generation_payload(request: &VideoRequest) -> Result<Value> {
    // Validated explicitly rather than clamped: never change what was asked.
    if !(VIDEO_DURATION_MIN..=VIDEO_DURATION_MAX).contains(&request.duration) {
        return Err(Error::usage(format!(
            "Duration {}s is out of range for {} ({VIDEO_DURATION_MIN}-{VIDEO_DURATION_MAX}s).",
            request.duration, request.model
        ))
        .hint("Choose a duration within the model's supported range."));
    }
    if request.reference_images.len() > MAX_REFERENCE_IMAGES {
        return Err(Error::usage(format!(
            "At most {MAX_REFERENCE_IMAGES} reference images are allowed for reference-to-video."
        ))
        .hint(format!(
            "Pick the strongest {MAX_REFERENCE_IMAGES} references or split into multiple videos."
        )));
    }
    if request.reference_audios.len() > MAX_REFERENCE_AUDIOS {
        return Err(Error::usage(format!(
            "At most {MAX_REFERENCE_AUDIOS} preset voices are allowed for reference-to-video narration."
        ))
        .hint(format!(
            "Tag each voice in the prompt as <AUDIO_0>..<AUDIO_{}>.",
            MAX_REFERENCE_AUDIOS - 1
        )));
    }
    if !request.reference_images.is_empty()
        && resolution_rank(&request.resolution) > resolution_rank(R2V_MAX_RESOLUTION)
    {
        return Err(Error::usage(format!(
            "Reference-to-video is capped at {R2V_MAX_RESOLUTION} on {} (got {}).",
            request.model, request.resolution
        ))
        .hint(format!("Choose {R2V_MAX_RESOLUTION} or lower for --ref (text- and image-to-video support 1080p).")));
    }
    let mut payload = json!({
        "model": request.model,
        "prompt": request.prompt,
        "duration": request.duration,
        "aspect_ratio": request.aspect_ratio,
        "resolution": request.resolution,
    });
    if let Some(image) = &request.image {
        payload["image"] = json!({"url": files::image_to_data_uri(image)});
    }
    if !request.reference_images.is_empty() {
        payload["reference_images"] = request
            .reference_images
            .iter()
            .map(|p| json!({"url": files::image_to_data_uri(p)}))
            .collect();
    }
    if !request.reference_audios.is_empty() {
        payload["reference_audios"] = request
            .reference_audios
            .iter()
            .map(|v| json!({"voice_id": v}))
            .collect();
    }
    Ok(payload)
}

fn idempotency_headers() -> Vec<(String, String)> {
    vec![("x-idempotency-key".into(), hex(&random_bytes::<16>()))]
}

pub fn request_id(submit: &Value) -> Result<String> {
    submit
        .get("request_id")
        .or_else(|| submit.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .ok_or_else(|| Error::general("The video API did not return a request_id."))
}

pub fn status_of(result: &Value) -> String {
    result
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub fn is_done(result: &Value) -> bool {
    DONE.contains(&status_of(result).as_str()) || result.get("video").is_some_and(|v| !v.is_null())
}

pub fn failure_error(result: &Value, status: &str) -> Error {
    let detail = result
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("status: {status}"));
    let lowered = detail.to_ascii_lowercase();
    if lowered.contains("policy") || lowered.contains("moderation") {
        Error::content_filter(format!("Video generation blocked: {detail}")).code("content_filter")
    } else {
        Error::general(format!("Video generation failed: {detail}"))
    }
}

pub fn video_url(result: &Value) -> Result<String> {
    if let Some(video) = result.get("video").and_then(Value::as_object) {
        // respect_moderation=false means the output was withheld: url is empty.
        if video.get("respect_moderation") == Some(&Value::Bool(false)) {
            return Err(Error::content_filter(
                "The video was withheld by moderation (respect_moderation=false).",
            )
            .code("content_filter"));
        }
        if let Some(url) = video.get("url").and_then(Value::as_str) {
            return Ok(url.to_string());
        }
    }
    result
        .get("url")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Error::general("The completed video response had no downloadable URL."))
}

pub fn fetch(client: &GrokClient, request_id: &str) -> Result<Value> {
    client.request_json("GET", &format!("/videos/{request_id}"), None, &Vec::new())
}

/// Polls until the job is terminal; `on_status(status, elapsed_secs, progress)`.
fn poll(
    client: &GrokClient,
    request_id: &str,
    on_status: &mut dyn FnMut(&str, u64, Option<i64>),
) -> Result<Value> {
    let started = Instant::now();
    while started.elapsed() < POLL_TIMEOUT {
        let result = fetch(client, request_id)?;
        let status = status_of(&result);
        if is_done(&result) {
            return Ok(result);
        }
        if FAILED.contains(&status.as_str()) {
            return Err(failure_error(&result, &status));
        }
        let progress = result.get("progress").and_then(Value::as_i64);
        on_status(
            if status.is_empty() {
                "pending"
            } else {
                &status
            },
            started.elapsed().as_secs(),
            progress,
        );
        std::thread::sleep(POLL_INTERVAL);
    }
    Err(Error::timeout(format!(
        "Video generation timed out after {}s.",
        POLL_TIMEOUT.as_secs()
    ))
    .code("video_timeout"))
}

fn submit_and_wait(
    client: &GrokClient,
    path: &str,
    payload: &Value,
    on_status: &mut dyn FnMut(&str, u64, Option<i64>),
) -> Result<VideoResult> {
    let submit = client.request_json("POST", path, Some(payload), &idempotency_headers())?;
    let request_id = request_id(&submit)?;
    let result = poll(client, &request_id, on_status)?;
    let url = video_url(&result)?;
    Ok(VideoResult {
        request_id,
        url,
        result,
    })
}

pub fn generate_video(
    client: &GrokClient,
    request: &VideoRequest,
    on_status: &mut dyn FnMut(&str, u64, Option<i64>),
) -> Result<VideoResult> {
    let payload = generation_payload(request)?;
    submit_and_wait(client, "/videos/generations", &payload, on_status)
}

/// Extends a video via `POST /videos/extensions` (segments of 2-10s).
pub fn extend_video(
    client: &GrokClient,
    video: &str,
    model: &str,
    duration: u32,
    prompt: Option<&str>,
    on_status: &mut dyn FnMut(&str, u64, Option<i64>),
) -> Result<VideoResult> {
    if !(VIDEO_EXTEND_DURATION_MIN..=VIDEO_EXTEND_DURATION_MAX).contains(&duration) {
        return Err(Error::usage(format!(
            "Extension duration {duration}s is out of range for {model} ({VIDEO_EXTEND_DURATION_MIN}-{VIDEO_EXTEND_DURATION_MAX}s)."
        ))
        .hint("Choose an extension duration within the API's supported range."));
    }
    let mut payload = json!({"model": model, "video": {"url": files::video_to_url(video)?}, "duration": duration});
    if let Some(prompt) = prompt.filter(|p| !p.trim().is_empty()) {
        payload["prompt"] = prompt.into();
    }
    submit_and_wait(client, "/videos/extensions", &payload, on_status)
}

/// Edits a video via `POST /videos/edits`; the output keeps the input's
/// length and is capped at 720p.
pub fn edit_video(
    client: &GrokClient,
    video: &str,
    model: &str,
    prompt: &str,
    on_status: &mut dyn FnMut(&str, u64, Option<i64>),
) -> Result<VideoResult> {
    if prompt.trim().is_empty() {
        return Err(Error::usage("Empty prompt.").hint(
            "Describe the edit, e.g. imagine video-edit --src clip.mp4 \"add a neon glow\"",
        ));
    }
    let payload =
        json!({"model": model, "prompt": prompt, "video": {"url": files::video_to_url(video)?}});
    submit_and_wait(client, "/videos/edits", &payload, on_status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> VideoRequest {
        VideoRequest {
            prompt: "a wave".into(),
            model: "grok-imagine-video-1.5".into(),
            aspect_ratio: "16:9".into(),
            resolution: "720p".into(),
            duration: 8,
            ..Default::default()
        }
    }

    #[test]
    fn payloads_and_limits_follow_grokcli() {
        assert_eq!(
            generation_payload(&request()).unwrap(),
            json!({"model": "grok-imagine-video-1.5", "prompt": "a wave", "duration": 8, "aspect_ratio": "16:9", "resolution": "720p"})
        );
        assert!(generation_payload(&VideoRequest {
            duration: 16,
            ..request()
        })
        .is_err());
        let r2v = VideoRequest {
            reference_images: vec!["https://r".into()],
            resolution: "1080p".into(),
            ..request()
        };
        assert!(generation_payload(&r2v)
            .unwrap_err()
            .message
            .contains("capped at 720p"));
        let voiced = VideoRequest {
            reference_audios: vec!["eve".into()],
            ..request()
        };
        assert_eq!(
            generation_payload(&voiced).unwrap()["reference_audios"],
            json!([{"voice_id": "eve"}])
        );
        assert!(generation_payload(&VideoRequest {
            reference_audios: vec!["a".into(); 4],
            ..request()
        })
        .is_err());
    }

    #[test]
    fn job_results_are_read_like_grokcli() {
        assert_eq!(request_id(&json!({"id": "r1"})).unwrap(), "r1");
        assert!(request_id(&json!({})).is_err());
        assert!(is_done(&json!({"status": "Succeeded"})));
        assert!(is_done(
            &json!({"status": "pending", "video": {"url": "u"}})
        ));
        assert!(!is_done(&json!({"status": "pending"})));
        assert_eq!(
            video_url(&json!({"video": {"url": "https://v"}})).unwrap(),
            "https://v"
        );
        assert_eq!(
            video_url(&json!({"url": "https://w"})).unwrap(),
            "https://w"
        );
        assert_eq!(
            video_url(&json!({"video": {"respect_moderation": false}}))
                .unwrap_err()
                .exit_code,
            crate::errors::ExitCode::ContentFilter
        );
        let blocked = failure_error(&json!({"error": {"message": "Content policy"}}), "failed");
        assert_eq!(blocked.exit_code, crate::errors::ExitCode::ContentFilter);
        assert_eq!(
            failure_error(&json!({}), "expired").message,
            "Video generation failed: status: expired"
        );
    }
}
