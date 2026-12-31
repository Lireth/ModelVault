//! 渲染层心跳看门狗：心跳超时检测、自动重载与退避重试、放弃提示。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

use crate::state::AppState;

use super::now_ms;

const RENDERER_HEARTBEAT_INTERVAL_MS: u64 = 5_000;
const RENDERER_HEARTBEAT_STALE_MS: u64 = 30_000;
const RENDERER_SUSPEND_GAP_MS: u64 = 15_000;
const RENDERER_RELOAD_MAX: u32 = 2;
const RENDERER_RELOAD_DELAY_MS: u64 = 1_000;
const RENDERER_SURVIVAL_RESET_MS: u64 = 10_000;
const RENDERER_RECOVER_TOTAL_MAX: u32 = 20;

#[derive(Default)]
struct RendererWatchdogState {
    consecutive: u32,
    total_recovered: u32,
    last_recovery_at: Option<Instant>,
    waiting_dialog: bool,
}

enum RendererRecoveryAction {
    Reload {
        delay: Duration,
        consecutive: u32,
        total: u32,
    },
    GiveUp(u32),
}

fn spawn_renderer_give_up_dialog(
    app: AppHandle,
    count: u32,
    wd_state: Arc<Mutex<RendererWatchdogState>>,
) {
    tauri::async_runtime::spawn(async move {
        let parent = app.get_webview_window("main");
        let response = crate::platform::dialog::show_message(
            &app,
            parent.as_ref(),
            "模匣",
            &format!("渲染进程连续异常退出（{count} 次）"),
            Some("自动恢复未成功。可重新加载页面（界面状态会从本地索引恢复），或退出应用。"),
            tauri_plugin_dialog::MessageDialogKind::Error,
            crate::platform::dialog::MessageButtons::Confirm {
                ok: "重新加载".to_string(),
                cancel: "退出".to_string(),
            },
        )
        .await;
        if response == 0 {
            {
                let mut wd = wd_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                wd.consecutive = 0;
                wd.waiting_dialog = false;
            }
            app.state::<AppState>().touch_renderer_heartbeat();
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.reload();
            }
        } else {
            app.exit(0);
        }
    });
}

/// 渲染进程存活监控（WebView2 崩溃/卡死自动恢复）：
/// 渲染层每 5s 经 `internal_renderer_heartbeat` 上报心跳；窗口可见且超过
/// 30s 无心跳视为渲染进程失联，按 1s×次数退避自动重载（至多 2 次），
/// 连续超限或会话累计达 20 次弹原生框交用户决策（对齐旧 OPT-12 编排）。
/// 系统休眠/挂起恢复（监控 tick 间隔异常拉长）重置心跳基准，避免误判。
pub fn schedule_renderer_watchdog(app: AppHandle) {
    let wd_state = Arc::new(Mutex::new(RendererWatchdogState::default()));
    tauri::async_runtime::spawn(async move {
        let mut last_tick = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(RENDERER_HEARTBEAT_INTERVAL_MS)).await;
            let gap = last_tick.elapsed();
            last_tick = Instant::now();
            if gap.as_millis() as u64 > RENDERER_SUSPEND_GAP_MS {
                app.state::<AppState>().touch_renderer_heartbeat();
                continue;
            }
            let Some(window) = app.get_webview_window("main") else {
                continue;
            };
            if !window.is_visible().unwrap_or(true) || window.is_minimized().unwrap_or(false) {
                continue;
            }
            let now = now_ms();
            let last_hb = app.state::<AppState>().renderer_heartbeat_ms();
            let age = now.saturating_sub(last_hb);
            let action = {
                let mut wd = wd_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if wd.waiting_dialog {
                    None
                } else if age < RENDERER_HEARTBEAT_STALE_MS {
                    if wd.consecutive > 0 {
                        if let Some(at) = wd.last_recovery_at {
                            if at.elapsed() >= Duration::from_millis(RENDERER_SURVIVAL_RESET_MS) {
                                wd.consecutive = 0;
                            }
                        }
                    }
                    None
                } else {
                    wd.consecutive += 1;
                    if wd.consecutive > RENDERER_RELOAD_MAX
                        || wd.total_recovered >= RENDERER_RECOVER_TOTAL_MAX
                    {
                        wd.waiting_dialog = true;
                        Some(RendererRecoveryAction::GiveUp(wd.consecutive))
                    } else {
                        let delay =
                            Duration::from_millis(RENDERER_RELOAD_DELAY_MS * wd.consecutive as u64);
                        wd.total_recovered += 1;
                        wd.last_recovery_at = Some(Instant::now());
                        Some(RendererRecoveryAction::Reload {
                            delay,
                            consecutive: wd.consecutive,
                            total: wd.total_recovered,
                        })
                    }
                }
            };
            match action {
                None => {}
                Some(RendererRecoveryAction::GiveUp(count)) => {
                    eprintln!("[ModelVault] 渲染进程自动恢复放弃（连续 {count} 次），交由用户决策");
                    spawn_renderer_give_up_dialog(app.clone(), count, wd_state.clone());
                }
                Some(RendererRecoveryAction::Reload {
                    delay,
                    consecutive,
                    total,
                }) => {
                    eprintln!(
                        "[ModelVault] 渲染进程心跳丢失，准备恢复：重载页面（第 {consecutive}/{RENDERER_RELOAD_MAX} 次，累计 {total}）"
                    );
                    tokio::time::sleep(delay).await;
                    app.state::<AppState>().touch_renderer_heartbeat();
                    if let Some(window) = app.get_webview_window("main") {
                        let _ = window.reload();
                    }
                }
            }
        }
    });
}
