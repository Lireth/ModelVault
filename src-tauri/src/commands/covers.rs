//! 封面域旧通道实现（9 个）：上传/粘贴/导入/设默认/删除/清空/全库清空。

use std::path::PathBuf;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_clipboard_manager::ClipboardExt;

use modelvault_core::media::cover::{
    delete_cover_file, import_cover_from_path, save_cover_buffer, CoverOutcome,
};
use modelvault_core::store::covers::{
    append_cover_meta, build_cover_response, clear_all_covers, clear_covers, delete_cover,
    resolve_cover, set_default_cover,
};
use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::business;
use crate::ipc::wrapper;
use crate::media::MediaRuntime;
use crate::platform;
use crate::platform::clipboard::encode_png_rgba;
use crate::state::AppState;

fn business_err(message: impl Into<String>) -> IpcError {
    IpcError::new(codes::BUSINESS, message)
}

fn cover_error(outcome: CoverOutcome) -> Result<String, IpcError> {
    match outcome {
        CoverOutcome::Ok { cover } => Ok(cover),
        CoverOutcome::Failed { error } => Err(business_err(error)),
    }
}

async fn finish_added_cover(
    app: &AppHandle,
    uuid_id: &str,
    cover_abs: &str,
    meta: Value,
    root: &std::path::Path,
) -> Value {
    let default_abs = meta
        .get("cover")
        .and_then(|v| v.as_str())
        .map(|rel| resolve_cover(root, rel))
        .unwrap_or_default();
    business::refresh_cover_thumbnail(app, uuid_id, &default_abs).await;
    build_cover_response(root, cover_abs, &meta)
}

/// `models:uploadCover`
#[tauri::command]
pub async fn models_upload_cover(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:uploadCover",
        payload,
        |payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let Some(_guard) = state.maintenance.try_acquire("file-op", None) else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let (id, root) = match business::check_model_id_in_root_real(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
                "模型不在当前根目录内，无法添加封面",
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let parent = ctx.app.get_webview_window("main");
            let picked = platform::dialog::pick_files(
                &ctx.app,
                parent.as_ref(),
                "选择模型预览图",
                &["png", "jpg", "jpeg", "webp", "gif", "bmp"],
                false,
                None,
            )
            .await;
            let Some(source) = picked.first() else {
                return ApiResult::ok(json!({"canceled": true}));
            };
            let source_text = source.to_string_lossy().into_owned();
            let cover = match cover_error(import_cover_from_path(Some(&root), &source_text).await) {
                Ok(cover) => cover,
                Err(err) => return ApiResult::err(err),
            };
            let mut store = state.meta.lock().await;
            let (_, meta) = match append_cover_meta(&mut store, &root, &id, &cover) {
                Ok(value) => value,
                Err(message) => return ApiResult::err(business_err(message)),
            };
            store.save_delta_now().await;
            drop(store);
            println!("[ModelVault] 模型封面已添加: {id}");
            let response = finish_added_cover(&ctx.app, &id, &cover, meta, &root).await;
            ApiResult::ok(response)
        },
    )
    .await
}

/// `models:pasteCover`
#[tauri::command]
pub async fn models_paste_cover(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:pasteCover",
        payload,
        |payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let Some(_guard) = state.maintenance.try_acquire("file-op", None) else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let (id, root) = match business::check_model_id_in_root_real(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
                "模型不在当前根目录内，无法添加封面",
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let image = match ctx.app.clipboard().read_image() {
                Ok(image) => image,
                Err(_) => return ApiResult::err(business_err("剪贴板中没有图片内容")),
            };
            let png = match encode_png_rgba(image.width(), image.height(), image.rgba()) {
                Ok(bytes) => bytes,
                Err(message) => return ApiResult::err(business_err(message)),
            };
            let cover = match save_cover_buffer(Some(&root), &png, ".png").await {
                CoverOutcome::Ok { cover } => cover,
                CoverOutcome::Failed { error } => {
                    return ApiResult::err(business_err(error));
                }
            };
            let mut store = state.meta.lock().await;
            let (_, meta) = match append_cover_meta(&mut store, &root, &id, &cover) {
                Ok(value) => value,
                Err(message) => return ApiResult::err(business_err(message)),
            };
            store.save_delta_now().await;
            drop(store);
            println!("[ModelVault] 剪贴板封面已添加: {id}");
            let response = finish_added_cover(&ctx.app, &id, &cover, meta, &root).await;
            ApiResult::ok(response)
        },
    )
    .await
}

/// `models:setDefaultCover`
#[tauri::command]
pub async fn models_set_default_cover(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:setDefaultCover",
        payload,
        |payload, ctx| async move {
            let id = match business::check_model_id(payload.get("id").and_then(|v| v.as_str())) {
                Ok(id) => id,
                Err(err) => return ApiResult::err(err),
            };
            let cover = payload
                .get("cover")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("");
            if cover.is_empty() {
                return ApiResult::err(business_err("无效的封面参数"));
            }
            let state = ctx.app.state::<AppState>();
            let root = match state.current_root() {
                Some(root) => root,
                None => return ApiResult::err(business_err("模型不在当前根目录内")),
            };
            let mut store = state.meta.lock().await;
            let (abs, meta) = match set_default_cover(&mut store, &root, &id, cover) {
                Ok(value) => value,
                Err(message) => return ApiResult::err(business_err(message)),
            };
            store.save_delta_now().await;
            drop(store);
            business::refresh_cover_thumbnail(&ctx.app, &id, &abs).await;
            ApiResult::ok(build_cover_response(&root, &abs, &meta))
        },
    )
    .await
}

/// `models:deleteCover`
#[tauri::command]
pub async fn models_delete_cover(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:deleteCover",
        payload,
        |payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let Some(_guard) = state.maintenance.try_acquire("file-op", None) else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let (id, root) = match business::check_model_id_in_root_real(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
                "模型不在当前根目录内，无法删除封面",
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let cover = payload
                .get("cover")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("");
            if cover.is_empty() {
                return ApiResult::err(business_err("无效的封面参数"));
            }
            let mut store = state.meta.lock().await;
            let (default_abs, meta, deleted_abs) = match delete_cover(&mut store, &root, &id, cover)
            {
                Ok(value) => value,
                Err(message) => return ApiResult::err(business_err(message)),
            };
            store.save_delta_now().await;
            drop(store);
            if !deleted_abs.is_empty() {
                delete_cover_file(Some(&root), &deleted_abs).await;
            }
            println!("[ModelVault] 封面已删除: {id} -> {cover}");
            ApiResult::ok(build_cover_response(&root, &default_abs, &meta))
        },
    )
    .await
}

/// `models:clearCovers`
#[tauri::command]
pub async fn models_clear_covers(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:clearCovers",
        payload,
        |payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let Some(_guard) = state.maintenance.try_acquire("file-op", None) else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let (id, root) = match business::check_model_id_in_root_real(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
                "模型不在当前根目录内，无法移除封面",
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let mut store = state.meta.lock().await;
            let (response, deletions) = match clear_covers(&mut store, &root, &id) {
                Ok(value) => value,
                Err(message) => return ApiResult::err(business_err(message)),
            };
            store.save_delta_now().await;
            drop(store);
            for abs in deletions {
                delete_cover_file(Some(&root), &abs).await;
            }
            println!("[ModelVault] 已移除全部示例图: {id}");
            ApiResult::ok(response)
        },
    )
    .await
}

/// `models:clearAllCovers`
#[tauri::command]
pub async fn models_clear_all_covers(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:clearAllCovers",
        payload,
        |_payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let Some(_guard) = state.maintenance.try_acquire("file-op", None) else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let root = match state.current_root() {
                Some(root) => root,
                None => return ApiResult::err(business_err("尚未选择模型库")),
            };
            let (cleared, images, deletions) = {
                let mut store = state.meta.lock().await;
                let result = clear_all_covers(&mut store, &root);
                if result.0 > 0 {
                    store.save_delta_now().await;
                }
                result
            };
            for abs in &deletions {
                delete_cover_file(Some(&root), abs).await;
            }
            let runtime = ctx.app.state::<MediaRuntime>();
            runtime
                .thumbs
                .remove_thumbs_for_sources(Some(&root), &deletions)
                .await;
            println!("[ModelVault] 已清空全部示例图: {cleared} 个模型共 {images} 张");
            ApiResult::ok(json!({"cleared": cleared, "images": images}))
        },
    )
    .await
}

/// `models:importCover`
#[tauri::command]
pub async fn models_import_cover(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:importCover",
        payload,
        |payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let Some(_guard) = state.maintenance.try_acquire("file-op", None) else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let (id, root) = match business::check_model_id_in_root_real(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
                "模型不在当前根目录内，无法导入封面",
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let source = payload
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if source.is_empty() {
                return ApiResult::err(business_err("无效的文件路径"));
            }
            let cover = match cover_error(import_cover_from_path(Some(&root), &source).await) {
                Ok(cover) => cover,
                Err(err) => return ApiResult::err(err),
            };
            let mut store = state.meta.lock().await;
            let (_, meta) = match append_cover_meta(&mut store, &root, &id, &cover) {
                Ok(value) => value,
                Err(message) => return ApiResult::err(business_err(message)),
            };
            store.save_delta_now().await;
            drop(store);
            println!("[ModelVault] 拖拽封面已添加: {id}");
            let response = finish_added_cover(&ctx.app, &id, &cover, meta, &root).await;
            ApiResult::ok(response)
        },
    )
    .await
}

/// `models:checkHealth` / `models:repairHealth` 暂由 library-health 模块实现。
pub fn _placeholder(_: &PathBuf) {}
