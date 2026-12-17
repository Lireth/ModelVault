/**
 * 旧 IPC 通道 ↔ Tauri command 映射（与 `crates/modelvault-ipc/src/channels.rs`
 * 保持一致）。旧通道名作为逻辑契约保留，前端方法名不变。
 */

/** @type {Readonly<Record<string, string>>} */
export const INVOKE_COMMANDS = Object.freeze({
  // 应用域（9）
  'app:getInfo': 'app_get_info',
  'app:reportError': 'app_report_error',
  'app:checkUpdate': 'app_check_update',
  'app:downloadUpdate': 'app_download_update',
  'app:cancelUpdateDownload': 'app_cancel_update_download',
  'app:installUpdate': 'app_install_update',
  'app:openLogs': 'app_open_logs',
  'app:exportDiagnostics': 'app_export_diagnostics',
  'window:setTheme': 'window_set_theme',
  // 存储域（6）
  'models:loadStore': 'models_load_store',
  'models:openLibrary': 'models_open_library',
  'models:getDetail': 'models_get_detail',
  'models:chooseFolder': 'models_choose_folder',
  'models:chooseToolDir': 'models_choose_tool_dir',
  'models:crossLibraryOverview': 'models_cross_library_overview',
  // 设置域（1）
  'settings:update': 'settings_update',
  // 扫描域（4）
  'models:scan': 'models_scan',
  'models:partialScan': 'models_partial_scan',
  'models:cancelScan': 'models_cancel_scan',
  'models:importModels': 'models_import_models',
  // 元数据域（14）
  'models:saveModelData': 'models_save_model_data',
  'models:setMetaFlags': 'models_set_meta_flags',
  'models:setMetaFlagsBulk': 'models_set_meta_flags_bulk',
  'models:recordModelOpen': 'models_record_model_open',
  'models:popupMenu': 'models_popup_menu',
  'models:transferToLibrary': 'models_transfer_to_library',
  'models:transferPrecheck': 'models_transfer_precheck',
  'models:setModelTags': 'models_set_model_tags',
  'models:setModelTagsBulk': 'models_set_model_tags_bulk',
  'models:setModelParamsBulk': 'models_set_model_params_bulk',
  'models:renameTag': 'models_rename_tag',
  'models:removeTag': 'models_remove_tag',
  'models:persistenceStatus': 'models_persistence_status',
  'models:repairMetaStore': 'models_repair_meta_store',
  // 封面域（9）
  'models:uploadCover': 'models_upload_cover',
  'models:pasteCover': 'models_paste_cover',
  'models:setDefaultCover': 'models_set_default_cover',
  'models:deleteCover': 'models_delete_cover',
  'models:clearCovers': 'models_clear_covers',
  'models:clearAllCovers': 'models_clear_all_covers',
  'models:checkHealth': 'models_check_health',
  'models:repairHealth': 'models_repair_health',
  'models:importCover': 'models_import_cover',
  // 文件操作域（7）
  'models:deleteModel': 'models_delete_model',
  'models:reveal': 'models_reveal',
  'models:cancelOp': 'models_cancel_op',
  'models:toggleDisabled': 'models_toggle_disabled',
  'models:moveModelTo': 'models_move_model_to',
  'models:sendToToolDir': 'models_send_to_tool_dir',
  'models:organizeByTags': 'models_organize_by_tags',
  // 备份与导出域（3）
  'models:exportBackup': 'models_export_backup',
  'models:importBackup': 'models_import_backup',
  'models:exportModelList': 'models_export_model_list',
  // Civitai 域（5）
  'models:civitaiIdentify': 'models_civitai_identify',
  'models:civitaiCategory': 'models_civitai_category',
  'models:civitaiComplete': 'models_civitai_complete',
  'models:civitaiImportImages': 'models_civitai_import_images',
  'models:warmupHash': 'models_warmup_hash',
})

/**
 * 当前 Rust 后端已注册实现的通道集合。
 * 其余通道在适配层快速返回 `{ error, code: 'E_UNSUPPORTED' }`，
 * 不调用未注册命令；随迁移阶段推进逐步移入本集合。
 */
export const IMPLEMENTED_CHANNELS = new Set([
  'app:getInfo',
  'app:reportError',
  'window:setTheme',
  'models:loadStore',
  'models:chooseFolder',
  'settings:update',
])

/** 旧事件通道（与 `crates/modelvault-ipc/src/events.rs` 一致）。 */
export const EVENT_CHANNELS = Object.freeze([
  'app:updateProgress',
  'app:updateAvailable',
  'models:scanProgress',
  'models:menuAction',
  'models:thumbsReady',
  'models:storeError',
  'models:fsChanged',
  'models:warmupProgress',
  'models:watcherStopped',
  'models:transferProgress',
  'models:importProgress',
  'models:backupProgress',
])

/** 内部事件（仅兼容层/基础环境使用，不进入旧业务订阅白名单契约）。 */
export const INTERNAL_EVENTS = Object.freeze([
  'internal:ready',
  'internal:test',
  'fs:copyProgress',
  'fs:walkProgress',
])

export const EVENT_CHANNEL_SET = new Set([
  ...EVENT_CHANNELS,
  ...INTERNAL_EVENTS,
])
