//! Civitai 域旧通道实现：识别 / 一键补全 / 标签分配 / 示例图导入 / 哈希预热。

use std::path::Path;
use std::time::UNIX_EPOCH;

use serde_json::{json, Map, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_core::media::cover::save_cover_buffer;
use modelvault_core::media::hash::sha256_file_hex;
use modelvault_core::net::civitai::media::{download_civitai_image, DownloadOutcome};
use modelvault_core::net::civitai::throttle::CIVITAI_DISABLED_ERROR;
use modelvault_core::net::civitai::{
    civitai_complete_patch, fetch_civitai_model_type, fetch_civitai_version_by_hash,
    parse_civitai_model_id,
};
use modelvault_core::scan::classify_model;
use modelvault_core::store::covers::{append_cover_meta, build_cover_response, resolve_cover};
use modelvault_core::store::to_rel_key;
use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::business;
use crate::ipc::wrapper;
use crate::media::MediaRuntime;
use crate::state::AppState;

const MAX_IMPORT_IMAGES: usize = 20;
const CIVITAI_MISS_TTL_MS: u64 = 24 * 60 * 60 * 1000;

fn business_err(message: impl Into<String>) -> IpcError {
    IpcError::new(codes::BUSINESS, message)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

async fn reject_if_disabled() -> Result<(), IpcError> {
    let settings = business::load_settings().await?;
    if settings.get("civitaiEnabled").and_then(|v| v.as_bool()) == Some(false) {
        return Err(IpcError::new(codes::DISABLED, CIVITAI_DISABLED_ERROR));
    }
    Ok(())
}

async fn file_mtime_ms(id: &str) -> Option<f64> {
    tokio::fs::metadata(modelvault_core::paths::io_path(Path::new(id)))
        .await
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs_f64() * 1000.0)
}

async fn meta_snapshot(app: &AppHandle, id: &str) -> Value {
    let state = app.state::<AppState>();
    let meta = state.meta.lock().await;
    meta.get_model_meta(id).unwrap_or_else(|| json!({}))
}

fn meta_map(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

/// 确保拿到当前有效 SHA256（命中 hashMtime 缓存零读取），并回写缓存字段。
async fn ensure_hash(
    app: &AppHandle,
    id: &str,
    mtime_ms: f64,
    error_prefix: &str,
) -> Result<(String, Value), IpcError> {
    let meta = meta_snapshot(app, id).await;
    let cached_hash = meta
        .get("hash")
        .and_then(|v| v.as_str())
        .filter(|h| !h.is_empty())
        .map(|h| h.to_string());
    let cached_mtime = meta
        .get("hashMtime")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    if let Some(hash) = cached_hash {
        if (cached_mtime - mtime_ms).abs() < 0.001 {
            return Ok((hash, meta));
        }
    }
    let hash = sha256_file_hex(Path::new(id))
        .await
        .map_err(|err| business_err(format!("{error_prefix}: 计算文件哈希失败: {err}")))?;
    let state = app.state::<AppState>();
    let mut store = state.meta.lock().await;
    let mut latest = meta_map(&store.get_model_meta(id).unwrap_or_else(|| json!({})));
    latest.insert("hash".into(), json!(hash));
    latest.insert("hashMtime".into(), json!(mtime_ms));
    let saved = store
        .set_model_meta(id, &Value::Object(latest))
        .unwrap_or_else(|| json!({}));
    store.save_delta_now().await;
    Ok((hash, saved))
}

fn is_miss_cached(meta: &Value, hash: &str) -> bool {
    let miss_hash = meta
        .get("civitaiMissHash")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let miss_at = meta
        .get("civitaiMissAt")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as u64;
    miss_hash == hash && miss_at > 0 && now_ms().saturating_sub(miss_at) < CIVITAI_MISS_TTL_MS
}

fn civitai_type_to_tag(value: &str) -> &'static str {
    match value.trim().to_lowercase().as_str() {
        "character" => "role",
        "style" => "style",
        "concept" => "concept",
        "clothing" => "outfit",
        "background" => "background",
        "pose" | "poses" => "pose",
        "tool" => "tool",
        _ => "",
    }
}

fn civitai_tags_to_tag(tags: &[String]) -> &'static str {
    for tag in tags {
        let mapped = civitai_type_to_tag(tag);
        if !mapped.is_empty() {
            return mapped;
        }
    }
    ""
}

fn info_value(info: &modelvault_core::net::civitai::CivitaiVersionInfo) -> Value {
    json!({
        "modelName": info.model_name,
        "versionName": info.version_name,
        "baseModel": info.base_model,
        "trainedWords": info.trained_words,
        "description": info.description,
        "images": info.images,
    })
}

fn net_lookup_error(message: Option<String>) -> IpcError {
    business_err(message.unwrap_or_else(|| "Civitai 查询失败".to_string()))
}

/// `models:civitaiIdentify`
#[tauri::command]
pub async fn models_civitai_identify(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:civitaiIdentify",
        payload,
        |payload, ctx| async move {
            if let Err(err) = reject_if_disabled().await {
                return ApiResult::err(err);
            }
            let (id, _root) = match business::check_model_id_in_root(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let Some(mtime) = file_mtime_ms(&id).await else {
                return ApiResult::err(business_err("模型文件不存在"));
            };
            let (hash, meta) = match ensure_hash(&ctx.app, &id, mtime, "Civitai 识别失败").await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let force = payload.get("force").and_then(|v| v.as_bool()) == Some(true);
            let fill_missing = payload.get("fillMissing").and_then(|v| v.as_bool()) == Some(true);
            if !force && is_miss_cached(&meta, &hash) {
                return ApiResult::ok(json!({"found": false, "cachedMiss": true}));
            }
            let (cancel_token, cancel_task) = business::cancel_bridge(ctx.cancel.as_ref());
            let runtime = ctx.app.state::<MediaRuntime>();
            let http = runtime.network.client();
            let lookup =
                fetch_civitai_version_by_hash(&http, &runtime.throttle, &hash, Some(&cancel_token))
                    .await;
            if let Some(task) = cancel_task {
                task.abort();
            }
            let lookup = match lookup {
                Ok(lookup) => lookup,
                Err(err) if err.is_canceled() => {
                    return ApiResult::Canceled(modelvault_ipc::result::Canceled::default());
                }
                Err(err) => return ApiResult::err(business_err(err.message)),
            };
            if let Some(error) = lookup.error {
                return ApiResult::err(net_lookup_error(Some(error)));
            }
            if !lookup.found {
                let state = ctx.app.state::<AppState>();
                let mut store = state.meta.lock().await;
                let mut latest =
                    meta_map(&store.get_model_meta(&id).unwrap_or_else(|| meta.clone()));
                latest.insert("civitaiMissAt".into(), json!(now_ms()));
                latest.insert("civitaiMissHash".into(), json!(hash));
                store.set_model_meta(&id, &Value::Object(latest));
                store.save_delta_now().await;
                return ApiResult::ok(json!({"found": false}));
            }
            let Some(info) = lookup.info else {
                return ApiResult::err(business_err("响应数据格式异常"));
            };
            let state = ctx.app.state::<AppState>();
            let mut store = state.meta.lock().await;
            let latest_value = store.get_model_meta(&id).unwrap_or_else(|| meta.clone());
            let latest = meta_map(&latest_value);
            let mut patch_map: Map<String, Value> = Map::new();
            let mut applied: Vec<String> = Vec::new();
            if fill_missing {
                let complete = civitai_complete_patch(&latest_value, &info);
                patch_map = complete.patch;
                applied = complete.applied;
            }
            let mut next = latest.clone();
            next.insert("civitaiUrl".into(), json!(info.url));
            let existing_base = latest
                .get("baseModel")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let base_model = if existing_base.is_empty() {
                info.base_model.clone()
            } else {
                existing_base.to_string()
            };
            next.insert("baseModel".into(), json!(base_model));
            next.insert("civitaiMissAt".into(), json!(0));
            next.insert("civitaiMissHash".into(), json!(""));
            for (key, value) in &patch_map {
                next.insert(key.clone(), value.clone());
            }
            let saved = store
                .set_model_meta(&id, &Value::Object(next))
                .unwrap_or_else(|| json!({}));
            store.save_delta_now().await;
            let mut out = json!({
                "found": true,
                "url": info.url,
                "info": info_value(&info),
                "meta": saved,
            });
            if !patch_map.is_empty() {
                out["applied"] = json!(applied);
            }
            println!("[ModelVault] Civitai 识别成功: {id} -> {}", info.url);
            ApiResult::ok(out)
        },
    )
    .await
}

/// `models:civitaiComplete`
#[tauri::command]
pub async fn models_civitai_complete(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:civitaiComplete",
        payload,
        |payload, ctx| async move {
            if let Err(err) = reject_if_disabled().await {
                return ApiResult::err(err);
            }
            let (id, _root) = match business::check_model_id_in_root(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let Some(mtime) = file_mtime_ms(&id).await else {
                return ApiResult::err(business_err("模型文件不存在"));
            };
            let (hash, meta) = match ensure_hash(&ctx.app, &id, mtime, "Civitai 补全失败").await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let (cancel_token, cancel_task) = business::cancel_bridge(ctx.cancel.as_ref());
            let runtime = ctx.app.state::<MediaRuntime>();
            let http = runtime.network.client();
            let lookup =
                fetch_civitai_version_by_hash(&http, &runtime.throttle, &hash, Some(&cancel_token))
                    .await;
            if let Some(task) = cancel_task {
                task.abort();
            }
            let lookup = match lookup {
                Ok(lookup) => lookup,
                Err(err) if err.is_canceled() => {
                    return ApiResult::Canceled(modelvault_ipc::result::Canceled::default());
                }
                Err(err) => return ApiResult::err(business_err(err.message)),
            };
            if let Some(error) = lookup.error {
                return ApiResult::err(net_lookup_error(Some(error)));
            }
            if !lookup.found {
                return ApiResult::ok(json!({"found": false}));
            }
            let Some(info) = lookup.info else {
                return ApiResult::err(business_err("响应数据格式异常"));
            };
            let state = ctx.app.state::<AppState>();
            let mut store = state.meta.lock().await;
            let latest_value = store.get_model_meta(&id).unwrap_or_else(|| meta.clone());
            let complete = civitai_complete_patch(&latest_value, &info);
            let mut next = meta_map(&latest_value);
            next.insert("civitaiUrl".into(), json!(info.url));
            let existing_base = next
                .get("baseModel")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let base_model = if existing_base.is_empty() {
                info.base_model.clone()
            } else {
                existing_base
            };
            next.insert("baseModel".into(), json!(base_model));
            for (key, value) in &complete.patch {
                next.insert(key.clone(), value.clone());
            }
            let saved = store
                .set_model_meta(&id, &Value::Object(next))
                .unwrap_or_else(|| json!({}));
            store.save_delta_now().await;
            println!("[ModelVault] Civitai 一键补全完成: {id}");
            ApiResult::ok(json!({
                "found": true,
                "applied": complete.applied,
                "meta": saved,
                "info": {
                    "modelName": info.model_name,
                    "versionName": info.version_name,
                },
            }))
        },
    )
    .await
}

/// `models:civitaiCategory`
#[tauri::command]
pub async fn models_civitai_category(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:civitaiCategory",
        payload,
        |payload, ctx| async move {
            if let Err(err) = reject_if_disabled().await {
                return ApiResult::err(err);
            }
            let (id, root) = match business::check_model_id_in_root(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let rel = to_rel_key(&root, &id).unwrap_or_default();
            let segments: Vec<String> = rel.split('/').map(|s| s.to_string()).collect();
            let segments = if segments.len() > 1 {
                segments[..segments.len() - 1].to_vec()
            } else {
                Vec::new()
            };
            let file_name = Path::new(&id)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if classify_model(&segments, &file_name) != "lora" {
                return ApiResult::ok(json!({"skipped": true, "reason": "not-lora"}));
            }
            let meta = meta_snapshot(&ctx.app, &id).await;
            let Some(civitai_url) = meta
                .get("civitaiUrl")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            else {
                return ApiResult::ok(json!({"skipped": true}));
            };
            let Some(model_id) = parse_civitai_model_id(civitai_url) else {
                return ApiResult::ok(json!({"skipped": true, "reason": "invalid-url"}));
            };
            let (cancel_token, cancel_task) = business::cancel_bridge(ctx.cancel.as_ref());
            let runtime = ctx.app.state::<MediaRuntime>();
            let http = runtime.network.client();
            let lookup =
                fetch_civitai_model_type(&http, &runtime.throttle, &model_id, Some(&cancel_token))
                    .await;
            if let Some(task) = cancel_task {
                task.abort();
            }
            let lookup = match lookup {
                Ok(lookup) => lookup,
                Err(err) if err.is_canceled() => {
                    return ApiResult::Canceled(modelvault_ipc::result::Canceled::default());
                }
                Err(err) => return ApiResult::err(business_err(err.message)),
            };
            if let Some(error) = lookup.error {
                return ApiResult::err(business_err(error));
            }
            if !lookup.found {
                return ApiResult::ok(json!({"found": false}));
            }
            let model_type = lookup.model_type.unwrap_or_default();
            let tags = lookup.tags.unwrap_or_default();
            let tag_by_type = civitai_type_to_tag(&model_type);
            let tag = if !tag_by_type.is_empty() {
                tag_by_type
            } else {
                civitai_tags_to_tag(&tags)
            };
            if tag.is_empty() {
                return ApiResult::ok(json!({
                    "found": true,
                    "unmapped": true,
                    "type": model_type,
                }));
            }
            let state = ctx.app.state::<AppState>();
            let mut store = state.meta.lock().await;
            let mut latest = meta_map(&store.get_model_meta(&id).unwrap_or_else(|| meta.clone()));
            latest.insert("subCategory".into(), json!(tag));
            let saved = store
                .set_model_meta(&id, &Value::Object(latest))
                .unwrap_or_else(|| json!({}));
            store.save_delta_now().await;
            println!("[ModelVault] Civitai 分类标签分配: {id} -> {tag}（{model_type}）");
            ApiResult::ok(json!({
                "found": true,
                "subCategory": tag,
                "type": model_type,
                "meta": saved,
            }))
        },
    )
    .await
}

/// `models:civitaiImportImages`
#[tauri::command]
pub async fn models_civitai_import_images(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:civitaiImportImages",
        payload,
        |payload, ctx| async move {
            if let Err(err) = reject_if_disabled().await {
                return ApiResult::err(err);
            }
            let (id, root) = match business::check_model_id_in_root(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let Some(images) = payload.get("images").and_then(|v| v.as_array()) else {
                return ApiResult::err(business_err("未选择要导入的示例图"));
            };
            if images.is_empty() {
                return ApiResult::err(business_err("未选择要导入的示例图"));
            }
            if images.len() > MAX_IMPORT_IMAGES {
                return ApiResult::err(business_err(format!(
                    "单次最多导入 {MAX_IMPORT_IMAGES} 张示例图"
                )));
            }
            let (cancel_token, cancel_task) = business::cancel_bridge(ctx.cancel.as_ref());
            let runtime = ctx.app.state::<MediaRuntime>();
            let http = runtime.network.client();
            let mut failed: Vec<Value> = Vec::new();
            let mut added = 0usize;
            let mut last_meta: Option<Value> = None;
            for item in images {
                if cancel_token.is_cancelled() {
                    if let Some(task) = cancel_task {
                        task.abort();
                    }
                    return ApiResult::ok(json!({
                        "canceled": true,
                        "added": added,
                        "failed": failed,
                    }));
                }
                let url = item
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let downloaded =
                    match download_civitai_image(&http, &url, Some(&cancel_token)).await {
                        Ok(outcome) => outcome,
                        Err(err) if err.is_canceled() => {
                            if let Some(task) = cancel_task {
                                task.abort();
                            }
                            return ApiResult::ok(json!({
                                "canceled": true,
                                "added": added,
                                "failed": failed,
                            }));
                        }
                        Err(err) => {
                            failed.push(json!({"url": url, "error": err.message}));
                            continue;
                        }
                    };
                let image = match downloaded {
                    DownloadOutcome::Ok(image) => image,
                    DownloadOutcome::Failed { error } => {
                        failed.push(json!({"url": url, "error": error}));
                        continue;
                    }
                };
                let saved_cover =
                    match save_cover_buffer(Some(&root), &image.bytes, &image.ext).await {
                        modelvault_core::media::CoverOutcome::Ok { cover } => cover,
                        modelvault_core::media::CoverOutcome::Failed { error } => {
                            failed.push(json!({"url": url, "error": error}));
                            continue;
                        }
                    };
                let state = ctx.app.state::<AppState>();
                let mut store = state.meta.lock().await;
                match append_cover_meta(&mut store, &root, &id, &saved_cover) {
                    Ok((_, meta)) => {
                        store.save_delta_now().await;
                        added += 1;
                        last_meta = Some(meta);
                    }
                    Err(error) => {
                        failed.push(json!({"url": url, "error": error}));
                    }
                }
            }
            if let Some(task) = cancel_task {
                task.abort();
            }
            if added == 0 {
                let error = failed
                    .first()
                    .and_then(|item| item.get("error"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("示例图导入失败")
                    .to_string();
                return ApiResult::ok(json!({"error": error, "failed": failed}));
            }
            let final_meta = last_meta.unwrap_or_else(|| json!({}));
            let default_rel = final_meta
                .get("cover")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let default_abs = resolve_cover(&root, default_rel);
            business::refresh_cover_thumbnail(&ctx.app, &id, &default_abs).await;
            let response = build_cover_response(&root, &default_abs, &final_meta);
            let mut out = Map::new();
            out.insert("added".into(), json!(added));
            out.insert("failed".into(), json!(failed));
            if let Some(obj) = response.as_object() {
                for (key, value) in obj {
                    out.insert(key.clone(), value.clone());
                }
            }
            println!(
                "[ModelVault] Civitai 示例图导入完成: {id}（成功 {added} / 失败 {}）",
                out.get("failed")
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0)
            );
            ApiResult::ok(Value::Object(out))
        },
    )
    .await
}

/// `models:warmupHash`（按需哈希预热：立即入队后台计算并推送完成事件）
#[tauri::command]
pub async fn models_warmup_hash(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:warmupHash",
        payload,
        |payload, ctx| async move {
            let (id, _root) = match business::check_model_id_in_root(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let app_handle = ctx.app.clone();
            tauri::async_runtime::spawn(async move {
                let Some(mtime) = file_mtime_ms(&id).await else {
                    return;
                };
                let Ok(hash) = sha256_file_hex(Path::new(&id)).await else {
                    return;
                };
                let state = app_handle.state::<AppState>();
                let mut store = state.meta.lock().await;
                let mut latest = meta_map(&store.get_model_meta(&id).unwrap_or_else(|| json!({})));
                latest.insert("hash".into(), json!(hash));
                latest.insert("hashMtime".into(), json!(mtime));
                store.set_model_meta(&id, &Value::Object(latest));
                store.save_delta_now().await;
                drop(store);
                let _ = crate::events::emit_to_main(
                    &app_handle,
                    "models:warmupProgress",
                    json!({
                        "active": false,
                        "id": id,
                        "percent": 0,
                        "hashedBytes": 0,
                        "totalBytes": 0,
                        "done": 1,
                        "remaining": 0,
                        "hash": hash,
                        "completions": [{"id": id, "hash": hash}],
                    }),
                );
            });
            ApiResult::ok(json!({"ok": true}))
        },
    )
    .await
}
