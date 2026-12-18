//! 库体检命令：`models:checkHealth` / `models:repairHealth`。

use serde_json::Value;
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_core::store::health::{collect_health, repair_health};
use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::business;
use crate::ipc::wrapper;
use crate::state::AppState;

fn business_err(message: impl Into<String>) -> IpcError {
    IpcError::new(codes::BUSINESS, message)
}

/// `models:checkHealth`
#[tauri::command]
pub async fn models_check_health(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:checkHealth",
        payload,
        |_payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let Some(root) = state.current_root() else {
                return ApiResult::err(business_err("尚未设置模型文件夹"));
            };
            let Some(_guard) = state
                .maintenance
                .try_acquire("health", Some(&root.to_string_lossy()))
            else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let meta = state.meta.lock().await;
            let report = collect_health(&root, &meta).await;
            ApiResult::ok(serde_json::json!({"report": report}))
        },
    )
    .await
}

/// `models:repairHealth`
#[tauri::command]
pub async fn models_repair_health(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:repairHealth",
        payload,
        |_payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let Some(root) = state.current_root() else {
                return ApiResult::err(business_err("尚未设置模型文件夹"));
            };
            let Some(_guard) = state
                .maintenance
                .try_acquire("repair", Some(&root.to_string_lossy()))
            else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let mut meta = state.meta.lock().await;
            let result = repair_health(&root, &mut meta).await;
            ApiResult::ok(result)
        },
    )
    .await
}
