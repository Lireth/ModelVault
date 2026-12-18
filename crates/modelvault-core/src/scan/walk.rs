//! 目录遍历与扫描执行（对齐旧 `scanner/walk.js`）。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::task::JoinSet;

use crate::fs::{CancelFlag, FsError, FsResult};
use crate::paths::{io_path, relative_within};

use super::rules::{
    classify_sub_category, folder_type_of, is_excluded_scan_entry_name, is_excluded_scan_name,
    model_added_ms, type_by_filename, DISABLED_SUFFIX, MAX_SCAN_DEPTH, MODEL_EXTENSIONS,
};

const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(80);
const STAT_CONCURRENCY: usize = 64;

/// 扫描选项（对应旧 `scanModels` options）。
#[derive(Debug, Clone, Default)]
pub struct ScanOptions {
    pub exclude_dirs: Vec<String>,
    pub extensions: Vec<String>,
    pub cancel: Option<CancelFlag>,
    /// 局部扫描子树（相对根 POSIX 路径，`''` 表示根直属不递归）。
    pub sub_dirs: Option<Vec<String>>,
}

/// 扫描进度（`models:scanProgress` 载荷）。
#[derive(Debug, Clone)]
pub struct ScanProgress {
    pub dirs: usize,
    pub found: usize,
    pub current: String,
}

impl ScanProgress {
    pub fn to_json(&self) -> Value {
        json!({
            "dirs": self.dirs,
            "found": self.found,
            "current": self.current,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ScanError {
    pub dir: String,
    pub message: String,
}

impl ScanError {
    pub fn to_json(&self) -> Value {
        json!({"dir": self.dir, "message": self.message})
    }
}

/// 扫描结果（含 watcher 基线目录快照）。
#[derive(Debug, Clone, Default)]
pub struct ScanResult {
    pub models: Vec<Value>,
    pub errors: Vec<ScanError>,
    pub dir_count: usize,
    /// 本次实际读取目录的「目录绝对路径 → 排序条目名」。
    pub dir_snapshot: HashMap<String, Vec<String>>,
    /// 含被过滤条目的目录全量条目名（供 sidecar 候选剪枝）。
    pub dir_raw_names: HashMap<String, Vec<String>>,
    pub failed_dirs: Vec<String>,
}

#[derive(Debug, Clone)]
struct DirNode {
    dir: PathBuf,
    depth: usize,
    rel: String,
    descend: bool,
}

#[derive(Debug, Clone)]
struct FileEntry {
    full_path: String,
    name: String,
    rel_child: String,
    ext: String,
    disabled: bool,
}

struct StatOutcome {
    size: u64,
    mtime_ms: f64,
    ctime_ms: f64,
}

fn system_time_ms(time: SystemTime) -> f64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

fn strip_ext(name: &str, ext: &str) -> String {
    if !ext.is_empty() && name.to_lowercase().ends_with(ext) {
        let cut = name.len() - ext.len();
        name[..cut].to_string()
    } else {
        name.to_string()
    }
}

async fn is_link_like(path: &Path) -> bool {
    match tokio::fs::symlink_metadata(io_path(path)).await {
        Ok(meta) => meta.file_type().is_symlink(),
        Err(_) => false,
    }
}

/// 递归扫描模型目录（有界并发 stat + 可选进度回调 + 取消）。
pub async fn scan_models<F>(
    root: &Path,
    options: &ScanOptions,
    mut on_progress: F,
) -> FsResult<ScanResult>
where
    F: FnMut(ScanProgress),
{
    let user_exclude: HashSet<String> = options
        .exclude_dirs
        .iter()
        .map(|d| d.to_lowercase())
        .collect();
    let extensions: HashSet<String> = if options.extensions.is_empty() {
        MODEL_EXTENSIONS.iter().map(|e| e.to_lowercase()).collect()
    } else {
        options
            .extensions
            .iter()
            .map(|e| e.to_lowercase())
            .collect()
    };
    let mut result = ScanResult::default();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<DirNode> = VecDeque::new();
    let scoped = options
        .sub_dirs
        .as_ref()
        .map(|dirs| !dirs.is_empty())
        .unwrap_or(false);

    if let Some(sub_dirs) = &options.sub_dirs {
        if scoped {
            for raw in sub_dirs {
                let normalized = raw.trim();
                if normalized.is_empty() {
                    queue.push_back(DirNode {
                        dir: root.to_path_buf(),
                        depth: 0,
                        rel: String::new(),
                        descend: false,
                    });
                    continue;
                }
                let segs: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
                let depth = segs.len();
                let mut dir = root.to_path_buf();
                for seg in &segs {
                    dir.push(seg);
                }
                if depth > MAX_SCAN_DEPTH || relative_within(&dir, root).is_none() {
                    continue;
                }
                if is_link_like(&dir).await {
                    continue;
                }
                queue.push_back(DirNode {
                    dir,
                    depth,
                    rel: segs.join("/"),
                    descend: true,
                });
            }
        }
    }
    if !scoped {
        queue.push_back(DirNode {
            dir: root.to_path_buf(),
            depth: 0,
            rel: String::new(),
            descend: true,
        });
    }

    let mut last_progress_at = Instant::now() - PROGRESS_EMIT_INTERVAL;
    let mut last_progress_file = String::new();
    let cancel = options.cancel.as_ref();

    while let Some(node) = queue.pop_front() {
        if let Some(flag) = cancel {
            if flag.is_cancelled() {
                return Err(FsError::canceled("scan", Some(&node.dir)));
            }
        }
        if node.depth > MAX_SCAN_DEPTH {
            continue;
        }
        let mut reader = match tokio::fs::read_dir(io_path(&node.dir)).await {
            Ok(reader) => reader,
            Err(err) => {
                let code = err.kind();
                if scoped {
                    if code != std::io::ErrorKind::NotFound
                        && code != std::io::ErrorKind::NotADirectory
                    {
                        result.errors.push(ScanError {
                            dir: node.dir.to_string_lossy().into_owned(),
                            message: err.to_string(),
                        });
                        result.failed_dirs.push(node.rel.clone());
                    }
                } else {
                    result.errors.push(ScanError {
                        dir: node.dir.to_string_lossy().into_owned(),
                        message: err.to_string(),
                    });
                }
                continue;
            }
        };
        result.dir_count += 1;

        let mut file_entries: Vec<FileEntry> = Vec::new();
        let mut visible_names: Vec<String> = Vec::new();
        let mut skipped_names: Option<Vec<String>> = None;
        let mut entries: Vec<(String, std::fs::FileType, PathBuf)> = Vec::new();
        while let Ok(Some(entry)) = reader.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let file_type = match entry.file_type().await {
                Ok(ft) => ft,
                Err(_) => continue,
            };
            entries.push((name, file_type, entry.path()));
        }
        // 按名称排序保证输出确定性
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        for (name, file_type, path) in entries {
            if is_excluded_scan_entry_name(&name) || file_type.is_symlink() {
                skipped_names.get_or_insert_with(Vec::new).push(name);
                continue;
            }
            let rel_child = if node.rel.is_empty() {
                name.clone()
            } else {
                format!("{}/{}", node.rel, name)
            };
            if file_type.is_dir() {
                if is_excluded_scan_name(&name, &user_exclude) {
                    skipped_names.get_or_insert_with(Vec::new).push(name);
                    continue;
                }
                // Windows junction / reparse point 复核
                if is_link_like(&path).await {
                    skipped_names.get_or_insert_with(Vec::new).push(name);
                    continue;
                }
                if node.descend {
                    queue.push_back(DirNode {
                        dir: path.clone(),
                        depth: node.depth + 1,
                        rel: rel_child,
                        descend: true,
                    });
                }
                visible_names.push(name);
                continue;
            }
            visible_names.push(name.clone());
            if !file_type.is_file() {
                continue;
            }
            let lower_name = name.to_lowercase();
            if lower_name.ends_with(DISABLED_SUFFIX) {
                let stem = &name[..name.len() - DISABLED_SUFFIX.len()];
                let base_ext = Path::new(stem)
                    .extension()
                    .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                    .unwrap_or_default();
                if !extensions.contains(&base_ext) {
                    continue;
                }
                file_entries.push(FileEntry {
                    full_path: path.to_string_lossy().into_owned(),
                    name,
                    rel_child,
                    ext: base_ext,
                    disabled: true,
                });
                continue;
            }
            let ext = Path::new(&name)
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                .unwrap_or_default();
            if !extensions.contains(&ext) {
                continue;
            }
            file_entries.push(FileEntry {
                full_path: path.to_string_lossy().into_owned(),
                name,
                rel_child,
                ext,
                disabled: false,
            });
        }

        let dir_key = node.dir.to_string_lossy().into_owned();
        visible_names.sort();
        if let Some(skipped) = skipped_names {
            if !skipped.is_empty() {
                let mut raw = visible_names.clone();
                raw.extend(skipped);
                result.dir_raw_names.insert(dir_key.clone(), raw);
            }
        }
        result.dir_snapshot.insert(dir_key.clone(), visible_names);

        if file_entries.is_empty() {
            continue;
        }
        let rel_segments: Vec<String> = if node.rel.is_empty() {
            Vec::new()
        } else {
            node.rel.split('/').map(|s| s.to_string()).collect()
        };
        let lower_segments: Vec<String> = rel_segments.iter().map(|s| s.to_lowercase()).collect();
        let folder_type = if rel_segments.is_empty() {
            String::new()
        } else {
            folder_type_of(&lower_segments)
        };
        let folder_sub_category = classify_sub_category(&rel_segments);

        // 并行 stat（最多 64 并发），结果按索引回填
        let mut stats: Vec<Option<Result<StatOutcome, String>>> =
            (0..file_entries.len()).map(|_| None).collect();
        let mut join_set: JoinSet<(usize, Result<StatOutcome, String>)> = JoinSet::new();
        for (index, entry) in file_entries.iter().enumerate() {
            if let Some(flag) = cancel {
                if flag.is_cancelled() {
                    return Err(FsError::canceled("scan", Some(Path::new(&entry.full_path))));
                }
            }
            if join_set.len() >= STAT_CONCURRENCY {
                if let Some(joined) = join_set.join_next().await {
                    if let Ok((idx, outcome)) = joined {
                        stats[idx] = Some(outcome);
                    }
                }
            }
            let full_path = entry.full_path.clone();
            join_set.spawn(async move {
                let outcome = match tokio::fs::metadata(io_path(Path::new(&full_path))).await {
                    Ok(meta) => {
                        let mtime_ms = meta.modified().map(system_time_ms).unwrap_or(0.0);
                        let created_ms = meta.created().map(system_time_ms).unwrap_or(0.0);
                        let ctime_ms = model_added_ms(created_ms, mtime_ms);
                        Ok(StatOutcome {
                            size: meta.len(),
                            mtime_ms,
                            ctime_ms,
                        })
                    }
                    Err(err) => Err(err.to_string()),
                };
                (index, outcome)
            });
        }
        while let Some(joined) = join_set.join_next().await {
            if let Ok((idx, outcome)) = joined {
                stats[idx] = Some(outcome);
            }
        }
        for (index, entry) in file_entries.iter().enumerate() {
            let Some(outcome) = stats[index].take() else {
                continue;
            };
            let stat = match outcome {
                Ok(stat) => stat,
                Err(message) => {
                    result.errors.push(ScanError {
                        dir: entry.full_path.clone(),
                        message,
                    });
                    continue;
                }
            };
            if seen_ids.contains(&entry.full_path) {
                continue;
            }
            seen_ids.insert(entry.full_path.clone());
            let model_type = if folder_type.is_empty() {
                type_by_filename(&entry.name)
            } else {
                folder_type.clone()
            };
            let cleaned = if entry.disabled {
                let cut = entry.name.len() - DISABLED_SUFFIX.len();
                entry.name[..cut].to_string()
            } else {
                entry.name.clone()
            };
            let model_name = strip_ext(&cleaned, &entry.ext);
            result.models.push(json!({
                "id": entry.full_path,
                "name": model_name,
                "ext": entry.ext,
                "disabled": entry.disabled,
                "type": model_type,
                "folderSubCategory": folder_sub_category,
                "relDir": node.rel,
                "size": stat.size,
                "mtimeMs": stat.mtime_ms,
                "ctimeMs": stat.ctime_ms,
            }));
            last_progress_file = entry.rel_child.clone();
            if last_progress_at.elapsed() >= PROGRESS_EMIT_INTERVAL {
                last_progress_at = Instant::now();
                on_progress(ScanProgress {
                    dirs: result.dir_count,
                    found: result.models.len(),
                    current: last_progress_file.clone(),
                });
            }
        }
    }

    if !result.models.is_empty() {
        on_progress(ScanProgress {
            dirs: result.dir_count,
            found: result.models.len(),
            current: last_progress_file,
        });
    }
    if let Some(flag) = cancel {
        if flag.is_cancelled() {
            return Err(FsError::canceled("scan", Some(root)));
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn write_file(path: &Path, size: usize) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, vec![0u8; size]).unwrap();
    }

    #[tokio::test]
    async fn scans_models_classifies_disabled_and_skips_excluded() {
        let dir = temp_root();
        let root = dir.path();
        write_file(&root.join("LoRA").join("角色").join("a.safetensors"), 10);
        write_file(&root.join("LoRA").join("b.ckpt.disabled"), 20);
        write_file(&root.join("checkpoints").join("flux-dev.safetensors"), 30);
        write_file(&root.join("misc").join("note.txt"), 5);
        write_file(&root.join(".hidden").join("c.safetensors"), 5);
        write_file(&root.join("node_modules").join("d.safetensors"), 5);
        write_file(&root.join("excluded-dir").join("e.safetensors"), 5);

        let options = ScanOptions {
            exclude_dirs: vec!["excluded-dir".to_string()],
            extensions: Vec::new(),
            cancel: None,
            sub_dirs: None,
        };
        let mut progress = 0usize;
        let result = scan_models(root, &options, |_| progress += 1)
            .await
            .unwrap();
        assert_eq!(result.models.len(), 3);
        assert!(progress > 0);
        let a = result.models.iter().find(|m| m["name"] == "a").expect("a");
        assert_eq!(a["type"], "lora");
        assert_eq!(a["folderSubCategory"], "role");
        assert_eq!(a["relDir"], "LoRA/角色");
        assert_eq!(a["disabled"], false);
        let b = result.models.iter().find(|m| m["name"] == "b").expect("b");
        assert_eq!(b["disabled"], true);
        assert_eq!(b["ext"], ".ckpt");
        assert_eq!(b["relDir"], "LoRA");
        let flux = result
            .models
            .iter()
            .find(|m| m["name"] == "flux-dev")
            .expect("flux");
        assert_eq!(flux["type"], "checkpoint");
        assert!(result
            .dir_snapshot
            .contains_key(&root.to_string_lossy().into_owned()));
    }

    #[tokio::test]
    async fn partial_scan_scopes_to_subdirs_and_reports_failed_dirs() {
        let dir = temp_root();
        let root = dir.path();
        write_file(&root.join("LoRA").join("a.safetensors"), 10);
        write_file(&root.join("LoRA").join("sub").join("b.safetensors"), 10);
        write_file(&root.join("Other").join("c.safetensors"), 10);

        let options = ScanOptions {
            exclude_dirs: Vec::new(),
            extensions: Vec::new(),
            cancel: None,
            sub_dirs: Some(vec!["LoRA".to_string()]),
        };
        let result = scan_models(root, &options, |_| {}).await.unwrap();
        assert_eq!(result.models.len(), 2);
        assert_eq!(result.failed_dirs.len(), 0);

        // 根直属子树 '' 不递归
        let options = ScanOptions {
            sub_dirs: Some(vec![String::new()]),
            ..ScanOptions::default()
        };
        let result = scan_models(root, &options, |_| {}).await.unwrap();
        assert_eq!(result.models.len(), 0);
    }

    #[tokio::test]
    async fn cancellations_abort_scan() {
        let dir = temp_root();
        let root = dir.path();
        write_file(&root.join("a.safetensors"), 10);
        let flag = CancelFlag::new();
        flag.cancel();
        let options = ScanOptions {
            cancel: Some(flag),
            ..ScanOptions::default()
        };
        let err = scan_models(root, &options, |_| {}).await.unwrap_err();
        assert_eq!(err.kind, crate::fs::FsErrorKind::Canceled);
    }
}
