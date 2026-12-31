//! 后台任务模块：按运行时拆分为目录监控、自动备份、哈希预热与渲染看门狗，
//! 对外保持原单文件 `tasks.rs` 的公共入口与行为不变。
//!
//! - `watcher`：目录监控轮询（autoRescan）与变更广播；
//! - `backup`：自动定期元数据备份；
//! - `warmup`：后台哈希预热（Civitai 识别加速）；
//! - `watchdog`：渲染层心跳看门狗；
//! - 本模块保留启动/退出编排（`flush_before_exit`、`schedule_store_error_watch`）
//!   与共享时间助手 `now_ms`。

mod backup;
mod warmup;
mod watchdog;
mod watcher;

pub use backup::{run_auto_backup_if_due, schedule_auto_backup};
pub use warmup::{
    request_priority_warmup, spawn_hash_warmup, spawn_hash_warmup_partial, WarmupRuntime,
    HASH_FAIL_RETRY_BASE_MS,
};
pub use watchdog::schedule_renderer_watchdog;
pub use watcher::WatcherRuntime;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;
use tauri::{AppHandle, Manager};

use crate::state::AppState;

/// 启动元数据落盘失败事件广播（models:storeError）：
/// Electron 在异步落盘失败时跨窗口通知渲染层；Tauri 保存失败会记录在
/// MetaStore 的持久化状态中，这里统一轮询新错误并推送，恢复后复位。
pub fn schedule_store_error_watch(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last_seen: u64 = 0;
        loop {
            tokio::time::sleep(Duration::from_millis(800)).await;
            let (at, message) = {
                let state = app.state::<AppState>();
                let meta = state.meta.lock().await;
                let status = meta.persistence_status();
                (status.last_error_at, status.last_error_message)
            };
            if at == 0 {
                last_seen = 0;
                continue;
            }
            if at > last_seen && !message.is_empty() {
                last_seen = at;
                let _ = crate::events::emit_to_main(
                    &app,
                    "models:storeError",
                    json!({ "message": message }),
                );
            }
        }
    });
}

/* ---------------- 退出落盘与渲染进程存活监控 ---------------- */

/// 退出前收尾：停止目录监控、清空预热队列与延迟缩略图任务、等待元数据落盘、
/// 保存窗口状态（对齐旧 `quit.js` 的退出编排；调用方负责总超时上限）。
pub async fn flush_before_exit(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.watcher.stop();
    state.warmup.clear_for_library_switch();
    app.state::<crate::media::MediaRuntime>()
        .thumbs
        .clear_deferred_jobs();
    {
        let mut meta = state.meta.lock().await;
        meta.flush().await;
    }
    crate::window::persist_window_state(app);
    crate::logger::info("[ModelVault] 退出前数据落盘完成");
}

/// 当前 Unix 时间戳（毫秒），供各后台运行时共享。
pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
