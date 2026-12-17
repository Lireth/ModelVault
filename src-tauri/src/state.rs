//! 应用全局状态（基础壳层）。
//!
//! 后续迁移设置/元数据/索引/扫描/媒体等模块时，各领域状态以独立 Arc 服务
//! 挂载到本结构；当前先提供设置内存态（供 `settings:update` 基础联调）与
//! 启动时间戳。

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// 全局应用状态（Tauri `State<AppState>`）。
pub struct AppState {
    /// 基础设置内存态（完整双层存储迁移前的最小实现）。
    settings: Mutex<BTreeMap<String, Value>>,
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
            started_at_ms,
        }
    }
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
}
