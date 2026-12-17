//! ModelVault IPC 契约层（Rust 单一来源）。
//!
//! 本 crate 只包含纯数据与契约定义，不依赖 Tauri、不触碰文件系统：
//! - 通道与 Tauri command 名映射（`channels`）
//! - 主进程 → 渲染进程事件名（`events`）
//! - 统一结果 / 错误结构（`result`）
//! - 稳定错误码（`errors`）
//! - 基础 DTO（`dto`）
//!
//! 旧 Electron 的 58 个 invoke 通道与 12 个事件通道名保持不变；Rust 命令函数
//! 使用下划线命名，通过 `command_for` 建立一一映射，前端兼容层据此调用。

pub mod channels;
pub mod dto;
pub mod errors;
pub mod events;
pub mod result;
