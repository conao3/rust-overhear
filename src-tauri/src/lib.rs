//! Tauri desktop shell restricted to windowing, shortcuts, tray, and process supervision.
//!
//! Domain logic lives in `overhear-server` (GraphQL); WebViews talk directly to its
//! `127.0.0.1` HTTP and WebSocket endpoints via Apollo Client using an initialization
//! script populated with the ephemeral port and bearer token at startup.
//!
//! Manages two windows:
//!
//! - `caption` - Always-on-top borderless subtitle overlay docked near the bottom of the screen
//! - `main`    - Studio window for subtitle history, saved vocabulary, and settings

mod autostart;
mod caption_visibility;
mod cli;
mod server;
mod single_instance;

use anyhow::{Context, Result};
use overhear_core::sync::MutexExt;
use tauri::menu::{CheckMenuItem, Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
use tauri_plugin_window_state::{AppHandleExt, StateFlags, WindowExt};

/// Default height of the bottom-docked caption bar.
const CAPTION_HEIGHT: f64 = 150.0;
/// Default caption bar width as a fraction of the primary monitor width.
const CAPTION_WIDTH_RATIO: f64 = 0.72;
/// Bottom margin separating the caption bar from the monitor edge.
const CAPTION_BOTTOM_MARGIN: f64 = 64.0;

/// Create the always-on-top borderless caption overlay window.
fn build_caption_window(app: &AppHandle, script: &str) -> Result<WebviewWindow> {
    let window = WebviewWindowBuilder::new(app, "caption", WebviewUrl::App("caption.html".into()))
        .title("overhear - Captions")
        .inner_size(960.0, CAPTION_HEIGHT)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .resizable(true)
        .initialization_script(script)
        .build()?;

    // Center near the bottom of the primary monitor first, then restore any saved
    // position and size (falling back to default placement if monitor queries fail).
    if let Ok(Some(monitor)) = window.primary_monitor() {
        let size = monitor.size().to_logical::<f64>(monitor.scale_factor());
        let width = size.width * CAPTION_WIDTH_RATIO;
        let _ = window.set_size(tauri::LogicalSize::new(width, CAPTION_HEIGHT));
        let _ = window.set_position(tauri::LogicalPosition::new(
            (size.width - width) / 2.0,
            size.height - CAPTION_HEIGHT - CAPTION_BOTTOM_MARGIN,
        ));
    }
    if let Err(err) = window.restore_state(window_state_flags()) {
        tracing::warn!(%err, "failed to restore the caption bar position");
    }
    window.show()?;
    save_window_state_on_change(&window);
    Ok(window)
}

/// Restore only position and size generically; caption visibility is tracked separately.
fn window_state_flags() -> StateFlags {
    StateFlags::POSITION | StateFlags::SIZE | StateFlags::MAXIMIZED
}

/// Debounce move and resize events and flush window geometry to disk once settled.
///
/// `tauri-plugin-window-state` flushes automatically only on graceful exit, which would
/// otherwise lose geometry changes across session logouts or signal terminations.
fn save_window_state_on_change(window: &WebviewWindow) {
    let generation = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let app = window.app_handle().clone();
    window.on_window_event(move |event| {
        if !matches!(
            event,
            tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_)
        ) {
            return;
        }
        use std::sync::atomic::Ordering;
        let mine = generation.fetch_add(1, Ordering::Relaxed) + 1;
        let generation = std::sync::Arc::clone(&generation);
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            if generation.load(Ordering::Relaxed) != mine {
                return;
            }
            // Save strictly on the main thread: `save_window_state` holds the plugin cache
            // lock while querying GTK window geometry, which dispatches back to the main
            // thread and would deadlock against move/resize handlers waiting on that lock.
            let main_app = app.clone();
            let _ = app.run_on_main_thread(move || {
                if let Err(err) = main_app.save_window_state(window_state_flags()) {
                    tracing::warn!(%err, "failed to save the window position");
                }
            });
        });
    });
}

fn build_studio_window(app: &AppHandle, script: &str, visible: bool) -> Result<WebviewWindow> {
    Ok(
        WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
            .title("overhear")
            .inner_size(960.0, 720.0)
            .visible(visible)
            .initialization_script(script)
            .build()?,
    )
}

/// Toggle window visibility between hidden and focused.
fn toggle_window(app: &AppHandle, label: &str) {
    let handle = app.clone();
    let label = label.to_owned();
    if let Err(err) = app.run_on_main_thread(move || {
        let window = match handle.get_webview_window(&label) {
            Some(window) => window,
            None if label == "caption" => {
                let script = handle
                    .state::<std::sync::Mutex<server::Announce>>()
                    .lock_recover()
                    .init_script();
                match build_caption_window(&handle, &script) {
                    Ok(_) => {
                        if let Err(err) = handle
                            .state::<caption_visibility::CaptionVisibility>()
                            .save(true)
                        {
                            tracing::warn!(%err, "failed to save the caption bar visibility");
                        }
                    }
                    Err(err) => tracing::warn!(%err, "failed to show the caption bar"),
                }
                return;
            }
            None => return,
        };
        let caption =
            (label == "caption").then(|| handle.state::<caption_visibility::CaptionVisibility>());
        let visible = if let Some(state) = &caption {
            Ok(state.visible())
        } else {
            window.is_visible()
        };
        let result = visible.and_then(|visible| {
            if visible {
                window.hide()?;
            } else {
                window.show()?;
                let _ = window.set_focus();
            }
            Ok(!visible)
        });
        match result {
            Ok(visible) => {
                if let Some(state) = caption
                    && let Err(err) = state.save(visible)
                {
                    tracing::warn!(%err, "failed to save the caption bar visibility");
                }
            }
            Err(err) => tracing::warn!(%err, %label, "failed to toggle the window"),
        }
    }) {
        tracing::warn!(%err, "failed to schedule the window toggle");
    }
}

fn build_tray(app: &AppHandle) -> Result<()> {
    let toggle_caption = MenuItem::with_id(
        app,
        "toggle_caption",
        "Toggle Caption Bar",
        true,
        None::<&str>,
    )?;
    let open_studio = MenuItem::with_id(app, "open_studio", "Open Studio", true, None::<&str>)?;
    let autostart_dir = autostart::autostart_dir()?;
    let launch_at_login = CheckMenuItem::with_id(
        app,
        "launch_at_login",
        "Launch at Login",
        true,
        autostart::is_enabled(&autostart_dir),
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&toggle_caption, &open_studio, &launch_at_login, &quit],
    )?;

    TrayIconBuilder::with_id("overhear")
        .icon(
            app.default_window_icon()
                .cloned()
                .context("tray icon is missing")?,
        )
        .tooltip("overhear")
        .menu(&menu)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "toggle_caption" => toggle_window(app, "caption"),
            "open_studio" => {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }
            "launch_at_login" => {
                // The menu check state already flipped on click; re-sync it with the file on disk.
                let result = if autostart::is_enabled(&autostart_dir) {
                    autostart::disable(&autostart_dir)
                } else {
                    autostart::exec_command()
                        .and_then(|exec| autostart::enable(&autostart_dir, &exec))
                };
                if let Err(err) = result {
                    tracing::warn!(%err, "failed to toggle autostart");
                }
                let _ = launch_at_login.set_checked(autostart::is_enabled(&autostart_dir));
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

pub fn main(args: Vec<std::ffi::OsString>) -> i32 {
    if args.len() == 1 {
        run(false);
        return 0;
    }
    overhear_cli::run::<cli::Cli>(args, |cli| match cli.command {
        Some(cli::Command::App(cli::AppCommand::StartApp(args))) => {
            run(args.autostart);
            Ok(())
        }
        None => {
            run(false);
            Ok(())
        }
    })
}

fn run(from_autostart: bool) {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,overhear=debug".into()),
        )
        .init();

    // Global shortcuts: Ctrl+Alt+O toggles the caption bar; Ctrl+Alt+S toggles Studio.
    let caption_shortcut = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyO);
    let studio_shortcut = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyS);

    // Secondary launches exit after signaling the running primary instance to focus Studio.
    let listener = match single_instance::acquire() {
        Ok(single_instance::Instance::Secondary) => {
            tracing::info!("overhear is already running; showing its Studio window and exiting");
            return;
        }
        Ok(single_instance::Instance::Primary { lock, listener }) => {
            // Keep the single-instance lock alive for the lifetime of the process.
            std::mem::forget(lock);
            Some(listener)
        }
        Err(err) => {
            tracing::warn!(%err, "could not check for a running instance; starting anyway");
            None
        }
    };

    tauri::Builder::default()
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(window_state_flags())
                // Exclude `caption` from automatic startup restoration so default docking runs first.
                .skip_initial_state("caption")
                .build(),
        )
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(move |app, shortcut, event| {
                    // Act only on key press so key release does not fire a second toggle.
                    if event.state() != ShortcutState::Pressed {
                        return;
                    }
                    if shortcut == &caption_shortcut {
                        toggle_window(app, "caption");
                    } else if shortcut == &studio_shortcut {
                        toggle_window(app, "main");
                    }
                })
                .build(),
        )
        .setup(move |app| {
            if let Some(listener) = listener {
                let show_handle = app.handle().clone();
                single_instance::serve(listener, move || {
                    if let Some(window) = show_handle.get_webview_window("main") {
                        let _ = window.show();
                        let _ = window.set_focus();
                    }
                });
            }
            // Continue startup even if another app holds the shortcut; the tray menu still works.
            for shortcut in [caption_shortcut, studio_shortcut] {
                if let Err(err) = app.global_shortcut().register(shortcut) {
                    tracing::warn!(%err, ?shortcut, "failed to register a global shortcut");
                }
            }
            let (supervisor, announce) = server::Supervisor::start()?;
            tracing::info!(endpoint = %announce.graphql_url, "connecting to overhear-server");
            let handle = app.handle();
            let script = announce.init_script();
            let visibility =
                caption_visibility::CaptionVisibility::load(handle.path().app_config_dir()?);
            let show_caption = visibility.visible();
            handle.manage(visibility);
            handle.manage(std::sync::Mutex::new(announce));
            if show_caption {
                build_caption_window(handle, &script)?;
            }
            // Suppress the Studio window during login autostart; caption follows saved visibility.
            let studio = build_studio_window(handle, &script, !from_autostart)?;
            save_window_state_on_change(&studio);
            build_tray(handle)?;

            // Restart `overhear-server` on unexpected exit and reload open webviews with the new endpoint.
            let reload_handle = handle.clone();
            let give_up_handle = handle.clone();
            supervisor.watch(
                move |announce| {
                    let script = announce.reconnect_script();
                    *reload_handle
                        .state::<std::sync::Mutex<server::Announce>>()
                        .lock_recover() = announce.clone();
                    for label in ["caption", "main"] {
                        if let Some(window) = reload_handle.get_webview_window(label)
                            && let Err(err) = window.eval(&script) {
                                tracing::warn!(%err, label, "failed to reconnect window");
                            }
                    }
                },
                move |reason| {
                    let detail = serde_json::Value::from(reason);
                    let script = format!(
                        "console.error({detail}); window.dispatchEvent(new CustomEvent('overhear:server-stopped', {{ detail: {detail} }}));"
                    );
                    for label in ["caption", "main"] {
                        if let Some(window) = give_up_handle.get_webview_window(label) {
                            let _ = window.eval(&script);
                        }
                    }
                },
            );
            // Stop `overhear-server` cleanly when the Tauri app exits.
            app.manage(supervisor);
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to start the Tauri app")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                app.state::<std::sync::Arc<server::Supervisor>>().stop();
            }
        });
}
