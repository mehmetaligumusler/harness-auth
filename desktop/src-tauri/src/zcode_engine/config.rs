//! ZCode proxy configuration, model catalog, and hot-reload watcher.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::yamlpatch;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerConfig {
    pub port: u16,
    pub host: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            port: 8317,
            host: "127.0.0.1".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AuthConfig {
    pub proxy_api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderEndpointConfig {
    pub anthropic_base: String,
    pub openai_base: String,
}

impl Default for ProviderEndpointConfig {
    fn default() -> Self {
        Self {
            anthropic_base: "https://api.z.ai/api/anthropic".into(),
            openai_base: "https://api.z.ai/api/coding/paas/v4".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IdentityConfig {
    pub app_version: String,
    pub source_title: String,
    pub referer_origin: String,
    pub device_mid: Option<String>,
}

impl Default for IdentityConfig {
    fn default() -> Self {
        Self {
            app_version: "3.15.1".into(),
            source_title: "cli".into(),
            referer_origin: "https://zcode.z.ai".into(),
            device_mid: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EndpointRoutingConfig {
    pub enabled: bool,
    pub origin: String,
}

impl Default for EndpointRoutingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            origin: "https://zcode.z.ai".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClientSigningConfig {
    pub enabled: bool,
}

impl Default for ClientSigningConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HighspeedConfig {
    pub enabled: bool,
    pub origin: String,
    pub models: Vec<String>,
}

impl Default for HighspeedConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            origin: "https://zcode.z.ai".into(),
            models: vec!["glm-5.3".into(), "glm-5.2".into(), "glm-5.1".into()],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaimConfig {
    pub origin: String,
}

impl Default for ClaimConfig {
    fn default() -> Self {
        Self {
            origin: "https://zcode.z.ai".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlanSwitchRule {
    pub limits: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EngineConfig {
    pub server: ServerConfig,
    pub auth: AuthConfig,
    pub provider: String,
    pub plan: String,
    pub plan_auto_switch: bool,
    pub plan_priority: Vec<String>,
    pub plan_poll_interval_sec: u64,
    pub plan_switch_rules: Option<HashMap<String, PlanSwitchRule>>,
    pub providers: HashMap<String, ProviderEndpointConfig>,
    pub default_model: String,
    pub models: Vec<String>,
    pub identity: IdentityConfig,
    pub endpoint_routing: EndpointRoutingConfig,
    pub client_signing: ClientSigningConfig,
    pub highspeed: HighspeedConfig,
    pub claim: ClaimConfig,
    pub batch_as_stream: Option<bool>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        let mut providers = HashMap::new();
        providers.insert(
            "zai".into(),
            ProviderEndpointConfig {
                anthropic_base: "https://api.z.ai/api/anthropic".into(),
                openai_base: "https://api.z.ai/api/coding/paas/v4".into(),
            },
        );
        providers.insert(
            "bigmodel".into(),
            ProviderEndpointConfig {
                anthropic_base: "https://open.bigmodel.cn/api/anthropic".into(),
                openai_base: "https://open.bigmodel.cn/api/coding/paas/v4".into(),
            },
        );
        Self {
            server: ServerConfig::default(),
            auth: AuthConfig::default(),
            provider: "zai".into(),
            plan: "coding-plan".into(),
            plan_auto_switch: false,
            plan_priority: vec!["start-plan".into(), "coding-plan".into()],
            plan_poll_interval_sec: 30,
            plan_switch_rules: None,
            providers,
            default_model: "glm-5.3".into(),
            models: vec!["glm-5.3".into(), "glm-5.3-flash".into()],
            identity: IdentityConfig::default(),
            endpoint_routing: EndpointRoutingConfig::default(),
            client_signing: ClientSigningConfig::default(),
            highspeed: HighspeedConfig::default(),
            claim: ClaimConfig::default(),
            batch_as_stream: Some(true),
        }
    }
}

impl EngineConfig {
    pub fn active_provider_endpoints(&self) -> ProviderEndpointConfig {
        self.providers
            .get(&self.provider)
            .cloned()
            .unwrap_or_else(|| {
                if self.provider == "bigmodel" {
                    ProviderEndpointConfig {
                        anthropic_base: "https://open.bigmodel.cn/api/anthropic".into(),
                        openai_base: "https://open.bigmodel.cn/api/coding/paas/v4".into(),
                    }
                } else {
                    ProviderEndpointConfig::default()
                }
            })
    }

    pub fn provider_endpoints(&self, provider: &str) -> ProviderEndpointConfig {
        self.providers.get(provider).cloned().unwrap_or_else(|| {
            if provider == "bigmodel" {
                ProviderEndpointConfig {
                    anthropic_base: "https://open.bigmodel.cn/api/anthropic".into(),
                    openai_base: "https://open.bigmodel.cn/api/coding/paas/v4".into(),
                }
            } else {
                ProviderEndpointConfig::default()
            }
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ModelDef {
    pub id: &'static str,
    pub name: &'static str,
    pub context_window: u64,
    pub max_output_tokens: Option<u64>,
    pub reasoning: bool,
    pub vision: bool,
}

pub const MODELS: &[ModelDef] = &[
    ModelDef { id: "glm-5.3", name: "GLM 5.3", context_window: 1_000_000, max_output_tokens: Some(128_000), reasoning: true, vision: false },
    ModelDef { id: "glm-5.3-flash", name: "GLM 5.3 Flash", context_window: 1_000_000, max_output_tokens: Some(128_000), reasoning: true, vision: true },
    ModelDef { id: "glm-5.2", name: "GLM 5.2", context_window: 1_000_000, max_output_tokens: Some(128_000), reasoning: true, vision: false },
    ModelDef { id: "glm-5.1", name: "GLM 5.1", context_window: 200_000, max_output_tokens: Some(64_000), reasoning: true, vision: false },
    ModelDef { id: "glm-5", name: "GLM 5", context_window: 200_000, max_output_tokens: Some(64_000), reasoning: true, vision: false },
    ModelDef { id: "glm-5-turbo", name: "GLM 5 Turbo", context_window: 200_000, max_output_tokens: Some(64_000), reasoning: true, vision: false },
    ModelDef { id: "glm-5v-turbo", name: "GLM 5V Turbo", context_window: 200_000, max_output_tokens: Some(131_072), reasoning: false, vision: true },
    ModelDef { id: "glm-4.7", name: "GLM 4.7", context_window: 200_000, max_output_tokens: Some(131_072), reasoning: true, vision: false },
    ModelDef { id: "glm-4.6", name: "GLM 4.6", context_window: 200_000, max_output_tokens: Some(131_072), reasoning: true, vision: false },
    ModelDef { id: "glm-4.6v", name: "GLM 4.6V", context_window: 131_072, max_output_tokens: Some(32_768), reasoning: false, vision: true },
    ModelDef { id: "glm-4.5-air", name: "GLM 4.5 Air", context_window: 131_072, max_output_tokens: Some(98_304), reasoning: true, vision: false },
];

pub const ADVERTISED_MODEL_IDS: &[&str] = &["glm-5.3", "glm-5.3-flash"];

pub fn advertised_models() -> Vec<ModelDef> {
    MODELS
        .iter()
        .copied()
        .filter(|m| ADVERTISED_MODEL_IDS.contains(&m.id))
        .collect()
}

pub fn find_model(id: &str) -> Option<ModelDef> {
    let lower = id.trim().to_ascii_lowercase();
    MODELS.iter().copied().find(|m| m.id == lower)
}

pub fn load_config(path: &Path) -> Result<EngineConfig, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("config okunamadı: {e}"))?;
    let mut cfg: EngineConfig =
        serde_yaml::from_str(&text).map_err(|e| format!("config çözümlenemedi: {e}"))?;

    if cfg.provider != "zai" && cfg.provider != "bigmodel" {
        cfg.provider = "zai".into();
    }
    if cfg.plan != "coding-plan" && cfg.plan != "start-plan" {
        cfg.plan = "coding-plan".into();
    }
    if cfg.plan_priority.len() != 2 {
        cfg.plan_priority = vec!["start-plan".into(), "coding-plan".into()];
    }
    if cfg.plan_poll_interval_sec < 5 {
        cfg.plan_poll_interval_sec = 30;
    }

    let missing_mid = cfg
        .identity
        .device_mid
        .as_deref()
        .map(|s| s.trim().is_empty())
        .unwrap_or(true);
    if missing_mid {
        let mid = super::oauth::try_read_host_zcode_device_mid()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        cfg.identity.device_mid = Some(mid.clone());
        let patched = yamlpatch::patch_yaml(
            &text,
            &[yamlpatch::update_under("identity", "deviceMid", format!("\"{mid}\""))],
        );
        if serde_yaml::from_str::<serde_yaml::Value>(&patched).is_ok() {
            let _ = std::fs::write(path, patched);
        }
    }

    Ok(cfg)
}

pub struct ConfigReloader {
    path: PathBuf,
    last_mtime: Option<SystemTime>,
    last_check: Instant,
}

impl ConfigReloader {
    pub fn new(path: PathBuf) -> Self {
        let last_mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        Self {
            path,
            last_mtime,
            last_check: Instant::now(),
        }
    }

    pub fn maybe_reload(&mut self) -> Option<EngineConfig> {
        if self.last_check.elapsed() < Duration::from_millis(300) {
            return None;
        }
        self.last_check = Instant::now();
        let mtime = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok()?;
        if self.last_mtime == Some(mtime) {
            return None;
        }
        if let Ok(cfg) = load_config(&self.path) {
            self.last_mtime = Some(mtime);
            return Some(cfg);
        }
        None
    }
}
