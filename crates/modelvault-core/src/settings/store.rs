//! 应用设置双层文件读写（对齐旧 `store-settings.js` / `store-settings-persist.js`）。
//!
//! - 引导层：`%APPDATA%\modelvault\settings.json`（仅引导字段：库根/库列表/代理/工具目录）；
//! - 库层：`<root>\.modelvault\settings.json`（其余库设置，随模型库移动）；
//! - 合并视图：`{ ...library, ...bootstrap }`（引导层覆盖库层）。
//!
//! 包含完整规范化、旧版内嵌设置迁移、损坏文件滚动备份（`.bak-<时间戳>`）、
//! 离线库根保护（不重建目录树）与库设置首次初始化落盘。

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::fs::utils::preserve_corrupted_file;
use crate::fs::{
    atomic_write_file_async, FileSystemService, FsError, FsErrorKind, FsResult, WriteOptions,
};
use crate::paths::{io_path, user_data_dir};

use super::normalize::{
    default_bootstrap_settings, default_library_settings, normalize_bootstrap_settings,
    normalize_library_settings, normalize_settings,
};
use super::BOOTSTRAP_SETTING_KEYS;

/// 应用设置服务（无状态，按调用传入用户数据目录/库根便于测试）。
#[derive(Debug, Clone, Copy, Default)]
pub struct SettingsService;

impl SettingsService {
    /// 读取用户数据目录下的合并设置视图。
    pub async fn load_merged() -> FsResult<Value> {
        Self::load_merged_at(&user_data_dir()).await
    }

    /// 指定用户数据目录读取（旧版迁移/损坏恢复/库初始化完整语义）。
    pub async fn load_merged_at(user_data: &Path) -> FsResult<Value> {
        let bootstrap_path = user_data.join(crate::paths::SETTINGS_FILE);
        let mut raw_global: Option<Map<String, Value>> = None;
        let mut global_corrupt = false;
        match read_json_object(&bootstrap_path).await {
            Ok(Some(map)) => raw_global = Some(map),
            Ok(None) => {}
            Err(err) => {
                if err.kind == FsErrorKind::InvalidInput {
                    global_corrupt = true;
                    let _ = preserve_corrupted_file(&bootstrap_path, 3).await;
                    eprintln!("[ModelVault] 应用设置文件损坏，已备份后重置");
                } else {
                    eprintln!("[ModelVault] 应用设置暂不可读（文件保留）: {}", err.message);
                }
            }
        }
        if raw_global.is_none() && !global_corrupt {
            // 旧版全局 store.json 内嵌 settings 迁移（读取指定 userData 目录，
            // 而不是固定全局路径，保证测试/自定义数据目录与生产语义一致）
            let legacy_path = user_data.join(crate::paths::LEGACY_STORE_FILE);
            if let Ok(Some(legacy)) = read_json_object(&legacy_path).await {
                if let Some(settings) = legacy.get("settings").and_then(|v| v.as_object()) {
                    if settings
                        .get("modelsFolder")
                        .and_then(|v| v.as_str())
                        .map(|s| !s.is_empty())
                        .unwrap_or(false)
                    {
                        raw_global = Some(settings.clone());
                    }
                }
            }
        }
        let raw_global_value = raw_global
            .as_ref()
            .map(|map| Value::Object(map.clone()))
            .unwrap_or(Value::Null);
        let bootstrap = normalize_bootstrap_settings(&raw_global_value);
        let folder = bootstrap
            .get("modelsFolder")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let library = if !folder.is_empty() {
            let seeded = raw_global.as_ref().map(|map| {
                let mut seed = map.clone();
                for key in BOOTSTRAP_SETTING_KEYS {
                    seed.remove(*key);
                }
                seed
            });
            load_library_settings(Path::new(&folder), seeded.as_ref()).await?
        } else {
            default_library_settings()
        };

        // 旧版布局收尾：库文件已生成后，将全局文件精简为仅引导字段
        if let Some(raw) = &raw_global {
            let has_legacy = raw
                .keys()
                .any(|key| !BOOTSTRAP_SETTING_KEYS.contains(&key.as_str()));
            if has_legacy && !folder.is_empty() {
                let lib_file = library_settings_path(Path::new(&folder));
                let lib_exists = tokio::fs::try_exists(io_path(&lib_file))
                    .await
                    .unwrap_or(false);
                if lib_exists {
                    let text = serde_json::to_vec_pretty(&Value::Object(bootstrap.clone()))
                        .map_err(serialize_error(&bootstrap_path))?;
                    let _ = atomic_write_file_async(&bootstrap_path, &text, true).await;
                }
            }
        }
        Ok(merge_layers(library, bootstrap))
    }

    /// 保存设置增量（规范化 → 分层判定 → 原子写入），返回合并后的设置视图。
    pub async fn update(patch: &Map<String, Value>) -> FsResult<Value> {
        Self::update_at(&user_data_dir(), patch).await
    }

    /// 指定用户数据目录写入（便于测试）。
    pub async fn update_at(user_data: &Path, patch: &Map<String, Value>) -> FsResult<Value> {
        let current = Self::load_merged_at(user_data).await?;
        let mut merged_input = current.clone();
        if let Some(obj) = merged_input.as_object_mut() {
            for (key, value) in patch {
                obj.insert(key.clone(), value.clone());
            }
        }
        let next = normalize_settings(&merged_input);
        let next_bootstrap = normalize_bootstrap_settings(&Value::Object(next.clone()));
        let next_library = normalize_library_settings(&Value::Object(next.clone()));
        let bootstrap_path = user_data.join(crate::paths::SETTINGS_FILE);

        // 引导层：仅当规范化结果与磁盘不同（或文件缺失）时写入
        let existing_bootstrap = read_json_object(&bootstrap_path)
            .await?
            .map(|map| normalize_bootstrap_settings(&Value::Object(map)))
            .unwrap_or_else(|| default_bootstrap_settings());
        let touches_bootstrap = patch
            .keys()
            .any(|key| BOOTSTRAP_SETTING_KEYS.contains(&key.as_str()));
        let bootstrap_changed = touches_bootstrap && next_bootstrap != existing_bootstrap;
        let file_missing = !tokio::fs::try_exists(io_path(&bootstrap_path))
            .await
            .unwrap_or(false);
        if bootstrap_changed || (file_missing && !next_bootstrap.is_empty()) {
            let text = serde_json::to_vec_pretty(&Value::Object(next_bootstrap.clone()))
                .map_err(serialize_error(&bootstrap_path))?;
            atomic_write_file_async(&bootstrap_path, &text, true).await?;
        }

        // 库层：目标为下一步的激活库；离线目录仅内存生效（不重建目录树）
        let folder = next_bootstrap
            .get("modelsFolder")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !folder.is_empty() && is_dir(Path::new(&folder)).await {
            let target = library_settings_path(Path::new(&folder));
            let existing_library = match read_json_object(&target).await? {
                Some(map) => normalize_library_settings(&Value::Object(map)),
                None => default_library_settings(),
            };
            let touches_library = patch
                .keys()
                .any(|key| !BOOTSTRAP_SETTING_KEYS.contains(&key.as_str()));
            let _ = existing_library;
            if touches_library {
                let text = serde_json::to_vec_pretty(&Value::Object(next_library.clone()))
                    .map_err(serialize_error(&target))?;
                let options = WriteOptions {
                    atomic: true,
                    create_dirs: true,
                };
                FileSystemService::new()
                    .write_bytes(&target, &text, &options)
                    .await?;
            }
        }
        // 返回基于本次合并结果（离线库/无激活库同样返回内存规范化视图）
        let mut result = next_library;
        for (key, value) in next_bootstrap {
            result.insert(key, value);
        }
        Ok(Value::Object(result))
    }

    /// 保存库设置到指定根目录（备份导入设置路径）；剔除引导字段。
    pub async fn save_library_settings(root: &Path, raw: &Value) -> FsResult<Value> {
        let normalized = normalize_library_settings(raw);
        let target = library_settings_path(root);
        let text = serde_json::to_vec_pretty(&Value::Object(normalized.clone()))
            .map_err(serialize_error(&target))?;
        let options = WriteOptions {
            atomic: true,
            create_dirs: true,
        };
        FileSystemService::new()
            .write_bytes(&target, &text, &options)
            .await?;
        Ok(Value::Object(normalized))
    }

    /// 读取指定库的规范化库设置（不写盘；不存在返回默认值）。
    pub async fn read_library_settings(root: &Path) -> FsResult<Value> {
        Ok(Value::Object(
            match read_json_object(&library_settings_path(root)).await? {
                Some(map) => normalize_library_settings(&Value::Object(map)),
                None => default_library_settings(),
            },
        ))
    }
}

/// 加载单个库的设置文件：不存在时以种子/默认值初始化并在根可用时落盘；
/// 损坏时滚动备份后重置；I/O 不可读（非损坏）时保留磁盘文件并返回默认值。
async fn load_library_settings(
    root: &Path,
    seed: Option<&Map<String, Value>>,
) -> FsResult<Map<String, Value>> {
    let file = library_settings_path(root);
    match tokio::fs::read(io_path(&file)).await {
        Ok(bytes) => {
            let parsed: Result<Value, _> = serde_json::from_slice(&bytes);
            match parsed {
                Ok(Value::Object(map)) => Ok(normalize_library_settings(&Value::Object(map))),
                Ok(_) | Err(_) => {
                    let _ = preserve_corrupted_file(&file, 3).await;
                    eprintln!(
                        "[ModelVault] 库设置文件损坏，已备份后重置: {}",
                        file.display()
                    );
                    Ok(default_library_settings())
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let seeded = seed
                .map(|map| normalize_library_settings(&Value::Object(map.clone())))
                .unwrap_or_else(default_library_settings);
            if is_dir(root).await {
                if let Ok(text) = serde_json::to_vec_pretty(&Value::Object(seeded.clone())) {
                    let _ = atomic_write_file_async(&file, &text, true).await;
                }
            }
            Ok(seeded)
        }
        Err(err) => {
            eprintln!("[ModelVault] 库设置暂不可读（文件保留）: {err}");
            Ok(default_library_settings())
        }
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

/// 读取 JSON 对象：不存在返回 `Ok(None)`；内容损坏返回 InvalidInput；I/O 错误原样返回。
async fn read_json_object(path: &Path) -> FsResult<Option<Map<String, Value>>> {
    match tokio::fs::read(io_path(path)).await {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes).map_err(|err| {
                FsError::new(
                    FsErrorKind::InvalidInput,
                    "settings_parse",
                    Some(path),
                    format!("设置文件不是有效 JSON: {err}"),
                )
            })?;
            match value {
                Value::Object(map) => Ok(Some(map)),
                _ => Err(FsError::new(
                    FsErrorKind::InvalidInput,
                    "settings_parse",
                    Some(path),
                    "设置文件根节点不是 JSON 对象".to_string(),
                )),
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(FsError::from_io("settings_read", Some(path), &err)),
    }
}

fn serialize_error(path: &Path) -> impl Fn(serde_json::Error) -> FsError + '_ {
    move |err| {
        FsError::new(
            FsErrorKind::InvalidInput,
            "settings_serialize",
            Some(path),
            format!("设置序列化失败: {err}"),
        )
    }
}

async fn is_dir(path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    tokio::fs::metadata(io_path(path))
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
    if !active.is_empty() && !is_registered_path(&out, active) {
        out.push(active.to_string());
    }
    out
}

fn is_registered_path(folders: &[String], dir: &str) -> bool {
    if dir.is_empty() {
        return false;
    }
    let target = crate::paths::path_key(Path::new(dir));
    folders
        .iter()
        .any(|f| !f.is_empty() && crate::paths::path_key(Path::new(f)) == target)
}

/// 读取当前库本地索引快照（基础入口；含元数据覆盖/增量的增强版本由
/// `crate::scan::index` 提供）。
pub async fn read_index_snapshot(root: &Path) -> FsResult<Option<Value>> {
    crate::scan::index::read_library_index(root).await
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

/// 判断目录是否在已登记库列表内（规范化后比较：大小写与分隔符不敏感）。
pub fn is_registered_library(settings: &Value, dir: &str) -> bool {
    if dir.trim().is_empty() {
        return false;
    }
    let target = crate::paths::path_key(Path::new(dir));
    settings
        .get("modelsFolders")
        .and_then(|v| v.as_array())
        .map(|items| {
            items.iter().any(|item| {
                item.as_str()
                    .filter(|f| !f.trim().is_empty())
                    .map(|f| crate::paths::path_key(Path::new(f)) == target)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}
