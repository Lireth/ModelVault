//! 窗口域命令：`window:setTheme`。

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::ipc::wrapper;

/// 主题对应的窗口背景色（与旧 `theme.js` 的窗口底色保持一致）。
fn theme_background_color(theme: &str) -> (u8, u8, u8) {
    match theme {
        "light" => (0xf5, 0xf7, 0xfa),
        _ => (0x10, 0x14, 0x18),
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
            let (r, g, b) = theme_background_color(&theme);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_colors_match_renderer_palette() {
        assert_eq!(theme_background_color("dark"), (0x10, 0x14, 0x18));
        assert_eq!(theme_background_color("light"), (0xf5, 0xf7, 0xfa));
        assert_eq!(theme_background_color("unknown"), (0x10, 0x14, 0x18));
    }
}
