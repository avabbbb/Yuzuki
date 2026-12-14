# YUZUKI CLI Reference

The yuzuki binary (crates/yuzuki-cli) is a client of the running Desktop's local control endpoint. Each implemented command is one Operation Registry call; the Desktop does all validation. Installers ship yuzuki next to the Desktop executable. Commands marked planned do not exist yet: do not invoke them.

Global flags: --json (one envelope on stdout: {"ok":true,"data":...} or {"ok":false,"error":{"code":...,"message":...}}), --control-file <path> (else YUZUKI_CONTROL_FILE, else the Desktop's app data directory), --launch (start the Desktop when it is not running; never implied).

Exit codes: 0 success, 1 other (including job_failed), 2 usage, 3 desktop_not_running / launch_failed, 4 unauthorized, 5 revision_conflict, 6 not_found, 7 invalid_input, 8 cancelled / superseded, 9 timeout.

## One-shot and agent setup

| Command | Status | Operation |
|---|---|---|
| yuzuki run <file-or-link> [--to <lang>] [--language <lang>] [--asr-provider <id>] [--asr-model <id>] [--translate-provider <id> --translate-model <id>] [--voice-profile-id <id>] [--steps asr,translate,tts,mix] [--output <file.wav>] [--dest-dir <dir>] [--force-asr] [--timeout <s>] [--quiet] --json | implemented | media.import or web_video.enqueue, then asr.run, translate.run, tts.synthesize per translated segment, mix.export; waits on each job via job.list (progress on stderr). ASR is skipped when the media already has segments unless --force-asr. --to accepts en, zh-Hans/zh/zh-CN, zh-Hant/zh-TW/zh-HK and the voice profile is resolved before any work; lines left untranslated are retried once and reported in warnings; step outputs omit per-segment rows |
| yuzuki job wait --id <job-id> [--timeout <s>] --json | implemented | job.list until the job is terminal; failed exits 1 (job_failed), cancelled 8, timeout 9 |
| yuzuki agent install [--host agents\|claude-code\|all] [--project <dir>] [--dry-run] --json | implemented | none (local files): writes this Skill to ~/.agents/skills/yuzuki and, when Claude Code is installed, ~/.claude/skills/yuzuki |
| yuzuki agent status --json / yuzuki agent uninstall --json | implemented | none (local files) |

## App

| Command | Status | Operation |
|---|---|---|
| yuzuki app status --json | implemented | GET /v1/health (never launches) |
| yuzuki doctor --json | implemented | runtime.doctor (Runtime Packs only) |
| yuzuki ops list --json | implemented | GET /v1/ops (metadata and input schemas) |
| yuzuki call <operation> --input '<json>' --json | implemented | any registered operation |
| yuzuki app ensure --json | implemented | GET /v1/health; starts the Desktop only when nothing answers (data.launched) |
| yuzuki init --json | implemented | GET /v1/health, GET /v1/ops, runtime.doctor; reports cli, mcp (path, mcpServers config), desktop; never launches without --launch |

## Providers and models

| Command | Status | Operation |
|---|---|---|
| yuzuki call provider.list --json | implemented | provider.list (secret references only, no raw keys) |
| yuzuki call provider.models --input '{"provider_id":"<id>"}' --json | implemented | provider.models (built-in list for local runtimes, last discovered list otherwise; no network) |
| yuzuki call voice.list --json | implemented | voice.list (voice profiles; created in the Desktop) |
| yuzuki provider list --json | planned | provider.list |
| yuzuki provider show <provider-id> --json | planned | none |
| yuzuki provider test <provider-id> --json | planned | none |
| yuzuki provider models <provider-id> --refresh --json | planned | none |

## Profiles and runtimes

| Command | Status | Operation |
|---|---|---|
| yuzuki runtime plan --provider-id <id> [--model-id <id>] --json | implemented | runtime.plan |
| yuzuki runtime install --provider-id <id> [--model-id <id>] --json | implemented | runtime.install (queues a job) |
| yuzuki profile list --json | planned | none |
| yuzuki profile resolve "<name>" --json | planned | none |
| yuzuki runtime status --json | planned | use yuzuki doctor --json |
| yuzuki runtime plan --profile "<name>" --json | planned | none (keyed by provider/model today) |

## Sources

| Command | Status | Operation |
|---|---|---|
| yuzuki source list --json | implemented | source.list |
| yuzuki source search --source-id dlsite --query "<keyword or RJ>" [--limit n] --json | implemented | source.search |
| yuzuki source get-work --source-id dlsite --remote-id <RJ> [--refresh] --json | implemented | source.get_work |
| yuzuki dlsite status / library / logout --json | implemented | dlsite.session_status / dlsite.library / dlsite.logout (sign-in itself is in the Desktop) |
| yuzuki download enqueue --source-id dlsite --remote-id <RJ> [--asset-id ..] --dest-dir <dir> [--no-import] --json | implemented | download.enqueue |
| yuzuki download list [--status ..] / cancel --id / retry --id --json | implemented | download.list / download.cancel / download.retry |
| yuzuki web-video add <url> --dest-dir <dir> [--video] --json | implemented | web_video.enqueue (YouTube, Bilibili, Douyin, TikTok; yt-dlp, no site login; the file is imported when the job succeeds) |

## Library

| Command | Status | Operation |
|---|---|---|
| yuzuki media list --json | implemented | media.list |
| yuzuki media import <file>... --json | implemented | media.import (absolute or relative files; same-name srt/vtt/lrc sidecars seed segments) |
| yuzuki media import-folder <path> --json | implemented | media.import_folder (recursive; same-name srt/vtt/lrc sidecars seed segments; returns the media items) |
| yuzuki library list --json | planned | none |
| yuzuki work show <work-id> --json | planned | none |
| yuzuki track show <track-id> --json | planned | none |

## Segments

| Command | Status | Operation |
|---|---|---|
| yuzuki segment list --media-id <id> --json | implemented | segment.list |
| yuzuki segment update --id <id> --expected-revision <n> [--source-text ..] [--translated-text ..] [--start-ms n] [--end-ms n] --json | implemented | segment.update (omitted fields keep their value) |
| yuzuki segment regenerate --segment-id <id> --expected-revision <n> [--voice-profile-id ..] [--spatial-mode ..] --json | implemented | segment.regenerate (waits for the job) |
| yuzuki segment show <segment-id> --json | planned | none |

## Processing

| Command | Status | Operation |
|---|---|---|
| yuzuki asr run --media-id <id> --provider-id <id> [--model-id ..] [--language ..] [--prompt ..] --json | implemented | asr.run (queues an asr job and returns it; follow with job list --media-id <id> --kind asr; success replaces that media's segments) |
| yuzuki translate run --media-id <id> --provider-id <id> --model-id <id> --target-language <lang> [--source-language ..] [--segment-id n ...] [--overwrite-human-edits] --json | implemented | translate.run (queues a translate job; follow with job list --media-id <id> --kind translate; human-edited translations are kept unless --overwrite-human-edits) |
| yuzuki tts synthesize --segment-id <id> --expected-revision <n> [--voice-profile-id ..] [--take n] --json | implemented | tts.synthesize (queues a tts job; default voice profile when omitted) |
| yuzuki spatial analyze --media-id <id> --json | implemented | spatial.analyze (queues the media's spatial analysis) |
| yuzuki spatial render --segment-id <id> [--mode source_trajectory\|concurrent] --json | implemented | spatial.render (queues one Segment's render) |
| yuzuki mix export --media-id <id> --output <file.wav> [--options '<MixOptions json>'] --json | implemented | mix.export (queues the mix job; output's parent directory must exist; relative paths resolve against the current directory) |
| yuzuki process track <track-id> --profile "<name>" --json | planned | none |
| yuzuki process dirty <track-id> --json | planned | none |

## Jobs

| Command | Status | Operation |
|---|---|---|
| yuzuki job list [--media-id n] [--segment-id n] [--kind ..] [--status ..] [--limit n] --json | implemented | job.list |
| yuzuki job cancel --id <job-id> --json | implemented | job.cancel |
| yuzuki job wait --id <job-id> [--timeout <s>] --json | implemented | job.list polling |
| yuzuki job show <job-id> --json | planned | none (job list returns all) |
| yuzuki job retry <job-id> | planned | none |
