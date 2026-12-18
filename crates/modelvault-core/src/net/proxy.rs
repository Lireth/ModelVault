//! 网络代理配置（对齐旧 `src/main/services/network-proxy.js` 与
//! `shared/app-enums.js` 的 system/direct/manual 三档语义）。
//!
//! - system：跟随系统代理（默认，reqwest `system-proxy` 自动探测）；
//! - direct：显式直连（`no_proxy()` 绕过系统代理）；
//! - manual：固定代理服务器（http/https/socks5），local 地址直连；
//! - manual 但地址为空时回退 system（避免把无规则固定代理交给网络栈）。

use serde_json::Value;
use url::Url;

use super::error::{NetError, NetErrorKind};

/// 合法代理模式（与 `src/shared/app-enums.js` 的 PROXY_MODE_KEYS 一致）。
pub const PROXY_MODES: &[&str] = &["system", "direct", "manual"];

/// 解析后的代理模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyMode {
    System,
    Direct,
    Manual,
}

impl ProxyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ProxyMode::System => "system",
            ProxyMode::Direct => "direct",
            ProxyMode::Manual => "manual",
        }
    }
}

/// 解析后的代理配置（`proxy_url` 仅在 Manual 时非空）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyConfig {
    pub mode: ProxyMode,
    pub proxy_url: String,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            mode: ProxyMode::System,
            proxy_url: String::new(),
        }
    }
}

impl ProxyConfig {
    /// 配置签名（去重依据，与旧 `applyNetworkProxy` 的 appliedKey 一致口径）。
    pub fn signature(&self) -> String {
        match self.mode {
            ProxyMode::Manual => format!("manual|{}", self.proxy_url),
            other => other.as_str().to_string(),
        }
    }

    /// 校验手动代理地址格式：必须为 http/https/socks5/socks5h 且含主机名。
    pub fn validate(&self) -> Result<(), NetError> {
        if self.mode != ProxyMode::Manual {
            return Ok(());
        }
        let parsed = Url::parse(&self.proxy_url).map_err(|err| {
            NetError::new(NetErrorKind::InvalidUrl, format!("代理地址格式无效: {err}"))
        })?;
        if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h") {
            return Err(NetError::new(
                NetErrorKind::InvalidUrl,
                "代理地址仅支持 http/https/socks5 协议",
            ));
        }
        if parsed.host_str().unwrap_or("").is_empty() {
            return Err(NetError::new(
                NetErrorKind::InvalidUrl,
                "代理地址缺少主机名",
            ));
        }
        Ok(())
    }
}

/// 由设置对象解析代理配置（与旧 `resolveProxy` 逐分支一致）。
pub fn resolve_proxy(settings: &Value) -> ProxyConfig {
    let mode_raw = settings.get("proxyMode").and_then(|v| v.as_str());
    let mode = match mode_raw {
        Some("manual") => ProxyMode::Manual,
        Some("direct") => ProxyMode::Direct,
        _ => ProxyMode::System,
    };
    let proxy_url = settings
        .get("proxyUrl")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if mode == ProxyMode::Manual && proxy_url.is_empty() {
        return ProxyConfig {
            mode: ProxyMode::System,
            proxy_url: String::new(),
        };
    }
    ProxyConfig { mode, proxy_url }
}

/// 将代理配置应用到 reqwest ClientBuilder（核心不直接依赖调用方状态）。
pub fn apply_to_builder(
    builder: reqwest::ClientBuilder,
    config: &ProxyConfig,
) -> Result<reqwest::ClientBuilder, NetError> {
    match config.mode {
        ProxyMode::System => Ok(builder),
        ProxyMode::Direct => Ok(builder.no_proxy()),
        ProxyMode::Manual => {
            config.validate()?;
            let proxy = reqwest::Proxy::all(&config.proxy_url).map_err(|err| {
                NetError::new(NetErrorKind::InvalidUrl, format!("代理地址无效: {err}"))
            })?;
            // Chromium `<local>` 语义：localhost 与回环地址直连
            let proxy = proxy.no_proxy(reqwest::NoProxy::from_string("localhost,127.0.0.1,::1"));
            Ok(builder.proxy(proxy))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn default_and_unknown_modes_follow_system() {
        assert_eq!(resolve_proxy(&json!({})).mode, ProxyMode::System);
        assert_eq!(
            resolve_proxy(&json!({ "proxyMode": "bogus" })).mode,
            ProxyMode::System
        );
        assert_eq!(
            resolve_proxy(&json!({ "proxyMode": "direct" })).mode,
            ProxyMode::Direct
        );
    }

    #[test]
    fn manual_requires_non_empty_url_and_trims() {
        let empty = resolve_proxy(&json!({ "proxyMode": "manual", "proxyUrl": "  " }));
        assert_eq!(empty.mode, ProxyMode::System);
        assert!(empty.proxy_url.is_empty());

        let manual = resolve_proxy(&json!({
            "proxyMode": "manual",
            "proxyUrl": " http://127.0.0.1:7890 "
        }));
        assert_eq!(manual.mode, ProxyMode::Manual);
        assert_eq!(manual.proxy_url, "http://127.0.0.1:7890");
        assert_eq!(manual.signature(), "manual|http://127.0.0.1:7890");
    }

    #[test]
    fn manual_validation_accepts_supported_schemes_only() {
        for url in [
            "http://127.0.0.1:7890",
            "https://proxy.example:443",
            "socks5://127.0.0.1:1080",
            "socks5h://127.0.0.1:1080",
        ] {
            let cfg = ProxyConfig {
                mode: ProxyMode::Manual,
                proxy_url: url.into(),
            };
            assert!(cfg.validate().is_ok(), "{url} should be valid");
        }
        for url in ["", "127.0.0.1:7890", "ftp://host:21", "http://"] {
            let cfg = ProxyConfig {
                mode: ProxyMode::Manual,
                proxy_url: url.into(),
            };
            assert!(cfg.validate().is_err(), "{url} should be invalid");
        }
    }

    #[test]
    fn apply_to_builder_accepts_supported_configs() {
        let builder = reqwest::Client::builder();
        assert!(apply_to_builder(builder, &ProxyConfig::default()).is_ok());
        assert!(apply_to_builder(
            reqwest::Client::builder(),
            &ProxyConfig {
                mode: ProxyMode::Direct,
                proxy_url: String::new(),
            }
        )
        .is_ok());
        assert!(apply_to_builder(
            reqwest::Client::builder(),
            &ProxyConfig {
                mode: ProxyMode::Manual,
                proxy_url: "http://127.0.0.1:7890".into(),
            }
        )
        .is_ok());
    }
}
