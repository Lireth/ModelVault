//! 模型库体检与修复（对齐旧 `services/library-health.js`）。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::fs::atomic_write_file_async;
use crate::paths::{io_path, relative_within};
use crate::scan::index::read_library_index;
use crate::scan::safetensors::{check_safetensors_healthy, read_safetensors_info};

use super::{MetaStore, COVERS_DIR, DATA_DIR};

const MAX_HEALTH_BACKUPS: usize = 10;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn timestamp_slug() -> String {
    let now = SystemTime::now();
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

fn is_missing_err(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

enum StatOutcome {
    Ok(std::fs::Metadata),
    Missing,
    Inaccessible(String),
}

async fn stat_outcome(path: &Path) -> StatOutcome {
    match tokio::fs::metadata(io_path(path)).await {
        Ok(meta) => StatOutcome::Ok(meta),
        Err(err) if is_missing_err(&err) => StatOutcome::Missing,
        Err(err) => StatOutcome::Inaccessible(format!("{:?}", err.kind()).to_uppercase()),
    }
}

fn rel_of(root: &Path, abs: &str) -> String {
    super::to_rel_key(root, abs).unwrap_or_else(|| {
        Path::new(abs)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| abs.to_string())
    })
}

fn is_managed_cover_rel(root: &Path, cover_rel: &str) -> bool {
    let abs = super::covers::resolve_cover(root, cover_rel);
    if abs.is_empty() {
        return false;
    }
    match super::to_rel_key(root, &abs) {
        Some(rel) => rel.starts_with(&format!("{DATA_DIR}/{COVERS_DIR}/")),
        None => false,
    }
}

async fn inspect_model_integrity(
    abs: &str,
    stat: &std::fs::Metadata,
    record: Option<&Value>,
) -> &'static str {
    if stat.len() == 0 {
        return "zero-size";
    }
    let ext = record
        .and_then(|r| r.get("ext"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_else(|| {
            Path::new(abs)
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                .unwrap_or_default()
        });
    if ext != ".safetensors" {
        return "";
    }
    let stat_size = stat.len() as f64;
    let stat_mtime = stat
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    if let Some(record) = record {
        let record_mtime = record.get("mtimeMs").and_then(|v| v.as_f64());
        let record_size = record.get("size").and_then(|v| v.as_f64());
        let suspect = record.get("suspect").and_then(|v| v.as_bool());
        if record_mtime.is_some() && record_size.is_some() && suspect.is_some() {
            if record_mtime == Some(stat_mtime) && record_size == Some(stat_size) {
                if !suspect.unwrap_or(false) {
                    return "";
                }
                let expected = record
                    .get("autoInfo")
                    .and_then(|a| a.get("expectedMinBytes"))
                    .and_then(|v| v.as_f64());
                if let Some(expected) = expected {
                    if expected > stat_size {
                        return "truncated";
                    }
                }
                let has_auto = record
                    .get("autoInfo")
                    .map(|v| !v.is_null())
                    .unwrap_or(false);
                return if has_auto {
                    "suspect"
                } else {
                    "invalid-header"
                };
            }
        }
    }
    match read_safetensors_info(Path::new(abs)).await {
        Some(info) => {
            let expected = info
                .get("expectedMinBytes")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            if expected > stat_size {
                "truncated"
            } else {
                ""
            }
        }
        None => {
            if check_safetensors_healthy(Path::new(abs)).await {
                ""
            } else {
                "invalid-header"
            }
        }
    }
}

/// 只读体检报告。
pub async fn collect_health(root: &Path, meta: &MetaStore) -> Value {
    let meta_map = meta.get_meta_map_by_abs_path();
    let index = read_library_index(root).await.ok().flatten();
    let index_models: Vec<Value> = index
        .as_ref()
        .and_then(|i| i.get("models"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let index_saved_at = index
        .as_ref()
        .and_then(|i| i.get("savedAt"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let mut index_by_id: HashMap<String, Value> = HashMap::new();
    for model in &index_models {
        if let Some(id) = model.get("id").and_then(|v| v.as_str()) {
            index_by_id.insert(id.to_lowercase(), model.clone());
        }
    }
    // 候选模型（元数据 ∪ 索引）
    struct Candidate {
        abs: String,
        rel: String,
        meta: Option<Value>,
        record: Option<Value>,
    }
    let mut candidates: HashMap<String, Candidate> = HashMap::new();
    for (abs, meta_value) in &meta_map {
        let key = abs.to_lowercase();
        candidates.insert(
            key.clone(),
            Candidate {
                abs: abs.clone(),
                rel: rel_of(root, abs),
                meta: Some(meta_value.clone()),
                record: index_by_id.get(&key).cloned(),
            },
        );
    }
    for model in &index_models {
        let Some(abs) = model.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(rel) = super::to_rel_key(root, abs) else {
            continue;
        };
        let key = abs.to_lowercase();
        if candidates.contains_key(&key) {
            continue;
        }
        candidates.insert(
            key,
            Candidate {
                abs: abs.to_string(),
                rel,
                meta: None,
                record: Some(model.clone()),
            },
        );
    }

    let mut missing_files: Vec<Value> = Vec::new();
    let mut broken_models: Vec<Value> = Vec::new();
    let mut broken_covers: Vec<Value> = Vec::new();
    let mut inaccessible_files: Vec<Value> = Vec::new();
    let mut inaccessible_covers: Vec<Value> = Vec::new();
    let mut existing_hashes: Vec<(String, String)> = Vec::new();
    let mut total_cover_refs = 0usize;
    let mut checked_models = 0usize;

    let mut sorted_candidates: Vec<Candidate> = candidates.into_values().collect();
    sorted_candidates.sort_by(|a, b| a.abs.to_lowercase().cmp(&b.abs.to_lowercase()));

    for candidate in &sorted_candidates {
        let abs_path = Path::new(&candidate.abs);
        match stat_outcome(abs_path).await {
            StatOutcome::Ok(stat) if stat.is_file() => {}
            StatOutcome::Ok(_) => {
                if candidate.meta.is_some() {
                    missing_files.push(json!({"rel": candidate.rel}));
                }
                continue;
            }
            StatOutcome::Missing => {
                if candidate.meta.is_some() {
                    missing_files.push(json!({"rel": candidate.rel}));
                }
                continue;
            }
            StatOutcome::Inaccessible(code) => {
                inaccessible_files.push(json!({"rel": candidate.rel, "code": code}));
                continue;
            }
        }
        let stat = match stat_outcome(abs_path).await {
            StatOutcome::Ok(stat) => stat,
            _ => continue,
        };
        checked_models += 1;
        if let Some(meta_value) = &candidate.meta {
            let hash_ok = meta_value
                .get("hash")
                .and_then(|v| v.as_str())
                .map(|h| !h.is_empty())
                .unwrap_or(false);
            if hash_ok {
                let hash_mtime = meta_value
                    .get("hashMtime")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
                let stat_mtime = stat
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs_f64() * 1000.0)
                    .unwrap_or(0.0);
                if hash_mtime == 0.0 || (stat_mtime - hash_mtime).abs() < 2000.0 {
                    existing_hashes.push((
                        candidate.rel.clone(),
                        meta_value
                            .get("hash")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                    ));
                }
            }
            // 封面引用（去重，含默认封面）
            let mut refs: Vec<String> = Vec::new();
            if let Some(covers) = meta_value.get("covers").and_then(|v| v.as_array()) {
                for item in covers {
                    if let Some(text) = item.as_str() {
                        if !text.is_empty() && !refs.iter().any(|r| r == text) {
                            refs.push(text.to_string());
                        }
                    }
                }
            }
            if let Some(cover) = meta_value.get("cover").and_then(|v| v.as_str()) {
                if !cover.is_empty() && !refs.iter().any(|r| r == cover) {
                    refs.push(cover.to_string());
                }
            }
            for cover_rel in refs {
                total_cover_refs += 1;
                if !is_managed_cover_rel(root, &cover_rel) {
                    broken_covers.push(json!({
                        "model": candidate.rel,
                        "cover": cover_rel,
                        "reason": "invalid-path",
                    }));
                    continue;
                }
                let abs_cover = super::covers::resolve_cover(root, &cover_rel);
                match stat_outcome(Path::new(&abs_cover)).await {
                    StatOutcome::Ok(_) => {}
                    StatOutcome::Missing => {
                        broken_covers.push(json!({
                            "model": candidate.rel,
                            "cover": cover_rel,
                            "reason": "missing-file",
                        }));
                    }
                    StatOutcome::Inaccessible(code) => {
                        inaccessible_covers.push(json!({
                            "model": candidate.rel,
                            "cover": cover_rel,
                            "code": code,
                        }));
                    }
                }
            }
        }
        let reason =
            inspect_model_integrity(&candidate.abs, &stat, candidate.record.as_ref()).await;
        if !reason.is_empty() {
            broken_models.push(json!({
                "rel": candidate.rel,
                "reason": reason,
                "sizeBytes": stat.len(),
            }));
        }
    }

    missing_files.sort_by(|a, b| a["rel"].as_str().cmp(&b["rel"].as_str()));
    broken_models.sort_by(|a, b| a["rel"].as_str().cmp(&b["rel"].as_str()));
    inaccessible_files.sort_by(|a, b| a["rel"].as_str().cmp(&b["rel"].as_str()));
    broken_covers.sort_by(|a, b| {
        a["model"]
            .as_str()
            .cmp(&b["model"].as_str())
            .then(a["cover"].as_str().cmp(&b["cover"].as_str()))
    });
    inaccessible_covers.sort_by(|a, b| {
        a["model"]
            .as_str()
            .cmp(&b["model"].as_str())
            .then(a["cover"].as_str().cmp(&b["cover"].as_str()))
    });

    // 孤儿封面
    let covers_dir = root.join(DATA_DIR).join(COVERS_DIR);
    let referenced = meta.referenced_covers();
    let prefix = format!("{DATA_DIR}/{COVERS_DIR}/");
    let mut orphan_covers: Vec<Value> = Vec::new();
    if let Ok(mut reader) = tokio::fs::read_dir(io_path(&covers_dir)).await {
        let mut names: Vec<String> = Vec::new();
        while let Ok(Some(entry)) = reader.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry
                .file_type()
                .await
                .map(|t| t.is_file())
                .unwrap_or(false)
                && !referenced.contains(&format!("{prefix}{name}"))
            {
                names.push(name);
            }
        }
        names.sort();
        for name in names {
            let size = tokio::fs::metadata(io_path(&covers_dir.join(&name)))
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            orphan_covers.push(json!({"name": name, "sizeBytes": size}));
        }
    }

    // 重复哈希分组
    let mut by_hash: HashMap<String, Vec<String>> = HashMap::new();
    for (rel, hash) in existing_hashes {
        if hash.is_empty() {
            continue;
        }
        by_hash.entry(hash).or_default().push(rel);
    }
    let mut duplicate_hashes: Vec<Value> = by_hash
        .into_iter()
        .filter(|(_, models)| models.len() > 1)
        .map(|(hash, mut models)| {
            models.sort();
            json!({"hash": hash, "models": models})
        })
        .collect();
    duplicate_hashes.sort_by(|a, b| a["models"][0].as_str().cmp(&b["models"][0].as_str()));

    let data_reset = meta.was_data_reset();
    let missing_count = missing_files.len();
    let broken_models_count = broken_models.len();
    let broken_covers_count = broken_covers.len();
    let orphan_count = orphan_covers.len();
    let duplicate_count = duplicate_hashes.len();
    let inaccessible_count = inaccessible_files.len() + inaccessible_covers.len();
    let repairable =
        missing_count + broken_covers_count + if data_reset { 0 } else { orphan_count };

    json!({
        "root": root.to_string_lossy(),
        "checkedAt": now_ms(),
        "totalModels": sorted_candidates.len(),
        "checkedModels": checked_models,
        "modelSource": if index.is_some() { "index" } else { "metadata" },
        "indexSavedAt": index_saved_at,
        "totalCoverRefs": total_cover_refs,
        "missingFiles": missing_files,
        "brokenModels": broken_models,
        "brokenCovers": broken_covers,
        "inaccessibleFiles": inaccessible_files,
        "inaccessibleCovers": inaccessible_covers,
        "orphanCovers": orphan_covers,
        "duplicateHashes": duplicate_hashes,
        "dataReset": data_reset,
        "summary": {
            "missingFiles": missing_count,
            "brokenModels": broken_models_count,
            "brokenCovers": broken_covers_count,
            "orphanCovers": orphan_count,
            "duplicateHashes": duplicate_count,
            "inaccessible": inaccessible_count,
            "repairable": repairable,
        },
    })
}

fn report_array<'a>(report: &'a Value, key: &str) -> Vec<Value> {
    report
        .get(key)
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
}

/// 体检并修复当前库（先备份 store.json；孤儿封面移入 `.modelvault/trash/`）。
pub async fn repair_health(root: &Path, meta: &mut MetaStore) -> Value {
    meta.flush().await;
    let report = collect_health(root, meta).await;
    let repairable = report["summary"]["repairable"].as_u64().unwrap_or(0);
    if repairable == 0 {
        return json!({
            "report": report,
            "repaired": {
                "removedMetadata": 0,
                "fixedCoverModels": 0,
                "removedCoverRefs": 0,
                "movedOrphanCovers": 0,
            },
            "backupPath": "",
            "dataResetSkipped": report["dataReset"],
        });
    }
    let backup_path = backup_store_file(root).await;
    let mut removed_metadata = 0usize;
    for item in report_array(&report, "missingFiles") {
        if let Some(rel) = item.get("rel").and_then(|v| v.as_str()) {
            let abs = join_rel(root, rel);
            if meta.remove_model_meta(&abs) {
                removed_metadata += 1;
            }
        }
    }
    // 修复失效封面引用
    let broken_covers = report_array(&report, "brokenCovers");
    let mut by_model: HashMap<String, HashSet<String>> = HashMap::new();
    for item in &broken_covers {
        if let (Some(model), Some(cover)) = (
            item.get("model").and_then(|v| v.as_str()),
            item.get("cover").and_then(|v| v.as_str()),
        ) {
            by_model
                .entry(model.to_string())
                .or_default()
                .insert(cover.to_string());
        }
    }
    let mut fixed_cover_models = 0usize;
    let mut removed_cover_refs = 0usize;
    for (rel, broken_set) in by_model {
        let abs = join_rel(root, &rel);
        let Some(existing) = meta.get_model_meta(&abs) else {
            continue;
        };
        let Some(obj) = existing.as_object() else {
            continue;
        };
        let old_covers: Vec<String> = obj
            .get("covers")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let old_cover = obj
            .get("cover")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut keep: Vec<String> = Vec::new();
        for cover_rel in &old_covers {
            if broken_set.contains(cover_rel) {
                removed_cover_refs += 1;
                continue;
            }
            if !keep.contains(cover_rel) {
                keep.push(cover_rel.clone());
            }
        }
        let cover = if !old_cover.is_empty()
            && !broken_set.contains(&old_cover)
            && keep.contains(&old_cover)
        {
            old_cover.clone()
        } else {
            keep.first().cloned().unwrap_or_default()
        };
        if cover == old_cover && keep.len() == old_covers.len() {
            continue;
        }
        let mut next = obj.clone();
        next.insert("covers".into(), json!(keep));
        next.insert("cover".into(), json!(cover));
        if meta.set_model_meta(&abs, &Value::Object(next)).is_some() {
            fixed_cover_models += 1;
        }
    }
    // 孤儿封面移入回收目录
    let data_reset_skipped = report["dataReset"].as_bool().unwrap_or(false);
    let mut moved_orphan_covers = 0usize;
    if !data_reset_skipped {
        let referenced = meta.referenced_covers();
        let covers_dir = root.join(DATA_DIR).join(COVERS_DIR);
        let prefix = format!("{DATA_DIR}/{COVERS_DIR}/");
        let trash_dir = root
            .join(DATA_DIR)
            .join("trash")
            .join(format!("health-{}", timestamp_slug()));
        let mut names: Vec<String> = Vec::new();
        if let Ok(mut reader) = tokio::fs::read_dir(io_path(&covers_dir)).await {
            while let Ok(Some(entry)) = reader.next_entry().await {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !referenced.contains(&format!("{prefix}{name}")) {
                    names.push(name);
                }
            }
        }
        if !names.is_empty() {
            let _ = tokio::fs::create_dir_all(io_path(&trash_dir)).await;
            for name in names {
                if tokio::fs::rename(
                    io_path(&covers_dir.join(&name)),
                    io_path(&trash_dir.join(&name)),
                )
                .await
                .is_ok()
                {
                    moved_orphan_covers += 1;
                }
            }
        }
    }
    meta.flush().await;
    json!({
        "report": report,
        "repaired": {
            "removedMetadata": removed_metadata,
            "fixedCoverModels": fixed_cover_models,
            "removedCoverRefs": removed_cover_refs,
            "movedOrphanCovers": moved_orphan_covers,
        },
        "backupPath": backup_path,
        "dataResetSkipped": data_reset_skipped,
    })
}

fn join_rel(root: &Path, rel: &str) -> String {
    let mut path = PathBuf::from(root);
    for seg in rel.split(['/', '\\']).filter(|s| !s.is_empty()) {
        path.push(seg);
    }
    path.to_string_lossy().into_owned()
}

async fn backup_store_file(root: &Path) -> String {
    let source = super::meta::data_file_path(root);
    if !tokio::fs::try_exists(io_path(&source))
        .await
        .unwrap_or(false)
    {
        return String::new();
    }
    let dir = root.join(DATA_DIR).join(crate::store::BACKUPS_DIR);
    if tokio::fs::create_dir_all(io_path(&dir)).await.is_err() {
        return String::new();
    }
    let stamp = timestamp_slug();
    let dest = dir.join(format!("store-health-{stamp}.json"));
    let Ok(bytes) = tokio::fs::read(io_path(&source)).await else {
        return String::new();
    };
    if atomic_write_file_async(&dest, &bytes, false).await.is_err() {
        return String::new();
    }
    // 滚动保留最近 10 份
    let mut names: Vec<String> = Vec::new();
    if let Ok(mut reader) = tokio::fs::read_dir(io_path(&dir)).await {
        while let Ok(Some(entry)) = reader.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("store-health-") {
                names.push(name);
            }
        }
    }
    names.sort();
    let remove_count = names.len().saturating_sub(MAX_HEALTH_BACKUPS);
    for name in names.into_iter().take(remove_count) {
        let _ = tokio::fs::remove_file(io_path(&dir.join(name))).await;
    }
    dest.to_string_lossy().into_owned()
}

/// 由相对路径构造绝对模型路径（测试/调用辅助）。
pub fn abs_from_rel(root: &Path, rel: &str) -> String {
    join_rel(root, rel)
}

/// 解析封面路径归属（测试辅助）。
pub fn is_managed_cover_path(root: &Path, abs: &str) -> bool {
    let covers_dir = root.join(DATA_DIR).join(COVERS_DIR);
    relative_within(Path::new(abs), &covers_dir).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn health_reports_missing_files_covers_orphans_and_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".modelvault").join("covers")).unwrap();
        let model_a = root.join("a.safetensors");
        std::fs::write(&model_a, b"content").unwrap();
        let model_b = root.join("b.safetensors");
        std::fs::write(&model_b, b"content").unwrap();
        let model_missing = root.join("gone.safetensors");
        let cover_ok = root.join(".modelvault").join("covers").join("ok.png");
        std::fs::write(
            &cover_ok,
            [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0],
        )
        .unwrap();
        let cover_orphan = root.join(".modelvault").join("covers").join("orphan.png");
        std::fs::write(
            &cover_orphan,
            [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0],
        )
        .unwrap();

        let mut store = MetaStore::new();
        store.load(Some(root.to_path_buf())).await;
        let hash = "a".repeat(64);
        store
            .set_model_meta(
                &model_a.to_string_lossy(),
                &json!({
                    "hash": hash,
                    "covers": [".modelvault/covers/ok.png", ".modelvault/covers/missing.png"],
                    "cover": ".modelvault/covers/ok.png",
                }),
            )
            .unwrap();
        store
            .set_model_meta(
                &model_missing.to_string_lossy(),
                &json!({"alias": "ghost", "hash": hash}),
            )
            .unwrap();
        store
            .set_model_meta(
                &model_b.to_string_lossy(),
                &json!({"alias": "B", "hash": hash}),
            )
            .unwrap();
        let report = collect_health(root, &store).await;
        assert_eq!(report["summary"]["missingFiles"], 1);
        assert_eq!(report["summary"]["brokenCovers"], 1);
        assert_eq!(report["summary"]["orphanCovers"], 1);
        assert_eq!(report["summary"]["duplicateHashes"], 1);

        let repaired = repair_health(root, &mut store).await;
        assert_eq!(repaired["repaired"]["removedMetadata"], 1);
        assert_eq!(repaired["repaired"]["fixedCoverModels"], 1);
        assert_eq!(repaired["repaired"]["removedCoverRefs"], 1);
        assert_eq!(repaired["repaired"]["movedOrphanCovers"], 1);
        assert!(!backup_path_empty(&repaired));
        assert!(!cover_orphan.exists());
    }

    fn backup_path_empty(value: &Value) -> bool {
        value["backupPath"].as_str().unwrap_or("").is_empty()
    }
}
