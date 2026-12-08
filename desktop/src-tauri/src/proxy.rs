//! In-process Rust ZCode proxy management.

use std::io::Read;
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use serde::Serialize;

use crate::panel::PanelClient;
use crate::paths::Paths;
use crate::settings::Settings;
use crate::yamlpatch::{self, YamlUpdate};
use crate::zcode_engine::ZCodeEngine;

pub const DEFAULT_PROXY_PORT: u16 = 8317;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// First-run proxy config template. Mirrors the upstream defaults from
/// `src/config/template.ts` with manager-safe values (loopback bind +
/// generated client key).
pub(crate) fn template(port: u16, host: &str, api_key: &str) -> String {
    format!(
        r#"# HarnessAuth tarafindan yonetilen ZCode arka plan servis yapilandirmasi.
# Proxy bu dosyayi okur; identity.deviceMid gibi alanlari kendisi yazar.
server:
  port: {port}
  host: "{host}"

auth:
  # Istemcilerin (Claude Code vb.) proxy'ye erismek icin kullanacagi anahtar.
  proxyApiKey: "{api_key}"

provider: zai
plan: coding-plan

# Otomatik plan gecisi (planPriority sirasina gore).
planAutoSwitch: false

providers:
  zai:
    anthropicBase: "https://api.z.ai/api/anthropic"
    openaiBase: "https://api.z.ai/api/coding/paas/v4"
  bigmodel:
    anthropicBase: "https://open.bigmodel.cn/api/anthropic"
    openaiBase: "https://open.bigmodel.cn/api/coding/paas/v4"

defaultModel: glm-5.3

models:
  - glm-5.3
  - glm-5.3-flash

identity:
  appVersion: "3.15.1"
  sourceTitle: "cli"
  refererOrigin: "https://zcode.z.ai"
  deviceMid: ""

clientIdentity:
  mode: enforce
  ttlSeconds: 900
  maxSessions: 1024

endpointRouting:
  enabled: true
  origin: "https://zcode.z.ai"

clientSigning:
  enabled: true

highspeed:
  enabled: true
  origin: "https://zcode.z.ai"
  models: ["glm-5.3", "glm-5.2", "glm-5.1"]

logging:
  level: info
"#
    )
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedProxy {
    pub child_pid: Option<u32>,
    pub panel_port: u16,
    pub adopted: bool,
    pub started_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyStatus {
    pub process_alive: bool,
    pub adopted: bool,
    pub panel_port: u16,
    pub server_running: bool,
    pub server_port: Option<u16>,
    pub provider: Option<String>,
    pub plan: Option<String>,
    pub logged_in: bool,
    pub configured_port: u16,
    pub endpoint: String,
}

pub fn ensure_proxy_config(paths: &Paths) -> Result<(), String> {
    let cfg = paths.proxy_config();
    if cfg.exists() {
        return Ok(());
    }
    if let Some(dir) = cfg.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    let key = crate::crypto::random_token();
    std::fs::write(&cfg, template(DEFAULT_PROXY_PORT, "127.0.0.1", &key))
        .map_err(|e| format!("config yazılamadı: {e}"))
}

pub fn read_proxy_config(paths: &Paths) -> Result<serde_json::Value, String> {
    let text = std::fs::read_to_string(paths.proxy_config())
        .map_err(|e| format!("config okunamadı: {e}"))?;
    let yaml: serde_yaml::Value =
        serde_yaml::from_str(&text).map_err(|e| format!("config çözümlenemedi: {e}"))?;
    serde_json::to_value(&yaml).map_err(|e| e.to_string())
}

pub fn patch_proxy_config(paths: &Paths, updates: &[YamlUpdate]) -> Result<(), String> {
    let cfg = paths.proxy_config();
    let text = std::fs::read_to_string(&cfg).map_err(|e| format!("config okunamadı: {e}"))?;
    let patched = yamlpatch::patch_yaml(&text, updates);
    // Validate before writing so a bad patch can never corrupt the file.
    serde_yaml::from_str::<serde_yaml::Value>(&patched)
        .map_err(|e| format!("yama sonrası config geçersiz: {e}"))?;
    let tmp = cfg.with_extension("yaml.tmp-manager");
    std::fs::write(&tmp, &patched).map_err(|e| format!("config yazılamadı: {e}"))?;
    std::fs::rename(&tmp, &cfg).map_err(|e| format!("config taşınamadı: {e}"))
}

pub fn config_port(paths: &Paths) -> u16 {
    read_proxy_config(paths)
        .ok()
        .and_then(|v| {
            v.pointer("/server/port")
                .and_then(|p| p.as_u64())
                .map(|p| p as u16)
        })
        .unwrap_or(DEFAULT_PROXY_PORT)
}

pub fn port_in_use(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_err()
}

pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap_or(0)
}

pub fn tail_file(path: &Path, max_lines: usize) -> Vec<String> {
    let mut text = String::new();
    if let Ok(mut f) = std::fs::File::open(path) {
        let _ = f.read_to_string(&mut text);
    }
    let mut lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
    if lines.len() > max_lines {
        lines.drain(..lines.len() - max_lines);
    }
    lines
}

/// Start the native Rust ZCode proxy engine in-process.
pub fn start_in_process_proxy(
    paths: &Paths,
    settings: &Settings,
    secret: &str,
    cred_json: &str,
) -> Result<(Arc<ZCodeEngine>, ManagedProxy), String> {
    ensure_proxy_config(paths)?;
    crate::credstore::write_credential(&paths.proxy_store_dir(), secret, cred_json)?;

    let mut panel_port = settings.panel_port;
    if panel_port == 0 || port_in_use(panel_port) {
        panel_port = free_port();
    }

    let engine = ZCodeEngine::start(
        paths.clone(),
        secret.to_string(),
        panel_port,
        settings.panel_token.clone(),
    )?;
    let actual_panel_port = engine.panel_port();
    let managed = ManagedProxy {
        child_pid: None,
        panel_port: actual_panel_port,
        adopted: false,
        started_at: Some(chrono::Utc::now().timestamp_millis()),
    };
    Ok((engine, managed))
}

pub fn shutdown_in_process_proxy(engine: &ZCodeEngine) {
    engine.shutdown();
}

pub fn status(paths: &Paths, settings: &Settings, managed: &ManagedProxy) -> ProxyStatus {
    let configured_port = config_port(paths);
    let endpoint = format!("http://127.0.0.1:{configured_port}");
    // The panel's `status` snapshots provider/plan at process start; the file
    // watcher applies config edits to live traffic within ~300 ms. The config
    // file is therefore the source of truth for these two fields.
    let file_provider_plan = read_proxy_config(paths).ok().and_then(|c| {
        let p = c.get("provider").and_then(|v| v.as_str()).map(String::from);
        let pl = c.get("plan").and_then(|v| v.as_str()).map(String::from);
        (p.is_some() || pl.is_some()).then_some((p, pl))
    });
    let mut out = ProxyStatus {
        process_alive: false,
        adopted: managed.adopted,
        panel_port: managed.panel_port,
        server_running: false,
        server_port: None,
        provider: None,
        plan: None,
        logged_in: false,
        configured_port,
        endpoint,
    };
    if managed.panel_port == 0 {
        // Also probe the persisted port in case we crashed before saving.
        let panel = PanelClient::new(settings.panel_port, &settings.panel_token);
        if panel.healthz() && panel.status().is_ok() {
            out.process_alive = true;
            out.panel_port = settings.panel_port;
        }
        return out;
    }
    let panel = PanelClient::new(managed.panel_port, &settings.panel_token);
    if !panel.healthz() {
        return out;
    }
    out.process_alive = true;
    if let Ok(st) = panel.status() {
        let port = st.get("proxyPort").and_then(|v| v.as_u64()).unwrap_or(0);
        out.server_running = port > 0;
        out.server_port = if port > 0 { Some(port as u16) } else { None };
        out.logged_in = st.get("loggedIn").and_then(|v| v.as_bool()).unwrap_or(false);
    }
    if let Some((p, pl)) = file_provider_plan {
        out.provider = p.or(out.provider.take());
        out.plan = pl.or(out.plan.take());
    }
    out
}

pub fn kill_pid(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_is_valid_yaml_with_safe_defaults() {
        let t = template(8317, "127.0.0.1", "abc123");
        let v: serde_yaml::Value = serde_yaml::from_str(&t).unwrap();
        assert_eq!(v["server"]["port"].as_u64(), Some(8317));
        assert_eq!(v["server"]["host"].as_str(), Some("127.0.0.1"));
        assert_eq!(v["auth"]["proxyApiKey"].as_str(), Some("abc123"));
        assert_eq!(v["provider"].as_str(), Some("zai"));
        assert_eq!(
            v["providers"]["zai"]["anthropicBase"].as_str(),
            Some("https://api.z.ai/api/anthropic")
        );
        assert_eq!(v["highspeed"]["enabled"].as_bool(), Some(true));
    }

    #[test]
    fn free_port_is_bindable() {
        let p = free_port();
        assert!(p > 0);
        assert!(!port_in_use(p));
    }
}
