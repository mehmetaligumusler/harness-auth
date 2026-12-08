//! ZCode desktop identity, trace, and environment prompt helpers.

use sha2::{Digest, Sha256};

use super::config::IdentityConfig;

pub fn normalize_printable_header_value(raw: Option<&str>) -> Option<String> {
    let v = raw?.trim();
    if v.is_empty() {
        return None;
    }
    if v.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        Some(v.to_string())
    } else {
        None
    }
}

pub fn normalize_os_category(platform: &str) -> &'static str {
    match platform {
        "darwin" => "macos",
        "win32" => "windows",
        _ => "linux",
    }
}

fn default_node_platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        _ => "linux",
    }
}

fn default_node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    }
}

fn default_os_release() -> String {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;
        if let Ok(key) = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        {
            let major: u32 = key.get_value("CurrentMajorVersionNumber").unwrap_or(10);
            let minor: u32 = key.get_value("CurrentMinorVersionNumber").unwrap_or(0);
            let build: String = key
                .get_value("CurrentBuildNumber")
                .unwrap_or_else(|_| "22631".into());
            return format!("{major}.{minor}.{build}");
        }
        "10.0.22631".into()
    }
    #[cfg(not(windows))]
    {
        "6.8.0".into()
    }
}

pub fn billing_platform() -> String {
    let plat = std::env::var("ZCODE_IDENTITY_PLATFORM")
        .ok()
        .and_then(|v| normalize_printable_header_value(Some(&v)))
        .unwrap_or_else(|| default_node_platform().into());
    let arch = std::env::var("ZCODE_IDENTITY_ARCH")
        .ok()
        .and_then(|v| normalize_printable_header_value(Some(&v)))
        .unwrap_or_else(|| default_node_arch().into());
    format!("{plat}-{arch}")
}

struct ResolvedIdentityValues {
    app_version: Option<String>,
    platform: Option<String>,
    platform_for_category: String,
    arch: Option<String>,
    release: Option<String>,
    release_channel: String,
    client_language: Option<String>,
    client_timezone: Option<String>,
    device_mid: Option<String>,
}

fn resolve_identity_values(id: &IdentityConfig) -> ResolvedIdentityValues {
    let env_plat = std::env::var("ZCODE_IDENTITY_PLATFORM").ok();
    let plat_raw = env_plat
        .as_deref()
        .unwrap_or_else(|| default_node_platform());
    let platform = normalize_printable_header_value(Some(plat_raw));

    let env_arch = std::env::var("ZCODE_IDENTITY_ARCH").ok();
    let arch = normalize_printable_header_value(
        env_arch.as_deref().or(Some(default_node_arch())),
    );

    let env_rel = std::env::var("ZCODE_IDENTITY_RELEASE").ok();
    let default_rel = default_os_release();
    let release = normalize_printable_header_value(
        env_rel.as_deref().or(Some(default_rel.as_str())),
    );

    let release_channel = std::env::var("ZCODE_IDENTITY_RELEASE_CHANNEL")
        .ok()
        .and_then(|v| normalize_printable_header_value(Some(&v)))
        .unwrap_or_else(|| {
            if std::env::var("ZCODE_ENV")
                .map(|v| v.trim().eq_ignore_ascii_case("test"))
                .unwrap_or(false)
            {
                "test".into()
            } else {
                "production".into()
            }
        });

    let client_language = std::env::var("ZCODE_IDENTITY_CLIENT_LANGUAGE")
        .ok()
        .and_then(|v| normalize_printable_header_value(Some(&v)))
        .or_else(|| Some("tr-TR".into()));

    let client_timezone = std::env::var("ZCODE_IDENTITY_CLIENT_TIMEZONE")
        .ok()
        .and_then(|v| normalize_printable_header_value(Some(&v)))
        .or_else(|| Some("Europe/Istanbul".into()));

    let device_mid = std::env::var("ZCODE_IDENTITY_DEVICE_MID")
        .ok()
        .and_then(|v| normalize_printable_header_value(Some(&v)))
        .or_else(|| normalize_printable_header_value(id.device_mid.as_deref()));

    ResolvedIdentityValues {
        app_version: normalize_printable_header_value(Some(&id.app_version)),
        platform,
        platform_for_category: plat_raw.to_string(),
        arch,
        release,
        release_channel,
        client_language,
        client_timezone,
        device_mid,
    }
}

/// LLM completion identity headers (`g6n` shape).
pub fn build_llm_identity_headers(id: &IdentityConfig) -> Vec<(String, String)> {
    let v = resolve_identity_values(id);
    let mut out = Vec::with_capacity(11);
    out.push(("HTTP-Referer".into(), id.referer_origin.clone()));
    out.push((
        "User-Agent".into(),
        format!("ZCode/{}", v.app_version.as_deref().unwrap_or("unknown")),
    ));
    if let Some(ver) = v.app_version {
        out.push(("X-ZCode-App-Version".into(), ver));
    }
    out.push(("X-Title".into(), format!("Z Code@{}", id.source_title)));
    out.push(("X-Release-Channel".into(), v.release_channel));
    out.push((
        "X-Client-Language".into(),
        v.client_language.unwrap_or_else(|| "unknown".into()),
    ));
    out.push((
        "X-Client-Timezone".into(),
        v.client_timezone.unwrap_or_else(|| "unknown".into()),
    ));
    out.push(("X-ZCode-Agent".into(), "glm".into()));
    if let (Some(p), Some(a)) = (&v.platform, &v.arch) {
        out.push(("X-Platform".into(), format!("{p}-{a}")));
    }
    out.push((
        "X-Os-Category".into(),
        normalize_os_category(&v.platform_for_category).into(),
    ));
    if let Some(r) = v.release {
        out.push(("X-Os-Version".into(), r));
    }
    out
}

/// Control-plane identity headers (`TV` shape, no `X-ZCode-Agent`, includes `X-Device-Mid`).
pub fn build_identity_headers(id: &IdentityConfig) -> Vec<(String, String)> {
    let v = resolve_identity_values(id);
    let mut out = Vec::with_capacity(11);
    out.push((
        "User-Agent".into(),
        format!("ZCode/{}", v.app_version.as_deref().unwrap_or("unknown")),
    ));
    out.push(("HTTP-Referer".into(), id.referer_origin.clone()));
    out.push(("X-Title".into(), format!("Z Code@{}", id.source_title)));
    if let Some(ver) = v.app_version {
        out.push(("X-ZCode-App-Version".into(), ver));
    }
    if let (Some(p), Some(a)) = (&v.platform, &v.arch) {
        out.push(("X-Platform".into(), format!("{p}-{a}")));
    }
    if !v.release_channel.is_empty() {
        out.push(("X-Release-Channel".into(), v.release_channel));
    }
    out.push((
        "X-Client-Language".into(),
        v.client_language.unwrap_or_else(|| "unknown".into()),
    ));
    out.push((
        "X-Client-Timezone".into(),
        v.client_timezone.unwrap_or_else(|| "unknown".into()),
    ));
    if v.platform.is_some() {
        out.push((
            "X-Os-Category".into(),
            normalize_os_category(&v.platform_for_category).into(),
        ));
    }
    if let Some(r) = v.release {
        out.push(("X-Os-Version".into(), r));
    }
    if let Some(mid) = v.device_mid {
        out.push(("X-Device-Mid".into(), mid));
    }
    out
}

pub fn strip_header_internal_prefixes(value: &str, prefixes: &[&str]) -> String {
    let mut out = value.to_string();
    for prefix in prefixes {
        if out.starts_with(prefix) && out.len() > prefix.len() {
            out = out[prefix.len()..].to_string();
        }
    }
    if out.is_empty() {
        value.to_string()
    } else {
        out
    }
}

pub fn build_zcode_trace_headers(
    session_id: Option<&str>,
    session_type: Option<&str>,
    is_start_plan: bool,
) -> Vec<(String, String)> {
    let cleaned_session = session_id
        .map(|s| strip_header_internal_prefixes(s, &["sess_", "subagent_agent_"]));
    let resolved_type = match session_type.map(str::trim) {
        Some("main" | "subagent" | "other") => session_type.unwrap().trim(),
        _ => {
            if session_id
                .map(|s| s.starts_with("subagent_agent_") && s.len() > "subagent_agent_".len())
                .unwrap_or(false)
            {
                "subagent"
            } else {
                "main"
            }
        }
    };

    let mut out = vec![
        ("x-request-id".into(), uuid::Uuid::new_v4().to_string()),
        ("x-zcode-session-type".into(), resolved_type.into()),
        ("x-zcode-trace-id".into(), uuid::Uuid::new_v4().to_string()),
    ];
    if !is_start_plan {
        out.push(("x-query-id".into(), uuid::Uuid::new_v4().to_string()));
        out.push((
            "x-session-id".into(),
            cleaned_session.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        ));
    }
    out
}

pub fn build_anthropic_metadata_user_id(
    device_mid: Option<&str>,
    session_id: Option<&str>,
) -> String {
    let sid = session_id
        .map(|s| strip_header_internal_prefixes(s, &["sess_", "subagent_agent_"]))
        .unwrap_or_default();
    let mut map = serde_json::Map::new();
    if let Some(mid) = device_mid.filter(|s| !s.trim().is_empty()) {
        map.insert("device_id".into(), serde_json::Value::String(mid.to_string()));
    }
    map.insert("account_uuid".into(), serde_json::Value::String(String::new()));
    map.insert("session_id".into(), serde_json::Value::String(sid));
    serde_json::Value::Object(map).to_string()
}

pub struct EnvPromptInfo {
    pub cwd: String,
    pub platform: String,
    pub shell: String,
    pub os_version: String,
}

pub fn resolve_env_prompt_info() -> EnvPromptInfo {
    let platform = std::env::var("ZCODE_IDENTITY_PLATFORM")
        .ok()
        .and_then(|v| normalize_printable_header_value(Some(&v)))
        .unwrap_or_else(|| default_node_platform().into());
    let release = std::env::var("ZCODE_IDENTITY_RELEASE")
        .ok()
        .and_then(|v| normalize_printable_header_value(Some(&v)))
        .unwrap_or_else(default_os_release);
    let arch = std::env::var("ZCODE_IDENTITY_ARCH")
        .ok()
        .and_then(|v| normalize_printable_header_value(Some(&v)))
        .unwrap_or_else(|| default_node_arch().into());

    let os_version = [platform.as_str(), release.as_str(), arch.as_str()]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");

    let shell_raw = std::env::var("SHELL")
        .or_else(|_| std::env::var("ComSpec"))
        .or_else(|_| std::env::var("COMSPEC"))
        .unwrap_or_default();
    let shell = std::path::Path::new(&shell_raw)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string();

    let cwd = std::env::var("ZCODE_IDENTITY_ENV_CWD")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| ".".into())
        });

    EnvPromptInfo {
        cwd,
        platform,
        shell,
        os_version,
    }
}

pub fn resolve_visualization_directory() -> String {
    if let Ok(ov) = std::env::var("ZCODE_IDENTITY_VIZ_DIR") {
        let t = ov.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    let platform = std::env::var("ZCODE_IDENTITY_PLATFORM")
        .unwrap_or_else(|_| default_node_platform().into());
    let release = std::env::var("ZCODE_IDENTITY_RELEASE").unwrap_or_else(|_| default_os_release());
    let arch =
        std::env::var("ZCODE_IDENTITY_ARCH").unwrap_or_else(|_| default_node_arch().into());
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".into());

    let mut hasher = Sha256::new();
    hasher.update(format!("{platform}|{release}|{arch}|{home}").as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    std::path::PathBuf::from(home)
        .join(".zcode")
        .join("v2")
        .join("visualizations")
        .join(hex)
        .display()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llm_identity_headers_include_glm_agent_and_no_device_mid() {
        let id = IdentityConfig {
            app_version: "3.15.1".into(),
            source_title: "cli".into(),
            referer_origin: "https://zcode.z.ai".into(),
            device_mid: Some("mid-123".into()),
        };
        let hdrs = build_llm_identity_headers(&id);
        assert!(hdrs.iter().any(|(k, v)| k == "X-ZCode-Agent" && v == "glm"));
        assert!(!hdrs.iter().any(|(k, _)| k == "X-Device-Mid"));
        assert!(hdrs.iter().any(|(k, v)| k == "User-Agent" && v == "ZCode/3.15.1"));
    }

    #[test]
    fn control_identity_headers_include_device_mid_and_no_agent() {
        let id = IdentityConfig {
            app_version: "3.15.1".into(),
            source_title: "cli".into(),
            referer_origin: "https://zcode.z.ai".into(),
            device_mid: Some("mid-123".into()),
        };
        let hdrs = build_identity_headers(&id);
        assert!(!hdrs.iter().any(|(k, _)| k == "X-ZCode-Agent"));
        assert!(hdrs.iter().any(|(k, v)| k == "X-Device-Mid" && v == "mid-123"));
    }

    #[test]
    fn metadata_user_id_matches_zcode_shape() {
        let raw = build_anthropic_metadata_user_id(Some("dev-1"), Some("sess_abc"));
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["device_id"], "dev-1");
        assert_eq!(v["account_uuid"], "");
        assert_eq!(v["session_id"], "abc");
    }
}
