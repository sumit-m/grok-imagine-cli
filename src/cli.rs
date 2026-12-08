//! Commands and flags, dispatching to the grokcli translations. `--flag value` or `--flag=value`; loose words are the prompt.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use serde_json::{json, Value};

use crate::auth::login;
use crate::client::GrokClient;
use crate::config::{self, Overrides, Settings};
use crate::doctor;
use crate::errors::{Error, Result};
use crate::media::{faststart, files, image, video};
use crate::models::{self, Model};
use crate::output::{self, Record, Status};
use crate::presets::{self, Preset};
use crate::quota;

pub const HELP: &str =
    "imagine: Grok Imagine images and video from the terminal, on your Grok subscription

Commands:
  imagine generate <prompt> [--image <path|url> ...] [opts]
                                              (gen) images; with --image, from those images
  imagine video <prompt> [--image <frame>] [--ref <image> ...] [--voice <id> ...] [opts]
  imagine video-extend --src <video> [<prompt>] [--duration 2-10]
  imagine video-edit --src <video> <instructions>
  imagine status <id> [id ...] [--json]       look up video jobs by id
  imagine models [--json] [--live]            models, aspects, resolutions (models.ini)
  imagine quota [--json] [--duration <s> --res <r> --count <n> --ref-count <n>]
  imagine doctor [--offline] [--json]
  imagine login [--no-browser] [--manual-paste]
  imagine logout
  imagine whoami [--json]                     (account)
  imagine version                             (-v, --version)

Options for generate/video:
  --prompt <text>  --model <id|name>  --aspect <a>  --res <r>  --output <path>  --preset <name>
  generate: --image <path|url> (repeat; the first is the primary, name them <IMAGE_0>...)
            --count <1-10>  --quality <low|medium|auto>
  video: --duration <1-15>
Global: --verbose  --timeout <s>  --proxy <url>  --base-url <url>

--output: a folder gets the files plus a .json sidecar each; a file path keeps its name.
Without --output nothing is saved and the result URL is printed.
--json (generate, video, video-extend, video-edit): one object on stdout instead,
{\"items\": [{\"path\", \"sidecar\"}], \"cost\": <usd>}; errors as {\"error\": {...}} on stderr.";

#[derive(Debug, Default)]
pub struct Parsed {
    pub words: Vec<String>,
    values: HashMap<String, Vec<String>>,
    flags: Vec<String>,
}

impl Parsed {
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(|v| v.last())
            .map(String::as_str)
    }
    pub fn all(&self, name: &str) -> Vec<String> {
        self.values.get(name).cloned().unwrap_or_default()
    }
    pub fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|f| f == name)
    }
}

const GLOBAL_VALUES: [&str; 3] = ["--timeout", "--proxy", "--base-url"];

/// Splits `args` into words, value options and boolean flags; anything not
/// in `values` or `flags` (or the global options) is a usage error.
pub fn parse(args: &[String], values: &[&str], flags: &[&str]) -> Result<Parsed> {
    let mut parsed = Parsed::default();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        index += 1;
        if !arg.starts_with("--") || arg == "--" {
            parsed.words.push(arg.clone());
            continue;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name.to_string(), Some(value.to_string())),
            None => (arg.clone(), None),
        };
        if flags.contains(&name.as_str()) || name == "--verbose" {
            parsed.flags.push(name);
            continue;
        }
        if !values.contains(&name.as_str()) && !GLOBAL_VALUES.contains(&name.as_str()) {
            return Err(Error::usage(format!("Unknown option {name}."))
                .hint("Run `imagine help` to list commands and options."));
        }
        let value = match inline {
            Some(value) => value,
            None => {
                let value = args
                    .get(index)
                    .filter(|next| !next.starts_with("--"))
                    .ok_or_else(|| Error::usage(format!("{name} needs a value.")))?;
                index += 1;
                value.clone()
            }
        };
        parsed.values.entry(name).or_default().push(value);
    }
    Ok(parsed)
}

fn overrides(parsed: &Parsed) -> Overrides {
    Overrides {
        base_url: parsed.value("--base-url").map(str::to_string),
        timeout: parsed.value("--timeout").map(str::to_string),
        proxy: parsed.value("--proxy").map(str::to_string),
        verbose: parsed.flag("--verbose"),
    }
}

fn number<T: std::str::FromStr>(parsed: &Parsed, name: &str) -> Result<Option<T>> {
    parsed
        .value(name)
        .map(|v| {
            v.trim()
                .parse::<T>()
                .map_err(|_| Error::usage(format!("{name} must be a whole number, got {v:?}.")))
        })
        .transpose()
}

fn load_models(settings: &Settings) -> Result<Vec<Model>> {
    let text = std::fs::read_to_string(settings.models_path()).unwrap_or_default();
    let models = models::parse(&text);
    if models.is_empty() {
        return Err(Error::general(format!(
            "No models found: put models.ini next to imagine.exe ({}).",
            settings.home.display()
        )));
    }
    Ok(models)
}

/// The `--preset` named, for a command making `media` (`image` or `video`).
fn load_preset(settings: &Settings, parsed: &Parsed, media: &str) -> Result<Preset> {
    let Some(name) = parsed.value("--preset") else {
        return Ok(Preset::default());
    };
    let text = std::fs::read_to_string(settings.presets_path()).unwrap_or_default();
    let preset = presets::find(&text, name)
        .ok_or_else(|| Error::usage(format!("No preset named {name:?} in presets.ini.")))?;
    match preset.media.as_deref() {
        Some(made) if made != media => {
            let command = if made == "image" { "generate" } else { "video" };
            Err(
                Error::usage(format!("Preset {name:?} is for {made}s, not {media}s.")).hint(
                    format!("Use it with `imagine {command}`, or change media in presets.ini."),
                ),
            )
        }
        _ => Ok(preset),
    }
}

fn pick_model<'a>(models: &'a [Model], wanted: &str, media: &str) -> Result<&'a Model> {
    models::find(models, wanted, media).ok_or_else(|| {
        let ids: Vec<&str> = models
            .iter()
            .filter(|m| m.media == media)
            .map(|m| m.id.as_str())
            .collect();
        Error::usage(format!("Unknown {media} model {wanted:?}."))
            .hint(format!("Choose from: {}", ids.join(", ")))
    })
}

fn pick(listed: &[String], found: Option<&str>, wanted: &str, what: &str) -> Result<String> {
    found.map(str::to_string).ok_or_else(|| {
        Error::usage(format!("Invalid {what} {wanted:?}."))
            .hint(format!("Choose from: {}", listed.join(", ")))
    })
}

struct Resolved<'a> {
    model: &'a Model,
    prompt: String,
    aspect: Option<String>,
    resolution: Option<String>,
}

/// Flag ▸ preset ▸ the model's `models.ini` default. With `--image` sources,
/// aspect and resolution stay unset unless asked, so the result follows the input.
fn resolve<'a>(
    models: &'a [Model],
    parsed: &Parsed,
    preset: &Preset,
    default_model: &str,
    media: &str,
    keep_source_shape: bool,
) -> Result<Resolved<'a>> {
    let wanted_model = parsed
        .value("--model")
        .or(preset.model_id.as_deref())
        .unwrap_or(default_model);
    let model = pick_model(models, wanted_model, media)?;
    let words = (!parsed.words.is_empty()).then(|| parsed.words.join(" "));
    let command_prompt = parsed.value("--prompt").map(str::to_string).or(words);
    let prompt = presets::join_prompt(command_prompt.as_deref(), preset.prompt.as_deref())
        .unwrap_or_default();
    let aspect = match parsed.value("--aspect").or(preset.aspect_ratio.as_deref()) {
        Some(wanted) => Some(pick(
            &model.aspects,
            model.aspect(wanted),
            wanted,
            "aspect ratio",
        )?),
        None if keep_source_shape => None,
        None => model.aspect_default.clone(),
    };
    let resolution = match parsed.value("--res").or(preset.resolution.as_deref()) {
        Some(wanted) => Some(pick(
            &model.resolutions,
            model.resolution(wanted),
            wanted,
            "resolution",
        )?),
        None if keep_source_shape => None,
        None => model.res_default.clone(),
    };
    Ok(Resolved {
        model,
        prompt,
        aspect,
        resolution,
    })
}

fn image_size(path: &Path) -> Option<(usize, usize)> {
    imagesize::size(path).ok().map(|s| (s.width, s.height))
}

/// `generate`: from text, or from `--image` sources (xAI's `/images/edits`).
fn run_image(args: &[String]) -> Result<i32> {
    let parsed = parse(
        args,
        &[
            "--prompt",
            "--model",
            "--aspect",
            "--res",
            "--output",
            "--preset",
            "--count",
            "--quality",
            "--image",
        ],
        &["--json"],
    )?;
    let sources = parsed.all("--image");
    let from_images = !sources.is_empty();
    let settings = config::load(&overrides(&parsed));
    let models = load_models(&settings)?;
    let preset = load_preset(&settings, &parsed, "image")?;
    let resolved = resolve(
        &models,
        &parsed,
        &preset,
        &settings.image_model,
        "image",
        from_images,
    )?;
    if resolved.prompt.trim().is_empty() {
        return Err(if from_images {
            Error::usage("Empty prompt.")
                .hint("Describe the change: imagine generate --image photo.png \"make it night\"")
        } else {
            Error::usage("Empty prompt.")
                .hint("Provide a description: imagine generate \"a red fox\"")
        });
    }
    if let Some(max) = resolved.model.max_refs {
        if sources.len() > max as usize {
            let images = if max == 1 {
                "1 image".into()
            } else {
                format!("{max} images")
            };
            return Err(Error::usage(format!(
                "{} takes up to {images}; got {}.",
                resolved.model.display,
                sources.len()
            ))
            .hint("Pass fewer --image sources (max_refs in models.ini)."));
        }
    }
    let request = image::ImageRequest {
        prompt: resolved.prompt.clone(),
        model: resolved.model.id.clone(),
        aspect_ratio: resolved.aspect.clone(),
        resolution: resolved.resolution.as_ref().map(|r| r.to_ascii_lowercase()),
        n: number::<u32>(&parsed, "--count")?.unwrap_or(1),
        quality: parsed
            .value("--quality")
            .map(str::to_string)
            .or(preset.quality.clone()),
        response_format: None,
    };
    let client = GrokClient::new(&settings)?;
    let created_at = SystemTime::now();
    let started = Instant::now();
    let items = if from_images {
        image::edit_image(&client, &request, &sources)?
    } else {
        image::generate_images(&client, &request)?
    };
    let elapsed = started.elapsed().as_secs_f64();

    let mut lines = Vec::new();
    let mut results = Vec::new();
    let mut first_size = None;
    if let Some(out) = parsed.value("--output").map(PathBuf::from) {
        let several = items.len() > 1;
        for (index, item) in items.iter().enumerate() {
            let ext = image::ext_for(item.mime_type.as_deref());
            let number = several.then_some(index + 1);
            let name = format!("{}.{ext}", files::random_uuid());
            let path =
                image::save_item(&client, item, &files::target_path(&out, &name, ext, number))?;
            let size = image_size(&path);
            first_size = first_size.or(size);
            let mut extra = Vec::new();
            if let Some(quality) = &request.quality {
                extra.push(("quality", json!(quality)));
            }
            if from_images {
                extra.push(("sources", json!(sources)));
            }
            let record = Record {
                history_id: None,
                prompt: &request.prompt,
                model_id: &request.model,
                aspect_ratio: request.aspect_ratio.as_deref(),
                resolution: resolved.resolution.as_deref(),
                size,
                kind: "generate",
                duration_sec: elapsed,
                created_at,
                result_url: item.url.as_deref(),
                extra,
            };
            results.push(save_sidecar(&path, &record)?);
            if let Some(url) = &item.url {
                lines.push(format!("url: {url}"));
            }
            lines.push(output::saved_line(&path));
        }
    } else {
        for url in items.iter().filter_map(|item| item.url.as_ref()) {
            lines.push(format!("url: {url}"));
            results.push(json!({ "result_url": url }));
        }
    }
    let model_line = output::model_line(
        &request.model,
        request.aspect_ratio.as_deref(),
        resolved.resolution.as_deref(),
        first_size,
        None,
        elapsed,
    );
    let report = Report {
        model_line,
        cost: Some(quota::image_cost(items.len())),
        lines,
        items: results,
    };
    report.print(parsed.flag("--json"));
    Ok(0)
}

/// What a media command made: the human lines, or with `--json` one object
/// on stdout, `{"items": [...], "cost": <usd or null>}`. A saved file's item
/// is its `path` and its `sidecar`'s path (the sidecar holds the rest); an
/// unsaved one's is `result_url` (and `history_id`).
struct Report {
    model_line: String,
    cost: Option<f64>,
    lines: Vec<String>,
    items: Vec<serde_json::Value>,
}

impl Report {
    fn json(&self) -> serde_json::Value {
        json!({ "items": self.items, "cost": self.cost })
    }

    fn print(self, as_json: bool) {
        if as_json {
            println!("{}", self.json());
            return;
        }
        println!("{}", self.model_line);
        if let Some(usd) = self.cost {
            println!("{}", output::cost_line(usd));
        }
        for line in self.lines {
            println!("{line}");
        }
    }
}

/// Writes `media`'s sidecar beside it; returns the `--json` item.
fn save_sidecar(media: &Path, record: &Record) -> Result<serde_json::Value> {
    let sidecar = files::sidecar_path(media);
    let text = serde_json::to_string_pretty(&output::sidecar(media, record)).unwrap_or_default();
    files::save_bytes(&sidecar, text.as_bytes())?;
    Ok(json!({ "path": media, "sidecar": sidecar }))
}

fn on_status(status: &mut Status) -> impl FnMut(&str, u64, Option<i64>) + '_ {
    move |state, elapsed, progress| {
        let detail = progress.map(|p| format!(" {p}%")).unwrap_or_default();
        status.update(&format!("Rendering video... [{state}]{detail} {elapsed}s"));
    }
}

/// Downloads the video when `--output` is given, fast-start; returns the
/// saved path.
fn download_video(
    client: &GrokClient,
    parsed: &Parsed,
    result: &video::VideoResult,
) -> Result<Option<PathBuf>> {
    let Some(out) = parsed.value("--output").map(PathBuf::from) else {
        return Ok(None);
    };
    let target = files::target_path(&out, &format!("{}.mp4", result.request_id), "mp4", None);
    let saved = client.download(&result.url, &target)?;
    if let Err(e) = faststart::apply(&saved) {
        eprintln!(
            "warning: {} stays as downloaded (not fast-start): {e}",
            saved.display()
        );
    }
    Ok(Some(saved))
}

/// The result lines after the model line and the `--json` item, writing the
/// sidecar beside a saved video.
fn video_lines(
    result: &video::VideoResult,
    saved: Option<&Path>,
    record: &Record,
) -> Result<(Vec<String>, serde_json::Value)> {
    let mut lines = vec![
        format!("history_id: {}", result.request_id),
        format!("url: {}", result.url),
    ];
    let item = match saved {
        Some(path) => {
            lines.push(output::saved_line(path));
            save_sidecar(path, record)?
        }
        None => json!({ "history_id": result.request_id, "result_url": result.url }),
    };
    Ok((lines, item))
}

fn run_video(args: &[String]) -> Result<i32> {
    let parsed = parse(
        args,
        &[
            "--prompt",
            "--model",
            "--aspect",
            "--res",
            "--output",
            "--preset",
            "--duration",
            "--image",
            "--ref",
            "--voice",
        ],
        &["--json"],
    )?;
    let settings = config::load(&overrides(&parsed));
    let models = load_models(&settings)?;
    let preset = load_preset(&settings, &parsed, "video")?;
    let resolved = resolve(
        &models,
        &parsed,
        &preset,
        &settings.video_model,
        "video",
        false,
    )?;
    if resolved.prompt.trim().is_empty() {
        return Err(Error::usage("Empty prompt.")
            .hint("Provide a description: imagine video \"a wave crashing\""));
    }
    let duration = match number::<u32>(&parsed, "--duration")? {
        Some(d) => d,
        None => preset
            .duration
            .as_deref()
            .and_then(|d| d.trim().parse().ok())
            .unwrap_or(8),
    };
    let first_frame = parsed.value("--image").map(str::to_string);
    if first_frame.is_some() && parsed.value("--aspect").is_some() {
        return Err(Error::usage("--aspect does not apply with --image.")
            .hint("The video takes the first frame's shape; crop the image to change it."));
    }
    if !parsed.all("--voice").is_empty() && !resolved.model.takes("audio") {
        return Err(Error::usage(format!(
            "{} does not take preset voices.",
            resolved.model.id
        ))
        .hint("Use a model with audio in its models.ini inputs, e.g. grok-imagine-video-1.5."));
    }
    let request = video::VideoRequest {
        prompt: resolved.prompt.clone(),
        model: resolved.model.id.clone(),
        aspect_ratio: match first_frame {
            Some(_) => None,
            None => Some(resolved.aspect.clone().unwrap_or_else(|| "16:9".into())),
        },
        resolution: resolved
            .resolution
            .clone()
            .unwrap_or_else(|| "720p".into())
            .to_ascii_lowercase(),
        duration,
        image: first_frame,
        reference_images: parsed.all("--ref"),
        reference_audios: parsed.all("--voice"),
    };
    let client = GrokClient::new(&settings)?;
    let created_at = SystemTime::now();
    let started = Instant::now();
    let mut status = Status::new();
    status.update("Submitting video job...");
    let result = video::generate_video(&client, &request, &mut on_status(&mut status));
    status.finish();
    let result = result?;
    let elapsed = started.elapsed().as_secs_f64();
    let mut extra = vec![("duration", json!(request.duration))];
    if let Some(image) = &request.image {
        extra.push(("sources", json!([image])));
    }
    if !request.reference_images.is_empty() {
        extra.push(("references", json!(request.reference_images)));
    }
    if !request.reference_audios.is_empty() {
        extra.push(("voices", json!(request.reference_audios)));
    }
    let saved = download_video(&client, &parsed, &result)?;
    let size = saved
        .as_deref()
        .and_then(video::mp4_info)
        .and_then(|info| info.size);
    let aspect = request
        .aspect_ratio
        .as_deref()
        .or_else(|| size.and_then(|(w, h)| resolved.model.nearest_aspect(w, h)));
    let record = Record {
        history_id: Some(&result.request_id),
        prompt: &request.prompt,
        model_id: &request.model,
        aspect_ratio: aspect,
        resolution: Some(&request.resolution),
        size,
        kind: "video",
        duration_sec: elapsed,
        created_at,
        result_url: Some(&result.url),
        extra,
    };
    let (lines, item) = video_lines(&result, saved.as_deref(), &record)?;
    let clip = format!("{}s video", request.duration);
    let inputs = usize::from(request.image.is_some()) + request.reference_images.len();
    let report = Report {
        model_line: output::model_line(
            &request.model,
            aspect,
            Some(&request.resolution),
            size,
            Some(&clip),
            elapsed,
        ),
        cost: quota::video_cost(f64::from(request.duration), &request.resolution, inputs),
        lines,
        items: vec![item],
    };
    report.print(parsed.flag("--json"));
    Ok(0)
}

fn run_video_change(args: &[String], extend: bool) -> Result<i32> {
    let values: &[&str] = if extend {
        &[
            "--src",
            "--prompt",
            "--model",
            "--duration",
            "--output",
            "--preset",
        ]
    } else {
        &["--src", "--prompt", "--model", "--output", "--preset"]
    };
    let parsed = parse(args, values, &["--json"])?;
    let source = parsed.value("--src").map(str::to_string).ok_or_else(|| {
        Error::usage("Pass the video to change with --src.")
            .hint("e.g. imagine video-edit --src clip.mp4 \"add a neon glow\"")
    })?;
    let settings = config::load(&overrides(&parsed));
    let models = load_models(&settings)?;
    let preset = load_preset(&settings, &parsed, "video")?;
    // A preset's model counts only when it can take a video: most video
    // presets name a model for making videos, not changing them.
    let preset_model = preset
        .model_id
        .as_deref()
        .and_then(|id| models::find(&models, id, "video"))
        .filter(|model| model.takes("video"));
    let model = match (parsed.value("--model"), preset_model) {
        (Some(wanted), _) => pick_model(&models, wanted, "video")?,
        (None, Some(model)) => model,
        (None, None) => models::video_input_model(&models).ok_or_else(|| {
            Error::usage("No video model in models.ini takes a video as input.")
                .hint("Add inputs=text,image,video to grok-imagine-video in models.ini.")
        })?,
    };
    if !model.takes("video") {
        return Err(
            Error::usage(format!("{} does not take a video as input.", model.id))
                .hint("Leave out --model, or pick one with video in its models.ini inputs."),
        );
    }
    let words = (!parsed.words.is_empty()).then(|| parsed.words.join(" "));
    let command_prompt = parsed.value("--prompt").map(str::to_string).or(words);
    let prompt = presets::join_prompt(command_prompt.as_deref(), preset.prompt.as_deref())
        .unwrap_or_default();
    let client = GrokClient::new(&settings)?;
    let created_at = SystemTime::now();
    let started = Instant::now();
    let mut status = Status::new();
    status.update("Submitting video job...");
    let duration = match number::<u32>(&parsed, "--duration")? {
        Some(d) => d,
        None => preset
            .duration
            .as_deref()
            .and_then(|d| d.trim().parse().ok())
            .unwrap_or(6),
    };
    let result = if extend {
        video::extend_video(
            &client,
            &source,
            &model.id,
            duration,
            Some(&prompt),
            &mut on_status(&mut status),
        )
    } else {
        video::edit_video(
            &client,
            &source,
            &model.id,
            &prompt,
            &mut on_status(&mut status),
        )
    };
    status.finish();
    let result = result?;
    let elapsed = started.elapsed().as_secs_f64();
    let mut extra = vec![("sources", json!([source]))];
    if extend {
        extra.push(("extend_by", json!(duration)));
    }
    let saved = download_video(&client, &parsed, &result)?;
    let info = saved.as_deref().and_then(video::mp4_info);
    let size = info.as_ref().and_then(|info| info.size);
    // `duration` is the whole video's length, as for a generated one; an
    // extension's added seconds are `extend_by`.
    if let Some(seconds) = info.as_ref().and_then(|info| info.seconds) {
        extra.push(("duration", json!(seconds.round() as u32)));
    }
    let aspect = size.and_then(|(w, h)| model.nearest_aspect(w, h));
    let record = Record {
        history_id: Some(&result.request_id),
        prompt: &prompt,
        model_id: &model.id,
        aspect_ratio: aspect,
        resolution: None,
        size,
        kind: if extend { "video-extend" } else { "video-edit" },
        duration_sec: elapsed,
        created_at,
        result_url: Some(&result.url),
        extra,
    };
    let (lines, item) = video_lines(&result, saved.as_deref(), &record)?;
    let clip = extend.then(|| format!("+{duration}s"));
    // An extension costs its added seconds, an edit the whole video's.
    let seconds = if extend {
        Some(f64::from(duration))
    } else {
        info.as_ref().and_then(|info| info.seconds)
    };
    let resolution = size.map(|(w, h)| quota::resolution_for(w.min(h)));
    let report = Report {
        model_line: output::model_line(&model.id, aspect, None, size, clip.as_deref(), elapsed),
        cost: seconds
            .zip(resolution)
            .and_then(|(seconds, resolution)| quota::video_cost(seconds, resolution, 0)),
        lines,
        items: vec![item],
    };
    report.print(parsed.flag("--json"));
    Ok(0)
}

/// `status`: `<id>  <status>`, with the result URL once done, or
/// `<id>  not_found`.
fn run_status(args: &[String]) -> Result<i32> {
    let parsed = parse(args, &[], &["--json"])?;
    if parsed.words.is_empty() {
        return Err(Error::usage(
            "Give one or more job ids: imagine status <id> [id ...]",
        ));
    }
    let settings = config::load(&overrides(&parsed));
    let client = GrokClient::new(&settings)?;
    let mut rows = Vec::new();
    for id in &parsed.words {
        let row = match video::fetch(&client, id) {
            Ok(result) => {
                let status = video::status_of(&result);
                let status = if status.is_empty() && video::is_done(&result) {
                    "done".into()
                } else {
                    status
                };
                let mut row = json!({"id": id, "status": status});
                if video::is_done(&result) {
                    if let Ok(url) = video::video_url(&result) {
                        row["url"] = url.into();
                    }
                }
                if let Some(progress) = result.get("progress").filter(|p| p.is_number()) {
                    row["progress"] = progress.clone();
                }
                row
            }
            Err(error) if error.status_code == Some(404) => {
                json!({"id": id, "status": "not_found"})
            }
            Err(error) => return Err(error),
        };
        rows.push(row);
    }
    if parsed.flag("--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).unwrap_or_default()
        );
    } else {
        for row in rows {
            let url = row["url"]
                .as_str()
                .map(|u| format!("  {u}"))
                .unwrap_or_default();
            println!(
                "{}  {}{url}",
                row["id"].as_str().unwrap_or_default(),
                row["status"].as_str().unwrap_or_default()
            );
        }
    }
    Ok(0)
}

fn run_models(args: &[String]) -> Result<i32> {
    let parsed = parse(args, &[], &["--json", "--live"])?;
    let settings = config::load(&overrides(&parsed));
    let text = std::fs::read_to_string(settings.models_path()).unwrap_or_default();
    let listed = models::parse(&text);
    if parsed.flag("--live") {
        let client = GrokClient::new(&settings)?;
        let mut live = Vec::new();
        for (path, media) in [
            ("/image-generation-models", "image"),
            ("/video-generation-models", "video"),
        ] {
            let data = client.request_json("GET", path, None, &Vec::new())?;
            for model in data
                .get("models")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(id) = model.get("id").and_then(Value::as_str) {
                    let in_ini = listed.iter().any(|m| m.id == id);
                    live.push(json!({"model_id": id, "media": media, "in_models_ini": in_ini}));
                }
            }
        }
        if parsed.flag("--json") {
            println!(
                "{}",
                serde_json::to_string_pretty(&live).unwrap_or_default()
            );
        } else {
            for model in live {
                let note = if model["in_models_ini"] == true {
                    ""
                } else {
                    "  (not in models.ini)"
                };
                println!(
                    "{}  {}{note}",
                    model["media"].as_str().unwrap_or_default(),
                    model["model_id"].as_str().unwrap_or_default()
                );
            }
        }
        return Ok(0);
    }
    if parsed.flag("--json") {
        let list: Vec<Value> = listed.iter().map(Model::to_json).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&list).unwrap_or_default()
        );
    } else {
        for model in &listed {
            println!("{}", model.line());
        }
    }
    Ok(0)
}

fn run_quota(args: &[String]) -> Result<i32> {
    let parsed = parse(
        args,
        &["--duration", "--res", "--count", "--ref-count"],
        &["--json"],
    )?;
    let settings = config::load(&overrides(&parsed));
    let client = GrokClient::new(&settings)?;
    let job = match number::<u32>(&parsed, "--duration")? {
        Some(duration) => Some(quota::JobEstimate {
            duration,
            resolution: parsed.value("--res").unwrap_or("720p").to_ascii_lowercase(),
            count: number::<u32>(&parsed, "--count")?.unwrap_or(1),
            input_images: number::<usize>(&parsed, "--ref-count")?.unwrap_or(0),
        }),
        None => None,
    };
    let summary = quota::run_quota(&client, job)?;
    if parsed.flag("--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&summary).unwrap_or_default()
        );
    } else {
        println!("{}", quota::format_text(&summary));
    }
    Ok(0)
}

fn run_doctor(args: &[String]) -> Result<i32> {
    let parsed = parse(args, &[], &["--offline", "--json"])?;
    let settings = config::load(&overrides(&parsed));
    let report = doctor::run_doctor(&settings, !parsed.flag("--offline"))?;
    if parsed.flag("--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&report.to_json()).unwrap_or_default()
        );
    } else {
        println!("{}", report.to_text());
    }
    Ok(report.exit_code())
}

fn env_var(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

fn run_login(args: &[String]) -> Result<i32> {
    let parsed = parse(args, &[], &["--no-browser", "--manual-paste"])?;
    let settings = config::load(&overrides(&parsed));
    let result = login::do_login(
        &settings,
        &env_var,
        parsed.flag("--no-browser"),
        parsed.flag("--manual-paste"),
    )?;
    let account = &result["account"];
    let who = [&account["email"], &account["name"], &account["user_id"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|v| !v.is_empty())
        .unwrap_or("your Grok account");
    println!(
        "Signed in as {who}. Saved in {}",
        settings.config_path().display()
    );
    Ok(0)
}

fn run_logout(args: &[String]) -> Result<i32> {
    let parsed = parse(args, &[], &[])?;
    let settings = config::load(&overrides(&parsed));
    let result = login::do_logout(&settings)?;
    println!(
        "{}",
        if result["removed"] == true {
            "Signed out."
        } else {
            "Not signed in."
        }
    );
    Ok(0)
}

fn run_whoami(args: &[String]) -> Result<i32> {
    let parsed = parse(args, &[], &["--json"])?;
    let settings = config::load(&overrides(&parsed));
    let status = login::do_status(&settings)?;
    if parsed.flag("--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&status).unwrap_or_default()
        );
        return Ok(0);
    }
    if status["logged_in"] != true {
        return Err(Error::auth("Not logged in.").hint(
            "Run `imagine login` to authenticate with your SuperGrok / X Premium+ subscription.",
        ));
    }
    let account = &status["account"];
    let email = account["email"].as_str().unwrap_or_default();
    let name = account["name"].as_str().unwrap_or_default();
    let who = match (name.is_empty(), email.is_empty()) {
        (false, false) => format!("{name} <{email}>"),
        (true, false) => email.to_string(),
        (false, true) => name.to_string(),
        (true, true) => account["user_id"]
            .as_str()
            .unwrap_or("an unnamed account")
            .to_string(),
    };
    let until = match (
        status["expires_at"].as_str(),
        status["expires_in_seconds"].as_u64(),
    ) {
        (Some(at), Some(0)) => format!("token expired {at} (refreshed on the next request)"),
        (Some(at), _) => format!("token valid until {at}"),
        _ => "token expiry checked on use".to_string(),
    };
    println!("Signed in to Grok as {who}; {until}");
    Ok(0)
}

pub fn wants_json(args: &[String]) -> bool {
    args.iter().any(|a| a == "--json")
}

/// Global options may come before the command (`imagine --verbose gen …`);
/// they are moved after it so each command's parser sees them.
fn command_first(args: &[String]) -> Vec<String> {
    let mut leading = Vec::new();
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        let name = arg.split_once('=').map_or(arg.as_str(), |(name, _)| name);
        if name == "--verbose" {
            leading.push(arg.clone());
            index += 1;
        } else if GLOBAL_VALUES.contains(&name) {
            let takes_next = !arg.contains('=') && index + 1 < args.len();
            let end = index + 1 + usize::from(takes_next);
            leading.extend_from_slice(&args[index..end]);
            index = end;
        } else {
            break;
        }
    }
    let mut ordered: Vec<String> = args[index..].to_vec();
    if ordered.is_empty() {
        return leading;
    }
    ordered.splice(1..1, leading);
    ordered
}

pub fn run(args: &[String]) -> Result<i32> {
    let args = command_first(args);
    let Some((command, rest)) = args.split_first() else {
        println!("{HELP}");
        return Ok(0);
    };
    match command.as_str() {
        "generate" | "gen" => run_image(rest),
        "video" => run_video(rest),
        "video-extend" => run_video_change(rest, true),
        "video-edit" => run_video_change(rest, false),
        "status" => run_status(rest),
        "models" => run_models(rest),
        "quota" => run_quota(rest),
        "doctor" => run_doctor(rest),
        "login" => run_login(rest),
        "logout" => run_logout(rest),
        "whoami" | "account" => run_whoami(rest),
        "version" | "-v" | "--version" => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "help" | "-h" | "--help" => {
            println!("{HELP}");
            Ok(0)
        }
        other => Err(Error::usage(format!("Unknown command: {other:?}."))
            .hint("Run `imagine help` to list all commands.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &[&str]) -> Vec<String> {
        text.iter().map(|s| s.to_string()).collect()
    }

    const MODELS: &str =
        "[grok-imagine-image-2.0]\ndisplay=Quality 2.0\nmedia=image\naspects=1:1,16:9,auto\n\
        aspect_default=1:1\nresolutions=1K,2K\nres_default=2K\n";

    #[test]
    fn json_report_names_the_files_and_the_cost() {
        let dir = std::env::temp_dir().join(format!("imagine-report-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let media = dir.join("fox.jpg");
        let record = Record {
            history_id: None,
            prompt: "a fox",
            model_id: "grok-imagine-image-2.0",
            aspect_ratio: Some("1:1"),
            resolution: Some("2K"),
            size: Some((2048, 2048)),
            kind: "generate",
            duration_sec: 14.0,
            created_at: SystemTime::UNIX_EPOCH,
            result_url: None,
            extra: Vec::new(),
        };
        let item = save_sidecar(&media, &record).unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("fox.json")).unwrap()).unwrap();
        assert_eq!(written["model_id"], "grok-imagine-image-2.0");
        let report = Report {
            model_line: String::new(),
            cost: Some(0.05),
            lines: Vec::new(),
            items: vec![item],
        }
        .json();
        let fox = dir.join("fox.json");
        assert_eq!(
            report,
            json!({"items": [{"path": media, "sidecar": fox}], "cost": 0.05})
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn words_flags_and_values_parse() {
        let parsed = parse(
            &args(&[
                "a",
                "fox",
                "--aspect",
                "16:9",
                "--res=2k",
                "--src",
                "a.png",
                "--src=b.png",
                "--verbose",
            ]),
            &["--aspect", "--res", "--src"],
            &[],
        )
        .unwrap();
        assert_eq!(parsed.words, ["a", "fox"]);
        assert_eq!(parsed.value("--res"), Some("2k"));
        assert_eq!(parsed.all("--src"), ["a.png", "b.png"]);
        assert!(parsed.flag("--verbose"));
        assert_eq!(
            parse(&args(&["--arch", "mango"]), &[], &[])
                .unwrap_err()
                .message,
            "Unknown option --arch."
        );
        assert!(parse(&args(&["--model"]), &["--model"], &[])
            .unwrap_err()
            .message
            .contains("needs a value"));
        assert_eq!(
            parse(&args(&["--timeout", "9"]), &[], &[])
                .unwrap()
                .value("--timeout"),
            Some("9")
        );
    }

    #[test]
    fn global_options_before_the_command_move_after_it() {
        assert_eq!(
            command_first(&args(&[
                "--verbose",
                "--timeout",
                "9",
                "--proxy=p",
                "gen",
                "fox"
            ])),
            args(&["gen", "--verbose", "--timeout", "9", "--proxy=p", "fox"])
        );
        assert_eq!(
            command_first(&args(&["gen", "--verbose"])),
            args(&["gen", "--verbose"])
        );
        assert_eq!(command_first(&args(&["--verbose"])), args(&["--verbose"]));
    }

    #[test]
    fn settings_resolve_flag_then_preset_then_ini_default() {
        let models = models::parse(MODELS);
        let parsed = parse(&args(&["a", "fox", "--aspect", "16:9"]), &["--aspect"], &[]).unwrap();
        let preset = Preset {
            resolution: Some("1k".into()),
            prompt: Some("flat".into()),
            ..Preset::default()
        };
        let resolved = resolve(
            &models,
            &parsed,
            &preset,
            "grok-imagine-image-2.0",
            "image",
            false,
        )
        .unwrap();
        assert_eq!(resolved.prompt, "a fox, flat");
        assert_eq!(resolved.aspect.as_deref(), Some("16:9"));
        assert_eq!(resolved.resolution.as_deref(), Some("1K"));
        let plain = resolve(
            &models,
            &parse(&[], &[], &[]).unwrap(),
            &Preset::default(),
            "Quality 2.0",
            "image",
            false,
        )
        .unwrap();
        assert_eq!(
            (plain.aspect.as_deref(), plain.resolution.as_deref()),
            (Some("1:1"), Some("2K"))
        );
        let from_images = resolve(
            &models,
            &parse(&[], &[], &[]).unwrap(),
            &Preset::default(),
            "grok-imagine-image-2.0",
            "image",
            true,
        )
        .unwrap();
        assert_eq!((from_images.aspect, from_images.resolution), (None, None));
        let bad = parse(&args(&["--aspect", "7:3"]), &["--aspect"], &[]).unwrap();
        let error = resolve(
            &models,
            &bad,
            &Preset::default(),
            "grok-imagine-image-2.0",
            "image",
            false,
        )
        .err()
        .unwrap();
        assert_eq!(error.hint.as_deref(), Some("Choose from: 1:1, 16:9, auto"));
        assert!(resolve(
            &models,
            &parse(&[], &[], &[]).unwrap(),
            &Preset::default(),
            "nope",
            "image",
            false
        )
        .is_err());
    }

    #[test]
    fn unknown_commands_are_usage_errors() {
        let error = run(&args(&["fly"])).unwrap_err();
        assert_eq!(error.exit_code, crate::errors::ExitCode::Usage);
        assert!(wants_json(&args(&["status", "x", "--json"])));
    }
}
