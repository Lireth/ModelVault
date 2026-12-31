//! 跨库移动/复制（对齐旧 `services/library-transfer.js`）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::fs::{atomic_write_file_async, CancelFlag};
use crate::paths::{
    io_path, is_path_real_within, path_key, relative_within, resolve_real_path_async,
};
use crate::scan::sidecar::stat_sidecar_set;
use crate::store::meta::{normalize_store_data, MetaStore};
use crate::store::{DATA_DIR, DATA_FILE, JOURNAL_DIR};

pub const PRECHECK_SPACE_RESERVE_BYTES: u64 = 64 * 1024 * 1024;

/// copy 模式文件级并发（对齐旧 `TRANSFER_COPY_CONCURRENCY`）；move 保持串行语义。
const TRANSFER_COPY_CONCURRENCY: usize = 3;

/// 单模型跨库文件传输（模型本体 + sidecar）。
async fn transfer_one_model_file(
    id: String,
    target_path: String,
    current_root: PathBuf,
    target_root: String,
    mode: String,
) -> Result<(), String> {
    let source_path = Path::new(&id);
    let target_file = Path::new(&target_path);
    if let Some(parent) = target_file.parent() {
        tokio::fs::create_dir_all(io_path(parent))
            .await
            .map_err(|err| err.to_string())?;
    }
    if mode == "move" {
        move_file_transfer(source_path, target_file).await?;
    } else {
        tokio::fs::copy(io_path(source_path), io_path(target_file))
            .await
            .map_err(|err| err.to_string())?;
    }
    // sidecar 搬运（存在才传；失败不影响模型本体）
    let snapshot = stat_sidecar_set(&id, None).await;
    let target_root_path = Path::new(&target_root);
    let current_root_path = Path::new(&current_root);
    for (sidecar, stat) in snapshot.files.iter().zip(snapshot.stats.iter()) {
        if stat.is_none() {
            continue;
        }
        let sidecar_text = sidecar.to_string_lossy().into_owned();
        let Some(rel) = crate::store::to_rel_key(current_root_path, &sidecar_text) else {
            continue;
        };
        let dest = join_rel(target_root_path, &rel);
        if let Some(parent) = dest.parent() {
            let _ = tokio::fs::create_dir_all(io_path(parent)).await;
        }
        let sidecar_result = if mode == "move" {
            move_file_transfer(sidecar, &dest).await
        } else {
            copy_if_missing(sidecar, &dest).await.map(|_| ())
        };
        if let Err(err) = sidecar_result {
            eprintln!(
                "[ModelVault] sidecar 跨库传输失败（不影响模型）: {} {err}",
                sidecar.display()
            );
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub done: usize,
    pub total: usize,
    pub bytes: u64,
    pub total_bytes: u64,
    pub canceled: bool,
}

impl TransferProgress {
    pub fn to_json(&self) -> Value {
        json!({
            "done": self.done,
            "total": self.total,
            "bytes": self.bytes,
            "totalBytes": self.total_bytes,
            "canceled": self.canceled,
        })
    }
}

fn same_resolved_path_ignore_case(a: &Path, b: &Path) -> bool {
    let real_a =
        std::fs::canonicalize(io_path(a)).unwrap_or_else(|_| crate::paths::normalize_path(a));
    let real_b =
        std::fs::canonicalize(io_path(b)).unwrap_or_else(|_| crate::paths::normalize_path(b));
    path_key(&real_a) == path_key(&real_b)
}

fn same_path_ignore_case(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

fn is_delta_batch_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("delta-") else {
        return false;
    };
    let Some(seq) = rest.strip_suffix(".json") else {
        return false;
    };
    !seq.is_empty() && seq.bytes().all(|b| b.is_ascii_digit())
}

async fn has_pending_journal(target_root: &Path) -> bool {
    let journal_dir = target_root.join(DATA_DIR).join(JOURNAL_DIR);
    let mut reader = match tokio::fs::read_dir(io_path(&journal_dir)).await {
        Ok(reader) => reader,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return false,
        Err(err) => {
            eprintln!(
                "[ModelVault] 目标库增量日志目录不可读，按存在未合并日志处理: {} {err}",
                journal_dir.display()
            );
            return true;
        }
    };
    while let Ok(Some(entry)) = reader.next_entry().await {
        if is_delta_batch_name(&entry.file_name().to_string_lossy()) {
            return true;
        }
    }
    false
}

struct TransferGuard {
    current_root: PathBuf,
    source_real: PathBuf,
    transfer_mode: String,
}

async fn validate_transfer_request(
    settings: &Value,
    current_root: Option<&Path>,
    ids: &[String],
    target_root: &str,
    mode: &str,
) -> Result<TransferGuard, String> {
    let Some(current_root) = current_root else {
        return Err("尚未设置模型文件夹".to_string());
    };
    if ids.is_empty() {
        return Err("没有可传输的模型".to_string());
    }
    if target_root.is_empty() {
        return Err("无效的目标库".to_string());
    }
    let target_path = Path::new(target_root);
    if same_resolved_path_ignore_case(target_path, current_root) {
        return Err("目标库不能是当前模型库".to_string());
    }
    let saved = settings
        .get("modelsFolders")
        .and_then(|v| v.as_array())
        .map(|items| {
            items.iter().any(|item| {
                item.as_str()
                    .map(|f| same_resolved_path_ignore_case(Path::new(f), target_path))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    if !saved {
        return Err("目标文件夹不是已保存的模型库，请先在侧栏添加该库".to_string());
    }
    let transfer_mode = if mode == "move" { "move" } else { "copy" }.to_string();
    let Some(source_real) = resolve_real_path_async(current_root).await else {
        return Err("当前模型库目录不可访问".to_string());
    };
    if tokio::fs::metadata(io_path(target_path)).await.is_err() {
        return Err("目标库文件夹不存在或不可访问".to_string());
    }
    if has_pending_journal(target_path).await {
        return Err(
            "目标库有未完成的同步（上次会话异常退出），请先打开一次该模型库再试".to_string(),
        );
    }
    let _ = &source_real;
    Ok(TransferGuard {
        current_root: current_root.to_path_buf(),
        source_real,
        transfer_mode,
    })
}

enum InspectOutcome {
    Outside,
    Missing,
    Conflict { rel_key: String, size: u64 },
    Ok { rel_key: String, size: u64 },
}

async fn inspect_transfer_item(
    id: &str,
    guard: &TransferGuard,
    target_root: &Path,
) -> InspectOutcome {
    let Some(rel_key) = crate::store::to_rel_key(&guard.current_root, id) else {
        return InspectOutcome::Outside;
    };
    if !is_path_real_within(Path::new(id), &guard.source_real).await {
        return InspectOutcome::Outside;
    }
    let size = match tokio::fs::metadata(io_path(Path::new(id))).await {
        Ok(meta) if meta.is_file() => meta.len(),
        Ok(_) => return InspectOutcome::Missing,
        Err(_) => return InspectOutcome::Missing,
    };
    let target_path = join_rel(target_root, &rel_key);
    if tokio::fs::try_exists(io_path(&target_path))
        .await
        .unwrap_or(false)
    {
        InspectOutcome::Conflict { rel_key, size }
    } else {
        InspectOutcome::Ok { rel_key, size }
    }
}

fn join_rel(root: &Path, rel: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for seg in rel.split(['/', '\\']).filter(|s| !s.is_empty()) {
        path.push(seg);
    }
    path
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

/// 跨库传输预检（只读）。
pub async fn precheck_transfer(
    settings: &Value,
    current_root: Option<&Path>,
    ids: &[String],
    target_root: &str,
    mode: &str,
    free_bytes: Option<u64>,
) -> Value {
    let guard =
        match validate_transfer_request(settings, current_root, ids, target_root, mode).await {
            Ok(guard) => guard,
            Err(error) => return json!({"error": error}),
        };
    let target_path = Path::new(target_root);
    let mut conflicts: Vec<Value> = Vec::new();
    let mut missing: Vec<Value> = Vec::new();
    let mut outside: Vec<Value> = Vec::new();
    let mut total_bytes = 0u64;
    for id in ids {
        match inspect_transfer_item(id, &guard, target_path).await {
            InspectOutcome::Outside => outside.push(json!({"id": id})),
            InspectOutcome::Missing => missing.push(json!({"id": id})),
            InspectOutcome::Conflict { rel_key, size } => {
                total_bytes += size;
                conflicts.push(json!({"id": id, "relKey": rel_key}));
            }
            InspectOutcome::Ok { size, .. } => {
                total_bytes += size;
            }
        }
    }
    let same_volume =
        guard.transfer_mode == "move" && volume_of(target_path) == volume_of(&guard.current_root);
    let free_value = if same_volume { None } else { free_bytes };
    let space_ok = same_volume
        || match free_value {
            None => true,
            Some(free) => free >= total_bytes + PRECHECK_SPACE_RESERVE_BYTES,
        };
    json!({
        "targetRoot": target_root,
        "mode": guard.transfer_mode,
        "total": ids.len(),
        "transferable": ids.len() - conflicts.len() - missing.len() - outside.len(),
        "totalBytes": total_bytes,
        "conflicts": conflicts,
        "missing": missing,
        "outside": outside,
        "freeBytes": free_value,
        "spaceOk": space_ok,
    })
}

async fn read_target_store(target_root: &Path) -> Result<Value, String> {
    let file = target_root.join(DATA_DIR).join(DATA_FILE);
    let bytes = match tokio::fs::read(io_path(&file)).await {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({"version": 1, "models": {}}));
        }
        Err(err) => return Err(err.to_string()),
    };
    let parsed: Value = serde_json::from_slice(&bytes)
        .map_err(|err| format!("目标库元数据文件损坏，无法解析: {} {err}", file.display()))?;
    Ok(normalize_store_data(&parsed, Some(target_root)))
}

async fn write_target_store(target_root: &Path, store: &Value) -> Result<(), String> {
    let data_dir = target_root.join(DATA_DIR);
    tokio::fs::create_dir_all(io_path(&data_dir))
        .await
        .map_err(|err| err.to_string())?;
    let text = serde_json::to_vec(store).map_err(|err| err.to_string())?;
    atomic_write_file_async(&data_dir.join(DATA_FILE), &text, false)
        .await
        .map(|_| ())
        .map_err(|err| err.message)
}

async fn copy_if_missing(src: &Path, dest: &Path) -> Result<bool, String> {
    if tokio::fs::try_exists(io_path(dest)).await.unwrap_or(false) {
        return Ok(false);
    }
    tokio::fs::copy(io_path(src), io_path(dest))
        .await
        .map_err(|err| err.to_string())?;
    Ok(true)
}

async fn move_file_transfer(src: &Path, dest: &Path) -> Result<(), String> {
    match tokio::fs::rename(io_path(src), io_path(dest)).await {
        Ok(()) => Ok(()),
        Err(err) => {
            let cross =
                crate::fs::error::classify_io_error(&err) == crate::fs::FsErrorKind::CrossDevice;
            if !cross {
                return Err(err.to_string());
            }
            tokio::fs::copy(io_path(src), io_path(dest))
                .await
                .map_err(|err| err.to_string())?;
            let _ = tokio::fs::remove_file(io_path(src)).await;
            Ok(())
        }
    }
}

/// 跨库移动/复制模型（文件 + sidecar + 封面 + 元数据）。
// 参数为一次传输的全部独立输入（配置/源根/元数据/选择/目标/模式/取消/进度），
// 聚合成结构体只会把样板与生命周期噪音转嫁给调用方，保留显式签名。
#[allow(clippy::too_many_arguments)]
pub async fn transfer_models_to_library<F>(
    settings: &Value,
    current_root: Option<&Path>,
    meta_store: &mut MetaStore,
    ids: &[String],
    target_root: &str,
    mode: &str,
    cancel: Option<&CancelFlag>,
    mut on_progress: F,
) -> Value
where
    F: FnMut(TransferProgress),
{
    let guard =
        match validate_transfer_request(settings, current_root, ids, target_root, mode).await {
            Ok(guard) => guard,
            Err(error) => return json!({"error": error}),
        };
    let target_path = Path::new(target_root);
    let mut failed: Vec<Value> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    struct PlannedItem {
        id: String,
        meta: Option<Value>,
        target_path: String,
        rel_key: String,
        size: u64,
    }
    let mut planned: Vec<PlannedItem> = Vec::new();
    let mut total_bytes = 0u64;
    let aborted = || cancel.map(|flag| flag.is_cancelled()).unwrap_or(false);
    let report = |done: usize, bytes: u64, total_bytes_now: u64, on_progress: &mut F| {
        on_progress(TransferProgress {
            done,
            total: ids.len(),
            bytes,
            total_bytes: total_bytes_now,
            canceled: aborted(),
        });
    };
    for id in ids {
        if aborted() {
            break;
        }
        match inspect_transfer_item(id, &guard, target_path).await {
            InspectOutcome::Outside => failed.push(json!({"id": id, "error": "模型不在当前库内"})),
            InspectOutcome::Missing => failed.push(json!({"id": id, "error": "模型文件不存在"})),
            InspectOutcome::Conflict { size, .. } => {
                total_bytes += size;
                skipped.push(json!({"id": id, "reason": "目标库已存在同名文件"}));
            }
            InspectOutcome::Ok { rel_key, size } => {
                total_bytes += size;
                let meta = meta_store.get_model_meta(id);
                planned.push(PlannedItem {
                    id: id.clone(),
                    meta,
                    target_path: join_rel(target_path, &rel_key)
                        .to_string_lossy()
                        .into_owned(),
                    rel_key,
                    size,
                });
            }
        }
    }
    report(
        planned.len() + failed.len() + skipped.len(),
        0,
        total_bytes,
        &mut on_progress,
    );
    if aborted() {
        return json!({
            "canceled": true,
            "transferred": 0,
            "mode": guard.transfer_mode,
            "targetRoot": target_root,
            "failed": failed,
            "skipped": skipped,
        });
    }

    // 先写目标库元数据（一次写回；封面文件先复制）
    let mut meta_written = 0usize;
    if !planned.is_empty() {
        let mut store = match read_target_store(target_path).await {
            Ok(store) => store,
            Err(err) => {
                eprintln!("[ModelVault] 目标库元数据读取失败，已中止迁移: {err}");
                return json!({
                    "error": format!("目标库元数据读取失败（可能被占用或损坏），已中止传输: {err}"),
                });
            }
        };
        // 封面复制（同名不覆盖，失败仅告警）
        let mut queued_rels: HashSet<String> = HashSet::new();
        for item in &planned {
            let Some(meta) = &item.meta else {
                continue;
            };
            let mut cover_refs: Vec<String> = Vec::new();
            if let Some(covers) = meta.get("covers").and_then(|v| v.as_array()) {
                for rel in covers {
                    if let Some(text) = rel.as_str() {
                        if text.starts_with(".modelvault/") {
                            cover_refs.push(text.to_string());
                        }
                    }
                }
            }
            if let Some(cover) = meta.get("cover").and_then(|v| v.as_str()) {
                if cover.starts_with(".modelvault/") {
                    cover_refs.push(cover.to_string());
                }
            }
            for rel in cover_refs {
                if !queued_rels.insert(rel.clone()) {
                    continue;
                }
                if aborted() {
                    continue;
                }
                let src = join_rel(&guard.current_root, &rel);
                let dest = join_rel(target_path, &rel);
                if let Some(parent) = dest.parent() {
                    let _ = tokio::fs::create_dir_all(io_path(parent)).await;
                }
                if let Err(err) = copy_if_missing(&src, &dest).await {
                    eprintln!("[ModelVault] 封面跨库复制失败（引用保留）: {rel} {err}");
                }
            }
        }
        let mut models_updated = false;
        if let Some(models) = store.get_mut("models").and_then(|v| v.as_object_mut()) {
            for item in &planned {
                if let Some(meta) = &item.meta {
                    if meta.is_object() {
                        models.insert(item.rel_key.clone(), meta.clone());
                        meta_written += 1;
                        models_updated = true;
                    }
                }
            }
        }
        if models_updated {
            if let Err(err) = write_target_store(target_path, &store).await {
                eprintln!("[ModelVault] 目标库元数据写入失败: {err}");
                return json!({
                    "error": format!("目标库元数据写入失败，已中止传输: {err}"),
                });
            }
        }
    }

    // 逐模型传输文件：copy 模式有界并发（重叠磁盘等待），move 保持串行语义
    let mut transferred: Vec<usize> = Vec::new();
    let mut rollback_keys: Vec<String> = Vec::new();
    let mut transferred_bytes = 0u64;
    let mut done = failed.len() + skipped.len();
    if guard.transfer_mode == "move" {
        for (index, item) in planned.iter().enumerate() {
            if aborted() {
                break;
            }
            let transfer_result = transfer_one_model_file(
                item.id.clone(),
                item.target_path.clone(),
                guard.current_root.clone(),
                target_path.to_string_lossy().into_owned(),
                "move".to_string(),
            )
            .await;
            match transfer_result {
                Ok(()) => {
                    transferred_bytes += item.size;
                    transferred.push(index);
                }
                Err(err) => {
                    failed.push(json!({"id": item.id, "error": format!("文件传输失败: {err}")}));
                    rollback_keys.push(item.rel_key.clone());
                    let _ = tokio::fs::remove_file(io_path(Path::new(&item.target_path))).await;
                }
            }
            done += 1;
            report(done, transferred_bytes, total_bytes, &mut on_progress);
        }
    } else {
        use tokio::task::JoinSet;
        let mut set: JoinSet<(usize, Result<(), String>)> = JoinSet::new();
        let mut next_index = 0usize;
        loop {
            while !aborted() && set.len() < TRANSFER_COPY_CONCURRENCY && next_index < planned.len()
            {
                let index = next_index;
                let item = &planned[index];
                next_index += 1;
                let id = item.id.clone();
                let target_path_for_item = item.target_path.clone();
                let current_root = guard.current_root.clone();
                let target_root_text = target_path.to_string_lossy().into_owned();
                set.spawn(async move {
                    let result = transfer_one_model_file(
                        id,
                        target_path_for_item,
                        current_root,
                        target_root_text,
                        "copy".to_string(),
                    )
                    .await;
                    (index, result)
                });
            }
            let Some(joined) = set.join_next().await else {
                break;
            };
            let Ok((index, transfer_result)) = joined else {
                continue;
            };
            let item = &planned[index];
            match transfer_result {
                Ok(()) => {
                    transferred_bytes += item.size;
                    transferred.push(index);
                }
                Err(err) => {
                    failed.push(json!({"id": item.id, "error": format!("文件传输失败: {err}")}));
                    rollback_keys.push(item.rel_key.clone());
                    let _ = tokio::fs::remove_file(io_path(Path::new(&item.target_path))).await;
                }
            }
            done += 1;
            report(done, transferred_bytes, total_bytes, &mut on_progress);
        }
    }

    // 取消收尾：未传输项回滚目标元数据
    if aborted() && meta_written > 0 {
        let settled_ids: HashSet<usize> = transferred
            .iter()
            .copied()
            .chain(
                failed
                    .iter()
                    .filter_map(|item| {
                        item.get("id")
                            .and_then(|v| v.as_str())
                            .and_then(|id| ids.iter().position(|x| x == id))
                    })
                    .map(|_| usize::MAX),
            )
            .collect();
        let _ = settled_ids;
        let settled: HashSet<String> = transferred
            .iter()
            .filter_map(|idx| planned.get(*idx).map(|p| p.id.clone()))
            .chain(
                failed
                    .iter()
                    .filter_map(|f| f.get("id").and_then(|v| v.as_str()).map(|s| s.to_string())),
            )
            .collect();
        for item in &planned {
            if !settled.contains(&item.id) {
                rollback_keys.push(item.rel_key.clone());
            }
        }
    }
    if !rollback_keys.is_empty() && meta_written > 0 {
        if let Ok(mut store) = read_target_store(target_path).await {
            if let Some(models) = store.get_mut("models").and_then(|v| v.as_object_mut()) {
                for key in &rollback_keys {
                    models.remove(key);
                }
            }
            if let Err(err) = write_target_store(target_path, &store).await {
                eprintln!(
                    "[ModelVault] 失败项元数据回滚失败（目标库健康检查可清理无效条目）: {err}"
                );
            }
        }
    }

    if guard.transfer_mode == "move" {
        for index in &transferred {
            if let Some(item) = planned.get(*index) {
                meta_store.remove_model_meta(&item.id);
            }
        }
        if !transferred.is_empty() {
            meta_store.flush().await;
        }
    }
    report(
        transferred.len() + failed.len() + skipped.len(),
        transferred_bytes,
        total_bytes,
        &mut on_progress,
    );
    println!(
        "[ModelVault] 跨库{}完成: {} 个 → {target_root}（跳过 {}，失败 {}，元数据迁移 {meta_written} 条）",
        if guard.transfer_mode == "move" { "移动" } else { "复制" },
        transferred.len(),
        skipped.len(),
        failed.len()
    );
    let mut out = json!({
        "transferred": transferred.len(),
        "mode": guard.transfer_mode,
        "targetRoot": target_root,
        "failed": failed,
        "skipped": skipped,
    });
    if aborted() {
        out["canceled"] = json!(true);
    }
    out
}

/// 校验目标根是否在 settings 库列表（测试/辅助）。
pub fn is_saved_library(settings: &Value, target_root: &str) -> bool {
    settings
        .get("modelsFolders")
        .and_then(|v| v.as_array())
        .map(|items| {
            items.iter().any(|item| {
                item.as_str()
                    .map(|f| same_path_ignore_case(f, target_root))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// 相对路径归属辅助（测试/辅助）。
pub fn rel_within(root: &Path, path: &Path) -> Option<String> {
    relative_within(path, root).map(|p| p.to_string_lossy().into_owned())
}

/// 收集文件大小（供预算/测试辅助）。
pub async fn file_size(path: &Path) -> Option<u64> {
    tokio::fs::metadata(io_path(path))
        .await
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
}

/// 目标库元数据模型数量（测试辅助）。
pub async fn target_model_count(root: &Path) -> usize {
    read_target_store(root)
        .await
        .ok()
        .and_then(|v| v.get("models").and_then(|m| m.as_object()).map(|m| m.len()))
        .unwrap_or(0)
}

/// 空模型表（测试/辅助）。
pub fn empty_store() -> Value {
    Value::Object(Map::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::normalize::normalize_settings;

    #[tokio::test]
    async fn precheck_reports_conflicts_and_transfers_copy_and_move() {
        let dir = tempfile::tempdir().unwrap();
        let source_root = dir.path().join("source");
        let target_root = dir.path().join("target");
        std::fs::create_dir_all(source_root.join("LoRA")).unwrap();
        std::fs::create_dir_all(target_root.join("LoRA")).unwrap();
        let model = source_root.join("LoRA").join("a.safetensors");
        std::fs::write(&model, b"model-bytes").unwrap();
        std::fs::write(source_root.join("LoRA").join("a.txt"), b"note").unwrap();
        // 冲突文件
        let conflict = source_root.join("LoRA").join("b.safetensors");
        std::fs::write(&conflict, b"other").unwrap();
        std::fs::write(target_root.join("LoRA").join("b.safetensors"), b"existing").unwrap();

        let settings = Value::Object(normalize_settings(&json!({
            "modelsFolder": source_root.to_string_lossy(),
            "modelsFolders": [source_root.to_string_lossy(), target_root.to_string_lossy()],
        })));
        let mut meta = MetaStore::new();
        meta.load(Some(source_root.clone())).await;
        meta.set_model_meta(
            &model.to_string_lossy(),
            &json!({"alias": "A", "hash": "h"}),
        )
        .unwrap();
        meta.flush().await;

        let ids = vec![
            model.to_string_lossy().into_owned(),
            conflict.to_string_lossy().into_owned(),
        ];
        let precheck = precheck_transfer(
            &settings,
            Some(&source_root),
            &ids,
            &target_root.to_string_lossy(),
            "copy",
            None,
        )
        .await;
        assert_eq!(precheck["total"], 2);
        assert_eq!(precheck["transferable"], 1);
        assert_eq!(precheck["conflicts"].as_array().unwrap().len(), 1);
        assert_eq!(precheck["conflicts"][0]["relKey"], "LoRA/b.safetensors");

        let result = transfer_models_to_library(
            &settings,
            Some(&source_root),
            &mut meta,
            &ids,
            &target_root.to_string_lossy(),
            "copy",
            None,
            |_| {},
        )
        .await;
        assert_eq!(result["error"], Value::Null);
        assert_eq!(result["transferred"], 1);
        assert_eq!(result["skipped"].as_array().unwrap().len(), 1);
        assert!(target_root.join("LoRA").join("a.safetensors").is_file());
        assert!(target_root.join("LoRA").join("a.txt").is_file());
        assert_eq!(target_model_count(&target_root).await, 1);
        // 源保持不动
        assert!(model.is_file());
        assert!(meta.get_model_meta(&model.to_string_lossy()).is_some());

        // move 模式：迁移元数据并删除源文件
        let move_ids = vec![model.to_string_lossy().into_owned()];
        // 先清掉目标冲突副本
        std::fs::remove_file(target_root.join("LoRA").join("a.safetensors")).unwrap();
        let result = transfer_models_to_library(
            &settings,
            Some(&source_root),
            &mut meta,
            &move_ids,
            &target_root.to_string_lossy(),
            "move",
            None,
            |_| {},
        )
        .await;
        assert_eq!(result["transferred"], 1);
        assert_eq!(result["mode"], "move");
        assert!(!model.exists());
        assert!(target_root.join("LoRA").join("a.safetensors").is_file());
        assert!(meta.get_model_meta(&model.to_string_lossy()).is_none());
    }

    #[tokio::test]
    async fn rejects_unregistered_target_and_pending_journal() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(target.join(".modelvault").join("journal")).unwrap();
        let settings = Value::Object(normalize_settings(&json!({
            "modelsFolder": source.to_string_lossy(),
            "modelsFolders": [source.to_string_lossy(), target.to_string_lossy()],
        })));
        let ids = vec![source.join("a.safetensors").to_string_lossy().into_owned()];
        let result = precheck_transfer(
            &settings,
            Some(&source),
            &ids,
            "Z:\\not-saved",
            "copy",
            None,
        )
        .await;
        assert_eq!(
            result["error"],
            "目标文件夹不是已保存的模型库，请先在侧栏添加该库"
        );

        std::fs::write(
            target
                .join(".modelvault")
                .join("journal")
                .join("delta-000000000001.json"),
            b"{}",
        )
        .unwrap();
        let result = precheck_transfer(
            &settings,
            Some(&source),
            &ids,
            &target.to_string_lossy(),
            "copy",
            None,
        )
        .await;
        assert!(result["error"].as_str().unwrap().contains("未完成的同步"));
    }
}
