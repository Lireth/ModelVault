//! 存储与设置域命令：`models:loadStore` / `models:openLibrary` /
//! `models:getDetail` / `settings:update`。

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_core::media::cover::prune_orphan_covers;
use modelvault_core::scan::{
    build_detail_model, overlay_current_meta, read_library_index, slim_models_for_list,
};
use modelvault_core::settings::store::{
    collect_root_statuses, is_registered_library, registered_folders, SettingsService,
};
use modelvault_ipc::result::{ApiResult, IpcError};

use crate::business;
use crate::ipc::wrapper;
use crate::state::AppState;

fn map_core_error(err: modelvault_core::fs::FsError) -> IpcError {
    IpcError::new(err.code, err.message)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 读取索引并组装秒开列表载荷（overlay → slim → 播种差量快照）。
async fn build_cached_index(app: &AppHandle, root: &Path, index: &Value) -> (Value, Vec<Value>) {
    let source_models: Vec<Value> = index
        .get("models")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let state = app.state::<AppState>();
    let (overlaid, slimmed) = {
        let meta = state.meta.lock().await;
        let overlaid = overlay_current_meta(&source_models, &meta);
        let slimmed = slim_models_for_list(&overlaid);
        (overlaid, slimmed)
    };
    let root_text = root.to_string_lossy().into_owned();
    let gen = {
        let mut snapshots = state
            .list_snapshots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshots.begin(&root_text, &overlaid)
    };
    let mut out = Map::new();
    out.insert("root".into(), json!(root_text));
    out.insert(
        "savedAt".into(),
        index.get("savedAt").cloned().unwrap_or(json!(0)),
    );
    out.insert(
        "durationMs".into(),
        index.get("durationMs").cloned().unwrap_or(json!(0)),
    );
    out.insert("models".into(), Value::Array(slimmed));
    out.insert("snap".into(), json!({"root": root_text, "gen": gen}));
    (Value::Object(out), overlaid)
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
            let state = ctx.app.state::<AppState>();
            let settings = match SettingsService::load_merged().await {
                Ok(settings) => settings,
                Err(err) => return ApiResult::err(map_core_error(err)),
            };
            let folders = registered_folders(&settings);
            let root_statuses = collect_root_statuses(&folders).await;
            let active = settings
                .get("modelsFolder")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            // 维护操作进行中：返回当前内存快照（不切换根）
            let Some(_guard) = state.maintenance.try_acquire("load", None) else {
                return ApiResult::ok(json!({
                    "settings": settings,
                    "cachedIndex": Value::Null,
                    "folderMissing": false,
                    "rootStatuses": root_statuses,
                }));
            };

            let mut folder_missing = false;
            let mut cached_index = Value::Null;
            if !active.is_empty() {
                let root_path = PathBuf::from(&active);
                if !business::is_existing_dir(&root_path).await {
                    folder_missing = true;
                    eprintln!("[ModelVault] 已设置的模型目录不存在，跳过关联存储加载: {active}");
                } else {
                    if let Err(err) = business::ensure_root_store(&ctx.app, &root_path).await {
                        return ApiResult::err(err);
                    }
                    // 孤儿封面清理（元数据损坏重置时跳过，避免误删）
                    {
                        let meta = state.meta.lock().await;
                        if !meta.was_data_reset() {
                            let referenced = meta.referenced_covers();
                            prune_orphan_covers(Some(&root_path), &referenced).await;
                        }
                    }
                    match read_library_index(&root_path).await {
                        Ok(Some(index)) => {
                            let source_models: Vec<Value> = index
                                .get("models")
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default();
                            let (built, _) = build_cached_index(&ctx.app, &root_path, &index).await;
                            cached_index = built;
                            // 后台哈希预热（candidates/full/off）
                            let mode = settings
                                .get("hashWarmup")
                                .and_then(|v| v.as_str())
                                .unwrap_or("candidates")
                                .to_string();
                            let concurrency = settings
                                .get("hashWarmupConcurrency")
                                .and_then(|v| v.as_i64())
                                .unwrap_or(0);
                            crate::tasks::spawn_hash_warmup(
                                ctx.app.clone(),
                                source_models,
                                &mode,
                                concurrency,
                            );
                            // 目录监控同步（autoRescan 开启时启动轮询基线）
                            let exclude_dirs: Vec<String> = settings
                                .get("excludeDirs")
                                .and_then(|v| v.as_array())
                                .map(|items| {
                                    items
                                        .iter()
                                        .filter_map(|item| item.as_str().map(|s| s.to_string()))
                                        .collect()
                                })
                                .unwrap_or_default();
                            state.watcher.sync(
                                &ctx.app,
                                &active,
                                settings.get("autoRescan").and_then(|v| v.as_bool()) == Some(true),
                                exclude_dirs,
                                None,
                            );
                        }
                        Ok(None) => {}
                        Err(err) => return ApiResult::err(map_core_error(err)),
                    }
                }
            }
            business::sync_media_runtime(&ctx.app, &settings);
            business::sync_fs_roots(&ctx.app, &settings);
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

/// `models:openLibrary`
#[tauri::command]
pub async fn models_open_library(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:openLibrary",
        payload,
        |payload, ctx| async move {
            let root = payload
                .get("folder")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if root.is_empty() {
                return ApiResult::err(business::business_error("缺少模型文件夹"));
            }
            let settings = match SettingsService::load_merged().await {
                Ok(settings) => settings,
                Err(err) => return ApiResult::err(map_core_error(err)),
            };
            if !is_registered_library(&settings, &root) {
                return ApiResult::err(business::business_error("该目录不在模型库列表中"));
            }
            let root_path = PathBuf::from(&root);
            if !business::is_existing_dir(&root_path).await {
                return ApiResult::ok(json!({
                    "error": "模型文件夹不存在或不是目录",
                    "folderMissing": true,
                }));
            }
            let index = match read_library_index(&root_path).await {
                Ok(Some(index)) => index,
                Ok(None) => {
                    return ApiResult::ok(json!({"root": root, "cached": false}));
                }
                Err(err) => return ApiResult::err(map_core_error(err)),
            };
            let state = ctx.app.state::<AppState>();
            let Some(_guard) = state.maintenance.try_acquire("switch", Some(&root)) else {
                return ApiResult::err(business::busy_error(state.maintenance.busy_message()));
            };
            let previous_root = state.current_root();
            let result = async {
                business::ensure_root_store(&ctx.app, &root_path).await?;
                business::commit_active_root(&root_path).await?;
                let merged = business::load_settings().await?;
                let (cached, _) = build_cached_index(&ctx.app, &root_path, &index).await;
                let models = cached.get("models").cloned().unwrap_or_else(|| json!([]));
                let snap = cached.get("snap").cloned().unwrap_or(Value::Null);
                let saved_at = cached.get("savedAt").cloned().unwrap_or(json!(0));
                let duration_ms = cached.get("durationMs").cloned().unwrap_or(json!(0));
                business::sync_media_runtime(&ctx.app, &merged);
                business::sync_fs_roots(&ctx.app, &merged);
                let source_models: Vec<Value> = index
                    .get("models")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mode = merged
                    .get("hashWarmup")
                    .and_then(|v| v.as_str())
                    .unwrap_or("candidates")
                    .to_string();
                let concurrency = merged
                    .get("hashWarmupConcurrency")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                crate::tasks::spawn_hash_warmup(ctx.app.clone(), source_models, &mode, concurrency);
                let exclude_dirs: Vec<String> = merged
                    .get("excludeDirs")
                    .and_then(|v| v.as_array())
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                state.watcher.sync(
                    &ctx.app,
                    &root,
                    merged.get("autoRescan").and_then(|v| v.as_bool()) == Some(true),
                    exclude_dirs,
                    None,
                );
                Ok::<Value, IpcError>(json!({
                    "root": root,
                    "settings": merged,
                    "cached": true,
                    "models": models,
                    "snap": snap,
                    "savedAt": saved_at,
                    "durationMs": duration_ms,
                }))
            }
            .await;
            match result {
                Ok(value) => ApiResult::ok(value),
                Err(err) => {
                    // 切根已提交但后续步骤失败：回滚到原根
                    if let Some(prev) = previous_root {
                        let now = state.current_root();
                        let switched = now
                            .as_deref()
                            .map(|cur| {
                                !cur.to_string_lossy()
                                    .eq_ignore_ascii_case(&prev.to_string_lossy())
                            })
                            .unwrap_or(false);
                        if switched {
                            let _ = business::ensure_root_store(&ctx.app, &prev).await;
                        }
                    }
                    ApiResult::err(err)
                }
            }
        },
    )
    .await
}

/// `models:getDetail`
#[tauri::command]
pub async fn models_get_detail(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:getDetail",
        payload,
        |payload, ctx| async move {
            let id = payload.get("id").and_then(|v| v.as_str());
            let (id, root) = match business::check_model_id_in_root(&ctx.app, id).await {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let index = match read_library_index(&root).await {
                Ok(Some(index)) => index,
                Ok(None) => {
                    return ApiResult::err(business::business_error(
                        "模型不在当前库索引中，请重新扫描后重试",
                    ))
                }
                Err(err) => return ApiResult::err(map_core_error(err)),
            };
            let base = index
                .get("models")
                .and_then(|v| v.as_array())
                .and_then(|models| {
                    models
                        .iter()
                        .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(id.as_str()))
                        .cloned()
                });
            let Some(base) = base else {
                return ApiResult::err(business::business_error(
                    "模型不在当前库索引中，请重新扫描后重试",
                ));
            };
            let state = ctx.app.state::<AppState>();
            let meta = state.meta.lock().await;
            let model = build_detail_model(&base, &meta, &root);
            ApiResult::ok(json!({"model": model}))
        },
    )
    .await
}

/// `settings:update`（库根白名单校验 + 规范化 + 分层落盘 + 运行时联动）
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
            let current = match SettingsService::load_merged().await {
                Ok(settings) => settings,
                Err(err) => return ApiResult::err(map_core_error(err)),
            };
            let mut current_keys = std::collections::HashSet::new();
            if let Some(active) = current
                .get("modelsFolder")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                current_keys.insert(active.to_lowercase());
            }
            if let Some(list) = current.get("modelsFolders").and_then(|v| v.as_array()) {
                for item in list {
                    if let Some(folder) = item.as_str().filter(|s| !s.is_empty()) {
                        current_keys.insert(folder.to_lowercase());
                    }
                }
            }
            let mut candidates: Vec<String> = Vec::new();
            if let Some(folder) = payload.get("modelsFolder").and_then(|v| v.as_str()) {
                let trimmed = folder.trim();
                if !trimmed.is_empty() {
                    candidates.push(trimmed.to_string());
                }
            }
            if let Some(list) = payload.get("modelsFolders").and_then(|v| v.as_array()) {
                for item in list {
                    if let Some(folder) = item.as_str() {
                        let trimmed = folder.trim();
                        if !trimmed.is_empty() {
                            candidates.push(trimmed.to_string());
                        }
                    }
                }
            }
            for folder in &candidates {
                if current_keys.contains(&folder.to_lowercase()) {
                    continue;
                }
                if !business::is_existing_dir(Path::new(folder)).await {
                    return ApiResult::err(business::business_error(format!(
                        "模型文件夹不存在或不是目录: {folder}"
                    )));
                }
                return ApiResult::err(business::business_error(
                    "该目录不在模型库列表中，新增模型库请通过「更改文件夹」选择",
                ));
            }
            let settings = match SettingsService::update(&payload).await {
                Ok(settings) => settings,
                Err(err) => return ApiResult::err(map_core_error(err)),
            };
            // 重新加载合并视图（库设置随激活库切换时同步）
            let merged = match SettingsService::load_merged().await {
                Ok(value) => value,
                Err(_) => settings,
            };
            business::sync_media_runtime(&ctx.app, &merged);
            business::sync_fs_roots(&ctx.app, &merged);
            let folder = merged
                .get("modelsFolder")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let exclude_dirs: Vec<String> = merged
                .get("excludeDirs")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            ctx.app.state::<AppState>().watcher.sync(
                &ctx.app,
                &folder,
                merged.get("autoRescan").and_then(|v| v.as_bool()) == Some(true),
                exclude_dirs,
                None,
            );
            let _ = now_ms;
            ApiResult::ok(json!({"settings": merged}))
        },
    )
    .await
}
