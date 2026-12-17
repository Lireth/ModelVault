//! 模型扫描、分类、sidecar 与 safetensors 头部解析模块入口（后续迁移）。

/// 支持扫描的模型扩展名（与 `src/shared/model-extensions.js` 一致）。
pub const MODEL_EXTENSIONS: &[&str] = &[".safetensors", ".ckpt", ".pt", ".pth", ".bin"];
/// 扫描最大递归深度（与旧 scanner/rules.js 一致）。
pub const MAX_SCAN_DEPTH: usize = 8;
