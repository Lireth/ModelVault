//! 应用设置双层存储模块入口（引导层 + 随库层）。
//!
//! 保持 `%APPDATA%\modelvault\settings.json`（仅引导字段）与
//! `<root>/.modelvault/settings.json`（库层设置）的文件位置与字段格式不变。

pub mod normalize;
pub mod store;

pub use store::SettingsService;

/// 引导层字段清单（与 `src/shared/defaults.js` 一致）。
pub const BOOTSTRAP_SETTING_KEYS: &[&str] = &[
    "modelsFolder",
    "modelsFolders",
    "proxyMode",
    "proxyUrl",
    "toolDir",
];
