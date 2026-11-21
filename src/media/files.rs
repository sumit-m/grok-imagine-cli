//! Media file helpers, translated from grokcli's `media/files.py` (saving,
//! data URIs), plus imagine's `--output` rules and file names.

use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};

use crate::auth::oauth::{hex, random_bytes};
use crate::errors::{Error, Result};
use crate::fsutil;

/// A random (version 4) UUID: a saved image's name, as a video's is its
/// request id. The image API returns no id of its own.
pub fn random_uuid() -> String {
    let mut bytes = random_bytes::<16>();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let h = hex(&bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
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

    #[test]
    fn image_names_are_random_v4_uuids() {
        let (a, b) = (random_uuid(), random_uuid());
        assert_ne!(a, b);
        let parts: Vec<usize> = a.split('-').map(str::len).collect();
        assert_eq!(parts, [8, 4, 4, 4, 12]);
        assert_eq!(&a[14..15], "4");
        assert!("89ab".contains(&a[19..20]));
        assert!(a.chars().all(|c| c == '-' || c.is_ascii_hexdigit()));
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
