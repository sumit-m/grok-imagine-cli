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
    VIDEO_EXTEND_SOURCE_MIN_SECONDS,
};

pub const POLL_INTERVAL: Duration = Duration::from_secs(5);
pub const POLL_TIMEOUT: Duration = Duration::from_secs(600);
const DONE: [&str; 4] = ["done", "succeeded", "success", "completed"];
const FAILED: [&str; 5] = ["failed", "error", "expired", "cancelled", "canceled"];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoRequest {
    pub prompt: String,
    pub model: String,
    pub aspect_ratio: Option<String>,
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
        "resolution": request.resolution,
    });
    if let Some(aspect) = &request.aspect_ratio {
        payload["aspect_ratio"] = aspect.as_str().into();
    }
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
/// What an extension asks for when its command gives no prompt.
pub const EXTEND_PROMPT: &str = "Continue the video.";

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
    check_extend_source(video)?;
    // The API requires a prompt; without one, the video just carries on.
    let prompt = prompt
        .filter(|p| !p.trim().is_empty())
        .unwrap_or(EXTEND_PROMPT);
    let payload = json!({"model": model, "video": {"url": files::video_to_url(video)?}, "duration": duration, "prompt": prompt});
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

/// Refuses a local source too short to extend before it is uploaded; the
/// API would refuse it only after.
fn check_extend_source(video: &str) -> Result<()> {
    let path = std::path::Path::new(video);
    let seconds = path
        .is_file()
        .then(|| mp4_info(path))
        .flatten()
        .and_then(|info| info.seconds);
    match seconds {
        Some(seconds) if seconds < VIDEO_EXTEND_SOURCE_MIN_SECONDS => Err(Error::usage(format!(
            "The video is {:.1}s long; extending needs at least {VIDEO_EXTEND_SOURCE_MIN_SECONDS:.0}s.",
            seconds
        ))
        .hint("Extend a longer video, or use video-edit, which keeps its length.")),
        _ => Ok(()),
    }
}

/// What an MP4 says about itself: its first visual track's size (`tkhd`)
/// and its length (`mvhd`).
pub struct Mp4Info {
    pub size: Option<(usize, usize)>,
    pub seconds: Option<f64>,
}

pub fn mp4_info(path: &std::path::Path) -> Option<Mp4Info> {
    let bytes = std::fs::read(path).ok()?;
    Some(Mp4Info {
        size: mp4_dimensions(&bytes),
        seconds: mp4_seconds(&bytes),
    })
}

/// The `(type, body)` of each box in `bytes`, up to a malformed one.
fn mp4_boxes(bytes: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut boxes = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let Some(size32) = be_u64(bytes, at, 4) else {
            break;
        };
        let (header, size) = match size32 {
            1 => match be_u64(bytes, at + 8, 8) {
                Some(size) => (16, size as usize),
                None => break,
            },
            0 => (8, bytes.len() - at),
            n => (8, n as usize),
        };
        let Some(end) = at
            .checked_add(size)
            .filter(|&e| e <= bytes.len() && size >= header)
        else {
            break;
        };
        boxes.push((&bytes[at + 4..at + 8], &bytes[at + header..end]));
        at = end;
    }
    boxes
}

/// The big-endian number of `len` bytes at `at`.
fn be_u64(bytes: &[u8], at: usize, len: usize) -> Option<u64> {
    let field = bytes.get(at..at.checked_add(len)?)?;
    Some(
        field
            .iter()
            .fold(0, |value, &byte| (value << 8) | u64::from(byte)),
    )
}

fn mp4_dimensions(bytes: &[u8]) -> Option<(usize, usize)> {
    mp4_boxes(bytes)
        .into_iter()
        .find_map(|(kind, body)| match kind {
            b"moov" | b"trak" => mp4_dimensions(body),
            b"tkhd" if body.len() >= 8 => {
                let tail = body.len() - 8;
                let width = be_u64(body, tail, 4)? >> 16;
                let height = be_u64(body, tail + 4, 4)? >> 16;
                (width > 0 && height > 0).then_some((width as usize, height as usize))
            }
            _ => None,
        })
}

fn mp4_seconds(bytes: &[u8]) -> Option<f64> {
    let child = |bytes, kind: &[u8; 4]| {
        mp4_boxes(bytes)
            .into_iter()
            .find_map(|(found, body)| (found == kind).then_some(body))
    };
    let header = child(child(bytes, b"moov")?, b"mvhd")?;
    let (timescale, duration) = match header.first()? {
        1 => (be_u64(header, 20, 4)?, be_u64(header, 24, 8)?),
        _ => (be_u64(header, 12, 4)?, be_u64(header, 16, 4)?),
    };
    (timescale > 0).then(|| duration as f64 / timescale as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn mp4_size_comes_from_the_first_visual_track() {
        let tkhd = |w: u32, h: u32| {
            let mut body = vec![0u8; 76];
            body.extend_from_slice(&(w << 16).to_be_bytes());
            body.extend_from_slice(&(h << 16).to_be_bytes());
            mp4_box(b"tkhd", &body)
        };
        let audio = mp4_box(b"trak", &tkhd(0, 0));
        let video = mp4_box(b"trak", &tkhd(672, 448));
        let mut file = mp4_box(b"ftyp", b"isom");
        file.extend(mp4_box(b"moov", &[audio, video].concat()));
        assert_eq!(mp4_dimensions(&file), Some((672, 448)));
        assert_eq!(mp4_dimensions(b"not an mp4"), None);
    }

    #[test]
    fn a_short_local_video_is_refused_before_upload() {
        let movie = |ms: u32| {
            let mut header = vec![0; 20];
            header[12..16].copy_from_slice(&1000u32.to_be_bytes());
            header[16..20].copy_from_slice(&ms.to_be_bytes());
            mp4_box(b"moov", &mp4_box(b"mvhd", &header))
        };
        let dir = std::env::temp_dir().join(format!("imagine-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let short = dir.join("short.mp4");
        let long = dir.join("long.mp4");
        std::fs::write(&short, movie(1000)).unwrap();
        std::fs::write(&long, movie(2000)).unwrap();
        let refused = check_extend_source(short.to_str().unwrap()).unwrap_err();
        assert!(refused.to_string().contains("1.0s long"), "{refused}");
        assert!(check_extend_source(long.to_str().unwrap()).is_ok());
        assert!(check_extend_source("https://example.com/v.mp4").is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mp4_length_comes_from_the_movie_header() {
        let mut v0 = vec![0; 20];
        v0[12..16].copy_from_slice(&1000u32.to_be_bytes());
        v0[16..20].copy_from_slice(&6040u32.to_be_bytes());
        let mut file = mp4_box(b"ftyp", b"isom");
        file.extend(mp4_box(b"moov", &mp4_box(b"mvhd", &v0)));
        assert_eq!(mp4_seconds(&file), Some(6.04));

        let mut v1 = vec![0; 32];
        v1[0] = 1;
        v1[20..24].copy_from_slice(&600u32.to_be_bytes());
        v1[24..32].copy_from_slice(&1800u64.to_be_bytes());
        assert_eq!(
            mp4_seconds(&mp4_box(b"moov", &mp4_box(b"mvhd", &v1))),
            Some(3.0)
        );
        assert_eq!(mp4_seconds(b"not an mp4"), None);
    }

    fn request() -> VideoRequest {
        VideoRequest {
            prompt: "a wave".into(),
            model: "grok-imagine-video-1.5".into(),
            aspect_ratio: Some("16:9".into()),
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
