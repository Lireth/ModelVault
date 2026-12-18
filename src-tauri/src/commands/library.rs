//! 存储库级命令：`models:crossLibraryOverview`（跨库总览）。

use std::path::Path;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_core::overview::collect_library_overview;
use modelvault_core::transfer::{precheck_transfer, transfer_models_to_library, TransferProgress};
use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::business;
use crate::events;
use crate::ipc::wrapper;
use crate::platform::shell::free_space_bytes;
use crate::state::AppState;

fn business_err(message: impl Into<String>) -> IpcError {
    IpcError::new(codes::BUSINESS, message)
}

/// `models:crossLibraryOverview`
#[tauri::command]
pub async fn models_cross_library_overview(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:crossLibraryOverview",
        payload,
        |_payload, ctx| async move {
            let settings = match business::load_settings().await {
                Ok(settings) => settings,
                Err(err) => return ApiResult::err(err),
            };
            let active = ctx
                .app
                .state::<AppState>()
                .current_root()
                .map(|r| r.to_string_lossy().into_owned());
            let result = collect_library_overview(&settings, active.as_deref()).await;
            ApiResult::ok(result)
        },
    )
    .await
}

/// `models:transferPrecheck`
#[tauri::command]
pub async fn models_transfer_precheck(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:transferPrecheck",
        payload,
        |payload, ctx| async move {
            let ids: Vec<String> = payload
                .get("ids")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            if ids.is_empty() {
                return ApiResult::err(business_err("没有可传输的模型"));
            }
            if ids.len() > 500 {
                return ApiResult::err(business_err("单次最多传输 500 个模型"));
            }
            let target_root = payload
                .get("targetRoot")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let mode = payload
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("copy")
                .to_string();
            let settings = match business::load_settings().await {
                Ok(settings) => settings,
                Err(err) => return ApiResult::err(err),
            };
            let current_root = ctx.app.state::<AppState>().current_root();
            let free = if target_root.is_empty() {
                None
            } else {
                free_space_bytes(Path::new(&target_root))
            };
            let result = precheck_transfer(
                &settings,
                current_root.as_deref(),
                &ids,
                &target_root,
                &mode,
                free,
            )
            .await;
            if let Some(error) = result.get("error").and_then(|v| v.as_str()) {
                return ApiResult::err(business_err(error));
            }
            ApiResult::ok(result)
        },
    )
    .await
}

/// `models:transferToLibrary`
#[tauri::command]
pub async fn models_transfer_to_library(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:transferToLibrary",
        payload,
        |payload, ctx| async move {
            let ids: Vec<String> = payload
                .get("ids")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            if ids.is_empty() {
                return ApiResult::err(business_err("没有可传输的模型"));
            }
            if ids.len() > 500 {
                return ApiResult::err(business_err("单次最多传输 500 个模型"));
            }
            let target_root = payload
                .get("targetRoot")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let mode = payload
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("copy")
                .to_string();
            let settings = match business::load_settings().await {
                Ok(settings) => settings,
                Err(err) => return ApiResult::err(err),
            };
            let state = ctx.app.state::<AppState>();
            let current_root = state.current_root();
            let Some(_guard) = state.maintenance.try_acquire("import", Some(&target_root)) else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let cancel = ctx.cancel.clone();
            let app_for_progress = ctx.app.clone();
            let result = {
                let mut meta = state.meta.lock().await;
                transfer_models_to_library(
                    &settings,
                    current_root.as_deref(),
                    &mut meta,
                    &ids,
                    &target_root,
                    &mode,
                    cancel.as_ref(),
                    |progress: TransferProgress| {
                        let _ = events::emit_to_main(
                            &app_for_progress,
                            "models:transferProgress",
                            progress.to_json(),
                        );
                    },
                )
                .await
            };
            if let Some(error) = result.get("error").and_then(|v| v.as_str()) {
                return ApiResult::err(business_err(error));
            }
            ApiResult::ok(result)
        },
    )
    .await
}
