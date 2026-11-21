//! `presets.ini`: ready-made settings applied with `--preset <name>`.
//! Precedence: flag ▸ preset ▸ default. The preset's prompt is appended to
//! the command's with ", ", or used alone when the command gives none. A
//! preset with `media=image` or `media=video` works only with those commands.

use crate::ini;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Preset {
    pub model_id: Option<String>,
    pub resolution: Option<String>,
    pub aspect_ratio: Option<String>,
    pub prompt: Option<String>,
    pub quality: Option<String>,
    pub duration: Option<String>,
    /// `image` or `video`, lower-case; any command when unset.
    pub media: Option<String>,
}

pub fn find(text: &str, name: &str) -> Option<Preset> {
    let sections = ini::parse(text);
    let fields = ini::section(&sections, name)?;
    let get = |key: &str| ini::get(fields, key).map(str::to_string);
    Some(Preset {
        model_id: get("model_id"),
        resolution: get("resolution"),
        aspect_ratio: get("aspect_ratio"),
        prompt: get("prompt"),
        quality: get("quality"),
        duration: get("duration"),
        media: get("media").map(|m| m.trim().to_ascii_lowercase()),
    })
}

pub fn join_prompt(command: Option<&str>, preset: Option<&str>) -> Option<String> {
    let command = command.map(str::trim).filter(|p| !p.is_empty());
    let preset = preset.map(str::trim).filter(|p| !p.is_empty());
    match (command, preset) {
        (Some(c), Some(p)) => Some(format!("{c}, {p}")),
        (Some(one), None) | (None, Some(one)) => Some(one.to_string()),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_by_name_and_prompt_joining() {
        let preset = find(
            "[Logo]\nmodel_id=m\naspect_ratio=1:1\nprompt=flat\nmode=gems\n",
            "logo",
        )
        .unwrap();
        assert_eq!(preset.model_id.as_deref(), Some("m"));
        assert_eq!(preset.resolution, None);
        assert_eq!(preset.media, None);
        let video = find(
            "[slow-mo]
media = Video
duration=10
",
            "slow-mo",
        )
        .unwrap();
        assert_eq!(video.media.as_deref(), Some("video"));
        assert_eq!(video.duration.as_deref(), Some("10"));
        assert!(find("[a]\n", "b").is_none());
        assert_eq!(
            join_prompt(Some("a fox"), Some("flat")).unwrap(),
            "a fox, flat"
        );
        assert_eq!(join_prompt(Some(" "), Some("flat")).unwrap(), "flat");
        assert_eq!(join_prompt(None, None), None);
    }
}
