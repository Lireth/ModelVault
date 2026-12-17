//! 存储与设置域基础命令：`models:loadStore` / `models:chooseFolder` /
//! `settings:update`。
//!
//! 当前为壳层联调的最小实现：返回空设置与无缓存索引，使前端正常进入首启
//! 引导界面；真实设置读取、索引加载与扫描链路在后续阶段迁移。

use serde_json::{json, Value};
use tauri::State;

use modelvault_ipc::result::ApiResult;

use crate::ipc;
use crate::state::AppState;

/// `models:loadStore`
#[tauri::command]
pub fn models_load_store() -> ApiResult<Value> {
    ApiResult::ok(json!({
        "settings": {},
        "cachedIndex": null,
        "rootStatuses": [],
        "folderMissing": false,
    }))
}

/// `models:chooseFolder`
///
/// 原生目录选择后续经 Tauri dialog 插件接入；当前返回 null（取消语义），
/// 前端调用方按既有 `if (!folder) return` 安全处理。
#[tauri::command]
pub fn models_choose_folder() -> ApiResult<Option<String>> {
    ApiResult::ok(None)
}

/// `settings:update`
#[tauri::command]
pub fn settings_update(state: State<'_, AppState>, payload: Option<Value>) -> ApiResult<Value> {
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let settings = state.merge_settings(&map);
    ApiResult::ok(json!({ "settings": settings }))
}
