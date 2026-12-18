//! 旧 IPC 通道 ↔ Tauri command 名映射表。
//!
//! 旧 Electron 的 `channel`（如 `models:loadStore`）保持为逻辑 wire channel，
//! 前端 `window.api` 方法名与调用方式不变；Rust 侧每个通道对应一个下划线
//! 命名的 Tauri command（如 `models_load_store`）。所有 58 个通道在此登记，
//! 新增命令必须同步维护本表与命令注册表（由测试对账）。

/// `(legacy_channel, tauri_command)` 全量映射。
pub const CHANNEL_COMMANDS: &[(&str, &str)] = &[
    // 应用域（9）
    ("app:getInfo", "app_get_info"),
    ("app:reportError", "app_report_error"),
    ("app:checkUpdate", "app_check_update"),
    ("app:downloadUpdate", "app_download_update"),
    ("app:cancelUpdateDownload", "app_cancel_update_download"),
    ("app:installUpdate", "app_install_update"),
    ("app:openLogs", "app_open_logs"),
    ("app:exportDiagnostics", "app_export_diagnostics"),
    ("window:setTheme", "window_set_theme"),
    // 存储域（6）
    ("models:loadStore", "models_load_store"),
    ("models:openLibrary", "models_open_library"),
    ("models:getDetail", "models_get_detail"),
    ("models:chooseFolder", "models_choose_folder"),
    ("models:chooseToolDir", "models_choose_tool_dir"),
    (
        "models:crossLibraryOverview",
        "models_cross_library_overview",
    ),
    // 设置域（1）
    ("settings:update", "settings_update"),
    // 扫描域（4）
    ("models:scan", "models_scan"),
    ("models:partialScan", "models_partial_scan"),
    ("models:cancelScan", "models_cancel_scan"),
    ("models:importModels", "models_import_models"),
    // 元数据域（14）
    ("models:saveModelData", "models_save_model_data"),
    ("models:setMetaFlags", "models_set_meta_flags"),
    ("models:setMetaFlagsBulk", "models_set_meta_flags_bulk"),
    ("models:recordModelOpen", "models_record_model_open"),
    ("models:popupMenu", "models_popup_menu"),
    ("models:transferToLibrary", "models_transfer_to_library"),
    ("models:transferPrecheck", "models_transfer_precheck"),
    ("models:setModelTags", "models_set_model_tags"),
    ("models:setModelTagsBulk", "models_set_model_tags_bulk"),
    ("models:setModelParamsBulk", "models_set_model_params_bulk"),
    ("models:renameTag", "models_rename_tag"),
    ("models:removeTag", "models_remove_tag"),
    ("models:persistenceStatus", "models_persistence_status"),
    ("models:repairMetaStore", "models_repair_meta_store"),
    // 封面域（9）
    ("models:uploadCover", "models_upload_cover"),
    ("models:pasteCover", "models_paste_cover"),
    ("models:setDefaultCover", "models_set_default_cover"),
    ("models:deleteCover", "models_delete_cover"),
    ("models:clearCovers", "models_clear_covers"),
    ("models:clearAllCovers", "models_clear_all_covers"),
    ("models:checkHealth", "models_check_health"),
    ("models:repairHealth", "models_repair_health"),
    ("models:importCover", "models_import_cover"),
    // 文件操作域（7）
    ("models:deleteModel", "models_delete_model"),
    ("models:reveal", "models_reveal"),
    ("models:cancelOp", "models_cancel_op"),
    ("models:toggleDisabled", "models_toggle_disabled"),
    ("models:moveModelTo", "models_move_model_to"),
    ("models:sendToToolDir", "models_send_to_tool_dir"),
    ("models:organizeByTags", "models_organize_by_tags"),
    // 备份与导出域（3）
    ("models:exportBackup", "models_export_backup"),
    ("models:importBackup", "models_import_backup"),
    ("models:exportModelList", "models_export_model_list"),
    // Civitai 域（5）
    ("models:civitaiIdentify", "models_civitai_identify"),
    ("models:civitaiCategory", "models_civitai_category"),
    ("models:civitaiComplete", "models_civitai_complete"),
    ("models:civitaiImportImages", "models_civitai_import_images"),
    ("models:warmupHash", "models_warmup_hash"),
];

/// 新增文件系统服务通道（非旧 58 通道契约，供前端 fs 适配层调用）。
pub const FS_CHANNEL_COMMANDS: &[(&str, &str)] = &[
    ("fs:stat", "fs_stat"),
    ("fs:readText", "fs_read_text"),
    ("fs:readBytes", "fs_read_bytes"),
    ("fs:writeText", "fs_write_text"),
    ("fs:createDir", "fs_create_dir"),
    ("fs:remove", "fs_remove"),
    ("fs:rename", "fs_rename"),
    ("fs:copy", "fs_copy"),
    ("fs:move", "fs_move"),
    ("fs:walk", "fs_walk"),
    ("fs:cancelOp", "fs_cancel_op"),
];

/// 文件系统通道名 → Tauri command 名。
pub fn fs_command_for(channel: &str) -> Option<&'static str> {
    FS_CHANNEL_COMMANDS
        .iter()
        .find(|(name, _)| *name == channel)
        .map(|(_, command)| *command)
}

/// 旧通道名 → Tauri command 名。
pub fn command_for(channel: &str) -> Option<&'static str> {
    CHANNEL_COMMANDS
        .iter()
        .find(|(name, _)| *name == channel)
        .map(|(_, command)| *command)
}

/// Tauri command 名 → 旧通道名。
pub fn channel_for(command: &str) -> Option<&'static str> {
    CHANNEL_COMMANDS
        .iter()
        .find(|(_, cmd)| *cmd == command)
        .map(|(channel, _)| *channel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn has_58_legacy_channels_with_unique_names() {
        assert_eq!(CHANNEL_COMMANDS.len(), 58);
        let mut channels = HashSet::new();
        let mut commands = HashSet::new();
        for (channel, command) in CHANNEL_COMMANDS {
            assert!(channels.insert(*channel), "重复通道: {channel}");
            assert!(commands.insert(*command), "重复命令: {command}");
        }
    }

    #[test]
    fn command_lookup_is_bidirectional() {
        for (channel, command) in CHANNEL_COMMANDS {
            assert_eq!(command_for(channel), Some(*command));
            assert_eq!(channel_for(command), Some(*channel));
        }
    }

    #[test]
    fn fs_channels_are_unique_and_mapped() {
        assert_eq!(FS_CHANNEL_COMMANDS.len(), 11);
        let mut channels = HashSet::new();
        let mut commands = HashSet::new();
        for (channel, command) in FS_CHANNEL_COMMANDS {
            assert!(channels.insert(*channel), "重复 fs 通道: {channel}");
            assert!(commands.insert(*command), "重复 fs 命令: {command}");
            assert_eq!(fs_command_for(channel), Some(*command));
            // 新增 fs 命令不得与旧 58 通道命令重名
            assert!(channel_for(command).is_none());
        }
    }
}
