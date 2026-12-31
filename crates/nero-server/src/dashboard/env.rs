//! Environment variable (API key) management endpoints.

use axum::extract::State;
use axum::Json;
use std::collections::HashMap;

use super::types::*;
use crate::{HttpError, HttpServerState};

/// Known environment variables with metadata.
struct EnvVarMeta {
    description: &'static str,
    url: Option<&'static str>,
    category: &'static str,
    is_password: bool,
    tools: &'static [&'static str],
    advanced: bool,
}

fn known_env_vars() -> Vec<(&'static str, EnvVarMeta)> {
    vec![
        (
            "OPENAI_API_KEY",
            EnvVarMeta {
                description: "OpenAI API key for GPT models",
                url: Some("https://platform.openai.com/api-keys"),
                category: "provider",
                is_password: true,
                tools: &[],
                advanced: false,
            },
        ),
        (
            "ANTHROPIC_API_KEY",
            EnvVarMeta {
                description: "Anthropic API key for Claude models",
                url: Some("https://console.anthropic.com/settings/keys"),
                category: "provider",
                is_password: true,
                tools: &[],
                advanced: false,
            },
        ),
        (
            "OPENROUTER_API_KEY",
            EnvVarMeta {
                description: "OpenRouter API key for multi-model routing",
                url: Some("https://openrouter.ai/keys"),
                category: "provider",
                is_password: true,
                tools: &[],
                advanced: false,
            },
        ),
        (
            "DEEPSEEK_API_KEY",
            EnvVarMeta {
                description: "DeepSeek API key",
                url: Some("https://platform.deepseek.com/api_keys"),
                category: "provider",
                is_password: true,
                tools: &[],
                advanced: false,
            },
        ),
        (
            "DASHSCOPE_API_KEY",
            EnvVarMeta {
                description: "DashScope (Qwen) API key",
                url: Some("https://dashscope.console.aliyun.com/apiKey"),
                category: "provider",
                is_password: true,
                tools: &[],
                advanced: false,
            },
        ),
        (
            "KIMI_API_KEY",
            EnvVarMeta {
                description: "Kimi / Moonshot API key",
                url: Some("https://platform.moonshot.cn/console/api-keys"),
                category: "provider",
                is_password: true,
                tools: &[],
                advanced: false,
            },
        ),
        (
            "MINIMAX_API_KEY",
            EnvVarMeta {
                description: "MiniMax API key",
                url: Some(
                    "https://platform.minimaxi.com/user-center/basic-information/interface-key",
                ),
                category: "provider",
                is_password: true,
                tools: &[],
                advanced: false,
            },
        ),
        (
            "EXA_API_KEY",
            EnvVarMeta {
                description: "Exa search API key",
                url: Some("https://exa.ai"),
                category: "tool",
                is_password: true,
                tools: &["web_search"],
                advanced: false,
            },
        ),
        (
            "FIRECRAWL_API_KEY",
            EnvVarMeta {
                description: "Firecrawl web scraping API key",
                url: Some("https://firecrawl.dev"),
                category: "tool",
                is_password: true,
                tools: &["web_search", "web_extract"],
                advanced: false,
            },
        ),
        (
            "ELEVENLABS_API_KEY",
            EnvVarMeta {
                description: "ElevenLabs text-to-speech API key",
                url: Some("https://elevenlabs.io"),
                category: "tool",
                is_password: true,
                tools: &["tts"],
                advanced: true,
            },
        ),
    ]
}

fn redact(_value: &str) -> String {
    // No recognizable prefix/suffix, including non-ASCII values.
    "****".to_string()
}

fn parse_env(content: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('#') || !line.contains('=') {
            continue;
        }
        if let Some((key, val)) = line.split_once('=') {
            let val = val.trim().trim_matches('"').trim_matches('\'');
            if !val.is_empty() {
                map.insert(key.trim().to_string(), val.to_string());
            }
        }
    }
    map
}
fn read_env_file(nero_home: &std::path::Path) -> HashMap<String, String> {
    nero_config::private_file::read_private_file(&nero_home.join(".env"))
        .ok()
        .flatten()
        .and_then(|b| String::from_utf8(b).ok())
        .map(|text| parse_env(&text))
        .unwrap_or_default()
}
fn edit_env_file(
    nero_home: &std::path::Path,
    edit: impl FnOnce(&mut HashMap<String, String>),
) -> Result<(), HttpError> {
    nero_config::private_file::update_private_file(&nero_home.join(".env"), |old| {
        let text = String::from_utf8(old.unwrap_or_default()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Invalid credential file text",
            )
        })?;
        let mut vars = parse_env(&text);
        edit(&mut vars);
        let mut lines: Vec<_> = vars
            .into_iter()
            .map(|(key, val)| format!("{}=\"{}\"", key, val))
            .collect();
        lines.sort();
        Ok((Some((lines.join("\n") + "\n").into_bytes()), ()))
    })
    .map_err(|e| HttpError {
        status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
        message: format!("Could not update private .env: {e}"),
    })
}

/// GET /api/env
pub async fn get_env_vars(
    State(state): State<HttpServerState>,
) -> Json<HashMap<String, EnvVarInfo>> {
    let file_vars = read_env_file(&state.nero_home);
    let mut result = HashMap::new();

    for (key, meta) in known_env_vars() {
        let env_val = std::env::var(key)
            .ok()
            .or_else(|| file_vars.get(key).cloned());
        let is_set = env_val.is_some();
        let redacted_value = env_val.as_deref().map(redact);

        result.insert(
            key.to_string(),
            EnvVarInfo {
                is_set,
                redacted_value,
                description: meta.description.to_string(),
                url: meta.url.map(|s| s.to_string()),
                category: meta.category.to_string(),
                is_password: meta.is_password,
                tools: meta.tools.iter().map(|s| s.to_string()).collect(),
                advanced: meta.advanced,
            },
        );
    }

    Json(result)
}

/// PUT /api/env
pub async fn set_env_var(
    State(state): State<HttpServerState>,
    Json(body): Json<EnvVarUpdate>,
) -> Result<Json<OkResponse>, HttpError> {
    edit_env_file(&state.nero_home, |vars| {
        vars.insert(body.key.clone(), body.value.clone());
    })?;
    // Also set in current process
    std::env::set_var(&body.key, &body.value);
    Ok(Json(OkResponse { ok: true }))
}

/// DELETE /api/env
pub async fn delete_env_var(
    State(state): State<HttpServerState>,
    Json(body): Json<EnvVarDelete>,
) -> Result<Json<OkResponse>, HttpError> {
    edit_env_file(&state.nero_home, |vars| {
        vars.remove(&body.key);
    })?;
    std::env::remove_var(&body.key);
    Ok(Json(OkResponse { ok: true }))
}

/// POST /api/env/reveal
pub async fn reveal_env_var(
    State(state): State<HttpServerState>,
    Json(body): Json<EnvVarReveal>,
) -> Result<Json<serde_json::Value>, HttpError> {
    if !known_env_vars().iter().any(|(key, _)| *key == body.key) {
        return Err(HttpError {
            status: axum::http::StatusCode::BAD_REQUEST,
            message: "Unsupported credential reveal key".into(),
        });
    }
    // No ambient process environment lookup, including service bearer keys.
    // Decode only the selected profile's private regular .env; no raw errors.
    let unavailable = || HttpError {
        status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
        message: "Private selected-profile credential file unavailable".into(),
    };
    let bytes = nero_config::private_file::read_private_file(&state.nero_home.join(".env"))
        .map_err(|_| unavailable())?
        .unwrap_or_default();
    let text = String::from_utf8(bytes).map_err(|_| unavailable())?;
    let mut vars = parse_env(&text);
    let value = vars.remove(&body.key).ok_or_else(|| HttpError {
        status: axum::http::StatusCode::NOT_FOUND,
        message: "Credential is not stored in the selected profile".into(),
    })?;
    Ok(Json(serde_json::json!({"key":body.key,"value":value})))
}

#[cfg(all(test, unix))]
mod private_writer_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn edit_env_refuses_insecure_existing_without_loss_or_chmod() {
        let home = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = home.path().join(".env");
        edit_env_file(home.path(), |map| {
            map.insert("FIXTURE".into(), "synthetic".into());
        })
        .unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let before = std::fs::read(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(edit_env_file(home.path(), |map| {
            map.clear();
        })
        .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }
}
