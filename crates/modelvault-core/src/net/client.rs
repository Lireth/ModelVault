//! 共享 HTTP 客户端与代理运行时（对齐旧 `net-fetch.js` + `network-proxy.js`）。
//!
//! - 单一 reqwest Client，手动跟随重定向并逐跳执行白名单校验；
//! - 共享 Cookie Jar（Civitai API / CDN 会话态，等价 Electron defaultSession）；
//! - 代理三档（system/direct/manual）配置签名去重，应用失败保留旧配置；
//! - 请求头超时可整体取消，响应体读取由 `net::limit` 接力（支持逐段空闲超时）。

use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use reqwest::cookie::Jar;
use reqwest::header::HeaderMap;
use tokio::time::timeout;

use serde_json::Value;

use super::cancel::CancelToken;
use super::error::{NetError, NetErrorKind};
use super::proxy::{apply_to_builder, resolve_proxy, ProxyConfig, ProxyMode};
use super::redirect::{ensure_allowed, is_redirect_status, resolve_redirect_url};

/// 通用请求超时（ms）。
pub const REQUEST_TIMEOUT_MS: u64 = 15_000;
/// 手动重定向最大跳数。
pub const MAX_REDIRECTS: usize = 5;

/// 已发送且处于终态的响应（可能仍是 3xx 但无 Location）。
pub struct FetchedResponse {
    pub response: reqwest::Response,
    pub final_url: String,
}

/// 共享网络客户端（含 cookie jar，支持按代理配置重建）。
#[derive(Clone)]
pub struct HttpClient {
    client: reqwest::Client,
    jar: Arc<Jar>,
}

impl HttpClient {
    /// 按代理配置构造客户端（新建 cookie jar）。
    pub fn new(proxy: &ProxyConfig) -> Result<Self, NetError> {
        Self::with_jar(proxy, Arc::new(Jar::default()))
    }

    /// 复用已有 cookie jar 构造客户端（代理切换不丢会话 Cookie）。
    pub fn with_jar(proxy: &ProxyConfig, jar: Arc<Jar>) -> Result<Self, NetError> {
        let builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .cookie_provider(jar.clone())
            .connect_timeout(Duration::from_secs(30));
        let builder = apply_to_builder(builder, proxy)?;
        let client = builder.build().map_err(|err| {
            NetError::new(NetErrorKind::Io, format!("初始化网络客户端失败: {err}"))
        })?;
        Ok(Self { client, jar })
    }

    pub fn jar(&self) -> Arc<Jar> {
        self.jar.clone()
    }

    /// 发起 GET 并按旧 `fetchWithValidatedRedirects` 语义逐跳校验重定向。
    /// `header_timeout` 覆盖单次请求从发送到响应头到达的阶段；响应体由调用方
    /// 用 `net::limit` 读取（可选空闲超时）。
    pub async fn fetch_get_validated(
        &self,
        url: &str,
        headers: &HeaderMap,
        is_allowed: &(dyn Fn(&str) -> bool + Sync),
        label: &str,
        header_timeout: Duration,
        cancel: Option<&CancelToken>,
    ) -> Result<FetchedResponse, NetError> {
        ensure_allowed(url, is_allowed, label, false)?;
        let mut current = url.to_string();
        for hop in 0..=MAX_REDIRECTS {
            if let Some(token) = cancel {
                if token.is_cancelled() {
                    return Err(NetError::canceled());
                }
            }
            let request = self.client.get(&current).headers(headers.clone());
            let send = request.send();
            let sent = if let Some(token) = cancel {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => return Err(NetError::canceled()),
                    result = timeout(header_timeout, send) => result,
                }
            } else {
                timeout(header_timeout, send).await
            };
            let response = match sent {
                Ok(Ok(response)) => response,
                Ok(Err(err)) => return Err(NetError::from(err)),
                Err(_) => return Err(NetError::timeout(format!("{label}请求超时"))),
            };
            let status = response.status().as_u16();
            if is_redirect_status(status) {
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                if location.is_empty() {
                    return Ok(FetchedResponse {
                        response,
                        final_url: current,
                    });
                }
                if hop == MAX_REDIRECTS {
                    return Err(NetError::new(
                        NetErrorKind::Redirect,
                        format!("{label}重定向次数过多，已拒绝"),
                    ));
                }
                let next = resolve_redirect_url(&current, &location)?;
                let next_text = next.to_string();
                ensure_allowed(&next_text, is_allowed, label, true)?;
                current = next_text;
                // response 在作用域结束时 drop，连接随之中止/释放
                continue;
            }
            return Ok(FetchedResponse {
                response,
                final_url: current,
            });
        }
        Err(NetError::new(
            NetErrorKind::Redirect,
            format!("{label}重定向次数过多，已拒绝"),
        ))
    }

    /// 发起不跟随重定向的 GET 请求（供更新下载等需要自定义流处理的调用方复用）。
    pub async fn fetch_get_raw(
        &self,
        url: &str,
        headers: &HeaderMap,
        header_timeout: Duration,
        cancel: Option<&CancelToken>,
    ) -> Result<reqwest::Response, NetError> {
        let request = self.client.get(url).headers(headers.clone());
        let send = request.send();
        let sent = if let Some(token) = cancel {
            tokio::select! {
                biased;
                _ = token.cancelled() => return Err(NetError::canceled()),
                result = timeout(header_timeout, send) => result,
            }
        } else {
            timeout(header_timeout, send).await
        };
        match sent {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(err)) => Err(NetError::from(err)),
            Err(_) => Err(NetError::timeout("请求超时")),
        }
    }
}

/// 进程级网络运行时：代理配置切换时以签名去重并保留旧客户端。
pub struct NetworkRuntime {
    jar: Arc<Jar>,
    client: RwLock<HttpClient>,
    applied_key: Mutex<String>,
}

impl NetworkRuntime {
    /// 启动默认配置（system 代理）。
    pub fn new() -> Self {
        let jar = Arc::new(Jar::default());
        let fallback = HttpClient::with_jar(&ProxyConfig::default(), jar.clone())
            .expect("system-proxy client should build");
        Self {
            jar,
            client: RwLock::new(fallback),
            applied_key: Mutex::new(String::new()),
        }
    }

    /// 当前客户端克隆（reqwest Client 内部 Arc，克隆开销极低）。
    pub fn client(&self) -> HttpClient {
        self.client
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 已应用的代理签名（测试观测用）。
    pub fn applied_signature(&self) -> String {
        self.applied_key
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 按设置应用代理：相同配置幂等跳过；失败只记录并保留原客户端。
    /// 返回值与旧 `applyNetworkProxy` 一致（解析后的模式）。
    pub fn apply_proxy_from_settings(&self, settings: &Value) -> ProxyMode {
        let config = resolve_proxy(settings);
        let key = config.signature();
        {
            let applied = self
                .applied_key
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *applied == key {
                return config.mode;
            }
        }
        match HttpClient::with_jar(&config, self.jar.clone()) {
            Ok(client) => {
                *self
                    .client
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = client;
                *self
                    .applied_key
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = key;
                eprintln!("[ModelVault] 网络代理已应用: {}", config.signature());
            }
            Err(err) => {
                eprintln!("[ModelVault] 网络代理应用失败（已保留原有网络配置）: {err}");
            }
        }
        config.mode
    }
}

impl Default for NetworkRuntime {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn proxy_apply_dedupes_and_keeps_old_on_invalid() {
        let runtime = NetworkRuntime::new();
        assert_eq!(
            runtime.apply_proxy_from_settings(&json!({})),
            ProxyMode::System
        );
        assert_eq!(runtime.applied_signature(), "system");

        assert_eq!(
            runtime.apply_proxy_from_settings(&json!({
                "proxyMode": "manual",
                "proxyUrl": "http://127.0.0.1:7890"
            })),
            ProxyMode::Manual
        );
        assert_eq!(runtime.applied_signature(), "manual|http://127.0.0.1:7890");

        // 非法地址：保留上一份有效客户端与签名
        assert_eq!(
            runtime.apply_proxy_from_settings(&json!({
                "proxyMode": "manual",
                "proxyUrl": "not-a-proxy"
            })),
            ProxyMode::Manual
        );
        assert_eq!(runtime.applied_signature(), "manual|http://127.0.0.1:7890");

        assert_eq!(
            runtime.apply_proxy_from_settings(&json!({ "proxyMode": "direct" })),
            ProxyMode::Direct
        );
        assert_eq!(runtime.applied_signature(), "direct");
    }

    #[test]
    fn manual_empty_url_falls_back_to_system() {
        let runtime = NetworkRuntime::new();
        let mode = runtime.apply_proxy_from_settings(&json!({
            "proxyMode": "manual",
            "proxyUrl": ""
        }));
        assert_eq!(mode, ProxyMode::System);
        assert_eq!(runtime.applied_signature(), "system");
    }
}
