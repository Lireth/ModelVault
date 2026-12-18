//! Tauri Commands 注册模块。
//!
//! 命名约定：旧逻辑通道（如 `models:loadStore`）对应下划线命令名
//! （`models_load_store`），映射表见 `modelvault_ipc::channels`。全部 58 个
//! 旧通道均已注册（已迁移/部分迁移/待迁移业务分别见各模块与
//! `modelvault_ipc::contract`）；新增 `fs:*` 通道见 `fs` 模块。

pub mod app;
pub mod backup;
pub mod civitai;
pub mod covers;
pub mod diagnostics;
pub mod dialog;
pub mod files;
pub mod fs;
pub mod health;
pub mod internal;
pub mod library;
pub mod media;
pub mod meta;
pub mod ops;
pub mod pending;
pub mod scan;
pub mod shell;
pub mod store;
pub mod system;
pub mod update;
pub mod window;
