use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::harness::{atomic_write, detect_cli, launch_in_terminal, mask_secret, user_home, CliInfo};
use crate::unified_vault::{UnifiedAccount, UnifiedVault};

#[derive(Debug, Clone)]
pub struct HermesPaths {
    pub home: PathBuf,
    pub config_yaml: PathBuf,
    pub env_file: PathBuf,
    pub auth_json: PathBuf,
}

impl HermesPaths {
    pub fn from_home(home: PathBuf) -> Self {
        let config_yaml = home.join("config.yaml");
        let env_file = home.join(".env");
        let auth_json = home.join("auth.json");
        Self {
            home,
            config_yaml,
            env_file,
            auth_json,
        }
    }

    pub fn live() -> Self {
        if let Ok(custom_home) = std::env::var("HERMES_HOME") {
            let trimmed = custom_home.trim();
            if !trimmed.is_empty() {
                return Self::from_home(PathBuf::from(trimmed));
            }
        }
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let trimmed = local_app_data.trim();
            if !trimmed.is_empty() {
                let candidate = PathBuf::from(trimmed).join("hermes");
                if candidate.is_dir() {
                    return Self::from_home(candidate);
                }
            }
        }
        let fallback = user_home().unwrap_or_else(|_| std::env::temp_dir());
        Self::from_home(fallback.join(".hermes"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HermesLiveState {
    pub cli: CliInfo,
    pub home_dir: String,
    pub config_path: String,
    pub env_path: String,
    pub config_exists: bool,
    pub model_default: Option<String>,
    pub model_provider: Option<String>,
    pub model_base_url: Option<String>,
    pub key_env_name: Option<String>,
    pub active_method: Option<String>,
    pub api_key_masked: Option<String>,
    pub has_api_key: bool,
    pub gateway_autostart_ready: bool,
}

pub fn detect_hermes_cli() -> CliInfo {
    let live = HermesPaths::live();
    let mut candidates = vec![live.home.join("bin").join("hermes.exe")];
    if let Ok(home) = user_home() {
        candidates.push(home.join(".hermes").join("bin").join("hermes.exe"));
        candidates.push(home.join(".local").join("bin").join("hermes.exe"));
    }
    detect_cli("hermes", &candidates)
}

pub fn inspect_live() -> HermesLiveState {
    inspect_live_at(&HermesPaths::live(), detect_hermes_cli())
}

#[derive(Debug, Default)]
struct ParsedModelBlock {
    default_model: Option<String>,
    provider: Option<String>,
    base_url: Option<String>,
    key_env: Option<String>,
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        return trimmed[1..trimmed.len() - 1].to_string();
    }
    trimmed.to_string()
}

fn format_yaml_scalar(value: &str) -> String {
    if value.is_empty()
        || value.contains(':')
        || value.contains('#')
        || value.starts_with(' ')
        || value.ends_with(' ')
    {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

fn parse_hermes_model_block(content: &str) -> ParsedModelBlock {
    let mut parsed = ParsedModelBlock::default();
    let mut in_model = false;

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let is_top_level = !line.starts_with(' ') && !line.starts_with('\t');
        if is_top_level {
            if trimmed == "model:" || trimmed.starts_with("model:") {
                in_model = true;
                continue;
            } else if in_model {
                break;
            } else {
                continue;
            }
        }

        if !in_model {
            continue;
        }

        if let Some((key, val)) = trimmed.split_once(':') {
            let k = key.trim();
            let v = unquote_yaml_scalar(val);
            if v.is_empty() {
                continue;
            }
            match k {
                "default" => parsed.default_model = Some(v),
                "provider" => parsed.provider = Some(v),
                "base_url" => parsed.base_url = Some(v),
                "key_env" => parsed.key_env = Some(v),
                _ => {}
            }
        }
    }

    parsed
}

pub fn patch_hermes_model_yaml(
    existing: &str,
    default_model: &str,
    provider: &str,
    base_url: Option<&str>,
    key_env: Option<&str>,
) -> String {
    let mut replacement = vec![
        "model:".to_string(),
        format!("  default: {}", format_yaml_scalar(default_model)),
        format!("  provider: {}", format_yaml_scalar(provider)),
    ];
    if let Some(url) = base_url.map(str::trim).filter(|s| !s.is_empty()) {
        replacement.push(format!("  base_url: {}", format_yaml_scalar(url)));
    }
    if let Some(env_name) = key_env.map(str::trim).filter(|s| !s.is_empty()) {
        replacement.push(format!("  key_env: {}", format_yaml_scalar(env_name)));
    }

    let lines: Vec<&str> = existing.lines().collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + replacement.len());
    let mut in_model = false;
    let mut replaced = false;

    for raw_line in lines {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        let is_top_level =
            !trimmed.is_empty() && !trimmed.starts_with('#') && !line.starts_with(' ') && !line.starts_with('\t');

        if in_model {
            if is_top_level {
                in_model = false;
                out.push(line.to_string());
            }
            continue;
        }

        if is_top_level && (trimmed == "model:" || trimmed.starts_with("model:")) {
            out.extend(replacement.iter().cloned());
            in_model = true;
            replaced = true;
            continue;
        }

        out.push(line.to_string());
    }

    if !replaced {
        if !out.is_empty() && !out.last().is_some_and(|l| l.is_empty()) {
            out.push(String::new());
        }
        out.extend(replacement);
    }

    let mut joined = out.join("\n");
    if !joined.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

fn parse_env_map(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim();
        if let Some((key, val)) = line.split_once('=') {
            let k = key.trim();
            if k.is_empty() {
                continue;
            }
            let mut v = val.trim().to_string();
            if v.len() >= 2
                && ((v.starts_with('"') && v.ends_with('"'))
                    || (v.starts_with('\'') && v.ends_with('\'')))
            {
                v = v[1..v.len() - 1].to_string();
            }
            map.insert(k.to_string(), v);
        }
    }
    map
}

pub fn upsert_env_keys(existing: &str, updates: &[(&str, Option<&str>)]) -> String {
    let mut remaining: BTreeMap<&str, Option<&str>> = BTreeMap::new();
    for (k, v) in updates {
        remaining.insert(*k, *v);
    }

    let mut out: Vec<String> = Vec::new();
    for raw_line in existing.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            out.push(line.to_string());
            continue;
        }
        let without_export = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
        if let Some((key, _)) = without_export.split_once('=') {
            let k = key.trim();
            if let Some(target_val) = remaining.remove(k) {
                if let Some(v) = target_val {
                    out.push(format!("{k}={v}"));
                }
                continue;
            }
        }
        out.push(line.to_string());
    }

    for (k, v_opt) in remaining {
        if let Some(v) = v_opt {
            out.push(format!("{k}={v}"));
        }
    }

    let mut joined = out.join("\n");
    if !joined.is_empty() && !joined.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

fn first_nonempty_env<'a>(env_map: &'a BTreeMap<String, String>, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(val) = env_map.get(*key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

pub fn inspect_live_at(paths: &HermesPaths, cli: CliInfo) -> HermesLiveState {
    let config_content = fs::read_to_string(&paths.config_yaml).unwrap_or_default();
    let config_exists = paths.config_yaml.exists();
    let model = parse_hermes_model_block(&config_content);

    let env_content = fs::read_to_string(&paths.env_file).unwrap_or_default();
    let env_map = parse_env_map(&env_content);

    let provider = model.provider.as_deref().unwrap_or("");
    let base_url = model.base_url.as_deref().unwrap_or("");
    let key_env = model.key_env.as_deref().unwrap_or("");

    let is_local_proxy = base_url.contains("127.0.0.1")
        || base_url.contains("localhost")
        || key_env == "HARNESSAUTH_ZCODE_KEY";

    let (active_method, resolved_key) = if provider == "zai" || base_url.contains("api.z.ai") {
        let key = first_nonempty_env(&env_map, &["GLM_API_KEY", "ZAI_API_KEY", "Z_AI_API_KEY"]);
        (key.map(|_| "z_api".to_string()), key)
    } else if is_local_proxy {
        let mut candidates: Vec<&str> = Vec::new();
        if !key_env.is_empty() {
            candidates.push(key_env);
        }
        candidates.extend(["HARNESSAUTH_ZCODE_KEY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY"]);
        let key = first_nonempty_env(&env_map, &candidates);
        (key.map(|_| "zcode_oauth".to_string()), key)
    } else if provider == "anthropic" || base_url.contains("anthropic.com") {
        if let Some(oauth_tok) = first_nonempty_env(&env_map, &["CLAUDE_CODE_OAUTH_TOKEN"]) {
            (Some("claude_oauth".to_string()), Some(oauth_tok))
        } else {
            let api_key = first_nonempty_env(&env_map, &["ANTHROPIC_API_KEY", "ANTHROPIC_TOKEN"]);
            (api_key.map(|_| "provider_api".to_string()), api_key)
        }
    } else if base_url.contains("generativelanguage.googleapis.com") {
        let key = first_nonempty_env(&env_map, &["GEMINI_API_KEY", "GOOGLE_API_KEY"]);
        (key.map(|_| "provider_api".to_string()), key)
    } else if provider == "openai-api" {
        let key = first_nonempty_env(&env_map, &["OPENAI_API_KEY"]);
        (key.map(|_| "provider_api".to_string()), key)
    } else if provider == "openrouter" {
        let key = first_nonempty_env(&env_map, &["OPENROUTER_API_KEY"]);
        (key.map(|_| "provider_api".to_string()), key)
    } else if provider == "deepseek" {
        let key = first_nonempty_env(&env_map, &["DEEPSEEK_API_KEY"]);
        (key.map(|_| "provider_api".to_string()), key)
    } else if provider == "xai" {
        let key = first_nonempty_env(&env_map, &["XAI_API_KEY"]);
        (key.map(|_| "provider_api".to_string()), key)
    } else if provider == "nvidia" {
        let key = first_nonempty_env(&env_map, &["NVIDIA_API_KEY"]);
        (key.map(|_| "provider_api".to_string()), key)
    } else if provider == "custom" || !base_url.is_empty() {
        let mut candidates: Vec<&str> = Vec::new();
        if !key_env.is_empty() {
            candidates.push(key_env);
        }
        candidates.extend(["HARNESSAUTH_CUSTOM_KEY", "CUSTOM_API_KEY", "OPENAI_API_KEY"]);
        let key = first_nonempty_env(&env_map, &candidates);
        (
            if key.is_some() || !base_url.is_empty() {
                Some("custom_provider".to_string())
            } else {
                None
            },
            key,
        )
    } else {
        (None, None)
    };

    let has_api_key = resolved_key.is_some();
    let api_key_masked = resolved_key.map(mask_secret);
    let gateway_autostart_ready = paths
        .home
        .join("gateway-service")
        .join("Hermes_Gateway.vbs")
        .is_file();

    HermesLiveState {
        cli,
        home_dir: paths.home.to_string_lossy().to_string(),
        config_path: paths.config_yaml.to_string_lossy().to_string(),
        env_path: paths.env_file.to_string_lossy().to_string(),
        config_exists,
        model_default: model.default_model,
        model_provider: model.provider,
        model_base_url: model.base_url,
        key_env_name: model.key_env,
        active_method,
        api_key_masked,
        has_api_key,
        gateway_autostart_ready,
    }
}

fn extract_claude_oauth_token(account: &UnifiedAccount, vault_key: &[u8; 32]) -> Result<String, String> {
    let payload = account.decrypt_payload(vault_key)?;
    if let Some(tok) = payload
        .get("claudeAiOauth")
        .and_then(|o| o.get("accessToken"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(tok.to_string());
    }
    if let Some(tok) = payload
        .get("accessToken")
        .or_else(|| payload.get("access_token"))
        .or_else(|| payload.get("apiKey"))
        .or_else(|| payload.get("api_key"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(tok.to_string());
    }
    Err("Claude OAuth erişim belirteci bulunamadı".into())
}

pub fn activate_hermes_account(
    account: &UnifiedAccount,
    vault_key: &[u8; 32],
    proxy_base_url: Option<&str>,
    proxy_token: Option<&str>,
    model_override: Option<&str>,
) -> Result<HermesLiveState, String> {
    activate_hermes_account_at(
        &HermesPaths::live(),
        account,
        vault_key,
        proxy_base_url,
        proxy_token,
        model_override,
    )
}

pub fn activate_hermes_account_at(
    paths: &HermesPaths,
    account: &UnifiedAccount,
    vault_key: &[u8; 32],
    proxy_base_url: Option<&str>,
    proxy_token: Option<&str>,
    model_override: Option<&str>,
) -> Result<HermesLiveState, String> {
    fs::create_dir_all(&paths.home)
        .map_err(|e| format!("Hermes klasörü oluşturulamadı ({}): {e}", paths.home.display()))?;

    let existing_yaml = fs::read_to_string(&paths.config_yaml).unwrap_or_default();
    let existing_env = fs::read_to_string(&paths.env_file).unwrap_or_default();

    let requested_model = model_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| account.default_model.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .or_else(|| account.models.first().map(|m| m.id.trim()).filter(|s| !s.is_empty()));

    let (next_yaml, next_env) = match account.kind.as_str() {
        "z_api" => {
            let api_key = account.extract_api_key(vault_key)?;
            let api_key = api_key.trim();
            if api_key.is_empty() {
                return Err("Z.ai API anahtarı boş.".to_string());
            }
            let model = requested_model.unwrap_or("glm-5-turbo");
            let raw_base = account
                .base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("https://api.z.ai/api/paas/v4");
            let base_url = if raw_base.contains("api.z.ai/api/anthropic") {
                "https://api.z.ai/api/paas/v4"
            } else {
                raw_base
            };
            let yaml = patch_hermes_model_yaml(&existing_yaml, model, "zai", Some(base_url), None);
            let env = upsert_env_keys(
                &existing_env,
                &[
                    ("GLM_API_KEY", Some(api_key)),
                    ("HARNESSAUTH_ZCODE_KEY", None),
                    ("HARNESSAUTH_CUSTOM_KEY", None),
                ],
            );
            (yaml, env)
        }
        "zcode_oauth" => {
            let base_url = proxy_base_url
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "ZCode proxy URL'i eksik.".to_string())?;
            let token = proxy_token
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "ZCode proxy token eksik.".to_string())?;
            let model = requested_model.unwrap_or("glm-5");
            let yaml = patch_hermes_model_yaml(
                &existing_yaml,
                model,
                "anthropic",
                Some(base_url),
                None,
            );
            let env = upsert_env_keys(
                &existing_env,
                &[
                    ("ANTHROPIC_API_KEY", Some(token)),
                    ("ANTHROPIC_BASE_URL", Some(base_url)),
                    ("HARNESSAUTH_ZCODE_KEY", None),
                    ("HARNESSAUTH_CUSTOM_KEY", None),
                ],
            );
            (yaml, env)
        }
        "custom_provider" => {
            let base_url = account
                .base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Özel model için Base URL gerekli.".to_string())?;
            let model = requested_model.unwrap_or("custom-model");
            let api_key_owned = account.extract_api_key(vault_key).unwrap_or_default();
            let api_key = (!api_key_owned.trim().is_empty()).then_some(api_key_owned.trim());
            let yaml = patch_hermes_model_yaml(
                &existing_yaml,
                model,
                "custom",
                Some(base_url),
                api_key.map(|_| "HARNESSAUTH_CUSTOM_KEY"),
            );
            let env = upsert_env_keys(
                &existing_env,
                &[
                    ("HARNESSAUTH_CUSTOM_KEY", api_key),
                    ("HARNESSAUTH_ZCODE_KEY", None),
                ],
            );
            (yaml, env)
        }
        "claude_oauth" => {
            let token = extract_claude_oauth_token(account, vault_key)?;
            let model = requested_model.unwrap_or("claude-sonnet-4-6");
            let yaml = patch_hermes_model_yaml(&existing_yaml, model, "anthropic", None, None);
            let env = upsert_env_keys(
                &existing_env,
                &[
                    ("CLAUDE_CODE_OAUTH_TOKEN", Some(token.as_str())),
                    ("ANTHROPIC_API_KEY", None),
                    ("ANTHROPIC_BASE_URL", None),
                    ("HARNESSAUTH_ZCODE_KEY", None),
                    ("HARNESSAUTH_CUSTOM_KEY", None),
                ],
            );
            (yaml, env)
        }
        "provider_api" => {
            let api_key = account.extract_api_key(vault_key)?;
            let api_key = api_key.trim();
            if api_key.is_empty() {
                return Err("Sağlayıcı API anahtarı boş.".to_string());
            }
            match account.provider.as_str() {
                "anthropic" => {
                    let model = requested_model.unwrap_or("claude-sonnet-4-6");
                    let yaml = patch_hermes_model_yaml(&existing_yaml, model, "anthropic", None, None);
                    let env = upsert_env_keys(
                        &existing_env,
                        &[
                            ("ANTHROPIC_API_KEY", Some(api_key)),
                            ("ANTHROPIC_BASE_URL", None),
                            ("CLAUDE_CODE_OAUTH_TOKEN", None),
                            ("HARNESSAUTH_ZCODE_KEY", None),
                            ("HARNESSAUTH_CUSTOM_KEY", None),
                        ],
                    );
                    (yaml, env)
                }
                "google" => {
                    let model = requested_model.unwrap_or("gemini-2.5-pro");
                    let base = account
                        .base_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("https://generativelanguage.googleapis.com/v1beta/openai/");
                    let yaml = patch_hermes_model_yaml(
                        &existing_yaml,
                        model,
                        "custom",
                        Some(base),
                        Some("GEMINI_API_KEY"),
                    );
                    let env = upsert_env_keys(
                        &existing_env,
                        &[
                            ("GEMINI_API_KEY", Some(api_key)),
                            ("GOOGLE_API_KEY", Some(api_key)),
                            ("HARNESSAUTH_ZCODE_KEY", None),
                            ("HARNESSAUTH_CUSTOM_KEY", None),
                        ],
                    );
                    (yaml, env)
                }
                "openai" => {
                    let model = requested_model.unwrap_or("gpt-5.4");
                    let yaml = patch_hermes_model_yaml(&existing_yaml, model, "openai-api", None, None);
                    let env = upsert_env_keys(
                        &existing_env,
                        &[
                            ("OPENAI_API_KEY", Some(api_key)),
                            ("HARNESSAUTH_ZCODE_KEY", None),
                            ("HARNESSAUTH_CUSTOM_KEY", None),
                        ],
                    );
                    (yaml, env)
                }
                "openrouter" => {
                    let model = requested_model.unwrap_or("anthropic/claude-sonnet-4");
                    let yaml = patch_hermes_model_yaml(&existing_yaml, model, "openrouter", None, None);
                    let env = upsert_env_keys(
                        &existing_env,
                        &[
                            ("OPENROUTER_API_KEY", Some(api_key)),
                            ("HARNESSAUTH_ZCODE_KEY", None),
                            ("HARNESSAUTH_CUSTOM_KEY", None),
                        ],
                    );
                    (yaml, env)
                }
                "deepseek" => {
                    let model = requested_model.unwrap_or("deepseek-chat");
                    let yaml = patch_hermes_model_yaml(&existing_yaml, model, "deepseek", None, None);
                    let env = upsert_env_keys(
                        &existing_env,
                        &[
                            ("DEEPSEEK_API_KEY", Some(api_key)),
                            ("HARNESSAUTH_ZCODE_KEY", None),
                            ("HARNESSAUTH_CUSTOM_KEY", None),
                        ],
                    );
                    (yaml, env)
                }
                "xai" => {
                    let model = requested_model.unwrap_or("grok-4");
                    let yaml = patch_hermes_model_yaml(&existing_yaml, model, "xai", None, None);
                    let env = upsert_env_keys(
                        &existing_env,
                        &[
                            ("XAI_API_KEY", Some(api_key)),
                            ("HARNESSAUTH_ZCODE_KEY", None),
                            ("HARNESSAUTH_CUSTOM_KEY", None),
                        ],
                    );
                    (yaml, env)
                }
                "nvidia" => {
                    let model = requested_model.unwrap_or("meta/llama-3.3-70b-instruct");
                    let yaml = patch_hermes_model_yaml(&existing_yaml, model, "nvidia", None, None);
                    let env = upsert_env_keys(
                        &existing_env,
                        &[
                            ("NVIDIA_API_KEY", Some(api_key)),
                            ("HARNESSAUTH_ZCODE_KEY", None),
                            ("HARNESSAUTH_CUSTOM_KEY", None),
                        ],
                    );
                    (yaml, env)
                }
                other => return Err(format!("Hermes için desteklenmeyen sağlayıcı: {other}")),
            }
        }
        other => {
            return Err(format!("Hermes için desteklenmeyen hesap türü: {other}"));
        }
    };

    atomic_write(&paths.config_yaml, &next_yaml)?;
    atomic_write(&paths.env_file, &next_env)?;

    Ok(inspect_live_at(paths, detect_hermes_cli()))
}

pub fn disable() -> Result<(), String> {
    disable_at(&HermesPaths::live())
}

pub fn disable_at(paths: &HermesPaths) -> Result<(), String> {
    if !paths.env_file.exists() {
        return Ok(());
    }
    let existing_env = fs::read_to_string(&paths.env_file).unwrap_or_default();
    let next_env = upsert_env_keys(
        &existing_env,
        &[
            ("GLM_API_KEY", None),
            ("HARNESSAUTH_ZCODE_KEY", None),
            ("HARNESSAUTH_CUSTOM_KEY", None),
            ("CLAUDE_CODE_OAUTH_TOKEN", None),
            ("ANTHROPIC_API_KEY", None),
            ("ANTHROPIC_BASE_URL", None),
            ("GEMINI_API_KEY", None),
            ("GOOGLE_API_KEY", None),
            ("OPENAI_API_KEY", None),
            ("OPENROUTER_API_KEY", None),
            ("DEEPSEEK_API_KEY", None),
            ("XAI_API_KEY", None),
            ("NVIDIA_API_KEY", None),
        ],
    );
    atomic_write(&paths.env_file, &next_env)
}

pub fn import_hermes_into_vault(vault: &mut UnifiedVault, vault_key: &[u8; 32]) -> Vec<String> {
    let paths = HermesPaths::live();
    if !paths.env_file.exists() && !paths.config_yaml.exists() {
        return Vec::new();
    }

    let mut imported = Vec::new();
    let config_content = fs::read_to_string(&paths.config_yaml).unwrap_or_default();
    let model = parse_hermes_model_block(&config_content);
    let env_content = fs::read_to_string(&paths.env_file).unwrap_or_default();
    let env_map = parse_env_map(&env_content);

    if let Some(zai_key) = first_nonempty_env(&env_map, &["GLM_API_KEY", "ZAI_API_KEY", "Z_AI_API_KEY"]) {
        let already = vault
            .accounts
            .iter()
            .filter(|a| a.kind == "z_api")
            .any(|a| a.extract_api_key(vault_key).ok().as_deref() == Some(zai_key));
        if !already {
            if let Ok(mut acc) = UnifiedAccount::from_z_api_key(
                "Hermes Z.ai Key",
                "zai",
                zai_key,
                model.base_url.as_deref().or(Some("https://api.z.ai/api/paas/v4")),
                vault_key,
            ) {
                acc.default_model = model
                    .default_model
                    .clone()
                    .or_else(|| Some("glm-5-turbo".to_string()));
                imported.push(format!("Hermes Z.ai API Key ({})", mask_secret(zai_key)));
                vault.accounts.push(acc);
            }
        }
    }

    imported
}

pub fn launch_hermes_folder(launches_dir: &Path, folder: &Path) -> Result<(), String> {
    launch_in_terminal(launches_dir, "Hermes Agent", folder, &[], "hermes", true).map(|_| ())
}

pub fn restart_hermes_gateway() -> Result<(), String> {
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/d", "/c", "hermes", "gateway", "restart"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }

    if let Ok(out) = cmd.output() {
        if out.status.success() {
            return Ok(());
        }
    }

    let vbs = HermesPaths::live()
        .home
        .join("gateway-service")
        .join("Hermes_Gateway.vbs");
    if vbs.is_file() {
        let mut wscript = Command::new("wscript.exe");
        wscript.args(["//B", "//Nologo"]).arg(&vbs);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            wscript.creation_flags(0x0800_0000);
        }
        wscript
            .spawn()
            .map_err(|e| format!("Hermes Gateway başlatılamadı: {e}"))?;
        return Ok(());
    }

    Err("Hermes Gateway yeniden başlatılamadı (`hermes gateway restart` başarısız)".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_key() -> [u8; 32] {
        [7u8; 32]
    }

    fn temp_hermes_paths(name: &str) -> HermesPaths {
        let dir = std::env::temp_dir().join(format!(
            "harnessauth_hermes_test_{name}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        HermesPaths::from_home(dir)
    }

    #[test]
    fn patch_yaml_preserves_unicode_personalities_and_other_sections() {
        let initial = "\
model:
  default: old-model
  provider: zai
  base_url: https://api.z.ai/api/paas/v4
terminal:
  backend: local
agent:
  personalities:
    kawaii: (◕‿◕)
    hype: 🔥💪😤🚀
";
        let updated = patch_hermes_model_yaml(
            initial,
            "glm-5",
            "custom",
            Some("http://127.0.0.1:4312/v1"),
            Some("HARNESSAUTH_ZCODE_KEY"),
        );

        assert!(updated.contains("default: glm-5"));
        assert!(updated.contains("provider: custom"));
        assert!(updated.contains("base_url: \"http://127.0.0.1:4312/v1\""));
        assert!(updated.contains("key_env: HARNESSAUTH_ZCODE_KEY"));
        assert!(updated.contains("backend: local"));
        assert!(updated.contains("kawaii: (◕‿◕)"));
        assert!(updated.contains("hype: 🔥💪😤🚀"));
        assert!(!updated.contains("old-model"));
    }

    #[test]
    fn upsert_env_preserves_unrelated_keys() {
        let initial = "# Hermes secrets\nFIRECRAWL_API_KEY=fc-123\nGLM_API_KEY=old-key\nTELEGRAM_BOT_TOKEN=tg-999\n";
        let updated = upsert_env_keys(
            initial,
            &[
                ("GLM_API_KEY", Some("new-zai-key")),
                ("HARNESSAUTH_ZCODE_KEY", Some("proxy-tok")),
            ],
        );
        assert!(updated.contains("# Hermes secrets"));
        assert!(updated.contains("FIRECRAWL_API_KEY=fc-123"));
        assert!(updated.contains("TELEGRAM_BOT_TOKEN=tg-999"));
        assert!(updated.contains("GLM_API_KEY=new-zai-key"));
        assert!(updated.contains("HARNESSAUTH_ZCODE_KEY=proxy-tok"));
        assert!(!updated.contains("old-key"));
    }

    #[test]
    fn activate_z_api_and_custom_and_disable_roundtrip() {
        let key = test_key();
        let paths = temp_hermes_paths("roundtrip");
        fs::write(&paths.env_file, "FIRECRAWL_API_KEY=keep-me\n").unwrap();

        let z_acc = UnifiedAccount::from_z_api_key(
            "Z.ai Main",
            "zai",
            "zai-secret-1234",
            Some("https://api.z.ai/api/paas/v4"),
            &key,
        )
        .unwrap();
        let state =
            activate_hermes_account_at(&paths, &z_acc, &key, None, None, Some("glm-5-turbo")).unwrap();
        assert_eq!(state.active_method.as_deref(), Some("z_api"));
        assert_eq!(state.model_default.as_deref(), Some("glm-5-turbo"));
        assert_eq!(state.model_provider.as_deref(), Some("zai"));
        assert!(state.has_api_key);

        let custom = UnifiedAccount::from_custom_provider(
            "Local Qwen",
            "local-qwen",
            "@ai-sdk/openai-compatible",
            "https://example.trycloudflare.com/v1",
            "sk-custom-9999",
            Some("qwen3.5-9b".into()),
            vec![],
            &key,
        )
        .unwrap();
        let state2 = activate_hermes_account_at(&paths, &custom, &key, None, None, None).unwrap();
        assert_eq!(state2.active_method.as_deref(), Some("custom_provider"));
        assert_eq!(state2.model_default.as_deref(), Some("qwen3.5-9b"));
        assert_eq!(state2.key_env_name.as_deref(), Some("HARNESSAUTH_CUSTOM_KEY"));

        disable_at(&paths).unwrap();
        let env_after = fs::read_to_string(&paths.env_file).unwrap();
        assert!(env_after.contains("FIRECRAWL_API_KEY=keep-me"));
        assert!(!env_after.contains("HARNESSAUTH_CUSTOM_KEY"));

        let _ = fs::remove_dir_all(&paths.home);
    }

    #[test]
    fn activate_provider_api_google_and_anthropic_preserves_telegram() {
        let key = test_key();
        let paths = temp_hermes_paths("provider_api");
        fs::write(
            &paths.env_file,
            "TELEGRAM_BOT_TOKEN=tg-123456\nFIRECRAWL_API_KEY=fc-keep\n",
        )
        .unwrap();

        let google = UnifiedAccount::from_provider_api(
            "Google Gemini",
            "google",
            "AIzaSy-test-key-9876",
            Some("gemini-2.5-pro".into()),
            None,
            &key,
        )
        .unwrap();
        let st_google = activate_hermes_account_at(&paths, &google, &key, None, None, None).unwrap();
        assert_eq!(st_google.active_method.as_deref(), Some("provider_api"));
        assert_eq!(st_google.model_default.as_deref(), Some("gemini-2.5-pro"));
        assert_eq!(st_google.key_env_name.as_deref(), Some("GEMINI_API_KEY"));

        let anth = UnifiedAccount::from_provider_api(
            "Anthropic API",
            "anthropic",
            "sk-ant-api03-test-5555",
            Some("claude-sonnet-4-6".into()),
            None,
            &key,
        )
        .unwrap();
        let st_anth = activate_hermes_account_at(&paths, &anth, &key, None, None, None).unwrap();
        assert_eq!(st_anth.active_method.as_deref(), Some("provider_api"));
        assert_eq!(st_anth.model_provider.as_deref(), Some("anthropic"));

        disable_at(&paths).unwrap();
        let env_after = fs::read_to_string(&paths.env_file).unwrap();
        assert!(env_after.contains("TELEGRAM_BOT_TOKEN=tg-123456"));
        assert!(env_after.contains("FIRECRAWL_API_KEY=fc-keep"));
        assert!(!env_after.contains("ANTHROPIC_API_KEY"));
        assert!(!env_after.contains("GEMINI_API_KEY"));

        let _ = fs::remove_dir_all(&paths.home);
    }
}
