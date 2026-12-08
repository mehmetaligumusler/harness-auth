//! Axum HTTP proxy server + loopback control panel server + ZCodeEngine lifecycle.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use bytes::Bytes;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, Mutex, RwLock};

use crate::credstore;
use crate::paths::Paths;
use crate::yamlpatch;

use super::config::{
    advertised_models, load_config, ConfigReloader, EngineConfig,
};
use super::highspeed::{
    apply_highspeed_card_headers, rewrite_body_model, HighspeedAuth, HighspeedManager,
};
use super::identity::{
    build_anthropic_metadata_user_id, build_llm_identity_headers, build_zcode_trace_headers,
};
use super::oauth::Credential;
use super::plan_auto::{
    is_start_plan_json_rejection, should_fallback_plan, PlanAutoManager,
};
use super::quota::collect_quota_snapshot;
use super::routing::EndpointRoutingService;
use super::signing::{ClientSigningManager, SigningCredential};
use super::transform::{
    anthropic_to_openai_response, openai_to_anthropic_request, reassemble_anthropic_sse,
    transform_anthropic_request_body, AnthropicSseToOpenAiState,
};

const STARTPLAN_ANTHROPIC_URL: &str =
    "https://zcode.z.ai/api/v1/zcode-plan/anthropic/v1/messages";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const ANTHROPIC_SDK_UA: &str = "ai-sdk/anthropic/3.0.81";

pub struct LogBuffer {
    lines: VecDeque<String>,
    capacity: usize,
    next_seq: i64,
}

impl LogBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            lines: VecDeque::with_capacity(capacity),
            capacity,
            next_seq: 0,
        }
    }

    pub fn push(&mut self, line: impl Into<String>) {
        if self.lines.len() >= self.capacity {
            self.lines.pop_front();
        }
        self.lines.push_back(line.into());
        self.next_seq += 1;
    }

    pub fn since(&self, since: i64) -> (i64, Vec<String>) {
        let len = self.lines.len() as i64;
        let base_seq = (self.next_seq - len).max(0);
        let want_start = since.max(base_seq);
        let offset = (want_start - base_seq) as usize;
        if offset >= self.lines.len() {
            return (self.next_seq, Vec::new());
        }
        let slice: Vec<String> = self.lines.iter().skip(offset).cloned().collect();
        (self.next_seq, slice)
    }
}

struct EngineRuntime {
    runtime: tokio::runtime::Runtime,
}

pub struct ZCodeEngine {
    inner: Arc<EngineInner>,
    _rt: EngineRuntime,
}

pub struct EngineInner {
    pub paths: Paths,
    pub secret: String,
    pub panel_token: String,
    pub client: reqwest::Client,
    pub config: RwLock<EngineConfig>,
    pub reloader: Mutex<ConfigReloader>,
    pub routing: RwLock<Option<Arc<EndpointRoutingService>>>,
    pub signing: RwLock<Option<Arc<ClientSigningManager>>>,
    pub highspeed: RwLock<Option<Arc<HighspeedManager>>>,
    pub plan_auto: PlanAutoManager,
    pub log_buffer: Mutex<LogBuffer>,
    pub proxy_port: Mutex<u16>,
    pub panel_port: u16,
    proxy_shutdown_tx: Mutex<Option<oneshot::Sender<()>>>,
    panel_shutdown_tx: Mutex<Option<oneshot::Sender<()>>>,
}

fn ct_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    ab.len() == bb.len() && ab.ct_eq(bb).into()
}

impl EngineInner {
    fn log(&self, line: impl Into<String>) {
        let msg = line.into();
        if let Ok(mut buf) = self.log_buffer.try_lock() {
            buf.push(msg);
        }
    }

    fn append_error_log(&self, status: u16, model: &str, detail: &str) {
        let path = self.paths.proxy_errors_log();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let entry = json!({
            "ts": chrono::Utc::now().to_rfc3339(),
            "status": status,
            "model": model,
            "message": detail.chars().take(500).collect::<String>(),
        });
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(f, "{entry}");
        }
    }

    async fn refresh_config_if_changed(&self) -> EngineConfig {
        let reloaded = {
            let mut rel = self.reloader.lock().await;
            rel.maybe_reload()
        };
        if let Some(next) = reloaded {
            self.apply_new_config(next.clone()).await;
            return next;
        }
        self.config.read().await.clone()
    }

    async fn apply_new_config(&self, cfg: EngineConfig) {
        {
            let mut w = self.config.write().await;
            *w = cfg.clone();
        }
        {
            let mut r = self.routing.write().await;
            *r = if cfg.endpoint_routing.enabled {
                Some(Arc::new(EndpointRoutingService::new(
                    &cfg.endpoint_routing.origin,
                    cfg.identity.clone(),
                    self.client.clone(),
                )))
            } else {
                None
            };
        }
        {
            let mut s = self.signing.write().await;
            if cfg.client_signing.enabled && s.is_none() {
                *s = Some(Arc::new(ClientSigningManager::new(self.client.clone())));
            } else if !cfg.client_signing.enabled {
                *s = None;
            }
        }
        {
            let mut h = self.highspeed.write().await;
            if let Some(old) = h.take() {
                old.stop().await;
            }
            if cfg.highspeed.enabled {
                *h = Some(HighspeedManager::new(
                    &cfg.highspeed.origin,
                    cfg.highspeed.models.clone(),
                    cfg.identity.device_mid.clone(),
                    self.client.clone(),
                ));
            }
        }
    }

    fn load_credential(&self) -> Result<Credential, String> {
        let val = credstore::read_credential(&self.paths.proxy_store_dir(), &self.secret)?
            .ok_or_else(|| "not logged in".to_string())?;
        serde_json::from_value::<Credential>(val)
            .map_err(|e| format!("credential çözümlenemedi: {e}"))
    }

    pub async fn start_proxy_listener(self: &Arc<Self>) -> Result<u16, String> {
        {
            let existing = *self.proxy_port.lock().await;
            if existing > 0 {
                return Ok(existing);
            }
        }
        let cfg = self.refresh_config_if_changed().await;
        let host = cfg.server.host.trim();
        let port = cfg.server.port;
        let addr_str = format!("{host}:{port}");
        let listener = TcpListener::bind(&addr_str)
            .await
            .map_err(|e| format!("Proxy portu dinlenemedi ({addr_str}): {e}"))?;
        let actual_port = listener
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(port);

        let (tx, rx) = oneshot::channel::<()>();
        {
            *self.proxy_port.lock().await = actual_port;
            *self.proxy_shutdown_tx.lock().await = Some(tx);
        }

        let app = build_proxy_router(Arc::clone(self));
        let inner = Arc::clone(self);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                })
                .await;
            *inner.proxy_port.lock().await = 0;
        });

        self.log(format!(
            "proxy started on http://{host}:{actual_port} (provider={}, plan={})",
            cfg.provider, cfg.plan
        ));
        Ok(actual_port)
    }

    pub async fn stop_proxy_listener(&self) -> Result<(), String> {
        let tx = self.proxy_shutdown_tx.lock().await.take();
        if let Some(tx) = tx {
            let _ = tx.send(());
        }
        *self.proxy_port.lock().await = 0;
        if let Some(hs) = self.highspeed.read().await.as_ref() {
            hs.stop().await;
        }
        self.log("proxy stopped");
        Ok(())
    }

    pub async fn shutdown(&self) {
        let _ = self.stop_proxy_listener().await;
        if let Some(tx) = self.panel_shutdown_tx.lock().await.take() {
            let _ = tx.send(());
        }
    }
}

impl ZCodeEngine {
    pub fn start(
        paths: Paths,
        secret: String,
        requested_panel_port: u16,
        panel_token: String,
    ) -> Result<Arc<Self>, String> {
        let cfg = load_config(&paths.proxy_config())?;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("zcode-engine")
            .build()
            .map_err(|e| format!("tokio runtime başlatılamadı: {e}"))?;

        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("reqwest client oluşturulamadı: {e}"))?;

        let routing = if cfg.endpoint_routing.enabled {
            Some(Arc::new(EndpointRoutingService::new(
                &cfg.endpoint_routing.origin,
                cfg.identity.clone(),
                client.clone(),
            )))
        } else {
            None
        };
        let signing = if cfg.client_signing.enabled {
            Some(Arc::new(ClientSigningManager::new(client.clone())))
        } else {
            None
        };
        let highspeed = if cfg.highspeed.enabled {
            Some(HighspeedManager::new(
                &cfg.highspeed.origin,
                cfg.highspeed.models.clone(),
                cfg.identity.device_mid.clone(),
                client.clone(),
            ))
        } else {
            None
        };

        let reloader = ConfigReloader::new(paths.proxy_config());

        let (panel_port, inner) = rt.block_on(async {
            let bind_port = if requested_panel_port > 0 {
                requested_panel_port
            } else {
                0
            };
            let listener = match TcpListener::bind(("127.0.0.1", bind_port)).await {
                Ok(l) => l,
                Err(_) => TcpListener::bind(("127.0.0.1", 0))
                    .await
                    .map_err(|e| format!("panel portu dinlenemedi: {e}"))?,
            };
            let actual_panel_port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
            let (panel_tx, panel_rx) = oneshot::channel::<()>();

            let inner = Arc::new(EngineInner {
                paths,
                secret,
                panel_token,
                client,
                config: RwLock::new(cfg),
                reloader: Mutex::new(reloader),
                routing: RwLock::new(routing),
                signing: RwLock::new(signing),
                highspeed: RwLock::new(highspeed),
                plan_auto: PlanAutoManager::default(),
                log_buffer: Mutex::new(LogBuffer::new(500)),
                proxy_port: Mutex::new(0),
                panel_port: actual_panel_port,
                proxy_shutdown_tx: Mutex::new(None),
                panel_shutdown_tx: Mutex::new(Some(panel_tx)),
            });

            let panel_app = build_panel_router(Arc::clone(&inner));
            tokio::spawn(async move {
                let _ = axum::serve(listener, panel_app)
                    .with_graceful_shutdown(async move {
                        let _ = panel_rx.await;
                    })
                    .await;
            });

            inner.start_proxy_listener().await?;

            // Background plan auto-switch watcher
            let watcher_inner = Arc::clone(&inner);
            tokio::spawn(async move {
                loop {
                    let interval_sec = {
                        let cfg = watcher_inner.refresh_config_if_changed().await;
                        if cfg.plan_auto_switch {
                            if let Ok(cred) = watcher_inner.load_credential() {
                                watcher_inner
                                    .plan_auto
                                    .poll_once(&watcher_inner.client, &cfg, &cred)
                                    .await;
                            }
                        }
                        cfg.plan_poll_interval_sec.max(10)
                    };
                    tokio::time::sleep(Duration::from_secs(interval_sec)).await;
                }
            });

            Ok::<(u16, Arc<EngineInner>), String>((actual_panel_port, inner))
        })?;

        let _ = panel_port;
        Ok(Arc::new(Self {
            inner,
            _rt: EngineRuntime { runtime: rt },
        }))
    }

    pub fn panel_port(&self) -> u16 {
        self.inner.panel_port
    }

    pub fn proxy_port(&self) -> u16 {
        self._rt
            .runtime
            .block_on(async { *self.inner.proxy_port.lock().await })
    }

    pub fn start_proxy_server(&self) -> Result<u16, String> {
        self._rt
            .runtime
            .block_on(self.inner.start_proxy_listener())
    }

    pub fn stop_proxy_server(&self) -> Result<(), String> {
        self._rt
            .runtime
            .block_on(self.inner.stop_proxy_listener())
    }

    pub fn shutdown(&self) {
        self._rt.runtime.block_on(self.inner.shutdown());
    }
}

// ---------------------------------------------------------------------------
// Panel router
// ---------------------------------------------------------------------------

fn build_panel_router(state: Arc<EngineInner>) -> Router {
    Router::new()
        .route("/healthz", get(panel_healthz))
        .route("/api/panel/health", get(panel_healthz))
        .route("/api/control", post(panel_control))
        .with_state(state)
}

async fn panel_healthz() -> impl IntoResponse {
    (StatusCode::OK, axum::Json(json!({ "ok": true })))
}

async fn panel_control(
    State(state): State<Arc<EngineInner>>,
    headers: HeaderMap,
    axum::Json(cmd): axum::Json<Value>,
) -> impl IntoResponse {
    let provided = headers
        .get("x-panel-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .or_else(|| {
            headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer ").or_else(|| s.strip_prefix("bearer ")))
                .map(str::trim)
        });

    let Some(tok) = provided else {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({ "ok": false, "error": "unauthorized" })),
        );
    };
    if !ct_eq(tok, &state.panel_token) {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({ "ok": false, "error": "unauthorized" })),
        );
    }

    let cmd_name = cmd.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
    let resp = match cmd_name {
        "status" => {
            let cfg = state.refresh_config_if_changed().await;
            let port = *state.proxy_port.lock().await;
            let logged_in = state.load_credential().is_ok();
            json!({
                "ok": true,
                "state": "running",
                "provider": cfg.provider,
                "plan": cfg.plan,
                "proxyPort": port,
                "loggedIn": logged_in,
            })
        }
        "quota" => match state.load_credential() {
            Ok(cred) => {
                let cfg = state.refresh_config_if_changed().await;
                let snap = collect_quota_snapshot(&state.client, &cfg, &cred).await;
                json!({ "ok": true, "event": "quota", "quota": snap })
            }
            Err(e) => json!({ "ok": false, "error": e }),
        },
        "getLogs" => {
            let since = cmd.get("since").and_then(|v| v.as_i64()).unwrap_or(0);
            let (next_since, lines) = state.log_buffer.lock().await.since(since);
            json!({
                "ok": true,
                "event": "logs",
                "nextSince": next_since,
                "lines": lines,
            })
        }
        "startProxy" => match state.start_proxy_listener().await {
            Ok(port) => json!({ "ok": true, "event": "proxyStarted", "port": port }),
            Err(e) => json!({ "ok": false, "error": e }),
        },
        "stopProxy" => match state.stop_proxy_listener().await {
            Ok(()) => json!({ "ok": true, "event": "proxyStopped" }),
            Err(e) => json!({ "ok": false, "error": e }),
        },
        "setConfig" => {
            let mut updates = Vec::new();
            if let Some(p) = cmd.get("provider").and_then(|v| v.as_str()) {
                if p == "zai" || p == "bigmodel" {
                    updates.push(yamlpatch::update("provider", p));
                }
            }
            if let Some(pl) = cmd.get("plan").and_then(|v| v.as_str()) {
                if pl == "coding-plan" || pl == "start-plan" {
                    updates.push(yamlpatch::update("plan", pl));
                }
            }
            if !updates.is_empty() {
                if let Ok(raw) = std::fs::read_to_string(state.paths.proxy_config()) {
                    let patched = yamlpatch::patch_yaml(&raw, &updates);
                    let _ = std::fs::write(state.paths.proxy_config(), patched);
                }
            }
            let cfg = state.refresh_config_if_changed().await;
            json!({
                "ok": true,
                "event": "configUpdated",
                "provider": cfg.provider,
                "plan": cfg.plan,
            })
        }
        "logout" => {
            credstore::clear_credential(&state.paths.proxy_store_dir());
            json!({ "ok": true, "event": "loggedOut" })
        }
        "shutdown" => {
            let s = Arc::clone(&state);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                s.shutdown().await;
            });
            json!({ "ok": true, "event": "shuttingDown" })
        }
        other => json!({ "ok": false, "error": format!("unknown_cmd: {other}") }),
    };

    (StatusCode::OK, axum::Json(resp))
}

// ---------------------------------------------------------------------------
// Proxy router
// ---------------------------------------------------------------------------

fn build_proxy_router(state: Arc<EngineInner>) -> Router {
    Router::new()
        .route("/health", get(proxy_health))
        .route("/", get(proxy_health))
        .route("/v1/models", get(proxy_models))
        .route("/quota", get(proxy_quota))
        .route("/v1/messages", post(proxy_messages))
        .route("/v1/messages/count_tokens", post(proxy_count_tokens))
        .route("/v1/chat/completions", post(proxy_chat_completions))
        .fallback(proxy_fallback)
        .with_state(state)
}

fn cors_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    h.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        "GET, POST, PUT, DELETE, OPTIONS".parse().unwrap(),
    );
    h.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        "Content-Type, Authorization, x-api-key, anthropic-version, anthropic-beta"
            .parse()
            .unwrap(),
    );
    h
}

fn json_error_response(status: StatusCode, err_type: &str, message: &str) -> Response {
    let body = json!({
        "type": "error",
        "error": {
            "type": err_type,
            "message": message,
        }
    });
    let mut resp = (status, axum::Json(body)).into_response();
    resp.headers_mut().extend(cors_headers());
    resp
}

fn check_proxy_auth(headers: &HeaderMap, cfg: &EngineConfig) -> bool {
    let Some(expected) = cfg
        .auth
        .proxy_api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return true;
    };

    let provided = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .or_else(|| {
            headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(|s| {
                    s.strip_prefix("Bearer ")
                        .or_else(|| s.strip_prefix("bearer "))
                        .unwrap_or(s)
                        .trim()
                })
        });

    match provided {
        Some(p) => ct_eq(p, expected),
        None => false,
    }
}

async fn proxy_fallback(method: Method) -> Response {
    if method == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        resp.headers_mut().extend(cors_headers());
        return resp;
    }
    json_error_response(StatusCode::NOT_FOUND, "not_found_error", "Route not found")
}

async fn proxy_health(State(state): State<Arc<EngineInner>>) -> Response {
    let cfg = state.refresh_config_if_changed().await;
    let mut resp = (
        StatusCode::OK,
        axum::Json(json!({ "status": "ok", "provider": cfg.provider })),
    )
        .into_response();
    resp.headers_mut().extend(cors_headers());
    resp
}

#[derive(Deserialize)]
struct ModelsQuery {
    client_version: Option<String>,
}

async fn proxy_models(
    State(state): State<Arc<EngineInner>>,
    headers: HeaderMap,
    Query(q): Query<ModelsQuery>,
) -> Response {
    let cfg = state.refresh_config_if_changed().await;
    if !check_proxy_auth(&headers, &cfg) {
        return json_error_response(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "Invalid or missing proxy API key",
        );
    }

    let models = advertised_models();
    let body = if q.client_version.as_deref() == Some("pi") {
        let items: Vec<Value> = models
            .iter()
            .map(|m| {
                let mut obj = json!({
                    "slug": m.id,
                    "display_name": m.name,
                    "description": m.name,
                    "context_window": m.context_window,
                    "max_context_window": m.context_window,
                    "input_modalities": if m.vision { json!(["text", "image"]) } else { json!(["text"]) },
                    "supported_reasoning_levels": if m.reasoning {
                        json!([{"effort":"low"},{"effort":"medium"},{"effort":"high"},{"effort":"xhigh"}])
                    } else { json!([]) },
                    "visibility": "list",
                });
                if let Some(max_tok) = m.max_output_tokens {
                    obj["max_tokens"] = json!(max_tok);
                }
                obj
            })
            .collect();
        json!({ "object": "list", "models": items })
    } else {
        let data: Vec<Value> = models
            .iter()
            .map(|m| json!({ "id": m.id, "object": "model", "owned_by": "zcode-proxy" }))
            .collect();
        json!({ "object": "list", "data": data })
    };

    let mut resp = (StatusCode::OK, axum::Json(body)).into_response();
    resp.headers_mut().extend(cors_headers());
    resp
}

async fn proxy_quota(State(state): State<Arc<EngineInner>>, headers: HeaderMap) -> Response {
    let cfg = state.refresh_config_if_changed().await;
    if !check_proxy_auth(&headers, &cfg) {
        return json_error_response(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "Invalid or missing proxy API key",
        );
    }
    let cred = match state.load_credential() {
        Ok(c) => c,
        Err(e) => return json_error_response(StatusCode::SERVICE_UNAVAILABLE, "quota_unavailable", &e),
    };
    let snap = collect_quota_snapshot(&state.client, &cfg, &cred).await;
    let mut resp = (StatusCode::OK, axum::Json(snap)).into_response();
    resp.headers_mut().extend(cors_headers());
    resp
}

async fn proxy_messages(
    State(state): State<Arc<EngineInner>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    handle_llm_request(state, headers, body, false, false).await
}

async fn proxy_count_tokens(
    State(state): State<Arc<EngineInner>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    handle_llm_request(state, headers, body, false, true).await
}

async fn proxy_chat_completions(
    State(state): State<Arc<EngineInner>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    handle_llm_request(state, headers, body, true, false).await
}

async fn handle_llm_request(
    state: Arc<EngineInner>,
    headers: HeaderMap,
    body: Bytes,
    is_openai: bool,
    is_count_tokens: bool,
) -> Response {
    let started = Instant::now();
    let cfg = state.refresh_config_if_changed().await;
    if !check_proxy_auth(&headers, &cfg) {
        return json_error_response(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "Invalid or missing proxy API key",
        );
    }

    let cred = match state.load_credential() {
        Ok(c) => c,
        Err(e) => {
            return json_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "credential_unavailable",
                &e,
            )
        }
    };

    let raw_str = String::from_utf8_lossy(&body).to_string();
    let (anthropic_body, client_stream, model_name) = if is_openai {
        let oai_json: Value = match serde_json::from_str(&raw_str) {
            Ok(v) => v,
            Err(e) => {
                return json_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    &format!("Invalid JSON: {e}"),
                )
            }
        };
        let stream = oai_json
            .get("stream")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let model = oai_json
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or(&cfg.default_model)
            .to_string();
        let translated = match openai_to_anthropic_request(&oai_json, &cfg.default_model) {
            Ok(v) => v,
            Err(e) => {
                return json_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    &e,
                )
            }
        };
        (
            serde_json::to_string(&translated).unwrap_or(raw_str),
            stream,
            model,
        )
    } else {
        let parsed = serde_json::from_str::<Value>(&raw_str).ok();
        let stream = parsed
            .as_ref()
            .and_then(|v| v.get("stream"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let model = parsed
            .as_ref()
            .and_then(|v| v.get("model"))
            .and_then(|v| v.as_str())
            .unwrap_or(&cfg.default_model)
            .to_string();
        (raw_str, stream, model)
    };

    let mut plan = if is_count_tokens && !cred.api_key.is_empty() {
        "coding-plan".to_string()
    } else {
        state.plan_auto.active_plan(&cfg).await
    };

    let session_id = headers
        .get("x-session-id")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let session_type = headers
        .get("x-zcode-session-type")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let passthrough_beta = headers
        .get("anthropic-beta")
        .and_then(|v| v.to_str().ok())
        .map(String::from);

    let batch_as_stream = !is_count_tokens && cfg.batch_as_stream.unwrap_or(true) && !client_stream;

    let mut attempt_resp = dispatch_upstream(
        &state,
        &cfg,
        &cred,
        &plan,
        &anthropic_body,
        &model_name,
        batch_as_stream,
        is_count_tokens,
        session_id.as_deref(),
        session_type.as_deref(),
        passthrough_beta.as_deref(),
    )
    .await;

    // Plan auto-switch fallback if enabled
    if cfg.plan_auto_switch && !is_count_tokens {
        enum FallbackCheck {
            Proceed(Result<reqwest::Response, String>),
            DoFallback,
            ReturnBuffered(Bytes),
        }

        let check = match attempt_resp {
            Ok(r) => {
                let st = r.status().as_u16();
                if should_fallback_plan(st, &plan) {
                    FallbackCheck::DoFallback
                } else if plan == "start-plan" && st == 200 {
                    let ct = r
                        .headers()
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    if ct.contains("json") {
                        let bytes = r.bytes().await.unwrap_or_default();
                        if is_start_plan_json_rejection(&ct, &bytes) {
                            FallbackCheck::DoFallback
                        } else {
                            FallbackCheck::ReturnBuffered(bytes)
                        }
                    } else {
                        FallbackCheck::Proceed(Ok(r))
                    }
                } else {
                    FallbackCheck::Proceed(Ok(r))
                }
            }
            Err(e) => FallbackCheck::Proceed(Err(e)),
        };

        attempt_resp = match check {
            FallbackCheck::ReturnBuffered(bytes) => {
                return finalize_json_response(
                    StatusCode::OK,
                    bytes,
                    is_openai,
                    &model_name,
                    &state,
                    started,
                );
            }
            FallbackCheck::Proceed(res) => res,
            FallbackCheck::DoFallback => {
                if let Some(target_plan) = state.plan_auto.next_fallback_target(&cfg, &plan).await {
                    state.plan_auto.note_fallback(&target_plan).await;
                    plan = target_plan;
                    dispatch_upstream(
                        &state,
                        &cfg,
                        &cred,
                        &plan,
                        &anthropic_body,
                        &model_name,
                        batch_as_stream,
                        is_count_tokens,
                        session_id.as_deref(),
                        session_type.as_deref(),
                        passthrough_beta.as_deref(),
                    )
                    .await
                } else {
                    Err("plan fallback hedefi bulunamadı veya plan reddedildi".into())
                }
            }
        };
    }

    let upstream_resp = match attempt_resp {
        Ok(r) => r,
        Err(e) => {
            state.log(format!("502 {model_name} ({plan}): {e}"));
            state.append_error_log(502, &model_name, &e);
            return json_error_response(StatusCode::BAD_GATEWAY, "api_error", &e);
        }
    };

    let status = StatusCode::from_u16(upstream_resp.status().as_u16())
        .unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = upstream_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    if !status.is_success() {
        let err_bytes = upstream_resp.bytes().await.unwrap_or_default();
        let err_text = String::from_utf8_lossy(&err_bytes).to_string();
        state.log(format!(
            "{} {model_name} ({plan}) {}ms: {}",
            status.as_u16(),
            started.elapsed().as_millis(),
            err_text.chars().take(160).collect::<String>()
        ));
        state.append_error_log(status.as_u16(), &model_name, &err_text);
        let mut resp = Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(err_bytes))
            .unwrap_or_else(|_| json_error_response(status, "api_error", &err_text));
        resp.headers_mut().extend(cors_headers());
        return resp;
    }

    if client_stream && content_type.contains("text/event-stream") {
        let state_log = Arc::clone(&state);
        let model_log = model_name.clone();
        let plan_log = plan.clone();

        if is_openai {
            let mut translator = AnthropicSseToOpenAiState::new(&model_name);
            let mut buf = String::new();
            let stream = upstream_resp.bytes_stream().map(move |chunk_res| match chunk_res {
                Ok(bytes) => {
                    buf.push_str(&String::from_utf8_lossy(&bytes));
                    let mut out_str = String::new();
                    while let Some(pos) = buf.find('\n') {
                        let line = buf[..pos].trim_end_matches('\r').to_string();
                        buf.drain(..=pos);
                        if let Some(data) = line.strip_prefix("data:") {
                            let d = data.trim();
                            if d != "[DONE]" {
                                for evt in translator.process_event(d) {
                                    out_str.push_str(&evt);
                                }
                            }
                        }
                    }
                    Ok::<Bytes, std::io::Error>(Bytes::from(out_str))
                }
                Err(e) => Err(std::io::Error::new(std::io::ErrorKind::Other, e)),
            });

            state_log.log(format!(
                "200 {model_log} ({plan_log}) stream started ({}ms)",
                started.elapsed().as_millis()
            ));
            let mut resp = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-cache")
                .body(Body::from_stream(stream))
                .unwrap();
            resp.headers_mut().extend(cors_headers());
            return resp;
        }

        state_log.log(format!(
            "200 {model_log} ({plan_log}) stream started ({}ms)",
            started.elapsed().as_millis()
        ));
        let stream = upstream_resp.bytes_stream().map(|res| {
            res.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
        });
        let mut resp = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-cache")
            .body(Body::from_stream(stream))
            .unwrap();
        resp.headers_mut().extend(cors_headers());
        return resp;
    }

    // Non-streaming response (or batch_as_stream reassembly)
    let raw_bytes = upstream_resp.bytes().await.unwrap_or_default();
    if content_type.contains("text/event-stream") && !client_stream {
        let sse_text = String::from_utf8_lossy(&raw_bytes);
        if let Some(assembled) = reassemble_anthropic_sse(&sse_text, &model_name) {
            let final_val = if is_openai {
                anthropic_to_openai_response(&assembled, &model_name)
            } else {
                assembled
            };
            let out_bytes = Bytes::from(serde_json::to_vec(&final_val).unwrap_or_default());
            state.log(format!(
                "200 {model_name} ({plan}) {}ms",
                started.elapsed().as_millis()
            ));
            let mut resp = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(out_bytes))
                .unwrap();
            resp.headers_mut().extend(cors_headers());
            return resp;
        }
    }

    finalize_json_response(status, raw_bytes, is_openai, &model_name, &state, started)
}

fn finalize_json_response(
    status: StatusCode,
    raw_bytes: Bytes,
    is_openai: bool,
    model_name: &str,
    state: &EngineInner,
    started: Instant,
) -> Response {
    let out_bytes = if is_openai {
        if let Ok(anth_val) = serde_json::from_slice::<Value>(&raw_bytes) {
            let oai_val = anthropic_to_openai_response(&anth_val, model_name);
            Bytes::from(serde_json::to_vec(&oai_val).unwrap_or_else(|_| raw_bytes.to_vec()))
        } else {
            raw_bytes
        }
    } else {
        raw_bytes
    };
    state.log(format!(
        "{} {model_name} {}ms",
        status.as_u16(),
        started.elapsed().as_millis()
    ));
    let mut resp = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(out_bytes))
        .unwrap();
    resp.headers_mut().extend(cors_headers());
    resp
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_upstream(
    state: &EngineInner,
    cfg: &EngineConfig,
    cred: &Credential,
    plan: &str,
    anthropic_body: &str,
    model_name: &str,
    force_stream: bool,
    is_count_tokens: bool,
    session_id: Option<&str>,
    session_type: Option<&str>,
    passthrough_beta: Option<&str>,
) -> Result<reqwest::Response, String> {
    let is_start_plan = plan == "start-plan";
    let metadata_user_id =
        build_anthropic_metadata_user_id(cfg.identity.device_mid.as_deref(), session_id);
    let mut body_str = transform_anthropic_request_body(
        anthropic_body,
        &metadata_user_id,
        is_start_plan,
        &cfg.provider,
        force_stream,
    );

    // HighSpeed card check (coding-plan only)
    let hs_mgr = state.highspeed.read().await.clone();
    let mut hs_card = None;
    let mut hs_auth = None;
    let orig_body_before_hs = body_str.clone();
    if !is_count_tokens && !is_start_plan {
        if let Some(mgr) = &hs_mgr {
            if mgr.is_eligible_model(Some(model_name)) {
                if let Some(auth) = HighspeedAuth::from_credential(cred) {
                    mgr.on_request(model_name, session_id, auth.clone()).await;
                    if let Some(card) = mgr.active_card().await {
                        body_str = rewrite_body_model(&body_str, &card.model);
                        hs_card = Some(card);
                        hs_auth = Some(auth);
                    }
                }
            }
        }
    }

    let ep = cfg.active_provider_endpoints();
    let base_url = if is_start_plan {
        STARTPLAN_ANTHROPIC_URL.to_string()
    } else if is_count_tokens {
        format!("{}/v1/messages/count_tokens", ep.anthropic_base.trim_end_matches('/'))
    } else {
        format!("{}/v1/messages", ep.anthropic_base.trim_end_matches('/'))
    };

    // Endpoint routing
    let mut target_url = base_url.clone();
    let mut routing_extra_headers = Vec::new();
    if let Some(routing) = state.routing.read().await.as_ref() {
        let cred_str = cred.credential_string();
        let routed = routing
            .resolve(&base_url, Some(&cred_str), cred.jwt.as_deref())
            .await;
        target_url = routed.url;
        routing_extra_headers = routed.extra_headers;
    }

    // Build headers
    let mut pairs: Vec<(String, String)> = Vec::new();
    pairs.push(("content-type".into(), "application/json".into()));

    let beta_val = match passthrough_beta {
        Some(b) if !b.is_empty() => {
            let mut s = b.to_string();
            if !s.contains("prompt-caching") {
                s.push_str(",prompt-caching-2024-07-31");
            }
            if is_count_tokens && !s.contains("token-counting") {
                s.push_str(",token-counting-2024-11-01");
            }
            s
        }
        _ => {
            if is_count_tokens {
                "prompt-caching-2024-07-31,token-counting-2024-11-01".into()
            } else {
                "prompt-caching-2024-07-31".into()
            }
        }
    };
    pairs.push(("anthropic-beta".into(), beta_val));

    for (k, v) in build_llm_identity_headers(&cfg.identity) {
        if k.eq_ignore_ascii_case("User-Agent") {
            pairs.push((k, format!("{v} {ANTHROPIC_SDK_UA}")));
        } else {
            pairs.push((k, v));
        }
    }
    for (k, v) in build_zcode_trace_headers(session_id, session_type, is_start_plan) {
        pairs.push((k, v));
    }

    let cred_str = if is_start_plan {
        cred.jwt.clone().unwrap_or_else(|| cred.credential_string())
    } else {
        cred.credential_string()
    };

    if is_start_plan {
        pairs.push(("authorization".into(), format!("Bearer {cred_str}")));
    } else {
        pairs.push(("x-api-key".into(), cred_str.clone()));
        pairs.push(("authorization".into(), format!("Bearer {cred_str}")));
    }
    pairs.push(("anthropic-version".into(), ANTHROPIC_VERSION.into()));
    pairs.extend(routing_extra_headers);

    if let (Some(card), Some(auth)) = (&hs_card, &hs_auth) {
        let hs_pairs = apply_highspeed_card_headers(pairs.clone(), card, auth);
        let resp = send_pairs(&state.client, &target_url, &hs_pairs, &body_str).await?;
        if resp.status().as_u16() == 401 {
            if let Some(mgr) = &hs_mgr {
                mgr.drop_card().await;
            }
            // Retry without highspeed card
            body_str = orig_body_before_hs;
        } else {
            return Ok(resp);
        }
    }

    // Client Signing V4 (when not carded)
    if let Some(signer) = state.signing.read().await.clone() {
        let scred = SigningCredential {
            credential: cred.credential_string(),
            app_version: cfg.identity.app_version.clone(),
            oauth_access_token: cred.oauth_access_token.clone(),
            provider: Some(cred.provider.clone()),
        };
        let (signed_pairs, was_signed) = signer
            .sign_headers(&target_url, pairs.clone(), &scred)
            .await;
        let resp = send_pairs(&state.client, &target_url, &signed_pairs, &body_str).await?;
        if was_signed && resp.status().as_u16() == 401 {
            let err_bytes = resp.bytes().await.unwrap_or_default();
            if let Ok(v) = serde_json::from_slice::<Value>(&err_bytes) {
                if ClientSigningManager::is_verify_failure_body(401, &v) {
                    signer.invalidate(&target_url, &scred.credential).await;
                    let (retry_pairs, retry_signed) = signer
                        .sign_headers(&target_url, pairs.clone(), &scred)
                        .await;
                    let resp2 =
                        send_pairs(&state.client, &target_url, &retry_pairs, &body_str).await?;
                    if retry_signed && resp2.status().as_u16() == 401 {
                        let err2 = resp2.bytes().await.unwrap_or_default();
                        if let Ok(v2) = serde_json::from_slice::<Value>(&err2) {
                            if ClientSigningManager::is_verify_failure_body(401, &v2) {
                                signer.set_bypass(&target_url, &scred.credential).await;
                                return send_pairs(&state.client, &target_url, &pairs, &body_str)
                                    .await;
                            }
                        }
                        return Err(String::from_utf8_lossy(&err2).to_string());
                    }
                    return Ok(resp2);
                }
            }
            return Err(String::from_utf8_lossy(&err_bytes).to_string());
        }
        return Ok(resp);
    }

    send_pairs(&state.client, &target_url, &pairs, &body_str).await
}

async fn send_pairs(
    client: &reqwest::Client,
    url: &str,
    pairs: &[(String, String)],
    body: &str,
) -> Result<reqwest::Response, String> {
    let mut req = client.post(url);
    for (k, v) in pairs {
        req = req.header(k.as_str(), v.as_str());
    }
    req.body(body.to_string())
        .send()
        .await
        .map_err(|e| format!("upstream bağlantı hatası: {e}"))
}
