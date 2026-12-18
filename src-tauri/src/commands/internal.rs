//! 内部命令（非旧 IPC 契约，仅供基础环境验证与后续兼容层使用）。

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use modelvault_ipc::dto::PingResponse;
use modelvault_ipc::result::ApiResult;
use modelvault_ipc::result::IpcError;

use crate::events;
use crate::ipc;
use crate::platform;

/// 基础测试命令：验证 Tauri 命令注册链路与运行时信息。
#[tauri::command]
pub fn ping() -> ApiResult<PingResponse> {
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    ApiResult::ok(PingResponse {
        pong: true,
        message: "pong".to_string(),
        version: platform::app_version().to_string(),
        is_dev: platform::is_dev(),
        user_data_dir: modelvault_core::paths::user_data_dir()
            .to_string_lossy()
            .into_owned(),
        timestamp_ms,
    })
}

/// 开发/生产环境与运行时信息（内部命令）。
#[tauri::command]
pub fn internal_runtime_info() -> ApiResult<Value> {
    ApiResult::ok(json!({
        "version": platform::app_version(),
        "isDev": platform::is_dev(),
        "buildMode": platform::build_mode(),
        "platform": platform::platform_name(),
        "userDataDir": modelvault_core::paths::user_data_dir().to_string_lossy(),
    }))
}

/// 开发期事件链路验证：向主窗口发送 `internal:test` 事件。
/// 发布构建下拒绝调用（不暴露测试入口）。
#[tauri::command]
pub fn internal_emit_test_event(app: AppHandle, payload: Option<Value>) -> ApiResult<Value> {
    if !platform::is_dev() {
        return ApiResult::err(IpcError::unsupported("该命令仅在开发环境可用"));
    }
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let message = ipc::string_field(&map, "message").unwrap_or_else(|| "hello from tauri".into());
    let _ = events::emit_to_main(
        &app,
        events::INTERNAL_TEST,
        json!({ "message": message, "timestampMs": now_ms() }),
    );
    ApiResult::ok(json!({ "ok": true }))
}

/// 渲染层存活心跳：主窗口 webview 周期上报，用于崩溃/卡死检测与自动恢复。
#[tauri::command]
pub fn internal_renderer_heartbeat(app: AppHandle) -> ApiResult<Value> {
    app.state::<crate::state::AppState>()
        .touch_renderer_heartbeat();
    ApiResult::ok(json!({ "ok": true }))
}

/// 冒烟检查结果回传（仅 `MODELVAULT_SMOKE=1` 且来自主窗口时接受结果并退出）。
#[tauri::command]
pub fn internal_smoke_report(
    app: AppHandle,
    window: tauri::WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    if window.label() != "main" {
        return ApiResult::err(IpcError::new(
            modelvault_ipc::result::codes::SECURITY,
            "不允许的 IPC 来源",
        ));
    }
    if !crate::smoke::is_enabled() {
        return ApiResult::err(IpcError::unsupported("该命令仅在冒烟模式可用"));
    }
    crate::smoke::handle_report(&app, payload.unwrap_or(json!({})));
    ApiResult::ok(json!({ "ok": true }))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use modelvault_ipc::result::ApiResult;

    #[test]
    fn ping_command_responds_pong() {
        match ping() {
            ApiResult::Ok(resp) => {
                assert!(resp.pong);
                assert_eq!(resp.message, "pong");
                assert!(!resp.version.is_empty());
                assert!(!resp.user_data_dir.is_empty());
            }
            _ => panic!("ping 应返回成功响应"),
        }
    }

    #[test]
    fn runtime_info_reports_mode_and_paths() {
        match internal_runtime_info() {
            ApiResult::Ok(info) => {
                assert!(info.get("isDev").is_some());
                assert!(info.get("userDataDir").is_some());
                assert_eq!(
                    info.get("buildMode").and_then(|v| v.as_str()),
                    Some(if cfg!(debug_assertions) {
                        "dev"
                    } else {
                        "release"
                    })
                );
            }
            _ => panic!("internal_runtime_info 应返回成功响应"),
        }
    }
}
