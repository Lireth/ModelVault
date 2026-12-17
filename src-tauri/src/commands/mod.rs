//! Tauri Commands 注册模块。
//!
//! 命名约定：旧逻辑通道（如 `models:loadStore`）对应下划线命令名
//! （`models_load_store`），映射表见 `modelvault_ipc::channels`。每个命令
//! 当前阶段只实现壳层启动最小集合，后续按模块迁移补齐其余通道。

pub mod app;
pub mod fs;
pub mod internal;
pub mod store;
pub mod window;
