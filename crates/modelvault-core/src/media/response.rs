//! 协议层与平台无关的响应模型（核心服务返回，Tauri 适配器转 `http::Response`）。

/// 媒体协议响应（二进制 body，绝不 Base64）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl MediaResponse {
    pub fn new(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Self {
        Self {
            status,
            headers,
            body,
        }
    }

    pub fn text(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: vec![(
                "Content-Type".to_string(),
                "text/plain; charset=utf-8".to_string(),
            )],
            body: body.as_bytes().to_vec(),
        }
    }

    pub fn bad_request() -> Self {
        Self::text(400, "Bad Request")
    }

    pub fn not_found() -> Self {
        Self::text(404, "Not Found")
    }

    pub fn forbidden() -> Self {
        Self::text(403, "Forbidden")
    }

    pub fn upstream_error(status: u16) -> Self {
        Self::text(status, "Upstream Error")
    }

    pub fn internal_error() -> Self {
        Self::text(500, "Internal Error")
    }

    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.set_header(name, value);
        self
    }

    pub fn set_header(&mut self, name: &str, value: impl Into<String>) {
        let value = value.into();
        if let Some((_, existing)) = self
            .headers
            .iter_mut()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
        {
            *existing = value;
        } else {
            self.headers.push((name.to_string(), value));
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// 请求头中的条件请求字段（客户端/测试通用）。
#[derive(Debug, Clone, Default)]
pub struct ConditionalHeaders {
    pub if_none_match: Option<String>,
    pub if_modified_since: Option<String>,
    pub range: Option<String>,
}

impl ConditionalHeaders {
    pub fn from_pairs(pairs: &[(impl AsRef<str>, impl AsRef<str>)]) -> Self {
        let mut out = Self::default();
        for (name, value) in pairs {
            let lower = name.as_ref().to_ascii_lowercase();
            let value = value.as_ref().to_string();
            match lower.as_str() {
                "if-none-match" => out.if_none_match = Some(value),
                "if-modified-since" => out.if_modified_since = Some(value),
                "range" => out.range = Some(value),
                _ => {}
            }
        }
        out
    }
}
