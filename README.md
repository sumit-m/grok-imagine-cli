# imagine.exe (grok-imagine-cli)

Grok Imagine images and video from the terminal, on your Grok subscription (SuperGrok or
X Premium+), with no API key. Your prompt goes to the model exactly as you typed it, and the
output is plain lines and `.json` sidecars that scripts can read.

## Setup

1. Keep `imagine.exe`, `models.ini` and `presets.ini` in one folder; the tool is portable.
2. Sign in once: `imagine login` opens your browser to xAI's sign-in. The sign-in is saved in
   `config.ini` next to the exe. Keep that file private, and don't replace it when reinstalling.

Build: `cargo build --release`, then copy `target\release\imagine.exe` next to the ini files.

## Commands

| Command | Aliases | Purpose |
|---|---|---|
| `imagine generate <prompt> [--image <path\|url> …] [opts]` | `gen` | Generate images; waits, optionally saves. With `--image`, from those images (up to the model's `max_refs`); the first is the primary, and the prompt names them `<IMAGE_0>`, `<IMAGE_1>`… |
| `imagine video <prompt> [--image <frame>] [--ref <image> …] [--voice <id> …]` | | Text-, image- or reference-to-video |
| `imagine video-extend --src <video> [<prompt>]` | | Add 2–10s to a video at least 2s long; returns the whole, longer video. Without a prompt it asks for "Continue the video." (the API requires one) |
| `imagine video-edit --src <video> <instructions>` | | Edit a video (keeps its length and size, 720p cap) |
| `imagine status <id> [id …] [--json]` | | Look up video jobs: `<id>  <status>`, with the URL once done |
| `imagine models [--json] [--live]` | | The models in `models.ini`; `--live` lists the API's models |
| `imagine quota [--json] [--duration <s> --res <r> --count <n> --ref-count <n>]` | | This period's usage and what's left; with `--duration`, a job estimate |
| `imagine doctor [--offline] [--json]` | | Check sign-in, network and access end to end |
| `imagine login [--no-browser] [--manual-paste]` | | Sign in in the browser (or paste the callback on a remote machine) |
| `imagine logout` | | Forget the sign-in |
| `imagine whoami [--json]` | `account` | The signed-in account and token expiry |
| `imagine version` | `-v`, `--version` | Print the version |

```powershell
imagine generate "a red fox in snow" --output .\out
imagine gen --model speed --aspect 9:16 --count 4 "a lighthouse in a storm" --output .\out
imagine generate --image a.jpg --image b.png "the fox from <IMAGE_0> in the style of <IMAGE_1>" --output .\out
imagine video "waves rolling onto a beach at sunset" --duration 6 --res 1080p --output .\out
imagine status 0f3c…
```

## Options

| Flag | Commands | Default | Values |
|---|---|---|---|
| `--prompt "<text>"` | generate, video | the loose words | any text |
| `--model <m>` | all media | `grok-imagine-image-2.0` / `grok-imagine-video-1.5`; extend and edit use the first video model whose `inputs` include `video` (`grok-imagine-video`, as 1.5 rejects them) | an id or display name from `models.ini` |
| `--aspect <a>` | generate, video | the model's `aspect_default`; with `--image`, the primary image's shape (a video refuses `--aspect` then, since the API ignores it) | the model's `aspects` |
| `--res <r>` | generate, video | the model's `res_default`; with `--image` on generate, the primary image's | the model's `resolutions` |
| `--count <n>` | generate | 1 | 1–10 |
| `--quality <q>` | generate | the API's (`auto`: low from text, medium from images) | `low`, `medium`, `auto` |
| `--duration <s>` | video, video-extend | 8 (extend: 6) | 1–15 (extend: 2–10) |
| `--image <path\|url>` | generate, video | | generate: repeat, up to the model's `max_refs`; video: the first frame |
| `--src <path\|url>` | video-extend, video-edit | | the video to change |
| `--ref <image>` / `--voice <id>` | video | | up to 14 references (720p cap) / up to 3 of the 26 preset voices, case-insensitive: `altair`, `ara`, `atlas`, `carina`, `castor`, `celeste`, `cosmo`, `eve`, `helios`, `helix`, `iris`, `kepler`, `leo`, `lumen`, `luna`, `lux`, `naksh`, `orion`, `perseus`, `rex`, `rigel`, `sal`, `sirius`, `ursa`, `zagan`, `zenith` (`<AUDIO_0>`…; models with `audio` in `inputs`) |
| `--output <path>` | all media | none: nothing saved, the URL is printed | a folder → each file plus a `.json` sidecar, named by a random UUID (an image) or its request id (a video); a file path keeps its name (`_<n>` when several) |
| `--preset <name>` | all media | none | a section of `presets.ini` |
| `--verbose`, `--timeout <s>`, `--proxy <url>`, `--base-url <url>` | any, before or after the command | | log requests; HTTP timeout (300); proxy; API base (must be on x.ai) |

Output:

```
model: grok-imagine-image-2.0, 1:1, 2K (2048x2048), 14s
cost: $0.05 (estimate)
url: https://…
saved: C:\out\0f3c9a1e-5b7d-4c2a-9e8f-1a2b3c4d5e6f.jpg
```

With `--json`, `generate`, `video`, `video-extend` and `video-edit` print one JSON object
instead: `{"items": [...], "cost": <usd or null>}`. A saved file's item is `{"path", "sidecar"}`
(the file and its `.json` sidecar, which holds everything else); without `--output`,
`{"result_url"}` (and a video's `history_id`). Errors are `{"error": {"code", "message", "hint", …}}` on stderr, with
the exit codes below.

Videos add `history_id: <request id>` (use it with `imagine status`), and the size once saved
(`model: grok-imagine-video-1.5, 3:2, 480p (672x448), 5s video, 20s`). Errors print
`Error: <message>` and `  → <hint>` on stderr. Exit codes: 1 general, 2 usage, 3 sign-in or plan,
4 rate limit or quota, 5 timeout, 6 network, 10 blocked by moderation.

## Files (next to the exe)

- **`models.ini`**: one section per model id (`architecture`, `display`, `media`, `aspects`,
  `aspect_default`, `resolutions`, `res_default`, `speed`), plus `max_refs` on image models (the
  most `--image` sources a request takes) and `inputs` on video models (the API's
  `input_modalities`: `text`, `image`, `video`, `audio`). The menus, and the values each model
  accepts.
- **`presets.ini`**: `media`, `model_id`, `resolution`, `aspect_ratio`, `prompt`, plus `quality`
  and `duration`. Precedence: flag ▸ preset ▸ default. The preset's prompt is appended to yours.
  `media=image` limits a preset to `generate`, `media=video` to the video commands.
  `video-extend` and `video-edit` use its prompt, its `duration` (extend), and its model when
  that model takes a video.
- **`config.ini`**:
  - `[login]` holds the sign-in, written by `imagine login` and refreshed automatically under a
    lock (`config.ini.lock`).
  - `[settings]` takes `base-url`, `timeout`, `proxy`, `image-model`, `video-model`. Environment
    variables `IMAGINE_BASE_URL`, `IMAGINE_TIMEOUT`, `IMAGINE_VERBOSE` and `HTTPS_PROXY` win over
    the file, and flags win over both.

## `.json` sidecar

Keys: `name`, `history_id` (video), `prompt`, `architecture` (`grok`), `model_id`,
`aspect_ratio`, `resolution`, `width`, `height`, `type` (`generate`, `video`, `video-extend`,
`video-edit`), `duration_sec`, `status`, `created_at`, `result_url`, `expires_at`.
A video's `width` and `height` are read from the saved MP4, and its `aspect_ratio` is the nearest
listed one when the shape came from a source.
Grok's result URLs are temporary with no stated lifetime, so `expires_at` is the generation time:
the saved file is the result, and readers of the sidecar should not offer the link. Plus the
request's `quality`, `sources`, `references`, `voices` and `duration` when used. A video's
`duration` is its length in whole seconds (for an extended or edited one, read from the saved
MP4), and an extension's added seconds are `extend_by`.

## Acknowledgements

imagine's sign-in, token handling, HTTP transport, error mapping, image, video, quota and doctor
modules are Rust translations of [grokcli](https://github.com/ele-yufo/grokcli) by Fo Yu (MIT).
Its research into xAI's subscription sign-in made this possible: the `plan=generic` authorize
parameter, echoing the PKCE challenge at the token step, and the billing proxy. See
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
