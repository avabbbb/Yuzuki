---
name: yuzuki
description: Dub, transcribe or translate audio/video (ASMR, voice works, YouTube/Bilibili/Douyin/TikTok links, DLsite purchases) with the user's local YUZUKI Desktop. Use when the user asks to dub, subtitle, transcribe, translate, voice-over or mix a media file or link, or to import, search, download or manage media in YUZUKI.
---

# YUZUKI

YUZUKI Desktop owns all state (library, transcripts, providers, jobs). You drive it through the `yuzuki` CLI: one shell command per action, JSON out. Never write its database or asset folders yourself.

## Rules

- Always pass `--json`. Branch on the exit code and `error.code`, never on message text.
- Exit codes: 0 ok, 2 usage, 3 Desktop not running, 4 unauthorized, 5 revision_conflict, 6 not_found, 7 invalid_input, 8 cancelled, 9 timeout, 1 anything else (including `job_failed`).
- Exit 3: ask the user before starting the Desktop, then rerun with `--launch` (or run `yuzuki app ensure --json`).
- Never read or print `control.json` or any API key. Providers and keys are set up by the user in the Desktop (Settings, Providers). If you cannot tell which provider does ASR or translation, ask the user; if none is configured, tell them what to add.
- Only process media the user owns or is allowed to use. Do not create voice models of real people.

## Quick start

~~~bash
yuzuki init --json                 # Desktop running? which operations? runtime health
yuzuki call provider.list --json   # configured providers: id, name, kind, availability
yuzuki call provider.models --input '{"provider_id":"<id>"}' --json   # model ids + capabilities
yuzuki call voice.list --json      # voice profiles for TTS (made in the Desktop's Voices panel)
~~~

Pick the ASR provider whose `kind` is a speech runtime (faster-whisper, funasr-sensevoice, apple-speech) with `availability` `ready`, and a translation model whose capabilities include `text.translate`. If there is no voice profile, the dub cannot be voiced: offer subtitles only (`--steps asr,translate`) and ask the user to add a voice in the Desktop.

## The whole dub in one command

~~~bash
yuzuki run <file-or-link> --to zh --language ja \
  --asr-provider <asr-id> \
  --translate-provider <llm-id> --translate-model <model-id> \
  [--voice-profile-id <id>] [--output out.wav] [--dest-dir <folder for links>] --json
~~~

- Input: a local audio/video file, or a YouTube, Bilibili, Douyin or TikTok link (downloaded with yt-dlp, audio only, then imported).
- Steps: `asr,translate,tts,mix` by default; choose with `--steps` (for example `--steps asr` for a transcript only, `--steps asr,translate` for subtitles only).
- `--to`: `zh` / `zh-Hans` (Simplified), `zh-TW` / `zh-Hant` (Traditional) or `en`; checked before any work starts.
- Voice: `--voice-profile-id`, else the only profile for the target language, else the only profile. With several candidates the run stops before any work and lists them: ask the user which.
- `warnings` in the result lists lines the model left untranslated (the run retries them once); those lines keep the original audio. Tell the user, and offer a stronger model or editing the lines.
- ASR is skipped when the media already has segments (same-name .srt/.vtt/.lrc next to the file, or an earlier run); `--force-asr` redoes it.
- Waits for every job and prints progress on stderr; the JSON result has `media_id`, `output` and each step's job. Long files take minutes; the default timeout is 4 h and the jobs keep running if you stop waiting (`yuzuki job wait --id <id> --json`).
- Then offer subtitles: `yuzuki segment list --media-id <id> --json` returns every line with `source_text` and `translated_text`.

## Single steps

See references/commands.md for every command. The common ones:

| Need | Command |
|---|---|
| Import files | `yuzuki media import <file>... --json` |
| Import a folder | `yuzuki media import-folder <dir> --json` |
| Add a web link | `yuzuki web-video add <url> --dest-dir <dir> --json` (queues a job) |
| Library | `yuzuki media list --json` |
| Transcribe | `yuzuki asr run --media-id <id> --provider-id <id> [--language ja] --json` |
| Translate | `yuzuki translate run --media-id <id> --provider-id <id> --model-id <id> --target-language zh --json` |
| Read / edit lines | `yuzuki segment list --media-id <id> --json`, `yuzuki segment update --id <id> --expected-revision <n> --translated-text "..." --json` |
| Redo one line's voice | `yuzuki segment regenerate --segment-id <id> --expected-revision <n> --json` |
| Mix | `yuzuki mix export --media-id <id> --output out.wav --json` |
| Jobs | `yuzuki job list --media-id <id> --json`, `yuzuki job wait --id <id> --json`, `yuzuki job cancel --id <id> --json` |
| DLsite | `yuzuki source search --source-id dlsite --query "<keyword or RJ code>" --json`, `yuzuki dlsite library --json`, `yuzuki download enqueue ... --json` |
| Anything else | `yuzuki ops list --json` (schemas), `yuzuki call <operation> --input '<json>' --json` |

Commands that queue work return a job; follow it with `yuzuki job wait --id <job-id> --json`.

## Editing lines

Pass the `revision` you read as `--expected-revision`. On exit 5 (`revision_conflict`) re-read the segment, reconcile with the user's intent, and retry once with the fresh revision. Human-edited translations survive `translate run` unless `--overwrite-human-edits` is given; ask before using it.

## Signed-in sites

Downloads from a link through the CLI carry no login. For members-only or age-gated pages, and for DLsite purchases, the user signs in once in the Desktop (Sources sidebar, which opens the site in YUZUKI) and uses its "Add to YUZUKI" button there.

## Runtimes

Local ASR/TTS models are installed by the Desktop: `yuzuki doctor --json` shows what is present; `yuzuki runtime plan --provider-id <id> --model-id <id> --json` lists the downloads. Show the plan and its size to the user before `yuzuki runtime install ... --json`.

## Setting up (for the user)

`yuzuki agent install` installs this Skill for Claude Code, Codex, Cursor, Gemini CLI and Copilot; `yuzuki agent status --json` shows what is installed. Worker-level debugging notes: references/developer-workers.md.
