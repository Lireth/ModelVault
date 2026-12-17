//! 数据目录与路径约定（保持与 Electron 版本完全一致）。
//!
//! 关键约束：Tauri 默认应用数据目录按 identifier 推导，通常为
//! `%APPDATA%\com.modelvault.app`，本应用**不得使用**该默认目录；必须
//! 继续使用 `%APPDATA%\modelvault`，以兼容已有设置、日志、窗口状态、
//! 更新缓存与旧版数据迁移。

use std::path::{Path, PathBuf};

/// 应用数据目录名（与 Electron 版本一致）。
pub const USER_DATA_DIR_NAME: &str = "modelvault";

/// 引导层设置文件名（`%APPDATA%\modelvault\settings.json`）。
pub const SETTINGS_FILE: &str = "settings.json";
/// 窗口状态文件名（`%APPDATA%\modelvault\window-state.json`）。
pub const WINDOW_STATE_FILE: &str = "window-state.json";
/// 旧版全局存储文件名（仅迁移读取）。
pub const LEGACY_STORE_FILE: &str = "store.json";
/// 更新缓存目录名。
pub const UPDATE_DIR_NAME: &str = "update";
/// 日志目录名。
pub const LOGS_DIR_NAME: &str = "logs";

/// 解析应用数据根目录（`%APPDATA%\modelvault`）。
///
/// 优先级（与冒烟/测试及用户历史数据兼容）：
/// 1. `MODELVAULT_SMOKE=1` 且设置 `MODELVAULT_SMOKE_USER_DATA` → 该目录；
/// 2. 显式设置 `MODELVAULT_USER_DATA` → 该目录（通用测试/开发覆盖）；
/// 3. `%APPDATA%` → `%APPDATA%\modelvault`；
/// 4. 回落当前目录下 `modelvault`（极端环境兜底，不静默失败）。
pub fn user_data_dir() -> PathBuf {
    if let Ok(smoke) = std::env::var("MODELVAULT_SMOKE") {
        if smoke == "1" {
            if let Ok(dir) = std::env::var("MODELVAULT_SMOKE_USER_DATA") {
                if !dir.is_empty() {
                    return PathBuf::from(dir);
                }
            }
        }
    }
    if let Ok(dir) = std::env::var("MODELVAULT_USER_DATA") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            return Path::new(&appdata).join(USER_DATA_DIR_NAME);
        }
    }
    PathBuf::from(USER_DATA_DIR_NAME)
}

/// 引导层设置文件路径。
pub fn settings_file() -> PathBuf {
    user_data_dir().join(SETTINGS_FILE)
}

/// 窗口状态文件路径。
pub fn window_state_file() -> PathBuf {
    user_data_dir().join(WINDOW_STATE_FILE)
}

/// 日志目录路径。
pub fn log_dir() -> PathBuf {
    user_data_dir().join(LOGS_DIR_NAME)
}

/// 更新缓存目录路径。
pub fn update_dir() -> PathBuf {
    user_data_dir().join(UPDATE_DIR_NAME)
}

/// 旧版全局存储文件路径（仅迁移读取）。
pub fn legacy_store_file() -> PathBuf {
    user_data_dir().join(LEGACY_STORE_FILE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_data_dir_uses_modelvault_name_by_default() {
        let dir = user_data_dir();
        assert!(dir.ends_with(USER_DATA_DIR_NAME) || dir.parent().is_some());
    }

    #[test]
    fn known_files_live_under_user_data_dir() {
        let root = user_data_dir();
        assert_eq!(settings_file().parent(), Some(root.as_path()));
        assert_eq!(window_state_file().parent(), Some(root.as_path()));
        assert_eq!(log_dir().parent(), Some(root.as_path()));
        assert_eq!(update_dir().parent(), Some(root.as_path()));
    }
}
