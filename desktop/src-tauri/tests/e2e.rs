//! End-to-end lifecycle tests against the native Rust ZCodeEngine.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use harness_auth::credstore;
use harness_auth::http;
use harness_auth::panel::PanelClient;
use harness_auth::paths::Paths;
use harness_auth::proxy::{self, ManagedProxy};
use harness_auth::settings::Settings;
use harness_auth::yamlpatch;
use harness_auth::zcode_engine::ZCodeEngine;

struct TempApp {
    dir: PathBuf,
    paths: Paths,
    settings: Settings,
    secret: String,
}

impl TempApp {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "zcm-e2e-{}-{}-{}",
            tag,
            std::process::id(),
            chrono_stamp()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("HARNESS_AUTH_DATA_DIR", &dir);
        let paths = Paths::new();
        paths.ensure_all().unwrap();
        proxy::ensure_proxy_config(&paths).unwrap();
        let port = proxy::free_port();
        proxy::patch_proxy_config(
            &paths,
            &[yamlpatch::update_under("server", "port", port.to_string())],
        )
        .unwrap();
        let mut settings = Settings::default();
        settings.panel_port = 0;
        let secret = harness_auth::crypto::random_token();
        Self {
            dir,
            paths,
            settings,
            secret,
        }
    }

    fn panel(&self, managed: &ManagedProxy) -> PanelClient {
        PanelClient::new(managed.panel_port, &self.settings.panel_token)
    }

    fn spawn(&self, cred_json: &str) -> (Arc<ZCodeEngine>, ManagedProxy) {
        proxy::start_in_process_proxy(&self.paths, &self.settings, &self.secret, cred_json)
            .expect("in-process proxy start")
    }

    fn server_port(&self) -> u16 {
        proxy::config_port(&self.paths)
    }

    fn proxy_key(&self) -> String {
        proxy::read_proxy_config(&self.paths)
            .unwrap()
            .pointer("/auth/proxyApiKey")
            .and_then(|v| v.as_str())
            .unwrap()
            .to_string()
    }
}

impl Drop for TempApp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
        std::env::remove_var("HARNESS_AUTH_DATA_DIR");
    }
}

fn chrono_stamp() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

struct EngineGuard {
    app: TempApp,
    engine: Arc<ZCodeEngine>,
}

impl Drop for EngineGuard {
    fn drop(&mut self) {
        proxy::shutdown_in_process_proxy(&self.engine);
    }
}

#[test]
fn proxy_lifecycle_e2e() {
    let app = TempApp::new("lifecycle");

    let fake_cred = r#"{"apiKey":"e2e-fake-key-000000000000","provider":"zai"}"#;
    credstore::write_credential(&app.paths.proxy_store_dir(), &app.secret, fake_cred).unwrap();

    let (engine, managed) = app.spawn(fake_cred);
    assert!(managed.panel_port > 0);
    let guard = EngineGuard {
        app,
        engine: Arc::clone(&engine),
    };
    let app = &guard.app;

    let panel = app.panel(&managed);
    assert!(panel.healthz(), "panel healthz after start");

    let st = panel.status().expect("status");
    assert_eq!(st["loggedIn"], serde_json::json!(true));
    assert_eq!(st["provider"], serde_json::json!("zai"));
    assert_eq!(st["plan"], serde_json::json!("coding-plan"));
    assert!(st["proxyPort"].as_u64().unwrap() > 0);

    let port = app.server_port();
    let key = app.proxy_key();
    let health = http::get(
        &format!("http://127.0.0.1:{port}/health"),
        &[("x-api-key", key.as_str())],
        8,
    )
    .unwrap();
    assert_eq!(health.status, 200, "body: {}", health.body);

    let noauth = http::get(&format!("http://127.0.0.1:{port}/v1/models"), &[], 8).unwrap();
    assert_eq!(noauth.status, 401, "proxy must reject keyless clients");

    let withauth = http::get(
        &format!("http://127.0.0.1:{port}/v1/models"),
        &[("x-api-key", key.as_str())],
        8,
    )
    .unwrap();
    assert_eq!(withauth.status, 200, "proxy must allow valid key");

    let logs = panel.logs(0).expect("logs");
    assert_eq!(logs["event"], serde_json::json!("logs"));
    assert!(logs["nextSince"].as_i64().unwrap() >= 0);

    let quota = panel.quota().expect("quota envelope");
    assert_eq!(quota["event"], serde_json::json!("quota"));
    let inner = &quota["quota"];
    let errors = inner["errors"].as_array().expect("errors array");
    assert!(!errors.is_empty(), "fake credential must surface quota errors");
    assert!(
        inner["balances"].as_array().map(|a| a.is_empty()).unwrap_or(true)
            && inner["codingPlan"].is_null(),
        "no fabricated quota data for a fake credential: {inner}"
    );

    panel.stop_server().expect("stopProxy");
    let st = panel.status().unwrap();
    assert_eq!(st["proxyPort"], serde_json::json!(0));
    assert!(panel.healthz(), "panel survives server stop");

    panel.start_server().expect("startProxy");
    let st = panel.status().unwrap();
    assert!(st["proxyPort"].as_u64().unwrap() > 0);

    proxy::patch_proxy_config(
        &app.paths,
        &[
            yamlpatch::update("plan", "start-plan"),
            yamlpatch::update("planAutoSwitch", "true"),
        ],
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let cfg = proxy::read_proxy_config(&app.paths).unwrap();
    assert_eq!(cfg["plan"], serde_json::json!("start-plan"));
    assert_eq!(cfg["planAutoSwitch"], serde_json::json!(true));
    assert!(panel.healthz(), "engine survives a config hot-patch");
    let st = panel.status().unwrap();
    assert!(
        st["proxyPort"].as_u64().unwrap() > 0,
        "server still up after hot-patch"
    );

    proxy::shutdown_in_process_proxy(&engine);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!panel.healthz(), "panel gone after shutdown");
}

#[test]
fn port_conflict_is_detected() {
    let port = proxy::free_port();
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    assert!(proxy::port_in_use(port));
    drop(listener);
    assert!(!proxy::port_in_use(port));
}
