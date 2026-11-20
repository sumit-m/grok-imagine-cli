# imagine.exe (grok-imagine-cli)

Grok Imagine images and video from the terminal, on your Grok subscription (SuperGrok or
X Premium+), with no API key. Your prompt goes to the model exactly as you typed it. The commands,
flags, files and output follow `mage.exe`, so grok-imagine-agent drives it the way mage-agent
drives mage.

## Setup

1. Keep `imagine.exe`, `models.ini` and `presets.ini` in one folder; the tool is portable.
2. Sign in once: `imagine login` opens your browser to xAI's sign-in. The sign-in is saved in
   `config.ini` next to the exe. Keep that file private, and don't replace it when reinstalling.

Build: `cargo build --release`, then copy `target\release\imagine.exe` next to the ini files.

## Commands

| Command | Aliases | Purpose |
|---|---|---|
| `imagine generate <prompt> [opts]` | `gen` | Generate images; waits, optionally saves |
| `imagine edit --src <path\|url> [--src …] <instructions>` | | Edit up to 5 source images; name them `<IMAGE_0>`… in the prompt |
| `imagine video <prompt> [--src <frame>] [--ref <image> …] [--voice <id> …]` | | Text-, image- or reference-to-video |
| `imagine video-extend --src <video> [<prompt>]` | | Add 2–10s to a video at least 2s long; returns the whole, longer video |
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
imagine edit --src a.jpg --src b.png "the fox from <IMAGE_0> in the style of <IMAGE_1>" --output .\out
imagine video "waves rolling onto a beach at sunset" --duration 6 --res 1080p --output .\out
imagine status 0f3c…
```

## Options

| Flag | Commands | Default | Values |
|---|---|---|---|
| `--prompt "<text>"` | generate, edit, video | the loose words | any text |
| `--model <m>` | all media | `grok-imagine-image-2.0` / `grok-imagine-video-1.5`; extend and edit use the first video model whose `inputs` include `video` (`grok-imagine-video`, as 1.5 rejects them) | an id or display name from `models.ini` |
| `--aspect <a>` | generate, edit, video | the model's `aspect_default`; an edit follows its source, and so does a video with `--src` (which refuses `--aspect`, since the API ignores it) | the model's `aspects` |
| `--res <r>` | generate, edit, video | the model's `res_default`; an edit follows its source | the model's `resolutions` |
| `--count <n>` | generate, edit | 1 | 1–10 |
| `--quality <q>` | generate, edit | the API's (`auto`) | `low`, `medium`, `auto` |
| `--duration <s>` | video, video-extend | 8 (extend: 6) | 1–15 (extend: 2–10) |
| `--src <path\|url>` | edit, video, video-extend, video-edit | | edit: up to 5; video: the first frame |
| `--ref <image>` / `--voice <id>` | video | | up to 14 references (720p cap) / 3 preset voices `ara`, `eve`, `leo`, `rex`, `sal` (`<AUDIO_0>`…; models with `audio` in `inputs`) |
| `--output <path>` | all media | none: nothing saved, the URL is printed | a folder → each file plus a `.json` sidecar; a file path keeps its name (`_<n>` when several) |
| `--preset <name>` | generate, edit, video | none | a section of `presets.ini` |
| `--verbose`, `--timeout <s>`, `--proxy <url>`, `--base-url <url>` | any, before or after the command | | log requests; HTTP timeout (300); proxy; API base (must be on x.ai) |

Output, as mage prints it:

```
model: grok-imagine-image-2.0, 1:1, 2K (2048x2048), 14s
url: https://…
saved: C:\out\20261121_101500_a_red_fox_in_snow.jpg
```

Videos add `history_id: <request id>` (use it with `imagine status`), and the size once saved
(`model: grok-imagine-video-1.5, 3:2, 480p (672x448), 5s video, 20s`). Errors print
`Error: <message>` and `  → <hint>` on stderr. Exit codes: 1 general, 2 usage, 3 sign-in or plan,
4 rate limit or quota, 5 timeout, 6 network, 10 blocked by moderation.

## Files (next to the exe)

- **`models.ini`**: mage's format (`architecture`, `display`, `media`, `aspects`,
  `aspect_default`, `resolutions`, `res_default`, `speed`), plus `inputs` on video models (the
  API's `input_modalities`: `text`, `image`, `video`, `audio`). The menus, and the values each
  model accepts.
- **`presets.ini`**: `model_id`, `resolution`, `aspect_ratio`, `prompt`, plus `quality` and
  `duration`. Precedence: flag ▸ preset ▸ default. The preset's prompt is appended to yours.
- **`config.ini`**:
  - `[login]` holds the sign-in, written by `imagine login` and refreshed automatically under a
    lock (`config.ini.lock`).
  - `[settings]` takes `base-url`, `timeout`, `proxy`, `image-model`, `video-model`. Environment
    variables `IMAGINE_BASE_URL`, `IMAGINE_TIMEOUT`, `IMAGINE_VERBOSE` and `HTTPS_PROXY` win over
    the file, and flags win over both.

## `.json` sidecar

mage's keys: `name`, `history_id` (video), `prompt`, `architecture` (`grok`), `model_id`,
`aspect_ratio`, `resolution`, `width`, `height`, `type` (`generate`, `edit`, `video`,
`video-extend`, `video-edit`), `duration_sec`, `status`, `created_at`, `result_url`, `expires_at`.
A video's `width` and `height` are read from the saved MP4, and its `aspect_ratio` is the nearest
listed one when the shape came from a source.
Grok's result URLs are temporary with no stated lifetime, so `expires_at` is the generation time:
the saved file is the result, and Buzz shows no open-in-browser link. Plus the
request's `quality`, `sources`, `references`, `voices` and `duration` when used.

## Acknowledgements

imagine's sign-in, token handling, HTTP transport, error mapping, image, video, quota and doctor
modules are Rust translations of [grokcli](https://github.com/ele-yufo/grokcli) by Fo Yu (MIT).
Its research into xAI's subscription sign-in made this possible: the `plan=generic` authorize
parameter, echoing the PKCE challenge at the token step, and the billing proxy. See
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). The command-line interface follows mage.exe.
