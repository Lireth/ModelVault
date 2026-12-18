//! 每库本地扫描索引（对齐旧 `services/library-index.js`）。
//!
//! `.modelvault/index.json` 保存上次全量扫描的装饰结果，另支持
//! `.modelvault/index-journal/delta-*.json` 增量批次回放（局部扫描/删除）。
//! 索引只是展示缓存，读取失败/版本不匹配/根目录不匹配返回 None。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::fs::{atomic_write_file_async, FsError, FsResult};
use crate::paths::io_path;

use crate::store::{DATA_DIR, INDEX_FILE, INDEX_JOURNAL_DIR};

pub const INDEX_VERSION: u64 = 1;
const MAX_INDEX_BYTES: usize = 64 * 1024 * 1024;
const MAX_INDEX_MODELS: usize = 200_000;

static DELTA_CLOCK: AtomicU64 = AtomicU64::new(0);

fn index_file_path(root: &Path) -> PathBuf {
    root.join(DATA_DIR).join(INDEX_FILE)
}

pub fn index_journal_dir(root: &Path) -> PathBuf {
    root.join(DATA_DIR).join(INDEX_JOURNAL_DIR)
}

fn is_usable_model(record: &Value) -> bool {
    let Some(obj) = record.as_object() else {
        return false;
    };
    obj.get("id")
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false)
        && obj.get("name").and_then(|v| v.as_str()).is_some()
        && obj.get("type").and_then(|v| v.as_str()).is_some()
}

fn apply_index_deltas(base_models: Vec<Value>, deltas: &[Value]) -> Vec<Value> {
    if deltas.is_empty() {
        return base_models;
    }
    let mut models = base_models;
    for delta in deltas {
        let remove_set: std::collections::HashSet<String> = delta
            .get("remove")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(|s| s.to_lowercase()))
                    .collect()
            })
            .unwrap_or_default();
        let upserts: Vec<Value> = delta
            .get("upserts")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(is_usable_model)
            .collect();
        let upsert_ids: std::collections::HashSet<String> = upserts
            .iter()
            .filter_map(|m| {
                m.get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_lowercase())
            })
            .collect();
        models.retain(|m| {
            let Some(id) = m
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_lowercase())
            else {
                return false;
            };
            !remove_set.contains(&id) && !upsert_ids.contains(&id)
        });
        models.extend(upserts);
    }
    models.truncate(MAX_INDEX_MODELS);
    models
}

async fn read_index_journal(root: &Path, journal_through: &str) -> Vec<Value> {
    let dir = index_journal_dir(root);
    let mut names: Vec<String> = match tokio::fs::read_dir(io_path(&dir)).await {
        Ok(mut reader) => {
            let mut out = Vec::new();
            while let Ok(Some(entry)) = reader.next_entry().await {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("delta-") && name.ends_with(".json") {
                    out.push(name);
                }
            }
            out
        }
        Err(_) => return Vec::new(),
    };
    names.sort();
    let mut deltas = Vec::new();
    for name in names {
        if name.as_str() <= journal_through {
            continue;
        }
        let file = dir.join(&name);
        let Ok(meta) = tokio::fs::metadata(io_path(&file)).await else {
            continue;
        };
        if meta.len() as usize > MAX_INDEX_BYTES {
            continue;
        }
        let Ok(bytes) = tokio::fs::read(io_path(&file)).await else {
            continue;
        };
        let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let has_payload = parsed.get("upserts").map(|v| v.is_array()).unwrap_or(false)
            || parsed.get("remove").map(|v| v.is_array()).unwrap_or(false);
        if has_payload {
            deltas.push(parsed);
        }
    }
    deltas
}

/// 读取某模型库的本地索引（快照 + 增量日志回放）。
pub async fn read_library_index(root: &Path) -> FsResult<Option<Value>> {
    if root.as_os_str().is_empty() {
        return Ok(None);
    }
    let file = index_file_path(root);
    let meta = match tokio::fs::metadata(io_path(&file)).await {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Ok(None),
    };
    if !meta.is_file() || meta.len() as usize > MAX_INDEX_BYTES {
        return Ok(None);
    }
    let bytes = match tokio::fs::read(io_path(&file)).await {
        Ok(bytes) => bytes,
        Err(_) => return Ok(None),
    };
    let parsed: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return Ok(None),
    };
    let version_ok = parsed.get("version").and_then(|v| v.as_u64()) == Some(INDEX_VERSION);
    let root_ok = parsed
        .get("root")
        .and_then(|v| v.as_str())
        .map(|r| r.eq_ignore_ascii_case(&root.to_string_lossy()))
        .unwrap_or(false);
    let Some(models) = parsed.get("models").and_then(|v| v.as_array()) else {
        return Ok(None);
    };
    if !version_ok || !root_ok {
        return Ok(None);
    }
    let base: Vec<Value> = models
        .iter()
        .filter(|m| is_usable_model(m))
        .take(MAX_INDEX_MODELS)
        .cloned()
        .collect();
    let journal_through = parsed
        .get("journalThrough")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let deltas = read_index_journal(root, journal_through).await;
    let models = apply_index_deltas(base, &deltas);
    let saved_at = parsed
        .get("savedAt")
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let duration_ms = parsed
        .get("durationMs")
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    Ok(Some(json!({
        "root": root.to_string_lossy(),
        "models": models,
        "savedAt": saved_at,
        "durationMs": duration_ms,
    })))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn next_delta_name() -> String {
    let now = now_ms();
    let prev = DELTA_CLOCK.fetch_add(1, Ordering::SeqCst);
    let stamp = now.max(prev + 1);
    // 保持单调（同毫秒递增），16 位零填充保证字典序即时间序
    DELTA_CLOCK.store(stamp, Ordering::SeqCst);
    format!("delta-{stamp:016}.json")
}

async fn max_index_journal_name(root: &Path) -> String {
    let dir = index_journal_dir(root);
    let Ok(mut reader) = tokio::fs::read_dir(io_path(&dir)).await else {
        return String::new();
    };
    let mut max = String::new();
    while let Ok(Some(entry)) = reader.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("delta-") && name.ends_with(".json") && name > max {
            max = name;
        }
    }
    max
}

async fn remove_index_journal(root: &Path) {
    let dir = index_journal_dir(root);
    let _ = tokio::fs::remove_dir_all(io_path(&dir)).await;
}

/// 写入全量索引（原子写；失败返回 false 不影响扫描）。
pub async fn write_library_index(root: &Path, models: &[Value], duration_ms: f64) -> bool {
    if root.as_os_str().is_empty() || models.len() > MAX_INDEX_MODELS {
        return false;
    }
    let journal_through = max_index_journal_name(root).await;
    let mut payload = Map::new();
    payload.insert("version".into(), json!(INDEX_VERSION));
    payload.insert("root".into(), json!(root.to_string_lossy()));
    payload.insert("savedAt".into(), json!(now_ms()));
    payload.insert("durationMs".into(), json!(duration_ms));
    payload.insert("journalThrough".into(), json!(journal_through));
    payload.insert("models".into(), Value::Array(models.to_vec()));
    let text = match serde_json::to_vec(&Value::Object(payload)) {
        Ok(text) => text,
        Err(_) => return false,
    };
    if text.len() > MAX_INDEX_BYTES {
        return false;
    }
    // 非递归 mkdir：库根离线时失败，不重建目录树
    let data_dir = root.join(DATA_DIR);
    if let Err(err) = tokio::fs::create_dir(io_path(&data_dir)).await {
        if err.kind() != std::io::ErrorKind::AlreadyExists {
            eprintln!("[ModelVault] 本地索引目录不可用，跳过写入: {err}");
            return false;
        }
    }
    let file = index_file_path(root);
    if atomic_write_file_async(&file, &text, false).await.is_err() {
        return false;
    }
    remove_index_journal(root).await;
    true
}

/// 局部变更载荷。
#[derive(Debug, Default, Clone)]
pub struct IndexUpdate {
    pub upsert_models: Vec<Value>,
    pub remove_ids: Vec<String>,
    pub affected_dirs: Option<Vec<String>>,
    pub exclude_dirs: Option<Vec<String>>,
}

fn rel_dir_from_id(root: &Path, id: &str) -> String {
    let rel = crate::paths::relative_within(Path::new(id), root);
    let Some(rel) = rel else {
        return String::new();
    };
    let text = rel.to_string_lossy().replace('\\', "/");
    match text.rfind('/') {
        Some(idx) => text[..idx].to_string(),
        None => String::new(),
    }
}

/// 增量维护本地索引（追加 index-journal delta；索引缺失/损坏返回 false）。
pub async fn update_library_index(root: &Path, update: &IndexUpdate) -> bool {
    if root.as_os_str().is_empty() {
        return false;
    }
    let Some(snapshot) = read_library_index(root).await.ok().flatten() else {
        return false;
    };
    let existing: Vec<Value> = snapshot
        .get("models")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let upserts: Vec<Value> = update
        .upsert_models
        .iter()
        .filter(|m| is_usable_model(m))
        .cloned()
        .collect();
    let upsert_ids: std::collections::HashSet<String> = upserts
        .iter()
        .filter_map(|m| {
            m.get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_lowercase())
        })
        .collect();
    let remove_ids: std::collections::HashSet<String> = update
        .remove_ids
        .iter()
        .map(|id| id.to_lowercase())
        .collect();
    let mut remove: Vec<String> = Vec::new();
    for model in &existing {
        let Some(id) = model.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let id_lower = id.to_lowercase();
        if upsert_ids.contains(&id_lower) {
            continue;
        }
        let mut should_remove = remove_ids.contains(&id_lower);
        if !should_remove {
            if let Some(affected) = &update.affected_dirs {
                let rel_dir = model
                    .get("relDir")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| rel_dir_from_id(root, id));
                let excluded = update
                    .exclude_dirs
                    .as_ref()
                    .map(|dirs| crate::store::meta::is_rel_dir_in_scope(&rel_dir, dirs))
                    .unwrap_or(false);
                if !excluded && crate::store::meta::is_rel_dir_in_scope(&rel_dir, affected) {
                    should_remove = true;
                }
            }
        }
        if should_remove {
            remove.push(id.to_string());
        }
    }
    if remove.is_empty() && upserts.is_empty() {
        return true;
    }
    if check_index_count(&existing, &remove, &upserts).is_none() {
        return false;
    }
    write_index_delta(root, &upserts, &remove).await
}

fn check_index_count(existing: &[Value], remove: &[String], upserts: &[Value]) -> Option<()> {
    let existing_ids: std::collections::HashSet<String> = existing
        .iter()
        .filter_map(|m| {
            m.get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_lowercase())
        })
        .collect();
    let added = upserts
        .iter()
        .filter(|m| {
            m.get("id")
                .and_then(|v| v.as_str())
                .map(|id| !existing_ids.contains(&id.to_lowercase()))
                .unwrap_or(false)
        })
        .count();
    let total = existing.len().saturating_sub(remove.len()) + added;
    if total > MAX_INDEX_MODELS {
        eprintln!("[ModelVault] 本地索引增量更新超限，跳过写入");
        return None;
    }
    Some(())
}

async fn write_index_delta(root: &Path, upserts: &[Value], remove: &[String]) -> bool {
    let dir = index_journal_dir(root);
    if let Err(err) = tokio::fs::create_dir(io_path(&dir)).await {
        if err.kind() != std::io::ErrorKind::AlreadyExists {
            eprintln!("[ModelVault] 索引增量日志目录不可用（跳过写入）: {err}");
            return false;
        }
    }
    let name = next_delta_name();
    let payload = json!({
        "upserts": upserts,
        "remove": remove,
    });
    let Ok(text) = serde_json::to_vec(&payload) else {
        return false;
    };
    let file = dir.join(name);
    if let Err(err) = atomic_write_file_async(&file, &text, false).await {
        let _ = err;
        return false;
    }
    true
}

/// 索引文件签名（跨库总览等只读消费方缓存失效判据）。
pub async fn get_library_index_signature(root: &Path) -> Option<Value> {
    if root.as_os_str().is_empty() {
        return None;
    }
    let file = index_file_path(root);
    let meta = tokio::fs::metadata(io_path(&file)).await.ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0);
    Some(json!({
        "fileSig": {"mtimeMs": mtime_ms, "size": meta.len()},
        "journal": max_index_journal_name(root).await,
    }))
}

/// 读取 JSON 索引文件的基础错误构造（供外部复用）。
pub fn index_read_error(path: &Path, message: &str) -> FsError {
    FsError::new(
        crate::fs::FsErrorKind::InvalidInput,
        "read_index",
        Some(path),
        message.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[tokio::test]
    async fn writes_and_reads_index_snapshot() {
        let dir = temp_root();
        let root = dir.path();
        let models = vec![
            json!({"id": root.join("a.safetensors").to_string_lossy(), "name": "a", "type": "lora"}),
            json!({"id": root.join("b.safetensors").to_string_lossy(), "name": "b", "type": "checkpoint"}),
        ];
        assert!(write_library_index(root, &models, 12.5).await);
        let snapshot = read_library_index(root).await.unwrap().unwrap();
        assert_eq!(snapshot["models"].as_array().unwrap().len(), 2);
        assert_eq!(snapshot["durationMs"], 12.5);
        assert!(snapshot["savedAt"].as_f64().unwrap() > 0.0);
    }

    #[tokio::test]
    async fn replays_index_journal_deltas() {
        let dir = temp_root();
        let root = dir.path();
        let a = root.join("a.safetensors").to_string_lossy().into_owned();
        let b = root.join("b.safetensors").to_string_lossy().into_owned();
        let c = root.join("c.safetensors").to_string_lossy().into_owned();
        let models = vec![
            json!({"id": a, "name": "a", "type": "lora", "relDir": ""}),
            json!({"id": b, "name": "b", "type": "lora", "relDir": ""}),
        ];
        assert!(write_library_index(root, &models, 1.0).await);
        // 局部更新：移除 b，新增 c
        let update = IndexUpdate {
            upsert_models: vec![json!({"id": c, "name": "c", "type": "lora"})],
            remove_ids: vec![b.clone()],
            affected_dirs: None,
            exclude_dirs: None,
        };
        assert!(update_library_index(root, &update).await);
        let snapshot = read_library_index(root).await.unwrap().unwrap();
        let ids: Vec<String> = snapshot["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.iter().any(|id| id == &a));
        assert!(ids.iter().any(|id| id.ends_with("c.safetensors")));
        assert!(!ids.iter().any(|id| id == &b));
    }

    #[tokio::test]
    async fn rejects_wrong_version_or_root_and_corrupt_index() {
        let dir = temp_root();
        let root = dir.path();
        let data_dir = root.join(DATA_DIR);
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(
            data_dir.join(INDEX_FILE),
            serde_json::to_vec(
                &json!({"version": 2, "root": root.to_string_lossy(), "models": []}),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(read_library_index(root).await.unwrap().is_none());
        std::fs::write(data_dir.join(INDEX_FILE), b"{broken").unwrap();
        assert!(read_library_index(root).await.unwrap().is_none());
        // 索引缺失时增量更新不凭空创建
        let update = IndexUpdate {
            upsert_models: vec![json!({"id": "x", "name": "x", "type": "lora"})],
            ..Default::default()
        };
        assert!(!update_library_index(root, &update).await);
    }
}
