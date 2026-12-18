//! 扫描域旧通道实现：`models:scan` / `models:partialScan` / `models:cancelScan`。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};
use tauri::{AppHandle, Manager, WebviewWindow};

use modelvault_core::media::cover::prune_orphan_covers;
use modelvault_core::media::ThumbService;
use modelvault_core::scan::{
    decorate_models, read_library_index, scan_models, slim_models_for_list, update_library_index,
    write_library_index, IndexUpdate, ScanOptions, ScanProgress, ScanResult,
};
use modelvault_core::settings::store::is_registered_library;
use modelvault_ipc::result::{ApiResult, Canceled, IpcError};

use crate::business;
use crate::events;
use crate::ipc::wrapper;
use crate::media::MediaRuntime;
use crate::state::AppState;

const MAX_SCAN_ERROR_ENTRIES: usize = 20;
const MAX_PARTIAL_SCAN_DIRS: usize = 200;
const MAX_PARTIAL_SCAN_DIR_LEN: usize = 1000;

fn map_core_error(err: modelvault_core::fs::FsError) -> IpcError {
    IpcError::new(err.code, err.message)
}

fn business_err(message: impl Into<String>) -> IpcError {
    IpcError::new(modelvault_ipc::result::codes::BUSINESS, message)
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn resolve_scan_extensions(settings: &Value) -> Vec<String> {
    settings
        .get("scanExtensions")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(|s| s.to_string()))
                .collect::<Vec<String>>()
        })
        .unwrap_or_default()
}

/// 局部扫描子树清洗（对齐 `shared/scan-dirs.js`）。
pub struct NormalizedPartialDirs {
    pub sub_dirs: Option<Vec<String>>,
    pub collapsed: bool,
    pub full_scan_required: bool,
    pub error: Option<String>,
}

pub fn normalize_partial_scan_dirs(dirs: Option<&Value>) -> NormalizedPartialDirs {
    let Some(items) = dirs.and_then(|v| v.as_array()) else {
        return NormalizedPartialDirs {
            sub_dirs: None,
            collapsed: false,
            full_scan_required: false,
            error: Some("缺少变更子树".to_string()),
        };
    };
    let mut normalized: Vec<String> = Vec::new();
    for raw in items {
        let Some(text) = raw.as_str() else {
            return NormalizedPartialDirs {
                sub_dirs: None,
                collapsed: false,
                full_scan_required: false,
                error: Some("变更子树参数无效".to_string()),
            };
        };
        let item = text.trim();
        if item.is_empty() {
            normalized.push(String::new());
            continue;
        }
        let invalid = item.chars().count() > MAX_PARTIAL_SCAN_DIR_LEN
            || item.contains('\\')
            || item.starts_with('/')
            || (item.len() >= 2
                && item.as_bytes()[0].is_ascii_alphabetic()
                && item.as_bytes()[1] == b':')
            || item
                .split('/')
                .any(|seg| seg.is_empty() || seg == ".." || seg == ".");
        if invalid {
            return NormalizedPartialDirs {
                sub_dirs: None,
                collapsed: false,
                full_scan_required: false,
                error: Some("变更子树参数无效".to_string()),
            };
        }
        normalized.push(item.to_string());
    }
    if normalized.is_empty() {
        return NormalizedPartialDirs {
            sub_dirs: None,
            collapsed: false,
            full_scan_required: false,
            error: Some("缺少变更子树".to_string()),
        };
    }
    let sub_dirs = dedupe_and_prune_descendants(&normalized);
    if sub_dirs.len() <= MAX_PARTIAL_SCAN_DIRS {
        return NormalizedPartialDirs {
            sub_dirs: Some(sub_dirs),
            collapsed: false,
            full_scan_required: false,
            error: None,
        };
    }
    let collapsed = collapse_dirs_to_top_level(&sub_dirs);
    if collapsed.len() <= MAX_PARTIAL_SCAN_DIRS {
        return NormalizedPartialDirs {
            sub_dirs: Some(collapsed),
            collapsed: true,
            full_scan_required: false,
            error: None,
        };
    }
    NormalizedPartialDirs {
        sub_dirs: None,
        collapsed: false,
        full_scan_required: true,
        error: None,
    }
}

fn dedupe_and_prune_descendants(dirs: &[String]) -> Vec<String> {
    let mut unique: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for item in dirs {
        if seen.insert(item.clone()) {
            unique.push(item.clone());
        }
    }
    let mut sorted = unique.clone();
    sorted.sort();
    let mut kept: HashSet<String> = HashSet::new();
    let mut last_ancestor = String::new();
    for item in sorted {
        if !last_ancestor.is_empty()
            && item != last_ancestor
            && item.starts_with(&format!("{last_ancestor}/"))
        {
            continue;
        }
        kept.insert(item.clone());
        last_ancestor = if item.is_empty() { String::new() } else { item };
    }
    unique
        .into_iter()
        .filter(|item| kept.contains(item))
        .collect()
}

fn collapse_dirs_to_top_level(dirs: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in dirs {
        if item.is_empty() {
            if seen.insert(String::new()) {
                out.push(String::new());
            }
            continue;
        }
        let top = item.split('/').next().unwrap_or("").to_string();
        if seen.insert(top.clone()) {
            out.push(top);
        }
    }
    out
}

fn by_type_map(models: &[Value]) -> Value {
    let mut counts: Map<String, Value> = Map::new();
    for model in models {
        if let Some(model_type) = model.get("type").and_then(|v| v.as_str()) {
            let current = counts.get(model_type).and_then(|v| v.as_u64()).unwrap_or(0);
            counts.insert(model_type.to_string(), json!(current + 1));
        }
    }
    Value::Object(counts)
}

fn errors_json(scan: &ScanResult) -> (Value, usize) {
    let limited: Vec<Value> = scan
        .errors
        .iter()
        .take(MAX_SCAN_ERROR_ENTRIES)
        .map(|e| e.to_json())
        .collect();
    (Value::Array(limited), scan.errors.len())
}

/// 扫描取消令牌登记（返回与是否成功；已有扫描时覆盖）。
fn set_scan_cancel(app: &AppHandle, flag: Option<modelvault_core::fs::CancelFlag>) {
    let state = app.state::<AppState>();
    let mut guard = state
        .scan_cancel
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = flag;
}

/// `models:scan`
#[tauri::command]
pub async fn models_scan(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:scan",
        payload,
        |payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let settings = match business::load_settings().await {
                Ok(settings) => settings,
                Err(err) => return ApiResult::err(err),
            };
            let root = payload
                .get("folder")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .or_else(|| {
                    settings
                        .get("modelsFolder")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                })
                .unwrap_or_default();
            if root.is_empty() {
                return ApiResult::err(business_err("尚未设置模型文件夹"));
            }
            let Some(_guard) = state.maintenance.try_acquire("scan", Some(&root)) else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let cancel_flag = modelvault_core::fs::CancelFlag::new();
            set_scan_cancel(&ctx.app, Some(cancel_flag.clone()));
            let started_at = now_millis();
            let previous_root = state.current_root();
            let root_path = PathBuf::from(&root);
            let outcome = run_full_scan(
                &ctx.app,
                &payload,
                &root,
                &root_path,
                &settings,
                &cancel_flag,
                started_at,
            )
            .await;
            set_scan_cancel(&ctx.app, None);
            match outcome {
                Ok(response) => ApiResult::ok(response),
                Err(ScanFailure::Canceled) => {
                    // 扫描取消且已切根：回滚原根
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
                    ApiResult::Canceled(Canceled::default())
                }
                Err(ScanFailure::Failed(err)) => {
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

enum ScanFailure {
    Canceled,
    Failed(IpcError),
}

async fn run_full_scan(
    app: &AppHandle,
    payload: &Map<String, Value>,
    root: &str,
    root_path: &Path,
    settings: &Value,
    cancel_flag: &modelvault_core::fs::CancelFlag,
    started_at: u64,
) -> Result<Value, ScanFailure> {
    if !business::is_existing_dir(root_path).await {
        return Ok(json!({
            "error": "模型文件夹不存在或不是目录",
            "folderMissing": true,
        }));
    }
    if !is_registered_library(settings, root) {
        return Err(ScanFailure::Failed(business_err("该目录不在模型库列表中")));
    }
    if let Err(err) = business::ensure_root_store(app, root_path).await {
        return Err(ScanFailure::Failed(err));
    }
    let state = app.state::<AppState>();
    {
        let meta = state.meta.lock().await;
        if !meta.was_data_reset() {
            let referenced = meta.referenced_covers();
            prune_orphan_covers(Some(root_path), &referenced).await;
        }
    }
    let app_settings = business::load_settings()
        .await
        .map_err(ScanFailure::Failed)?;
    business::sync_media_runtime(app, &app_settings);
    business::sync_fs_roots(app, &app_settings);

    let app_for_progress = app.clone();
    let mut last_emit = Instant::now() - Duration::from_millis(200);
    let scan_options = ScanOptions {
        exclude_dirs: app_settings
            .get("excludeDirs")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default(),
        extensions: resolve_scan_extensions(&app_settings),
        cancel: Some(cancel_flag.clone()),
        sub_dirs: None,
    };
    let scan = match scan_models(root_path, &scan_options, |progress: ScanProgress| {
        if last_emit.elapsed() >= Duration::from_millis(120) {
            last_emit = Instant::now();
            let _ =
                events::emit_to_main(&app_for_progress, "models:scanProgress", progress.to_json());
        }
    })
    .await
    {
        Ok(result) => result,
        Err(err) if err.kind == modelvault_core::fs::FsErrorKind::Canceled => {
            return Err(ScanFailure::Canceled);
        }
        Err(err) => return Err(ScanFailure::Failed(map_core_error(err))),
    };

    let thumbs: ThumbService = app.state::<MediaRuntime>().thumbs.clone();
    let (decorated, relinked) = {
        let mut meta = state.meta.lock().await;
        let (relinked, _pruned, _retained) = meta.relink_scanned_meta(&scan.models, None, None);
        let decorated = match decorate_models(
            &scan.models,
            &mut meta,
            root_path,
            &thumbs,
            Some(cancel_flag),
        )
        .await
        {
            Ok(decorated) => decorated,
            Err(err) if err.kind == modelvault_core::fs::FsErrorKind::Canceled => {
                return Err(ScanFailure::Canceled);
            }
            Err(err) => return Err(ScanFailure::Failed(map_core_error(err))),
        };
        if relinked > 0 {
            meta.save_delta_now().await;
        }
        (decorated, relinked)
    };
    business::register_deferred_owners(app, &decorated);
    business::spawn_thumb_drain(app.clone());
    // 后台哈希预热（candidates/full/off）
    let warmup_mode = app_settings
        .get("hashWarmup")
        .and_then(|v| v.as_str())
        .unwrap_or("candidates")
        .to_string();
    let warmup_concurrency = app_settings
        .get("hashWarmupConcurrency")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    crate::tasks::spawn_hash_warmup(
        app.clone(),
        decorated.clone(),
        &warmup_mode,
        warmup_concurrency,
    );
    let duration_ms = now_millis().saturating_sub(started_at) as f64;
    // 本地索引只是展示缓存：写失败不影响扫描响应
    let _ = write_library_index(root_path, &decorated, duration_ms).await;

    // 扫描成功后提交激活根并刷新合并设置
    let merged = match business::commit_active_root(root_path).await {
        Ok(_) => business::load_settings()
            .await
            .map_err(ScanFailure::Failed)?,
        Err(err) => return Err(ScanFailure::Failed(err)),
    };
    business::sync_media_runtime(app, &merged);
    business::sync_fs_roots(app, &merged);
    // 目录监控同步（扫描目录快照直接作为基线，跳过重复全树遍历）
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
        app,
        root,
        merged.get("autoRescan").and_then(|v| v.as_bool()) == Some(true),
        exclude_dirs,
        Some(scan.dir_snapshot.clone()),
    );

    let by_type = by_type_map(&decorated);
    let (errors_value, error_count) = errors_json(&scan);
    let root_text = root_path.to_string_lossy().into_owned();
    let request_snapshot = payload.get("snapshot");
    let request_root = request_snapshot
        .and_then(|s| s.get("root"))
        .and_then(|v| v.as_str());
    let request_gen = request_snapshot
        .and_then(|s| s.get("gen"))
        .and_then(|v| v.as_u64());
    let delta = {
        let mut snapshots = state
            .list_snapshots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshots.compute_delta(&root_text, request_root, request_gen, &decorated)
    };
    if let Some(delta) = delta {
        let gen = delta.get("gen").cloned().unwrap_or(json!(0));
        return Ok(json!({
            "root": root_text,
            "delta": {
                "upsert": delta.get("upsert").cloned().unwrap_or_else(|| json!([])),
                "remove": delta.get("remove").cloned().unwrap_or_else(|| json!([])),
            },
            "total": delta.get("total").cloned().unwrap_or(json!(0)),
            "unchanged": delta.get("unchanged").cloned().unwrap_or(json!(0)),
            "snap": {"root": root_text, "gen": gen},
            "byType": by_type,
            "errors": errors_value,
            "errorCount": error_count,
            "durationMs": duration_ms,
            "relinked": relinked,
            "settings": merged,
        }));
    }
    let slimmed = slim_models_for_list(&decorated);
    let gen = {
        let mut snapshots = state
            .list_snapshots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshots.begin(&root_text, &decorated)
    };
    Ok(json!({
        "root": root_text,
        "models": slimmed,
        "snap": {"root": root_text, "gen": gen},
        "byType": by_type,
        "errors": errors_value,
        "errorCount": error_count,
        "durationMs": duration_ms,
        "relinked": relinked,
        "settings": merged,
    }))
}

/// `models:partialScan`
#[tauri::command]
pub async fn models_partial_scan(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:partialScan",
        payload,
        |payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let settings = match business::load_settings().await {
                Ok(settings) => settings,
                Err(err) => return ApiResult::err(err),
            };
            let root = payload
                .get("folder")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .or_else(|| {
                    settings
                        .get("modelsFolder")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                })
                .unwrap_or_default();
            if root.is_empty() {
                return ApiResult::err(business_err("尚未设置模型文件夹"));
            }
            let Some(_guard) = state.maintenance.try_acquire("partial-scan", Some(&root)) else {
                return ApiResult::err(business_err(state.maintenance.busy_message()));
            };
            let cancel_flag = modelvault_core::fs::CancelFlag::new();
            set_scan_cancel(&ctx.app, Some(cancel_flag.clone()));
            let started_at = now_millis();
            let result = run_partial_scan(
                &ctx.app,
                &payload,
                &root,
                &settings,
                &cancel_flag,
                started_at,
            )
            .await;
            set_scan_cancel(&ctx.app, None);
            match result {
                Ok(value) => ApiResult::ok(value),
                Err(ScanFailure::Canceled) => ApiResult::Canceled(Canceled::default()),
                Err(ScanFailure::Failed(err)) => ApiResult::err(err),
            }
        },
    )
    .await
}

async fn run_partial_scan(
    app: &AppHandle,
    payload: &Map<String, Value>,
    root: &str,
    settings: &Value,
    cancel_flag: &modelvault_core::fs::CancelFlag,
    started_at: u64,
) -> Result<Value, ScanFailure> {
    let normalized = normalize_partial_scan_dirs(payload.get("dirs"));
    if let Some(error) = normalized.error {
        return Ok(json!({"error": error}));
    }
    if normalized.full_scan_required {
        return Ok(json!({"fullScanRequired": true}));
    }
    let sub_dirs = normalized.sub_dirs.unwrap_or_default();
    if !is_registered_library(settings, root) {
        return Err(ScanFailure::Failed(business_err("该目录不在模型库列表中")));
    }
    let root_path = PathBuf::from(root);
    if !business::is_existing_dir(&root_path).await {
        return Ok(json!({
            "error": "模型文件夹不存在或不是目录",
            "folderMissing": true,
        }));
    }
    let state = app.state::<AppState>();
    if let Some(current) = state.current_root() {
        if !current
            .to_string_lossy()
            .eq_ignore_ascii_case(&root_path.to_string_lossy())
        {
            return Err(ScanFailure::Failed(business_err(
                "模型库已切换，请稍后重试",
            )));
        }
    }
    if let Err(err) = business::ensure_root_store(app, &root_path).await {
        return Err(ScanFailure::Failed(err));
    }
    let app_settings = business::load_settings()
        .await
        .map_err(ScanFailure::Failed)?;
    let scan_options = ScanOptions {
        exclude_dirs: app_settings
            .get("excludeDirs")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default(),
        extensions: resolve_scan_extensions(&app_settings),
        cancel: Some(cancel_flag.clone()),
        sub_dirs: Some(sub_dirs.clone()),
    };
    let scan = match scan_models(&root_path, &scan_options, |_| {}).await {
        Ok(result) => result,
        Err(err) if err.kind == modelvault_core::fs::FsErrorKind::Canceled => {
            return Err(ScanFailure::Canceled);
        }
        Err(err) => return Err(ScanFailure::Failed(map_core_error(err))),
    };
    let failed_dirs = scan.failed_dirs.clone();
    let thumbs: ThumbService = app.state::<MediaRuntime>().thumbs.clone();
    let (decorated, relinked) = {
        let mut meta = state.meta.lock().await;
        let (relinked, _pruned, _retained) = meta.relink_scanned_meta(
            &scan.models,
            Some(&sub_dirs),
            if failed_dirs.is_empty() {
                None
            } else {
                Some(&failed_dirs)
            },
        );
        let decorated = match decorate_models(
            &scan.models,
            &mut meta,
            &root_path,
            &thumbs,
            Some(cancel_flag),
        )
        .await
        {
            Ok(decorated) => decorated,
            Err(err) if err.kind == modelvault_core::fs::FsErrorKind::Canceled => {
                return Err(ScanFailure::Canceled);
            }
            Err(err) => return Err(ScanFailure::Failed(map_core_error(err))),
        };
        if relinked > 0 {
            meta.save_delta_now().await;
        }
        (decorated, relinked)
    };
    business::register_deferred_owners(app, &decorated);
    business::spawn_thumb_drain(app.clone());
    // 受影响子树哈希预热（局部非完整快照）
    let warmup_mode = app_settings
        .get("hashWarmup")
        .and_then(|v| v.as_str())
        .unwrap_or("candidates")
        .to_string();
    let warmup_concurrency = app_settings
        .get("hashWarmupConcurrency")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    crate::tasks::spawn_hash_warmup(
        app.clone(),
        decorated.clone(),
        &warmup_mode,
        warmup_concurrency,
    );
    // 局部扫描回填监控基线
    state
        .watcher
        .update_baseline_partial(root, &sub_dirs, &scan.dir_snapshot, &failed_dirs);
    // 局部索引增量更新 + 差量快照同步
    let update = IndexUpdate {
        upsert_models: decorated.clone(),
        remove_ids: Vec::new(),
        affected_dirs: Some(sub_dirs.clone()),
        exclude_dirs: if failed_dirs.is_empty() {
            None
        } else {
            Some(failed_dirs.clone())
        },
    };
    let _ = update_library_index(&root_path, &update).await;
    {
        let mut snapshots = state
            .list_snapshots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshots.update_partial(root, &decorated);
    }
    let slimmed = slim_models_for_list(&decorated);
    let duration_ms = now_millis().saturating_sub(started_at) as f64;
    Ok(json!({
        "models": slimmed,
        "dirs": sub_dirs,
        "failedDirs": failed_dirs,
        "relinked": relinked,
        "durationMs": duration_ms,
    }))
}

/// `models:cancelScan`
#[tauri::command]
pub async fn models_cancel_scan(
    app: AppHandle,
    window: WebviewWindow,
    payload: Option<Value>,
) -> ApiResult<Value> {
    wrapper::execute(
        app,
        window,
        "models:cancelScan",
        payload,
        |_payload, ctx| async move {
            let state = ctx.app.state::<AppState>();
            let kind = state.maintenance.current_kind();
            let cancelable = matches!(kind, Some("scan") | Some("partial-scan"));
            if cancelable {
                let guard = state
                    .scan_cancel
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(flag) = guard.as_ref() {
                    flag.cancel();
                    return ApiResult::ok(json!({"ok": true}));
                }
            }
            ApiResult::ok(json!({"ok": false}))
        },
    )
    .await
}

/// 读库内相对目录（辅助测试/未来 watcher 使用）。
pub fn rel_dir(root: &Path, rel_key: &str) -> String {
    let _ = root;
    rel_key
        .rsplit_once('/')
        .map(|(d, _)| d.to_string())
        .unwrap_or_default()
}

/// 构造 byType 映射（辅助测试/导出使用）。
pub fn type_counts(models: &[Value]) -> HashMap<String, u64> {
    let mut counts = HashMap::new();
    for model in models {
        if let Some(model_type) = model.get("type").and_then(|v| v.as_str()) {
            *counts.entry(model_type.to_string()).or_insert(0) += 1;
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_scan_dirs_validation_dedupe_and_collapse() {
        let out =
            normalize_partial_scan_dirs(Some(&json!(["LoRA/a", "LoRA", "LoRA/a", "", "Other/x"])));
        assert!(out.error.is_none());
        assert_eq!(
            out.sub_dirs.unwrap(),
            vec!["LoRA".to_string(), String::new(), "Other/x".to_string()]
        );

        let out = normalize_partial_scan_dirs(Some(&json!(["a\\b"])));
        assert_eq!(out.error.as_deref(), Some("变更子树参数无效"));
        let out = normalize_partial_scan_dirs(None);
        assert_eq!(out.error.as_deref(), Some("缺少变更子树"));

        // 超过上限收敛到一级目录
        let many: Vec<String> = (0..205)
            .map(|i| format!("dir{}/sub{}", i % 150, i))
            .collect();
        let out = normalize_partial_scan_dirs(Some(&json!(many)));
        assert!(out.collapsed);
        assert!(out.sub_dirs.unwrap().len() <= MAX_PARTIAL_SCAN_DIRS);
    }

    #[test]
    fn scan_extensions_fall_back_when_missing() {
        assert!(resolve_scan_extensions(&json!({})).is_empty());
        assert_eq!(
            resolve_scan_extensions(&json!({"scanExtensions": [".safetensors"]})),
            vec![".safetensors".to_string()]
        );
    }
}
