//! HighSpeed acceleration card manager — background draw loop & header injection.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::Mutex;

use super::oauth::Credential;

const DRAW_PATH: &str = "/api/v1/highspeed/draw";
const DRAW_TIMEOUT: Duration = Duration::from_secs(5);
const DRAW_RETRY: Duration = Duration::from_secs(1);
const IDLE_DURATION: Duration = Duration::from_secs(300);
const UNAVAILABLE_DURATION: Duration = Duration::from_secs(600);
const RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(30);
const TRANSPORT_FAILURE_BACKOFF: Duration = Duration::from_secs(60);
const CARD_MIN_REMAINING_MS: i64 = 10_000;

#[derive(Debug, Clone)]
pub struct HighspeedCard {
    pub card_id: String,
    pub task_id: String,
    pub model: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone)]
pub struct HighspeedAuth {
    pub jwt: String,
    pub coding_plan_auth: String,
    pub family: String,
}

impl HighspeedAuth {
    pub fn from_credential(cred: &Credential) -> Option<Self> {
        let jwt = cred.jwt.as_deref()?.trim();
        if jwt.is_empty() {
            return None;
        }
        Some(Self {
            jwt: jwt.to_string(),
            coding_plan_auth: cred.credential_string(),
            family: if cred.provider == "bigmodel" {
                "bigmodel".into()
            } else {
                "zai".into()
            },
        })
    }
}

#[derive(Clone)]
struct LatestDrawRequest {
    model: String,
    task_id: String,
    auth: HighspeedAuth,
}

struct InnerState {
    card: Option<HighspeedCard>,
    unavailable_until: Option<Instant>,
    next_attempt_at: Option<Instant>,
    loop_until: Option<Instant>,
    loop_running: bool,
    stopped: bool,
    latest: Option<LatestDrawRequest>,
}

pub struct HighspeedManager {
    origin: String,
    models: Vec<String>,
    device_mid: Option<String>,
    client: reqwest::Client,
    inner: Mutex<InnerState>,
}

impl HighspeedManager {
    pub fn new(
        origin: &str,
        models: Vec<String>,
        device_mid: Option<String>,
        client: reqwest::Client,
    ) -> Arc<Self> {
        Arc::new(Self {
            origin: origin.trim_end_matches('/').to_string(),
            models: models
                .into_iter()
                .map(|m| m.trim().to_ascii_lowercase())
                .filter(|m| !m.is_empty())
                .collect(),
            device_mid: device_mid.filter(|s| !s.trim().is_empty()),
            client,
            inner: Mutex::new(InnerState {
                card: None,
                unavailable_until: None,
                next_attempt_at: None,
                loop_until: None,
                loop_running: false,
                stopped: false,
                latest: None,
            }),
        })
    }

    pub fn is_eligible_model(&self, model: Option<&str>) -> bool {
        let Some(m) = model.map(|s| s.trim().to_ascii_lowercase()) else {
            return false;
        };
        self.models
            .iter()
            .any(|p| m == *p || m.starts_with(&format!("{p}-")))
    }

    pub async fn on_request(
        self: &Arc<Self>,
        model: &str,
        session_task_id: Option<&str>,
        auth: HighspeedAuth,
    ) {
        if !self.is_eligible_model(Some(model)) {
            return;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let spawn_loop = {
            let mut guard = self.inner.lock().await;
            if guard.stopped {
                return;
            }
            if let Some(c) = &guard.card {
                if c.expires_at <= now_ms {
                    guard.card = None;
                }
            }
            guard.latest = Some(LatestDrawRequest {
                model: model.to_string(),
                task_id: session_task_id
                    .map(String::from)
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                auth,
            });
            if let Some(c) = &guard.card {
                if c.expires_at - now_ms >= CARD_MIN_REMAINING_MS {
                    return;
                }
            }
            guard.loop_until = Some(Instant::now() + IDLE_DURATION);
            if !guard.loop_running {
                guard.loop_running = true;
                true
            } else {
                false
            }
        };

        if spawn_loop {
            let mgr = Arc::clone(self);
            tokio::spawn(async move {
                mgr.run_loop().await;
            });
        }
    }

    pub async fn active_card(&self) -> Option<HighspeedCard> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut guard = self.inner.lock().await;
        if let Some(c) = &guard.card {
            if c.expires_at <= now_ms {
                guard.card = None;
                return None;
            }
            if c.expires_at - now_ms >= CARD_MIN_REMAINING_MS {
                return Some(c.clone());
            }
        }
        None
    }

    pub async fn drop_card(self: &Arc<Self>) {
        let spawn_loop = {
            let mut guard = self.inner.lock().await;
            if guard.card.is_none() {
                return;
            }
            guard.card = None;
            if !guard.stopped
                && guard
                    .loop_until
                    .map(|u| Instant::now() < u)
                    .unwrap_or(false)
                && !guard.loop_running
            {
                guard.loop_running = true;
                true
            } else {
                false
            }
        };
        if spawn_loop {
            let mgr = Arc::clone(self);
            tokio::spawn(async move {
                mgr.run_loop().await;
            });
        }
    }

    pub async fn note_activity(&self) {
        let mut guard = self.inner.lock().await;
        guard.loop_until = Some(Instant::now() + IDLE_DURATION);
    }

    pub async fn stop(&self) {
        let mut guard = self.inner.lock().await;
        guard.stopped = true;
        guard.loop_running = false;
    }

    async fn run_loop(self: Arc<Self>) {
        loop {
            let req = {
                let mut guard = self.inner.lock().await;
                if guard.stopped {
                    guard.loop_running = false;
                    return;
                }
                let now_ms = chrono::Utc::now().timestamp_millis();
                if let Some(c) = &guard.card {
                    if c.expires_at - now_ms >= CARD_MIN_REMAINING_MS {
                        guard.loop_running = false;
                        return;
                    }
                }
                if guard
                    .loop_until
                    .map(|u| Instant::now() >= u)
                    .unwrap_or(true)
                {
                    guard.loop_running = false;
                    return;
                }
                let blocked = guard
                    .next_attempt_at
                    .map(|t| Instant::now() < t)
                    .unwrap_or(false)
                    || guard
                        .unavailable_until
                        .map(|t| Instant::now() < t)
                        .unwrap_or(false);
                if blocked {
                    None
                } else {
                    guard.latest.clone()
                }
            };

            if let Some(latest) = req {
                self.draw_once(&latest).await;
            }

            tokio::time::sleep(DRAW_RETRY).await;
        }
    }

    async fn draw_once(&self, latest: &LatestDrawRequest) {
        let auth_header = if latest.auth.jwt.starts_with("Bearer ") {
            latest.auth.jwt.clone()
        } else {
            format!("Bearer {}", latest.auth.jwt)
        };
        let mut req = self
            .client
            .post(format!("{}{DRAW_PATH}", self.origin))
            .timeout(DRAW_TIMEOUT)
            .header("content-type", "application/json")
            .header("Authorization", auth_header)
            .header(
                "X-Bigmodel-Authorization",
                format!("Bearer {}", latest.auth.coding_plan_auth),
            )
            .header("Bigmodel-Target-Type", "PERSONAL")
            .header("x-request-id", uuid::Uuid::new_v4().to_string());

        if let Some(mid) = &self.device_mid {
            req = req.header("X-Device-Mid", mid);
        }

        let resp = req
            .json(&serde_json::json!({
                "task_id": latest.task_id,
                "provider": format!("builtin:{}-coding-plan", latest.auth.family),
                "model": latest.model,
            }))
            .send()
            .await;

        let Ok(resp) = resp else {
            let mut guard = self.inner.lock().await;
            guard.next_attempt_at = Some(Instant::now() + TRANSPORT_FAILURE_BACKOFF);
            return;
        };

        let status = resp.status().as_u16();
        if status == 429 {
            let mut guard = self.inner.lock().await;
            guard.next_attempt_at = Some(Instant::now() + RATE_LIMIT_BACKOFF);
            return;
        }
        let body: Option<Value> = resp.json().await.ok();
        let Some(body) = body.filter(|_| status == 200) else {
            let mut guard = self.inner.lock().await;
            guard.unavailable_until = Some(Instant::now() + UNAVAILABLE_DURATION);
            return;
        };

        if body.get("code").and_then(|v| v.as_i64()) != Some(0) {
            let mut guard = self.inner.lock().await;
            guard.unavailable_until = Some(Instant::now() + UNAVAILABLE_DURATION);
            return;
        }

        let now_ms = chrono::Utc::now().timestamp_millis();
        if let Some(wire) = body.pointer("/data/card").and_then(|v| v.as_object()) {
            let card_id = wire.get("card_id").and_then(|v| v.as_str()).unwrap_or("");
            let model = wire.get("model").and_then(|v| v.as_str()).unwrap_or("");
            let expires_at = wire.get("expires_at").and_then(|v| v.as_i64()).unwrap_or(0);
            if !card_id.is_empty() && !model.is_empty() && expires_at > now_ms {
                let task_id = wire
                    .get("task_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&latest.task_id)
                    .to_string();
                let mut guard = self.inner.lock().await;
                guard.card = Some(HighspeedCard {
                    card_id: card_id.to_string(),
                    task_id,
                    model: model.to_string(),
                    expires_at,
                });
            }
        }
    }
}

pub fn rewrite_body_model(body: &str, model: &str) -> String {
    let Ok(mut val) = serde_json::from_str::<Value>(body) else {
        return body.to_string();
    };
    if let Some(obj) = val.as_object_mut() {
        if obj.get("model").and_then(|v| v.as_str()).is_some() {
            obj.insert("model".into(), Value::String(model.to_string()));
            return serde_json::to_string(&val).unwrap_or_else(|_| body.to_string());
        }
    }
    body.to_string()
}

pub fn apply_highspeed_card_headers(
    pairs: Vec<(String, String)>,
    card: &HighspeedCard,
    auth: &HighspeedAuth,
) -> Vec<(String, String)> {
    let bare = auth.jwt.strip_prefix("Bearer ").unwrap_or(&auth.jwt).trim();
    let bearer = format!("Bearer {bare}");
    let mut out: Vec<(String, String)> = pairs
        .into_iter()
        .map(|(k, v)| {
            if k.eq_ignore_ascii_case("x-api-key") {
                (k, bare.to_string())
            } else if k.eq_ignore_ascii_case("authorization") {
                (k, bearer.clone())
            } else {
                (k, v)
            }
        })
        .collect();
    out.push((
        "X-Bigmodel-Authorization".into(),
        format!("Bearer {}", auth.coding_plan_auth),
    ));
    out.push(("Bigmodel-Target-Type".into(), "PERSONAL".into()));
    out.push(("X-Highspeed-Card-ID".into(), card.card_id.clone()));
    out
}
