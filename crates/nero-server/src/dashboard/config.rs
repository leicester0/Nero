//! Configuration management endpoints.

use axum::extract::State;
use axum::Json;

use super::types::*;
use crate::{HttpError, HttpServerState};

fn private_unavailable() -> HttpError {
    HttpError {
        status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
        message: "Private selected-profile configuration unavailable".into(),
    }
}

/// GET /api/config — owner-authenticated saved configuration layers only.
/// Avoid reloading ambient .env/process values or reading arbitrary linked
/// files during a request. The active runtime can differ until reloaded.
pub async fn get_config(
    State(state): State<HttpServerState>,
) -> Result<Json<serde_json::Value>, HttpError> {
    let mut config = nero_config::GatewayConfig::default();
    for name in ["gateway.json", "config.yaml", "cli-config.yaml"] {
        let Some(bytes) = nero_config::private_file::read_private_file(&state.nero_home.join(name))
            .map_err(|_| private_unavailable())?
        else {
            continue;
        };
        let value: serde_yaml::Value =
            serde_yaml::from_slice(&bytes).map_err(|_| private_unavailable())?;
        if value.is_null() {
            continue;
        }
        let layer: nero_config::GatewayConfig =
            serde_yaml::from_value(value).map_err(|_| private_unavailable())?;
        config = nero_config::merge::merge_configs(&layer, &config);
    }
    Ok(Json(
        serde_json::to_value(config).map_err(|_| private_unavailable())?,
    ))
}

/// GET /api/config/defaults — return default config values.
pub async fn get_defaults(State(state): State<HttpServerState>) -> Json<serde_json::Value> {
    let _ = &state;
    let defaults = serde_json::to_value(nero_config::GatewayConfig::default()).unwrap_or_default();
    Json(defaults)
}

/// GET /api/config/schema — return config field schema for the form editor.
pub async fn get_schema(State(state): State<HttpServerState>) -> Json<serde_json::Value> {
    let _ = &state;
    // Build a basic schema from the GatewayConfig struct.
    // A full implementation would introspect the config fields.
    Json(serde_json::json!({
        "fields": {},
        "category_order": ["general", "agent", "terminal", "display", "security"]
    }))
}

/// PUT /api/config — update config from JSON.
pub async fn update_config(
    State(state): State<HttpServerState>,
    Json(body): Json<ConfigUpdate>,
) -> Result<Json<OkResponse>, HttpError> {
    let config_path = state.nero_home.join("config.yaml");
    let yaml = serde_yaml::to_string(&body.config).map_err(|e| HttpError {
        status: axum::http::StatusCode::BAD_REQUEST,
        message: format!("invalid config: {}", e),
    })?;
    nero_config::private_file::write_private_file(&config_path, yaml.as_bytes()).map_err(|e| {
        HttpError {
            status: axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            message: format!("failed to write config: {}", e),
        }
    })?;
    Ok(Json(OkResponse { ok: true }))
}

/// GET /api/config/raw — return raw YAML config.
pub async fn get_config_raw(
    State(state): State<HttpServerState>,
) -> Result<Json<serde_json::Value>, HttpError> {
    let config_path = state.nero_home.join("config.yaml");
    let bytes = nero_config::private_file::read_private_file(&config_path)
        .map_err(|_| private_unavailable())?
        .unwrap_or_default();
    let yaml = String::from_utf8(bytes).map_err(|_| private_unavailable())?;
    Ok(Json(serde_json::json!({ "yaml": yaml })))
}

/// PUT /api/config/raw — save raw YAML config.
pub async fn update_config_raw(
    State(state): State<HttpServerState>,
    Json(body): Json<RawConfigUpdate>,
) -> Result<Json<OkResponse>, HttpError> {
    // Validate YAML before saving
    let _: serde_yaml::Value = serde_yaml::from_str(&body.yaml_text).map_err(|e| HttpError {
        status: axum::http::StatusCode::BAD_REQUEST,
        message: format!("invalid YAML: {}", e),
    })?;

    let config_path = state.nero_home.join("config.yaml");
    nero_config::private_file::write_private_file(&config_path, body.yaml_text.as_bytes())
        .map_err(|e| HttpError {
            status: axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            message: format!("failed to write config: {}", e),
        })?;
    Ok(Json(OkResponse { ok: true }))
}

/// GET /api/model/info — return current model information.
pub async fn get_model_info(State(state): State<HttpServerState>) -> Json<ModelInfoResponse> {
    let model = state
        .config
        .model
        .clone()
        .unwrap_or_else(|| "openai:gpt-4o".to_string());
    let (provider, model_name) = model.split_once(':').unwrap_or(("openai", &model));

    Json(ModelInfoResponse {
        model: model_name.to_string(),
        provider: provider.to_string(),
        auto_context_length: 128000,
        config_context_length: 0,
        effective_context_length: 128000,
        capabilities: serde_json::json!({
            "supports_tools": true,
            "supports_vision": true,
            "context_window": 128000,
        }),
    })
}
