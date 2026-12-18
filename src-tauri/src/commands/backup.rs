//! 备份与恢复旧通道：`models:exportBackup` / `models:importBackup`。

use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_core::backup::{
    build_backup_parts, check_backup_file_size, has_library_data, read_backup_entries_limited,
    read_manifest_from_zip, restore_library, restore_partial_library,
    write_backup_zip_with_progress,
};
use modelvault_core::settings::normalize::normalize_library_settings;
use modelvault_core::settings::store::SettingsService;
use modelvault_core::store::MetaStore;
use modelvault_ipc::result::{codes, ApiResult, IpcError};

use crate::business;
use crate::events;
use crate::ipc::wrapper;
use crate::media::MediaRuntime;
use crate::platform;
use crate::platform::dialog::MessageButtons;
use crate::state::AppState;

fn business_err(message: impl Into<String>) -> IpcError {
    IpcError::new(codes::BUSINESS, message)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn utc_date() -> String {
    let secs = now_ms() / 1000;
    let days = (secs / 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

fn emit_backup_progress(app: &AppHandle, payload: Value) {
    let _ = events::emit_to_main(app, "models:backupProgress", payload);
}

/// 恢复进度收尾守卫：开始帧由调用方发出，Drop 时统一广播结束帧
/// （对齐旧 backup-restore.js：成败/取消均收尾，渲染层浮条据此隐藏）。
struct RestoreProgressGuard {
    app: AppHandle,
}

impl RestoreProgressGuard {
    fn start(app: &AppHandle, total: usize) -> Self {
        emit_backup_progress(app, json!({"stage": "restore", "done": 0, "total": total}));
        Self { app: app.clone() }
    }
}

impl Drop for RestoreProgressGuard {
    fn drop(&mut self) {
        emit_backup_progress(
            &self.app,
            json!({"stage": "restore", "done": 0, "total": 0, "finished": true}),
        );
    }
}

/// `models:exportBackup`
#[tauri::command]
pub async fn models_export_backup(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:exportBackup",
        payload,
        |payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let root = state.current_root();
            let root_text = root.as_ref().map(|r| r.to_string_lossy().into_owned());
            let Some(_guard) = state
                .maintenance
                .try_acquire("backup", root_text.as_deref())
            else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let settings = match business::load_settings().await {
                Ok(settings) => settings,
                Err(err) => return ApiResult::err(err),
            };
            let mode = payload
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("full")
                .to_string();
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
            let app_version = crate::platform::app_version();
            let parts = {
                let mut meta = state.meta.lock().await;
                match build_backup_parts(
                    root.as_deref(),
                    &mut meta,
                    &settings,
                    &mode,
                    &ids,
                    app_version,
                )
                .await
                {
                    Ok(parts) => parts,
                    Err(message) => return ApiResult::err(business_err(message)),
                }
            };
            let parent = ctx.app.get_webview_window("main");
            let default_name = format!("modelvault-backup-{}.zip", utc_date());
            let picked = platform::dialog::save_file(
                &ctx.app,
                parent.as_ref(),
                "导出备份",
                &default_name,
                "备份文件",
                &["zip"],
            )
            .await;
            let Some(target) = picked else {
                return ApiResult::ok(json!({"canceled": true}));
            };
            let total = 2 + usize::from(!parts.store_text.is_empty()) + parts.covers.len();
            emit_backup_progress(
                &ctx.app,
                json!({"stage": "export", "done": 0, "total": total}),
            );
            let models = parts.models;
            let covers = parts.covers_count;
            let mode = parts.mode.clone();
            let partial = parts.partial;
            let library = !parts.store_text.is_empty();
            // 条目级进度：200ms 节流（首帧/结束帧必达），与旧实现同一口径
            let app_for_progress = ctx.app.clone();
            let mut last_emit = Instant::now() - Duration::from_millis(200);
            match write_backup_zip_with_progress(&target, &parts, |done, total| {
                if last_emit.elapsed() >= Duration::from_millis(200) || done >= total {
                    last_emit = Instant::now();
                    emit_backup_progress(
                        &app_for_progress,
                        json!({"stage": "export", "done": done, "total": total}),
                    );
                }
            })
            .await
            {
                Ok(size_bytes) => {
                    emit_backup_progress(
                        &ctx.app,
                        json!({"stage": "export", "done": 1, "total": 1, "finished": true}),
                    );
                    println!(
                        "[ModelVault] 备份已导出（{mode}）: {}（{models} 模型 / {covers} 封面）",
                        target.display()
                    );
                    ApiResult::ok(json!({
                        "path": target.to_string_lossy(),
                        "sizeBytes": size_bytes,
                        "library": library,
                        "models": models,
                        "covers": covers,
                        "mode": mode,
                        "partial": partial,
                    }))
                }
                Err(message) => {
                    emit_backup_progress(
                        &ctx.app,
                        json!({"stage": "export", "done": 0, "total": 0, "finished": true}),
                    );
                    ApiResult::err(business_err(message))
                }
            }
        },
    )
    .await
}

/// `models:importBackup`
#[tauri::command]
pub async fn models_import_backup(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:importBackup",
        payload,
        |_payload, ctx| async move {
            let parent = ctx.app.get_webview_window("main");
            let picked = platform::dialog::pick_files(
                &ctx.app,
                parent.as_ref(),
                "选择备份文件",
                &["zip"],
                false,
                None,
            )
            .await;
            let Some(file_path) = picked.first().cloned() else {
                return ApiResult::ok(json!({"canceled": true}));
            };
            if let Err(message) = check_backup_file_size(&file_path).await {
                return ApiResult::err(business_err(message));
            }
            let manifest = match read_manifest_from_zip(&file_path) {
                Ok(manifest) => manifest,
                Err(message) => {
                    // manifest 缺失/损坏/版本过新以统一错误结构返回
                    return ApiResult::err(business_err(message));
                }
            };
            let state = ctx.app.state::<AppState>();

            if manifest.get("partial").and_then(|v| v.as_bool()) == Some(true) {
                let Some(root) = state.current_root() else {
                    return ApiResult::ok(json!({
                        "error": "选择性备份只能合并到当前激活的模型库，请先打开目标模型库",
                        "settingsRestored": false,
                        "partial": true,
                    }));
                };
                let count = manifest
                    .get("library")
                    .and_then(|l| l.get("models"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let detail = format!(
                    "目标：{}\n同名模型的标注会被备份内容覆盖；现有封面与其他模型保持不变。恢复前会自动快照 store.json（.modelvault/backups/）。",
                    root.display()
                );
                let response = platform::dialog::show_message(
                    &ctx.app,
                    parent.as_ref(),
                    "合并恢复确认",
                    &format!("将把备份中的 {count} 个模型标注合并到当前模型库"),
                    Some(&detail),
                    tauri_plugin_dialog::MessageDialogKind::Warning,
                    MessageButtons::Confirm {
                        ok: "合并恢复".to_string(),
                        cancel: "取消".to_string(),
                    },
                )
                .await;
                if response != 0 {
                    return ApiResult::ok(json!({
                        "error": "已取消合并恢复",
                        "settingsRestored": false,
                        "partial": true,
                    }));
                }
                let Some(_guard) = state
                    .maintenance
                    .try_acquire("restore", Some(&root.to_string_lossy()))
                else {
                    return ApiResult::ok(json!({
                        "error": state.maintenance.busy_message(),
                        "settingsRestored": false,
                        "partial": true,
                    }));
                };
                let _restore_progress = RestoreProgressGuard::start(&ctx.app, 0);
                let mut meta = state.meta.lock().await;
                match restore_partial_library(&root, &file_path, &manifest, &mut meta).await {
                    Ok(library_restored) => {
                        let skipped = library_restored
                            .get("skipped")
                            .cloned()
                            .unwrap_or(json!(0));
                        ctx.app
                            .state::<MediaRuntime>()
                            .thumbs
                            .clear_deferred_jobs();
                        ApiResult::ok(json!({
                            "settingsRestored": false,
                            "libraryRestored": library_restored,
                            "skipped": skipped,
                        }))
                    }
                    Err(message) => {
                        println!("[ModelVault] 选择性备份合并失败: {message}");
                        ApiResult::ok(json!({
                            "error": format!("选择性备份合并失败: {message}"),
                            "settingsRestored": false,
                            "partial": true,
                        }))
                    }
                }
            } else if manifest.get("library").is_some() {
                let target_pick = platform::dialog::pick_folder(
                    &ctx.app,
                    parent.as_ref(),
                    "选择要恢复到的模型文件夹",
                    None,
                )
                .await;
                let Some(root) = target_pick else {
                    return ApiResult::ok(json!({
                        "error": "已取消选择目标文件夹（设置与库数据均未恢复）",
                        "settingsRestored": false,
                        "partial": true,
                    }));
                };
                if has_library_data(&root) {
                    let response = platform::dialog::show_message(
                        &ctx.app,
                        parent.as_ref(),
                        "覆盖确认",
                        "目标文件夹已存在关联数据（.modelvault）",
                        Some("恢复将覆盖其中的标注与封面。现有数据会先备份为 .modelvault.bak-<时间戳>（仅保留最新一份，更早的自动清理），确认无误后可手动删除。"),
                        tauri_plugin_dialog::MessageDialogKind::Warning,
                        MessageButtons::Confirm {
                            ok: "覆盖恢复".to_string(),
                            cancel: "取消".to_string(),
                        },
                    )
                    .await;
                    if response != 0 {
                        return ApiResult::ok(json!({
                            "error": "已取消覆盖恢复（设置与库数据均未恢复）",
                            "settingsRestored": false,
                            "partial": true,
                        }));
                    }
                }
                let Some(_guard) = state
                    .maintenance
                    .try_acquire("restore", Some(&root.to_string_lossy()))
                else {
                    return ApiResult::ok(json!({
                        "error": state.maintenance.busy_message(),
                        "settingsRestored": false,
                        "partial": true,
                    }));
                };
                let restore_settings = manifest.get("settings").and_then(|v| v.as_bool()) == Some(true);
                let active_root = state.current_root();
                let is_active = active_root
                    .as_deref()
                    .map(|cur| {
                        cur.to_string_lossy()
                            .eq_ignore_ascii_case(&root.to_string_lossy())
                    })
                    .unwrap_or(false);
                let restore_covers = manifest
                    .get("library")
                    .and_then(|library| library.get("covers"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                let _restore_progress = RestoreProgressGuard::start(&ctx.app, restore_covers);
                let result = if is_active {
                    let mut meta = state.meta.lock().await;
                    restore_library(&root, &file_path, restore_settings, &mut meta).await
                } else {
                    let mut temp = MetaStore::new();
                    restore_library(&root, &file_path, restore_settings, &mut temp).await
                };
                match result {
                    Ok(library_restored) => {
                        if is_active {
                            ctx.app
                                .state::<MediaRuntime>()
                                .thumbs
                                .clear_deferred_jobs();
                        }
                        let settings_restored = library_restored
                            .get("settingsRestored")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let skipped = library_restored
                            .get("skipped")
                            .cloned()
                            .unwrap_or(json!(0));
                        println!(
                            "[ModelVault] 备份已恢复: {} → {}",
                            file_path.display(),
                            root.display()
                        );
                        ApiResult::ok(json!({
                            "settingsRestored": settings_restored,
                            "libraryRestored": library_restored,
                            "skipped": skipped,
                        }))
                    }
                    Err(message) => {
                        println!("[ModelVault] 备份恢复失败: {message}");
                        ApiResult::ok(json!({
                            "error": format!("库数据恢复失败: {message}"),
                            "settingsRestored": false,
                            "partial": true,
                        }))
                    }
                }
            } else {
                // 仅设置备份（含旧格式 settings-only）：损坏设置必须显式报错而非静默未恢复
                let manifest_has_settings =
                    manifest.get("settings").and_then(|v| v.as_bool()) == Some(true);
                let settings_payload = if manifest_has_settings {
                    let entries = match read_backup_entries_limited(&file_path, true) {
                        Ok(entries) => entries,
                        Err(message) => {
                            return ApiResult::ok(json!({
                                "error": format!("备份文件解压失败: {message}"),
                                "settingsRestored": false,
                            }));
                        }
                    };
                    match entries.into_iter().find(|(name, _)| name == "settings.json") {
                        Some((_, bytes)) => match serde_json::from_slice::<Value>(&bytes) {
                            Ok(payload) => Some(payload),
                            Err(err) => {
                                return ApiResult::ok(json!({
                                    "error": format!("备份中的设置数据损坏: {err}"),
                                    "settingsRestored": false,
                                }));
                            }
                        },
                        None => None,
                    }
                } else {
                    None
                };
                if let Some(payload) = settings_payload {
                    let normalized = Value::Object(normalize_library_settings(&payload));
                    if let Some(root) = state.current_root() {
                        let Some(_guard) = state
                            .maintenance
                            .try_acquire("restore", Some(&root.to_string_lossy()))
                        else {
                            return ApiResult::ok(json!({
                                "error": state.maintenance.busy_message(),
                                "settingsRestored": false,
                            }));
                        };
                        if let Err(err) =
                            SettingsService::save_library_settings(&root, &normalized).await
                        {
                            return ApiResult::ok(json!({
                                "error": format!("库设置恢复失败: {}", err.message),
                                "settingsRestored": false,
                            }));
                        }
                        println!(
                            "[ModelVault] 备份中的库设置已写入当前模型库: {}",
                            root.display()
                        );
                        return ApiResult::ok(json!({"settingsRestored": true}));
                    }
                    println!("[ModelVault] 备份含库设置但当前无激活模型库，设置未恢复");
                }
                ApiResult::ok(json!({"settingsRestored": false}))
            }
        },
    )
    .await
}
