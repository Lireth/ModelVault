//! 主进程 → 渲染进程事件通道常量（与旧 `shared/ipc-schema/constants.js` 一致）。

pub const APP_UPDATE_PROGRESS: &str = "app:updateProgress";
pub const APP_UPDATE_AVAILABLE: &str = "app:updateAvailable";
pub const MODELS_SCAN_PROGRESS: &str = "models:scanProgress";
pub const MODELS_MENU_ACTION: &str = "models:menuAction";
pub const MODELS_THUMBS_READY: &str = "models:thumbsReady";
pub const MODELS_STORE_ERROR: &str = "models:storeError";
pub const MODELS_FS_CHANGED: &str = "models:fsChanged";
pub const MODELS_WARMUP_PROGRESS: &str = "models:warmupProgress";
pub const MODELS_WATCHER_STOPPED: &str = "models:watcherStopped";
pub const MODELS_TRANSFER_PROGRESS: &str = "models:transferProgress";
pub const MODELS_IMPORT_PROGRESS: &str = "models:importProgress";
pub const MODELS_BACKUP_PROGRESS: &str = "models:backupProgress";

/// 全部旧事件通道（与 `IPC_EVENT_CHANNELS` 顺序一致）。
pub const ALL_EVENT_CHANNELS: &[&str] = &[
    APP_UPDATE_PROGRESS,
    APP_UPDATE_AVAILABLE,
    MODELS_SCAN_PROGRESS,
    MODELS_MENU_ACTION,
    MODELS_THUMBS_READY,
    MODELS_STORE_ERROR,
    MODELS_FS_CHANGED,
    MODELS_WARMUP_PROGRESS,
    MODELS_WATCHER_STOPPED,
    MODELS_TRANSFER_PROGRESS,
    MODELS_IMPORT_PROGRESS,
    MODELS_BACKUP_PROGRESS,
];

/// 将旧事件名映射为 Tauri 侧合法事件名（当前工具允许 `:`，保持不变）。
pub fn tauri_event_name(channel: &str) -> Option<&'static str> {
    ALL_EVENT_CHANNELS
        .iter()
        .copied()
        .find(|name| *name == channel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_twelve_event_channels() {
        assert_eq!(ALL_EVENT_CHANNELS.len(), 12);
    }
}
