//! ModelVault 业务核心层（纯 Rust，不依赖 Tauri）。
//!
//! 当前为 Tauri 基础环境阶段：先建立模块入口与数据路径/原子写基础能力；
//! 后续按迁移计划逐模块落地原有业务规则（设置、元数据、索引、扫描、装饰、
//! 媒体、备份、监控、哈希、网络、Civitai、更新、诊断）。

pub mod archive;
pub mod backup;
pub mod files;
pub mod fs;
pub mod media;
pub mod net;
pub mod overview;
pub mod paths;
pub mod scan;
pub mod settings;
pub mod store;
pub mod transfer;
pub mod update;
