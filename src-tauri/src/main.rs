// 发布版隐藏控制台窗口（与 Electron 打包形态对齐；debug 保留控制台输出）
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    modelvault_lib::run()
}
