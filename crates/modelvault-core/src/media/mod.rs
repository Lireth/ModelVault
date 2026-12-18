//! 封面 / 缩略图 / 远程图片缓存与媒体协议模块（对应旧 `protocol/*` 与
//! `services/civ-cache.js`、`services/thumbs.js`、`services/covers.js` 的图片子集）。
//!
//! - `hash`        SHA-256 / MD5（缓存文件名与 Electron 既有缓存逐位兼容）；
//! - `image`       图片扩展名/魔数/MIME 校验；
//! - `http_cache`  ETag/条件请求/HTTP 日期/缓存策略/代理头白名单；
//! - `civ_cache`   `.modelvault/civcache/` 持久缓存与 FIFO 容量清理；
//! - `thumbs`      `.modelvault/thumbs/` 缩略图生成（image crate）、负缓存、延迟队列；
//! - `mvimg`       本地受控图片协议（realpath 归属/条件请求/二进制响应）；
//! - `civimg`      Civitai 远程图片/视频代理（白名单/并发/去重/负缓存/缓存）；
//! - `response`    协议无关响应模型。

pub mod civ_cache;
pub mod civimg;
pub mod cover;
pub mod hash;
pub mod http_cache;
pub mod image;
pub mod mvimg;
pub mod response;
pub mod storage;
pub mod thumbs;

/// 旧本地图片逻辑协议 scheme（迁移后由媒体传输层兼容其 URL 语义）。
pub const IMAGE_URL_SCHEME: &str = "mvimg";
/// 旧远程图片逻辑协议 scheme。
pub const CIV_IMAGE_URL_SCHEME: &str = "civimg";

pub use civimg::{CivimgService, CivitaiMediaFetcher, FetchedMedia, LiveCivitaiFetcher};
pub use cover::{CoverOutcome, MAX_COVER_BYTES};
pub use mvimg::MvimgService;
pub use response::{ConditionalHeaders, MediaResponse};
pub use thumbs::{GeneratedThumb, ThumbService, ThumbVerdict};
