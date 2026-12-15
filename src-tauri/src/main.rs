#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod apps;
mod config;
mod win32_hooks;

use apps::{
    index_all_apps, index_shortcuts_only, load_cached_apps, open_explorer_search, open_web_search,
    shell_open, AppEntry,
};
use config::{
    check_windows_conflict, load_config, save_config, set_autostart_enabled,
    sync_autostart_registry, AppConfig, HotkeySpec,
};
use serde::Serialize;
use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, LogicalSize, Manager, Size, State, WebviewWindow, WindowEvent};
use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
    INFINITE,
};

const CREATE_NO_WINDOW: u32 = 0x08000000;
const TOGGLE_EVENT_NAME: &str = "Local\\MagicExploreToggleEvent_v2_0_1";
const EMBEDDED_APP_ICON: &[u8] = include_bytes!("../icons/128x128.png");
const WINDOW_LOGICAL_WIDTH: f64 = 720.0;
const WINDOW_BASE_LOGICAL_HEIGHT: f64 = 104.0;

struct AppState {
    config: Mutex<AppConfig>,
    apps: Mutex<Vec<AppEntry>>,
    last_opened_ms: AtomicU64,
    last_hidden_ms: AtomicU64,
    last_blur_hide_ms: AtomicU64,
    toast_seq: AtomicU64,
}

#[derive(Serialize)]
struct StateResponse {
    config: AppConfig,
    hotkey_display: String,
    app_count: usize,
    needs_consent: bool,
}

#[derive(Clone, Serialize)]
struct HotkeyCapturedPayload {
    hotkey: HotkeySpec,
    display: String,
    blocked: bool,
    conflict_reason: Option<String>,
}

#[derive(Clone, Serialize)]
struct AdminToastPayload {
    message: String,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn get_hwnd(win: &WebviewWindow) -> Option<isize> {
    win.hwnd().ok().map(|h| h.0 as isize)
}

fn anchor_bar_physical_dims(win: &WebviewWindow) -> (i32, i32) {
    let scale = win.scale_factor().unwrap_or(1.0);
    (
        (WINDOW_LOGICAL_WIDTH * scale).round() as i32,
        (WINDOW_BASE_LOGICAL_HEIGHT * scale).round() as i32,
    )
}

fn sync_backdrop_window(app: &AppHandle, show: bool) {
    let Some(backdrop_win) = app.get_webview_window("backdrop") else {
        return;
    };
    let Some(backdrop_hwnd) = get_hwnd(&backdrop_win) else {
        return;
    };

    if show {
        if let Some(main_win) = app.get_webview_window("main") {
            if let Some(main_hwnd) = get_hwnd(&main_win) {
                win32_hooks::show_backdrop_behind_main(backdrop_hwnd, main_hwnd);
            }
        }
    } else {
        win32_hooks::hide_hwnd(backdrop_hwnd);
        let _ = backdrop_win.hide();
    }
}

fn show_main_bar(app: &AppHandle, open_settings: bool) {
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    let state = app.state::<AppState>();
    state.last_opened_ms.store(now_ms(), Ordering::Relaxed);

    let use_opaque = {
        let cfg = state.config.lock().unwrap();
        cfg.opaque_backdrop
    };

    let (bar_phys_w, bar_phys_h) = anchor_bar_physical_dims(&win);
    let _ = win.set_size(Size::Logical(LogicalSize::new(
        WINDOW_LOGICAL_WIDTH,
        WINDOW_BASE_LOGICAL_HEIGHT,
    )));
    if let Some(hwnd) = get_hwnd(&win) {
        win32_hooks::center_hwnd_on_active_monitor(hwnd, bar_phys_w, bar_phys_h);
        win32_hooks::clear_dwm_frame_border(hwnd);
    }

    let _ = win.show();
    win32_hooks::set_bar_visible(true);

    if let Some(hwnd) = get_hwnd(&win) {
        win32_hooks::center_hwnd_on_active_monitor(hwnd, bar_phys_w, bar_phys_h);
    }

    sync_backdrop_window(app, use_opaque);

    if let Some(hwnd) = get_hwnd(&win) {
        win32_hooks::force_foreground_focus(hwnd);
    }
    let _ = win.set_focus();

    if open_settings {
        let _ = win.emit("open-settings", ());
    } else {
        let _ = win.emit("bar-opened", ());
    }
}

fn hide_main_bar(app: &AppHandle, from_blur: bool) {
    let was_visible = win32_hooks::is_bar_visible()
        || app
            .get_webview_window("main")
            .and_then(|w| w.is_visible().ok())
            .unwrap_or(false);
    win32_hooks::set_bar_visible(false);
    win32_hooks::set_capture_mode(false);
    sync_backdrop_window(app, false);
    if was_visible {
        let now = now_ms();
        let state = app.state::<AppState>();
        state.last_hidden_ms.store(now, Ordering::Relaxed);
        if from_blur {
            state.last_blur_hide_ms.store(now, Ordering::Relaxed);
        }
    }
    if let Some(win) = app.get_webview_window("main") {
        if let Some(hwnd) = get_hwnd(&win) {
            win32_hooks::hide_hwnd(hwnd);
        }
        let _ = win.hide();
    }
}

fn toggle_main_bar(app: &AppHandle) {
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    let is_open = win32_hooks::is_bar_visible() || win.is_visible().unwrap_or(false);
    if is_open {
        hide_main_bar(app, false);
        return;
    }

    // If Windows transiently fired Focused(false) right as the user pressed Win+Space to close the bar,
    // keep it closed instead of immediately reopening it.
    let state = app.state::<AppState>();
    let since_blur = now_ms().saturating_sub(state.last_blur_hide_ms.load(Ordering::Relaxed));
    if since_blur < 380 {
        state.last_blur_hide_ms.store(0, Ordering::Relaxed);
        return;
    }

    show_main_bar(app, false);
}

fn toggle_from_click(app: &AppHandle) {
    let state = app.state::<AppState>();
    let since_hidden = now_ms().saturating_sub(state.last_hidden_ms.load(Ordering::Relaxed));
    if since_hidden < 450 {
        return;
    }
    toggle_main_bar(app);
}

fn trigger_background_app_refresh(app: AppHandle) {
    std::thread::spawn(move || {
        let prev_icons: HashMap<String, String> = {
            let state = app.state::<AppState>();
            let guard = state.apps.lock().unwrap();
            guard
                .iter()
                .filter_map(|a| a.icon_data_url.clone().map(|ic| (a.launch_target.clone(), ic)))
                .collect()
        };

        let updated = index_all_apps(&prev_icons);
        {
            let state = app.state::<AppState>();
            let mut guard = state.apps.lock().unwrap();
            *guard = updated;
        }
        let _ = app.emit("apps-updated", ());
    });
}

#[tauri::command]
fn get_state(state: State<'_, AppState>) -> StateResponse {
    let cfg = state.config.lock().unwrap().clone();
    let app_count = state.apps.lock().unwrap().len();
    let hotkey_display = cfg.hotkey.display_string();
    let needs_consent = !cfg.consent_asked;
    StateResponse {
        config: cfg,
        hotkey_display,
        app_count,
        needs_consent,
    }
}

#[tauri::command]
fn get_apps(state: State<'_, AppState>) -> Vec<AppEntry> {
    state.apps.lock().unwrap().clone()
}

#[tauri::command]
fn refresh_apps(app: AppHandle, state: State<'_, AppState>) -> usize {
    let prev_icons: HashMap<String, String> = {
        let guard = state.apps.lock().unwrap();
        guard
            .iter()
            .filter_map(|a| a.icon_data_url.clone().map(|ic| (a.launch_target.clone(), ic)))
            .collect()
    };
    let updated = index_all_apps(&prev_icons);
    let len = updated.len();
    {
        let mut guard = state.apps.lock().unwrap();
        *guard = updated;
    }
    let _ = app.emit("apps-updated", ());
    len
}

#[tauri::command]
fn set_window_height(app: AppHandle, height: f64) {
    let clamped = height.clamp(WINDOW_BASE_LOGICAL_HEIGHT, 600.0);
    if let Some(win) = app.get_webview_window("main") {
        // Resize in-place (SWP_NOMOVE) so the top-left of the centered bar NEVER shifts upward
        let _ = win.set_size(Size::Logical(LogicalSize::new(WINDOW_LOGICAL_WIDTH, clamped)));
    }
}

#[tauri::command]
fn hide_main_window(app: AppHandle) {
    hide_main_bar(&app, false);
}

#[tauri::command]
fn launch_app(app: AppHandle, state: State<'_, AppState>, app_id: String) -> Result<(), String> {
    let target = {
        let guard = state.apps.lock().unwrap();
        guard
            .iter()
            .find(|a| a.id == app_id)
            .map(|a| a.launch_target.clone())
    };
    let Some(target) = target else {
        return Err("Aplicativo não encontrado no índice.".to_string());
    };
    hide_main_bar(&app, false);
    shell_open(&target)
}

#[tauri::command]
fn search_explorer(app: AppHandle, query: String) -> Result<(), String> {
    hide_main_bar(&app, false);
    open_explorer_search(&query)
}

#[tauri::command]
fn search_web(app: AppHandle, query: String) -> Result<(), String> {
    hide_main_bar(&app, false);
    open_web_search(&query)
}

#[tauri::command]
fn set_autostart(state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    set_autostart_enabled(enabled)?;
    let mut cfg = state.config.lock().unwrap();
    cfg.autostart = enabled;
    save_config(&cfg)
}

#[tauri::command]
fn set_show_admin_toast(state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    win32_hooks::set_admin_toast_enabled(enabled);
    let mut cfg = state.config.lock().unwrap();
    cfg.show_admin_toast = enabled;
    save_config(&cfg)
}

#[tauri::command]
fn set_opaque_backdrop(
    app: AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<(), String> {
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.opaque_backdrop = enabled;
        save_config(&cfg)?;
    }
    if let Some(main_win) = app.get_webview_window("main") {
        if main_win.is_visible().unwrap_or(false) {
            sync_backdrop_window(&app, enabled);
            if let Some(hwnd) = get_hwnd(&main_win) {
                win32_hooks::force_foreground_focus(hwnd);
            }
            let _ = main_win.set_focus();
        }
    }
    Ok(())
}

#[tauri::command]
fn start_hotkey_capture() {
    win32_hooks::set_capture_mode(true);
}

#[tauri::command]
fn stop_hotkey_capture() {
    win32_hooks::set_capture_mode(false);
}

#[tauri::command]
fn apply_hotkey(
    state: State<'_, AppState>,
    hotkey: HotkeySpec,
    authorized: bool,
) -> Result<(), String> {
    let mut cfg = state.config.lock().unwrap();
    cfg.hotkey = hotkey.clone();
    cfg.hotkey_authorized = authorized;
    cfg.consent_asked = true;
    save_config(&cfg)?;
    win32_hooks::update_hook_hotkey(&hotkey, authorized);
    Ok(())
}

#[tauri::command]
fn respond_initial_consent(
    state: State<'_, AppState>,
    authorize_win_space: bool,
) -> Result<(), String> {
    let mut cfg = state.config.lock().unwrap();
    cfg.consent_asked = true;
    cfg.hotkey_authorized = true;
    cfg.hotkey = if authorize_win_space {
        HotkeySpec::default()
    } else {
        HotkeySpec {
            win: false,
            ctrl: false,
            alt: true,
            shift: false,
            vk: 0x20,
        }
    };
    save_config(&cfg)?;
    win32_hooks::update_hook_hotkey(&cfg.hotkey, true);
    Ok(())
}

fn terminate_previous_instances() {
    let my_pid = std::process::id();
    let filter = format!("PID ne {}", my_pid);
    for exe_name in ["Magic Explore.exe", "magic-explore.exe", "Magic_Explore_Portable.exe"] {
        let _ = Command::new("taskkill.exe")
            .args(["/F", "/FI", &filter, "/IM", exe_name])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
}

fn ensure_single_instance() -> bool {
    let name = HSTRING::from("Local\\MagicExploreSingleInstanceMutex");
    unsafe {
        let handle = CreateMutexW(None, true, &name);
        if handle.is_err() {
            return true;
        }
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}

fn try_signal_running_instance(should_toggle: bool) -> bool {
    let ev_name = HSTRING::from(TOGGLE_EVENT_NAME);
    unsafe {
        if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, &ev_name) {
            if should_toggle {
                let _ = SetEvent(ev);
            }
            let _ = CloseHandle(ev);
            return true;
        }
    }
    false
}

fn start_shortcut_toggle_listener(app: AppHandle) {
    std::thread::Builder::new()
        .name("magic-explore-toggle-listener".to_string())
        .spawn(move || unsafe {
            let ev_name = HSTRING::from(TOGGLE_EVENT_NAME);
            let Ok(ev) = CreateEventW(None, false, false, &ev_name) else {
                return;
            };
            loop {
                let wait = WaitForSingleObject(ev, INFINITE);
                if wait.0 == 0 {
                    let app_main = app.clone();
                    let _ = app.run_on_main_thread(move || {
                        toggle_from_click(&app_main);
                    });
                } else {
                    break;
                }
            }
            let _ = CloseHandle(ev);
        })
        .ok();
}

fn main() {
    let is_autostart_launch = std::env::args().any(|a| a == "--autostart");
    if try_signal_running_instance(!is_autostart_launch) {
        return;
    }

    terminate_previous_instances();
    if !ensure_single_instance() {
        return;
    }

    let initial_cfg = load_config();
    // Self-heal Windows startup registry path whenever autostart is enabled
    sync_autostart_registry(initial_cfg.autostart);
    let cached = load_cached_apps();
    let initial_apps = if cached.is_empty() {
        index_shortcuts_only(&HashMap::new())
    } else {
        cached
    };

    let state = AppState {
        config: Mutex::new(initial_cfg.clone()),
        apps: Mutex::new(initial_apps),
        last_opened_ms: AtomicU64::new(0),
        last_hidden_ms: AtomicU64::new(0),
        last_blur_hide_ms: AtomicU64::new(0),
        toast_seq: AtomicU64::new(0),
    };

    tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            get_state,
            get_apps,
            refresh_apps,
            set_window_height,
            hide_main_window,
            launch_app,
            search_explorer,
            search_web,
            set_autostart,
            set_show_admin_toast,
            set_opaque_backdrop,
            start_hotkey_capture,
            stop_hotkey_capture,
            apply_hotkey,
            respond_initial_consent
        ])
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            match event {
                WindowEvent::Focused(false) => {
                    let app = window.app_handle();
                    let state = app.state::<AppState>();
                    let elapsed = now_ms().saturating_sub(state.last_opened_ms.load(Ordering::Relaxed));
                    if elapsed > 220 {
                        hide_main_bar(app, true);
                    }
                }
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    hide_main_bar(window.app_handle(), false);
                }
                _ => {}
            }
        })
        .setup(move |app| {
            let app_handle = app.handle().clone();
            let embedded_icon = Image::from_bytes(EMBEDDED_APP_ICON).ok();

            if let Some(main_win) = app.get_webview_window("main") {
                if let Some(ref ic) = embedded_icon {
                    let _ = main_win.set_icon(ic.clone());
                }
                if let Some(hwnd) = get_hwnd(&main_win) {
                    win32_hooks::clear_dwm_frame_border(hwnd);
                }
            }

            if let Some(backdrop_win) = app.get_webview_window("backdrop") {
                if let Some(hwnd) = get_hwnd(&backdrop_win) {
                    win32_hooks::configure_backdrop_ex_styles(hwnd);
                }
            }

            if let Some(toast_win) = app.get_webview_window("admin-toast") {
                if let Some(hwnd) = get_hwnd(&toast_win) {
                    win32_hooks::configure_toast_ex_styles(hwnd);
                    win32_hooks::clear_dwm_frame_border(hwnd);
                }
            }

            let open_item = MenuItem::with_id(app, "open", "Abrir Magic Explore", true, None::<&str>)?;
            let settings_item = MenuItem::with_id(app, "settings", "Configurações", true, None::<&str>)?;
            let refresh_item = MenuItem::with_id(app, "refresh", "Atualizar lista de apps", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let quit_item = MenuItem::with_id(app, "quit", "Sair", true, None::<&str>)?;
            let tray_menu = Menu::with_items(app, &[&open_item, &settings_item, &refresh_item, &sep, &quit_item])?;

            let tray_icon = embedded_icon.or_else(|| app.default_window_icon().cloned());
            // Retry tray icon registration during early Windows logon while Explorer shell initializes
            let max_attempts = if is_autostart_launch { 6 } else { 2 };
            for attempt in 0..max_attempts {
                let mut tray_builder = TrayIconBuilder::new()
                    .menu(&tray_menu)
                    .tooltip("Magic Explore")
                    .show_menu_on_left_click(false)
                    .on_menu_event(|app, event| match event.id.as_ref() {
                        "open" => show_main_bar(app, false),
                        "settings" => show_main_bar(app, true),
                        "refresh" => trigger_background_app_refresh(app.clone()),
                        "quit" => app.exit(0),
                        _ => {}
                    })
                    .on_tray_icon_event(|tray, event| {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = event
                        {
                            toggle_from_click(tray.app_handle());
                        }
                    });
                if let Some(ref ic) = tray_icon {
                    tray_builder = tray_builder.icon(ic.clone());
                }
                if tray_builder.build(app).is_ok() {
                    break;
                }
                if attempt + 1 < max_attempts {
                    std::thread::sleep(Duration::from_millis(800));
                }
            }

            start_shortcut_toggle_listener(app_handle.clone());

            let (tx, rx) = mpsc::channel::<win32_hooks::HookEvent>();
            let hotkey_active = initial_cfg.consent_asked && initial_cfg.hotkey_authorized;
            win32_hooks::start_hooks(
                tx,
                initial_cfg.hotkey.clone(),
                hotkey_active,
                initial_cfg.show_admin_toast,
            );

            let hook_app = app_handle.clone();
            std::thread::Builder::new()
                .name("magic-explore-hook-dispatch".to_string())
                .spawn(move || {
                    let mut last_toast_global = Instant::now() - Duration::from_secs(10);
                    let mut last_toast_by_hwnd: HashMap<isize, Instant> = HashMap::new();

                    while let Ok(evt) = rx.recv() {
                        match evt {
                            win32_hooks::HookEvent::ToggleBar => {
                                let app_main = hook_app.clone();
                                let _ = hook_app.run_on_main_thread(move || {
                                    toggle_main_bar(&app_main);
                                });
                            }
                            win32_hooks::HookEvent::HideBar => {
                                let app_main = hook_app.clone();
                                let _ = hook_app.run_on_main_thread(move || {
                                    hide_main_bar(&app_main, false);
                                });
                            }
                            win32_hooks::HookEvent::CaptureCancelled => {
                                let _ = hook_app.emit("hotkey-capture-cancelled", ());
                            }
                            win32_hooks::HookEvent::Captured(hk) => {
                                let (blocked, reason) = check_windows_conflict(&hk);
                                let payload = HotkeyCapturedPayload {
                                    display: hk.display_string(),
                                    hotkey: hk,
                                    blocked,
                                    conflict_reason: reason.map(|s| s.to_string()),
                                };
                                let _ = hook_app.emit("hotkey-captured", payload);
                            }
                            win32_hooks::HookEvent::AdminWindowFocused(target_hwnd) => {
                                let now = Instant::now();
                                if now.duration_since(last_toast_global) < Duration::from_millis(3200) {
                                    continue;
                                }
                                if let Some(prev) = last_toast_by_hwnd.get(&target_hwnd) {
                                    if now.duration_since(*prev) < Duration::from_secs(15) {
                                        continue;
                                    }
                                }
                                last_toast_global = now;
                                last_toast_by_hwnd.insert(target_hwnd, now);

                                if let Some(toast_win) = hook_app.get_webview_window("admin-toast") {
                                    if let Some(toast_hwnd) = get_hwnd(&toast_win) {
                                        let hk_label = {
                                            let st = hook_app.state::<AppState>();
                                            let g = st.config.lock().unwrap();
                                            g.hotkey.display_string()
                                        };
                                        win32_hooks::show_toast_at_top(toast_hwnd, target_hwnd);
                                        let _ = toast_win.emit(
                                            "admin-toast-show",
                                            AdminToastPayload {
                                                message: format!(
                                                    "{} pausado nesta janela",
                                                    hk_label
                                                ),
                                            },
                                        );

                                        let st = hook_app.state::<AppState>();
                                        let seq = st.toast_seq.fetch_add(1, Ordering::Relaxed) + 1;
                                        let hide_app = hook_app.clone();
                                        std::thread::spawn(move || {
                                            std::thread::sleep(Duration::from_millis(3150));
                                            let st = hide_app.state::<AppState>();
                                            if st.toast_seq.load(Ordering::Relaxed) == seq {
                                                if let Some(tw) = hide_app.get_webview_window("admin-toast") {
                                                    let _ = tw.emit("admin-toast-hide", ());
                                                    std::thread::sleep(Duration::from_millis(240));
                                                    if let Some(th) = get_hwnd(&tw) {
                                                        win32_hooks::hide_hwnd(th);
                                                    }
                                                }
                                            }
                                        });
                                    }
                                }
                            }
                        }
                    }
                })?;

            trigger_background_app_refresh(app_handle.clone());

            if !initial_cfg.consent_asked || !is_autostart_launch {
                show_main_bar(&app_handle, false);
            }

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("Erro ao executar Magic Explore");
}
