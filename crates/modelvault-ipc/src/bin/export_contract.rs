//! 导出 IPC 契约 JSON（供前端 channels.js 与类型声明使用）。
//! 用法：cargo run -p modelvault-ipc --bin export-contract > src/shared/generated/ipc-contract.json

use modelvault_ipc::contract::{event_channels, fs_contract, legacy_contract};
use modelvault_ipc::result::codes;

fn main() {
    let channels: Vec<_> = legacy_contract()
        .into_iter()
        .map(|c| {
            serde_json::json!({
                "channel": c.channel,
                "command": c.command,
                "status": c.status,
                "reason": c.reason,
            })
        })
        .collect();
    let fs_commands: Vec<_> = fs_contract()
        .into_iter()
        .map(|c| {
            serde_json::json!({
                "channel": c.channel,
                "command": c.command,
                "status": c.status,
            })
        })
        .collect();
    let events: Vec<_> = event_channels()
        .into_iter()
        .map(|channel| {
            serde_json::json!({
                "channel": channel,
            })
        })
        .collect();
    let payload = serde_json::json!({
        "version": 1,
        "legacyChannelCount": channels.len(),
        "channels": channels,
        "fsCommands": fs_commands,
        "events": events,
        "errorCodes": [
            codes::VALIDATION,
            codes::INVALID_ID,
            codes::NOT_IN_ROOT,
            codes::NOT_FOUND,
            codes::OFFLINE,
            codes::BUSY,
            codes::CONFLICT,
            codes::LIMIT,
            codes::UNSUPPORTED,
            codes::PERMISSION,
            codes::IO,
            codes::NETWORK,
            codes::DISABLED,
            codes::SECURITY,
            codes::CANCELED,
            codes::BUSINESS,
            codes::INTERNAL,
            codes::NOT_IMPLEMENTED,
        ],
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&payload).expect("serialize contract")
    );
}
