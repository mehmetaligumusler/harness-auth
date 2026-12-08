//! Live quota snapshot from both ZCode upstream planes (billing + coding monitor).

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use super::config::{EngineConfig, IdentityConfig};
use super::identity::{billing_platform, build_identity_headers};
use super::oauth::Credential;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaBalanceEntry {
    pub show_name: String,
    pub remaining_units: f64,
    pub total_units: f64,
    pub used_units: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaPlanEntitlement {
    pub show_name: String,
    pub grant_units: f64,
    pub unit_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_at: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaPlanEntry {
    pub plan_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub entitlements: Vec<QuotaPlanEntitlement>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaCodingLimit {
    #[serde(rename = "type")]
    pub limit_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percentage: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_reset_time: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaCodingPlan {
    pub level: Option<String>,
    pub limits: Vec<QuotaCodingLimit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JwtAgeInfo {
    pub age_hours: f64,
    pub issued_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaSnapshot {
    pub provider: String,
    pub server_time: i64,
    pub jwt: Option<JwtAgeInfo>,
    pub balances: Vec<QuotaBalanceEntry>,
    pub claimable_plans: Vec<QuotaPlanEntry>,
    pub coding_plan: Option<QuotaCodingPlan>,
    pub errors: Vec<String>,
}

pub fn inspect_jwt(jwt: &str) -> Option<JwtAgeInfo> {
    let parts: Vec<&str> = jwt.split('.').collect();
    if parts.len() < 2 {
        return None;
    }
    let payload_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(parts[1])
        .ok()?;
    let v: Value = serde_json::from_slice(&payload_bytes).ok()?;
    let iat = v.get("iat")?.as_i64()?;
    let now_sec = chrono::Utc::now().timestamp();
    let age_hours = ((now_sec - iat).max(0) as f64) / 3600.0;
    let rounded = (age_hours * 100.0).round() / 100.0;
    Some(JwtAgeInfo {
        age_hours: rounded,
        issued_at: iat,
    })
}

fn to_finite_f64(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                t.parse::<f64>().ok().filter(|x| x.is_finite())
            }
        }
        _ => None,
    }
}

fn is_successful_envelope(v: &Value) -> bool {
    if v.get("success").and_then(|s| s.as_bool()) == Some(false) {
        return false;
    }
    match v.get("code") {
        None | Some(Value::Null) => true,
        Some(Value::Number(n)) => matches!(n.as_i64(), Some(0) | Some(200)),
        _ => false,
    }
}

fn envelope_error_text(v: &Value) -> String {
    let code = v
        .get("code")
        .and_then(|c| c.as_i64())
        .map(|c| c.to_string())
        .unwrap_or_default();
    let msg = v.get("msg").and_then(|m| m.as_str()).unwrap_or("");
    format!("{code} {msg}").trim().to_string()
}

fn coding_origin(config: &EngineConfig, provider: &str) -> Option<String> {
    let ep = config.provider_endpoints(provider);
    let url = Url::parse(&ep.openai_base).ok()?;
    Some(url.origin().ascii_serialization())
}

fn billing_headers(jwt: &str, identity: &IdentityConfig) -> Vec<(String, String)> {
    let mut hdrs: Vec<(String, String)> = build_identity_headers(identity)
        .into_iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("X-ZCode-Agent"))
        .collect();
    hdrs.push(("authorization".into(), format!("Bearer {jwt}")));
    hdrs.push(("Accept".into(), "application/json".into()));
    hdrs
}

fn billing_path(path: &str, app_version: &str) -> String {
    let enc_ver: String = url::form_urlencoded::byte_serialize(app_version.as_bytes()).collect();
    let plat = billing_platform();
    let enc_plat: String = url::form_urlencoded::byte_serialize(plat.as_bytes()).collect();
    format!("{path}?app_version={enc_ver}&platform={enc_plat}")
}

async fn fetch_billing(
    client: &reqwest::Client,
    origin: &str,
    path: &str,
    headers: &[(String, String)],
) -> Value {
    let url = format!("{}{}", origin.trim_end_matches('/'), path);
    let mut req = client.get(&url);
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            serde_json::from_str::<Value>(&text).unwrap_or_else(|_| {
                let snippet: String = text.chars().take(120).collect();
                serde_json::json!({ "code": status, "msg": snippet })
            })
        }
        Err(e) => {
            let snippet: String = e.to_string().chars().take(120).collect();
            serde_json::json!({ "code": -1, "msg": snippet })
        }
    }
}

pub fn parse_balance_entries(data: Option<&Value>) -> Vec<QuotaBalanceEntry> {
    let Some(rows) = data.and_then(|d| d.get("balances")).and_then(|b| b.as_array()) else {
        return Vec::new();
    };
    rows.iter()
        .map(|b| {
            let show_name = b
                .get("show_name")
                .or_else(|| b.get("showName"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let remaining_units =
                to_finite_f64(b.get("remaining_units").or_else(|| b.get("remainingUnits")))
                    .unwrap_or(0.0);
            let total_units =
                to_finite_f64(b.get("total_units").or_else(|| b.get("totalUnits"))).unwrap_or(0.0);
            let used_units =
                to_finite_f64(b.get("used_units").or_else(|| b.get("usedUnits"))).unwrap_or(0.0);
            let unit_type = b
                .get("unit_type")
                .or_else(|| b.get("unitType"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
            let expires_at = to_finite_f64(b.get("expires_at").or_else(|| b.get("expiresAt")));
            QuotaBalanceEntry {
                show_name,
                remaining_units,
                total_units,
                used_units,
                unit_type,
                expires_at,
            }
        })
        .collect()
}

pub fn parse_coding_limit(e: &Value) -> Option<QuotaCodingLimit> {
    let ltype = e.get("type")?.as_str()?.trim();
    if ltype.is_empty() {
        return None;
    }
    let total = to_finite_f64(e.get("number"));
    let used = to_finite_f64(e.get("usage"));
    let remaining = to_finite_f64(e.get("remaining"));
    if total.is_none() && used.is_none() && remaining.is_none() {
        return None;
    }
    let percentage = to_finite_f64(e.get("percentage"));
    let next_reset_time =
        to_finite_f64(e.get("next_reset_time").or_else(|| e.get("nextResetTime")));
    let unit = e
        .get("unit")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    Some(QuotaCodingLimit {
        limit_type: ltype.to_string(),
        unit,
        total,
        used,
        remaining,
        percentage,
        next_reset_time,
    })
}

pub async fn fetch_start_plan_balance(
    client: &reqwest::Client,
    config: &EngineConfig,
    cred: &Credential,
) -> Option<Result<Vec<QuotaBalanceEntry>, String>> {
    let jwt = cred.jwt.as_deref().filter(|s| !s.trim().is_empty())?;
    let origin = if config.claim.origin.trim().is_empty() {
        "https://zcode.z.ai"
    } else {
        config.claim.origin.trim()
    };
    let hdrs = billing_headers(jwt, &config.identity);
    let path = billing_path("/api/v1/zcode-plan/billing/balance", &config.identity.app_version);
    let env = fetch_billing(client, origin, &path, &hdrs).await;
    if !is_successful_envelope(&env) {
        return Some(Err(format!("balance: {}", envelope_error_text(&env))));
    }
    Some(Ok(parse_balance_entries(env.get("data"))))
}

pub async fn fetch_coding_plan_usage(
    client: &reqwest::Client,
    config: &EngineConfig,
    cred: &Credential,
) -> Option<Result<QuotaCodingPlan, String>> {
    let c_origin = coding_origin(config, &cred.provider)?;
    let hdrs = vec![
        ("authorization".into(), cred.credential_string()),
        ("accept".into(), "application/json".into()),
    ];
    let env = fetch_billing(client, &c_origin, "/api/monitor/usage/quota/limit", &hdrs).await;
    if !is_successful_envelope(&env) {
        return Some(Err(format!("coding: {}", envelope_error_text(&env))));
    }
    let data = env.get("data").unwrap_or(&Value::Null);
    let level = data
        .get("level")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let limits = data
        .get("limits")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(parse_coding_limit).collect())
        .unwrap_or_default();
    Some(Ok(QuotaCodingPlan { level, limits }))
}

pub async fn collect_quota_snapshot(
    client: &reqwest::Client,
    config: &EngineConfig,
    cred: &Credential,
) -> QuotaSnapshot {
    let jwt_info = cred.jwt.as_deref().and_then(inspect_jwt);
    let origin = if config.claim.origin.trim().is_empty() {
        "https://zcode.z.ai"
    } else {
        config.claim.origin.trim()
    };

    let mut errors = Vec::new();
    let mut balance_env: Option<Value> = None;
    let mut preview_env: Option<Value> = None;

    if let Some(jwt) = cred.jwt.as_deref().filter(|s| !s.trim().is_empty()) {
        let hdrs = billing_headers(jwt, &config.identity);
        let bal_path =
            billing_path("/api/v1/zcode-plan/billing/balance", &config.identity.app_version);
        let prev_path =
            billing_path("/api/v1/zcode-plan/billing/preview", &config.identity.app_version);
        let (b, p) = tokio::join!(
            fetch_billing(client, origin, &bal_path, &hdrs),
            fetch_billing(client, origin, &prev_path, &hdrs),
        );
        if !is_successful_envelope(&b) {
            errors.push(format!("balance: {}", envelope_error_text(&b)));
        }
        if !is_successful_envelope(&p) {
            errors.push(format!("preview: {}", envelope_error_text(&p)));
        }
        balance_env = Some(b);
        preview_env = Some(p);
    } else {
        errors.push("balance: no plan JWT — credits plane unavailable (re-login to capture it)".into());
    }

    let mut coding_plan = None;
    if let Some(res) = fetch_coding_plan_usage(client, config, cred).await {
        match res {
            Ok(cp) => coding_plan = Some(cp),
            Err(e) => errors.push(e),
        }
    }

    let bal_data = balance_env.as_ref().and_then(|e| e.get("data"));
    let server_time = to_finite_f64(bal_data.and_then(|d| d.get("server_time")))
        .map(|n| n as i64)
        .unwrap_or_else(|| chrono::Utc::now().timestamp());
    let balances = parse_balance_entries(bal_data);

    let mut claimable_plans = Vec::new();
    if let Some(plans) = preview_env
        .as_ref()
        .and_then(|e| e.get("data"))
        .and_then(|d| d.get("plans"))
        .and_then(|p| p.as_array())
    {
        for p in plans {
            let plan_id = p
                .get("plan_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = p
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(&plan_id)
                .to_string();
            let description = p
                .get("description")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
            let entitlements = p
                .get("entitlements")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|ent| QuotaPlanEntitlement {
                            show_name: ent
                                .get("show_name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            grant_units: to_finite_f64(
                                ent.get("grant_units").or_else(|| ent.get("grantUnits")),
                            )
                            .unwrap_or(0.0),
                            unit_type: ent
                                .get("unit_type")
                                .or_else(|| ent.get("unitType"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("token")
                                .to_string(),
                            effective_at: to_finite_f64(
                                ent.get("effective_at").or_else(|| ent.get("effectiveAt")),
                            ),
                        })
                        .collect()
                })
                .unwrap_or_default();
            claimable_plans.push(QuotaPlanEntry {
                plan_id,
                name,
                description,
                entitlements,
            });
        }
    }

    QuotaSnapshot {
        provider: config.provider.clone(),
        server_time,
        jwt: jwt_info,
        balances,
        claimable_plans,
        coding_plan,
        errors,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_coding_limit_rows() {
        let row = serde_json::json!({
            "type": "TOKENS_LIMIT",
            "number": 1000,
            "usage": 250,
            "remaining": 750,
            "percentage": 25,
            "next_reset_time": 1700000000
        });
        let parsed = parse_coding_limit(&row).unwrap();
        assert_eq!(parsed.limit_type, "TOKENS_LIMIT");
        assert_eq!(parsed.remaining, Some(750.0));
        assert_eq!(parsed.percentage, Some(25.0));
    }
}
