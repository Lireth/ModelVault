//! safetensors 头部元数据解析（对齐旧 `services/safetensors.js`）。
//!
//! 仅读取文件头（8 字节长度 + JSON），解析训练元信息（`__metadata__`）与
//! 张量索引统计（tensorStats / expectedMinBytes / 架构推导）。

use std::collections::HashMap;
use std::path::Path;

use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::paths::io_path;

const MAX_HEADER_BYTES: u64 = 16 * 1024 * 1024;
const TAG_CANDIDATES_LIMIT: usize = 15;

fn dtype_bytes(dtype: &str) -> f64 {
    match dtype {
        "F64" | "I64" | "U64" => 8.0,
        "F32" | "I32" => 4.0,
        "F16" | "BF16" | "I16" => 2.0,
        "I8" | "U8" | "BOOL" | "F8_E4M3" | "F8_E5M2" => 1.0,
        _ => 0.0,
    }
}

/// 从 8 字节缓冲读取小端 u64 头部长度。
pub fn read_header_length(buf: &[u8]) -> u64 {
    if buf.len() < 8 {
        return 0;
    }
    let low = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as u64;
    let high = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as u64;
    low + high * (1u64 << 32)
}

/// 解析训练分辨率文本（如 "1024x1024"），返回 (min, max)。
pub fn parse_resolution(text: &str) -> Option<(f64, f64)> {
    let lower = text.to_lowercase();
    let bytes = lower.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx].is_ascii_digit() {
            let start = idx;
            while idx < bytes.len() && (bytes[idx].is_ascii_digit() || bytes[idx] == b'.') {
                idx += 1;
            }
            let w_text = &lower[start..idx];
            let mut cursor = idx;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            let sep_ok = cursor < bytes.len() && matches!(bytes[cursor], b'x' | b'*')
                || lower[cursor..].starts_with('×');
            if sep_ok {
                let sep_len = if lower[cursor..].starts_with('×') {
                    '×'.len_utf8()
                } else {
                    1
                };
                let mut next = cursor + sep_len;
                while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                    next += 1;
                }
                let h_start = next;
                while next < bytes.len() && (bytes[next].is_ascii_digit() || bytes[next] == b'.') {
                    next += 1;
                }
                if next > h_start {
                    let h_text = &lower[h_start..next];
                    if let (Ok(w), Ok(h)) = (w_text.parse::<f64>(), h_text.parse::<f64>()) {
                        let w = w.round();
                        let h = h.round();
                        if w > 0.0 && h > 0.0 {
                            return Some((w.min(h), w.max(h)));
                        }
                    }
                }
            }
            continue;
        }
        idx += 1;
    }
    None
}

/// 从 kohya `ss_tag_frequency` 提取触发词候选（按频次降序）。
pub fn extract_tag_candidates(raw: Option<&Value>, limit: usize) -> Vec<String> {
    let parsed_owned: Value;
    let parsed = match raw {
        Some(Value::String(text)) => match serde_json::from_str::<Value>(text) {
            Ok(value) => {
                parsed_owned = value;
                &parsed_owned
            }
            Err(_) => return Vec::new(),
        },
        Some(value @ Value::Object(_)) => value,
        _ => return Vec::new(),
    };
    let Some(obj) = parsed.as_object() else {
        return Vec::new();
    };
    let mut counts: HashMap<String, f64> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for dataset in obj.values() {
        let Some(ds) = dataset.as_object() else {
            continue;
        };
        for (tag, count) in ds {
            let trimmed = tag.trim();
            if trimmed.is_empty() {
                continue;
            }
            let n = count.as_f64().filter(|v| v.is_finite()).unwrap_or(0.0);
            if !counts.contains_key(trimmed) {
                order.push(trimmed.to_string());
            }
            *counts.entry(trimmed.to_string()).or_insert(0.0) += n;
        }
    }
    let mut entries: Vec<(String, f64)> = order
        .into_iter()
        .map(|tag| {
            let n = counts.get(&tag).copied().unwrap_or(0.0);
            (tag, n)
        })
        .collect();
    entries.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    entries
        .into_iter()
        .take(limit)
        .map(|(tag, _)| tag)
        .collect()
}

fn metadata_str<'a>(obj: &'a Map<String, Value>, key: &str) -> &'a str {
    obj.get(key).and_then(|v| v.as_str()).unwrap_or("").trim()
}

fn infer_architecture(keys: &[String]) -> String {
    let mut has_checkpoint = false;
    let mut has_cond2 = false;
    let mut has_cond1 = false;
    let mut has_text_encoders = false;
    let mut flux = false;
    let mut sd3 = false;
    let mut sdxl_lora = false;
    let mut classic_lora = false;
    for key in keys {
        if key.starts_with("model.diffusion_model.") || key.starts_with("first_stage_model.") {
            has_checkpoint = true;
        }
        if key.starts_with("conditioner.embedders.1.") {
            has_cond2 = true;
        } else if key.starts_with("conditioner.embedders.0.") {
            has_cond1 = true;
        }
        if key.starts_with("text_encoders.") {
            has_text_encoders = true;
        }
        if key.contains("double_blocks") || key.contains("single_blocks") {
            flux = true;
        } else if key.contains("joint_blocks") {
            sd3 = true;
        }
        if key.starts_with("lora_te2_") {
            sdxl_lora = true;
        }
        if key.starts_with("lora_unet_input_blocks")
            || key.starts_with("lora_unet_output_blocks")
            || key.starts_with("lora_unet_down_blocks")
            || key.starts_with("lora_unet_up_blocks")
        {
            classic_lora = true;
        }
    }
    if has_checkpoint {
        if has_cond2 {
            return "SDXL".to_string();
        }
        if has_text_encoders {
            return if flux {
                "Flux".to_string()
            } else if sd3 {
                "SD3.5".to_string()
            } else {
                String::new()
            };
        }
        if has_cond1 {
            return "SD1.5".to_string();
        }
        return String::new();
    }
    if flux {
        "Flux".to_string()
    } else if sd3 {
        "SD3.5".to_string()
    } else if sdxl_lora {
        "SDXL".to_string()
    } else if classic_lora {
        "SD1.5".to_string()
    } else {
        String::new()
    }
}

fn classify_tensor_key(key: &str) -> &'static str {
    if key.starts_with("conditioner.")
        || key.starts_with("text_encoders.")
        || key.starts_with("text_model.")
        || key.starts_with("lora_te")
    {
        return "textEncoder";
    }
    if key.starts_with("first_stage_model.") || key.starts_with("lora_vae") {
        return "vae";
    }
    if key.starts_with("model.diffusion_model.")
        || key.starts_with("diffusion_model.")
        || key.starts_with("lora_unet")
        || key.starts_with("transformer.")
    {
        return "unet";
    }
    ""
}

/// 从头部 JSON 张量表推导统计信息。
pub fn analyze_tensor_index(header: &Map<String, Value>) -> Option<Value> {
    let mut dtype_params: HashMap<String, f64> = HashMap::new();
    let mut dtype_tensors: HashMap<String, usize> = HashMap::new();
    let mut dtype_order: Vec<String> = Vec::new();
    let mut component_bytes = [0f64; 3]; // textEncoder, unet, vae
    let mut tensor_count: u64 = 0;
    let mut param_count: f64 = 0.0;
    let mut data_region_end: f64 = 0.0;
    let mut keys: Vec<String> = Vec::new();
    for (key, entry) in header {
        if key == "__metadata__" {
            continue;
        }
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let Some(shape) = entry.get("shape").and_then(|v| v.as_array()) else {
            continue;
        };
        if shape.is_empty() {
            continue;
        }
        let dtype = entry
            .get("dtype")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if dtype.is_empty() {
            continue;
        }
        let mut n = 1.0f64;
        for dim in shape {
            let Some(d) = dim.as_f64() else {
                n = 0.0;
                break;
            };
            if !d.is_finite() || d < 0.0 {
                n = 0.0;
                break;
            }
            n *= d;
        }
        tensor_count += 1;
        param_count += n;
        if !dtype_params.contains_key(&dtype) {
            dtype_order.push(dtype.clone());
        }
        *dtype_params.entry(dtype.clone()).or_insert(0.0) += n;
        *dtype_tensors.entry(dtype.clone()).or_insert(0) += 1;
        let bytes = n * dtype_bytes(&dtype);
        match classify_tensor_key(key) {
            "textEncoder" => component_bytes[0] += bytes,
            "unet" => component_bytes[1] += bytes,
            "vae" => component_bytes[2] += bytes,
            _ => {}
        }
        if let Some(offsets) = entry.get("data_offsets").and_then(|v| v.as_array()) {
            if let Some(end) = offsets.get(1).and_then(|v| v.as_f64()) {
                if end.is_finite() && end >= 0.0 && end > data_region_end {
                    data_region_end = end;
                }
            }
        }
        keys.push(key.clone());
    }
    if tensor_count == 0 {
        return None;
    }
    let classified = component_bytes[0] + component_bytes[1] + component_bytes[2];
    let ratios = if classified > 0.0 {
        json!({
            "textEncoder": component_bytes[0] / classified,
            "unet": component_bytes[1] / classified,
            "vae": component_bytes[2] / classified,
        })
    } else {
        json!({"textEncoder": 0, "unet": 0, "vae": 0})
    };
    let mut entries: Vec<(String, f64)> = dtype_order
        .into_iter()
        .map(|dtype| {
            let params = dtype_params.get(&dtype).copied().unwrap_or(0.0);
            (dtype, params)
        })
        .collect();
    entries.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let dtypes: Vec<Value> = entries
        .iter()
        .take(5)
        .map(|(dtype, params)| {
            json!({
                "dtype": dtype,
                "params": params,
                "tensors": dtype_tensors.get(dtype).copied().unwrap_or(0),
            })
        })
        .collect();
    let dtype_main = entries.first().map(|(d, _)| d.clone()).unwrap_or_default();
    Some(json!({
        "tensorCount": tensor_count,
        "paramCount": param_count,
        "dtypeMain": dtype_main,
        "dtypes": dtypes,
        "architecture": infer_architecture(&keys),
        "componentRatios": ratios,
        "dataRegionEnd": data_region_end,
    }))
}

fn extract_info_from_metadata(metadata: Option<&Value>) -> Map<String, Value> {
    let empty = Map::new();
    let meta = metadata.and_then(|v| v.as_object()).unwrap_or(&empty);
    let res = parse_resolution(metadata_str(meta, "ss_resolution"));
    let alpha = metadata_str(meta, "ss_network_alpha").parse::<f64>().ok();
    let trigger_candidates =
        extract_tag_candidates(meta.get("ss_tag_frequency"), TAG_CANDIDATES_LIMIT);
    let base_model = {
        let primary = metadata_str(meta, "ss_base_model_version");
        if primary.is_empty() {
            metadata_str(meta, "modelspec.architecture").to_string()
        } else {
            primary.to_string()
        }
    };
    let precision = {
        let p1 = metadata_str(meta, "ss_mixed_precision");
        if p1.is_empty() {
            metadata_str(meta, "ss_precision").to_string()
        } else {
            p1.to_string()
        }
    };
    let mut info = Map::new();
    info.insert("title".into(), json!(metadata_str(meta, "modelspec.title")));
    info.insert(
        "author".into(),
        json!(metadata_str(meta, "modelspec.author")),
    );
    info.insert("baseModel".into(), json!(base_model));
    info.insert(
        "networkModule".into(),
        json!(metadata_str(meta, "ss_network_module")),
    );
    info.insert(
        "networkAlpha".into(),
        alpha
            .filter(|n| n.is_finite())
            .map(|n| json!(n))
            .unwrap_or(Value::Null),
    );
    info.insert("precision".into(), json!(precision));
    info.insert(
        "resMin".into(),
        res.map(|(min, _)| json!(min)).unwrap_or(Value::Null),
    );
    info.insert(
        "resMax".into(),
        res.map(|(_, max)| json!(max)).unwrap_or(Value::Null),
    );
    info.insert("triggerCandidates".into(), json!(trigger_candidates));
    info
}

fn has_useful_info(info: &Map<String, Value>) -> bool {
    let non_empty = |key: &str| {
        info.get(key)
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    };
    non_empty("title")
        || non_empty("author")
        || non_empty("baseModel")
        || non_empty("networkModule")
        || non_empty("precision")
        || info.get("resMin").map(|v| !v.is_null()).unwrap_or(false)
        || info
            .get("triggerCandidates")
            .and_then(|v| v.as_array())
            .map(|arr| !arr.is_empty())
            .unwrap_or(false)
}

/// 解析头部 JSON 字节为 autoInfo（无可用内容返回 None）。
pub fn parse_header_buffer(header_bytes: &[u8]) -> Option<Value> {
    let parsed: Value = serde_json::from_slice(header_bytes).ok()?;
    let header = parsed.as_object()?;
    let metadata = header.get("__metadata__");
    let mut info = extract_info_from_metadata(metadata);
    let tensor_stats = analyze_tensor_index(header);
    if !has_useful_info(&info) && tensor_stats.is_none() {
        return None;
    }
    info.insert("tensorStats".into(), tensor_stats.unwrap_or(Value::Null));
    Some(Value::Object(info))
}

async fn read_header_bytes(path: &Path) -> Option<(u64, Vec<u8>)> {
    let mut file = tokio::fs::File::open(io_path(path)).await.ok()?;
    let mut len_buf = [0u8; 8];
    if file.read_exact(&mut len_buf).await.is_err() {
        return None;
    }
    let header_len = read_header_length(&len_buf);
    if header_len == 0 || header_len > MAX_HEADER_BYTES {
        return None;
    }
    file.seek(std::io::SeekFrom::Start(8)).await.ok()?;
    let mut header = vec![0u8; header_len as usize];
    if file.read_exact(&mut header).await.is_err() {
        return None;
    }
    Some((header_len, header))
}

/// 读取并解析 safetensors 头部元信息（失败/无内容返回 None）。
pub async fn read_safetensors_info(path: &Path) -> Option<Value> {
    let (header_len, header_bytes) = read_header_bytes(path).await?;
    let mut parsed = parse_header_buffer(&header_bytes)?;
    if let Some(obj) = parsed.as_object_mut() {
        let data_end = obj
            .get("tensorStats")
            .and_then(|v| v.get("dataRegionEnd"))
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        if data_end > 0.0 {
            obj.insert(
                "expectedMinBytes".into(),
                json!(8.0 + header_len as f64 + data_end),
            );
        }
    }
    Some(parsed)
}

/// 校验 safetensors 容器结构是否健康（JSON 可解析）。
pub async fn check_safetensors_healthy(path: &Path) -> bool {
    let Some((_, header_bytes)) = read_header_bytes(path).await else {
        return false;
    };
    serde_json::from_slice::<Value>(&header_bytes).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_safetensors(path: &Path, header: &Value) {
        let bytes = serde_json::to_vec(header).unwrap();
        let mut file = std::fs::File::create(path).unwrap();
        file.write_all(&(bytes.len() as u64).to_le_bytes()).unwrap();
        file.write_all(&bytes).unwrap();
        file.write_all(&[0u8; 16]).unwrap();
    }

    #[test]
    fn parses_resolution_variants() {
        assert_eq!(parse_resolution("1024x1024"), Some((1024.0, 1024.0)));
        assert_eq!(parse_resolution("832.0 x 1216.0"), Some((832.0, 1216.0)));
        assert_eq!(parse_resolution("512×768"), Some((512.0, 768.0)));
        assert_eq!(parse_resolution("none"), None);
    }

    #[test]
    fn extracts_info_and_tensor_stats_and_truncation_detection() {
        let header = json!({
            "__metadata__": {
                "modelspec.title": " My LoRA ",
                "modelspec.author": "Me",
                "ss_base_model_version": "SDXL 1.0",
                "ss_network_module": "networks.lora",
                "ss_network_alpha": "16",
                "ss_mixed_precision": "bf16",
                "ss_resolution": "1024x768",
                "ss_tag_frequency": "{\"ds\": {\"a\": 10, \"b\": 3, \"c\": 5}}"
            },
            "lora_unet_down_blocks_0": {
                "dtype": "F16",
                "shape": [2, 4],
                "data_offsets": [0, 16]
            },
            "lora_te2_text_model": {
                "dtype": "F32",
                "shape": [2, 2],
                "data_offsets": [16, 32]
            }
        });
        let info = parse_header_buffer(&serde_json::to_vec(&header).unwrap()).unwrap();
        assert_eq!(info["title"], "My LoRA");
        assert_eq!(info["author"], "Me");
        assert_eq!(info["baseModel"], "SDXL 1.0");
        assert_eq!(info["networkAlpha"], 16.0);
        assert_eq!(info["resMin"], 768.0);
        assert_eq!(info["resMax"], 1024.0);
        assert_eq!(info["triggerCandidates"], json!(["a", "c", "b"]));
        let stats = &info["tensorStats"];
        assert_eq!(stats["tensorCount"], 2);
        assert_eq!(stats["paramCount"], 12.0);
        assert_eq!(stats["dtypeMain"], "F16");
        assert_eq!(stats["architecture"], "SDXL");
        assert_eq!(stats["dataRegionEnd"], 32.0);
    }

    #[tokio::test]
    async fn reads_header_and_detects_expected_size_and_health() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.safetensors");
        let header = json!({
            "__metadata__": {"ss_base_model_version": "SD1.5"},
            "model.diffusion_model.x": {"dtype": "F16", "shape": [2], "data_offsets": [0, 4]}
        });
        write_safetensors(&file, &header);
        let info = read_safetensors_info(&file).await.unwrap();
        assert_eq!(info["baseModel"], "SD1.5");
        let expected = info["expectedMinBytes"].as_f64().unwrap();
        let header_len = serde_json::to_vec(&header).unwrap().len() as f64;
        assert_eq!(expected, 8.0 + header_len + 4.0);
        assert!(check_safetensors_healthy(&file).await);

        // 下载截断形态：头部数据区偏移超出文件实际长度
        let truncated = dir.path().join("truncated.safetensors");
        let big_header = json!({
            "__metadata__": {"ss_base_model_version": "SD1.5"},
            "model.diffusion_model.x": {"dtype": "F16", "shape": [2], "data_offsets": [0, 4096]}
        });
        write_safetensors(&truncated, &big_header);
        let info = read_safetensors_info(&truncated).await.unwrap();
        let expected = info["expectedMinBytes"].as_f64().unwrap();
        let actual = std::fs::metadata(&truncated).unwrap().len() as f64;
        assert!(expected > actual, "数据区越界应被识别为截断");

        let broken = dir.path().join("broken.safetensors");
        std::fs::write(&broken, b"not a safetensors").unwrap();
        assert!(!check_safetensors_healthy(&broken).await);
        assert!(read_safetensors_info(&broken).await.is_none());
    }
}
