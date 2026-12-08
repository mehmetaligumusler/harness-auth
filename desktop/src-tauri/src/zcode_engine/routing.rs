//! Server-side provider endpoint routing (`/api/v1/agent/configs`).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::Mutex;
use url::Url;

use super::config::IdentityConfig;
use super::identity::{build_identity_headers, normalize_printable_header_value};

const DEFAULT_ORIGIN: &str = "https://zcode.z.ai";
const CONFIG_PATH: &str = "/api/v1/agent/configs";
const SUCCESS_TTL: Duration = Duration::from_secs(300);
const FAILURE_COOLDOWN: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_MAPPING_ENTRIES: usize = 256;
const ZCODE_AUTH_HEADER: &str = "X-ZCode-Authorization";
const ZCODE_AUTH_MARKER: &str = "x-zcode-authorization";
const ZCODE_AUTH_PATHS: &[&str] = &["/api/v1/ultra", "/api/v1/ultra-zai"];

#[derive(Debug, Clone)]
struct RoutingTarget {
    url: String,
    include_zcode_authorization: bool,
}

#[derive(Debug, Clone)]
struct RoutingSnapshot {
    expires_at: Instant,
    mapping: HashMap<String, RoutingTarget>,
}

#[derive(Debug, Clone)]
pub struct RoutedUrl {
    pub routed: bool,
    pub url: String,
    pub extra_headers: Vec<(String, String)>,
}

struct InnerState {
    snapshot: Option<RoutingSnapshot>,
    retry_after: Option<Instant>,
}

pub struct EndpointRoutingService {
    config_url: String,
    endpoint_origin: String,
    identity: IdentityConfig,
    client: reqwest::Client,
    state: Mutex<InnerState>,
}

fn normalize_path(pathname: &str) -> String {
    if pathname == "/" {
        return "/".into();
    }
    let trimmed = pathname.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".into()
    } else {
        trimmed.into()
    }
}

fn routing_key(url: &Url) -> String {
    let port = url.port().unwrap_or(443);
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    format!("{}://{}:{}{}", url.scheme(), host, port, normalize_path(url.path()))
}

fn parse_mapping_url(v: Option<&Value>) -> Result<Url, ()> {
    let s = v.and_then(|x| x.as_str()).ok_or(())?;
    let parsed = Url::parse(s).map_err(|_| ())?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(());
    }
    Ok(parsed)
}

fn is_allowed_zcode_auth_target(target: &Url, endpoint_origin: &str) -> bool {
    if target.origin().ascii_serialization() != endpoint_origin {
        return false;
    }
    let path = normalize_path(target.path());
    ZCODE_AUTH_PATHS
        .iter()
        .any(|p| path == *p || path.starts_with(&format!("{p}/")))
}

impl EndpointRoutingService {
    pub fn new(origin: &str, identity: IdentityConfig, client: reqwest::Client) -> Self {
        let base = if origin.trim().is_empty() {
            DEFAULT_ORIGIN
        } else {
            origin.trim().trim_end_matches('/')
        };
        let config_url = format!("{base}{CONFIG_PATH}");
        let endpoint_origin = Url::parse(&config_url)
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_else(|_| DEFAULT_ORIGIN.into());
        Self {
            config_url,
            endpoint_origin,
            identity,
            client,
            state: Mutex::new(InnerState {
                snapshot: None,
                retry_after: None,
            }),
        }
    }

    pub async fn resolve(
        &self,
        url_str: &str,
        credential: Option<&str>,
        zcode_jwt: Option<&str>,
    ) -> RoutedUrl {
        let Ok(parsed) = Url::parse(url_str) else {
            return RoutedUrl {
                routed: false,
                url: url_str.into(),
                extra_headers: Vec::new(),
            };
        };

        self.ensure_fresh(credential).await;

        let target = {
            let guard = self.state.lock().await;
            guard
                .snapshot
                .as_ref()
                .and_then(|s| s.mapping.get(&routing_key(&parsed)))
                .cloned()
        };

        let Some(target) = target else {
            return RoutedUrl {
                routed: false,
                url: url_str.into(),
                extra_headers: Vec::new(),
            };
        };

        let mut rewritten = match Url::parse(&target.url) {
            Ok(u) => u,
            Err(_) => {
                return RoutedUrl {
                    routed: false,
                    url: url_str.into(),
                    extra_headers: Vec::new(),
                }
            }
        };
        rewritten.set_query(parsed.query());

        let mut extra_headers = Vec::new();
        if target.include_zcode_authorization {
            if let Some(val) = normalize_printable_header_value(zcode_jwt) {
                let header_val = if val.to_ascii_lowercase().starts_with("bearer ") {
                    val
                } else {
                    format!("Bearer {val}")
                };
                extra_headers.push((ZCODE_AUTH_HEADER.into(), header_val));
            }
        }

        RoutedUrl {
            routed: true,
            url: rewritten.to_string(),
            extra_headers,
        }
    }

    async fn ensure_fresh(&self, credential: Option<&str>) {
        let now = Instant::now();
        {
            let guard = self.state.lock().await;
            if let Some(snap) = &guard.snapshot {
                if snap.expires_at > now {
                    return;
                }
            }
            if let Some(ra) = guard.retry_after {
                if ra > now {
                    return;
                }
            }
        }

        let mut req = self
            .client
            .get(&self.config_url)
            .timeout(REQUEST_TIMEOUT)
            .header("Accept", "application/json");
        for (k, v) in build_identity_headers(&self.identity) {
            req = req.header(k, v);
        }
        if let Some(key) = credential.filter(|s| !s.is_empty()) {
            req = req.header("x-api-key", key);
        }

        let ok_snap = match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(env) = resp.json::<Value>().await {
                    self.parse_snapshot(&env)
                } else {
                    None
                }
            }
            _ => None,
        };

        let mut guard = self.state.lock().await;
        if let Some(snap) = ok_snap {
            guard.snapshot = Some(snap);
            guard.retry_after = None;
        } else {
            guard.retry_after = Some(Instant::now() + FAILURE_COOLDOWN);
        }
    }

    fn parse_snapshot(&self, env: &Value) -> Option<RoutingSnapshot> {
        if env.get("code").and_then(|v| v.as_i64()) != Some(0) {
            return None;
        }
        let list = env
            .pointer("/data/proxyEndpoint/mapping")
            .and_then(|v| v.as_array())?;
        if list.len() > MAX_MAPPING_ENTRIES {
            return None;
        }
        let mut mapping = HashMap::new();
        for entry in list {
            let from = parse_mapping_url(entry.get("from")).ok()?;
            let to = parse_mapping_url(entry.get("to")).ok()?;
            let include_auth = match entry.get("zcodeAuthorizationHeader") {
                None | Some(Value::Null) => false,
                Some(Value::String(s)) => {
                    let marker = s.trim();
                    if marker.is_empty() {
                        false
                    } else if marker.eq_ignore_ascii_case(ZCODE_AUTH_MARKER)
                        && is_allowed_zcode_auth_target(&to, &self.endpoint_origin)
                    {
                        true
                    } else {
                        return None;
                    }
                }
                _ => return None,
            };
            let key = routing_key(&from);
            if mapping.contains_key(&key) {
                return None;
            }
            mapping.insert(
                key,
                RoutingTarget {
                    url: to.to_string(),
                    include_zcode_authorization: include_auth,
                },
            );
        }
        Some(RoutingSnapshot {
            expires_at: Instant::now() + SUCCESS_TTL,
            mapping,
        })
    }
}
