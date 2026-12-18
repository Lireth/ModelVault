//! 平台与开发/生产环境判断（Rust 侧）。
//!
//! - 开发/生产：`cfg!(debug_assertions)`（与 `tauri dev` / `tauri build` 对应）；
//! - 数据目录：统一走 `modelvault_core::paths`，不使用 Tauri 默认 identifier 路径；
//! - 系统能力按职责拆分子模块：对话框 / 剪贴板辅助 / Shell / 进程 / 安全边界 /
//!   系统信息 / 输入状态；窗口相关逻辑在 `crate::window`。

pub mod clipboard;
pub mod dialog;
pub mod process;
pub mod security;
pub mod shell;
pub mod system_info;

/// 应用版本号（与 package.json / tauri.conf.json 对齐）。
pub fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// 是否开发构建。
///
/// 与 `tauri::is_dev()` 对齐（由 `custom-protocol` feature 决定）：`tauri build`
/// 会启用该 feature 进入生产模式；`cargo build` 无论 debug/release 均按开发模式
/// 加载 `devUrl`，此时必须允许开发服务器导航。
pub fn is_dev() -> bool {
    tauri::is_dev()
}

/// 运行环境名称（用于日志/诊断）。
pub fn build_mode() -> &'static str {
    if is_dev() {
        "dev"
    } else {
        "release"
    }
}

/// 宿主平台标识（与旧 `process.platform` 取词习惯对齐）。
pub fn platform_name() -> &'static str {
    std::env::consts::OS
}

/// 拖放/快捷键场景的修饰键状态（Windows 通过 GetAsyncKeyState 读取全局按键态）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModifierState {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// 读取当前修饰键按下状态（仅用于拖放时判断 Shift 移动语义）。
pub fn modifier_state() -> ModifierState {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_CONTROL, VK_MENU, VK_SHIFT,
        };
        const PRESSED: u16 = 0x8000;
        let pressed = |vk: i32| -> bool {
            let state = unsafe { GetAsyncKeyState(vk) };
            (state as u16 & PRESSED) != 0
        };
        ModifierState {
            shift: pressed(VK_SHIFT as i32),
            ctrl: pressed(VK_CONTROL as i32),
            alt: pressed(VK_MENU as i32),
        }
    }
    #[cfg(not(windows))]
    {
        ModifierState::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_state_is_serializable_and_key_names_match_frontend() {
        let state = ModifierState {
            shift: true,
            ctrl: false,
            alt: true,
        };
        let value = serde_json::to_value(state).expect("serialize");
        assert_eq!(value["shift"], true);
        assert_eq!(value["ctrl"], false);
        assert_eq!(value["alt"], true);
    }
}
