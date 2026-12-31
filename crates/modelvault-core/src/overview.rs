//! 跨库存储总览（对齐旧 `services/library-overview.js`）。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::paths::io_path;
use crate::scan::index::read_library_index;
use crate::store::{to_rel_key, DATA_DIR, DATA_FILE};

const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const STALE_INDEX_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn library_name(root: &str) -> String {
    Path::new(root)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| root.to_string())
}

pub fn normalize_library_roots(roots: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for root in roots {
        let trimmed = root.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn relative_path_of(root: &str, abs_path: &str, fallback: &str) -> String {
    match to_rel_key(Path::new(root), abs_path) {
        Some(rel) => rel,
        None => {
            if !fallback.is_empty() {
                fallback.to_string()
            } else {
                Path::new(abs_path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| abs_path.to_string())
            }
        }
    }
}

async fn read_store_entries(root: &str) -> Option<(Vec<Value>, f64)> {
    let file = Path::new(root).join(DATA_DIR).join(DATA_FILE);
    let meta = tokio::fs::metadata(io_path(&file)).await.ok()?;
    if !meta.is_file() || meta.len() > MAX_SOURCE_BYTES {
        return None;
    }
    let bytes = tokio::fs::read(io_path(&file)).await.ok()?;
    let parsed: Value = serde_json::from_slice(&bytes).ok()?;
    let models = parsed.get("models")?.as_object()?;
    let saved_at = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0);
    let mut entries = Vec::new();
    let root_norm = root.to_lowercase();
    for (rel_key, meta_value) in models {
        if rel_key.is_empty()
            || Path::new(rel_key).is_absolute()
            || rel_key.contains('\\')
            || rel_key.split('/').any(|seg| seg == "..")
        {
            continue;
        }
        let mut abs = Path::new(root).to_path_buf();
        for seg in rel_key.split('/').filter(|s| !s.is_empty()) {
            abs.push(seg);
        }
        let abs_text = abs.to_string_lossy().into_owned();
        if !abs_text.to_lowercase().starts_with(&root_norm) {
            continue;
        }
        let hash = meta_value
            .get("hash")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let name = rel_key.rsplit('/').next().unwrap_or(rel_key).to_string();
        entries.push(json!({
            "absPath": abs_text,
            "relPath": rel_key.replace('\\', "/"),
            "name": name,
            "size": 0,
            "hash": hash,
        }));
    }
    Some((entries, saved_at))
}

struct LibInput {
    root: String,
    name: String,
    exists: bool,
    source: &'static str,
    saved_at: f64,
    models: Vec<Value>,
}

/// 纯函数聚合（对齐 `buildLibraryOverview`）。
pub fn build_library_overview(
    libraries: Vec<(String, String, bool, String, f64, Vec<Value>)>,
    now: f64,
) -> Value {
    let libs: Vec<LibInput> = libraries
        .into_iter()
        .map(|(root, name, exists, source, saved_at, models)| {
            let source_static = match source.as_str() {
                "index" => "index",
                "store" => "store",
                _ => "none",
            };
            LibInput {
                root,
                name: if name.is_empty() { String::new() } else { name },
                exists,
                source: source_static,
                saved_at,
                models,
            }
        })
        .map(|mut lib| {
            if lib.name.is_empty() {
                lib.name = library_name(&lib.root);
            }
            lib
        })
        .collect();

    // 按 hash 聚合
    struct Group {
        hash: String,
        members: Vec<Value>,
    }
    let mut by_hash: Vec<Group> = Vec::new();
    let mut hash_index: HashMap<String, usize> = HashMap::new();
    for lib in &libs {
        let root_key = lib.root.to_lowercase();
        let mut seen: HashSet<String> = HashSet::new();
        for model in &lib.models {
            let hash = model.get("hash").and_then(|v| v.as_str()).unwrap_or("");
            if hash.is_empty() {
                continue;
            }
            let abs_path = model.get("absPath").and_then(|v| v.as_str()).unwrap_or("");
            if !seen.insert(abs_path.to_string()) {
                continue;
            }
            let idx = match hash_index.get(hash) {
                Some(idx) => *idx,
                None => {
                    hash_index.insert(hash.to_string(), by_hash.len());
                    by_hash.push(Group {
                        hash: hash.to_string(),
                        members: Vec::new(),
                    });
                    by_hash.len() - 1
                }
            };
            by_hash[idx].members.push(json!({
                "root": lib.root,
                "rootKey": root_key,
                "library": lib.name,
                "absPath": abs_path,
                "relPath": model.get("relPath").cloned().unwrap_or(json!("")),
                "name": model.get("name").cloned().unwrap_or(json!("")),
                "size": model.get("size").cloned().unwrap_or(json!(0)),
            }));
        }
    }

    let mut groups: Vec<Value> = Vec::new();
    for group in by_hash {
        if group.members.len() < 2 {
            continue;
        }
        let roots: HashSet<String> = group
            .members
            .iter()
            .filter_map(|m| {
                m.get("rootKey")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .collect();
        let size = group
            .members
            .iter()
            .find_map(|m| m.get("size").and_then(|v| v.as_f64()).filter(|n| *n > 0.0))
            .unwrap_or(0.0);
        let copies = group.members.len();
        groups.push(json!({
            "hash": group.hash,
            "sizeBytes": size,
            "sizeKnown": size > 0.0,
            "copies": copies,
            "libraries": roots.len(),
            "redundantCopies": copies - 1,
            "wastedBytes": size * (copies - 1) as f64,
            "members": group.members,
        }));
    }

    let mut local_group_count: HashMap<String, usize> = HashMap::new();
    for group in &groups {
        let mut counts: HashMap<String, usize> = HashMap::new();
        if let Some(members) = group.get("members").and_then(|v| v.as_array()) {
            for member in members {
                if let Some(key) = member.get("rootKey").and_then(|v| v.as_str()) {
                    *counts.entry(key.to_string()).or_insert(0) += 1;
                }
            }
        }
        for (key, count) in counts {
            if count > 1 {
                *local_group_count.entry(key).or_insert(0) += 1;
            }
        }
    }

    let mut per_library: Vec<Value> = Vec::new();
    for lib in &libs {
        let key = lib.root.to_lowercase();
        let mut total_bytes = 0.0f64;
        let mut size_known_models = 0usize;
        let mut hashed_models = 0usize;
        for model in &lib.models {
            let size = model.get("size").and_then(|v| v.as_f64()).unwrap_or(0.0);
            if size > 0.0 {
                total_bytes += size;
                size_known_models += 1;
            }
            if model
                .get("hash")
                .and_then(|v| v.as_str())
                .map(|h| !h.is_empty())
                .unwrap_or(false)
            {
                hashed_models += 1;
            }
        }
        let stale =
            lib.source == "index" && lib.saved_at > 0.0 && now - lib.saved_at > STALE_INDEX_MS;
        per_library.push(json!({
            "root": lib.root,
            "name": lib.name,
            "exists": lib.exists,
            "source": lib.source,
            "savedAt": lib.saved_at,
            "staleIndex": stale,
            "models": lib.models.len(),
            "sizeKnownModels": size_known_models,
            "totalBytes": total_bytes,
            "hashedModels": hashed_models,
            "localDuplicateGroups": local_group_count.get(&key).copied().unwrap_or(0),
        }));
    }
    per_library.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });

    let mut cross_groups: Vec<Value> = groups
        .iter()
        .filter(|g| g["libraries"].as_u64().unwrap_or(0) > 1)
        .cloned()
        .collect();
    cross_groups.sort_by(|a, b| {
        let wasted_a = a["wastedBytes"].as_f64().unwrap_or(0.0);
        let wasted_b = b["wastedBytes"].as_f64().unwrap_or(0.0);
        wasted_b
            .partial_cmp(&wasted_a)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                b["copies"]
                    .as_u64()
                    .unwrap_or(0)
                    .cmp(&a["copies"].as_u64().unwrap_or(0)),
            )
            .then(
                a["hash"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["hash"].as_str().unwrap_or("")),
            )
    });

    let redundant_copies: u64 = cross_groups
        .iter()
        .map(|g| g["redundantCopies"].as_u64().unwrap_or(0))
        .sum();
    let wasted_bytes: f64 = cross_groups
        .iter()
        .map(|g| g["wastedBytes"].as_f64().unwrap_or(0.0))
        .sum();
    let unknown_size_groups = cross_groups
        .iter()
        .filter(|g| g["sizeKnown"].as_bool() != Some(true))
        .count();

    let totals = json!({
        "libraries": per_library.len(),
        "availableLibraries": per_library.iter().filter(|lib| lib["source"].as_str() != Some("none")).count(),
        "models": per_library.iter().map(|lib| lib["models"].as_u64().unwrap_or(0)).sum::<u64>(),
        "knownBytes": per_library.iter().map(|lib| lib["totalBytes"].as_f64().unwrap_or(0.0)).sum::<f64>(),
        "hashedModels": per_library.iter().map(|lib| lib["hashedModels"].as_u64().unwrap_or(0)).sum::<u64>(),
        "crossGroups": cross_groups.len(),
        "redundantCopies": redundant_copies,
        "wastedBytes": wasted_bytes,
        "unknownSizeGroups": unknown_size_groups,
    });
    json!({
        "generatedAt": now,
        "totals": totals,
        "libraries": per_library,
        "crossLibraryGroups": cross_groups,
    })
}

/// 收集全部库并生成跨库总览（IPC 入口 `models:crossLibraryOverview`）。
pub async fn collect_library_overview(settings: &Value, active_root: Option<&str>) -> Value {
    let mut roots: Vec<String> = settings
        .get("modelsFolders")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if let Some(active) = active_root {
        if !active.is_empty() {
            roots.push(active.to_string());
        }
    }
    let roots = normalize_library_roots(&roots);
    let mut warnings: Vec<String> = Vec::new();
    let mut libraries: Vec<(String, String, bool, String, f64, Vec<Value>)> = Vec::new();
    for root in &roots {
        let root_path = Path::new(root);
        let exists = tokio::fs::metadata(io_path(root_path))
            .await
            .map(|m| m.is_dir())
            .unwrap_or(false);
        let mut models: Vec<Value> = Vec::new();
        let mut source = "none".to_string();
        let mut saved_at = 0.0f64;
        if !exists {
            warnings.push(format!("库目录不可访问，已跳过统计：{root}"));
        } else {
            match read_library_index(root_path).await {
                Ok(Some(index)) => {
                    let index_models: Vec<Value> = index
                        .get("models")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|record| {
                            let id = record.get("id").and_then(|v| v.as_str())?;
                            Some(json!({
                                "absPath": id,
                                "relPath": relative_path_of(root, id, record.get("name").and_then(|v| v.as_str()).unwrap_or("")),
                                "name": record.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                                "size": record.get("size").and_then(|v| v.as_f64()).unwrap_or(0.0),
                                "hash": record.get("hash").and_then(|v| v.as_str()).unwrap_or(""),
                            }))
                        })
                        .collect();
                    models = index_models;
                    source = "index".to_string();
                    saved_at = index.get("savedAt").and_then(|v| v.as_f64()).unwrap_or(0.0);
                }
                _ => {
                    if let Some((entries, ts)) = read_store_entries(root).await {
                        models = entries;
                        source = "store".to_string();
                        saved_at = ts;
                    }
                    if source == "store" {
                        warnings.push(format!(
                            "未找到本地索引，已使用元数据统计（容量未知）：{root}"
                        ));
                    } else {
                        warnings.push(format!("库内缺少本地索引与元数据，无法统计：{root}"));
                    }
                }
            }
        }
        libraries.push((
            root.clone(),
            library_name(root),
            exists,
            source,
            saved_at,
            models,
        ));
    }
    let overview = build_library_overview(libraries, now_ms());
    let stale: Vec<String> = overview["libraries"]
        .as_array()
        .map(|libs| {
            libs.iter()
                .filter(|lib| lib["staleIndex"].as_bool() == Some(true))
                .filter_map(|lib| lib["name"].as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if !stale.is_empty() {
        warnings.push(format!(
            "以下库的本地索引超过 7 天未更新，结果可能滞后：{}",
            stale.join("、")
        ));
    }
    if overview["totals"]["unknownSizeGroups"]
        .as_u64()
        .unwrap_or(0)
        > 0
    {
        warnings
            .push("部分跨库重复组的容量未知（元数据来源不含文件大小），仅统计副本数量".to_string());
    }
    if overview["totals"]["crossGroups"].as_u64().unwrap_or(0) == 0 && !roots.is_empty() {
        warnings.push("未发现跨库重复模型；库内重复请使用当前库的「重复」筛选".to_string());
    }
    json!({"overview": overview, "warnings": warnings})
}

/// 供测试/内部使用的空模型 Map 类型别名保持模块完整。
pub type OverviewMap = Map<String, Value>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_overview_groups_cross_library_duplicates() {
        let libs = vec![
            (
                "D:\\lib-a".to_string(),
                "lib-a".to_string(),
                true,
                "index".to_string(),
                1000.0,
                vec![
                    json!({"absPath": "D:\\lib-a\\a.safetensors", "relPath": "a.safetensors", "name": "a", "size": 10, "hash": "h1"}),
                ],
            ),
            (
                "E:\\lib-b".to_string(),
                "lib-b".to_string(),
                true,
                "index".to_string(),
                1000.0,
                vec![
                    json!({"absPath": "E:\\lib-b\\a.safetensors", "relPath": "a.safetensors", "name": "a", "size": 10, "hash": "h1"}),
                ],
            ),
        ];
        let overview = build_library_overview(libs, 1000.0);
        assert_eq!(overview["totals"]["crossGroups"], 1);
        assert_eq!(overview["totals"]["redundantCopies"], 1);
        assert_eq!(overview["totals"]["wastedBytes"], 10.0);
        assert_eq!(overview["totals"]["models"], 2);
        let group = &overview["crossLibraryGroups"][0];
        assert_eq!(group["libraries"], 2);
        assert_eq!(group["members"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn collects_overview_falls_back_to_store_when_index_missing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".modelvault")).unwrap();
        std::fs::write(
            root.join(".modelvault").join("store.json"),
            serde_json::to_vec(&json!({
                "version": 1,
                "models": { "a.safetensors": { "hash": "abc", "alias": "A" } }
            }))
            .unwrap(),
        )
        .unwrap();
        let settings = json!({"modelsFolders": [root.to_string_lossy()]});
        let result = collect_library_overview(&settings, None).await;
        assert_eq!(result["overview"]["libraries"][0]["source"], "store");
        assert_eq!(result["overview"]["libraries"][0]["models"], 1);
        assert_eq!(result["overview"]["libraries"][0]["hashedModels"], 1);
        assert!(!result["warnings"].as_array().unwrap().is_empty());
    }
}
