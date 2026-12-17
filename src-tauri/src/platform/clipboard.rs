//! 剪贴板辅助（图像编码与体积边界）。
//!
//! 读写动作由 `commands::system` 经官方 `tauri-plugin-clipboard-manager` 执行；
//! 本模块只放无系统依赖的纯逻辑（PNG 编码、上限校验），便于单元测试。
//! 上限与旧 Electron 封面链路 `MAX_COVER_BYTES`（50MB）保持一致，防止超大
//! 位图经剪贴板入口造成内存/磁盘滥用。

/// 剪贴板图片最大像素字节数（RGBA 原始数据上限，约 50MB）。
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 50 * 1024 * 1024;

/// 剪贴板文本最大字符数（1,000,000）：防止渲染层经剪贴板通道灌入超大文本。
pub const MAX_CLIPBOARD_TEXT_CHARS: usize = 1_000_000;

/// 将 RGBA 像素编码为 PNG 字节（供封面粘贴等后续业务复用）。
pub fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("图片尺寸无效".to_string());
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "图片尺寸过大".to_string())?;
    if rgba.len() != expected {
        return Err("图片像素数据长度不匹配".to_string());
    }
    if rgba.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err("剪贴板图片过大".to_string());
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|err| format!("PNG 头写入失败: {err}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|err| format!("PNG 数据写入失败: {err}"))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_rgba_as_png() {
        let rgba = [255u8, 0, 0, 255];
        let png = encode_png_rgba(1, 1, &rgba).expect("encode");
        assert!(png.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
    }

    #[test]
    fn rejects_invalid_dimensions_or_length() {
        assert!(encode_png_rgba(0, 1, &[]).is_err());
        assert!(encode_png_rgba(2, 2, &[0; 4]).is_err());
    }
}
