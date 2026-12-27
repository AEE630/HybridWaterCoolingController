//! Native window residency. Hiding never stops the engine, lease or logger.
//! The only extra event is a UI exit request; telemetry and 17 commands stay frozen.
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{App, AppHandle, Emitter, Manager, Window, WindowEvent};

pub const EXIT_REQUESTED_EVENT: &str = "bypass://exit-requested";
const TRAY_ID: &str = "bypass-main";

pub(crate) fn restore(app: &AppHandle) -> bool {
    let Some(window) = app.get_webview_window("main") else {
        return false;
    };
    match window
        .show()
        .and_then(|_| window.unminimize())
        .and_then(|_| window.set_focus())
    {
        Ok(()) => true,
        Err(error) => {
            eprintln!("bypass-gui: cannot restore window: {error}");
            false
        }
    }
}

pub fn install(app: &App) -> Result<(), Box<dyn std::error::Error>> {
    let show = MenuItem::with_id(app, "bypass-show", "显示控制台", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "bypass-quit", "退出程序…", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&show, &separator, &quit])?;
    let icon = app
        .default_window_icon()
        .cloned()
        .ok_or("missing tray icon")?;
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip("澄流 · 水冷控制台 · 关闭窗口后继续运行")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "bypass-show" => {
                restore(app);
            }
            "bypass-quit" => {
                // Restore before prompting. This requests the existing frontend
                // exit guard; only explicit confirmation destroys the window.
                if restore(app) {
                    if let Some(window) = app.get_webview_window("main") {
                        if let Err(error) = window.emit(EXIT_REQUESTED_EVENT, ()) {
                            eprintln!("bypass-gui: cannot request exit: {error}");
                        }
                    }
                }
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                }
            ) {
                restore(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

pub fn on_window_event(window: &Window, event: &WindowEvent) {
    if window.label() != "main" {
        return;
    }
    if let WindowEvent::CloseRequested { api, .. } = event {
        api.prevent_close();
        // Startup refuses a missing tray, so an invisible running controller
        // always has a native way back. No disconnect/authority/auto call here.
        if let Err(error) = window.hide() {
            eprintln!("bypass-gui: cannot hide window: {error}");
        }
    }
}
