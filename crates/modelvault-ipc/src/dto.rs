//! 基础 DTO（与旧 Electron 响应形状保持一致）。
//!
//! 当前阶段只包含壳层启动所需类型；后续业务模块迁移时在此目录继续补充
//! 请求/响应/事件 DTO，并通过生成流程导出到前端 `shared/generated`。

use serde::{Deserialize, Serialize};

/// `app:getInfo` 响应（旧字段不变，新增 `tauri` 便于诊断）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    pub electron: String,
    pub chrome: String,
    pub node: String,
    pub platform: String,
    pub tauri: String,
}

/// 基础测试命令响应。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PingResponse {
    pub pong: bool,
    pub message: String,
    pub version: String,
    pub is_dev: bool,
    pub user_data_dir: String,
    pub timestamp_ms: u64,
}

/// `settings:update` 响应。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingsResponse {
    pub settings: serde_json::Value,
}
