//! 主窗口基础装配（后续补齐窗口状态持久化、无边框主题同步、导航拦截、
//! 渲染进程崩溃恢复与退出前落盘编排）。

use tauri::{AppHandle, Manager};

/// 窗口设置阶段调用：确认主窗口存在并输出基础信息。
pub fn on_setup(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window("main") {
        println!(
            "[ModelVault] 主窗口已创建: label={} title={}",
            window.label(),
            window.title().unwrap_or_default()
        );
    } else {
        eprintln!("[ModelVault] 警告：未找到 label=main 的主窗口");
    }
    Ok(())
}
