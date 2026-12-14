//! `yuzuki run` and `yuzuki job wait`: the whole dub in one command, built
//! only from registered operations (media.import / web_video.enqueue,
//! asr.run, translate.run, tts.synthesize, mix.export) and job.list polling.
//! No product logic lives here: every rule stays in the Desktop.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use yuzuki_client::{ClientError, ControlClient};

pub const STEPS: &[&str] = &["asr", "translate", "tts", "mix"];

pub struct RunOptions {
    pub input: String,
    pub to: Option<String>,
    pub language: Option<String>,
    pub asr_provider: Option<String>,
    pub asr_model: Option<String>,
    pub translate_provider: Option<String>,
    pub translate_model: Option<String>,
    pub voice_profile_id: Option<String>,
    pub steps: Vec<String>,
    pub output: Option<PathBuf>,
    pub dest_dir: Option<PathBuf>,
    pub force_asr: bool,
    pub timeout: Duration,
    pub poll: Duration,
    pub quiet: bool,
}

fn has(steps: &[String], step: &str) -> bool {
    steps.iter().any(|s| s == step)
}

fn is_url(input: &str) -> bool {
    let lower = input.trim().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

/// Checks the flags before anything is queued.
pub fn validate(opts: &RunOptions) -> Result<(), ClientError> {
    if opts.steps.is_empty() {
        return Err(ClientError::new("usage", "--steps is empty"));
    }
    for step in &opts.steps {
        if !STEPS.contains(&step.as_str()) {
            return Err(ClientError::new(
                "usage",
                format!("unknown step {step}; steps are {}", STEPS.join(",")),
            ));
        }
    }
    if has(&opts.steps, "translate") {
        let mut missing = Vec::new();
        if opts.to.is_none() {
            missing.push("--to <language>");
        }
        if opts.translate_provider.is_none() {
            missing.push("--translate-provider <id>");
        }
        if opts.translate_model.is_none() {
            missing.push("--translate-model <id>");
        }
        if !missing.is_empty() {
            return Err(ClientError::new(
                "invalid_input",
                format!(
                    "the translate step needs {} (yuzuki call provider.list --json lists providers)",
                    missing.join(", ")
                ),
            ));
        }
    }
    if !is_url(&opts.input) && !Path::new(&opts.input).exists() {
        return Err(ClientError::new(
            "not_found",
            format!("input does not exist: {}", opts.input),
        ));
    }
    Ok(())
}

struct Progress {
    quiet: bool,
    last: String,
}

impl Progress {
    fn say(&mut self, line: String) {
        if !self.quiet && line != self.last {
            eprintln!("{line}");
            self.last = line;
        }
    }
}

pub fn run(client: &ControlClient, opts: &RunOptions) -> Result<Value, ClientError> {
    validate(opts)?;
    let started = Instant::now();
    let deadline = started + opts.timeout;
    let mut progress = Progress {
        quiet: opts.quiet,
        last: String::new(),
    };
    let mut steps = Vec::new();

    // 1. Into the library.
    let media = if is_url(&opts.input) {
        let dest = opts
            .dest_dir
            .clone()
            .map(Ok)
            .unwrap_or_else(std::env::current_dir)
            .and_then(std::path::absolute)
            .map_err(|e| ClientError::new("invalid_input", format!("download folder: {e}")))?;
        progress.say(format!("[download] {}", opts.input));
        let queued = client.call(
            "web_video.enqueue",
            json!({ "url": opts.input.trim(), "dest_dir": dest.to_string_lossy() }),
        )?;
        let job_id = text(&queued, "job_id")?;
        let job = wait_jobs(
            client,
            std::slice::from_ref(&job_id),
            None,
            "web_video.download",
            deadline,
            opts.poll,
            &mut progress,
        )?
        .remove(0);
        let file = job
            .pointer("/output_json/files/0")
            .and_then(Value::as_str)
            .ok_or_else(|| ClientError::new("bad_response", "download finished without a file"))?
            .to_string();
        steps.push(
            json!({ "step": "download", "job_id": job_id, "status": "succeeded", "file": file }),
        );
        let listed = client.call("media.list", json!({}))?;
        listed
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item["path"].as_str() == Some(file.as_str()))
            })
            .cloned()
            .ok_or_else(|| {
                ClientError::new(
                    "not_found",
                    format!("downloaded file was not imported: {file}"),
                )
            })?
    } else {
        let path = std::path::absolute(&opts.input)
            .map_err(|e| ClientError::new("invalid_input", format!("{}: {e}", opts.input)))?;
        if path.is_dir() {
            return Err(ClientError::new(
                "invalid_input",
                "yuzuki run takes one file or link; for a folder use yuzuki media import-folder, then run each file",
            ));
        }
        let imported = client.call("media.import", json!({ "paths": [path.to_string_lossy()] }))?;
        imported
            .get(0)
            .cloned()
            .ok_or_else(|| ClientError::new("bad_response", "media.import returned no item"))?
    };
    let media_id = media["id"]
        .as_i64()
        .ok_or_else(|| ClientError::new("bad_response", "media item without id"))?;
    let media_path = media["path"].as_str().unwrap_or_default().to_string();
    progress.say(format!("[import] media {media_id}: {media_path}"));
    steps.push(json!({ "step": "import", "media_id": media_id, "path": media_path }));

    // 2. Transcript.
    if has(&opts.steps, "asr") {
        let existing = segments(client, media_id)?.len();
        if existing > 0 && !opts.force_asr {
            steps.push(json!({
                "step": "asr",
                "status": "skipped",
                "reason": format!("{existing} segments already present (sidecar subtitles or an earlier run); --force-asr redoes it"),
            }));
        } else {
            let provider = opts.asr_provider.as_deref().ok_or_else(|| {
                missing_provider(client, "the asr step needs --asr-provider <id>")
            })?;
            let job = client.call(
                "asr.run",
                object(&[
                    ("media_id", Some(json!(media_id))),
                    ("provider_id", Some(json!(provider))),
                    ("model_id", opts.asr_model.as_ref().map(|v| json!(v))),
                    ("language", opts.language.as_ref().map(|v| json!(v))),
                ]),
            )?;
            steps.push(finish(
                client,
                &job,
                "asr",
                deadline,
                opts.poll,
                &mut progress,
            )?);
        }
    }

    // 3. Translation.
    if has(&opts.steps, "translate") {
        let job = client.call(
            "translate.run",
            object(&[
                ("media_id", Some(json!(media_id))),
                ("provider_id", Some(json!(opts.translate_provider))),
                ("model_id", Some(json!(opts.translate_model))),
                ("target_language", Some(json!(opts.to))),
                ("source_language", opts.language.as_ref().map(|v| json!(v))),
            ]),
        )?;
        steps.push(finish(
            client,
            &job,
            "translate",
            deadline,
            opts.poll,
            &mut progress,
        )?);
    }

    // 4. One TTS job per translated segment; the Desktop's queue paces them.
    if has(&opts.steps, "tts") {
        let mut ids = Vec::new();
        for segment in segments(client, media_id)? {
            let translated = segment["translated_text"].as_str().unwrap_or_default();
            if translated.trim().is_empty() {
                continue;
            }
            let job = client.call(
                "tts.synthesize",
                object(&[
                    ("segment_id", Some(segment["id"].clone())),
                    ("expected_revision", Some(segment["revision"].clone())),
                    (
                        "voice_profile_id",
                        opts.voice_profile_id.as_ref().map(|v| json!(v)),
                    ),
                ]),
            )?;
            ids.push(text(&job, "id")?);
        }
        if ids.is_empty() {
            return Err(ClientError::new(
                "invalid_input",
                "no segment has a translation to synthesize; run the translate step first",
            ));
        }
        wait_jobs(
            client,
            &ids,
            Some(media_id),
            "tts",
            deadline,
            opts.poll,
            &mut progress,
        )?;
        steps.push(json!({ "step": "tts", "status": "succeeded", "jobs": ids.len() }));
    }

    // 5. Mix.
    let mut output = None;
    if has(&opts.steps, "mix") {
        let target = match &opts.output {
            Some(path) => std::path::absolute(path)
                .map_err(|e| ClientError::new("invalid_input", format!("--output: {e}")))?,
            None => default_output(&media_path, opts.to.as_deref()),
        };
        let job = client.call(
            "mix.export",
            json!({ "media_id": media_id, "output_path": target.to_string_lossy() }),
        )?;
        steps.push(finish(
            client,
            &job,
            "mix",
            deadline,
            opts.poll,
            &mut progress,
        )?);
        output = Some(target.display().to_string());
    }

    Ok(json!({
        "media_id": media_id,
        "media_path": media_path,
        "output": output,
        "steps": steps,
        "elapsed_ms": started.elapsed().as_millis() as u64,
    }))
}

/// <stem>.yuzuki.<lang>.wav next to the source.
fn default_output(media_path: &str, to: Option<&str>) -> PathBuf {
    let source = Path::new(media_path);
    let stem = source
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "yuzuki".into());
    let name = format!("{stem}.yuzuki.{}.wav", to.unwrap_or("mix"));
    source.with_file_name(name)
}

fn finish(
    client: &ControlClient,
    job: &Value,
    step: &str,
    deadline: Instant,
    poll: Duration,
    progress: &mut Progress,
) -> Result<Value, ClientError> {
    let id = text(job, "id")?;
    let kind = job["kind"].as_str().unwrap_or(step).to_string();
    let media_id = job["media_id"].as_i64();
    let done = wait_jobs(
        client,
        std::slice::from_ref(&id),
        media_id,
        &kind,
        deadline,
        poll,
        progress,
    )?
    .remove(0);
    Ok(
        json!({ "step": step, "job_id": id, "status": done["status"], "output": done["output_json"] }),
    )
}

fn segments(client: &ControlClient, media_id: i64) -> Result<Vec<Value>, ClientError> {
    Ok(client
        .call("segment.list", json!({ "media_id": media_id }))?
        .as_array()
        .cloned()
        .unwrap_or_default())
}

fn missing_provider(client: &ControlClient, message: &str) -> ClientError {
    let listed = client
        .call("provider.list", json!({}))
        .ok()
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|p| p["enabled"].as_bool().unwrap_or(true))
        .map(|p| {
            format!(
                "{} ({})",
                p["id"].as_str().unwrap_or("?"),
                p["kind"].as_str().unwrap_or("?")
            )
        })
        .collect::<Vec<_>>();
    ClientError::new(
        "invalid_input",
        format!(
            "{message}; enabled providers: {}",
            if listed.is_empty() {
                "none".into()
            } else {
                listed.join(", ")
            }
        ),
    )
}

fn text(value: &Value, key: &str) -> Result<String, ClientError> {
    value[key]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| ClientError::new("bad_response", format!("missing {key} in {value}")))
}

fn object(fields: &[(&str, Option<Value>)]) -> Value {
    Value::Object(
        fields
            .iter()
            .filter_map(|(key, value)| value.clone().map(|value| (key.to_string(), value)))
            .collect(),
    )
}

/// Polls job.list until every id is terminal. Succeeded jobs are returned in
/// id order; the first failure or cancellation ends the wait as an error.
fn wait_jobs(
    client: &ControlClient,
    ids: &[String],
    media_id: Option<i64>,
    kind: &str,
    deadline: Instant,
    poll: Duration,
    progress: &mut Progress,
) -> Result<Vec<Value>, ClientError> {
    let mut done: BTreeMap<String, Value> = BTreeMap::new();
    loop {
        let filter = object(&[
            ("media_id", media_id.map(|v| json!(v))),
            ("kind", Some(json!(kind))),
            ("limit", Some(json!(ids.len() as i64 + 200))),
        ]);
        let rows = client.call("job.list", json!({ "filter": filter }))?;
        let rows = rows.as_array().cloned().unwrap_or_default();
        let mut running = Vec::new();
        for id in ids {
            if done.contains_key(id) {
                continue;
            }
            let Some(row) = rows.iter().find(|row| row["id"].as_str() == Some(id)) else {
                return Err(ClientError::new(
                    "not_found",
                    format!("job {id} is not listed"),
                ));
            };
            match row["status"].as_str() {
                Some("succeeded") => {
                    done.insert(id.clone(), row.clone());
                }
                Some("failed") => {
                    return Err(ClientError::new(
                        "job_failed",
                        format!(
                            "{kind} job {id} failed: [{}] {}",
                            row["error_code"].as_str().unwrap_or("unknown"),
                            row["error_message"].as_str().unwrap_or("")
                        ),
                    ))
                }
                Some("cancelled") => {
                    return Err(ClientError::new(
                        "cancelled",
                        format!("{kind} job {id} was cancelled"),
                    ))
                }
                _ => running.push(row.clone()),
            }
        }
        if running.is_empty() {
            return Ok(ids.iter().filter_map(|id| done.remove(id)).collect());
        }
        let line = if ids.len() == 1 {
            let row = &running[0];
            let (d, t) = (
                row["progress_done"].as_i64().unwrap_or(0),
                row["progress_total"].as_i64().unwrap_or(0),
            );
            let pct = if t > 0 {
                format!(" {}%", d * 100 / t)
            } else {
                String::new()
            };
            format!(
                "[{kind}] {}{pct} {}",
                row["status"].as_str().unwrap_or("?"),
                row["stage"].as_str().unwrap_or("")
            )
        } else {
            format!("[{kind}] {}/{} done", ids.len() - running.len(), ids.len())
        };
        progress.say(line.trim_end().to_string());
        if Instant::now() >= deadline {
            return Err(ClientError::new(
                "timeout",
                format!("{kind} still running after the timeout; jobs keep running in YUZUKI (yuzuki job wait --id <id>)"),
            ));
        }
        std::thread::sleep(poll);
    }
}

/// `yuzuki job wait --id <id>`: the job row once it is terminal.
pub fn wait_one(
    client: &ControlClient,
    id: &str,
    timeout: Duration,
    quiet: bool,
) -> Result<Value, ClientError> {
    let rows = client.call("job.list", json!({ "filter": { "limit": 500 } }))?;
    let row = rows
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"].as_str() == Some(id)))
        .cloned()
        .ok_or_else(|| ClientError::new("not_found", format!("job {id} is not listed")))?;
    let kind = row["kind"].as_str().unwrap_or_default().to_string();
    let mut progress = Progress {
        quiet,
        last: String::new(),
    };
    let deadline = Instant::now() + timeout;
    wait_jobs(
        client,
        &[id.to_string()],
        row["media_id"].as_i64(),
        &kind,
        deadline,
        Duration::from_millis(1000),
        &mut progress,
    )
    .map(|mut rows| rows.remove(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(steps: &[&str]) -> RunOptions {
        RunOptions {
            input: "https://www.bilibili.com/video/BV1".into(),
            to: None,
            language: None,
            asr_provider: None,
            asr_model: None,
            translate_provider: None,
            translate_model: None,
            voice_profile_id: None,
            steps: steps.iter().map(|s| s.to_string()).collect(),
            output: None,
            dest_dir: None,
            force_asr: false,
            timeout: Duration::from_secs(1),
            poll: Duration::from_millis(10),
            quiet: true,
        }
    }

    #[test]
    fn translate_needs_language_provider_and_model() {
        let error = validate(&opts(&["asr", "translate"])).unwrap_err();
        assert_eq!(error.code, "invalid_input");
        assert!(error.message.contains("--to"));
        assert!(error.message.contains("--translate-model"));
        assert!(validate(&opts(&["asr"])).is_ok());
        assert_eq!(validate(&opts(&["dance"])).unwrap_err().code, "usage");
    }

    #[test]
    fn missing_local_input_is_not_found() {
        let mut o = opts(&["asr"]);
        o.input = "/definitely/not/here.wav".into();
        assert_eq!(validate(&o).unwrap_err().code, "not_found");
    }

    #[test]
    fn default_output_sits_next_to_the_source() {
        assert_eq!(
            default_output("/m/track 01.wav", Some("zh")),
            PathBuf::from("/m/track 01.yuzuki.zh.wav")
        );
        assert_eq!(
            default_output("/m/a.mp4", None),
            PathBuf::from("/m/a.yuzuki.mix.wav")
        );
    }
}
