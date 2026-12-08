//! Client Request Signing V4 — HKDF + HMAC-SHA256 handshake, AES-256-GCM
//! private-key decryption, Ed25519 request signatures, and 8-bit SHA-256 PoW.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use ed25519_dalek::{pkcs8::DecodePrivateKey, Signer, SigningKey};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use url::Url;

const HANDSHAKE_PATH: &str = "/api/paas/c1f3a7e2/v2/client";
const APP_ID: &str = "zcode";
const POW_BITS: usize = 8;
const NONCE_BYTES: usize = 16;
const POW_NONCE_BYTES: usize = 12;
const KDF_SALT: &[u8] = b"WD_CLIENT_SIGN_KDF_SALT";
const KDF_INFO_HMAC: &[u8] = b"getSignKey_hmac";
const KDF_INFO_ED25519: &[u8] = b"ed25519_priv";
const HANDSHAKE_METHOD: &str = "get_sign_key";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const MINT_FAILURE_COOLDOWN: Duration = Duration::from_secs(60);

const UNSIGNED_PATHS: &[&str] = &[
    "/api/v1/zcode-plan/anthropic/v1/messages",
    "/api/v1/zcode-plan/chat/completions",
    "/api/v1/off-peak/anthropic/v1/messages",
];

#[derive(Debug, Clone)]
pub struct SigningCredential {
    pub credential: String,
    pub app_version: String,
    pub oauth_access_token: Option<String>,
    pub provider: Option<String>,
}

#[derive(Debug, Clone)]
struct ParsedSigningCredential {
    api_key_id: String,
    secret: String,
    is_access_token: bool,
}

struct SignerState {
    signing_key: Option<SigningKey>,
    bypass: bool,
}

struct CachedProjectJwt {
    credential_key: String,
    jwt: String,
    exp_ms: i64,
}

struct InnerState {
    states: HashMap<String, SignerState>,
    project_jwt: Option<CachedProjectJwt>,
    mint_neg_until: Option<Instant>,
}

pub struct ClientSigningManager {
    client: reqwest::Client,
    inner: Mutex<InnerState>,
}

fn random_hex(bytes_len: usize) -> String {
    let mut buf = vec![0u8; bytes_len];
    rand::thread_rng().fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn hkdf_bytes(secret: &str, info: &[u8]) -> Result<[u8; 32], String> {
    let hk = Hkdf::<Sha256>::new(Some(KDF_SALT), secret.as_bytes());
    let mut okm = [0u8; 32];
    hk.expand(info, &mut okm)
        .map_err(|e| format!("hkdf expand failed: {e}"))?;
    Ok(okm)
}

fn handshake_signature(secret: &str, message: &str) -> Result<String, String> {
    let key_bytes = hkdf_bytes(secret, KDF_INFO_HMAC)?;
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&key_bytes)
        .map_err(|e| format!("hmac init failed: {e}"))?;
    mac.update(message.as_bytes());
    let result = mac.finalize().into_bytes();
    Ok(base64::engine::general_purpose::STANDARD.encode(result))
}

fn decrypt_signing_private_key(
    api_key_id: &str,
    secret: &str,
    private_cipher: &str,
) -> Result<SigningKey, String> {
    let cipher = base64::engine::general_purpose::STANDARD
        .decode(private_cipher.trim())
        .map_err(|_| "invalid base64 privateCipher".to_string())?;
    if cipher.len() <= 12 + 16 {
        return Err("privateCipher too short".into());
    }
    let aes_key_bytes = hkdf_bytes(secret, KDF_INFO_ED25519)?;
    let aes_key = Aes256Gcm::new_from_slice(&aes_key_bytes)
        .map_err(|e| format!("aes init failed: {e}"))?;
    let nonce = Nonce::from_slice(&cipher[..12]);
    let plain = aes_key
        .decrypt(
            nonce,
            Payload {
                msg: &cipher[12..],
                aad: api_key_id.as_bytes(),
            },
        )
        .map_err(|_| "privateCipher decrypt failed".to_string())?;
    let pkcs8_b64 = String::from_utf8(plain).map_err(|_| "private key not utf8".to_string())?;
    let pkcs8_der = base64::engine::general_purpose::STANDARD
        .decode(pkcs8_b64.trim())
        .map_err(|_| "private key pkcs8 base64 invalid".to_string())?;
    SigningKey::from_pkcs8_der(&pkcs8_der)
        .map_err(|e| format!("ed25519 pkcs8 parse failed: {e}"))
}

fn has_leading_zero_bits(bytes: &[u8], bits: usize) -> bool {
    let full_bytes = bits / 8;
    for b in bytes.iter().take(full_bytes) {
        if *b != 0 {
            return false;
        }
    }
    let rem = bits % 8;
    if rem == 0 {
        return true;
    }
    let mask = (255u8 << (8 - rem)) & 255u8;
    (bytes.get(full_bytes).copied().unwrap_or(255) & mask) == 0
}

fn create_proof_of_work(api_key_id: &str, session_id: &str, ts: &str) -> String {
    let seed_digest = Sha256::digest(format!("{api_key_id}\n{APP_ID}\n{session_id}\n{ts}").as_bytes());
    let seed_hex: String = seed_digest.iter().map(|b| format!("{b:02x}")).collect();
    let seed = &seed_hex[..32];
    let nonce = random_hex(POW_NONCE_BYTES);
    for counter in 0..=u32::MAX {
        let candidate = format!("{nonce}{counter:08x}");
        let digest = Sha256::digest(format!("{seed}\n{candidate}").as_bytes());
        if has_leading_zero_bits(&digest, POW_BITS) {
            return candidate;
        }
    }
    nonce
}

fn parse_signing_credential_form(credential: &str) -> Option<ParsedSigningCredential> {
    let segments: Vec<&str> = credential.split('.').collect();
    if segments.len() == 3 && !segments[2].is_empty() {
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let hdr_bytes = b64.decode(segments[0]).ok()?;
        let pay_bytes = b64.decode(segments[1]).ok()?;
        let header: Value = serde_json::from_slice(&hdr_bytes).ok()?;
        let payload: Value = serde_json::from_slice(&pay_bytes).ok()?;
        if header.get("alg").and_then(|v| v.as_str()) != Some("HS256")
            || header.get("sign_type").and_then(|v| v.as_str()) != Some("SIGN")
        {
            return None;
        }
        if payload.get("token_use").and_then(|v| v.as_str()) != Some("project_access") {
            return None;
        }
        let api_key_id = payload.get("api_key")?.as_str()?.trim();
        if api_key_id.is_empty() {
            return None;
        }
        return Some(ParsedSigningCredential {
            api_key_id: api_key_id.to_string(),
            secret: credential.to_string(),
            is_access_token: true,
        });
    }

    let dot = credential.find('.')?;
    if dot == 0 || Some(dot) != credential.rfind('.') {
        return None;
    }
    let api_key_id = &credential[..dot];
    let secret = &credential[dot + 1..];
    if api_key_id.trim().is_empty() || secret.trim().is_empty() {
        return None;
    }
    Some(ParsedSigningCredential {
        api_key_id: api_key_id.to_string(),
        secret: secret.to_string(),
        is_access_token: false,
    })
}

fn is_unsigned_path(pathname: &str) -> bool {
    let trimmed = pathname.trim_end_matches('/');
    UNSIGNED_PATHS.contains(&trimmed)
}

impl ClientSigningManager {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            inner: Mutex::new(InnerState {
                states: HashMap::new(),
                project_jwt: None,
                mint_neg_until: None,
            }),
        }
    }

    pub async fn sign_headers(
        &self,
        url_str: &str,
        pairs: Vec<(String, String)>,
        cred: &SigningCredential,
    ) -> (Vec<(String, String)>, bool) {
        let Ok(parsed) = Url::parse(url_str) else {
            return (pairs, false);
        };
        if parsed.scheme() != "https" || is_unsigned_path(parsed.path()) {
            return (pairs, false);
        }
        if pairs
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("x-client-sig"))
        {
            return (pairs, false);
        }

        let origin = parsed.origin().ascii_serialization();
        let state_key = format!("{origin}\n{}", cred.credential);

        {
            let guard = self.inner.lock().await;
            if guard
                .states
                .get(&state_key)
                .map(|s| s.bypass)
                .unwrap_or(false)
            {
                return (pairs, false);
            }
        }

        let Some(parsed_cred) = self.resolve_parsed_credential(cred, &state_key).await else {
            return (pairs, false);
        };

        let Some(session_id) = pairs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("x-session-id"))
            .map(|(_, v)| v.trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            return (pairs, false);
        };

        let Some(signing_key) = self
            .ensure_signing_key(&state_key, &parsed_cred, &origin)
            .await
        else {
            return (pairs, false);
        };

        let ts = chrono::Utc::now().timestamp_millis().to_string();
        let nonce = random_hex(NONCE_BYTES);
        let pow = create_proof_of_work(&parsed_cred.api_key_id, &session_id, &ts);
        let msg = format!(
            "{}\n{ts}\n{}\n{session_id}\n{nonce}",
            parsed_cred.api_key_id, cred.app_version
        );
        let sig = signing_key.sign(msg.as_bytes());
        let sig_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());

        let mut out: Vec<(String, String)> = pairs
            .into_iter()
            .filter(|(k, _)| {
                let l = k.to_ascii_lowercase();
                !matches!(
                    l.as_str(),
                    "x-client-ts"
                        | "x-client-version"
                        | "x-client-sig"
                        | "x-client-nonce"
                        | "x-app-id"
                        | "x-client-pow"
                        | "x-client-sign-verified"
                        | "x-session-id"
                )
            })
            .collect();

        out.push(("X-Client-Ts".into(), ts));
        out.push(("X-Client-Version".into(), cred.app_version.clone()));
        out.push(("X-Client-Sig".into(), sig_b64));
        out.push(("X-Session-Id".into(), session_id));
        out.push(("X-Client-Nonce".into(), nonce));
        out.push(("X-App-Id".into(), APP_ID.into()));
        out.push(("X-Client-Pow".into(), pow));
        (out, true)
    }

    pub async fn invalidate(&self, url_str: &str, credential: &str) {
        if let Ok(parsed) = Url::parse(url_str) {
            let state_key = format!("{}\n{credential}", parsed.origin().ascii_serialization());
            let mut guard = self.inner.lock().await;
            if let Some(st) = guard.states.get_mut(&state_key) {
                st.signing_key = None;
            }
        }
    }

    pub async fn set_bypass(&self, url_str: &str, credential: &str) {
        if let Ok(parsed) = Url::parse(url_str) {
            let state_key = format!("{}\n{credential}", parsed.origin().ascii_serialization());
            let mut guard = self.inner.lock().await;
            let st = guard.states.entry(state_key).or_insert(SignerState {
                signing_key: None,
                bypass: false,
            });
            st.bypass = true;
            st.signing_key = None;
        }
    }

    pub fn is_verify_failure_body(status: u16, body: &Value) -> bool {
        if status != 401 {
            return false;
        }
        let candidates = [
            body.get("msg").and_then(|v| v.as_str()),
            body.get("reason").and_then(|v| v.as_str()),
            body.pointer("/data/reason").and_then(|v| v.as_str()),
            body.pointer("/error/reason").and_then(|v| v.as_str()),
            body.pointer("/error/message").and_then(|v| v.as_str()),
        ];
        candidates.into_iter().flatten().any(|s| {
            s == "VERIFY_SIGNATURE_INVALID" || s == "VERIFY_APIKEY_EXPIRED"
        })
    }

    async fn resolve_parsed_credential(
        &self,
        cred: &SigningCredential,
        state_key: &str,
    ) -> Option<ParsedSigningCredential> {
        let direct = parse_signing_credential_form(&cred.credential);
        if direct.as_ref().map(|d| d.is_access_token).unwrap_or(false) {
            return direct;
        }
        let oauth_token = cred.oauth_access_token.as_deref()?;
        if cred.provider.as_deref() != Some("bigmodel") {
            return direct;
        }

        let now_ms = chrono::Utc::now().timestamp_millis();
        {
            let guard = self.inner.lock().await;
            if let Some(cached) = &guard.project_jwt {
                if cached.credential_key == cred.credential && cached.exp_ms - 300_000 > now_ms {
                    if let Some(parsed) = parse_signing_credential_form(&cached.jwt) {
                        return Some(parsed);
                    }
                }
            }
            if let Some(neg) = guard.mint_neg_until {
                if Instant::now() < neg {
                    return direct;
                }
            }
        }

        let api_key_id = direct.as_ref().map(|d| d.api_key_id.clone());
        let Some(api_key_id) = api_key_id else {
            return direct;
        };

        if let Some((jwt, exp_ms)) = self.mint_project_jwt(oauth_token, &api_key_id).await {
            if let Some(parsed) = parse_signing_credential_form(&jwt) {
                let mut guard = self.inner.lock().await;
                guard.project_jwt = Some(CachedProjectJwt {
                    credential_key: cred.credential.clone(),
                    jwt,
                    exp_ms,
                });
                if let Some(st) = guard.states.get_mut(state_key) {
                    st.signing_key = None;
                }
                return Some(parsed);
            }
        }

        let mut guard = self.inner.lock().await;
        guard.mint_neg_until = Some(Instant::now() + MINT_FAILURE_COOLDOWN);
        direct
    }

    async fn mint_project_jwt(
        &self,
        oauth_access_token: &str,
        api_key_id: &str,
    ) -> Option<(String, i64)> {
        let bare = oauth_access_token
            .strip_prefix("Bearer ")
            .unwrap_or(oauth_access_token)
            .trim();
        let info_resp = self
            .client
            .get("https://bigmodel.cn/api/biz/customer/getCustomerInfo")
            .timeout(Duration::from_secs(15))
            .header("Authorization", bare)
            .header("Content-Type", "application/json")
            .send()
            .await
            .ok()?;
        let info: Value = info_resp.json().await.ok()?;
        let orgs = info.pointer("/data/organizations")?.as_array()?;
        let mut chosen_org_id = None;
        let mut chosen_proj_id = None;
        for o in orgs {
            let Some(oid) = o.get("organizationId").and_then(|v| v.as_str()) else {
                continue;
            };
            let projects: Vec<&Value> = o
                .get("projects")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter(|p| {
                            p.get("projectType")
                                .and_then(|t| t.as_str().map(str::to_string).or_else(|| t.as_i64().map(|n| n.to_string())))
                                .as_deref()
                                != Some("2")
                        })
                        .collect()
                })
                .unwrap_or_default();
            if projects.is_empty() {
                continue;
            }
            let p = projects
                .iter()
                .find(|p| {
                    let name = p.get("projectName").and_then(|v| v.as_str()).unwrap_or("");
                    name.contains("\u{9ed8}\u{8ba4}\u{9879}\u{76ee}")
                        || name.to_ascii_lowercase().contains("default")
                })
                .unwrap_or(&projects[0]);
            if let Some(pid) = p.get("projectId").and_then(|v| v.as_str()) {
                chosen_org_id = Some(oid.to_string());
                chosen_proj_id = Some(pid.to_string());
                break;
            }
        }
        let (org_id, project_id) = (chosen_org_id?, chosen_proj_id?);
        let url = format!(
            "https://bigmodel.cn/api/biz/v1/organization/{org_id}/projects/{project_id}/api_keys/{api_key_id}/access_tokens"
        );
        let pt_resp = self
            .client
            .post(url)
            .timeout(Duration::from_secs(15))
            .header("Authorization", format!("Bearer {bare}"))
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({ "clientType": "zcode", "clientVersion": "3.15.1" }))
            .send()
            .await
            .ok()?;
        let pt: Value = pt_resp.json().await.ok()?;
        if pt.get("code").and_then(|v| v.as_i64()) != Some(200) {
            return None;
        }
        let jwt = pt.pointer("/data/accessToken")?.as_str()?.to_string();
        let mut exp_ms = chrono::Utc::now().timestamp_millis() + 3600_000;
        if let Some(seg) = jwt.split('.').nth(1) {
            if let Ok(bytes) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(seg) {
                if let Ok(pay) = serde_json::from_slice::<Value>(&bytes) {
                    if let Some(exp) = pay.get("exp").and_then(|v| v.as_i64()) {
                        exp_ms = exp * 1000;
                    }
                }
            }
        }
        Some((jwt, exp_ms))
    }

    async fn ensure_signing_key(
        &self,
        state_key: &str,
        parsed_cred: &ParsedSigningCredential,
        origin: &str,
    ) -> Option<SigningKey> {
        {
            let guard = self.inner.lock().await;
            if let Some(st) = guard.states.get(state_key) {
                if st.bypass {
                    return None;
                }
                if let Some(k) = &st.signing_key {
                    return Some(k.clone());
                }
            }
        }

        let key = self.perform_handshake(parsed_cred, origin).await.ok()?;
        let mut guard = self.inner.lock().await;
        let st = guard
            .states
            .entry(state_key.to_string())
            .or_insert(SignerState {
                signing_key: None,
                bypass: false,
            });
        st.signing_key = Some(key.clone());
        Some(key)
    }

    async fn perform_handshake(
        &self,
        parsed_cred: &ParsedSigningCredential,
        origin: &str,
    ) -> Result<SigningKey, String> {
        let ts = chrono::Utc::now().timestamp_millis().to_string();
        let nonce = random_hex(NONCE_BYTES);
        let msg = format!("{HANDSHAKE_METHOD}\n{}\n{ts}\n{nonce}", parsed_cred.api_key_id);
        let sig = handshake_signature(&parsed_cred.secret, &msg)?;

        let (auth_header, auth_val, body_key) = if parsed_cred.is_access_token {
            (
                format!("Bearer {}", parsed_cred.secret),
                parsed_cred.secret.clone(),
                "accessToken",
            )
        } else {
            let full = format!("{}.{}", parsed_cred.api_key_id, parsed_cred.secret);
            (full.clone(), full, "apiKey")
        };

        let mut body = serde_json::Map::new();
        body.insert(body_key.into(), Value::String(auth_val));
        body.insert("nonce".into(), Value::String(nonce));
        body.insert("sig".into(), Value::String(sig));
        body.insert("ts".into(), Value::String(ts));

        let resp = self
            .client
            .post(format!("{origin}{HANDSHAKE_PATH}"))
            .timeout(HANDSHAKE_TIMEOUT)
            .header("Authorization", auth_header)
            .header("Content-Type", "application/json")
            .json(&Value::Object(body))
            .send()
            .await
            .map_err(|e| format!("handshake network error: {e}"))?;

        if resp.status().as_u16() != 200 {
            return Err(format!("handshake_http_{}", resp.status().as_u16()));
        }
        let env: Value = resp
            .json()
            .await
            .map_err(|e| format!("handshake json error: {e}"))?;
        if env.get("code").and_then(|v| v.as_i64()) != Some(200) {
            return Err("handshake rejected".into());
        }
        let cipher = env
            .pointer("/data/privateCipher")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "handshake omitted privateCipher".to_string())?;
        decrypt_signing_private_key(&parsed_cred.api_key_id, &parsed_cred.secret, cipher)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes_gcm::aead::Aead;
    use ed25519_dalek::pkcs8::EncodePrivateKey;
    use ed25519_dalek::Verifier;

    #[test]
    fn signing_kdf_aes_gcm_ed25519_and_pow_roundtrip() {
        let api_key_id = "ak_test_123";
        let secret = "sec_test_456";
        let sig = handshake_signature(secret, "get_sign_key\nak_test_123\n1000\nabcd").unwrap();
        assert!(!sig.is_empty());

        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pkcs8_der = sk.to_pkcs8_der().unwrap();
        let pkcs8_b64 = base64::engine::general_purpose::STANDARD.encode(pkcs8_der.as_bytes());
        let aes_key_bytes = hkdf_bytes(secret, KDF_INFO_ED25519).unwrap();
        let aes_key = Aes256Gcm::new_from_slice(&aes_key_bytes).unwrap();
        let iv = [3u8; 12];
        let ct = aes_key
            .encrypt(
                Nonce::from_slice(&iv),
                Payload {
                    msg: pkcs8_b64.as_bytes(),
                    aad: api_key_id.as_bytes(),
                },
            )
            .unwrap();
        let mut combined = iv.to_vec();
        combined.extend_from_slice(&ct);
        let cipher_b64 = base64::engine::general_purpose::STANDARD.encode(combined);

        let recovered = decrypt_signing_private_key(api_key_id, secret, &cipher_b64).unwrap();
        let msg = "ak_test_123\n1000\n3.15.1\nsess\nnonce";
        let s = recovered.sign(msg.as_bytes());
        assert!(sk.verifying_key().verify(msg.as_bytes(), &s).is_ok());

        let pow = create_proof_of_work(api_key_id, "sess", "1000");
        assert!(pow.len() == POW_NONCE_BYTES * 2 + 8);
    }
}
