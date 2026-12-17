//! 应用设置双层文件读写（基础迁移）。
//!
//! 与 Electron 版本保持完全相同的位置与格式：
//! - 引导层：`%APPDATA%\modelvault\settings.json`（仅引导字段）
//! - 库层：`<root>\.modelvault\settings.json`（其余库设置）
//! - 合并视图：`{ ...library, ...bootstrap }`（引导层覆盖库层）
//!
//! 当前为基础实现：保留原始 JSON 字段、按引导键分层落盘、原子写。
//! 完整规范化（默认值/枚举/损坏恢复/写盘重试）将在设置服务迁移阶段补齐。

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::fs::{atomic_write_file_async, FsError, FsResult, WriteOptions};
use crate::paths::user_data_dir;

use super::BOOTSTRAP_SETTING_KEYS;

/// 简单文件读写设置服务。
#[derive(Debug, Clone, Copy, Default)]
pub struct SettingsService;

impl SettingsService {
    /// 读取用户数据目录下的合并设置视图（引导层 + 激活库层）。
    pub async fn load_merged() -> FsResult<Value> {
        Self::load_merged_at(&user_data_dir()).await
    }

    /// 指定用户数据目录读取（便于测试与冒烟隔离）。
    pub async fn load_merged_at(user_data: &Path) -> FsResult<Value> {
        let bootstrap = read_json_object(&user_data.join("settings.json")).await?;
        let folder = bootstrap
            .get("modelsFolder")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let library = if folder.is_empty() {
            Map::new()
        } else {
            read_json_object(&library_settings_path(Path::new(&folder))).await?
        };
        Ok(merge_layers(library, bootstrap))
    }

    /// 保存设置增量（按引导键/库键分层写入），返回合并后的设置视图。
    pub async fn update(patch: &Map<String, Value>) -> FsResult<Value> {
        Self::update_at(&user_data_dir(), patch).await
    }

    /// 指定用户数据目录写入（便于测试）。
    pub async fn update_at(user_data: &Path, patch: &Map<String, Value>) -> FsResult<Value> {
        let bootstrap_path = user_data.join("settings.json");
        let mut bootstrap = read_json_object(&bootstrap_path).await?;
        let mut library_patch: Map<String, Value> = Map::new();
        let mut bootstrap_changed = false;
        for (key, value) in patch {
            if BOOTSTRAP_SETTING_KEYS.contains(&key.as_str()) {
                if bootstrap.get(key) != Some(value) {
                    bootstrap.insert(key.clone(), value.clone());
                    bootstrap_changed = true;
                }
            } else {
                library_patch.insert(key.clone(), value.clone());
            }
        }
        if bootstrap_changed || !bootstrap.is_empty() && !bootstrap_path.exists() {
            let text =
                serde_json::to_vec_pretty(&Value::Object(bootstrap.clone())).map_err(|err| {
                    FsError::new(
                        crate::fs::FsErrorKind::InvalidInput,
                        "settings_serialize",
                        Some(&bootstrap_path),
                        format!("设置序列化失败: {err}"),
                    )
                })?;
            atomic_write_file_async(&bootstrap_path, &text, true).await?;
        }

        let folder = bootstrap
            .get("modelsFolder")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut library = if folder.is_empty() {
            Map::new()
        } else {
            read_json_object(&library_settings_path(Path::new(&folder))).await?
        };
        let library_changed = !library_patch.is_empty();
        for (key, value) in &library_patch {
            library.insert(key.clone(), value.clone());
        }
        // 无激活根（或根目录暂不可用）时仅内存生效，不通过 mkdir 重建离线目录树
        let folder_path = Path::new(&folder);
        let root_available = !folder.is_empty() && is_dir(folder_path).await;
        if library_changed && root_available {
            let target = library_settings_path(folder_path);
            let text =
                serde_json::to_vec_pretty(&Value::Object(library.clone())).map_err(|err| {
                    FsError::new(
                        crate::fs::FsErrorKind::InvalidInput,
                        "settings_serialize",
                        Some(&target),
                        format!("库设置序列化失败: {err}"),
                    )
                })?;
            let options = WriteOptions {
                atomic: true,
                create_dirs: true,
            };
            crate::fs::FileSystemService::new()
                .write_bytes(&target, &text, &options)
                .await?;
        }
        Ok(merge_layers(library, bootstrap))
    }
}

fn library_settings_path(root: &Path) -> PathBuf {
    root.join(crate::store::DATA_DIR)
        .join(crate::store::LIB_SETTINGS_FILE)
}

fn merge_layers(library: Map<String, Value>, bootstrap: Map<String, Value>) -> Value {
    let mut merged = library;
    for (key, value) in bootstrap {
        merged.insert(key, value);
    }
    Value::Object(merged)
}

async fn read_json_object(path: &Path) -> FsResult<Map<String, Value>> {
    match tokio::fs::read(&crate::paths::io_path(path)).await {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes).map_err(|err| {
                FsError::new(
                    crate::fs::FsErrorKind::InvalidInput,
                    "settings_parse",
                    Some(path),
                    format!("设置文件不是有效 JSON: {err}"),
                )
            })?;
            match value {
                Value::Object(map) => Ok(map),
                _ => Err(FsError::new(
                    crate::fs::FsErrorKind::InvalidInput,
                    "settings_parse",
                    Some(path),
                    "设置文件根节点不是 JSON 对象".to_string(),
                )),
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(err) => Err(FsError::from_io("settings_read", Some(path), &err)),
    }
}

async fn is_dir(path: &Path) -> bool {
    tokio::fs::metadata(crate::paths::io_path(path))
        .await
        .map(|meta| meta.is_dir())
        .unwrap_or(false)
}

/// 汇总模型库路径列表（用于 `models:loadStore` 的 rootStatuses）。
pub fn registered_folders(settings: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(list) = settings.get("modelsFolders").and_then(|v| v.as_array()) {
        for item in list {
            if let Some(text) = item.as_str() {
                if !text.is_empty() {
                    out.push(text.to_string());
                }
            }
        }
    }
    let active = settings
        .get("modelsFolder")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !active.is_empty() && !out.iter().any(|f| f.eq_ignore_ascii_case(active)) {
        out.push(active.to_string());
    }
    out
}

/// 读取当前库本地索引快照（基础版本，不含增量日志回放/元数据覆盖）。
pub async fn read_index_snapshot(root: &Path) -> FsResult<Option<Value>> {
    if root.as_os_str().is_empty() {
        return Ok(None);
    }
    let index_file = root
        .join(crate::store::DATA_DIR)
        .join(crate::store::INDEX_FILE);
    let bytes = match tokio::fs::read(crate::paths::io_path(&index_file)).await {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(FsError::from_io("read_index", Some(&index_file), &err)),
    };
    if bytes.len() > 64 * 1024 * 1024 {
        return Ok(None);
    }
    let parsed: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return Ok(None),
    };
    let version_ok = parsed.get("version").and_then(|v| v.as_u64()) == Some(1);
    let root_ok = parsed
        .get("root")
        .and_then(|v| v.as_str())
        .map(|r| r.eq_ignore_ascii_case(&root.to_string_lossy()))
        .unwrap_or(false);
    let models = parsed.get("models").and_then(|v| v.as_array()).cloned();
    let Some(models) = models else {
        return Ok(None);
    };
    if !version_ok || !root_ok {
        return Ok(None);
    }
    let saved_at = parsed
        .get("savedAt")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let duration_ms = parsed
        .get("durationMs")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    Ok(Some(serde_json::json!({
        "root": root.to_string_lossy(),
        "models": models,
        "savedAt": saved_at,
        "durationMs": duration_ms,
    })))
}

/// 生成模型库存在性快照（`rootStatuses`）。
pub async fn collect_root_statuses(folders: &[String]) -> Vec<Value> {
    let mut statuses = Vec::with_capacity(folders.len());
    for folder in folders {
        let exists = is_dir(Path::new(folder)).await;
        statuses.push(serde_json::json!({
            "folder": folder,
            "exists": exists,
        }));
    }
    statuses
}
