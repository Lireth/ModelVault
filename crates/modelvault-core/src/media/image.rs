//! 图片格式白名单、魔数校验与 MIME 推断（对齐旧 `covers.js` / `http-cache.js`）。

use std::path::Path;

use tokio::io::AsyncReadExt;

/// 支持的图片扩展名（与旧 `scanner/rules.js` 的 IMAGE_EXTENSIONS 一致）。
pub const IMAGE_EXTENSIONS: &[&str] = &[".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp"];

/// 扩展名是否在图片白名单内（大小写不敏感）。
pub fn is_image_extension(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{}", value.to_ascii_lowercase()))
        .unwrap_or_default();
    IMAGE_EXTENSIONS.contains(&ext.as_str())
}

/// 按文件头 12 字节内魔数判断是否为真实图片（对齐旧 `isImageBuffer`）。
pub fn is_image_bytes(buf: &[u8]) -> bool {
    if buf.is_empty() {
        return false;
    }
    // PNG: 89 50 4E 47
    let png =
        buf.len() >= 4 && buf[0] == 0x89 && buf[1] == 0x50 && buf[2] == 0x4e && buf[3] == 0x47;
    // JPEG: FF D8 FF
    let jpeg = buf.len() >= 3 && buf[0] == 0xff && buf[1] == 0xd8 && buf[2] == 0xff;
    // GIF: GIF87a / GIF89a
    let gif = buf.len() >= 6 && (&buf[0..6] == b"GIF87a" || &buf[0..6] == b"GIF89a");
    // BMP: BM
    let bmp = buf.len() >= 2 && &buf[0..2] == b"BM";
    // WEBP: RIFF....WEBP
    let webp = buf.len() >= 12 && &buf[0..4] == b"RIFF" && &buf[8..12] == b"WEBP";
    png || jpeg || gif || bmp || webp
}

/// 按扩展名推断图片 MIME（未知回退 `image/png`，与旧 `imageMimeType` 一致）。
pub fn image_mime_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        _ => "image/png",
    }
}

/// 同步读取文件头校验真实图片（扩展名白名单 + 常规文件 + 12 字节魔数）。
pub fn is_valid_image_file_sync(path: &Path) -> bool {
    if !is_image_extension(path) {
        return false;
    }
    let io_path = crate::paths::io_path(path);
    let Ok(mut file) = std::fs::File::open(&io_path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    use std::io::Read;
    let mut head = [0u8; 12];
    let read = file.read(&mut head).unwrap_or(0);
    if read == 0 {
        return false;
    }
    is_image_bytes(&head[..read.max(0)])
}

/// 异步读取文件头校验真实图片（mvimg 协议热路径使用）。
pub async fn is_valid_image_file(path: &Path) -> bool {
    if !is_image_extension(path) {
        return false;
    }
    let io_path = crate::paths::io_path(path);
    let Ok(mut file) = tokio::fs::File::open(&io_path).await else {
        return false;
    };
    let Ok(meta) = file.metadata().await else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let mut head = [0u8; 12];
    match file.read(&mut head).await {
        Ok(read) if read > 0 => is_image_bytes(&head[..read]),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_detection_accepts_all_supported_formats() {
        assert!(is_image_bytes(&[
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a
        ]));
        assert!(is_image_bytes(&[0xff, 0xd8, 0xff, 0xe0]));
        assert!(is_image_bytes(b"GIF89a......"));
        assert!(is_image_bytes(b"GIF87a......"));
        assert!(is_image_bytes(b"BM......"));
        assert!(is_image_bytes(b"RIFF1234WEBP"));
        assert!(!is_image_bytes(b"<html>not image</html>"));
        assert!(!is_image_bytes(b"RIFF1234WAVE"));
        assert!(!is_image_bytes(b""));
    }

    #[test]
    fn extensions_and_mime_match_whitelist() {
        assert!(is_image_extension(Path::new("C:/x/a.PNG")));
        assert!(is_image_extension(Path::new("a.jpeg")));
        assert!(!is_image_extension(Path::new("a.avif")));
        assert!(!is_image_extension(Path::new("a.safetensors")));
        assert_eq!(image_mime_type(Path::new("a.JPG")), "image/jpeg");
        assert_eq!(image_mime_type(Path::new("a.webp")), "image/webp");
        assert_eq!(image_mime_type(Path::new("a.bin")), "image/png");
    }

    #[test]
    fn file_validation_requires_extension_and_magic() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("cover.png");
        std::fs::write(
            &png,
            [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0],
        )
        .unwrap();
        assert!(is_valid_image_file_sync(&png));

        let fake = dir.path().join("fake.png");
        std::fs::write(&fake, b"not an image").unwrap();
        assert!(!is_valid_image_file_sync(&fake));

        let wrong_ext = dir.path().join("cover.txt");
        std::fs::write(&wrong_ext, [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]).unwrap();
        assert!(!is_valid_image_file_sync(&wrong_ext));
    }

    #[tokio::test]
    async fn async_file_validation_matches_sync() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.jpg");
        tokio::fs::write(&file, [0xff, 0xd8, 0xff, 0xe0])
            .await
            .unwrap();
        assert!(is_valid_image_file(&file).await);
        assert!(!is_valid_image_file(&dir.path().join("missing.jpg")).await);
    }
}
