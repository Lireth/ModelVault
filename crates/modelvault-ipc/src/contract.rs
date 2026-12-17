//! IPC 迁移契约与覆盖率元数据（58 个旧通道的后端迁移状态）。

use serde::Serialize;

use crate::channels::{CHANNEL_COMMANDS, FS_CHANNEL_COMMANDS};
use crate::events::ALL_EVENT_CHANNELS;

/// 后端业务迁移状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BackendStatus {
    /// 通信层 + 业务后端均已迁移并验证。
    Implemented,
    /// 通信层已迁移，业务能力按子集真实实现，未实现部分在文档中显式标注。
    Partial,
    /// 通信层已建立（命令注册/参数校验/错误结构/前端封装），业务后端待迁移。
    Pending,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelContract {
    pub channel: &'static str,
    pub command: &'static str,
    pub status: BackendStatus,
    pub reason: Option<&'static str>,
}

fn reason_for(channel: &str) -> Option<&'static str> {
    if channel.starts_with("models:civitai") || channel == "models:warmupHash" {
        return Some("Civitai 网络/哈希预热服务尚未迁移到 Rust");
    }
    if channel.starts_with("models:importBackup")
        || channel.starts_with("models:exportBackup")
        || channel.starts_with("models:exportModelList")
    {
        return Some("备份/恢复/清单导出服务尚未迁移到 Rust");
    }
    if channel.starts_with("models:scan")
        || channel.starts_with("models:partialScan")
        || channel.starts_with("models:cancelScan")
        || channel.starts_with("models:importModels")
    {
        return Some("扫描/装饰/索引/导入服务尚未迁移到 Rust");
    }
    if channel.starts_with("models:saveModelData")
        || channel.starts_with("models:setMeta")
        || channel.starts_with("models:recordModelOpen")
        || channel.starts_with("models:popupMenu")
        || channel.starts_with("models:transfer")
        || channel.starts_with("models:renameTag")
        || channel.starts_with("models:removeTag")
        || channel.starts_with("models:persistenceStatus")
        || channel.starts_with("models:repairMetaStore")
    {
        return Some("元数据存储/批量/跨库传输/持久化状态服务尚未迁移到 Rust");
    }
    if channel.starts_with("models:uploadCover")
        || channel.starts_with("models:pasteCover")
        || channel.starts_with("models:setDefaultCover")
        || channel.starts_with("models:deleteCover")
        || channel.starts_with("models:clearCover")
        || channel.starts_with("models:clearAllCovers")
        || channel.starts_with("models:checkHealth")
        || channel.starts_with("models:repairHealth")
        || channel.starts_with("models:importCover")
    {
        return Some("封面/缩略图/库体检服务尚未迁移到 Rust");
    }
    if channel.starts_with("models:deleteModel")
        || channel.starts_with("models:reveal")
        || channel.starts_with("models:toggleDisabled")
        || channel.starts_with("models:moveModelTo")
        || channel.starts_with("models:sendToToolDir")
        || channel.starts_with("models:organizeByTags")
    {
        return Some("文件业务操作（回收站/移动/整理/工具目录）尚未迁移到 Rust");
    }
    if channel == "app:checkUpdate"
        || channel == "app:downloadUpdate"
        || channel == "app:cancelUpdateDownload"
        || channel == "app:installUpdate"
    {
        return Some("更新检查/下载/验签/安装服务尚未迁移到 Rust");
    }
    if channel == "app:exportDiagnostics" {
        return Some("诊断包聚合/脱敏/zip 服务尚未迁移到 Rust");
    }
    if channel == "models:openLibrary"
        || channel == "models:getDetail"
        || channel == "models:chooseFolder"
        || channel == "models:chooseToolDir"
        || channel == "models:crossLibraryOverview"
    {
        return Some("库会话/详情/跨库总览/原生目录对话框服务尚未迁移到 Rust");
    }
    None
}

fn status_for(channel: &str) -> (BackendStatus, Option<&'static str>) {
    match channel {
        "app:getInfo"
        | "app:reportError"
        | "app:openLogs"
        | "window:setTheme"
        | "models:cancelOp"
        | "models:chooseFolder"
        | "models:chooseToolDir"
        | "models:exportModelList"
        | "models:reveal" => (BackendStatus::Implemented, None),
        "settings:update" => (
            BackendStatus::Partial,
            Some("设置文件读写已迁移；完整规范化/损坏恢复/写盘重试与监控联动待迁移"),
        ),
        "models:loadStore" => (
            BackendStatus::Partial,
            Some("设置与索引基础读取已迁移；索引增量日志回放/元数据覆盖/预热与监控联动待迁移"),
        ),
        _ => (
            BackendStatus::Pending,
            reason_for(channel).or(Some("业务后端尚未迁移到 Rust")),
        ),
    }
}

/// 58 个旧通道的迁移契约清单（与 `CHANNEL_COMMANDS` 一一对应）。
pub fn legacy_contract() -> Vec<ChannelContract> {
    CHANNEL_COMMANDS
        .iter()
        .map(|(channel, command)| {
            let (status, reason) = status_for(channel);
            ChannelContract {
                channel,
                command,
                status,
                reason,
            }
        })
        .collect()
}

/// 新增 fs 通道契约（均已实现）。
pub fn fs_contract() -> Vec<ChannelContract> {
    FS_CHANNEL_COMMANDS
        .iter()
        .map(|(channel, command)| ChannelContract {
            channel,
            command,
            status: BackendStatus::Implemented,
            reason: None,
        })
        .collect()
}

/// 事件通道清单（主进程 → 渲染进程）。
pub fn event_channels() -> Vec<&'static str> {
    ALL_EVENT_CHANNELS
        .iter()
        .copied()
        .chain(["fs:copyProgress", "fs:walkProgress"])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result::codes;

    #[test]
    fn contract_covers_all_legacy_channels_once() {
        let contract = legacy_contract();
        assert_eq!(contract.len(), 58);
        let implemented = contract
            .iter()
            .filter(|c| c.status == BackendStatus::Implemented)
            .count();
        let partial = contract
            .iter()
            .filter(|c| c.status == BackendStatus::Partial)
            .count();
        let pending = contract
            .iter()
            .filter(|c| c.status == BackendStatus::Pending)
            .count();
        assert_eq!(implemented + partial + pending, 58);
        assert_eq!(implemented, 9);
        assert_eq!(partial, 2);
        for item in &contract {
            assert!(!item.command.is_empty());
            if item.status == BackendStatus::Pending {
                assert!(
                    item.reason.is_some(),
                    "pending 通道需标注原因: {}",
                    item.channel
                );
            }
        }
        assert_eq!(fs_contract().len(), FS_CHANNEL_COMMANDS.len());
        assert_eq!(event_channels().len(), 14);
        let _ = codes::INTERNAL;
    }

    #[test]
    fn generated_contract_json_matches_registry() {
        let raw = include_str!("../../../src/shared/generated/ipc-contract.json");
        let parsed: serde_json::Value = serde_json::from_str(raw).expect("contract json");
        assert_eq!(parsed["version"], 1);
        let channels = parsed["channels"].as_array().expect("channels array");
        let expected = legacy_contract();
        assert_eq!(channels.len(), expected.len());
        for (actual, spec) in channels.iter().zip(expected.iter()) {
            assert_eq!(actual["channel"], spec.channel);
            assert_eq!(actual["command"], spec.command);
            let status = match spec.status {
                BackendStatus::Implemented => "implemented",
                BackendStatus::Partial => "partial",
                BackendStatus::Pending => "pending",
            };
            assert_eq!(actual["status"], status);
            assert_eq!(
                actual["reason"].as_str(),
                spec.reason,
                "reason 不一致: {}",
                spec.channel
            );
        }
        let events = parsed["events"].as_array().expect("events array");
        let expected_events = event_channels();
        assert_eq!(events.len(), expected_events.len());
        for (actual, expected) in events.iter().zip(expected_events.iter()) {
            assert_eq!(actual["channel"].as_str(), Some(*expected));
        }
        let fs_commands = parsed["fsCommands"].as_array().expect("fsCommands");
        assert_eq!(fs_commands.len(), FS_CHANNEL_COMMANDS.len());
        let error_codes = parsed["errorCodes"].as_array().expect("errorCodes");
        assert!(error_codes
            .iter()
            .any(|code| code.as_str() == Some(codes::NOT_IMPLEMENTED)));
    }
}
