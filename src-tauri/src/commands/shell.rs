//! 系统 Shell 相关旧通道：`models:reveal`（资源管理器定位）。

use serde_json::{json, Value};
use tauri::{AppHandle, WebviewWindow};

use modelvault_core::paths::{is_path_real_within, resolve_real_path_async};
use modelvault_core::settings::store::SettingsService;
use modelvault_ipc::result::ApiResult;

use crate::ipc::wrapper;
use crate::platform;

/// `models:reveal`
#[tauri::command]
pub async fn models_reveal(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:reveal",
        payload,
        |payload, _ctx| async move {
            let target_text = payload
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if target_text.is_empty() {
                return ApiResult::err(modelvault_ipc::result::IpcError::validation("无效的路径"));
            }
            let settings = match SettingsService::load_merged().await {
                Ok(value) => value,
                Err(err) => {
                    return ApiResult::err(modelvault_ipc::result::IpcError::new(
                        err.code,
                        err.message,
                    ))
                }
            };
            let root = settings
                .get("modelsFolder")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if root.is_empty() {
                return ApiResult::err(modelvault_ipc::result::IpcError::validation("无效的路径"));
            }
            let root_path = std::path::PathBuf::from(&root);
            let Some(real_root) = resolve_real_path_async(&root_path).await else {
                return ApiResult::err(modelvault_ipc::result::IpcError::validation("无效的路径"));
            };
            let target = std::path::PathBuf::from(&target_text);
            if !is_path_real_within(&target, &real_root).await {
                return ApiResult::err(modelvault_ipc::result::IpcError::validation("无效的路径"));
            }
            match platform::shell::show_item_in_folder(&target) {
                Ok(()) => ApiResult::ok(json!({ "ok": true })),
                Err(err) => ApiResult::err(modelvault_ipc::result::IpcError::new(
                    modelvault_ipc::result::codes::IO,
                    format!("定位文件失败: {err}"),
                )),
            }
        },
    )
    .await
}
