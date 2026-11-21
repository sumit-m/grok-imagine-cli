//! Media file helpers, translated from grokcli's `media/files.py` (safe names,
//! timestamped paths, saving, data URIs), plus imagine's `--output` rules.

use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};

use crate::errors::{Error, Result};
use crate::fsutil;

/// Prompt text as a filesystem-safe slug.
pub fn safe_filename(text: &str, max_len: usize) -> String {
    let kept: String = text
        .chars()
        .take(max_len)
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .collect();
    let slug = kept.split_whitespace().collect::<Vec<_>>().join("_");
    if slug.is_empty() {
        "output".into()
    } else {
        slug
    }
}

/// `<timestamp>_<label>[_<index>].<ext>`, as grokcli names its outputs.
pub fn output_name(stamp: &str, label: &str, ext: &str, index: Option<usize>) -> String {
    let suffix = index.map(|i| format!("_{i}")).unwrap_or_default();
    format!(
        "{stamp}_{}{suffix}.{}",
        safe_filename(label, 40),
        ext.trim_start_matches('.')
    )
}

/// `%Y%m%d_%H%M%S`. grokcli stamps local time; std has no time zones, so UTC.
pub fn timestamp(now: std::time::SystemTime) -> String {
    let text = humantime::format_rfc3339_seconds(now).to_string();
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    format!("{}_{}", &digits[..8], &digits[8..14])
}

/// `--output`: a directory (existing, ending in a separator, or with
/// no extension) gets `default_name`; a file path keeps its name, with the
/// extension of what came back and `_<n>` when there are several.
pub fn target_path(output: &Path, default_name: &str, ext: &str, index: Option<usize>) -> PathBuf {
    let text = output.to_string_lossy();
    let is_dir = output.is_dir()
        || text.ends_with('/')
        || text.ends_with('\\')
        || output.extension().is_none();
    if is_dir {
        return output.join(default_name);
    }
    let stem = output
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let suffix = index.map(|i| format!("_{i}")).unwrap_or_default();
    output.with_file_name(format!("{stem}{suffix}.{ext}"))
}

pub fn sidecar_path(media: &Path) -> PathBuf {
    media.with_extension("json")
}

pub fn save_bytes(path: &Path, data: &[u8]) -> Result<PathBuf> {
    fsutil::atomic_write(path, data)?;
    Ok(path.to_path_buf())
}

/// A base64 (optionally data-URI) payload as bytes.
pub fn decode_b64(value: &str) -> Result<Vec<u8>> {
    let data = match value.split_once(',') {
        Some((head, rest)) if head.starts_with("data:") => rest,
        _ => value,
    };
    BASE64
        .decode(data.trim())
        .map_err(|e| Error::general(format!("The API returned unreadable media data: {e}")))
}

/// Python's `mimetypes.guess_type` for the media types imagine handles.
pub fn guess_mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" | "jpe" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "avif" => "image/avif",
        "heic" => "image/heic",
        "svg" => "image/svg+xml",
        "ico" => "image/vnd.microsoft.icon",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "m4v" => "video/x-m4v",
        _ => return None,
    })
}

/// A local image as a `data:` URI; anything else (a URL, a missing file, a
/// non-image) is returned unchanged for the API to judge.
pub fn image_to_data_uri(source: &str) -> String {
    let path = Path::new(source);
    if !path.is_file() {
        return source.to_string();
    }
    match guess_mime(path) {
        Some(mime) if mime.starts_with("image/") => match std::fs::read(path) {
            Ok(bytes) => format!("data:{mime};base64,{}", BASE64.encode(bytes)),
            Err(_) => source.to_string(),
        },
        _ => source.to_string(),
    }
}

/// An http(s) or data URL unchanged; a local video file as a `data:` URI.
pub fn video_to_url(video: &str) -> Result<String> {
    if ["http://", "https://", "data:"]
        .iter()
        .any(|p| video.starts_with(p))
    {
        return Ok(video.to_string());
    }
    let path = Path::new(video);
    if !path.is_file() {
        return Err(Error::usage(format!("Video not found: {video}"))
            .hint("Pass a local video file or an http(s) URL."));
    }
    let mime = guess_mime(path).unwrap_or("video/mp4");
    let bytes =
        std::fs::read(path).map_err(|e| Error::usage(format!("Could not read {video}: {e}")))?;
    Ok(format!("data:{mime};base64,{}", BASE64.encode(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn names_follow_grokcli() {
        assert_eq!(
            safe_filename("A red fox, in snow!", 40),
            "A_red_fox_in_snow"
        );
        assert_eq!(safe_filename("!!!", 40), "output");
        assert_eq!(
            output_name("20261121_101500", "a fox", "jpg", Some(2)),
            "20261121_101500_a_fox_2.jpg"
        );
        assert_eq!(
            timestamp(UNIX_EPOCH + Duration::from_secs(1_795_000_000)),
            "20261118_110640"
        );
    }

    #[test]
    fn output_targets_follow_the_output_rules() {
        let dir = std::env::temp_dir();
        assert_eq!(target_path(&dir, "n.jpg", "jpg", None), dir.join("n.jpg"));
        assert_eq!(
            target_path(Path::new("out/new"), "n.jpg", "jpg", None),
            Path::new("out/new/n.jpg")
        );
        assert_eq!(
            target_path(Path::new("out/fox.png"), "n.jpg", "jpg", None),
            Path::new("out/fox.jpg")
        );
        assert_eq!(
            target_path(Path::new("out/fox.png"), "n.jpg", "png", Some(2)),
            Path::new("out/fox_2.png")
        );
        assert_eq!(
            sidecar_path(Path::new("out/fox.jpg")),
            Path::new("out/fox.json")
        );
    }

    #[test]
    fn sources_and_payloads() {
        assert_eq!(decode_b64("data:image/png;base64,aGk=").unwrap(), b"hi");
        assert_eq!(decode_b64("aGk=").unwrap(), b"hi");
        assert_eq!(image_to_data_uri("https://x/y.png"), "https://x/y.png");
        assert_eq!(image_to_data_uri("missing.png"), "missing.png");
        let file = std::env::temp_dir().join(format!("imagine-src-{}.png", std::process::id()));
        std::fs::write(&file, b"hi").unwrap();
        assert_eq!(
            image_to_data_uri(&file.to_string_lossy()),
            "data:image/png;base64,aGk="
        );
        assert!(video_to_url("nope.mp4").is_err());
        assert_eq!(video_to_url("https://v/x.mp4").unwrap(), "https://v/x.mp4");
    }
}
