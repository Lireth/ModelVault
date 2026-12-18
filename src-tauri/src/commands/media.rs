//! 媒体/网络内部命令（供未来业务通道与诊断复用；不替代旧 IPC 契约）。
//!
//! - 缩略图：延迟获取/后台 drain/清理/按源图移除（ThumbService 持久状态）；
//! - Civitai：模型类型查询与 by-hash 反查（共享 NetworkRuntime 代理/Cookie）。
//!
//! 不提供"把图片字节回传前端"的命令：图片统一经 mvimg/civimg 自定义协议以
//! 二进制流加载，避免 Base64 膨胀与重复传输。

use std::collections::HashSet;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_core::media::thumbs::THUMB_GEN_CONCURRENCY;
use modelvault_core::net::civitai::{
    fetch_civitai_model_type, fetch_civitai_version_by_hash, CIVITAI_DISABLED_ERROR,
};
use modelvault_core::paths::path_key;
use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::ipc;
use crate::media::MediaRuntime;

fn main_window_only(window: &WebviewWindow) -> Result<(), IpcError> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err(IpcError::new(codes::SECURITY, "不允许的 IPC 来源"))
    }
}

fn runtime_error(err: modelvault_core::net::NetError) -> IpcError {
    if err.is_canceled() {
        IpcError::new(codes::CANCELED, err.message)
    } else if err.is_timeout() {
        IpcError::new(codes::NETWORK, err.message)
    } else {
        IpcError::new(codes::NETWORK, err.message)
    }
}

/// `media_get_thumb_path`：延迟获取缩略图路径（未命中返回空串并登记后台任务）。
#[tauri::command]
pub async fn media_get_thumb_path(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let Some(path) = map
        .get("path")
        .and_then(|v| v.as_str())
        .filter(|p| !p.is_empty())
    else {
        return ApiResult::err(IpcError::validation("path 缺失或无效"));
    };
    if path.chars().count() > 4096 {
        return ApiResult::err(IpcError::validation("path 过长"));
    }
    let runtime = app.state::<MediaRuntime>();
    let root = runtime.current_root();
    let thumb_path = runtime
        .thumbs
        .get_thumb_path_deferred(root.as_deref(), path)
        .await;
    ApiResult::ok(json!({ "thumbPath": thumb_path }))
}

/// `media_drain_thumbs`：处理后台延迟生成队列（固定并发 4），返回新生成条目。
#[tauri::command]
pub async fn media_drain_thumbs(app: AppHandle, window: WebviewWindow) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    let runtime = app.state::<MediaRuntime>();
    let root = runtime.current_root();
    let generated = runtime
        .thumbs
        .drain_deferred_thumbs(root.as_deref(), THUMB_GEN_CONCURRENCY)
        .await;
    // 渲染等待期间切库：丢弃本轮结果（与旧 #44 跨根防护一致）
    let root_now = runtime.current_root();
    let root_changed = match (root.as_deref(), root_now.as_deref()) {
        (Some(a), Some(b)) => path_key(a) != path_key(b),
        (None, None) => false,
        _ => true,
    };
    if root_changed {
        return ApiResult::ok(json!({ "generated": [] }));
    }
    let items: Vec<Value> = generated
        .into_iter()
        .map(|item| json!({ "absCover": item.abs_cover, "thumbPath": item.thumb_path }))
        .collect();
    ApiResult::ok(json!({ "generated": items }))
}

/// `media_clear_thumbs_queue`：清空缩略图延迟队列与短 TTL 缓存（切库/退出时使用）。
#[tauri::command]
pub fn media_clear_thumbs_queue(app: AppHandle, window: WebviewWindow) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    app.state::<MediaRuntime>().thumbs.clear_deferred_jobs();
    ApiResult::ok(json!({ "ok": true }))
}

/// `media_prune_thumbs`：清理不在保留名单内的缩略图文件。
#[tauri::command]
pub async fn media_prune_thumbs(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let keep_names: HashSet<String> = map
        .get("keepNames")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str())
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if keep_names.len() > 200_000 {
        return ApiResult::err(IpcError::new(codes::LIMIT, "keepNames 数量超限"));
    }
    let runtime = app.state::<MediaRuntime>();
    let root = runtime.current_root();
    let removed = runtime
        .thumbs
        .prune_thumbs(root.as_deref(), &keep_names)
        .await;
    ApiResult::ok(json!({ "removed": removed }))
}

/// `media_remove_thumbs_for_sources`：按源图路径哈希前缀删除对应缩略图。
#[tauri::command]
pub async fn media_remove_thumbs_for_sources(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let paths: Vec<String> = map
        .get("paths")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if paths.len() > 500 || paths.iter().any(|path| path.chars().count() > 4096) {
        return ApiResult::err(IpcError::validation("paths 数量或长度超限"));
    }
    let runtime = app.state::<MediaRuntime>();
    let root = runtime.current_root();
    let removed = runtime
        .thumbs
        .remove_thumbs_for_sources(root.as_deref(), &paths)
        .await;
    ApiResult::ok(json!({ "removed": removed }))
}

/// `media_read_thumb_snapshot`：读取缩略图目录文件名快照（不存在返回 null）。
#[tauri::command]
pub async fn media_read_thumb_snapshot(app: AppHandle, window: WebviewWindow) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    let runtime = app.state::<MediaRuntime>();
    let root = runtime.current_root();
    let snapshot = runtime.thumbs.read_dir_snapshot(root.as_deref()).await;
    match snapshot {
        Some(names) => {
            let mut list: Vec<String> = names.into_iter().collect();
            list.sort();
            ApiResult::ok(json!({ "names": list }))
        }
        None => ApiResult::ok(json!({ "names": Value::Null })),
    }
}

fn require_civitai_enabled(runtime: &MediaRuntime) -> Result<(), IpcError> {
    if runtime.civitai_enabled() {
        Ok(())
    } else {
        Err(IpcError::new(codes::DISABLED, CIVITAI_DISABLED_ERROR))
    }
}

/// `civitai_fetch_model_type`：按模型 id 查询类型与标签（Rust 侧唯一网络实现）。
#[tauri::command]
pub async fn civitai_fetch_model_type(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let model_id = map
        .get("modelId")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit()))
        .map(str::to_string);
    let Some(model_id) = model_id else {
        return ApiResult::err(IpcError::validation("modelId 无效（应为数字模型 ID）"));
    };
    let runtime = app.state::<MediaRuntime>();
    if let Err(err) = require_civitai_enabled(&runtime) {
        return ApiResult::err(err);
    }
    let http = runtime.network.client();
    match fetch_civitai_model_type(&http, &runtime.throttle, &model_id, None).await {
        Ok(lookup) => ApiResult::ok(json!(lookup)),
        Err(err) => ApiResult::err(runtime_error(err)),
    }
}

/// `civitai_fetch_version_by_hash`：按 SHA256 反查 Civitai 版本信息。
#[tauri::command]
pub async fn civitai_fetch_version_by_hash(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    if let Err(err) = main_window_only(&window) {
        return ApiResult::err(err);
    }
    let map = match ipc::payload_object(payload) {
        Ok(map) => map,
        Err(err) => return ApiResult::err(err),
    };
    let hash = map
        .get("hash")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|value| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|value| value.to_ascii_lowercase());
    let Some(hash) = hash else {
        return ApiResult::err(IpcError::validation(
            "hash 无效（应为 64 位十六进制 SHA256）",
        ));
    };
    let runtime = app.state::<MediaRuntime>();
    if let Err(err) = require_civitai_enabled(&runtime) {
        return ApiResult::err(err);
    }
    let http = runtime.network.client();
    match fetch_civitai_version_by_hash(&http, &runtime.throttle, &hash, None).await {
        Ok(lookup) => ApiResult::ok(json!(lookup)),
        Err(err) => ApiResult::err(runtime_error(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_error_maps_codes() {
        let canceled = runtime_error(modelvault_core::net::NetError::canceled());
        assert_eq!(canceled.code, codes::CANCELED);
        let timeout = runtime_error(modelvault_core::net::NetError::timeout("超时"));
        assert_eq!(timeout.code, codes::NETWORK);
    }
}
