//! 封面 / 缩略图 / 远程图片缓存与媒体传输模块入口（后续迁移）。

/// 旧本地图片逻辑协议 scheme（迁移后由媒体传输层兼容其 URL 语义）。
pub const IMAGE_URL_SCHEME: &str = "mvimg";
/// 旧远程图片逻辑协议 scheme。
pub const CIV_IMAGE_URL_SCHEME: &str = "civimg";
