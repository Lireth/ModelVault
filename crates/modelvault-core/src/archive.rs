//! 最小 ZIP 读写实现（支持 stored / deflate，兼容 fflate 产出的备份包）。
//!
//! 用于数据备份恢复与诊断包导出：写入采用本地头 + 中央目录 + EOCD；
//! 读取以中央目录为准（兼容 data descriptor 形态），逐条解压并校验
//! CRC32/大小/总量上限。

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crc32fast::Hasher;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;

fn dos_time_date() -> (u16, u16) {
    // 固定合法 DOS 时间（1980-01-01 00:00），与内容无关
    (0, 0x0021)
}

#[derive(Clone)]
struct CentralRecord {
    name: String,
    method: u16,
    flags: u16,
    crc32: u32,
    comp_size: u64,
    uncomp_size: u64,
    local_offset: u64,
}

/// 流式 ZIP 写入器（一次只持有一个条目数据块）。
pub struct ZipWriter {
    file: File,
    records: Vec<CentralRecord>,
    offset: u64,
    finished: bool,
}

impl ZipWriter {
    pub fn new(path: &Path) -> Result<Self, String> {
        let file = File::create(crate::paths::io_path(path))
            .map_err(|err| format!("创建压缩包失败: {err}"))?;
        Ok(Self {
            file,
            records: Vec::new(),
            offset: 0,
            finished: false,
        })
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.file
            .write_all(bytes)
            .map_err(|err| format!("写入压缩包失败: {err}"))?;
        self.offset += bytes.len() as u64;
        Ok(())
    }

    fn begin_entry(&mut self, name: &str, method: u16) -> Result<(u64, u16), String> {
        let encoded = name.as_bytes();
        if encoded.len() > u16::MAX as usize {
            return Err("压缩包条目名过长".to_string());
        }
        let local_offset = self.offset;
        let (time, date) = dos_time_date();
        let mut header = Vec::with_capacity(30 + encoded.len());
        header.extend_from_slice(&LOCAL_SIG.to_le_bytes());
        header.extend_from_slice(&20u16.to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes()); // flags
        header.extend_from_slice(&method.to_le_bytes());
        header.extend_from_slice(&time.to_le_bytes());
        header.extend_from_slice(&date.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes()); // crc placeholder
        header.extend_from_slice(&0u32.to_le_bytes()); // comp size placeholder
        header.extend_from_slice(&0u32.to_le_bytes()); // uncomp placeholder
        header.extend_from_slice(&(encoded.len() as u16).to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes()); // extra
        header.extend_from_slice(encoded);
        self.write_all(&header)?;
        Ok((local_offset, encoded.len() as u16))
    }

    fn finish_entry(
        &mut self,
        name: &str,
        method: u16,
        comp_size: u64,
        uncomp_size: u64,
        crc32: u32,
    ) -> Result<(), String> {
        self.records.push(CentralRecord {
            name: name.to_string(),
            method,
            flags: 0,
            crc32,
            comp_size,
            uncomp_size,
            local_offset: self.offset.saturating_sub(comp_size),
        });
        Ok(())
    }

    /// 写入字节条目。
    pub fn add_bytes(&mut self, name: &str, data: &[u8], compress: bool) -> Result<(), String> {
        if data.len() > u32::MAX as usize {
            return Err("条目超过 4GB，无法写入 ZIP".to_string());
        }
        let method: u16 = if compress { 8 } else { 0 };
        let (local_offset, _name_len) = self.begin_entry(name, method)?;
        let mut hasher = Hasher::new();
        hasher.update(data);
        let crc = hasher.finalize();
        let comp_size;
        if compress {
            let start = self.offset;
            {
                let mut encoder = DeflateEncoder::new(&mut self.file, Compression::new(6));
                encoder
                    .write_all(data)
                    .map_err(|err| format!("压缩写入失败: {err}"))?;
                encoder
                    .finish()
                    .map_err(|err| format!("压缩收尾失败: {err}"))?;
            }
            let pos = self
                .file
                .stream_position()
                .map_err(|err| format!("压缩流定位失败: {err}"))?;
            self.offset = pos;
            comp_size = self.offset - start;
        } else {
            self.write_all(data)?;
            comp_size = data.len() as u64;
        }
        self.patch_local_header(local_offset, crc, comp_size as u32, data.len() as u32)?;
        self.records.push(CentralRecord {
            name: name.to_string(),
            method,
            flags: 0,
            crc32: crc,
            comp_size,
            uncomp_size: data.len() as u64,
            local_offset,
        });
        Ok(())
    }

    /// 流式写入文件条目（只占用单个读块内存）。
    pub fn add_file(&mut self, name: &str, path: &Path, compress: bool) -> Result<(), String> {
        let mut source = File::open(crate::paths::io_path(path))
            .map_err(|err| format!("读取备份源文件失败: {err}"))?;
        let metadata = source
            .metadata()
            .map_err(|err| format!("读取备份源文件属性失败: {err}"))?;
        if metadata.len() > u32::MAX as u64 {
            return Err("文件超过 4GB，无法写入 ZIP".to_string());
        }
        let method: u16 = if compress { 8 } else { 0 };
        let (local_offset, _name_len) = self.begin_entry(name, method)?;
        let mut hasher = Hasher::new();
        let mut uncomp_total: u64 = 0;
        let data_start = self.offset;
        if compress {
            {
                let mut encoder = DeflateEncoder::new(&mut self.file, Compression::new(6));
                let mut buffer = vec![0u8; 512 * 1024];
                loop {
                    let read = source
                        .read(&mut buffer)
                        .map_err(|err| format!("读取备份源文件失败: {err}"))?;
                    if read == 0 {
                        break;
                    }
                    hasher.update(&buffer[..read]);
                    uncomp_total += read as u64;
                    encoder
                        .write_all(&buffer[..read])
                        .map_err(|err| format!("压缩写入失败: {err}"))?;
                }
                encoder
                    .finish()
                    .map_err(|err| format!("压缩收尾失败: {err}"))?;
            }
            let file_len = self
                .file
                .stream_position()
                .map_err(|err| format!("压缩流定位失败: {err}"))?;
            self.offset = file_len;
        } else {
            let mut buffer = vec![0u8; 512 * 1024];
            loop {
                let read = source
                    .read(&mut buffer)
                    .map_err(|err| format!("读取备份源文件失败: {err}"))?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
                uncomp_total += read as u64;
                self.write_all(&buffer[..read])?;
            }
        }
        let comp_size = self.offset - data_start;
        let crc = hasher.finalize();
        self.patch_local_header(local_offset, crc, comp_size as u32, uncomp_total as u32)?;
        self.records.push(CentralRecord {
            name: name.to_string(),
            method,
            flags: 0,
            crc32: crc,
            comp_size,
            uncomp_size: uncomp_total,
            local_offset,
        });
        Ok(())
    }

    fn patch_local_header(
        &mut self,
        local_offset: u64,
        crc: u32,
        comp_size: u32,
        uncomp_size: u32,
    ) -> Result<(), String> {
        let end = self.offset;
        self.file
            .seek(SeekFrom::Start(local_offset + 14))
            .map_err(|err| format!("压缩包定位失败: {err}"))?;
        self.file
            .write_all(&crc.to_le_bytes())
            .map_err(|err| format!("压缩包头更新失败: {err}"))?;
        self.file
            .write_all(&comp_size.to_le_bytes())
            .map_err(|err| format!("压缩包头更新失败: {err}"))?;
        self.file
            .write_all(&uncomp_size.to_le_bytes())
            .map_err(|err| format!("压缩包头更新失败: {err}"))?;
        self.file
            .seek(SeekFrom::Start(end))
            .map_err(|err| format!("压缩包定位失败: {err}"))?;
        Ok(())
    }

    /// 完成压缩包（写中央目录 + EOCD）。
    pub fn finish(mut self) -> Result<(), String> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        if self.records.len() > u16::MAX as usize {
            return Err("压缩包条目过多".to_string());
        }
        let central_start = self.offset;
        let (time, date) = dos_time_date();
        let records = self.records.clone();
        for record in &records {
            let name_bytes = record.name.as_bytes();
            let mut header = Vec::with_capacity(46 + name_bytes.len());
            header.extend_from_slice(&CENTRAL_SIG.to_le_bytes());
            header.extend_from_slice(&20u16.to_le_bytes());
            header.extend_from_slice(&20u16.to_le_bytes());
            header.extend_from_slice(&record.flags.to_le_bytes());
            header.extend_from_slice(&record.method.to_le_bytes());
            header.extend_from_slice(&time.to_le_bytes());
            header.extend_from_slice(&date.to_le_bytes());
            header.extend_from_slice(&record.crc32.to_le_bytes());
            header.extend_from_slice(&(record.comp_size as u32).to_le_bytes());
            header.extend_from_slice(&(record.uncomp_size as u32).to_le_bytes());
            header.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes());
            header.extend_from_slice(&0u32.to_le_bytes());
            header.extend_from_slice(&(record.local_offset as u32).to_le_bytes());
            header.extend_from_slice(name_bytes);
            self.write_all(&header)?;
        }
        let central_size = self.offset - central_start;
        let mut eocd = Vec::with_capacity(22);
        eocd.extend_from_slice(&EOCD_SIG.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        eocd.extend_from_slice(&(self.records.len() as u16).to_le_bytes());
        eocd.extend_from_slice(&(self.records.len() as u16).to_le_bytes());
        eocd.extend_from_slice(&(central_size as u32).to_le_bytes());
        eocd.extend_from_slice(&(central_start as u32).to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        self.write_all(&eocd)?;
        self.file
            .flush()
            .map_err(|err| format!("压缩包落盘失败: {err}"))?;
        Ok(())
    }
}

/// 已解析的 ZIP 条目（中央目录记录）。
#[derive(Debug, Clone)]
pub struct ZipEntryInfo {
    pub name: String,
    pub method: u16,
    pub crc32: u32,
    pub comp_size: u64,
    pub uncomp_size: u64,
    data_offset: u64,
}

/// 读取 ZIP 中央目录（不加载数据）。
pub fn read_zip_entries(path: &Path) -> Result<Vec<ZipEntryInfo>, String> {
    let mut file =
        File::open(crate::paths::io_path(path)).map_err(|err| format!("打开压缩包失败: {err}"))?;
    let len = file
        .metadata()
        .map_err(|err| format!("读取压缩包属性失败: {err}"))?
        .len();
    if len < 22 {
        return Err("压缩包格式无效".to_string());
    }
    let tail_len = len.min(22 + 65_535 + 1024);
    file.seek(SeekFrom::Start(len - tail_len))
        .map_err(|err| format!("压缩包定位失败: {err}"))?;
    let mut tail = vec![0u8; tail_len as usize];
    file.read_exact(&mut tail)
        .map_err(|err| format!("读取压缩包目录失败: {err}"))?;
    let mut eocd_pos = None;
    for idx in (0..tail.len().saturating_sub(21)).rev() {
        if u32::from_le_bytes([tail[idx], tail[idx + 1], tail[idx + 2], tail[idx + 3]]) == EOCD_SIG
        {
            eocd_pos = Some(idx);
            break;
        }
    }
    let Some(pos) = eocd_pos else {
        return Err("压缩包缺少结束记录".to_string());
    };
    let total_entries = u16::from_le_bytes([tail[pos + 10], tail[pos + 11]]) as usize;
    let cd_size = u32::from_le_bytes([
        tail[pos + 12],
        tail[pos + 13],
        tail[pos + 14],
        tail[pos + 15],
    ]) as u64;
    let cd_offset = u32::from_le_bytes([
        tail[pos + 16],
        tail[pos + 17],
        tail[pos + 18],
        tail[pos + 19],
    ]) as u64;
    if total_entries > 20_000 {
        return Err("压缩包条目数量超限".to_string());
    }
    if cd_offset + cd_size > len {
        return Err("压缩包目录越界".to_string());
    }
    file.seek(SeekFrom::Start(cd_offset))
        .map_err(|err| format!("压缩包目录定位失败: {err}"))?;
    let mut central = vec![0u8; cd_size as usize];
    file.read_exact(&mut central)
        .map_err(|err| format!("读取压缩包目录失败: {err}"))?;
    let mut entries = Vec::new();
    let mut cursor = 0usize;
    while cursor + 46 <= central.len() && entries.len() < total_entries {
        if u32::from_le_bytes([
            central[cursor],
            central[cursor + 1],
            central[cursor + 2],
            central[cursor + 3],
        ]) != CENTRAL_SIG
        {
            break;
        }
        let flags = u16::from_le_bytes([central[cursor + 8], central[cursor + 9]]);
        let method = u16::from_le_bytes([central[cursor + 10], central[cursor + 11]]);
        let crc32 = u32::from_le_bytes([
            central[cursor + 16],
            central[cursor + 17],
            central[cursor + 18],
            central[cursor + 19],
        ]);
        let comp_size = u32::from_le_bytes([
            central[cursor + 20],
            central[cursor + 21],
            central[cursor + 22],
            central[cursor + 23],
        ]) as u64;
        let uncomp_size = u32::from_le_bytes([
            central[cursor + 24],
            central[cursor + 25],
            central[cursor + 26],
            central[cursor + 27],
        ]) as u64;
        let name_len = u16::from_le_bytes([central[cursor + 28], central[cursor + 29]]) as usize;
        let extra_len = u16::from_le_bytes([central[cursor + 30], central[cursor + 31]]) as usize;
        let comment_len = u16::from_le_bytes([central[cursor + 32], central[cursor + 33]]) as usize;
        let local_offset = u32::from_le_bytes([
            central[cursor + 42],
            central[cursor + 43],
            central[cursor + 44],
            central[cursor + 45],
        ]) as u64;
        let name_start = cursor + 46;
        if name_start + name_len > central.len() {
            return Err("压缩包条目名越界".to_string());
        }
        let name =
            String::from_utf8_lossy(&central[name_start..name_start + name_len]).into_owned();
        cursor = name_start + name_len + extra_len + comment_len;
        if flags & 1 != 0 {
            return Err("不支持加密 ZIP 条目".to_string());
        }
        // 解析本地头取数据偏移
        file.seek(SeekFrom::Start(local_offset))
            .map_err(|err| format!("压缩包条目定位失败: {err}"))?;
        let mut local = [0u8; 30];
        file.read_exact(&mut local)
            .map_err(|err| format!("读取压缩包条目头失败: {err}"))?;
        if u32::from_le_bytes([local[0], local[1], local[2], local[3]]) != LOCAL_SIG {
            return Err("压缩包条目头损坏".to_string());
        }
        let local_name_len = u16::from_le_bytes([local[26], local[27]]) as u64;
        let local_extra_len = u16::from_le_bytes([local[28], local[29]]) as u64;
        let data_offset = local_offset + 30 + local_name_len + local_extra_len;
        entries.push(ZipEntryInfo {
            name,
            method,
            crc32,
            comp_size,
            uncomp_size,
            data_offset,
        });
    }
    Ok(entries)
}

/// 读取并解压单个条目（校验 CRC32 与声明大小）。
pub fn read_zip_entry(
    path: &Path,
    entry: &ZipEntryInfo,
    max_bytes: u64,
) -> Result<Vec<u8>, String> {
    if entry.uncomp_size > max_bytes {
        return Err(format!("压缩包条目过大: {}", entry.name));
    }
    let mut file =
        File::open(crate::paths::io_path(path)).map_err(|err| format!("打开压缩包失败: {err}"))?;
    file.seek(SeekFrom::Start(entry.data_offset))
        .map_err(|err| format!("压缩包条目定位失败: {err}"))?;
    let mut compressed = vec![0u8; entry.comp_size as usize];
    file.read_exact(&mut compressed)
        .map_err(|err| format!("读取压缩包条目失败: {err}"))?;
    let data = match entry.method {
        0 => compressed,
        8 => {
            let mut decoder = DeflateDecoder::new(&compressed[..]);
            let mut out = Vec::with_capacity(entry.uncomp_size.min(16 * 1024 * 1024) as usize);
            let mut buffer = [0u8; 64 * 1024];
            loop {
                let read = decoder
                    .read(&mut buffer)
                    .map_err(|err| format!("解压条目失败: {err}"))?;
                if read == 0 {
                    break;
                }
                if out.len() + read > max_bytes as usize {
                    return Err(format!("压缩包条目解压超限: {}", entry.name));
                }
                out.extend_from_slice(&buffer[..read]);
            }
            out
        }
        other => return Err(format!("不支持的压缩方式: {other}")),
    };
    if data.len() as u64 != entry.uncomp_size {
        return Err(format!("压缩包条目大小不一致: {}", entry.name));
    }
    let mut hasher = Hasher::new();
    hasher.update(&data);
    if hasher.finalize() != entry.crc32 {
        return Err(format!("压缩包条目校验失败: {}", entry.name));
    }
    Ok(data)
}

/// 读取全部条目到内存（小包/诊断包使用，带总量与单条上限）。
pub fn read_zip_all(
    path: &Path,
    max_total: u64,
    max_entry: u64,
) -> Result<HashMap<String, Vec<u8>>, String> {
    let entries = read_zip_entries(path)?;
    let mut out = HashMap::new();
    let mut total: u64 = 0;
    for entry in &entries {
        total += entry.uncomp_size;
        if total > max_total {
            return Err("压缩包解压总量超限".to_string());
        }
        let data = read_zip_entry(path, entry, max_entry)?;
        out.insert(entry.name.clone(), data);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_bytes_and_files_with_deflate_and_store() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("a.zip");
        let file_path = dir.path().join("cover.bin");
        let file_bytes: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&file_path, &file_bytes).unwrap();
        let mut writer = ZipWriter::new(&zip_path).unwrap();
        writer
            .add_bytes("settings.json", br#"{"theme":"dark"}"#, true)
            .unwrap();
        writer.add_bytes("manifest.json", b"{}", false).unwrap();
        writer
            .add_file("library/covers/c.bin", &file_path, false)
            .unwrap();
        writer.finish().unwrap();

        let entries = read_zip_entries(&zip_path).unwrap();
        assert_eq!(entries.len(), 3);
        let by_name: HashMap<_, _> = entries.iter().map(|e| (e.name.as_str(), e)).collect();
        assert_eq!(
            read_zip_entry(&zip_path, by_name["settings.json"], 1024).unwrap(),
            br#"{"theme":"dark"}"#.to_vec()
        );
        assert_eq!(
            read_zip_entry(&zip_path, by_name["library/covers/c.bin"], 1024 * 1024).unwrap(),
            file_bytes
        );
        let all = read_zip_all(&zip_path, 10 * 1024 * 1024, 1024 * 1024).unwrap();
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn rejects_corrupt_or_truncated_archives() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.zip");
        std::fs::write(&path, b"not a zip").unwrap();
        assert!(read_zip_entries(&path).is_err());
    }
}
