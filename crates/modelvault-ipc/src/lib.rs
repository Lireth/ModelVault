//! ModelVault IPC 契约层（Rust 单一来源）。
//!
//! 本 crate 只包含纯数据与契约定义，不依赖 Tauri、不触碰文件系统：
//! - 通道与 Tauri command 名映射（`channels`）
//! - 主进程 → 渲染进程事件名（`events`）
//! - 统一结果 / 错误结构（`result`）
//! - 稳定错误码（`errors`）
//! - payload 结构校验（`schema`，逐项迁移自旧 `shared/ipc-schema`）
//! - 迁移状态契约（`contract`）
//! - 基础 DTO（`dto`）

pub mod channels;
pub mod contract;
pub mod dto;
pub mod errors;
pub mod events;
pub mod result;
pub mod schema;
