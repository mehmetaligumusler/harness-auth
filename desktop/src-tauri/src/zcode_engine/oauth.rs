//! ZCode OAuth poll login, Biz API key resolution, and host ZCode credential import.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;

use super::config::IdentityConfig;
use super::identity::build_identity_headers;

const ZCODE_API_BASE_ORIGIN: &str = "https://zcode.z.ai";
const ZCODE_API_BASE: &str = "https://zcode.z.ai/api/v1";
const ZAI_API_KEY_NAME: &str = "zcode-api-key";
const DEFAULT_ORG_MARKER: &str = "\u{9ED8}\u{8BA4}\u{673A}\u{6784}";
const DEFAULT_PROJECT_MARKER: &str = "\u{9ED8}\u{8BA4}\u{9879}\u{76EE}";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Credential {
    pub api_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jwt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oauth_access_token: Option<String>,
}

impl Credential {
    pub fn credential_string(&self) -> String {
        if let Some(sec) = self.secret.as_deref().filter(|s| !s.is_empty()) {
            format!("{}.{}", self.api_key, sec)
        } else {
            self.api_key.clone()
        }
    }
}

pub struct OAuthTokens {
    pub access_token: String,
    pub user_id: Option<String>,
    pub jwt: Option<String>,
}

fn random_hex(bytes_len: usize) -> String {
    let mut buf = vec![0u8; bytes_len];
    rand::thread_rng().fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn build_desktop_oauth_redirect_param(app_version: &str) -> String {
    let mut url = Url::parse(&format!("{ZCODE_API_BASE_ORIGIN}/app/oauth/login")).unwrap();
    url.query_pairs_mut()
        .append_pair("redirect", "zcode://oauth/callback")
        .append_pair("app_version", app_version);
    url.to_string()
}

fn apply_interstitial(authorize_url: &str, provider: &str, app_version: &str) -> String {
    let Ok(mut url) = Url::parse(authorize_url) else {
        return authorize_url.to_string();
    };
    let param_name = if provider == "zai" {
        "redirect_uri"
    } else {
        "redirect"
    };
    let redirect_val = build_desktop_oauth_redirect_param(app_version);
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| k != param_name)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut qp = url.query_pairs_mut();
        qp.clear();
        for (k, v) in pairs {
            qp.append_pair(&k, &v);
        }
        qp.append_pair(param_name, &redirect_val);
    }
    url.to_string()
}

pub fn run_poll_oauth_flow<F>(
    provider: &str,
    identity: &IdentityConfig,
    cancel: Arc<AtomicBool>,
    on_authorize_url: F,
) -> Result<Credential, String>
where
    F: FnOnce(&str),
{
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| format!("HTTP istemci oluşturulamadı: {e}"))?;

    let poll_token = random_hex(32);
    let mut req = client
        .post(format!("{ZCODE_API_BASE}/oauth/cli/init"))
        .header("Authorization", format!("Bearer {poll_token}"))
        .header("Content-Type", "application/json");
    for (k, v) in build_identity_headers(identity) {
        req = req.header(k, v);
    }
    let resp = req
        .json(&json!({ "provider": provider }))
        .send()
        .map_err(|e| format!("{provider} login init hatası: {e}"))?;

    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    let env: Value = serde_json::from_str(&text)
        .map_err(|_| format!("{provider} login init: geçersiz yanıt (HTTP {status})"))?;
    let code = env.get("code").and_then(|v| v.as_i64());
    if !status.is_success() || code != Some(0) {
        let msg = env.get("msg").and_then(|v| v.as_str()).unwrap_or("(yok)");
        return Err(format!("{provider} login init başarısız: status={status} msg={msg}"));
    }
    let data = env
        .get("data")
        .ok_or_else(|| format!("{provider} login init: data eksik"))?;
    let flow_id = data
        .get("flow_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("{provider} login init: flow_id eksik"))?
        .to_string();
    let raw_auth_url = data
        .get("authorize_url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("{provider} login init: authorize_url eksik"))?;
    let expires_at = data.get("expires_at").and_then(|v| v.as_i64()).unwrap_or(0);
    let poll_interval_sec = data
        .get("poll_interval_sec")
        .and_then(|v| v.as_u64())
        .unwrap_or(2)
        .max(1);

    let authorize_url = apply_interstitial(raw_auth_url, provider, &identity.app_version);
    on_authorize_url(&authorize_url);

    let now_sec = chrono::Utc::now().timestamp();
    let remaining_sec = (expires_at - now_sec).clamp(10, 300) as u64;
    let deadline = Instant::now() + Duration::from_secs(remaining_sec);

    let tokens = loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("Giriş iptal edildi".into());
        }
        if Instant::now() >= deadline {
            return Err("Yetkilendirme zaman aşımına uğradı. Lütfen tekrar deneyin.".into());
        }

        let mut poll_req = client
            .get(format!("{ZCODE_API_BASE}/oauth/cli/poll/{flow_id}"))
            .header("Authorization", format!("Bearer {poll_token}"));
        for (k, v) in build_identity_headers(identity) {
            poll_req = poll_req.header(k, v);
        }

        match poll_req.send() {
            Ok(r) => {
                let st = r.status().as_u16();
                if (400..500).contains(&st) && st != 408 && st != 429 {
                    return Err(format!("{provider} login poll hatası: status={st}"));
                }
                if (200..300).contains(&st) {
                    if let Ok(body) = r.json::<Value>() {
                        if let Some(c) = body.get("code").and_then(|v| v.as_i64()) {
                            if c != 0 {
                                let msg = body.get("msg").and_then(|v| v.as_str()).unwrap_or("");
                                return Err(format!("{provider} login poll reddedildi: code={c} {msg}"));
                            }
                            if let Some(pdata) = body.get("data") {
                                let pstatus = pdata.get("status").and_then(|v| v.as_str()).unwrap_or("");
                                match pstatus {
                                    "ready" => {
                                        let access_token = pdata
                                            .get(provider)
                                            .and_then(|p| p.get("access_token"))
                                            .and_then(|v| v.as_str())
                                            .map(|s| s.trim().to_string())
                                            .filter(|s| !s.is_empty())
                                            .ok_or_else(|| {
                                                format!("{provider} poll yanıtında access_token eksik")
                                            })?;
                                        let jwt = pdata
                                            .get("token")
                                            .and_then(|v| v.as_str())
                                            .map(|s| s.trim().to_string())
                                            .filter(|s| !s.is_empty());
                                        let user_id = pdata
                                            .get("user")
                                            .and_then(|u| u.get("user_id"))
                                            .and_then(|v| v.as_str())
                                            .map(|s| s.to_string());
                                        break OAuthTokens {
                                            access_token,
                                            user_id,
                                            jwt,
                                        };
                                    }
                                    "failed" => {
                                        return Err("Yetkilendirme başarısız oldu. Tekrar deneyin.".into());
                                    }
                                    "pending" => {}
                                    other => {
                                        return Err(format!("Beklenmeyen poll durumu: {other}"));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Err(_) => {
                // Retry transient network errors as pending.
            }
        }

        let step = Duration::from_millis(250);
        let sleep_until = Instant::now() + Duration::from_secs(poll_interval_sec);
        while Instant::now() < sleep_until && Instant::now() < deadline {
            if cancel.load(Ordering::SeqCst) {
                return Err("Giriş iptal edildi".into());
            }
            std::thread::sleep(step);
        }
    };

    resolve_coding_plan_credential(
        &client,
        &tokens.access_token,
        provider,
        tokens.user_id,
        tokens.jwt,
    )
}

pub fn resolve_coding_plan_credential(
    client: &reqwest::blocking::Client,
    access_token: &str,
    provider: &str,
    user_id: Option<String>,
    jwt: Option<String>,
) -> Result<Credential, String> {
    if provider == "zai" {
        let resp = client
            .post("https://api.z.ai/api/auth/z/login")
            .header("Content-Type", "application/json")
            .json(&json!({ "token": access_token }))
            .send()
            .map_err(|e| format!("z/login ağ hatası: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("z/login başarısız: {}", resp.status()));
        }
        let body: Value = resp.json().map_err(|e| format!("z/login JSON hatası: {e}"))?;
        let biz_token = body
            .get("access_token")
            .or_else(|| body.get("accessToken"))
            .or_else(|| body.pointer("/data/access_token"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "z/login yanıtında access_token eksik".to_string())?
            .to_string();

        let host = "https://api.z.ai";
        let auth = format!("Bearer {biz_token}");
        let (org_id, project_id) = resolve_customer_info(client, host, &auth)?;
        let api_key = find_or_create_api_key(client, host, &auth, &org_id, &project_id)?;
        let secret = get_secret_key(client, host, &auth, &org_id, &project_id, &api_key)?;
        if secret.is_empty() {
            return Err("zai API key secretKey boş döndü".into());
        }
        Ok(Credential {
            api_key,
            secret: Some(secret),
            provider: "zai".into(),
            expires_at: None,
            user_id,
            jwt,
            oauth_access_token: Some(access_token.to_string()),
        })
    } else {
        let host = "https://bigmodel.cn";
        let auth = access_token.to_string();
        let (org_id, project_id) = resolve_customer_info(client, host, &auth)?;
        let api_key = find_or_create_api_key(client, host, &auth, &org_id, &project_id)?;
        let mut full_key = api_key.clone();
        if let Ok(sec) = get_secret_key(client, host, &auth, &org_id, &project_id, &api_key) {
            if !sec.is_empty() {
                full_key = format!("{api_key}.{sec}");
            }
        }
        Ok(Credential {
            api_key: full_key,
            secret: None,
            provider: "bigmodel".into(),
            expires_at: None,
            user_id,
            jwt,
            oauth_access_token: Some(access_token.to_string()),
        })
    }
}

fn request_biz_api(
    client: &reqwest::blocking::Client,
    method: reqwest::Method,
    url: &str,
    authorization: &str,
    body: Option<Value>,
) -> Result<Value, String> {
    let mut req = client
        .request(method, url)
        .header("Authorization", authorization)
        .header("Content-Type", "application/json");
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req.send().map_err(|e| format!("Biz API ağ hatası ({url}): {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Biz API {url} başarısız: {}", resp.status()));
    }
    let parsed: Value = resp.json().map_err(|e| format!("Biz API JSON hatası: {e}"))?;
    let code_ok = match parsed.get("code").or_else(|| parsed.get("status")) {
        None | Some(Value::Null) => true,
        Some(Value::Number(n)) => n.as_i64() == Some(0) || n.as_i64() == Some(200),
        Some(Value::String(s)) => s == "0" || s == "200",
        _ => false,
    };
    if !code_ok {
        let msg = parsed.get("msg").and_then(|v| v.as_str()).unwrap_or("Biz API hatası");
        return Err(msg.to_string());
    }
    Ok(parsed.get("data").cloned().unwrap_or(parsed))
}

fn resolve_customer_info(
    client: &reqwest::blocking::Client,
    host: &str,
    authorization: &str,
) -> Result<(String, String), String> {
    let data = request_biz_api(
        client,
        reqwest::Method::GET,
        &format!("{host}/api/biz/customer/getCustomerInfo"),
        authorization,
        None,
    )?;
    let orgs = data
        .get("organizations")
        .or_else(|| data.get("orgs"))
        .and_then(|v| v.as_array())
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "Kuruluş (organization) bulunamadı".to_string())?;

    let org = orgs
        .iter()
        .find(|o| {
            let name = o
                .get("organizationName")
                .or_else(|| o.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            name.contains(DEFAULT_ORG_MARKER)
        })
        .unwrap_or(&orgs[0]);

    let org_id = org
        .get("organizationId")
        .or_else(|| org.get("id"))
        .or_else(|| org.get("orgId"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "organizationId bulunamadı".to_string())?
        .to_string();

    let projects = org
        .get("projects")
        .and_then(|v| v.as_array())
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "Varsayılan kuruluşta proje bulunamadı".to_string())?;

    let project = projects
        .iter()
        .find(|p| {
            let name = p
                .get("projectName")
                .or_else(|| p.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            name.contains(DEFAULT_PROJECT_MARKER)
        })
        .unwrap_or(&projects[0]);

    let project_id = project
        .get("projectId")
        .or_else(|| project.get("id"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "projectId bulunamadı".to_string())?
        .to_string();

    Ok((org_id, project_id))
}

fn find_or_create_api_key(
    client: &reqwest::blocking::Client,
    host: &str,
    authorization: &str,
    org_id: &str,
    project_id: &str,
) -> Result<String, String> {
    let list_url = format!("{host}/api/biz/v1/organization/{org_id}/projects/{project_id}/api_keys");
    if let Ok(existing) = request_biz_api(client, reqwest::Method::GET, &list_url, authorization, None)
    {
        if let Some(arr) = existing.as_array() {
            if let Some(found) = arr.iter().find(|k| {
                k.get("name").and_then(|v| v.as_str()) == Some(ZAI_API_KEY_NAME)
            }) {
                if let Some(key) = found.get("apiKey").and_then(|v| v.as_str()) {
                    if !key.is_empty() {
                        return Ok(key.to_string());
                    }
                }
            }
        }
    }

    let created = request_biz_api(
        client,
        reqwest::Method::POST,
        &list_url,
        authorization,
        Some(json!({ "name": ZAI_API_KEY_NAME })),
    )?;
    created
        .get("apiKey")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .ok_or_else(|| "API key oluşturma yanıtında apiKey eksik".to_string())
}

fn get_secret_key(
    client: &reqwest::blocking::Client,
    host: &str,
    authorization: &str,
    org_id: &str,
    project_id: &str,
    api_key: &str,
) -> Result<String, String> {
    let encoded_key: String = url::form_urlencoded::byte_serialize(api_key.as_bytes()).collect();
    let url = format!(
        "{host}/api/biz/v1/organization/{org_id}/projects/{project_id}/api_keys/copy/{encoded_key}"
    );
    let data = request_biz_api(client, reqwest::Method::GET, &url, authorization, None)?;
    Ok(data
        .get("secretKey")
        .or_else(|| data.get("secret_key"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string())
}

fn host_zcode_v2_dir() -> Option<PathBuf> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()?;
    Some(PathBuf::from(home).join(".zcode").join("v2"))
}

pub fn try_read_host_zcode_device_mid() -> Option<String> {
    let p = host_zcode_v2_dir()?.join("telemetry-state.json");
    let text = std::fs::read_to_string(p).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v.get("deviceMid")
        .and_then(|d| d.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

pub fn try_read_host_zcode_access_token(provider: &str) -> Option<String> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()?;
    let cred_path = PathBuf::from(&home)
        .join(".zcode")
        .join("v2")
        .join("credentials.json");
    let text = std::fs::read_to_string(cred_path).ok()?;
    let raw: Value = serde_json::from_str(&text).ok()?;
    let key_name = if provider == "bigmodel" {
        "oauth:bigmodel:access_token"
    } else {
        "oauth:zai:access_token"
    };
    let enc = raw.get(key_name)?.as_str()?;
    let rest = enc.strip_prefix("enc:v1:")?;
    let parts: Vec<&str> = rest.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let iv = b64.decode(parts[0]).ok()?;
    let tag = b64.decode(parts[1]).ok()?;
    let ct = b64.decode(parts[2]).ok()?;
    if iv.len() != 12 || tag.len() != 16 {
        return None;
    }

    let username = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "unknown".into());
    let plat = if cfg!(windows) { "win32" } else { "linux" };
    let secret = format!("zcode-credential-fallback:{plat}:{home}:{username}");
    let key_bytes = Sha256::digest(secret.as_bytes());

    let cipher = Aes256Gcm::new_from_slice(&key_bytes).ok()?;
    let mut combined = Vec::with_capacity(ct.len() + tag.len());
    combined.extend_from_slice(&ct);
    combined.extend_from_slice(&tag);
    let plain = cipher
        .decrypt(Nonce::from_slice(&iv), combined.as_slice())
        .ok()?;
    let token = String::from_utf8(plain).ok()?.trim().to_string();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}
