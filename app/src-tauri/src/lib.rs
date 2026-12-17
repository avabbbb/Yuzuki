mod alignment;
mod asr;
mod control;
mod data_root; // project-local data root: DB, runtime packs, models, caches
mod db;
mod dictionary; // P7: user-imported offline dictionaries (JMdict JSON, ECDICT CSV)
#[allow(dead_code)] // M3a: GPU discovery + ASR tier policy; M3c wires it into provider defaults
mod gpu;
mod jobs; // PR #10: jobs table + runner
mod media_decode; // non-WAV source decode (symphonia) + decode cache
mod mix;
mod operations; // docs/07: Operation Registry shared by UI, CLI and MCP
mod placement;
mod providers;
mod redact;
mod refine;
mod regenerate; // PR plan #11: single-sentence regenerate loop
mod runtime; // docs/06: runtime/model packs, install jobs, doctor
mod sources; // PR #14: Source Registry, Download Manager, Local + DLsite adapters
mod spatial; // audio.spatialize host: keys, cache, `spatial` jobs
mod subtitle;
mod takes; // PR plan #11: per-Segment TTS takes
#[cfg(feature = "test-support")]
pub mod test_support;
mod translate;
mod tts;
mod voice;
mod worker; // PR #10: worker protocol v1 host // fixture Desktop for crates/yuzuki-cli tests

use alignment::{AlignmentResult, AlignmentTarget};
use asr::{AsrResult, AsrRunInput};
use db::{MediaDb, MediaItem, ProposalDecision, RefineProposal, Segment};
use jobs::{JobError, JobHandle, JobRunner, JobsState, NewJob};
use mix::MixOptions;
use placement::{DubPlan, PlacementParams};
use providers::{
    builtin_local_providers, builtin_provider, builtin_provider_models, delete_secret,
    discover_models, normalize_capabilities, presets, provider_target, read_secret, secret_ref,
    store_secret, CapabilityTarget, ModelDescriptor, ProviderConfig, ProviderInput, ProviderPreset,
    ProviderTestResult, CAPABILITY_VOCABULARY,
};
use refine::{GlossaryTerm, RefineSegmentInput, MAX_BATCH_SEGMENTS};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};
use subtitle::{SubtitleCue, SubtitleFormat};
use tauri::{AppHandle, Manager, State};

struct AppState {
    db: Mutex<MediaDb>,
}

/// P7: offline dictionary index, kept in its own dictionary.db.
struct DictState(dictionary::DictStore);

#[tauri::command]
async fn dict_import(
    kind: dictionary::DictKind,
    path: String,
    app: AppHandle,
) -> Result<dictionary::DictSource, String> {
    let validated = validate_ipc_path(&path, &["json", "csv"], "dictionary")?;
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<DictState>().0.import_file(kind, &validated)
    })
    .await
    .map_err(|err| format!("dictionary import failed: {err}"))?
}

#[tauri::command]
fn dict_lookup(
    query: String,
    state: State<DictState>,
) -> Result<Option<dictionary::DictLookup>, String> {
    state.0.lookup(&query, 8)
}

#[tauri::command]
fn dict_sources(state: State<DictState>) -> Result<Vec<dictionary::DictSource>, String> {
    state.0.sources()
}

#[tauri::command]
fn dict_remove(kind: dictionary::DictKind, state: State<DictState>) -> Result<(), String> {
    state.0.remove_source(kind)
}

fn op_ctx<'a>(state: &'a AppState, jobs: &'a JobsState) -> operations::OperationContext<'a> {
    operations::OperationContext {
        db: &state.db,
        jobs: &jobs.0,
    }
}

/// Runs an operation on a blocking worker thread. A plain (non-async)
/// Tauri command runs on the main thread, so one that waits on the network
/// (DLsite) or walks and probes a folder froze the whole window until it
/// returned: clicks, playback UI and repaint included.
async fn op_off_main<O>(app: AppHandle, input: O::Input) -> Result<O::Output, String>
where
    O: operations::Operation + 'static,
    O::Input: Send + 'static,
    O::Output: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let jobs = app.state::<JobsState>();
        operations::invoke::<O>(&op_ctx(&state, &jobs), input).map_err(|e| e.message)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Extensions accepted by the media picker in App.tsx.
/// Whether path has a media extension YUZUKI imports.
pub(crate) fn is_media_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| MEDIA_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

const MEDIA_EXTENSIONS: &[&str] = &[
    "mp3", "m4a", "wav", "flac", "ogg", "opus", "aac", "m4b", "mp4", "m4v", "webm", "mkv", "mov",
    "avi",
];
const SUBTITLE_EXTENSIONS: &[&str] = &["srt", "vtt", "lrc"];

/// Validates a webview-supplied path: absolute, no .., allowlisted extension.
fn validate_ipc_path(path: &str, allowed: &[&str], kind: &str) -> Result<PathBuf, String> {
    let candidate = Path::new(path);
    if !candidate.is_absolute() {
        return Err(format!("{kind} path must be absolute: {path}"));
    }
    if candidate
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(format!("{kind} path must not contain '..': {path}"));
    }
    let extension = candidate
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !allowed.contains(&extension.as_str()) {
        return Err(format!(
            "unsupported {kind} file extension '.{extension}' (allowed: {})",
            allowed.join(", ")
        ));
    }
    Ok(candidate.to_path_buf())
}

#[tauri::command]
fn list_media(state: State<AppState>, jobs: State<JobsState>) -> Result<Vec<MediaItem>, String> {
    operations::invoke::<operations::MediaList>(&op_ctx(&state, &jobs), operations::NoInput {})
        .map_err(|e| e.message)
}

/// Implemented sources only (PR #14); the Sources sidebar renders this list.
#[tauri::command]
fn list_sources() -> Vec<sources::SourceInfo> {
    sources::list()
}

// Library browser (PR #14): same Operation Registry path as CLI and MCP.
#[tauri::command]
async fn source_get_work(
    input: operations::SourceGetWorkInput,
    app: AppHandle,
) -> Result<sources::Work, String> {
    op_off_main::<operations::SourceGetWork>(app, input).await
}

/// DLsite keyword / RJ search for the Discover rail (was invoked by the UI
/// but never registered, so search always failed).
#[tauri::command]
async fn source_search(
    input: operations::SourceSearchInput,
    app: AppHandle,
) -> Result<Vec<sources::Work>, String> {
    op_off_main::<operations::SourceSearch>(app, input).await
}

// DLsite account (sign-in itself: sources::dlsite_auth::dlsite_login_open/finish).
#[tauri::command]
fn dlsite_session_status(
    state: State<AppState>,
    jobs: State<JobsState>,
) -> Result<sources::dlsite_auth::SessionStatus, String> {
    operations::invoke::<operations::DlsiteSessionStatus>(
        &op_ctx(&state, &jobs),
        operations::NoInput {},
    )
    .map_err(|e| e.message)
}

#[tauri::command]
fn dlsite_logout(
    state: State<AppState>,
    jobs: State<JobsState>,
) -> Result<sources::dlsite_auth::SessionStatus, String> {
    operations::invoke::<operations::DlsiteLogout>(&op_ctx(&state, &jobs), operations::NoInput {})
        .map_err(|e| e.message)
}

#[tauri::command]
async fn dlsite_library(app: AppHandle) -> Result<Vec<sources::dlsite_auth::OwnedWork>, String> {
    op_off_main::<operations::DlsiteLibrary>(app, operations::NoInput {}).await
}

#[tauri::command]
async fn download_enqueue(
    input: operations::DownloadEnqueueInput,
    app: AppHandle,
) -> Result<operations::DownloadQueued, String> {
    // Owned DLsite downloads check the purchase list over the network first.
    op_off_main::<operations::DownloadEnqueue>(app, input).await
}

#[tauri::command]
fn download_list(
    input: operations::DownloadListInput,
    state: State<AppState>,
    jobs: State<JobsState>,
) -> Result<Vec<sources::download::Download>, String> {
    operations::invoke::<operations::DownloadList>(&op_ctx(&state, &jobs), input)
        .map_err(|e| e.message)
}

#[tauri::command]
fn download_cancel(
    input: operations::DownloadIdInput,
    state: State<AppState>,
    jobs: State<JobsState>,
) -> Result<sources::download::Download, String> {
    operations::invoke::<operations::DownloadCancel>(&op_ctx(&state, &jobs), input)
        .map_err(|e| e.message)
}

#[tauri::command]
fn download_retry(
    input: operations::DownloadIdInput,
    state: State<AppState>,
    jobs: State<JobsState>,
) -> Result<operations::DownloadQueued, String> {
    operations::invoke::<operations::DownloadRetry>(&op_ctx(&state, &jobs), input)
        .map_err(|e| e.message)
}

#[tauri::command]
async fn import_media(path: String, app: AppHandle) -> Result<MediaItem, String> {
    // Probing decodes the file header; keep it off the main thread.
    tauri::async_runtime::spawn_blocking(move || import_media_blocking(path, app))
        .await
        .map_err(|e| e.to_string())?
}

fn import_media_blocking(path: String, app: AppHandle) -> Result<MediaItem, String> {
    let state = app.state::<AppState>();
    let validated = validate_ipc_path(&path, MEDIA_EXTENSIONS, "media")?;
    if !validated.is_file() {
        return Err(format!("media file does not exist: {path}"));
    }
    // Probe before taking the lock so a slow drive never stalls the library.
    let probed = media_decode::probe_duration_ms(&validated);
    let db = state.db.lock().map_err(|e| e.to_string())?;
    let mut item = db.import_media(&path).map_err(|e| e.to_string())?;
    if item.duration_ms <= 0 {
        if let Some(ms) = probed {
            db.update_media_duration(item.id, ms)
                .map_err(|e| e.to_string())?;
            item.duration_ms = ms;
        }
    }
    drop(db);
    app.asset_protocol_scope()
        .allow_file(&item.path)
        .map_err(|e| format!("failed to allow playback of {}: {e}", item.path))?;
    Ok(item)
}

/// Directory levels import_folder descends; deeper trees are almost always a mistake.
const FOLDER_IMPORT_MAX_DEPTH: usize = 16;

/// Media files under dir, recursively, sorted by path so episodes import in
/// order. Hidden (dot-prefixed) entries and symlinks are skipped, so a link
/// cycle can never loop the scan.
fn collect_media_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![(dir.to_path_buf(), 0usize)];
    while let Some((current, depth)) = pending.pop() {
        for entry in std::fs::read_dir(&current)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let file_type = entry.file_type()?;
            let path = entry.path();
            if file_type.is_dir() {
                if depth + 1 < FOLDER_IMPORT_MAX_DEPTH {
                    pending.push((path, depth + 1));
                }
            } else if file_type.is_file() {
                let extension = path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                if MEDIA_EXTENSIONS.contains(&extension.as_str()) {
                    found.push(path);
                }
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Same-directory subtitle sidecars (01.vtt, 01.mp3.lrc, 01.srt) seed
/// the transcript of a freshly imported file, but never overwrite one the
/// library already has (re-import keeps edits). Returns whether it seeded.
fn seed_sidecar_subtitles(
    db: &mut db::MediaDb,
    media_id: i64,
    file: &Path,
) -> Result<bool, String> {
    let existing: i64 = db
        .connection()
        .query_row(
            "SELECT COUNT(1) FROM segments WHERE media_id = ?1",
            [media_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if existing != 0 {
        return Ok(false);
    }
    for sidecar in sources::local::sidecars(file).unwrap_or_default() {
        let Ok(format) = SubtitleFormat::from_path(&sidecar) else {
            continue;
        };
        let Ok(content) = fs::read_to_string(&sidecar) else {
            continue;
        };
        let Ok(cues) = subtitle::parse(&content, format) else {
            continue;
        };
        db.replace_segments(media_id, &cues, &format!("import:{}", format.label()))
            .map_err(|e| e.to_string())?;
        return Ok(true);
    }
    Ok(false)
}

#[tauri::command]
async fn import_folder(path: String, app: AppHandle) -> Result<Vec<MediaItem>, String> {
    op_off_main::<operations::MediaImportFolder>(app, operations::MediaImportFolderInput { path })
        .await
}

#[tauri::command]
fn update_media_duration(id: i64, duration_ms: i64, state: State<AppState>) -> Result<(), String> {
    state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .update_media_duration(id, duration_ms)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn save_playback_state(
    id: i64,
    position_ms: i64,
    speed: f64,
    volume: f64,
    state: State<AppState>,
) -> Result<(), String> {
    state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .save_playback_state(id, position_ms, speed, volume)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn get_segments(
    media_id: i64,
    state: State<AppState>,
    jobs_state: State<JobsState>,
) -> Result<Vec<Segment>, String> {
    operations::invoke::<operations::SegmentList>(
        &op_ctx(&state, &jobs_state),
        operations::SegmentListInput { media_id },
    )
    .map_err(|e| e.message)
}

#[tauri::command]
fn get_segment(id: i64, state: State<AppState>) -> Result<Option<Segment>, String> {
    state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .get_segment(id)
        .map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn update_segment(
    id: i64,
    expected_revision: i64,
    source_text: String,
    translated_text: String,
    start_ms: i64,
    end_ms: i64,
    state: State<AppState>,
    jobs_state: State<JobsState>,
) -> Result<Segment, String> {
    operations::invoke::<operations::SegmentUpdate>(
        &op_ctx(&state, &jobs_state),
        operations::SegmentUpdateInput {
            id,
            expected_revision,
            source_text: Some(source_text),
            translated_text: Some(translated_text),
            start_ms: Some(start_ms),
            end_ms: Some(end_ms),
        },
    )
    .map_err(|e| e.message)
}

#[tauri::command]
fn import_subtitles(
    media_id: i64,
    path: String,
    state: State<AppState>,
) -> Result<Vec<Segment>, String> {
    let path_ref = validate_ipc_path(&path, SUBTITLE_EXTENSIONS, "subtitle")?;
    let format = SubtitleFormat::from_path(&path_ref)?;
    let content = fs::read_to_string(&path_ref).map_err(|e| e.to_string())?;
    let cues = subtitle::parse(&content, format)?;

    state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .replace_segments(media_id, &cues, &format!("import:{}", format.label()))
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn export_subtitles(
    media_id: i64,
    path: String,
    text_mode: String,
    state: State<AppState>,
) -> Result<String, String> {
    let path_ref = validate_ipc_path(&path, SUBTITLE_EXTENSIONS, "subtitle")?;
    if !path_ref.parent().is_some_and(Path::is_dir) {
        return Err(format!("export folder does not exist: {path}"));
    }
    let format = SubtitleFormat::from_path(&path_ref)?;
    let rows = state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .get_segments(media_id)
        .map_err(|e| e.to_string())?;

    if rows.is_empty() {
        return Err("track contains no segments".to_string());
    }

    let cues = rows
        .iter()
        .map(|segment| {
            let text = match text_mode.as_str() {
                "translation" => {
                    if segment.translated_text.trim().is_empty() {
                        segment.source_text.clone()
                    } else {
                        segment.translated_text.clone()
                    }
                }
                "bilingual" => {
                    if segment.translated_text.trim().is_empty() {
                        segment.source_text.clone()
                    } else {
                        format!("{}\n{}", segment.source_text, segment.translated_text)
                    }
                }
                _ => segment.source_text.clone(),
            };
            SubtitleCue {
                start_ms: segment.start_ms,
                end_ms: segment.end_ms,
                text,
            }
        })
        .collect::<Vec<_>>();

    let output = subtitle::serialize(&cues, format);
    fs::write(&path_ref, output).map_err(|e| e.to_string())?;
    Ok(path)
}

#[derive(Debug, Clone, Serialize)]
struct AsrTranscriptionOutcome {
    result: AsrResult,
    segments: Vec<Segment>,
}

async fn run_transcription(
    state: &AppState,
    mut input: AsrRunInput,
    sink: &dyn jobs::ProgressSink,
) -> Result<AsrTranscriptionOutcome, String> {
    sink.progress("transcribe", 0, 0);
    let media = {
        let db = state.db.lock().map_err(|e| e.to_string())?;
        db.get_media(input.media_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "media not found".to_string())?
    };

    // Video (and any non-WAV audio) goes through the shared decode cache once,
    // so every adapter, local or remote, reads 16 kHz mono PCM instead of the
    // raw container. A compatible WAV is used in place.
    let source_path: String = if media.media_type == "audio" {
        media.path.clone()
    } else {
        media_decode::ensure_wav(
            std::path::Path::new(&media.path),
            media_decode::DecodeTarget::ASR_16K_MONO,
            sink,
        )
        .map_err(|e| e.to_string())?
        .path
        .to_string_lossy()
        .into_owned()
    };

    let migration = asr::migrate_retired_target(&mut input);
    let provider_id = input.provider_id.trim().to_string();
    if provider_id.is_empty() {
        return Err("ASR requires provider_id".into());
    }
    let model_id = input.model_id.clone().unwrap_or_default();

    let mut result = if let Some(provider) = builtin_provider(&provider_id) {
        if !provider.enabled {
            return Err("selected local provider is disabled on this platform".into());
        }
        if provider.availability != "ready" {
            return Err(provider.message);
        }

        let allowed_models = builtin_provider_models(&provider_id);
        let default_model = providers::default_local_asr_model(
            &provider_id,
            input.language.as_deref(),
            &allowed_models,
        );
        let resolved_model = if model_id.trim().is_empty() {
            default_model
        } else {
            model_id.clone()
        };
        if !allowed_models
            .iter()
            .any(|model| model.model_id == resolved_model)
        {
            return Err("model is not registered under the selected local provider".into());
        }

        match provider.kind.as_str() {
            "faster-whisper" => asr::run_faster_whisper(
                &source_path,
                media.duration_ms,
                &resolved_model,
                input.language.clone(),
                input.prompt.clone(),
                sink,
            )?,
            "funasr-sensevoice" => asr::run_funasr(
                &source_path,
                media.duration_ms,
                &resolved_model,
                input.language.clone(),
                input.prompt.clone(),
                sink,
            )?,
            "apple-speech" => asr::run_apple_speech(
                &source_path,
                media.duration_ms,
                input.language.clone(),
                sink,
            )?,
            other => return Err(format!("unsupported local provider adapter: {other}")),
        }
    } else {
        let model_id = input
            .model_id
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| "remote/local-server ASR requires model_id".to_string())?;

        let provider = {
            let db = state.db.lock().map_err(|e| e.to_string())?;
            let provider = db
                .get_provider(&provider_id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "ASR provider not found".to_string())?;
            if !provider.enabled {
                return Err("ASR provider is disabled".into());
            }
            let model = db
                .list_provider_models(&provider_id)
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|model| model.model_id == model_id)
                .ok_or_else(|| "ASR model not found in provider inventory".to_string())?;
            if !model.available {
                return Err("ASR model is currently unavailable".into());
            }
            if !model
                .effective_capabilities
                .iter()
                .any(|capability| capability == "speech.asr")
            {
                return Err("selected model does not resolve speech.asr".into());
            }
            provider
        };

        if provider.kind != "openai-compatible" {
            return Err(format!(
                "provider adapter {} does not implement speech.asr yet",
                provider.kind
            ));
        }

        let secret = provider_secret(&provider)?;
        asr::run_remote_openai_compatible(
            &provider,
            secret.as_deref(),
            &source_path,
            media.duration_ms,
            model_id,
            input.language.clone(),
            input.prompt.clone(),
        )
        .await?
    };

    asr::validate_result(&result)?;
    if let Some(note) = migration {
        result.notes.insert(0, note);
    }
    let cues = result
        .segments
        .iter()
        .map(|segment| SubtitleCue {
            start_ms: segment.start_ms,
            end_ms: segment.end_ms,
            text: segment.text.clone(),
        })
        .collect::<Vec<_>>();

    if sink.is_cancelled() {
        return Err(asr::ASR_CANCELLED.into());
    }
    sink.progress("save", 0, 0);
    let provenance = format!("asr:{}:{}", provider_id, result.model_id);

    let segments = {
        let mut db = state.db.lock().map_err(|e| e.to_string())?;
        let confidences = result
            .segments
            .iter()
            .map(|segment| segment.confidence)
            .collect::<Vec<_>>();
        db.replace_asr_segments(media.id, &cues, &confidences, &provenance)
            .map_err(|e| e.to_string())?
    };

    Ok(AsrTranscriptionOutcome { result, segments })
}

/// Job kind of `transcribe_media` runs.
const ASR_JOB: &str = "asr";

/// Runner for `asr` jobs: progress and Stop go through `job://update` /
/// `cancel_job`; a cancel kills the local ASR process and keeps old Segments.
fn asr_runner(app: AppHandle) -> JobRunner {
    Arc::new(move |job: &JobHandle| {
        let input: AsrRunInput = serde_json::from_value(job.input())
            .map_err(|e| invalid_input(format!("invalid asr job input: {e}")))?;
        let state = app.state::<AppState>();
        let outcome = tauri::async_runtime::block_on(run_transcription(&state, input, job))
            .map_err(|message| {
                let code = if message == asr::ASR_CANCELLED {
                    "cancelled"
                } else {
                    "asr_failed"
                };
                JobError::new(code, true, message)
            })?;
        serde_json::to_value(outcome).map_err(|e| JobError::new("internal", false, e.to_string()))
    })
}

/// Runs an `asr` job to completion. Returns the `AsrTranscriptionOutcome` JSON.
#[tauri::command]
async fn transcribe_media(input: AsrRunInput, app: AppHandle) -> Result<serde_json::Value, String> {
    let media_id = input.media_id;
    let input = serde_json::to_value(input).map_err(|e| e.to_string())?;
    let store = Arc::clone(&app.state::<JobsState>().0);
    jobs::run_to_completion(
        store,
        NewJob::new(ASR_JOB, media_id).input(input),
        asr_runner(app.clone()),
    )
    .await
}

#[tauri::command]
fn provider_presets() -> Vec<ProviderPreset> {
    presets()
}

#[tauri::command]
fn provider_capabilities() -> Vec<String> {
    CAPABILITY_VOCABULARY
        .iter()
        .map(|value| (*value).to_string())
        .collect()
}

#[tauri::command]
fn list_providers(
    state: State<AppState>,
    jobs: State<jobs::JobsState>,
) -> Result<Vec<ProviderConfig>, String> {
    operations::invoke::<operations::ProviderList>(&op_ctx(&state, &jobs), operations::NoInput {})
        .map_err(|e| e.message)
}

/// scheme://host:port of a URL, default ports normalised; None when unparsable.
fn url_origin(url: &str) -> Option<String> {
    reqwest::Url::parse(url.trim())
        .ok()
        .map(|parsed| parsed.origin().ascii_serialization())
}

/// True when a stored bearer key would be sent to a different origin than the
/// one it was entered for. An empty model_list_url is derived from base_url.
fn credential_origin_changed(
    old_base: &str,
    old_list: &str,
    new_base: &str,
    new_list: &str,
) -> bool {
    let effective = |list: &str, base: &str| {
        if list.trim().is_empty() {
            url_origin(base)
        } else {
            url_origin(list)
        }
    };
    url_origin(old_base) != url_origin(new_base)
        || effective(old_list, old_base) != effective(new_list, new_base)
}

#[cfg(test)]
mod folder_import_tests {
    use super::collect_media_files;

    #[test]
    fn collects_media_recursively_in_path_order_skipping_hidden_and_other_files() {
        let root =
            std::env::temp_dir().join(format!("yuzuki-folder-import-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("disc 2")).unwrap();
        std::fs::create_dir_all(root.join(".cache")).unwrap();
        for file in [
            "02.mp3",
            "01.WAV",
            "notes.txt",
            "disc 2/01.flac",
            ".cache/x.mp3",
            ".hidden.mp3",
        ] {
            std::fs::write(root.join(file), b"").unwrap();
        }
        let found: Vec<String> = collect_media_files(&root)
            .unwrap()
            .iter()
            .map(|path| {
                path.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found, ["01.WAV", "02.mp3", "disc 2/01.flac"]);
    }
}

#[cfg(test)]
mod credential_origin_tests {
    use super::credential_origin_changed;

    #[test]
    fn same_origin_keeps_key_and_new_host_does_not() {
        // URLs are assembled from labels so the cases stay readable as data.
        let url = |scheme: &str, host: &[&str], rest: &str| {
            format!("{scheme}:{}{}{rest}", "//", host.join("."))
        };
        let api = ["api", "example", "com"];
        let other = ["evil", "example", "net"];
        let loopback = ["127", "0", "0", "1"];
        let base = url("https", &api, "/v1");
        // Same origin (default port spelled out, other path): key stays.
        assert!(!credential_origin_changed(
            &base,
            "",
            &url("https", &api, ":443/v2"),
            ""
        ));
        assert!(!credential_origin_changed(
            &base,
            "",
            &base,
            &url("https", &api, "/models")
        ));
        // New host for either URL, or a scheme/port change: re-entry required.
        assert!(credential_origin_changed(
            &base,
            "",
            &url("https", &other, "/v1"),
            ""
        ));
        assert!(credential_origin_changed(
            &base,
            "",
            &base,
            &url("https", &other, "/models")
        ));
        assert!(credential_origin_changed(
            &base,
            "",
            &url("http", &loopback, ":1234/v1"),
            ""
        ));
    }
}

#[tauri::command]
fn save_provider(input: ProviderInput, state: State<AppState>) -> Result<ProviderConfig, String> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err("provider name is required".into());
    }
    if !matches!(input.kind.as_str(), "openai-compatible" | "anthropic") {
        return Err(
            "user-configured providers require the openai-compatible or anthropic adapter".into(),
        );
    }
    if !matches!(input.execution.as_str(), "remote_api" | "local_server") {
        return Err("user-configured provider execution must be remote_api or local_server".into());
    }
    if input
        .id
        .as_deref()
        .is_some_and(|id| id.starts_with("local."))
    {
        return Err("system-managed local providers cannot be overwritten".into());
    }
    if !matches!(input.auth_mode.as_str(), "bearer" | "none") {
        return Err("provider auth_mode must be bearer or none".into());
    }
    providers::validate_transport(&input.base_url, &input.model_list_url, &input.auth_mode)?;

    let id = input
        .id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    let existing = {
        let db = state.db.lock().map_err(|e| e.to_string())?;
        db.get_provider(&id).map_err(|e| e.to_string())?
    };

    // SR-01: a stored key never silently follows the provider to a new origin.
    let new_key_given = input
        .api_key
        .as_deref()
        .is_some_and(|key| !key.trim().is_empty());
    if input.auth_mode == "bearer" && !new_key_given {
        if let Some(previous) = existing
            .as_ref()
            .filter(|provider| provider.secret_ref.is_some())
        {
            if credential_origin_changed(
                &previous.base_url,
                &previous.model_list_url,
                &input.base_url,
                &input.model_list_url,
            ) {
                return Err(
                    "provider address moved to a different host; re-enter the API key so it is only sent where you intend"
                        .into(),
                );
            }
        }
    }

    let mut next_secret_ref = existing
        .as_ref()
        .and_then(|provider| provider.secret_ref.clone());

    if input.auth_mode == "none" {
        if let Some(reference) = next_secret_ref.take() {
            delete_secret(&reference);
        }
    } else if let Some(api_key) = input.api_key.as_deref() {
        let trimmed = api_key.trim();
        if trimmed.is_empty() {
            if let Some(reference) = next_secret_ref.take() {
                delete_secret(&reference);
            }
        } else {
            let reference = secret_ref(&id);
            store_secret(&reference, trimmed)?;
            next_secret_ref = Some(reference);
        }
    }

    let provider = ProviderConfig {
        id: id.clone(),
        name: name.to_string(),
        kind: input.kind,
        execution: input.execution,
        system_managed: false,
        availability: "ready".into(),
        message: String::new(),
        base_url: input.base_url.trim().trim_end_matches('/').to_string(),
        model_list_url: input.model_list_url.trim().to_string(),
        auth_mode: input.auth_mode,
        secret_ref: next_secret_ref,
        enabled: input.enabled,
        last_refresh_at: existing
            .as_ref()
            .and_then(|provider| provider.last_refresh_at.clone()),
        last_error: existing.and_then(|provider| provider.last_error),
    };

    state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .save_provider(&provider)
        .map_err(|e| e.to_string())?;

    Ok(provider)
}

#[tauri::command]
fn delete_provider(id: String, state: State<AppState>) -> Result<(), String> {
    if builtin_provider(&id).is_some() {
        return Err("system-managed local providers cannot be deleted".into());
    }
    let secret = state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .delete_provider(&id)
        .map_err(|e| e.to_string())?;
    if let Some(reference) = secret {
        delete_secret(&reference);
    }
    Ok(())
}

fn provider_secret(provider: &ProviderConfig) -> Result<Option<String>, String> {
    match provider.auth_mode.as_str() {
        "none" => Ok(None),
        "bearer" => {
            let reference = provider
                .secret_ref
                .as_deref()
                .ok_or_else(|| "provider API key is not configured".to_string())?;
            Ok(Some(read_secret(reference)?))
        }
        other => Err(format!("unsupported provider auth mode: {other}")),
    }
}

#[tauri::command]
async fn test_provider_connection(
    id: String,
    state: State<'_, AppState>,
) -> Result<ProviderTestResult, String> {
    let provider = {
        let db = state.db.lock().map_err(|e| e.to_string())?;
        db.get_provider(&id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "provider not found".to_string())?
    };
    let secret = provider_secret(&provider)?;
    Ok(providers::test_provider(&provider, secret.as_deref()).await)
}

#[tauri::command]
async fn refresh_provider_models(
    id: String,
    state: State<'_, AppState>,
) -> Result<Vec<ModelDescriptor>, String> {
    let provider = {
        let db = state.db.lock().map_err(|e| e.to_string())?;
        db.get_provider(&id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "provider not found".to_string())?
    };
    let secret = provider_secret(&provider)?;

    match discover_models(&provider, secret.as_deref()).await {
        Ok(discovered) => {
            let mut db = state.db.lock().map_err(|e| e.to_string())?;
            let models = db
                .replace_discovered_models(&id, &discovered)
                .map_err(|e| e.to_string())?;
            db.set_provider_refresh_status(&id, true, None)
                .map_err(|e| e.to_string())?;
            Ok(models)
        }
        Err(error) => {
            let db = state.db.lock().map_err(|e| e.to_string())?;
            let _ = db.set_provider_refresh_status(&id, false, Some(&error));
            Err(error)
        }
    }
}

#[tauri::command]
fn list_provider_models(
    provider_id: String,
    state: State<AppState>,
) -> Result<Vec<ModelDescriptor>, String> {
    if builtin_provider(&provider_id).is_some() {
        return Ok(builtin_provider_models(&provider_id));
    }
    state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .list_provider_models(&provider_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn resolve_capability(
    capability: String,
    state: State<AppState>,
) -> Result<Vec<ModelDescriptor>, String> {
    let capability = capability.trim().to_ascii_lowercase();
    if !CAPABILITY_VOCABULARY.contains(&capability.as_str()) {
        return Err(format!("unknown capability: {capability}"));
    }

    let db = state.db.lock().map_err(|e| e.to_string())?;
    let providers = db.list_providers().map_err(|e| e.to_string())?;
    let mut candidates = Vec::new();

    for provider in providers.into_iter().filter(|provider| provider.enabled) {
        let models = db
            .list_provider_models(&provider.id)
            .map_err(|e| e.to_string())?;
        candidates.extend(
            models.into_iter().filter(|model| {
                model.available && model.effective_capabilities.contains(&capability)
            }),
        );
    }

    for provider in builtin_local_providers()
        .into_iter()
        .filter(|provider| provider.enabled)
    {
        candidates.extend(
            builtin_provider_models(&provider.id)
                .into_iter()
                .filter(|model| {
                    model.available && model.effective_capabilities.contains(&capability)
                }),
        );
    }

    candidates.sort_by(|a, b| {
        a.provider_id
            .cmp(&b.provider_id)
            .then_with(|| a.model_id.cmp(&b.model_id))
    });
    Ok(candidates)
}

#[tauri::command]
fn resolve_capability_targets(
    capability: String,
    state: State<AppState>,
) -> Result<Vec<CapabilityTarget>, String> {
    let capability = capability.trim().to_ascii_lowercase();
    if !CAPABILITY_VOCABULARY.contains(&capability.as_str()) {
        return Err(format!("unknown capability: {capability}"));
    }

    let db = state.db.lock().map_err(|e| e.to_string())?;
    let mut targets = Vec::new();

    for provider in db
        .list_providers()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|provider| provider.enabled)
    {
        for model in db
            .list_provider_models(&provider.id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|model| model.effective_capabilities.contains(&capability))
        {
            targets.push(provider_target(&provider, &model));
        }
    }

    for provider in builtin_local_providers()
        .into_iter()
        .filter(|provider| provider.enabled)
    {
        for model in builtin_provider_models(&provider.id)
            .into_iter()
            .filter(|model| model.effective_capabilities.contains(&capability))
        {
            targets.push(provider_target(&provider, &model));
        }
    }

    targets.sort_by(|a, b| {
        a.provider_name
            .cmp(&b.provider_name)
            .then_with(|| a.model_id.cmp(&b.model_id))
    });
    Ok(targets)
}

#[tauri::command]
fn set_model_capabilities(
    provider_id: String,
    model_id: String,
    capabilities: Option<Vec<String>>,
    state: State<AppState>,
) -> Result<ModelDescriptor, String> {
    let normalized = capabilities
        .as_ref()
        .map(|values| normalize_capabilities(values));
    state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .set_model_capabilities(&provider_id, &model_id, normalized.as_ref())
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "provider model not found".to_string())
}

// ----- transcript refinement / glossary / alignment (PR #9) -----

#[derive(Debug, Clone, Deserialize)]
struct GlossaryInput {
    id: Option<i64>,
    term: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    note: String,
}

#[tauri::command]
fn list_glossary(state: State<AppState>) -> Result<Vec<GlossaryTerm>, String> {
    state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .list_glossary()
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn save_glossary_term(
    input: GlossaryInput,
    state: State<AppState>,
) -> Result<GlossaryTerm, String> {
    if input.term.trim().is_empty() {
        return Err("glossary term cannot be empty".into());
    }
    state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .save_glossary_term(input.id, &input.term, &input.aliases, &input.note)
        .map_err(|e| {
            if e.to_string().contains("UNIQUE") {
                "this term is already in the glossary".to_string()
            } else {
                e.to_string()
            }
        })
}

#[tauri::command]
fn delete_glossary_term(id: i64, state: State<AppState>) -> Result<(), String> {
    state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .delete_glossary_term(id)
        .map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Deserialize)]
struct RefineRunInput {
    media_id: i64,
    provider_id: String,
    model_id: String,
    /// Limit the run to these Segments; all Segments of the media otherwise.
    segment_ids: Option<Vec<i64>>,
    language: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct RefineOutcome {
    provenance: String,
    proposals: Vec<RefineProposal>,
    new_proposals: usize,
    checked_segments: usize,
    notes: Vec<String>,
}

#[tauri::command]
async fn refine_transcript(
    input: RefineRunInput,
    state: State<'_, AppState>,
) -> Result<RefineOutcome, String> {
    let provider_id = input.provider_id.trim().to_string();
    let model_id = input.model_id.trim().to_string();
    if provider_id.is_empty() || model_id.is_empty() {
        return Err("refinement requires a Provider and a Model".into());
    }

    let (provider, segments, glossary) = {
        let db = state.db.lock().map_err(|e| e.to_string())?;
        let provider = db
            .get_provider(&provider_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "refine Provider not found".to_string())?;
        if !provider.enabled {
            return Err("refine Provider is disabled".into());
        }
        let model = db
            .list_provider_models(&provider_id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|model| model.model_id == model_id)
            .ok_or_else(|| "model not found in Provider inventory".to_string())?;
        if !model.available {
            return Err("model is currently unavailable".into());
        }
        if !model
            .effective_capabilities
            .iter()
            .any(|capability| capability == "transcript.refine")
        {
            return Err("selected model does not resolve transcript.refine".into());
        }
        let segments = db.get_segments(input.media_id).map_err(|e| e.to_string())?;
        let glossary = db.list_glossary().map_err(|e| e.to_string())?;
        (provider, segments, glossary)
    };

    if !matches!(provider.kind.as_str(), "openai-compatible" | "anthropic") {
        return Err(format!(
            "provider adapter {} does not implement transcript.refine yet",
            provider.kind
        ));
    }

    let wanted = input.segment_ids.as_ref();
    let inputs = segments
        .iter()
        .filter(|segment| wanted.is_none_or(|ids| ids.contains(&segment.id)))
        .filter(|segment| !segment.source_text.trim().is_empty())
        .map(|segment| RefineSegmentInput {
            segment_id: segment.id,
            revision: segment.revision,
            start_ms: segment.start_ms,
            end_ms: segment.end_ms,
            text: segment.source_text.clone(),
        })
        .collect::<Vec<_>>();
    if inputs.is_empty() {
        return Err("there is no transcript to refine".into());
    }

    let secret = provider_secret(&provider)?;
    let mut accepted = Vec::new();
    let mut notes = Vec::new();
    let mut succeeded = 0usize;
    let mut last_error = None;
    let checked_segments = inputs.len();

    for batch in inputs.chunks(MAX_BATCH_SEGMENTS) {
        let request =
            refine::build_request(input.language.clone(), batch.to_vec(), glossary.clone());
        match refine::run_openai_compatible(&provider, secret.as_deref(), &model_id, &request).await
        {
            Ok(result) => {
                succeeded += 1;
                let report = refine::validate_proposals(&request, &result);
                accepted.extend(report.accepted);
                notes.extend(report.notes);
            }
            Err(error) => {
                notes.push(format!(
                    "A batch of {} lines failed and was left unchanged: {error}",
                    batch.len()
                ));
                last_error = Some(error);
            }
        }
    }
    if succeeded == 0 {
        return Err(last_error.unwrap_or_else(|| "refinement failed".into()));
    }

    let provenance = format!("refine:{provider_id}:{model_id}");
    let new_proposals = accepted.len();
    let proposals = {
        let mut db = state.db.lock().map_err(|e| e.to_string())?;
        db.insert_refine_proposals(input.media_id, &provenance, &accepted)
            .map_err(|e| e.to_string())?
    };

    Ok(RefineOutcome {
        provenance,
        proposals,
        new_proposals,
        checked_segments,
        notes,
    })
}

#[tauri::command]
fn list_refine_proposals(
    media_id: i64,
    include_resolved: Option<bool>,
    state: State<AppState>,
) -> Result<Vec<RefineProposal>, String> {
    state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .list_refine_proposals(media_id, include_resolved.unwrap_or(false))
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn accept_refine_proposal(id: i64, state: State<AppState>) -> Result<ProposalDecision, String> {
    state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .accept_refine_proposal(id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn reject_refine_proposal(id: i64, state: State<AppState>) -> Result<ProposalDecision, String> {
    state
        .db
        .lock()
        .map_err(|e| e.to_string())?
        .reject_refine_proposal(id)
        .map_err(|e| e.to_string())
}

/// Applies a forced-alignment result produced by an aligner worker or agent.
/// The result is validated against current Segment revisions first.
#[tauri::command]
fn apply_alignment_result(
    result: AlignmentResult,
    state: State<AppState>,
) -> Result<Vec<Segment>, String> {
    let mut db = state.db.lock().map_err(|e| e.to_string())?;
    let media = db
        .get_media(result.media_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "media not found".to_string())?;
    let provider = db
        .get_provider(&result.provider_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "alignment Provider not found".to_string())?;
    if !provider.enabled {
        return Err("alignment Provider is disabled".into());
    }
    let model = db
        .list_provider_models(&result.provider_id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|model| model.model_id == result.model_id)
        .ok_or_else(|| "model not found in Provider inventory".to_string())?;
    if !model.available {
        return Err("model is currently unavailable".into());
    }
    if !model
        .effective_capabilities
        .iter()
        .any(|capability| capability == "speech.align")
    {
        return Err("selected model does not resolve speech.align".into());
    }
    let targets = db
        .get_segments(media.id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|segment| AlignmentTarget {
            segment_id: segment.id,
            revision: segment.revision,
            start_ms: segment.start_ms,
            end_ms: segment.end_ms,
        })
        .collect::<Vec<_>>();
    alignment::validate(&result, media.id, media.duration_ms, &targets)?;
    db.apply_alignment(&result)
}

// ----- translation (PR #10, text.translate) -----

/// Job kind of `translate_segments` runs.
const TRANSLATE_JOB: &str = "translate";

/// `input_json` of a `translate` job: the `translate_segments` arguments.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TranslateJobInput {
    media_id: i64,
    segment_ids: Option<Vec<i64>>,
    provider_id: String,
    model_id: String,
    source_language: Option<String>,
    target_language: String,
    overwrite_human_edits: bool,
}

#[derive(Debug, Clone, Serialize)]
struct TranslateOutcome {
    provenance: String,
    target_language: String,
    /// Lines sent to the Provider.
    requested: usize,
    translated: Vec<i64>,
    unchanged: Vec<i64>,
    stale: Vec<i64>,
    protected: Vec<i64>,
    failed_batches: Vec<translate::BatchFailure>,
    cancelled: bool,
    notes: Vec<String>,
    /// All Segments of the media after the run.
    segments: Vec<Segment>,
}

fn invalid_input(message: impl Into<String>) -> JobError {
    JobError::new("invalid_input", false, message)
}

fn db_error(error: impl std::fmt::Display) -> JobError {
    JobError::new("db", true, error.to_string())
}

/// Runner for `translate` jobs (registered at startup; also used by
/// `translate_segments`).
fn translate_runner(app: AppHandle) -> JobRunner {
    Arc::new(move |job: &JobHandle| {
        let input: TranslateJobInput = serde_json::from_value(job.input())
            .map_err(|e| invalid_input(format!("invalid translate job input: {e}")))?;
        let outcome = tauri::async_runtime::block_on(run_translate_job(&app, input, job))?;
        serde_json::to_value(outcome).map_err(|e| JobError::new("internal", false, e.to_string()))
    })
}

async fn run_translate_job(
    app: &AppHandle,
    input: TranslateJobInput,
    sink: &dyn jobs::ProgressSink,
) -> Result<TranslateOutcome, JobError> {
    let state = app.state::<AppState>();
    let media_id = input.media_id;
    let provider_id = input.provider_id.trim().to_string();
    let model_id = input.model_id.trim().to_string();
    if provider_id.is_empty() || model_id.is_empty() {
        return Err(invalid_input("translation requires a Provider and a Model"));
    }
    let target_language = translate::normalize_target_language(&input.target_language)
        .map_err(invalid_input)?
        .to_string();
    let source_language = input
        .source_language
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let overwrite_human_edits = input.overwrite_human_edits;
    let unavailable = |message: &str| JobError::new("provider_unavailable", false, message);

    let (provider, segments, glossary) = {
        let db = state.db.lock().map_err(db_error)?;
        let provider = db
            .get_provider(&provider_id)
            .map_err(db_error)?
            .ok_or_else(|| unavailable("translation Provider not found"))?;
        if !provider.enabled {
            return Err(unavailable("translation Provider is disabled"));
        }
        let model = db
            .list_provider_models(&provider_id)
            .map_err(db_error)?
            .into_iter()
            .find(|model| model.model_id == model_id)
            .ok_or_else(|| unavailable("model not found in Provider inventory"))?;
        if !model.available {
            return Err(unavailable("model is currently unavailable"));
        }
        if !model
            .effective_capabilities
            .iter()
            .any(|capability| capability == "text.translate")
        {
            return Err(unavailable(
                "selected model does not resolve text.translate",
            ));
        }
        let segments = db.get_segments(media_id).map_err(db_error)?;
        let glossary = db.list_glossary().map_err(db_error)?;
        (provider, segments, glossary)
    };

    if !matches!(provider.kind.as_str(), "openai-compatible" | "anthropic") {
        return Err(unavailable(&format!(
            "provider adapter {} does not implement text.translate yet",
            provider.kind
        )));
    }

    let selection = translate::select_targets(
        &segments,
        input.segment_ids.as_deref(),
        overwrite_human_edits,
    );
    let provenance = format!("{}{provider_id}:{model_id}", translate::PROVENANCE_PREFIX);
    let requested = selection.targets.len();
    let plan = translate::TranslatePlan {
        batches: translate::plan_batches(&selection.targets),
        all_segments: segments,
        source_language,
        target_language: target_language.clone(),
        glossary,
    };
    let secret = if requested > 0 {
        provider_secret(&provider).map_err(|e| unavailable(&e))?
    } else {
        None
    };
    let summary = translate::run_translation(
        &plan,
        |system, user| {
            let provider = provider.clone();
            let secret = secret.clone();
            let model_id = model_id.clone();
            async move {
                refine::chat_completion(
                    &provider,
                    secret.as_deref(),
                    &model_id,
                    &system,
                    &user,
                    "translate",
                )
                .await
            }
        },
        sink,
        |lines| {
            let mut db = state.db.lock().map_err(|e| e.to_string())?;
            translate::apply_translations(
                db.connection_mut(),
                lines,
                &provenance,
                overwrite_human_edits,
            )
            .map_err(|e| e.to_string())
        },
    )
    .await;

    // Batches applied before the cancel stay applied (checkpointing); the job
    // ends `cancelled` and the UI reloads Segments.
    if summary.cancelled {
        return Err(JobError::new(
            "cancelled",
            true,
            "translation was cancelled; lines translated before the cancel were kept",
        ));
    }
    let failed_lines: usize = summary
        .failed_batches
        .iter()
        .map(|batch| batch.segment_ids.len())
        .sum();
    if requested > 0 && failed_lines == requested {
        let error = summary
            .failed_batches
            .last()
            .map(|batch| batch.error.clone())
            .unwrap_or_else(|| "translation failed".into());
        return Err(JobError::new("translate_failed", true, error));
    }

    let mut protected = selection.protected;
    protected.extend(summary.report.protected);
    let mut notes = selection.notes;
    notes.extend(summary.notes);
    let segments = state
        .db
        .lock()
        .map_err(db_error)?
        .get_segments(media_id)
        .map_err(db_error)?;

    Ok(TranslateOutcome {
        provenance,
        target_language,
        requested,
        translated: summary.report.applied,
        unchanged: summary.report.unchanged,
        stale: summary.report.stale,
        protected,
        failed_batches: summary.failed_batches,
        cancelled: summary.cancelled,
        notes,
        segments,
    })
}

/// Runs a `translate` job to completion; progress and cancel go through
/// `job://update` / `cancel_job`. Returns the `TranslateOutcome` JSON.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn translate_segments(
    media_id: i64,
    segment_ids: Option<Vec<i64>>,
    provider_id: String,
    model_id: String,
    source_language: Option<String>,
    target_language: String,
    overwrite_human_edits: Option<bool>,
    app: AppHandle,
) -> Result<serde_json::Value, String> {
    let input = TranslateJobInput {
        media_id,
        segment_ids,
        provider_id,
        model_id,
        source_language,
        target_language,
        overwrite_human_edits: overwrite_human_edits.unwrap_or(false),
    };
    let input = serde_json::to_value(input).map_err(|e| e.to_string())?;
    let store = Arc::clone(&app.state::<JobsState>().0);
    jobs::run_to_completion(
        store,
        NewJob::new(TRANSLATE_JOB, media_id).input(input),
        translate_runner(app.clone()),
    )
    .await
}

/// `dub.place` for one media item. The plan is derived (not persisted): it is
/// recomputed from canonical Segments + TTS assets on every call.
#[tauri::command]
fn plan_dub(
    media_id: i64,
    params: Option<PlacementParams>,
    state: State<AppState>,
) -> Result<DubPlan, String> {
    let db = state.db.lock().map_err(|e| e.to_string())?;
    placement::plan_dub(db.connection(), media_id, params)
}

/// Job kind of `export_dub_mix` runs.
const MIX_JOB: &str = "mix";

/// `input_json` of a `mix` job: the `export_dub_mix` arguments.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct MixJobInput {
    media_id: i64,
    output_path: String,
    options: MixOptions,
}

/// Runner for `mix` jobs. Reads inputs under the DB lock, then renders
/// without it.
fn mix_runner(app: AppHandle) -> JobRunner {
    Arc::new(move |job: &JobHandle| {
        let input: MixJobInput = serde_json::from_value(job.input())
            .map_err(|e| invalid_input(format!("invalid mix job input: {e}")))?;
        input.options.validate().map_err(invalid_input)?;
        let assets = tts::asset_store(&app).map_err(|e| JobError::new("io", true, e))?;
        let state = app.state::<AppState>();
        // Same clip resolution as the context preview (docs/20 § Preview).
        let resolved =
            mix::resolve_export(&state.db, &assets, input.media_id, &input.options, job)?;
        let spatial_clips = resolved.spatial_segment_ids.len();
        let inputs = resolved.inputs;
        let report = mix::render(
            &inputs.original_path,
            &inputs.clips,
            Path::new(&input.output_path),
            &input.options,
            job,
        )
        .map_err(|error| {
            if error == mix::ERR_CANCELLED {
                JobError::cancelled()
            } else {
                JobError::new("mix_failed", true, error)
            }
        })?;
        let mut value = serde_json::to_value(report)
            .map_err(|e| JobError::new("internal", false, e.to_string()))?;
        value["spatial_clips"] = serde_json::json!(spatial_clips);
        Ok(value)
    })
}

/// `audio.mix` offline export: original + placed dub clips (or the dub stem),
/// run as a `mix` job. Returns the `MixReport` JSON.
#[tauri::command]
async fn export_dub_mix(
    app: AppHandle,
    media_id: i64,
    output_path: String,
    options: Option<MixOptions>,
) -> Result<serde_json::Value, String> {
    let options = options.unwrap_or_default();
    options.validate()?;
    let input = serde_json::to_value(MixJobInput {
        media_id,
        output_path,
        options,
    })
    .map_err(|e| e.to_string())?;
    let store = Arc::clone(&app.state::<JobsState>().0);
    jobs::run_to_completion(
        store,
        NewJob::new(MIX_JOB, media_id).input(input),
        mix_runner(app.clone()),
    )
    .await
}

/// WebView2 user data (profile, cache, localStorage) under the data root;
/// the main and mini windows must share one directory.
fn webview_data_dir() -> Option<PathBuf> {
    data_root::get().map(|root| root.join("webview"))
}

/// The mini window is created from JS and passes this as dataDirectory.
#[tauri::command]
fn webview_data_directory() -> Option<String> {
    webview_data_dir().map(|dir| dir.display().to_string())
}

pub fn run() {
    // Only signed release builds expose the updater. Keeping old app identifiers
    // preserves on-disk data and credentials across the YUZUKI rebrand.
    let mut builder = tauri::Builder::default().plugin(tauri_plugin_dialog::init());
    #[cfg(desktop)]
    {
        builder = builder.plugin(tauri_plugin_global_shortcut::Builder::new().build());
    }
    if option_env!("YUZUKI_UPDATER_PUBLIC_KEY").is_some() {
        builder = builder
            .plugin(tauri_plugin_updater::Builder::new().build())
            .plugin(tauri_plugin_process::init());
    }
    builder
        .setup(|app| {
            // Data lives next to the project/exe, not in the per-user profile
            // (data_root.rs); only control.json stays in app data for the CLI.
            let app_data = app.path().app_data_dir()?;
            std::fs::create_dir_all(&app_data)?;
            let dir = data_root::init(Some(&app_data))?;
            app.asset_protocol_scope().allow_directory(&dir, true)?;
            runtime::init_root(dir.join("runtime"));
            // ADR-019 migration: whisper.cpp packs are retired; drop their dirs.
            match runtime::remove_retired_packs(&dir.join("runtime")) {
                Ok(removed) if !removed.is_empty() => {
                    eprintln!("runtime: removed retired packs {removed:?}")
                }
                Ok(_) => {}
                Err(e) => eprintln!("runtime: retired pack cleanup failed: {e}"),
            }
            media_decode::init_cache_root(dir.join("cache").join("decoded"));
            let db = MediaDb::open(&dir.join("tsubame.db"))?;
            // Rows a crash left running go back to the queue (.part kept).
            sources::download::recover(db.connection()).map_err(|e| e.to_string())?;
            // tauri.conf.json scopes the asset protocol to app data only;
            // re-allow every library file the user imported earlier.
            let scope = app.asset_protocol_scope();
            for item in db.list_media().map_err(|e| e.to_string())? {
                scope.allow_file(&item.path)?;
            }
            app.manage(AppState { db: Mutex::new(db) });
            app.manage(DictState(dictionary::DictStore::open(
                &dir.join("dictionary.db"),
            )?));
            // PR #10: jobs + job://update, and the in-process stage runners
            // (`retry_job` re-runs a job through these).
            let store = jobs::install(app, &dir.join("tsubame.db"))?;
            let handle = app.handle().clone();
            // A runner that panics while holding the product DB lock would poison
            // it and fail every later command until restart. Its rusqlite
            // transaction has already rolled back during unwind, so clearing the
            // poison is safe.
            let recovery_app = handle.clone();
            store.set_panic_recovery(Arc::new(move || {
                if let Some(state) = recovery_app.try_state::<AppState>() {
                    state.db.clear_poison();
                }
            }));
            store.register_runner(ASR_JOB, asr_runner(handle.clone()));
            store.register_runner(TRANSLATE_JOB, translate_runner(handle.clone()));
            store.register_runner(tts::TTS_JOB, tts::tts_runner(handle.clone()));
            store.register_runner(MIX_JOB, mix_runner(handle.clone()));
            store.register_runner(
                regenerate::REGENERATE_JOB,
                regenerate::regenerate_runner(handle.clone()),
            );
            // PR #14: the download job drains the persisted queue on its own
            // connection; landed audio/video goes through media import.
            let landed_app = handle.clone();
            store.register_runner(
                sources::download::DOWNLOAD_JOB,
                sources::download::runner(
                    dir.join("tsubame.db"),
                    Arc::new(move |path: &Path| {
                        let state = landed_app.state::<AppState>();
                        let jobs = landed_app.state::<JobsState>();
                        let files = [path.to_path_buf()];
                        if let Err(error) = operations::import_paths(&op_ctx(&state, &jobs), &files)
                        {
                            eprintln!(
                                "download: import of {} failed: {}",
                                path.display(),
                                error.message
                            );
                        }
                    }),
                ),
            );
            // Web video sources: yt-dlp saves the file, media import picks it up.
            let video_app = handle.clone();
            store.register_runner(
                sources::web_video::WEB_VIDEO_JOB,
                sources::web_video::runner(Arc::new(move |path: &Path| {
                    let state = video_app.state::<AppState>();
                    let jobs = video_app.state::<JobsState>();
                    let files = [path.to_path_buf()];
                    if let Err(error) = operations::import_paths(&op_ctx(&state, &jobs), &files) {
                        eprintln!(
                            "web video: import of {} failed: {}",
                            path.display(),
                            error.message
                        );
                    }
                })),
            );
            store.register_runner(runtime::INSTALL_JOB, runtime::install_runner());
            store.register_runner(spatial::SPATIAL_JOB, spatial::spatial_runner(handle));
            // T5: loopback control endpoint for the yuzuki CLI and MCP. The
            // Desktop works without it, so a bind failure is logged, not fatal.
            let control_app = app.handle().clone();
            let dispatch: control::Dispatch = Arc::new(move |name, input| {
                let state = control_app.state::<AppState>();
                let jobs = control_app.state::<jobs::JobsState>();
                operations::invoke_json(&op_ctx(&state, &jobs), name, input)
            });
            if let Err(error) = control::start(&app_data, dispatch) {
                eprintln!("control endpoint unavailable: {error}");
            }
            // Imports through any surface (UI, CLI, MCP) unlock playback of the
            // new files and tell the library view to refresh.
            let import_app = app.handle().clone();
            operations::on_media_imported(Box::new(move |items| {
                let scope = import_app.asset_protocol_scope();
                for item in items {
                    if let Err(error) = scope.allow_file(&item.path) {
                        eprintln!("failed to allow playback of {}: {error}", item.path);
                    }
                }
                let _ = tauri::Emitter::emit(&import_app, "library://changed", items.len());
            }));
            // Built here rather than from tauri.conf.json ("create": false) so
            // WebView2 keeps its profile under the data root, not %LOCALAPPDATA%.
            // Last in setup: every managed state exists before the UI loads.
            let main_config = app
                .config()
                .app
                .windows
                .iter()
                .find(|window| window.label == "main")
                .cloned()
                .ok_or("tauri.conf.json has no main window")?;
            let mut main = tauri::WebviewWindowBuilder::from_config(app.handle(), &main_config)?;
            if let Some(webview_dir) = webview_data_dir() {
                main = main.data_directory(webview_dir);
            }
            main.build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_media,
            webview_data_directory,
            runtime::runtime_install_plan,
            runtime::install_runtime_packs,
            runtime::runtime_doctor,
            import_media,
            import_folder,
            list_sources,
            source_get_work,
            source_search,
            download_enqueue,
            download_list,
            download_cancel,
            download_retry,
            sources::dlsite_auth::dlsite_login_open,
            sources::browse::source_browse_open,
            sources::browse::dlsite_browse_session,
            sources::browse::web_video_enqueue,
            sources::dlsite_auth::dlsite_login_finish,
            dlsite_session_status,
            dlsite_logout,
            dlsite_library,
            dict_import,
            dict_lookup,
            dict_sources,
            dict_remove,
            update_media_duration,
            save_playback_state,
            get_segments,
            get_segment,
            update_segment,
            import_subtitles,
            export_subtitles,
            transcribe_media,
            provider_presets,
            provider_capabilities,
            list_providers,
            save_provider,
            delete_provider,
            test_provider_connection,
            refresh_provider_models,
            list_provider_models,
            resolve_capability,
            resolve_capability_targets,
            set_model_capabilities,
            list_glossary,
            save_glossary_term,
            delete_glossary_term,
            refine_transcript,
            list_refine_proposals,
            accept_refine_proposal,
            reject_refine_proposal,
            apply_alignment_result,
            translate_segments,
            voice::list_voice_profiles,
            voice::save_voice_profile,
            voice::delete_voice_profile,
            tts::synthesize_segment,
            tts::get_tts_asset,
            tts::set_segment_dub_skip,
            plan_dub,
            export_dub_mix,
            spatial::analyze_spatial,
            spatial::spatialize_segment,
            // PR plan #11: regenerate loop
            regenerate::regenerate_segment,
            regenerate::list_takes,
            regenerate::set_active_take,
            regenerate::acknowledge_pushed,
            regenerate::confirm_translation,
            regenerate::preview_segment_context,
            // PR #10: jobs
            jobs::list_jobs,
            jobs::cancel_job,
            jobs::retry_job
        ])
        .run(tauri::generate_context!())
        .expect("error while running YUZUKI");
}

#[cfg(test)]
mod sidecar_import_tests {
    use super::{collect_media_files, seed_sidecar_subtitles};
    use crate::db::MediaDb;

    #[test]
    fn real_folder_import_seeds_lrc_srt_vtt_sidecars_once() {
        let tmp = std::env::temp_dir();
        let root = tmp.join(format!("yuzuki-sidecar-import-{}", std::process::id()));
        let db_path = tmp.join(format!(
            "yuzuki-sidecar-import-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_file(&db_path);
        std::fs::create_dir_all(&root).unwrap();
        let files = [
            ("01.mp3", ""),
            (
                "01.mp3.lrc",
                "[ar:CV]\n[00:01.00]一行目\n[00:02.50]二行目\n[00:04.00]\n",
            ),
            ("02.mp3", ""),
            ("02.srt", "1\n00:00:01,000 --> 00:00:02,000\nこんにちは\n\n"),
            ("03.mp3", ""),
            (
                "03.vtt",
                "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nA\n\n00:00:03.000 --> 00:00:04.000\nB\n",
            ),
            ("04.mp3", ""),
            ("台本.txt", "script"),
        ];
        for (name, body) in files {
            std::fs::write(root.join(name), body).unwrap();
        }
        let mut db = MediaDb::open(&db_path).unwrap();
        let count = |db: &MediaDb, id: i64| -> i64 {
            db.connection()
                .query_row(
                    "SELECT COUNT(1) FROM segments WHERE media_id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap()
        };
        let mut seen = Vec::new();
        for file in collect_media_files(&root).unwrap() {
            let item = db.import_media(file.to_str().unwrap()).unwrap();
            let seeded = seed_sidecar_subtitles(&mut db, item.id, &file).unwrap();
            let again = seed_sidecar_subtitles(&mut db, item.id, &file).unwrap();
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            seen.push((name, seeded, again, count(&db, item.id)));
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&root);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
        assert_eq!(
            seen,
            [
                ("01.mp3".to_string(), true, false, 2),
                ("02.mp3".to_string(), true, false, 1),
                ("03.mp3".to_string(), true, false, 2),
                ("04.mp3".to_string(), false, false, 0),
            ]
        );
    }
}
