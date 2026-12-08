//! Native Rust OAuth login flow via ZCode's server-mediated CLI poll protocol.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::state::AppState;
use crate::zcode_engine::config::load_config;
use crate::zcode_engine::oauth::run_poll_oauth_flow;

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OAuthState {
    pub running: bool,
    pub provider: String,
    pub authorize_url: Option<String>,
    pub started_at: Option<i64>,
    #[serde(skip)]
    pub cancel_flag: Option<Arc<AtomicBool>>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthDone {
    pub ok: bool,
    pub provider: String,
    pub account_id: Option<String>,
    pub error: Option<String>,
}

pub fn start(app: &AppHandle, provider: &str, name_hint: Option<String>) -> Result<(), String> {
    if provider != "zai" && provider != "bigmodel" {
        return Err(format!("bilinmeyen sağlayıcı: {provider}"));
    }
    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let state = app.state::<AppState>();
        let mut flow = state.oauth.lock().unwrap();
        if flow.running {
            return Err("Zaten devam eden bir giriş akışı var".into());
        }
        flow.running = true;
        flow.provider = provider.to_string();
        flow.authorize_url = None;
        flow.started_at = Some(chrono::Utc::now().timestamp_millis());
        flow.cancel_flag = Some(Arc::clone(&cancel_flag));
    }

    let app = app.clone();
    let provider = provider.to_string();
    let name_hint = name_hint.unwrap_or_default();
    std::thread::spawn(move || run_flow(app, provider, name_hint, cancel_flag));
    Ok(())
}

pub fn cancel(app: &AppHandle) {
    let flag = {
        let state = app.state::<AppState>();
        let mut flow = state.oauth.lock().unwrap();
        flow.running = false;
        flow.cancel_flag.take()
    };
    if let Some(f) = flag {
        f.store(true, Ordering::SeqCst);
    }
}

fn run_flow(app: AppHandle, provider: String, name_hint: String, cancel_flag: Arc<AtomicBool>) {
    let result = run_flow_inner(&app, &provider, &name_hint, cancel_flag);
    let done = match result {
        Ok(account_id) => OAuthDone {
            ok: true,
            provider,
            account_id,
            error: None,
        },
        Err(e) => OAuthDone {
            ok: false,
            provider,
            account_id: None,
            error: Some(e),
        },
    };
    {
        let state = app.state::<AppState>();
        let mut flow = state.oauth.lock().unwrap();
        flow.running = false;
        flow.cancel_flag = None;
    }
    let _ = app.emit("oauth://done", &done);
}

fn run_flow_inner(
    app: &AppHandle,
    provider: &str,
    name_hint: &str,
    cancel_flag: Arc<AtomicBool>,
) -> Result<Option<String>, String> {
    let paths = {
        let state = app.state::<AppState>();
        state.paths.clone()
    };
    crate::proxy::ensure_proxy_config(&paths)?;
    let cfg = load_config(&paths.proxy_config()).unwrap_or_default();

    let app_for_cb = app.clone();
    let cred = run_poll_oauth_flow(provider, &cfg.identity, cancel_flag, |url| {
        {
            let state = app_for_cb.state::<AppState>();
            state.oauth.lock().unwrap().authorize_url = Some(url.to_string());
        }
        let _ = app_for_cb.emit("oauth://url", url.to_string());
        let _ = app_for_cb.opener().open_url(url, None::<&str>);
    })?;

    let cred_val = serde_json::to_value(&cred)
        .map_err(|e| format!("kimlik serileştirilemedi: {e}"))?;

    let state = app.state::<AppState>();
    let vault_key = crate::crypto::derive_vault_key(&state.secret);
    let mut vault = state.vault.lock().unwrap();
    let default_name = format!(
        "{} OAuth {}",
        if provider == "zai" { "Z.AI" } else { "BigModel" },
        vault
            .accounts
            .iter()
            .filter(|a| a.kind == "zcode_oauth")
            .count()
            + 1
    );
    let name = if name_hint.trim().is_empty() {
        default_name
    } else {
        name_hint.trim().to_string()
    };
    let record = crate::unified_vault::UnifiedAccount::from_zcode_credential(
        &name,
        "zcode_oauth",
        &cred_val,
        None,
        &vault_key,
    )?;
    let account_id = record.id.clone();
    let has_service = {
        let mut s = state.settings.lock().unwrap();
        let had = s.zcode_service_account_id.is_some();
        if !had {
            s.zcode_service_account_id = Some(account_id.clone());
            let _ = s.save(&state.paths);
        }
        had
    };
    vault.accounts.push(record);
    vault
        .save(&state.paths.unified_vault_file())
        .map_err(|e| format!("kasa kaydedilemedi: {e}"))?;
    drop(vault);

    if !has_service {
        if let Ok(json_str) = serde_json::to_string(&cred_val) {
            let _ = crate::credstore::write_credential(
                &state.paths.proxy_store_dir(),
                &state.secret,
                &json_str,
            );
        }
    }

    Ok(Some(account_id))
}
