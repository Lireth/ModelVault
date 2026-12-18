//! 文件操作域旧通道实现：删除/禁用/库内移动/一键整理/发送到工具目录/导入。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_core::files::{
    existing_sidecar_files, import_one_source, lora_tag_folder_names, move_model_with_sidecars,
    normalize_import_sources, plan_organize_moves, send_models_to_tool_dir, toggle_disabled_path,
    LORA_DIR, MAX_TOOL_SEND_IDS,
};
use modelvault_core::paths::{
    io_path, is_path_real_within, relative_within, resolve_real_path_async,
};
use modelvault_core::scan::{update_library_index, IndexUpdate};
use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::business;
use crate::events;
use crate::ipc::wrapper;
use crate::platform;
use crate::platform::dialog::MessageButtons;
use crate::platform::shell::{free_space_bytes, trash_item};
use crate::state::AppState;

fn business_err(message: impl Into<String>) -> IpcError {
    IpcError::new(codes::BUSINESS, message)
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn volume_of(path: &Path) -> String {
    #[cfg(windows)]
    {
        if let Some(std::path::Component::Prefix(prefix)) = path.components().next() {
            return prefix.as_os_str().to_string_lossy().to_lowercase();
        }
        String::new()
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        "/".to_string()
    }
}

fn format_import_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// `models:deleteModel`
#[tauri::command]
pub async fn models_delete_model(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:deleteModel",
        payload,
        |payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let Some(_guard) = state.maintenance.try_acquire("file-op", None) else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let (id, root) = match business::check_model_id_in_root_real(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
                "模型不在当前根目录内，无法删除",
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let meta = match tokio::fs::metadata(io_path(Path::new(&id))).await {
                Ok(meta) if meta.is_file() => meta,
                Ok(_) => return ApiResult::err(business_err("无效的模型文件")),
                Err(_) => return ApiResult::err(business_err("模型文件不存在")),
            };
            let _ = meta;
            if let Err(err) = trash_item(Path::new(&id)) {
                eprintln!("[ModelVault] 模型删除失败: {err}");
                return ApiResult::err(business_err(format!("删除失败: {err}")));
            }
            // 同名 sidecar 清理（失败不阻塞）
            for sidecar in existing_sidecar_files(&id).await {
                if let Err(err) = trash_item(Path::new(&sidecar)) {
                    eprintln!("[ModelVault] sidecar 清理失败（不影响删除）: {sidecar} {err}");
                }
            }
            {
                let mut store = state.meta.lock().await;
                store.remove_model_meta(&id);
                store.save_delta_now().await;
            }
            let update = IndexUpdate {
                remove_ids: vec![id.clone()],
                ..Default::default()
            };
            let _ = update_library_index(&root, &update).await;
            println!("[ModelVault] 模型已移入回收站: {id}");
            ApiResult::ok(json!({"ok": true}))
        },
    )
    .await
}

/// `models:toggleDisabled`
#[tauri::command]
pub async fn models_toggle_disabled(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:toggleDisabled",
        payload,
        |payload, ctx| async move {
            let Some(disabled) = payload.get("disabled").and_then(|v| v.as_bool()) else {
                return ApiResult::err(business_err("无效的禁用状态"));
            };
            let (id, _root) = match business::check_model_id_in_root_real(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
                "模型不在当前根目录内",
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let new_path = toggle_disabled_path(&id, disabled);
            if new_path == id {
                return ApiResult::ok(json!({"path": id}));
            }
            let state = ctx.app.state::<AppState>();
            let Some(_guard) = state.maintenance.try_acquire("file-op", None) else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            if tokio::fs::try_exists(io_path(Path::new(&new_path)))
                .await
                .unwrap_or(false)
            {
                return ApiResult::err(business_err("目标文件名已存在"));
            }
            if let Err(err) =
                tokio::fs::rename(io_path(Path::new(&id)), io_path(Path::new(&new_path))).await
            {
                eprintln!("[ModelVault] 禁用/启用改名失败: {id} {err}");
                return ApiResult::err(business_err(format!("改名失败: {err}")));
            }
            {
                let mut store = state.meta.lock().await;
                store.rename_model_meta(&id, &new_path);
                store.save_delta_now().await;
            }
            println!(
                "[ModelVault] 模型已{}: {}",
                if disabled { "禁用" } else { "启用" },
                Path::new(&new_path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            );
            ApiResult::ok(json!({"path": new_path}))
        },
    )
    .await
}

/// `models:moveModelTo`
#[tauri::command]
pub async fn models_move_model_to(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:moveModelTo",
        payload,
        |payload, ctx| async move {
            let (id, root) = match business::check_model_id_in_root_real(
                &ctx.app,
                payload.get("id").and_then(|v| v.as_str()),
                "模型不在当前根目录内",
            )
            .await
            {
                Ok(value) => value,
                Err(err) => return ApiResult::err(err),
            };
            let parent = ctx.app.get_webview_window("main");
            let picked = platform::dialog::pick_folder(
                &ctx.app,
                parent.as_ref(),
                "选择目标文件夹（须在当前模型库内）",
                None,
            )
            .await;
            let Some(target_dir) = picked else {
                return ApiResult::ok(json!({"canceled": true}));
            };
            let file_name = Path::new(&id)
                .file_name()
                .map(|n| n.to_os_string())
                .unwrap_or_default();
            let new_path = target_dir.join(file_name);
            let new_path_text = new_path.to_string_lossy().into_owned();
            let Some(rel_key) = modelvault_core::store::to_rel_key(&root, &new_path_text) else {
                return ApiResult::err(business_err("目标文件夹不在当前模型库内"));
            };
            if rel_key.starts_with(".modelvault/") {
                return ApiResult::err(business_err("不能移动到关联存储目录"));
            }
            let Some(root_real) = resolve_real_path_async(&root).await else {
                return ApiResult::err(business_err("目标文件夹真实路径不在当前模型库内"));
            };
            if !is_path_real_within(&target_dir, &root_real).await {
                return ApiResult::err(business_err("目标文件夹真实路径不在当前模型库内"));
            }
            let target_rel_dir =
                modelvault_core::store::to_rel_key(&root, &target_dir.to_string_lossy())
                    .unwrap_or_default();
            if modelvault_core::paths::path_key(&new_path)
                == modelvault_core::paths::path_key(Path::new(&id))
            {
                return ApiResult::ok(json!({
                    "path": id,
                    "targetRelDir": target_rel_dir,
                    "sidecarWarnings": [],
                }));
            }
            let state = ctx.app.state::<AppState>();
            let Some(_guard) = state.maintenance.try_acquire("file-op", None) else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            if tokio::fs::try_exists(io_path(&new_path))
                .await
                .unwrap_or(false)
            {
                return ApiResult::err(business_err("目标位置已存在同名文件"));
            }
            let warnings = match move_model_with_sidecars(&id, &new_path_text).await {
                Ok(warnings) => warnings,
                Err((err, cross_device)) => {
                    if cross_device {
                        return ApiResult::err(business_err(
                            "不支持跨磁盘移动（目标文件夹须与模型库在同一磁盘）",
                        ));
                    }
                    eprintln!("[ModelVault] 模型移动失败: {id} {err}");
                    return ApiResult::err(business_err(format!("移动失败: {err}")));
                }
            };
            {
                let mut store = state.meta.lock().await;
                store.rename_model_meta(&id, &new_path_text);
                store.save_delta_now().await;
            }
            println!("[ModelVault] 模型已移动: {id} -> {new_path_text}");
            ApiResult::ok(json!({
                "path": new_path_text,
                "targetRelDir": target_rel_dir,
                "sidecarWarnings": warnings,
            }))
        },
    )
    .await
}

/// `models:organizeByTags`
#[tauri::command]
pub async fn models_organize_by_tags(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:organizeByTags",
        payload,
        |payload, ctx| async move {
            let Some(moves) = payload.get("moves").and_then(|v| v.as_array()) else {
                return ApiResult::err(business_err("没有需要移动的模型"));
            };
            if moves.is_empty() {
                return ApiResult::err(business_err("没有需要移动的模型"));
            }
            if moves.len() > 10000 {
                return ApiResult::err(business_err("单次最多移动 10000 个模型"));
            }
            let state = ctx.app.state::<AppState>();
            let Some(root) = state.current_root() else {
                return ApiResult::err(business_err("未选择模型库根目录"));
            };
            let Some(root_real) = resolve_real_path_async(&root).await else {
                return ApiResult::err(business_err("模型库根目录不可访问"));
            };
            let cancel = ctx.cancel.clone().unwrap_or_default();
            let Some(_guard) = state
                .maintenance
                .try_acquire("file-op", Some(&root.to_string_lossy()))
            else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let mut valid: Vec<Value> = Vec::new();
            let mut skipped: Vec<Value> = Vec::new();
            for item in moves {
                if cancel.is_cancelled() {
                    break;
                }
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let Some(id) = obj.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let in_root = relative_within(Path::new(id), &root).is_some()
                    && is_path_real_within(Path::new(id), &root_real).await;
                if !in_root {
                    skipped.push(json!({"id": id, "reason": "out-of-root"}));
                    continue;
                }
                valid.push(item.clone());
            }
            let (planned, plan_skipped) = plan_organize_moves(&valid, &root);
            for (id, reason) in plan_skipped {
                skipped.push(json!({"id": id, "reason": reason}));
            }
            if planned.is_empty() || cancel.is_cancelled() {
                let mut out = json!({
                    "moved": 0,
                    "failed": [],
                    "skipped": skipped,
                    "sidecarWarnings": [],
                });
                if cancel.is_cancelled() {
                    out["canceled"] = json!(true);
                }
                return ApiResult::ok(out);
            }
            let lora_dir = root.join(LORA_DIR);
            if tokio::fs::try_exists(io_path(&lora_dir))
                .await
                .unwrap_or(false)
                && !is_path_real_within(&lora_dir, &root_real).await
            {
                return ApiResult::err(business_err("LoRA 文件夹真实路径不在当前模型库内"));
            }
            if let Err(err) = tokio::fs::create_dir_all(io_path(&lora_dir)).await {
                return ApiResult::err(business_err(format!("创建分类文件夹失败: {err}")));
            }
            for folder in lora_tag_folder_names() {
                if let Err(err) = tokio::fs::create_dir_all(io_path(&lora_dir.join(folder))).await {
                    return ApiResult::err(business_err(format!("创建分类文件夹失败: {err}")));
                }
            }
            let mut moved = 0usize;
            let mut canceled = false;
            let mut failed: Vec<Value> = Vec::new();
            let mut sidecar_warnings: Vec<String> = Vec::new();
            let meta_store = state.meta.lock().await;
            let mut store = meta_store;
            for (id, new_path) in planned {
                if cancel.is_cancelled() {
                    canceled = true;
                    break;
                }
                let target_dir_key = Path::new(&new_path)
                    .parent()
                    .map(|p| p.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                let dir_ok = match Path::new(&new_path).parent() {
                    Some(dir) => is_path_real_within(dir, &root_real).await,
                    None => false,
                };
                let _ = target_dir_key;
                if !dir_ok {
                    failed.push(json!({"id": id, "error": "目标文件夹真实路径不在当前模型库内"}));
                    continue;
                }
                if tokio::fs::try_exists(io_path(Path::new(&new_path)))
                    .await
                    .unwrap_or(false)
                {
                    failed.push(json!({"id": id, "error": "目标位置已存在同名文件"}));
                    continue;
                }
                match move_model_with_sidecars(&id, &new_path).await {
                    Ok(warnings) => {
                        sidecar_warnings.extend(warnings);
                        store.rename_model_meta(&id, &new_path);
                        moved += 1;
                    }
                    Err((err, _)) => {
                        eprintln!("[ModelVault] 一键移动失败: {id} {err}");
                        failed.push(json!({"id": id, "error": err}));
                    }
                }
            }
            if moved > 0 {
                store.save_delta_now().await;
            }
            drop(store);
            println!(
                "[ModelVault] 一键移动文件{}: 移动 {}，失败 {}，跳过 {}",
                if canceled { "已取消" } else { "完成" },
                moved,
                failed.len(),
                skipped.len()
            );
            let mut out = json!({
                "moved": moved,
                "failed": failed,
                "skipped": skipped,
                "sidecarWarnings": sidecar_warnings,
            });
            if canceled {
                out["canceled"] = json!(true);
            }
            ApiResult::ok(out)
        },
    )
    .await
}

/// `models:sendToToolDir`
#[tauri::command]
pub async fn models_send_to_tool_dir(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:sendToToolDir",
        payload,
        |payload, ctx| async move {
            let Some(ids) = payload.get("ids").and_then(|v| v.as_array()) else {
                return ApiResult::err(business_err("没有可发送的模型"));
            };
            if ids.is_empty() {
                return ApiResult::err(business_err("没有可发送的模型"));
            }
            if ids.len() > MAX_TOOL_SEND_IDS {
                return ApiResult::err(business_err(format!(
                    "单次最多发送 {MAX_TOOL_SEND_IDS} 个模型"
                )));
            }
            let settings = match business::load_settings().await {
                Ok(settings) => settings,
                Err(err) => return ApiResult::err(err),
            };
            let tool_dir = settings
                .get("toolDir")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let Some(root) = ctx.app.state::<AppState>().current_root() else {
                return ApiResult::err(business_err("尚未设置模型文件夹"));
            };
            let id_list: Vec<String> = ids
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect();
            let value = send_models_to_tool_dir(&id_list, &root, &tool_dir).await;
            if value.get("error").is_some() {
                return ApiResult::err(business_err(
                    value
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("发送失败"),
                ));
            }
            ApiResult::ok(value)
        },
    )
    .await
}

/// `models:importModels`
#[tauri::command]
pub async fn models_import_models(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:importModels",
        payload,
        |payload, ctx| async move {
            let mode = payload
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if mode != "copy" && mode != "move" {
                return ApiResult::err(business_err("无效的导入方式"));
            }
            let state = ctx.app.state::<AppState>();
            let Some(root) = state.current_root() else {
                return ApiResult::err(business_err("尚未选择模型库"));
            };
            let parent = ctx.app.get_webview_window("main");
            let source_paths: Vec<String>;
            if let Some(paths) = payload.get("paths").and_then(|v| v.as_array()) {
                let list: Vec<String> = paths
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect();
                if list.is_empty() {
                    return ApiResult::err(business_err("未选择模型文件"));
                }
                if mode == "move" {
                    let mut listed: Vec<String> = list
                        .iter()
                        .take(8)
                        .map(|p| {
                            format!(
                                "· {}",
                                Path::new(p)
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| p.clone())
                            )
                        })
                        .collect();
                    if list.len() > 8 {
                        listed.push(format!("· …等共 {} 个文件", list.len()));
                    }
                    let response = platform::dialog::show_message(
                        &ctx.app,
                        parent.as_ref(),
                        "确认移动导入",
                        &format!("将把 {} 个文件移动入台，原位置文件将被删除：", list.len()),
                        Some(&listed.join("\n")),
                        tauri_plugin_dialog::MessageDialogKind::Warning,
                        MessageButtons::Confirm {
                            ok: "移动".to_string(),
                            cancel: "取消".to_string(),
                        },
                    )
                    .await;
                    if response != 0 {
                        return ApiResult::ok(json!({"canceled": true}));
                    }
                }
                source_paths = list;
            } else {
                let title = if mode == "move" {
                    "选择要移动入台的模型文件"
                } else {
                    "选择要复制入台的模型文件"
                };
                let picked = platform::dialog::pick_files(
                    &ctx.app,
                    parent.as_ref(),
                    title,
                    &[
                        "safetensors",
                        "ckpt",
                        "pt",
                        "pth",
                        "bin",
                        "disabled",
                    ],
                    true,
                    Some(&root),
                )
                .await;
                if picked.is_empty() {
                    return ApiResult::ok(json!({"canceled": true}));
                }
                source_paths = picked
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
            }
            let Some(unique_sources) = normalize_import_sources(&source_paths) else {
                return ApiResult::err(business_err("未选择有效的模型文件"));
            };
            let target_picked = platform::dialog::pick_folder(
                &ctx.app,
                parent.as_ref(),
                "选择导入目标文件夹（须在当前模型库内）",
                Some(&root),
            )
            .await;
            let Some(target_dir) = target_picked else {
                return ApiResult::ok(json!({"canceled": true}));
            };
            let Some(target_rel) = relative_within(&target_dir, &root) else {
                return ApiResult::err(business_err("目标文件夹不在当前模型库内"));
            };
            let target_rel_dir = if target_rel.as_os_str().is_empty() {
                String::new()
            } else {
                target_rel.to_string_lossy().replace('\\', "/")
            };
            if target_rel_dir == ".modelvault" || target_rel_dir.starts_with(".modelvault/") {
                return ApiResult::err(business_err("不能导入到关联存储目录"));
            }
            let (Some(real_root), Some(real_target)) = (
                resolve_real_path_async(&root).await,
                resolve_real_path_async(&target_dir).await,
            ) else {
                return ApiResult::err(business_err("目标文件夹不可访问"));
            };
            if relative_within(&real_target, &real_root).is_none() {
                return ApiResult::err(business_err("目标文件夹真实路径不在当前模型库内"));
            }
            let Some(_guard) = state
                .maintenance
                .try_acquire("import", Some(&root.to_string_lossy()))
            else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            if let Err(err) = tokio::fs::create_dir_all(io_path(&target_dir)).await {
                return ApiResult::err(business_err(format!("模型导入失败: {err}")));
            }

            // 磁盘预算预检
            let root_text = root.to_string_lossy().into_owned();
            let target_volume = volume_of(&target_dir);
            let mut total_bytes: u64 = 0;
            let mut copy_bytes: u64 = 0;
            for source in &unique_sources {
                let source_path = Path::new(source);
                let name = source_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if !modelvault_core::files::is_importable_model_file(&name) {
                    continue;
                }
                if relative_within(source_path, &root).is_some() {
                    continue;
                }
                let Ok(stat) = tokio::fs::symlink_metadata(io_path(source_path)).await else {
                    continue;
                };
                if !stat.is_file() || stat.file_type().is_symlink() {
                    continue;
                }
                total_bytes += stat.len();
                let same_volume = volume_of(source_path) == target_volume;
                if mode == "copy" || !same_volume {
                    copy_bytes += stat.len();
                }
                let base = modelvault_core::files::split_model_file_name(&name).0;
                if let Some(dir) = source_path.parent() {
                    for suffix in modelvault_core::files::IMPORT_SIDECAR_SUFFIXES {
                        if let Ok(sc) =
                            tokio::fs::symlink_metadata(io_path(&dir.join(format!("{base}{suffix}"))))
                                .await
                        {
                            if sc.is_file() {
                                total_bytes += sc.len();
                                if mode == "copy" || !same_volume {
                                    copy_bytes += sc.len();
                                }
                            }
                        }
                    }
                }
            }
            if copy_bytes > 0 {
                if let Some(free) = free_space_bytes(&target_dir) {
                    if copy_bytes > free {
                        return ApiResult::err(business_err(format!(
                            "目标磁盘空间不足：需要 {}，当前可用 {}；请清理空间或更换目标目录后重试",
                            format_import_bytes(copy_bytes),
                            format_import_bytes(free)
                        )));
                    }
                }
            }

            let cancel = ctx.cancel.clone().unwrap_or_default();
            let total = unique_sources.len();
            let mut processed = 0usize;
            let mut transferred_bytes: u64 = 0;
            let mut imported = 0usize;
            let mut renamed = 0usize;
            let mut failed: Vec<Value> = Vec::new();
            let mut warnings: Vec<String> = Vec::new();
            let mut canceled = false;
            let mut last_progress = Instant::now() - Duration::from_millis(300);
            let report = |app: &AppHandle,
                          processed: usize,
                          bytes: u64,
                          current_file: &str,
                          aborted: bool| {
                let _ = events::emit_to_main(
                    app,
                    "models:importProgress",
                    json!({
                        "done": processed,
                        "total": total,
                        "bytes": bytes,
                        "totalBytes": total_bytes,
                        "fileName": current_file,
                        "canceled": aborted,
                    }),
                );
            };
            report(&ctx.app, 0, 0, "", false);
            for source in &unique_sources {
                if cancel.is_cancelled() {
                    canceled = true;
                    break;
                }
                let current_file = Path::new(source)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let app_ref = &ctx.app;
                let last = &mut last_progress;
                let bytes_counter = &mut transferred_bytes;
                let result = import_one_source(
                    source,
                    &mode,
                    &root,
                    &target_dir,
                    &cancel,
                    |bytes| {
                        *bytes_counter += bytes;
                        if last.elapsed() >= Duration::from_millis(200) {
                            *last = Instant::now();
                            report(app_ref, processed, *bytes_counter, &current_file, false);
                        }
                    },
                )
                .await;
                warnings.extend(result.warnings);
                if result.imported {
                    imported += 1;
                    if result.renamed {
                        renamed += 1;
                    }
                }
                if let Some(error) = result.failed_error {
                    failed.push(json!({"source": source, "error": error}));
                }
                if result.canceled && !result.imported {
                    canceled = true;
                    break;
                }
                processed += 1;
                report(&ctx.app, processed, transferred_bytes, &current_file, cancel.is_cancelled());
                if result.canceled {
                    canceled = true;
                    break;
                }
            }
            let _ = root_text;
            report(&ctx.app, processed, transferred_bytes, "", canceled);
            println!(
                "[ModelVault] 模型导入{}（{}）：成功 {}，重命名 {}，失败 {} → {}",
                if canceled { "已取消" } else { "完成" },
                mode,
                imported,
                renamed,
                failed.len(),
                target_dir.display()
            );
            let mut out = json!({
                "root": root.to_string_lossy(),
                "targetDir": target_dir.to_string_lossy(),
                "targetRelDir": target_rel_dir,
                "imported": imported,
                "renamed": renamed,
                "failed": failed,
                "warnings": warnings,
            });
            if canceled {
                out["canceled"] = json!(true);
            }
            ApiResult::ok(out)
        },
    )
    .await
}

/// 用于测试的导入预算辅助（保留纯逻辑）。
pub fn import_copy_budget(sizes: &[u64], same_volume: bool, mode: &str) -> u64 {
    if mode == "copy" || !same_volume {
        sizes.iter().sum()
    } else {
        0
    }
}

#[allow(dead_code)]
fn _assert_send_sync() {
    let _ = Arc::new(AtomicBool::new(false));
    let _: fn() -> u64 = now_millis;
}
