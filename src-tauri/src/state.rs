//! 应用全局状态（壳层 + 业务运行时 + 文件系统服务运行时）。
//!
//! - `meta`：当前模型库的关联存储元数据运行时（快照/增量日志/持久化）；
//! - `current_root`：当前激活模型库根目录；
//! - `maintenance`：全局维护锁（扫描/切库/恢复互斥，file-op 彼此兼容）；
//! - `scan_cancel`：当前扫描取消令牌；
//! - `list_snapshots`：扫描差量下发快照注册表；
//! - `fs_roots`：允许前端文件系统命令访问的根目录集合；
//! - `fs_ops`：文件操作取消令牌表（opId → CancelFlag，上限 64）。

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use modelvault_core::fs::CancelFlag;
use modelvault_core::paths::user_data_dir;
use modelvault_core::store::MetaStore;
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;

/// 并发可取消文件操作上限（与会话取消注册表容量口径一致）。
const MAX_FS_OPS: usize = 64;

/// 维护类型 → 用户可读文案（与旧 maintenance-lock.js 一致）。
pub fn maintenance_kind_label(kind: &str) -> &'static str {
    match kind {
        "scan" | "partial-scan" => "扫描中",
        "switch" => "切换模型库",
        "load" => "加载模型库",
        "restore" => "恢复备份",
        "health" => "检查模型库",
        "repair" => "修复模型库",
        "import" => "导入模型",
        "backup" => "备份数据",
        "file-op" => "执行文件操作",
        _ => "执行维护操作",
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
struct MaintenanceEntry {
    id: u64,
    kind: &'static str,
    root: Option<String>,
    started_at: u64,
    count: usize,
}

#[derive(Default)]
struct MaintenanceInner {
    active: Option<MaintenanceEntry>,
    /// 并发的 file-op 令牌（仅记最后一条用于诊断）
    file_ops: HashMap<u64, MaintenanceEntry>,
}

/// 维护锁句柄（克隆共享同一内部状态）。
#[derive(Clone, Default)]
pub struct MaintenanceLock {
    inner: Arc<Mutex<MaintenanceInner>>,
    next_id: Arc<AtomicU64>,
}

/// 维护锁令牌（Drop 时自动释放；file-op 并发计数）。
pub struct MaintenanceGuard {
    id: u64,
    kind: &'static str,
    inner: Arc<Mutex<MaintenanceInner>>,
}

impl Drop for MaintenanceGuard {
    fn drop(&mut self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.kind == "file-op" {
            guard.file_ops.remove(&self.id);
        } else if guard.active.as_ref().map(|e| e.id) == Some(self.id) {
            guard.active = None;
        }
    }
}

impl MaintenanceLock {
    pub fn try_acquire(&self, kind: &'static str, root: Option<&str>) -> Option<MaintenanceGuard> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if kind == "file-op" {
            if guard.active.is_some() {
                return None;
            }
            guard.file_ops.insert(
                id,
                MaintenanceEntry {
                    id,
                    kind,
                    root: root.map(|r| r.to_string()),
                    started_at: now,
                    count: 1,
                },
            );
            return Some(MaintenanceGuard {
                id,
                kind,
                inner: self.inner.clone(),
            });
        }
        if guard.active.is_some() || !guard.file_ops.is_empty() {
            return None;
        }
        guard.active = Some(MaintenanceEntry {
            id,
            kind,
            root: root.map(|r| r.to_string()),
            started_at: now,
            count: 1,
        });
        Some(MaintenanceGuard {
            id,
            kind,
            inner: self.inner.clone(),
        })
    }

    /// 当前持锁操作的忙提示文案（空闲为空串）。
    pub fn busy_message(&self) -> String {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(active) = &guard.active {
            return format!("正在{}，请稍候", maintenance_kind_label(active.kind));
        }
        if !guard.file_ops.is_empty() {
            return format!("正在{}，请稍候", maintenance_kind_label("file-op"));
        }
        String::new()
    }

    /// 当前持锁操作类型（无持锁返回 None；并发 file-op 返回 `Some("file-op")`）。
    pub fn current_kind(&self) -> Option<&'static str> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(active) = &guard.active {
            return Some(active.kind);
        }
        if !guard.file_ops.is_empty() {
            return Some("file-op");
        }
        None
    }
}

/// 列表差量快照注册表（对齐旧 `list-delta.js`）。
#[derive(Default)]
pub struct ListSnapshots {
    root_key: String,
    gen: u64,
    entries: HashMap<String, Value>,
}

impl ListSnapshots {
    /// 全量下发后播种快照（返回 gen）。
    pub fn begin(&mut self, root: &str, models: &[Value]) -> u64 {
        self.gen += 1;
        self.root_key = root.to_lowercase();
        self.entries.clear();
        for model in models {
            if let Some(id) = model.get("id").and_then(|v| v.as_str()) {
                self.entries.insert(id.to_string(), model.clone());
            }
        }
        self.gen
    }

    /// 局部扫描后同步注册表条目。
    pub fn update_partial(&mut self, root: &str, models: &[Value]) {
        if self.root_key != root.to_lowercase() || self.gen == 0 {
            return;
        }
        for model in models {
            if let Some(id) = model.get("id").and_then(|v| v.as_str()) {
                self.entries.insert(id.to_string(), model.clone());
            }
        }
    }

    /// 计算全量扫描差量；代际/根不一致返回 None（调用方走全量下发）。
    pub fn compute_delta(
        &mut self,
        root: &str,
        request_root: Option<&str>,
        request_gen: Option<u64>,
        decorated: &[Value],
    ) -> Option<Value> {
        if self.gen == 0 || self.root_key != root.to_lowercase() {
            return None;
        }
        let request_gen = request_gen?;
        if request_gen != self.gen {
            return None;
        }
        let request_root = request_root?;
        if !request_root.eq_ignore_ascii_case(root) || request_root.is_empty() {
            return None;
        }
        let mut current_ids = std::collections::HashSet::new();
        let mut upsert: Vec<Value> = Vec::new();
        let mut unchanged = 0usize;
        for model in decorated {
            let Some(id) = model.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            current_ids.insert(id.to_string());
            let slim = modelvault_core::scan::slim_model_for_list(model);
            match self.entries.get(id) {
                Some(existing)
                    if value_loose_equal(
                        &modelvault_core::scan::slim_model_for_list(existing),
                        &slim,
                    ) =>
                {
                    unchanged += 1;
                    self.entries.insert(id.to_string(), model.clone());
                }
                Some(_) => {
                    upsert.push(slim);
                    self.entries.insert(id.to_string(), model.clone());
                }
                None => {
                    upsert.push(slim);
                    self.entries.insert(id.to_string(), model.clone());
                }
            }
        }
        let mut remove: Vec<String> = Vec::new();
        let stale: Vec<String> = self
            .entries
            .keys()
            .filter(|id| !current_ids.contains(*id))
            .cloned()
            .collect();
        for id in stale {
            self.entries.remove(&id);
            remove.push(id);
        }
        Some(serde_json::json!({
            "upsert": upsert,
            "remove": remove,
            "unchanged": unchanged,
            "total": decorated.len(),
            "gen": self.gen,
        }))
    }
}

fn value_loose_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Null, Value::Bool(false)) | (Value::Bool(false), Value::Null) => false,
        (Value::Array(xs), Value::Array(ys)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys.iter())
                    .all(|(x, y)| value_loose_equal(x, y))
        }
        (Value::Object(xs), Value::Object(ys)) => {
            // undefined 与缺失键视为相等：比较非 null 键值；这里 null 也可能来自缺失
            let norm = |m: &serde_json::Map<String, Value>| -> Vec<(String, Value)> {
                let mut out: Vec<(String, Value)> = m
                    .iter()
                    .filter(|(_, v)| !v.is_null())
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                out.sort_by(|a, b| a.0.cmp(&b.0));
                out
            };
            let nx = norm(xs);
            let ny = norm(ys);
            nx.len() == ny.len()
                && nx
                    .iter()
                    .zip(ny.iter())
                    .all(|((kx, vx), (ky, vy))| kx == ky && value_loose_equal(vx, vy))
        }
        _ => a == b,
    }
}

/// 应用内更新运行时状态（检查得到的资产、已校验包与下载取消令牌）。
#[derive(Default)]
pub struct UpdateState {
    pub pending_assets: Option<modelvault_core::update::UpdateAssets>,
    pub pending_latest: Option<String>,
    pub downloaded_file: Option<PathBuf>,
    pub downloaded_checksum: String,
    pub download_cancel: Option<modelvault_core::net::CancelToken>,
}

/// 全局应用状态（Tauri `State<AppState>`）。
pub struct AppState {
    settings: Mutex<BTreeMap<String, Value>>,
    fs_roots: RwLock<Vec<PathBuf>>,
    fs_ops: Mutex<HashMap<String, CancelFlag>>,
    next_op_seq: AtomicU64,
    /// 当前模型库元数据运行时。
    pub meta: AsyncMutex<MetaStore>,
    /// 当前模型库根目录。
    pub current_root: RwLock<Option<PathBuf>>,
    /// 全局维护锁。
    pub maintenance: MaintenanceLock,
    /// 当前扫描取消令牌。
    pub scan_cancel: Mutex<Option<CancelFlag>>,
    /// 扫描差量快照注册表。
    pub list_snapshots: Mutex<ListSnapshots>,
    /// 缩略图延迟生成归属（源图绝对路径小写 → 模型 id 集合）。
    pub thumb_owners: Mutex<HashMap<String, std::collections::HashSet<String>>>,
    /// 应用内更新运行时状态。
    pub update: Mutex<UpdateState>,
    /// 右键菜单当前目标模型 id（菜单点击回调读取）。
    pub popup_target: Mutex<Option<String>>,
    /// 目录监控运行时（autoRescan 轮询）。
    pub watcher: crate::tasks::WatcherRuntime,
    /// 后台哈希预热运行时（优先级队列/体积索引/快筛缓存/失败退避/磁盘画像）。
    pub warmup: crate::tasks::WarmupRuntime,
    /// 渲染层最近一次心跳时刻（epoch ms，用于 WebView2 崩溃/卡死恢复）。
    renderer_heartbeat_ms: AtomicU64,
    /// 启动时刻（epoch ms）。
    pub started_at_ms: u64,
}

impl Default for AppState {
    fn default() -> Self {
        let started_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let renderer_heartbeat_ms = AtomicU64::new(started_at_ms);
        Self {
            settings: Mutex::new(BTreeMap::new()),
            fs_roots: RwLock::new(initial_fs_roots()),
            fs_ops: Mutex::new(HashMap::new()),
            next_op_seq: AtomicU64::new(0),
            meta: AsyncMutex::new(MetaStore::new()),
            current_root: RwLock::new(None),
            maintenance: MaintenanceLock::default(),
            scan_cancel: Mutex::new(None),
            list_snapshots: Mutex::new(ListSnapshots::default()),
            thumb_owners: Mutex::new(HashMap::new()),
            update: Mutex::new(UpdateState::default()),
            popup_target: Mutex::new(None),
            watcher: crate::tasks::WatcherRuntime::default(),
            warmup: crate::tasks::WarmupRuntime::default(),
            renderer_heartbeat_ms,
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
    /// 记录渲染层心跳（epoch ms）。
    pub fn touch_renderer_heartbeat(&self) {
        self.renderer_heartbeat_ms.store(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
            Ordering::SeqCst,
        );
    }

    /// 读取渲染层最近一次心跳时刻（epoch ms）。
    pub fn renderer_heartbeat_ms(&self) -> u64 {
        self.renderer_heartbeat_ms.load(Ordering::SeqCst)
    }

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

    /// 当前模型库根目录快照。
    pub fn current_root(&self) -> Option<PathBuf> {
        self.current_root
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 设置当前模型库根目录并同步媒体运行时根目录。
    pub fn set_current_root(&self, root: Option<PathBuf>) {
        let mut guard = self
            .current_root
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = root;
    }

    /// 登记一个可取消操作（文件操作与旧 IPC 统一走同一注册表）；
    /// 调用方需提供 ≤128 字符的非空 opId。
    pub fn register_op(&self, op_id: &str) -> Option<CancelFlag> {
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
    pub fn cancel_op(&self, op_id: &str) -> bool {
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
    pub fn finish_op(&self, op_id: &str) {
        let mut guard = self
            .fs_ops
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(op_id);
    }

    /// 生成内部操作 id（未显式传 opId 时用于进度事件关联）。
    pub fn next_op_seq(&self) -> u64 {
        self.next_op_seq.fetch_add(1, Ordering::Relaxed) + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_op_register_cancel_and_finish() {
        let state = AppState::default();
        let token = state.register_op("op-1").expect("应登记成功");
        assert!(!token.is_cancelled());
        assert!(state.cancel_op("op-1"));
        assert!(token.is_cancelled());
        state.finish_op("op-1");
        assert!(!state.cancel_op("op-1"));
    }

    #[test]
    fn fs_op_rejects_invalid_ids_and_capacity() {
        let state = AppState::default();
        assert!(state.register_op("").is_none());
        assert!(state.register_op(&"x".repeat(129)).is_none());
        for i in 0..MAX_FS_OPS {
            assert!(state.register_op(&format!("op-{i}")).is_some());
        }
        assert!(state.register_op("overflow").is_none());
    }

    #[test]
    fn maintenance_lock_allows_concurrent_file_ops_only() {
        let lock = MaintenanceLock::default();
        let scan = lock
            .try_acquire("scan", Some("D:\\lib"))
            .expect("scan lock");
        assert!(lock.try_acquire("scan", None).is_none());
        assert!(lock.try_acquire("file-op", None).is_none());
        assert!(lock.busy_message().contains("扫描中"));
        drop(scan);
        let op1 = lock.try_acquire("file-op", None).expect("file-op 1");
        let op2 = lock.try_acquire("file-op", None).expect("file-op 2");
        assert!(lock.try_acquire("scan", None).is_none());
        assert_eq!(lock.current_kind(), Some("file-op"));
        drop((op1, op2));
        assert!(lock.current_kind().is_none());
    }

    #[test]
    fn list_snapshots_compute_delta_filters_unchanged_and_removed() {
        let mut snaps = ListSnapshots::default();
        let a = serde_json::json!({"id": "a", "name": "a", "type": "lora"});
        let b = serde_json::json!({"id": "b", "name": "b", "type": "lora"});
        let gen = snaps.begin("D:\\lib", &[a.clone(), b.clone()]);
        // 同内容（新对象）→ unchanged；移除 b；新增 c
        let c = serde_json::json!({"id": "c", "name": "c", "type": "lora"});
        let delta = snaps
            .compute_delta(
                "D:\\lib",
                Some("D:\\lib"),
                Some(gen),
                &[a.clone(), c.clone()],
            )
            .expect("delta");
        assert_eq!(delta["unchanged"], 1);
        assert_eq!(delta["remove"], serde_json::json!(["b"]));
        assert_eq!(delta["upsert"].as_array().unwrap().len(), 1);
        assert_eq!(delta["upsert"][0]["id"], "c");
        assert_eq!(delta["total"], 2);
        // 代际失配返回 None
        assert!(snaps
            .compute_delta("D:\\lib", Some("D:\\lib"), Some(gen + 1), &[a, c])
            .is_none());
    }
}
