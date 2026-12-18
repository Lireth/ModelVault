//! 命令适配公共辅助：统一 wrapper（来源/opId/schema/错误/耗时）与参数解析助手。

pub mod wrapper;

use serde_json::{Map, Value};

use modelvault_ipc::result::IpcError;

/// 将可选 payload 归一化为对象（无参/缺省视为空对象；非对象返回校验错误）。
pub fn payload_object(payload: Option<Value>) -> Result<Map<String, Value>, IpcError> {
    match payload {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map),
        Some(_) => Err(IpcError::validation("参数无效: payload 须为对象")),
    }
}

/// 从 payload 中读取字符串字段。
pub fn string_field(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
}
