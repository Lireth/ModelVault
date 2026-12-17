//! 平台与开发/生产环境判断（Rust 侧）。
//!
//! - 开发/生产：`cfg!(debug_assertions)`（与 `tauri dev` / `tauri build` 对应）；
//! - 数据目录：统一走 `modelvault_core::paths`，不使用 Tauri 默认 identifier 路径；
//! - 后续系统能力（对话框/剪贴板/菜单/进程/显示器/验签）在此目录继续扩展子模块。

/// 应用版本号（与 package.json / tauri.conf.json 对齐）。
pub fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// 是否开发构建。
pub fn is_dev() -> bool {
    cfg!(debug_assertions)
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
