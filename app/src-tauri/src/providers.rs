use keyring::Entry;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

pub const KEYRING_SERVICE: &str = "dev.tsubame.provider";

pub const CAPABILITY_VOCABULARY: &[&str] = &[
    "audio.segment",
    "speech.asr",
    "transcript.refine",
    "speech.align",
    "text.generate",
    "text.translate",
    "speech.tts",
    "speech.voice_clone",
    "audio.separate",
    "speaker.diarize",
    "audio.mix",
    "audio.spatialize",
    "embedding.text",
    "image.generate",
];

/// Built-in cloud voice. The runtime pack installs locally, but synthesis
/// sends sentence text to Microsoft's online Edge speech service. Opt-in:
/// never a default target, never installed or enabled without the user.
pub const EDGE_TTS_PROVIDER_ID: &str = "edge-tts";
/// Japanese-distilled Whisper (2 decoder layers); the faster-whisper default
/// when the source language is Japanese and no model was picked.
pub const JAPANESE_FASTER_WHISPER_MODEL: &str = "kotoba-whisper-v2.0";

/// Model a built-in local ASR provider runs when none was chosen: the
/// catalog's first entry, except Japanese on faster-whisper.
pub fn default_local_asr_model(
    provider_id: &str,
    language: Option<&str>,
    models: &[ModelDescriptor],
) -> String {
    let japanese = language
        .map(|tag| tag.trim().to_ascii_lowercase())
        .is_some_and(|tag| tag == "ja" || tag.starts_with("ja-") || tag.starts_with("ja_"));
    if provider_id == "local.faster-whisper"
        && japanese
        && models
            .iter()
            .any(|model| model.model_id == JAPANESE_FASTER_WHISPER_MODEL)
    {
        return JAPANESE_FASTER_WHISPER_MODEL.into();
    }
    models
        .first()
        .map(|model| model.model_id.clone())
        .unwrap_or_default()
}
pub const EDGE_TTS_KIND: &str = "edge-tts";
pub const EDGE_TTS_MODEL_ID: &str = "edge-tts";
/// Offline Chinese voice: Matcha-TTS (icefall zh-baker) + Vocos on
/// sherpa-onnx, ~140 MB, CPU, far faster than real time.
pub const MATCHA_TTS_PROVIDER_ID: &str = "local.matcha";
pub const MATCHA_TTS_KIND: &str = "sherpa-matcha";
pub const MATCHA_TTS_MODEL_ID: &str = "matcha-icefall-zh-baker";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub execution: String,
    pub system_managed: bool,
    pub availability: String,
    pub message: String,
    pub base_url: String,
    pub model_list_url: String,
    pub auth_mode: String,
    pub secret_ref: Option<String>,
    pub enabled: bool,
    pub last_refresh_at: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderInput {
    pub id: Option<String>,
    pub name: String,
    pub kind: String,
    pub execution: String,
    pub base_url: String,
    pub model_list_url: String,
    pub auth_mode: String,
    pub api_key: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelDescriptor {
    pub provider_id: String,
    pub model_id: String,
    pub display_name: String,
    pub owned_by: String,
    pub available: bool,
    pub discovered_capabilities: Vec<String>,
    pub manual_capabilities: Option<Vec<String>>,
    pub effective_capabilities: Vec<String>,
    pub capability_source: String,
    pub last_seen_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiscoveredModel {
    pub model_id: String,
    pub display_name: String,
    pub owned_by: String,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: &'static str,
    pub execution: &'static str,
    pub base_url: &'static str,
    pub model_list_url: &'static str,
    pub auth_mode: &'static str,
    pub note: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderTestResult {
    pub ok: bool,
    pub status: String,
    pub model_count: usize,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CapabilityTarget {
    pub provider_id: String,
    pub provider_name: String,
    pub provider_kind: String,
    pub execution: String,
    /// local (audio and text stay on the device) or cloud (text is sent
    /// to an online service). See data_flow().
    pub data_flow: String,
    pub system_managed: bool,
    pub provider_availability: String,
    pub provider_message: String,
    pub model_id: String,
    pub display_name: String,
    pub available: bool,
    pub effective_capabilities: Vec<String>,
}

pub fn presets() -> Vec<ProviderPreset> {
    vec![
        ProviderPreset {
            id: "openai",
            name: "OpenAI",
            kind: "openai-compatible",
            execution: "remote_api",
            base_url: "https://api.openai.com/v1",
            model_list_url: "https://api.openai.com/v1/models",
            auth_mode: "bearer",
            note: "Official OpenAI API.",
        },
        ProviderPreset {
            id: "alibaba-model-studio-sg",
            name: "Alibaba Model Studio · Singapore",
            kind: "openai-compatible",
            execution: "remote_api",
            base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
            model_list_url: "https://dashscope-intl.aliyuncs.com/api/v1/models",
            auth_mode: "bearer",
            note: "Editable defaults. Workspace-specific endpoints can be pasted over these values.",
        },
        ProviderPreset {
            id: "custom-openai-compatible",
            name: "Custom OpenAI-compatible",
            kind: "openai-compatible",
            execution: "remote_api",
            base_url: "",
            model_list_url: "",
            auth_mode: "bearer",
            note: "Use any compatible endpoint. Model discovery URL can differ from inference base URL.",
        },
        ProviderPreset {
            id: "lm-studio-local",
            name: "LM Studio · Local",
            kind: "openai-compatible",
            execution: "local_server",
            base_url: "http://127.0.0.1:1234/v1",
            model_list_url: "http://127.0.0.1:1234/v1/models",
            auth_mode: "none",
            note: "Local OpenAI-compatible server. Models remain on this machine.",
        },
        ProviderPreset {
            id: "local-openai-compatible",
            name: "Local OpenAI-compatible",
            kind: "openai-compatible",
            execution: "local_server",
            base_url: "",
            model_list_url: "",
            auth_mode: "none",
            note: "Any localhost/LAN OpenAI-compatible server such as Ollama or llama.cpp server.",
        },
        ProviderPreset {
            id: "anthropic",
            name: "Anthropic",
            kind: "anthropic",
            execution: "remote_api",
            base_url: concat!("https", "://", "api.anthropic", ".com/v1"),
            model_list_url: concat!("https", "://", "api.anthropic", ".com/v1/models"),
            auth_mode: "bearer",
            note: "Anthropic Messages API; the key is sent as x-api-key. Also fits Anthropic-compatible gateways.",
        },
    ]
}

pub fn builtin_local_providers() -> Vec<ProviderConfig> {
    use std::env;

    // Active runtime.faster-whisper pack, or the reported developer override.
    let faster_ready = crate::runtime::resolve_faster_whisper_python().is_ok();
    // Active runtime.funasr pack, or the TSUBAME_FUNASR_PYTHON override.
    let funasr_ready = crate::runtime::resolve_funasr_python().is_ok();
    // Active runtime.edge-tts pack, or the TSUBAME_EDGE_TTS_PYTHON override.
    let edge_ready = crate::runtime::resolve_edge_tts_python().is_ok();
    // No published pack yet: ready only with the developer overrides.
    let matcha_ready = crate::runtime::resolve_matcha_tts().is_ok();
    let apple_supported = cfg!(target_os = "macos");
    let apple_ready = apple_supported && env::var("TSUBAME_APPLE_SPEECH_HELPER").is_ok();

    vec![
        make_builtin_provider(
            "local.faster-whisper",
            "Faster-Whisper",
            "faster-whisper",
            "local_runtime",
            faster_ready,
            if faster_ready {
                "Local Faster-Whisper runtime is ready."
            } else {
                "Runtime/model pack is not installed yet."
            },
        ),
        make_builtin_provider(
            "local.sensevoice",
            "SenseVoice / FunASR",
            "funasr-sensevoice",
            "local_runtime",
            funasr_ready,
            if funasr_ready {
                "Local SenseVoice/FunASR runtime is ready."
            } else {
                "Runtime/model pack is not installed yet."
            },
        ),
        ProviderConfig {
            id: "local.apple-speech".into(),
            name: "Apple Speech".into(),
            kind: "apple-speech".into(),
            execution: "native_os".into(),
            system_managed: true,
            availability: if !apple_supported {
                "unsupported-platform"
            } else if apple_ready {
                "ready"
            } else {
                "runtime-required"
            }
            .into(),
            message: if !apple_supported {
                "Apple SpeechAnalyzer is only available on supported Apple platforms."
            } else if apple_ready {
                "Apple SpeechAnalyzer helper is ready."
            } else {
                "Native helper/runtime pack is not installed yet."
            }
            .into(),
            base_url: String::new(),
            model_list_url: String::new(),
            auth_mode: "none".into(),
            secret_ref: None,
            enabled: true,
            last_refresh_at: None,
            last_error: None,
        },
        make_builtin_provider(
            EDGE_TTS_PROVIDER_ID,
            "Edge TTS (online)",
            EDGE_TTS_KIND,
            "local_runtime",
            edge_ready,
            if edge_ready {
                "Cloud voice: sentence text is sent to Microsoft's online Edge speech service (internet required)."
            } else {
                "Cloud voice, opt-in: install its runtime pack to use it. Sentence text is sent to Microsoft's online Edge speech service (internet required)."
            },
        ),
        make_builtin_provider(
            MATCHA_TTS_PROVIDER_ID,
            "Matcha TTS (offline Chinese)",
            MATCHA_TTS_KIND,
            "local_runtime",
            matcha_ready,
            if matcha_ready {
                "Offline Chinese voice (one female speaker); nothing leaves this device."
            } else {
                "Offline Chinese voice; its runtime pack is not published yet (developers: set TSUBAME_MATCHA_PYTHON and TSUBAME_MATCHA_MODEL_DIR)."
            },
        ),
    ]
}

fn make_builtin_provider(
    id: &str,
    name: &str,
    kind: &str,
    execution: &str,
    ready: bool,
    message: &str,
) -> ProviderConfig {
    ProviderConfig {
        id: id.into(),
        name: name.into(),
        kind: kind.into(),
        execution: execution.into(),
        system_managed: true,
        availability: if ready { "ready" } else { "runtime-required" }.into(),
        message: message.into(),
        base_url: String::new(),
        model_list_url: String::new(),
        auth_mode: "none".into(),
        secret_ref: None,
        enabled: true,
        last_refresh_at: None,
        last_error: None,
    }
}

pub fn builtin_provider(provider_id: &str) -> Option<ProviderConfig> {
    builtin_local_providers()
        .into_iter()
        .find(|provider| provider.id == provider_id)
}

pub fn builtin_provider_models(provider_id: &str) -> Vec<ModelDescriptor> {
    let provider = builtin_provider(provider_id);
    let ready = provider
        .as_ref()
        .is_some_and(|provider| provider.availability == "ready");
    let model_ids: Vec<(&str, &str)> = match provider_id {
        "local.faster-whisper" => vec![
            ("large-v3-turbo", "Whisper Large v3 Turbo (recommended)"),
            ("large-v3", "Whisper Large v3"),
            ("medium", "Whisper Medium"),
            ("small", "Whisper Small"),
            (
                JAPANESE_FASTER_WHISPER_MODEL,
                "Kotoba Whisper v2.0 (Japanese, default for ja)",
            ),
        ],
        "local.sensevoice" => vec![("iic/SenseVoiceSmall", "SenseVoice Small")],
        "local.apple-speech" => vec![("speech-transcriber", "Apple SpeechTranscriber")],
        EDGE_TTS_PROVIDER_ID => vec![(EDGE_TTS_MODEL_ID, "Microsoft Edge online voices")],
        MATCHA_TTS_PROVIDER_ID => vec![(MATCHA_TTS_MODEL_ID, "Matcha zh-baker + Vocos (Chinese)")],
        _ => vec![],
    };
    let (capability, owned_by) = match provider_id {
        EDGE_TTS_PROVIDER_ID => ("speech.tts", "microsoft"),
        MATCHA_TTS_PROVIDER_ID => ("speech.tts", "local"),
        _ => ("speech.asr", "local"),
    };

    model_ids
        .into_iter()
        .map(|(model_id, display_name)| ModelDescriptor {
            provider_id: provider_id.into(),
            model_id: model_id.into(),
            display_name: display_name.into(),
            owned_by: owned_by.into(),
            available: ready,
            discovered_capabilities: vec![capability.into()],
            manual_capabilities: None,
            effective_capabilities: vec![capability.into()],
            capability_source: "catalog".into(),
            last_seen_at: None,
        })
        .collect()
}

/// Where a Provider's data goes: cloud for remote APIs and the Edge cloud
/// voice (its runtime is local, its synthesis is not), else local.
pub fn data_flow(provider: &ProviderConfig) -> &'static str {
    if provider.execution == "remote_api" || provider.kind == EDGE_TTS_KIND {
        "cloud"
    } else {
        "local"
    }
}

pub fn provider_target(provider: &ProviderConfig, model: &ModelDescriptor) -> CapabilityTarget {
    CapabilityTarget {
        provider_id: provider.id.clone(),
        provider_name: provider.name.clone(),
        provider_kind: provider.kind.clone(),
        execution: provider.execution.clone(),
        data_flow: data_flow(provider).into(),
        system_managed: provider.system_managed,
        provider_availability: provider.availability.clone(),
        provider_message: provider.message.clone(),
        model_id: model.model_id.clone(),
        display_name: model.display_name.clone(),
        available: model.available,
        effective_capabilities: model.effective_capabilities.clone(),
    }
}

pub fn secret_ref(provider_id: &str) -> String {
    format!("tsubame/provider/{provider_id}/api-key")
}

pub fn store_secret(reference: &str, secret: &str) -> Result<(), String> {
    let entry = Entry::new(KEYRING_SERVICE, reference).map_err(|e| e.to_string())?;
    entry.set_password(secret).map_err(|e| e.to_string())
}

pub fn read_secret(reference: &str) -> Result<String, String> {
    let entry = Entry::new(KEYRING_SERVICE, reference).map_err(|e| e.to_string())?;
    entry.get_password().map_err(|e| e.to_string())
}

pub fn delete_secret(reference: &str) {
    if let Ok(entry) = Entry::new(KEYRING_SERVICE, reference) {
        let _ = entry.delete_credential();
    }
}

pub fn normalize_capabilities(values: &[String]) -> Vec<String> {
    let mut normalized = values
        .iter()
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| CAPABILITY_VOCABULARY.contains(&value.as_str()))
        .collect::<Vec<_>>();
    normalized.sort();
    normalized.dedup();
    normalized
}

pub fn resolve_capabilities(
    discovered: &[String],
    manual: Option<&Vec<String>>,
) -> (Vec<String>, String) {
    if let Some(manual) = manual {
        return (normalize_capabilities(manual), "manual".to_string());
    }

    let normalized = normalize_capabilities(discovered);
    if normalized.is_empty() {
        (Vec::new(), "unknown".to_string())
    } else {
        (normalized, "catalog".to_string())
    }
}

pub fn catalog_capabilities(model_id: &str) -> Vec<String> {
    let id = model_id.to_ascii_lowercase();

    if id.contains("transcrib") || id.contains("whisper") {
        return vec!["speech.asr".into()];
    }
    if id.contains("tts") || id.contains("text-to-speech") {
        return vec!["speech.tts".into()];
    }
    if id.contains("embed") {
        return vec!["embedding.text".into()];
    }
    if id.contains("image") || id.contains("dall-e") {
        return vec!["image.generate".into()];
    }

    if ["gpt", "qwen", "deepseek", "glm", "kimi", "claude", "gemini"]
        .iter()
        .any(|prefix| id.contains(prefix))
    {
        return vec![
            "text.generate".into(),
            "text.translate".into(),
            "transcript.refine".into(),
        ];
    }

    Vec::new()
}

fn derive_model_list_url(provider: &ProviderConfig) -> Result<String, String> {
    let explicit = provider.model_list_url.trim();
    if !explicit.is_empty() {
        return Ok(explicit.to_string());
    }

    let base = provider.base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("provider model discovery URL is empty".into());
    }
    Ok(format!("{base}/models"))
}

/// Refuses to send a bearer API key over cleartext http unless the host is
/// loopback (127.0.0.1, ::1, localhost). Applies to both endpoint URLs.
pub fn validate_transport(
    base_url: &str,
    model_list_url: &str,
    auth_mode: &str,
) -> Result<(), String> {
    if auth_mode != "bearer" {
        return Ok(());
    }
    for (label, url) in [("base_url", base_url), ("model_list_url", model_list_url)] {
        let url = url.trim();
        if url.is_empty() {
            continue;
        }
        let parsed = reqwest::Url::parse(url)
            .map_err(|e| format!("provider {label} is not a valid URL: {e}"))?;
        match parsed.scheme() {
            "https" => {}
            "http" if crate::tts::is_loopback_url(url) => {}
            "http" => {
                return Err(format!(
                    "provider {label} uses plain http with API-key auth; use https or a loopback host (127.0.0.1, ::1, localhost)"
                ))
            }
            other => return Err(format!("provider {label} has unsupported URL scheme '{other}'")),
        }
    }
    Ok(())
}

fn model_array(value: &Value) -> Option<&Vec<Value>> {
    if let Some(data) = value.get("data").and_then(Value::as_array) {
        return Some(data);
    }
    if let Some(models) = value.get("models").and_then(Value::as_array) {
        return Some(models);
    }
    if let Some(models) = value
        .get("output")
        .and_then(|output| output.get("models"))
        .and_then(Value::as_array)
    {
        return Some(models);
    }
    if let Some(models) = value
        .get("result")
        .and_then(|result| result.get("models"))
        .and_then(Value::as_array)
    {
        return Some(models);
    }
    value.as_array()
}

fn string_field(value: &Value, names: &[&str]) -> Option<String> {
    for name in names {
        if let Some(value) = value.get(*name).and_then(Value::as_str) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn advertised_capabilities(value: &Value) -> Vec<String> {
    let mut values = Vec::new();

    for key in ["capabilities", "capability", "abilities"] {
        if let Some(array) = value.get(key).and_then(Value::as_array) {
            for item in array {
                if let Some(item) = item.as_str() {
                    values.push(item.to_string());
                }
            }
        }
    }

    normalize_capabilities(&values)
}

pub fn parse_model_response(value: &Value) -> Result<Vec<DiscoveredModel>, String> {
    let array = model_array(value)
        .ok_or_else(|| "model list response contains no model array".to_string())?;
    let mut models = Vec::new();

    for item in array {
        let Some(model_id) = string_field(
            item,
            &[
                "id",
                "model_id",
                "modelId",
                "model_name",
                "modelName",
                "name",
            ],
        ) else {
            continue;
        };

        let display_name = string_field(item, &["display_name", "displayName", "name"])
            .unwrap_or_else(|| model_id.clone());
        let owned_by =
            string_field(item, &["owned_by", "ownedBy", "provider", "vendor"]).unwrap_or_default();

        let mut capabilities = advertised_capabilities(item);
        if capabilities.is_empty() {
            capabilities = catalog_capabilities(&model_id);
        }

        models.push(DiscoveredModel {
            model_id,
            display_name,
            owned_by,
            capabilities,
        });
    }

    models.sort_by(|a, b| a.model_id.cmp(&b.model_id));
    models.dedup_by(|a, b| a.model_id == b.model_id);

    if models.is_empty() {
        return Err("model discovery returned no identifiable model IDs".into());
    }

    Ok(models)
}

fn client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent(concat!("YUZUKI/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

async fn model_request(
    provider: &ProviderConfig,
    secret: Option<&str>,
) -> Result<(StatusCode, Value), String> {
    validate_transport(
        &provider.base_url,
        &provider.model_list_url,
        &provider.auth_mode,
    )?;
    let url = derive_model_list_url(provider)?;
    let mut request = client()?.get(url);

    let anthropic = provider.kind == "anthropic";
    if anthropic {
        request = request.header("anthropic-version", "2023-06-01");
    }
    match provider.auth_mode.as_str() {
        "none" => {}
        "bearer" => {
            let secret = secret.ok_or_else(|| "provider API key is not configured".to_string())?;
            request = if anthropic {
                request.header("x-api-key", secret)
            } else {
                request.bearer_auth(secret)
            };
        }
        other => return Err(format!("unsupported provider auth mode: {other}")),
    }

    let response = request.send().await.map_err(|e| e.to_string())?;
    let status = response.status();
    let body = response.text().await.map_err(|e| e.to_string())?;

    if !status.is_success() {
        return Err(format!("provider returned HTTP {status}"));
    }

    let value = serde_json::from_str::<Value>(&body)
        .map_err(|e| format!("provider returned invalid JSON: {e}"))?;
    Ok((status, value))
}

pub async fn discover_models(
    provider: &ProviderConfig,
    secret: Option<&str>,
) -> Result<Vec<DiscoveredModel>, String> {
    let (_, value) = model_request(provider, secret).await?;
    parse_model_response(&value)
}

pub async fn test_provider(provider: &ProviderConfig, secret: Option<&str>) -> ProviderTestResult {
    match model_request(provider, secret).await {
        Ok((status, value)) => match parse_model_response(&value) {
            Ok(models) => ProviderTestResult {
                ok: true,
                status: status.as_u16().to_string(),
                model_count: models.len(),
                message: format!(
                    "Connected. {} models are visible to this credential.",
                    models.len()
                ),
            },
            Err(error) => ProviderTestResult {
                ok: false,
                status: status.as_u16().to_string(),
                model_count: 0,
                message: error,
            },
        },
        Err(error) => ProviderTestResult {
            ok: false,
            status: "error".into(),
            model_count: 0,
            message: error,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HTTP: &str = "http:";
    const HTTPS: &str = "https:";

    #[test]
    fn bearer_over_loopback_http_is_allowed() {
        for host in ["127.0.0.1:1234", "localhost:1234", "[::1]:1234"] {
            let url = format!("{HTTP}//{host}/v1");
            assert!(validate_transport(&url, "", "bearer").is_ok(), "{url}");
        }
    }

    #[test]
    fn bearer_over_remote_http_is_rejected() {
        let remote = format!("{HTTP}//models.example.test/v1");
        let error = validate_transport(&remote, "", "bearer").unwrap_err();
        assert!(error.contains("plain http"), "{error}");
        let secure = format!("{HTTPS}//models.example.test/v1");
        assert!(validate_transport(&secure, &format!("{remote}/models"), "bearer").is_err());
    }

    #[test]
    fn bearer_over_https_is_allowed() {
        let secure = format!("{HTTPS}//models.example.test/v1");
        assert!(validate_transport(&secure, &format!("{secure}/models"), "bearer").is_ok());
    }

    #[test]
    fn unauthenticated_remote_http_is_allowed() {
        let lan = format!("{HTTP}//10.0.0.5:8000/v1");
        assert!(validate_transport(&lan, "", "none").is_ok());
    }

    #[test]
    fn parses_openai_model_list() {
        let response = json!({
            "object": "list",
            "data": [
                {"id": "gpt-example", "owned_by": "example"},
                {"id": "whisper-example", "owned_by": "example"}
            ]
        });

        let models = parse_model_response(&response).unwrap();
        assert_eq!(models.len(), 2);
        assert!(models[0]
            .capabilities
            .contains(&"text.generate".to_string()));
        assert!(models[1].capabilities.contains(&"speech.asr".to_string()));
    }

    #[test]
    fn parses_nested_model_studio_shape() {
        let response = json!({
            "output": {
                "models": [
                    {"model_name": "qwen-example", "provider": "Alibaba"}
                ]
            }
        });

        let models = parse_model_response(&response).unwrap();
        assert_eq!(models[0].model_id, "qwen-example");
        assert!(models[0]
            .capabilities
            .contains(&"text.translate".to_string()));
    }

    #[test]
    fn manual_capabilities_replace_catalog_metadata() {
        let discovered = vec!["text.generate".into(), "text.translate".into()];
        let manual = vec!["speech.asr".into(), "not-a-capability".into()];
        let (resolved, source) = resolve_capabilities(&discovered, Some(&manual));
        assert_eq!(resolved, vec!["speech.asr"]);
        assert_eq!(source, "manual");
    }

    #[test]
    fn builtin_asr_runtimes_are_providers() {
        let providers = builtin_local_providers();
        let faster = providers
            .iter()
            .find(|provider| provider.id == "local.faster-whisper")
            .unwrap();
        assert!(faster.system_managed);
        assert_eq!(faster.execution, "local_runtime");
        assert_eq!(faster.kind, "faster-whisper");

        let apple = providers
            .iter()
            .find(|provider| provider.id == "local.apple-speech")
            .unwrap();
        assert!(apple.system_managed);
        assert_eq!(apple.execution, "native_os");
    }

    #[test]
    fn builtin_local_models_resolve_capabilities() {
        let models = builtin_provider_models("local.faster-whisper");
        assert!(models.iter().any(|model| model.model_id == "large-v3"));
        assert!(models.iter().all(|model| model
            .effective_capabilities
            .contains(&"speech.asr".to_string())));
    }

    #[test]
    fn japanese_defaults_to_kotoba_on_faster_whisper() {
        let models = builtin_provider_models("local.faster-whisper");
        let pick = |lang| default_local_asr_model("local.faster-whisper", lang, &models);
        assert_eq!(pick(Some("ja")), JAPANESE_FASTER_WHISPER_MODEL);
        assert_eq!(pick(Some("ja-JP")), JAPANESE_FASTER_WHISPER_MODEL);
        assert_eq!(pick(Some("zh")), "large-v3-turbo");
        assert_eq!(pick(None), "large-v3-turbo");
        let sense = builtin_provider_models("local.sensevoice");
        assert_eq!(
            default_local_asr_model("local.sensevoice", Some("ja"), &sense),
            "iic/SenseVoiceSmall"
        );
    }

    #[test]
    fn edge_tts_is_an_opt_in_cloud_tts_provider() {
        let edge = builtin_local_providers()
            .into_iter()
            .find(|provider| provider.id == EDGE_TTS_PROVIDER_ID)
            .unwrap();
        assert!(edge.system_managed);
        assert_eq!(edge.kind, EDGE_TTS_KIND);
        assert_eq!(data_flow(&edge), "cloud");
        assert!(edge.message.contains("Microsoft"));
        let models = builtin_provider_models(EDGE_TTS_PROVIDER_ID);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].effective_capabilities, vec!["speech.tts"]);
        // Never offered as an ASR target, and ASR runtimes stay local.
        for provider in builtin_local_providers() {
            let asr = builtin_provider_models(&provider.id).iter().any(|model| {
                model
                    .effective_capabilities
                    .contains(&"speech.asr".to_string())
            });
            let tts =
                [EDGE_TTS_PROVIDER_ID, MATCHA_TTS_PROVIDER_ID].contains(&provider.id.as_str());
            assert_eq!(asr, !tts, "{}", provider.id);
            if provider.id != EDGE_TTS_PROVIDER_ID {
                assert_eq!(data_flow(&provider), "local", "{}", provider.id);
            }
        }
        let target = provider_target(&edge, &models[0]);
        assert_eq!(target.data_flow, "cloud");
    }

    #[test]
    fn matcha_is_a_local_tts_provider() {
        let matcha = builtin_provider(MATCHA_TTS_PROVIDER_ID).unwrap();
        assert_eq!(matcha.kind, MATCHA_TTS_KIND);
        assert_eq!(data_flow(&matcha), "local");
        let models = builtin_provider_models(MATCHA_TTS_PROVIDER_ID);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].effective_capabilities, vec!["speech.tts"]);
    }

    #[test]
    fn local_server_preset_uses_same_provider_contract() {
        let lm_studio = presets()
            .into_iter()
            .find(|preset| preset.id == "lm-studio-local")
            .unwrap();
        assert_eq!(lm_studio.execution, "local_server");
        assert_eq!(lm_studio.kind, "openai-compatible");
        assert_eq!(lm_studio.auth_mode, "none");
    }
}
