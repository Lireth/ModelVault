//! 主窗口装配与生命周期（对应旧 `src/main/windows/mainWindow.js` 与 `src/main/menu.js`）：
//!
//! - 无边框窗口创建：1200×800、最小 960×640、隐藏原生标题栏（前端自绘控件）；
//! - 窗口状态持久化：`%APPDATA%\modelvault\window-state.json`，与 Electron 字段/校验
//!   规则一致（64KB 上限、几何范围、显示器可见性、最大化状态），原子写入；
//! - 关闭前同步落盘窗口状态；主窗口是唯一窗口，关闭后进程随最后一个窗口退出；
//! - 导航拦截（仅允许应用自身 URL）与外链收敛（白名单 + 默认浏览器）；
//! - 系统主题：启动按已保存设置 + 系统亮暗选窗口底色，运行时由 `window:setTheme` 同步；
//! - 单实例第二实例拉起时恢复/聚焦已有主窗口；
//! - 窗口级快捷键（F11 全屏 / 开发期 DevTools、重载）由前端捕获后调用 Rust 执行。
//!
//! 未迁移项（见最终报告）：Electron `render-process-gone` 自动重载与放弃弹框
//! 依赖主进程级渲染崩溃事件，Tauri 2 当前未暴露等价 WebView2 进程崩溃回调，
//! 保留为后续版本补齐项；`window-all-closed` 的 store/index 落盘编排随对应
//! 业务存储服务迁移一并接入。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::webview::{NewWindowResponse, PermissionKind, PermissionResponse};
use tauri::window::Color;
use tauri::{
    AppHandle, Manager, Theme, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

use modelvault_core::fs::atomic_write_file;
use modelvault_core::paths::{io_path, window_state_file};

/// 默认窗口尺寸（与 Electron 一致）。
pub const DEFAULT_WIDTH: f64 = 1200.0;
pub const DEFAULT_HEIGHT: f64 = 800.0;
/// 最小窗口尺寸（与 Electron 一致）。
pub const MIN_WIDTH: f64 = 960.0;
pub const MIN_HEIGHT: f64 = 640.0;

/// 窗口状态文件大小上限（64KB）。
const MAX_STATE_FILE_BYTES: u64 = 64 * 1024;
const MIN_DIMENSION: f64 = 200.0;
const MAX_DIMENSION: f64 = 200.0 * 100.0; // 20000
const MAX_COORDINATE: f64 = 100_000.0;

/// 持久化窗口状态（字段与 Electron `window-state.json` 完全兼容）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub maximized: bool,
}

/// 显示器逻辑工作区（DIP，用于启动可见性校验）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// 窗口主题配色（与旧 `src/main/theme.js` 同源）。
pub fn theme_colors(theme: &str) -> (u8, u8, u8) {
    match theme {
        "light" => (0xf5, 0xf7, 0xfa),
        _ => (0x10, 0x14, 0x18),
    }
}

/// 根据设置主题与系统亮暗解析有效主题（未知值回退深色，与旧 themeColors 一致）。
pub fn resolve_effective_theme(setting: &str, system_light: bool) -> &'static str {
    match setting {
        "light" => "light",
        "dark" => "dark",
        _ if system_light => "light",
        _ => "dark",
    }
}

/// 几何数值是否合理（与 Electron `isPlausibleGeometry` 一致）。
pub fn is_plausible_geometry(x: f64, y: f64, width: f64, height: f64) -> bool {
    let finite = x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite();
    finite
        && width >= MIN_DIMENSION
        && width <= MAX_DIMENSION
        && height >= MIN_DIMENSION
        && height <= MAX_DIMENSION
        && x.abs() <= MAX_COORDINATE
        && y.abs() <= MAX_COORDINATE
}

/// 窗口矩形是否与任一显示器工作区相交（与旧 `screen.getAllDisplays()` 判定一致）。
pub fn is_visible_on_monitors(state: &WindowState, monitors: &[MonitorBounds]) -> bool {
    monitors.iter().any(|m| {
        state.x + state.width > m.x
            && state.y + state.height > m.y
            && state.x < m.x + m.width
            && state.y < m.y + m.height
    })
}

/// 解析窗口状态字节（纯函数，便于测试）：
/// 超限/损坏/几何非法/不可见均返回 None（回退默认居中窗口）。
pub fn parse_window_state_bytes(bytes: &[u8], monitors: &[MonitorBounds]) -> Option<WindowState> {
    if bytes.len() as u64 > MAX_STATE_FILE_BYTES {
        return None;
    }
    let raw: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let obj = raw.as_object()?;
    let x = obj.get("x")?.as_f64()?;
    let y = obj.get("y")?.as_f64()?;
    let width = obj.get("width")?.as_f64()?;
    let height = obj.get("height")?.as_f64()?;
    if !is_plausible_geometry(x, y, width, height) {
        return None;
    }
    let state = WindowState {
        x,
        y,
        width,
        height,
        maximized: obj
            .get("maximized")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    };
    if !monitors.is_empty() && !is_visible_on_monitors(&state, monitors) {
        return None;
    }
    Some(state)
}

/// 从磁盘加载窗口状态（文件不存在/超限/损坏/不可见返回 None）。
pub fn load_window_state_at(path: &Path, monitors: &[MonitorBounds]) -> Option<WindowState> {
    let meta = std::fs::metadata(io_path(path)).ok()?;
    if meta.len() > MAX_STATE_FILE_BYTES {
        eprintln!(
            "[ModelVault] 窗口状态文件异常膨胀（{} 字节），回退默认窗口状态",
            meta.len()
        );
        return None;
    }
    let bytes = std::fs::read(io_path(path)).ok()?;
    parse_window_state_bytes(&bytes, monitors)
}

/// 原子保存窗口状态（临时文件 + fsync + 带退避 rename）。
pub fn save_window_state_at(path: &Path, state: &WindowState) -> Result<(), String> {
    let text = serde_json::to_vec_pretty(state).map_err(|err| err.to_string())?;
    atomic_write_file(path, &text).map_err(|err| err.message)
}

/// 从 Tauri Monitor 列表转换为逻辑工作区（DIP）。
pub fn logical_monitor_bounds(monitors: &[tauri::Monitor]) -> Vec<MonitorBounds> {
    monitors
        .iter()
        .map(|monitor| {
            let scale = if monitor.scale_factor() > 0.0 {
                monitor.scale_factor()
            } else {
                1.0
            };
            let area = monitor.work_area();
            MonitorBounds {
                x: area.position.x as f64 / scale,
                y: area.position.y as f64 / scale,
                width: area.size.width as f64 / scale,
                height: area.size.height as f64 / scale,
            }
        })
        .collect()
}

/// 启动期读取已保存主题设置（同步轻量读取，不调用完整设置规范化服务）。
fn read_saved_theme_setting() -> String {
    let user_data = modelvault_core::paths::user_data_dir();
    let bootstrap = read_json_object(&user_data.join("settings.json")).unwrap_or_default();
    let folder = bootstrap
        .get("modelsFolder")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut theme = String::from("system");
    if !folder.is_empty() {
        if let Some(library) = read_json_object(
            &Path::new(&folder)
                .join(modelvault_core::store::DATA_DIR)
                .join(modelvault_core::store::LIB_SETTINGS_FILE),
        ) {
            if let Some(value) = library.get("theme").and_then(|v| v.as_str()) {
                theme = value.to_string();
            }
        }
    }
    if let Some(value) = bootstrap.get("theme").and_then(|v| v.as_str()) {
        theme = value.to_string();
    }
    theme
}

fn read_json_object(path: &Path) -> Option<serde_json::Map<String, serde_json::Value>> {
    let bytes = std::fs::read(io_path(path)).ok()?;
    if bytes.len() > 4 * 1024 * 1024 {
        return None;
    }
    match serde_json::from_slice::<serde_json::Value>(&bytes).ok()? {
        serde_json::Value::Object(map) => Some(map),
        _ => None,
    }
}

/// 导航白名单：仅允许应用自身页面（开发服务器或 Tauri 本地协议）。
pub fn is_allowed_navigation(raw: &str, dev: bool) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    if dev {
        let host_ok = matches!(url.host_str(), Some("localhost") | Some("127.0.0.1"));
        return url.scheme() == "http" && host_ok && url.port() == Some(5173);
    }
    match url.scheme() {
        "tauri" => true,
        "http" | "https" => matches!(url.host_str(), Some("tauri.localhost")),
        _ => false,
    }
}

/// 全局窗口状态跟踪（仅主窗口；最大化时保留最大化前的正常边界）。
static WINDOW_TRACKER: Mutex<Option<WindowState>> = Mutex::new(None);

fn effective_scale(window: &WebviewWindow) -> f64 {
    match window.scale_factor() {
        Ok(scale) if scale > 0.0 => scale,
        _ => 1.0,
    }
}

fn current_logical_geometry(window: &WebviewWindow) -> Option<(f64, f64, f64, f64)> {
    let scale = effective_scale(window);
    let position = window.outer_position().ok()?;
    let size = window.inner_size().ok()?;
    Some((
        position.x as f64 / scale,
        position.y as f64 / scale,
        size.width as f64 / scale,
        size.height as f64 / scale,
    ))
}

/// 创建主窗口并恢复上次状态。
pub fn on_setup(app: &mut tauri::App) -> tauri::Result<()> {
    let state_path = window_state_file();
    let monitors = app.available_monitors().unwrap_or_default();
    let bounds = logical_monitor_bounds(&monitors);
    let saved = load_window_state_at(&state_path, &bounds);
    let theme_setting = read_saved_theme_setting();

    let (width, height) = match &saved {
        Some(state) => (state.width, state.height),
        None => (DEFAULT_WIDTH, DEFAULT_HEIGHT),
    };
    let initial_colors = theme_colors(resolve_effective_theme(&theme_setting, false));

    let mut builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("模匣")
        .inner_size(width, height)
        .min_inner_size(MIN_WIDTH, MIN_HEIGHT)
        .decorations(false)
        .resizable(true)
        .visible(false)
        // 与 Electron 的 deny-all 权限策略一致：应用自身不申请媒体/定位/通知等权限
        .on_permission_request(|_webview, _kind: PermissionKind| PermissionResponse::Deny)
        // 关闭 WebView2 内置浏览器快捷键（F5/Ctrl+P 等），窗口快捷键由我们统一接管
        .browser_accelerator_keys(false)
        .zoom_hotkeys_enabled(false)
        // 发布版不启用 DevTools；开发期通过 Rust 快捷键命令显式打开
        .devtools(super::platform::is_dev())
        .background_color(Color(
            initial_colors.0,
            initial_colors.1,
            initial_colors.2,
            255,
        ))
        .on_navigation(move |url| {
            let allowed = is_allowed_navigation(url.as_str(), super::platform::is_dev());
            if !allowed {
                eprintln!(
                    "[ModelVault] 已阻止渲染页面的导航请求: {}",
                    super::platform::security::sanitize_log_text(url.as_str())
                );
            }
            allowed
        })
        .on_new_window(|url, _features| {
            // 外链白名单收敛：https 白名单主机交给系统默认浏览器，其余一律拒绝
            if super::platform::security::is_allowed_external_url(url.as_str()) {
                if let Err(err) = super::platform::shell::open_external_url(url.as_str()) {
                    eprintln!(
                        "[ModelVault] 打开外链失败: {} ({})",
                        super::platform::security::sanitize_log_text(url.as_str()),
                        err
                    );
                }
            } else {
                eprintln!(
                    "[ModelVault] 已拦截非白名单外链打开请求: {}",
                    super::platform::security::sanitize_log_text(url.as_str())
                );
            }
            NewWindowResponse::Deny
        });

    if let Some(state) = &saved {
        builder = builder.position(state.x, state.y);
    } else {
        builder = builder.center();
    }

    let window = builder.build()?;
    let _ = window.hide_menu();

    // 解析跟随系统主题：Tauri 在窗口创建后可读取系统亮暗
    let system_light = matches!(window.theme(), Ok(Theme::Light));
    let effective = resolve_effective_theme(&theme_setting, system_light);
    let (r, g, b) = theme_colors(effective);
    if let Err(err) = window.set_background_color(Some(Color(r, g, b, 255))) {
        eprintln!("[ModelVault] 设置窗口底色失败: {err}");
    }
    if saved.as_ref().map(|s| s.maximized).unwrap_or(false) {
        let _ = window.maximize();
    }

    // 初始化正常边界跟踪（最大化时使用保存的未最大化边界）
    let initial_state = saved.unwrap_or_else(|| {
        let (x, y, w, h) =
            current_logical_geometry(&window).unwrap_or((0.0, 0.0, DEFAULT_WIDTH, DEFAULT_HEIGHT));
        WindowState {
            x,
            y,
            width: w,
            height: h,
            maximized: false,
        }
    });
    if let Ok(mut guard) = WINDOW_TRACKER.lock() {
        *guard = Some(initial_state);
    }

    // 底色与位置/最大化已就绪后再显示，避免白屏闪烁（等价 Electron ready-to-show）
    let _ = window.show();
    let _ = window.set_focus();
    println!(
        "[ModelVault] 主窗口已创建: label={} theme={} isDev={}",
        window.label(),
        effective,
        super::platform::is_dev()
    );
    Ok(())
}

/// 更新跟踪的正常窗口边界（非最大化/全屏/最小化时）。
fn update_tracked_bounds(window: &WebviewWindow) {
    let maximized = window.is_maximized().unwrap_or(false);
    let fullscreen = window.is_fullscreen().unwrap_or(false);
    let minimized = window.is_minimized().unwrap_or(false);
    if maximized || fullscreen || minimized {
        return;
    }
    let Some((x, y, width, height)) = current_logical_geometry(window) else {
        return;
    };
    if !is_plausible_geometry(x, y, width, height) {
        return;
    }
    if let Ok(mut guard) = WINDOW_TRACKER.lock() {
        let maximized_flag = guard.as_ref().map(|s| s.maximized).unwrap_or(false);
        *guard = Some(WindowState {
            x,
            y,
            width,
            height,
            maximized: maximized_flag,
        });
    }
}

/// 应用级窗口事件处理（在 `Builder::on_window_event` 注册）。
pub fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    if window.label() != "main" {
        return;
    }
    match event {
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
            if let Some(webview_window) = window.app_handle().get_webview_window("main") {
                update_tracked_bounds(&webview_window);
            }
        }
        WindowEvent::CloseRequested { .. } => {
            if let Some(webview_window) = window.app_handle().get_webview_window("main") {
                let maximized = webview_window.is_maximized().unwrap_or(false);
                if !maximized
                    && !webview_window.is_fullscreen().unwrap_or(false)
                    && !webview_window.is_minimized().unwrap_or(false)
                {
                    update_tracked_bounds(&webview_window);
                }
                let state = WINDOW_TRACKER
                    .lock()
                    .ok()
                    .and_then(|guard| guard.clone())
                    .or_else(|| {
                        current_logical_geometry(&webview_window).map(|(x, y, width, height)| {
                            WindowState {
                                x,
                                y,
                                width,
                                height,
                                maximized: false,
                            }
                        })
                    });
                if let Some(mut state) = state {
                    state.maximized = maximized;
                    if let Err(err) = save_window_state_at(&window_state_file(), &state) {
                        eprintln!("[ModelVault] 窗口状态保存失败: {err}");
                    }
                }
            }
        }
        WindowEvent::ThemeChanged(_) => {
            // 系统主题变化时前端 matchMedia 会重新应用主题；此处保持背景色同步兜底
            if let Some(webview_window) = window.app_handle().get_webview_window("main") {
                let setting = read_saved_theme_setting();
                if setting == "system" {
                    let system_light = matches!(webview_window.theme(), Ok(Theme::Light));
                    let (r, g, b) = theme_colors(resolve_effective_theme(&setting, system_light));
                    let _ = webview_window.set_background_color(Some(Color(r, g, b, 255)));
                }
            }
        }
        _ => {}
    }
}

/// 聚焦已有主窗口（单实例第二实例启动时调用）。
pub fn focus_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// 当前窗口句柄是否为主窗口。
pub fn is_main_window(window: &WebviewWindow) -> bool {
    window.label() == "main"
}

/// 窗口状态文件路径（供测试与诊断）。
pub fn window_state_path() -> PathBuf {
    window_state_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "modelvault-window-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn theme_colors_match_legacy_theme_js() {
        assert_eq!(theme_colors("dark"), (0x10, 0x14, 0x18));
        assert_eq!(theme_colors("light"), (0xf5, 0xf7, 0xfa));
        assert_eq!(theme_colors("unknown"), (0x10, 0x14, 0x18));
        assert_eq!(resolve_effective_theme("system", true), "light");
        assert_eq!(resolve_effective_theme("system", false), "dark");
        assert_eq!(resolve_effective_theme("dark", true), "dark");
        assert_eq!(resolve_effective_theme("light", false), "light");
    }

    #[test]
    fn parses_valid_state_and_checks_monitor_visibility() {
        let monitors = [MonitorBounds {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1040.0,
        }];
        let raw = br#"{"x":100,"y":80,"width":1200,"height":800,"maximized":true}"#;
        let state = parse_window_state_bytes(raw, &monitors).expect("valid state");
        assert_eq!(state.x, 100.0);
        assert_eq!(state.width, 1200.0);
        assert!(state.maximized);

        // 显示器被拔掉：位置完全在屏幕外 -> 回退
        let offscreen = br#"{"x":5000,"y":5000,"width":1200,"height":800}"#;
        assert!(parse_window_state_bytes(offscreen, &monitors).is_none());
    }

    #[test]
    fn rejects_malformed_or_malicious_state() {
        let monitors = [MonitorBounds {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1040.0,
        }];
        assert!(parse_window_state_bytes(b"{", &monitors).is_none());
        assert!(parse_window_state_bytes(b"[]", &monitors).is_none());
        assert!(
            parse_window_state_bytes(br#"{"x":0,"y":0,"width":-10,"height":800}"#, &monitors)
                .is_none()
        );
        assert!(parse_window_state_bytes(
            br#"{"x":0,"y":0,"width":999999,"height":800}"#,
            &monitors
        )
        .is_none());
        assert!(
            parse_window_state_bytes(br#"{"x":0,"y":0,"width":1e12,"height":800}"#, &monitors)
                .is_none()
        );
        let huge = vec![b' '; (MAX_STATE_FILE_BYTES + 1) as usize];
        assert!(parse_window_state_bytes(&huge, &monitors).is_none());
    }

    #[test]
    fn saves_and_loads_state_atomically() {
        let dir = temp_dir("save");
        let path = dir.join("window-state.json");
        let state = WindowState {
            x: 10.0,
            y: 20.0,
            width: 1280.0,
            height: 720.0,
            maximized: false,
        };
        save_window_state_at(&path, &state).expect("save");
        let monitors = [MonitorBounds {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
        }];
        assert_eq!(load_window_state_at(&path, &monitors), Some(state));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn navigation_whitelist_matches_app_origins_only() {
        assert!(is_allowed_navigation("tauri://localhost/index.html", false));
        assert!(is_allowed_navigation("http://tauri.localhost/", false));
        assert!(!is_allowed_navigation("https://evil.example/", false));
        assert!(!is_allowed_navigation("file:///C:/Windows/win.ini", false));

        assert!(is_allowed_navigation("http://localhost:5173/", true));
        assert!(!is_allowed_navigation("http://localhost:5174/", true));
        assert!(!is_allowed_navigation("https://github.com/", true));
    }
}
