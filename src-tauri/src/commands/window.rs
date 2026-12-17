//! 窗口域命令：`window:setTheme`、窗口级快捷键执行入口 `window_handle_shortcut`。

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::ipc::wrapper;
use crate::platform;
use crate::window as window_mod;

/// 与旧 `menu.js` 对齐的窗口级快捷键动作（仅开发期开放前三个）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutAction {
    ToggleFullscreen,
    ToggleDevtools,
    Reload,
    ForceReload,
}

/// 解析并校验快捷键动作：非开发构建拒绝 DevTools / 重载（保持旧 menu.js 行为）。
pub fn parse_shortcut_action(action: &str, is_dev: bool) -> Result<ShortcutAction, IpcError> {
    match action {
        "toggleFullscreen" => Ok(ShortcutAction::ToggleFullscreen),
        "toggleDevtools" if is_dev => Ok(ShortcutAction::ToggleDevtools),
        "reload" if is_dev => Ok(ShortcutAction::Reload),
        "forceReload" if is_dev => Ok(ShortcutAction::ForceReload),
        "toggleDevtools" | "reload" | "forceReload" => {
            Err(IpcError::unsupported("该快捷键仅在开发环境可用"))
        }
        _ => Err(IpcError::validation("未知的窗口快捷键动作")),
    }
}

/// `window:setTheme`
#[tauri::command]
pub async fn window_set_theme(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "window:setTheme",
        payload,
        |payload, ctx| async move {
            let theme = payload
                .get("theme")
                .and_then(|v| v.as_str())
                .unwrap_or("dark")
                .to_string();
            let (r, g, b) = window_mod::theme_colors(&theme);
            if let Some(main_window) = ctx.app.get_webview_window("main") {
                if let Err(err) =
                    main_window.set_background_color(Some(tauri::window::Color(r, g, b, 255)))
                {
                    return ApiResult::err(IpcError::new(
                        codes::IO,
                        format!("设置窗口背景色失败: {err}"),
                    ));
                }
            }
            ApiResult::ok(json!({ "ok": true, "theme": theme }))
        },
    )
    .await
}

/// `window_handle_shortcut`
/// 前端窗口 keydown 捕获后调用（等价 Electron `before-input-event`）：
/// - F11 切换全屏（始终可用）；
/// - Ctrl+Shift+I / Ctrl+R / Ctrl+Shift+R 仅开发构建可用（发布版拒绝）。
#[tauri::command]
pub fn window_handle_shortcut(window: WebviewWindow, payload: Option<Value>) -> ApiResult<Value> {
    if window.label() != "main" {
        return ApiResult::err(IpcError::new(codes::SECURITY, "不允许的 IPC 来源"));
    }
    let action_text = payload
        .as_ref()
        .and_then(|value| value.get("action"))
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let action = match parse_shortcut_action(action_text, platform::is_dev()) {
        Ok(action) => action,
        Err(err) => return ApiResult::err(err),
    };
    match action {
        ShortcutAction::ToggleFullscreen => {
            let next = !window.is_fullscreen().unwrap_or(false);
            match window.set_fullscreen(next) {
                Ok(()) => ApiResult::ok(json!({ "ok": true, "fullscreen": next })),
                Err(err) => {
                    ApiResult::err(IpcError::new(codes::IO, format!("切换全屏失败: {err}")))
                }
            }
        }
        ShortcutAction::Reload | ShortcutAction::ForceReload => match window.reload() {
            Ok(()) => ApiResult::ok(json!({ "ok": true })),
            Err(err) => {
                ApiResult::err(IpcError::new(codes::IO, format!("重新加载页面失败: {err}")))
            }
        },
        ShortcutAction::ToggleDevtools => {
            #[cfg(debug_assertions)]
            {
                if window.is_devtools_open() {
                    window.close_devtools();
                } else {
                    window.open_devtools();
                }
                ApiResult::ok(json!({ "ok": true }))
            }
            #[cfg(not(debug_assertions))]
            {
                // parse_shortcut_action 已在 release 拒绝；此处仅为类型完备
                ApiResult::err(IpcError::unsupported("该快捷键仅在开发环境可用"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_colors_match_renderer_palette() {
        assert_eq!(window_mod::theme_colors("dark"), (0x10, 0x14, 0x18));
        assert_eq!(window_mod::theme_colors("light"), (0xf5, 0xf7, 0xfa));
        assert_eq!(window_mod::theme_colors("unknown"), (0x10, 0x14, 0x18));
    }

    #[test]
    fn shortcut_actions_enforce_dev_gate() {
        assert_eq!(
            parse_shortcut_action("toggleFullscreen", false).unwrap(),
            ShortcutAction::ToggleFullscreen
        );
        assert_eq!(
            parse_shortcut_action("toggleFullscreen", true).unwrap(),
            ShortcutAction::ToggleFullscreen
        );
        assert_eq!(
            parse_shortcut_action("toggleDevtools", true).unwrap(),
            ShortcutAction::ToggleDevtools
        );
        assert_eq!(
            parse_shortcut_action("reload", true).unwrap(),
            ShortcutAction::Reload
        );
        assert_eq!(
            parse_shortcut_action("forceReload", true).unwrap(),
            ShortcutAction::ForceReload
        );
        assert!(parse_shortcut_action("toggleDevtools", false).is_err());
        assert!(parse_shortcut_action("reload", false).is_err());
        assert!(parse_shortcut_action("forceReload", false).is_err());
        assert!(parse_shortcut_action("quit", true).is_err());
        assert!(parse_shortcut_action("", true).is_err());
    }
}
