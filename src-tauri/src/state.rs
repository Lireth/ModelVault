//! 应用全局状态（壳层 + 基础文件系统服务运行时）。
//!
//! - `settings`：基础设置内存态（完整双层存储迁移前的最小实现）；
//! - `fs_roots`：允许前端文件系统命令访问的根目录集合（最小权限范围校验；
//!   后续设置/库管理迁移时由主进程写入已登记的模型库根 + 应用数据目录）；
//! - `fs_ops`：文件操作取消令牌表（opId → CancelFlag，上限 64 防止无界累积）。

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use modelvault_core::fs::CancelFlag;
use modelvault_core::paths::user_data_dir;
use serde_json::Value;

/// 并发可取消文件操作上限（与会话取消注册表容量口径一致）。
const MAX_FS_OPS: usize = 64;

/// 全局应用状态（Tauri `State<AppState>`）。
pub struct AppState {
    settings: Mutex<BTreeMap<String, Value>>,
    fs_roots: RwLock<Vec<PathBuf>>,
    fs_ops: Mutex<HashMap<String, CancelFlag>>,
    next_op_seq: AtomicU64,
    /// 启动时刻（epoch ms）。
    pub started_at_ms: u64,
}

impl Default for AppState {
    fn default() -> Self {
        let started_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Self {
            settings: Mutex::new(BTreeMap::new()),
            fs_roots: RwLock::new(initial_fs_roots()),
            fs_ops: Mutex::new(HashMap::new()),
            next_op_seq: AtomicU64::new(0),
            started_at_ms,
        }
    }
}

/// 初始允许根目录：
/// - `MODELVAULT_FS_ALLOWED_ROOTS`（按平台路径分隔符拆分的多个目录）用于
///   开发/测试/后续库根接入；
/// - 默认仅允许应用自身数据目录（`%APPDATA%\modelvault`），绝不放任任意路径。
fn initial_fs_roots() -> Vec<PathBuf> {
    if let Ok(raw) = std::env::var("MODELVAULT_FS_ALLOWED_ROOTS") {
        let roots: Vec<PathBuf> = std::env::split_paths(&raw)
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        if !roots.is_empty() {
            return roots;
        }
    }
    vec![user_data_dir()]
}

impl AppState {
    /// 合并设置增量并返回当前完整内存设置视图。
    pub fn merge_settings(&self, patch: &serde_json::Map<String, Value>) -> Value {
        let mut guard = self
            .settings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (key, value) in patch {
            guard.insert(key.clone(), value.clone());
        }
        let mut out = serde_json::Map::new();
        for (key, value) in guard.iter() {
            out.insert(key.clone(), value.clone());
        }
        Value::Object(out)
    }

    /// 当前允许的文件系统根目录快照。
    pub fn allowed_fs_roots(&self) -> Vec<PathBuf> {
        self.fs_roots
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 覆写允许的文件系统根目录（供后续库根/设置迁移调用）。
    pub fn set_fs_roots(&self, roots: Vec<PathBuf>) {
        let mut guard = self
            .fs_roots
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = roots;
    }

    /// 登记一个可取消文件操作；调用方需提供 ≤128 字符的非空 opId。
    pub fn register_fs_op(&self, op_id: &str) -> Option<CancelFlag> {
        let mut guard = self
            .fs_ops
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if op_id.is_empty() || op_id.chars().count() > 128 || guard.len() >= MAX_FS_OPS {
            return None;
        }
        let token = CancelFlag::new();
        guard.insert(op_id.to_string(), token.clone());
        Some(token)
    }

    /// 取消指定 opId 的在途操作，命中返回 true。
    pub fn cancel_fs_op(&self, op_id: &str) -> bool {
        if op_id.is_empty() {
            return false;
        }
        let guard = self
            .fs_ops
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.get(op_id) {
            Some(token) => {
                token.cancel();
                true
            }
            None => false,
        }
    }

    /// 操作结束后注销令牌。
    pub fn finish_fs_op(&self, op_id: &str) {
        let mut guard = self
            .fs_ops
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(op_id);
    }

    /// 生成内部操作 id（未显式传 opId 时用于进度事件关联）。
    pub fn next_fs_op_seq(&self) -> u64 {
        self.next_op_seq.fetch_add(1, Ordering::Relaxed) + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_op_register_cancel_and_finish() {
        let state = AppState::default();
        let token = state.register_fs_op("op-1").expect("应登记成功");
        assert!(!token.is_cancelled());
        assert!(state.cancel_fs_op("op-1"));
        assert!(token.is_cancelled());
        state.finish_fs_op("op-1");
        assert!(!state.cancel_fs_op("op-1"));
    }

    #[test]
    fn fs_op_rejects_invalid_ids_and_capacity() {
        let state = AppState::default();
        assert!(state.register_fs_op("").is_none());
        assert!(state.register_fs_op(&"x".repeat(129)).is_none());
        for i in 0..MAX_FS_OPS {
            assert!(state.register_fs_op(&format!("op-{i}")).is_some());
        }
        assert!(state.register_fs_op("overflow").is_none());
    }
}
