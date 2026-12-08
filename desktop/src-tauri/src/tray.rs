//! System tray icon + menu.

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

pub const TRAY_ID: &str = "harness-auth-tray";

static EXPLICIT_QUIT: AtomicBool = AtomicBool::new(false);

pub fn is_explicit_quit() -> bool {
    EXPLICIT_QUIT.load(Ordering::SeqCst)
}

pub fn mark_explicit_quit() {
    EXPLICIT_QUIT.store(true, Ordering::SeqCst);
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "HarnessAuth'u Göster", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Çıkış", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .tooltip("HarnessAuth — AI Araç Hesap Yöneticisi")
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show_main_window(app),
            "quit" => {
                mark_explicit_quit();
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.destroy();
                }
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let tauri::tray::TrayIconEvent::Click {
                button: tauri::tray::MouseButton::Left,
                button_state: tauri::tray::MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    builder.build(app)?;
    Ok(())
}

pub fn show_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
        return;
    }

    if let Ok(win) = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("HarnessAuth")
        .inner_size(1260.0, 840.0)
        .min_inner_size(1020.0, 660.0)
        .center()
        .resizable(true)
        .disable_drag_drop_handler()
        .build()
    {
        let _ = win.set_focus();
    }
}

/// Refresh the tray tooltip subtly.
pub fn update_tooltip(app: &AppHandle, running: bool) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let text = if running {
            "HarnessAuth — Aktif"
        } else {
            "HarnessAuth — AI Araç Hesap Yöneticisi"
        };
        let _ = tray.set_tooltip(Some(text));
    }
}
