//! 存储与设置域命令：`models:loadStore` / `settings:update`。
//!
//! 当前为真实文件读写的基础迁移（保留旧文件位置/字段/分层规则）：
//! - `settings:update`：按引导键与库键分别原子写入 `settings.json`；
//! - `models:loadStore`：读取合并设置、模型库存在性、本地索引快照（仅快照，
//!   不含增量日志回放与元数据覆盖）并返回旧响应形状。

use std::path::Path;

use serde_json::{json, Value};
use tauri::{AppHandle, WebviewWindow};

use modelvault_core::settings::store::{
    collect_root_statuses, read_index_snapshot, registered_folders, SettingsService,
};
use modelvault_ipc::result::{ApiResult, IpcError};

use tauri::Manager;

use crate::ipc::wrapper;
use crate::media::MediaRuntime;

fn map_core_error(err: modelvault_core::fs::FsError) -> IpcError {
    IpcError::new(err.code, err.message)
}

/// `models:loadStore`
#[tauri::command]
pub async fn models_load_store(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:loadStore",
        payload,
        |_payload, ctx| async move {
            let settings = match SettingsService::load_merged().await {
                Ok(settings) => settings,
                Err(err) => return ApiResult::err(map_core_error(err)),
            };
            ctx.app.state::<MediaRuntime>().apply_settings(&settings);
            let folders = registered_folders(&settings);
            let root_statuses = collect_root_statuses(&folders).await;
            let active = settings
                .get("modelsFolder")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let folder_missing = if active.is_empty() {
                false
            } else {
                !tokio::fs::metadata(modelvault_core::paths::io_path(Path::new(&active)))
                    .await
                    .map(|meta| meta.is_dir())
                    .unwrap_or(false)
            };
            let cached_index = if active.is_empty() || folder_missing {
                Value::Null
            } else {
                match read_index_snapshot(Path::new(&active)).await {
                    Ok(Some(index)) => index,
                    Ok(None) => Value::Null,
                    Err(err) => return ApiResult::err(map_core_error(err)),
                }
            };
            ApiResult::ok(json!({
                "settings": settings,
                "cachedIndex": cached_index,
                "folderMissing": folder_missing,
                "rootStatuses": root_statuses,
            }))
        },
    )
    .await
}

/// `settings:update`
#[tauri::command]
pub async fn settings_update(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "settings:update",
        payload,
        |payload, ctx| async move {
            let settings = match SettingsService::update(&payload).await {
                Ok(settings) => settings,
                Err(err) => return ApiResult::err(map_core_error(err)),
            };
            // 设置保存后同步代理/库根/Civitai 开关到媒体与网络运行时
            ctx.app.state::<MediaRuntime>().apply_settings(&settings);
            ApiResult::ok(json!({ "settings": settings }))
        },
    )
    .await
}
