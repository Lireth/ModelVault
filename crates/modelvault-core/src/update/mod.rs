//! 应用内更新模块入口（检查、下载、SHA256/Authenticode 校验、拉起安装）。

/// 更新检查仓库（与旧 `updater.js` 一致）。
pub const UPDATE_REPO: &str = "Lireth/ModelVault";
/// 更新包体积上限（600MB，与旧 `update-download.js` 一致）。
pub const MAX_UPDATE_BYTES: u64 = 600 * 1024 * 1024;
