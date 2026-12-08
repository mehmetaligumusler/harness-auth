//! Configurable plan auto-switch (`coding-plan` <-> `start-plan`) and fallback.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::Mutex;

use super::config::EngineConfig;
use super::oauth::Credential;
use super::quota::{
    fetch_coding_plan_usage, fetch_start_plan_balance, QuotaBalanceEntry, QuotaCodingLimit,
};

const FALLBACK_COOLDOWN: Duration = Duration::from_secs(600);
const EPOCH_MS_THRESHOLD: f64 = 1e12;

#[derive(Default)]
struct PlanAutoState {
    effective: Option<String>,
    fallback_cooldown_until: Option<Instant>,
    usable: Option<HashMap<String, bool>>,
}

pub struct PlanAutoManager {
    state: Mutex<PlanAutoState>,
}

impl Default for PlanAutoManager {
    fn default() -> Self {
        Self {
            state: Mutex::new(PlanAutoState::default()),
        }
    }
}

impl PlanAutoManager {
    pub async fn active_plan(&self, config: &EngineConfig) -> String {
        if !config.plan_auto_switch {
            return config.plan.clone();
        }
        let guard = self.state.lock().await;
        if let Some(eff) = &guard.effective {
            return eff.clone();
        }
        let p0 = config
            .plan_priority
            .first()
            .cloned()
            .unwrap_or_else(|| "start-plan".into());
        if guard
            .fallback_cooldown_until
            .map(|u| Instant::now() < u)
            .unwrap_or(false)
        {
            return next_plan_in_priority(&config.plan_priority, &p0).unwrap_or(p0);
        }
        p0
    }

    pub async fn next_fallback_target(
        &self,
        config: &EngineConfig,
        current_plan: &str,
    ) -> Option<String> {
        let target = next_plan_in_priority(&config.plan_priority, current_plan)?;
        let guard = self.state.lock().await;
        if let Some(usable) = &guard.usable {
            if usable.get(&target) == Some(&false) {
                return None;
            }
        }
        Some(target)
    }

    pub async fn note_fallback(&self, target: &str) {
        let mut guard = self.state.lock().await;
        guard.fallback_cooldown_until = Some(Instant::now() + FALLBACK_COOLDOWN);
        guard.effective = Some(target.to_string());
    }

    pub async fn poll_once(
        &self,
        client: &reqwest::Client,
        config: &EngineConfig,
        cred: &Credential,
    ) {
        if !config.plan_auto_switch {
            return;
        }
        let start_usable = match fetch_start_plan_balance(client, config, cred).await {
            Some(Ok(balances)) => has_usable_balance(&balances),
            Some(Err(_)) => false,
            None => false,
        };
        let coding_usable_flag = match fetch_coding_plan_usage(client, config, cred).await {
            Some(Ok(usage)) => coding_usable(&usage.limits, watched_limits(config, "coding-plan")),
            _ => true, // fail-open
        };

        let mut map = HashMap::new();
        map.insert("start-plan".into(), start_usable);
        map.insert("coding-plan".into(), coding_usable_flag);

        let chosen = config
            .plan_priority
            .iter()
            .find(|p| map.get(*p).copied().unwrap_or(false))
            .cloned()
            .or_else(|| config.plan_priority.first().cloned());

        let mut guard = self.state.lock().await;
        guard.usable = Some(map);
        if guard
            .fallback_cooldown_until
            .map(|u| Instant::now() >= u)
            .unwrap_or(true)
        {
            guard.effective = chosen;
        }
    }
}

pub fn next_plan_in_priority(priority: &[String], current: &str) -> Option<String> {
    let idx = priority.iter().position(|p| p == current)?;
    priority.get(idx + 1).cloned()
}

pub fn should_fallback_plan(status: u16, plan: &str) -> bool {
    if plan == "start-plan" {
        matches!(status, 401 | 402 | 403 | 429 | 502 | 504)
    } else {
        status == 429
    }
}

pub fn is_start_plan_json_rejection(content_type: &str, body_bytes: &[u8]) -> bool {
    if !content_type.contains("json") || body_bytes.len() > 65536 {
        return false;
    }
    let Ok(v) = serde_json::from_slice::<Value>(body_bytes) else {
        return false;
    };
    if v.get("success").and_then(|s| s.as_bool()) == Some(false) {
        return true;
    }
    if let Some(code) = v.get("code").and_then(|c| c.as_i64()) {
        return code != 0 && code != 200 && code != 3007;
    }
    false
}

fn watched_limits<'a>(config: &'a EngineConfig, plan: &str) -> Vec<&'a str> {
    if let Some(rules) = &config.plan_switch_rules {
        if let Some(rule) = rules.get(plan) {
            return rule.limits.iter().map(String::as_str).collect();
        }
    }
    vec!["TOKENS_LIMIT", "TIME_LIMIT", "WEEK_LIMIT"]
}

fn has_usable_balance(entries: &[QuotaBalanceEntry]) -> bool {
    let now_ms = chrono::Utc::now().timestamp_millis() as f64;
    entries.iter().any(|e| {
        if e.remaining_units <= 0.0 {
            return false;
        }
        match e.expires_at {
            None => true,
            Some(exp) => {
                let ms = if exp > EPOCH_MS_THRESHOLD {
                    exp
                } else {
                    exp * 1000.0
                };
                ms > now_ms
            }
        }
    })
}

fn coding_usable(limits: &[QuotaCodingLimit], watch_types: Vec<&str>) -> bool {
    watch_types.into_iter().all(|wt| {
        let Some(row) = limits.iter().find(|l| l.limit_type == wt) else {
            return true;
        };
        if let Some(rem) = row.remaining {
            return rem > 0.0;
        }
        if let (Some(u), Some(t)) = (row.used, row.total) {
            return u < t;
        }
        true
    })
}
