use crate::error::DdcAgentError;
use crate::input::InputSource;
use crate::service::DdcService;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;
use tracing::info;

#[derive(Clone)]
pub struct AppState {
    pub service: Arc<DdcService>,
    pub auth_token: Option<String>,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
    code: &'static str,
}

pub struct ApiError(DdcAgentError);

impl From<DdcAgentError> for ApiError {
    fn from(err: DdcAgentError) -> Self {
        Self(err)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            DdcAgentError::NoDisplaysFound | DdcAgentError::DisplayNotFound(_) => {
                (StatusCode::NOT_FOUND, "display_not_found")
            }
            DdcAgentError::InvalidInputSource(_) | DdcAgentError::EmptyCycleList => {
                (StatusCode::BAD_REQUEST, "invalid_request")
            }
            DdcAgentError::InputUnavailable { .. } => {
                (StatusCode::SERVICE_UNAVAILABLE, "input_unavailable")
            }
            DdcAgentError::DdcError(_) => (StatusCode::BAD_GATEWAY, "ddc_error"),
            DdcAgentError::UnsupportedPlatform(_) => {
                (StatusCode::NOT_IMPLEMENTED, "unsupported_platform")
            }
            DdcAgentError::StateError(_) | DdcAgentError::Io(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
            }
        };

        (
            status,
            Json(ErrorBody {
                error: self.0.to_string(),
                code,
            }),
        )
            .into_response()
    }
}

#[derive(Debug, Deserialize)]
struct DisplayQuery {
    display: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SetInputRequest {
    input: String,
    #[serde(default)]
    display: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct CycleInputRequest {
    #[serde(default)]
    inputs: Option<Vec<String>>,
    #[serde(default)]
    display: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SetVcpRequest {
    value: u16,
}

#[derive(Debug, Serialize)]
struct HealthResponse {
    status: &'static str,
    version: &'static str,
}

#[derive(Debug, Serialize)]
struct VcpResponse {
    display: crate::ddc::DisplayInfo,
    vcp_code: u8,
    vcp_hex: String,
    current: u16,
    max: u16,
}

pub fn build_router(state: AppState) -> Router {
    let api_routes = Router::new()
        .route("/displays", get(list_displays))
        .route("/displays/{id}/input", get(get_display_input).post(set_display_input))
        .route("/displays/{id}/input/cycle", post(cycle_display_input))
        .route("/displays/{id}/vcp/{code}", get(get_display_vcp).post(set_display_vcp))
        .route("/input", get(get_default_input).post(set_default_input))
        .route("/input/cycle", post(cycle_default_input))
        .route("/state", get(get_state))
        .layer(middleware::from_fn_with_state(state.clone(), auth_middleware));

    Router::new()
        .route("/health", get(health))
        .nest("/api/v1", api_routes)
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        )
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn auth_middleware(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if let Some(ref expected) = state.auth_token {
        let provided = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .map(str::trim);

        if provided != Some(expected.as_str()) {
            return (
                StatusCode::UNAUTHORIZED,
                Json(ErrorBody {
                    error: "Missing or invalid Bearer token".into(),
                    code: "unauthorized",
                }),
            )
                .into_response();
        }
    }
    next.run(request).await
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
    })
}

async fn list_displays(
    State(state): State<AppState>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let svc = state.service.clone();
    let displays = tokio::task::spawn_blocking(move || svc.list_displays())
        .await
        .map_err(|e| DdcAgentError::DdcError(e.to_string()))??;
    Ok(Json(serde_json::json!({ "displays": displays })))
}

async fn get_default_input(
    State(state): State<AppState>,
    Query(query): Query<DisplayQuery>,
) -> std::result::Result<Json<crate::service::InputStatus>, ApiError> {
    let svc = state.service.clone();
    let status = tokio::task::spawn_blocking(move || svc.get_input(query.display.as_deref()))
        .await
        .map_err(|e| DdcAgentError::DdcError(e.to_string()))??;
    Ok(Json(status))
}

async fn get_display_input(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> std::result::Result<Json<crate::service::InputStatus>, ApiError> {
    let svc = state.service.clone();
    let status = tokio::task::spawn_blocking(move || svc.get_input(Some(&id)))
        .await
        .map_err(|e| DdcAgentError::DdcError(e.to_string()))??;
    Ok(Json(status))
}

async fn set_default_input(
    State(state): State<AppState>,
    Json(req): Json<SetInputRequest>,
) -> std::result::Result<Json<crate::service::InputStatus>, ApiError> {
    let input = InputSource::from_str(&req.input)?;
    let svc = state.service.clone();
    let status =
        tokio::task::spawn_blocking(move || svc.set_input(req.display.as_deref(), input))
            .await
            .map_err(|e| DdcAgentError::DdcError(e.to_string()))??;
    Ok(Json(status))
}

async fn set_display_input(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SetInputRequest>,
) -> std::result::Result<Json<crate::service::InputStatus>, ApiError> {
    let input = InputSource::from_str(&req.input)?;
    let svc = state.service.clone();
    let status = tokio::task::spawn_blocking(move || svc.set_input(Some(&id), input))
        .await
        .map_err(|e| DdcAgentError::DdcError(e.to_string()))??;
    Ok(Json(status))
}

async fn cycle_default_input(
    State(state): State<AppState>,
    body: Option<Json<CycleInputRequest>>,
) -> std::result::Result<Json<crate::service::CycleResult>, ApiError> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let parsed_inputs = parse_optional_inputs(req.inputs)?;
    let svc = state.service.clone();
    let res = tokio::task::spawn_blocking(move || {
        svc.cycle_input(req.display.as_deref(), parsed_inputs)
    })
    .await
    .map_err(|e| DdcAgentError::DdcError(e.to_string()))??;
    Ok(Json(res))
}

async fn cycle_display_input(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<CycleInputRequest>>,
) -> std::result::Result<Json<crate::service::CycleResult>, ApiError> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let parsed_inputs = parse_optional_inputs(req.inputs)?;
    let svc = state.service.clone();
    let res = tokio::task::spawn_blocking(move || svc.cycle_input(Some(&id), parsed_inputs))
        .await
        .map_err(|e| DdcAgentError::DdcError(e.to_string()))??;
    Ok(Json(res))
}

async fn get_display_vcp(
    State(state): State<AppState>,
    Path((id, code_str)): Path<(String, String)>,
) -> std::result::Result<Json<VcpResponse>, ApiError> {
    let code = parse_vcp_code(&code_str)?;
    let svc = state.service.clone();
    let (display, val) = tokio::task::spawn_blocking(move || svc.get_vcp(Some(&id), code))
        .await
        .map_err(|e| DdcAgentError::DdcError(e.to_string()))??;
    Ok(Json(VcpResponse {
        display,
        vcp_code: val.code,
        vcp_hex: format!("0x{:02X}", val.code),
        current: val.current,
        max: val.max,
    }))
}

async fn set_display_vcp(
    State(state): State<AppState>,
    Path((id, code_str)): Path<(String, String)>,
    Json(req): Json<SetVcpRequest>,
) -> std::result::Result<Json<serde_json::Value>, ApiError> {
    let code = parse_vcp_code(&code_str)?;
    let svc = state.service.clone();
    let display =
        tokio::task::spawn_blocking(move || svc.set_vcp(Some(&id), code, req.value))
            .await
            .map_err(|e| DdcAgentError::DdcError(e.to_string()))??;
    Ok(Json(serde_json::json!({
        "display": display,
        "vcp_code": code,
        "vcp_hex": format!("0x{:02X}", code),
        "value": req.value,
    })))
}

async fn get_state(
    State(state): State<AppState>,
) -> std::result::Result<Json<crate::state::PersistedState>, ApiError> {
    let svc = state.service.clone();
    let snapshot = tokio::task::spawn_blocking(move || svc.state_snapshot())
        .await
        .map_err(|e| DdcAgentError::DdcError(e.to_string()))??;
    Ok(Json(snapshot))
}

fn parse_optional_inputs(
    raw: Option<Vec<String>>,
) -> std::result::Result<Option<Vec<InputSource>>, DdcAgentError> {
    match raw {
        Some(list) => {
            let parsed: std::result::Result<Vec<InputSource>, _> =
                list.iter().map(|s| InputSource::from_str(s)).collect();
            Ok(Some(parsed?))
        }
        None => Ok(None),
    }
}

pub fn parse_vcp_code(s: &str) -> std::result::Result<u8, DdcAgentError> {
    let trimmed = s.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u8::from_str_radix(hex, 16)
            .map_err(|_| DdcAgentError::InvalidInputSource(format!("Invalid VCP code: {}", s)))
    } else {
        trimmed
            .parse::<u8>()
            .map_err(|_| DdcAgentError::InvalidInputSource(format!("Invalid VCP code: {}", s)))
    }
}

pub async fn run_server(
    service: Arc<DdcService>,
    addr: SocketAddr,
    auth_token: Option<String>,
) -> crate::error::Result<()> {
    let app = build_router(AppState {
        service,
        auth_token,
    });

    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!("ddc-agent HTTP server listening on http://{}", addr);

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("Shutdown signal received, stopping HTTP server");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddc::mock::MockDdcBackend;
    use crate::state::StateStore;
    use axum::body::Body;
    use axum::http::Method;
    use tempfile::tempdir;
    use tower::ServiceExt;

    fn test_app(token: Option<String>) -> Router {
        let dir = tempdir().unwrap();
        let state_path = dir.keep().join("state.json");
        let store = Arc::new(StateStore::new(state_path));
        let mock = Arc::new(MockDdcBackend::new_with_fallback_display());
        let service = Arc::new(DdcService::new(mock, store));
        build_router(AppState {
            service,
            auth_token: token,
        })
    }

    #[tokio::test]
    async fn test_http_input_switch_and_fallback() {
        let app = test_app(None);

        // Health check
        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // List displays
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/displays")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Set input on mock-2 (which fails DDC read)
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/displays/mock-2/input")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"input":"hdmi2"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Get input on mock-2 -> should return cached hdmi2!
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/displays/mock-2/input")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["input_name"], "hdmi2");
        assert_eq!(json["source"], "cached");
    }

    #[tokio::test]
    async fn test_http_bearer_auth() {
        let app = test_app(Some("secret-token".into()));

        // Without token -> 401
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/displays")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // With valid token -> 200
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/displays")
                    .header("authorization", "Bearer secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
}
