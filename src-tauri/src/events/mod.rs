//! 事件总线基础（对应旧 `webContents.send` 事件通道）。
//!
//! 事件名与旧 Electron 保持一致（见 `modelvault_ipc::events`）；当前提供定向
//! 主窗口与广播两个基础发送入口，后续迁移时在此接入节流/合批发送器
//! （thumbsReady/scanProgress/warmupProgress 等）。

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use modelvault_ipc::events as ipc_events;

/// 内部事件：壳层就绪（非旧业务事件，仅内部使用）。
pub const INTERNAL_READY: &str = "internal:ready";
/// 内部事件：开发期事件链路验证（仅 debug 构建由命令触发）。
pub const INTERNAL_TEST: &str = "internal:test";

/// 文件系统事件：复制/移动进度（新增通道，非旧 12 个业务事件）。
pub const FS_COPY_PROGRESS: &str = "fs:copyProgress";
/// 文件系统事件：目录遍历进度。
pub const FS_WALK_PROGRESS: &str = "fs:walkProgress";

/// 向主窗口发送事件（单窗口阶段等价于广播）。
pub fn emit_to_main<S>(app: &AppHandle, event: &str, payload: S) -> tauri::Result<()>
where
    S: Serialize + Clone,
{
    app.emit_to("main", event, payload)
}

/// 向所有窗口广播事件。
pub fn emit_all<S>(app: &AppHandle, event: &str, payload: S) -> tauri::Result<()>
where
    S: Serialize + Clone,
{
    app.emit(event, payload)
}

/// 旧事件通道是否为已登记的合法通道。
pub fn is_known_event(channel: &str) -> bool {
    ipc_events::tauri_event_name(channel).is_some()
        || channel == INTERNAL_READY
        || channel == INTERNAL_TEST
        || channel == FS_COPY_PROGRESS
        || channel == FS_WALK_PROGRESS
}

/// 供命令/服务层按旧事件常量名发送事件的统一入口。
pub fn emit_legacy<S>(app: &AppHandle, channel: &str, payload: S) -> tauri::Result<()>
where
    S: Serialize + Clone,
{
    emit_all(app, channel, payload)
}
