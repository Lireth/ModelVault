//! 窗口域命令：`window:setTheme`。

use serde_json::{json, Value};
use tauri::AppHandle;

use modelvault_ipc::result::ApiResult;

use crate::ipc;

/// `window:setTheme`
///
/// 当前阶段：记录主题并返回成功；后续接入 Tauri 窗口背景色/主题 API 时在此
/// 同步原生窗口颜色（CSS 主题由渲染层负责，视觉切换已即时生效）。
#[tauri::command]
pub fn window_set_theme(app: AppHandle, payload: Option<Value>) -> ApiResult<Value> {
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let theme = ipc::string_field(&map, "theme").unwrap_or_else(|| "dark".to_string());
    if let Some(window) = crate::main_window(&app) {
        println!("[ModelVault] 主题切换: {theme} (window={})", window.label());
    }
    ApiResult::ok(json!({ "ok": true, "theme": theme }))
}
