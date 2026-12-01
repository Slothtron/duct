//! `/proxy/<name>` transparent relay to fixed configured upstreams.
//!
//! Forwards request method / headers / body verbatim and streams the upstream
//! response back. No authentication (the client's `Authorization` is passed
//! through and validated by the upstream), no caching, no application semantics.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context as _, Result};
use futures_util::StreamExt as _;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

/// Connect timeout reused from the CONNECT tunnel path.
const CONNECT_TIMEOUT: Duration = crate::connect::UPSTREAM_CONNECT_TIMEOUT;

/// Fixed upstream for one `/proxy/<name>` route.
#[derive(Debug, Clone)]
pub struct RelayTarget {
    /// Base URL with trailing slashes trimmed, e.g. `https://mirrors.wps.cn/go`.
    pub upstream: String,
}

/// Routing table for `/proxy/<name>`.
#[derive(Debug, Clone, Default)]
pub struct ProxyConfig {
    pub targets: HashMap<String, RelayTarget>,
    client: reqwest::Client,
}

impl ProxyConfig {
    /// Build from `name=url` pairs. Empty pairs yield an empty table (all 404).
    pub fn from_pairs(pairs: Vec<String>) -> Result<Self> {
        let mut targets = HashMap::new();
        for pair in pairs {
            let (name, url) = pair
                .split_once('=')
                .with_context(|| format!("invalid --proxy entry '{pair}', expected name=url"))?;
            let name = name.trim();
            let url = url.trim().trim_end_matches('/');
            if name.is_empty() || name.contains('/') {
                anyhow::bail!("invalid proxy name '{name}'");
            }
            if !url.starts_with("http://") && !url.starts_with("https://") {
                anyhow::bail!("proxy upstream '{url}' must be http(s)");
            }
            targets.insert(
                name.to_string(),
                RelayTarget {
                    upstream: url.to_string(),
                },
            );
        }
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            // Transparent relay: pass upstream status through, never follow redirects.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("failed to build relay HTTP client")?;
        Ok(Self { targets, client })
    }

    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }
}

/// Split `/proxy/<name>/<rest>` into `(name, rest)`. `rest` keeps its leading slash.
/// Rejects `..` segments so a client cannot walk above the configured upstream base.
pub fn parse_proxy_path(uri: &str) -> Option<(&str, &str)> {
    let after = uri.strip_prefix("/proxy/")?;
    if after.is_empty() {
        return None;
    }
    if after.split('/').any(|seg| seg == "..") {
        return None;
    }
    match after.find('/') {
        Some(i) => {
            let name = &after[..i];
            if name.is_empty() {
                None
            } else {
                let rest = &after[i..];
                if rest.split('/').any(|seg| seg == "..") {
                    None
                } else {
                    Some((name, rest))
                }
            }
        }
        None => Some((after, "/")),
    }
}

/// Join upstream base + request rest, normalizing slashes.
pub fn build_upstream_url(base: &str, rest: &str) -> String {
    let base = base.trim_end_matches('/');
    if rest.is_empty() || rest == "/" {
        format!("{base}/")
    } else if rest.starts_with('/') {
        format!("{base}{rest}")
    } else {
        format!("{base}/{rest}")
    }
}

/// Headers we must not forward verbatim (hop-by-hop or rewritten by the client).
fn skip_request_header(name: &str) -> bool {
    matches!(
        name,
        "host"
            | "proxy-authorization"
            | "connection"
            | "proxy-connection"
            | "keep-alive"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
    )
}

fn skip_response_header(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "proxy-connection"
            | "keep-alive"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
    )
}

/// Parse raw header bytes (excluding the request line) into a header map.
fn parse_headers(raw: &[u8]) -> HeaderMap {
    let text = String::from_utf8_lossy(raw);
    let mut map = HeaderMap::new();
    for line in text.split("\r\n") {
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':')
            && let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(k.trim().as_bytes()),
                HeaderValue::from_str(v.trim()),
            )
        {
            map.append(name, value);
        }
    }
    map
}

async fn write_status(w: &mut OwnedWriteHalf, code: u16, reason: &str) {
    let head =
        format!("HTTP/1.1 {code} {reason}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    let _ = w.write_all(head.as_bytes()).await;
}

/// Handle a `/proxy/<name>/<rest>` request: transparent streaming relay.
pub async fn handle_relay(
    stream: TcpStream,
    request_line: &str,
    headers_raw: &[u8],
    config: &ProxyConfig,
) -> Result<()> {
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    let method = parts.first().copied().unwrap_or("GET");
    let uri = parts.get(1).copied().unwrap_or("");
    let (read_half, mut write_half) = stream.into_split();

    let Some((name, rest)) = parse_proxy_path(uri) else {
        write_status(&mut write_half, 400, "Bad Request").await;
        anyhow::bail!("malformed /proxy path: {uri}");
    };
    let Some(target) = config.targets.get(name) else {
        write_status(&mut write_half, 404, "Not Found").await;
        return Ok(());
    };
    let url = build_upstream_url(&target.upstream, rest);

    let req_method =
        reqwest::Method::from_bytes(method.as_bytes()).context("invalid request method")?;
    let mut req = config.client.request(req_method, &url);

    // Forward headers verbatim except hop-by-hop / Host / Proxy-Authorization.
    let headers = parse_headers(headers_raw);
    let mut content_length: Option<u64> = None;
    for (k, v) in headers.iter() {
        let lname = k.as_str().to_ascii_lowercase();
        if lname == "content-length" {
            content_length = v.to_str().ok().and_then(|s| s.parse().ok());
        }
        if skip_request_header(&lname) {
            continue;
        }
        req = req.header(k, v);
    }

    // Stream the request body (POST etc.) from the read half without buffering.
    if method != "GET" && method != "HEAD" {
        let reader = StreamReader::new(read_half, content_length);
        req = req.body(reqwest::Body::wrap_stream(reader.into_stream()));
    }

    let resp = match req.send().await {
        Ok(resp) => resp,
        Err(e) => {
            let (code, reason) = if e.is_timeout() {
                (504, "Gateway Timeout")
            } else {
                (502, "Bad Gateway")
            };
            tracing::warn!(%name, %url, error = %e, "relay upstream error");
            write_status(&mut write_half, code, reason).await;
            return Err(e.into());
        }
    };

    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    );
    for (k, v) in resp_headers.iter() {
        let lname = k.as_str().to_ascii_lowercase();
        if skip_response_header(&lname) {
            continue;
        }
        head.push_str(k.as_str());
        head.push_str(": ");
        head.push_str(v.to_str().unwrap_or(""));
        head.push_str("\r\n");
    }
    // We always close after the body; let the client read until EOF.
    head.push_str("connection: close\r\n\r\n");
    write_half.write_all(head.as_bytes()).await?;

    tracing::info!(%name, %url, %method, status = status.as_u16(), "relay response");

    let mut body = resp.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.context("relay body read error")?;
        write_half.write_all(&chunk).await?;
        let _ = write_half.flush().await;
    }
    Ok(())
}

/// Reads a request body from the client socket: bounded by Content-Length when
/// known, otherwise to EOF (Connection: close). Yields chunks for streaming.
struct StreamReader {
    read: OwnedReadHalf,
    remaining: Option<u64>,
}

impl StreamReader {
    fn new(read: OwnedReadHalf, content_length: Option<u64>) -> Self {
        Self {
            read,
            remaining: content_length,
        }
    }

    fn into_stream(self) -> impl futures_util::Stream<Item = std::io::Result<bytes::Bytes>> {
        futures_util::stream::unfold(self, |mut reader| async move {
            let want = match reader.remaining {
                Some(0) => return None,
                Some(n) => (n.min(64 * 1024)) as usize,
                None => 64 * 1024,
            };
            let mut buf = vec![0u8; want];
            match reader.read.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    if let Some(rem) = reader.remaining.as_mut() {
                        *rem = rem.saturating_sub(n as u64);
                    }
                    Some((Ok(bytes::Bytes::from(buf)), reader))
                }
                Err(e) => Some((Err(e), reader)),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_proxy_path_with_rest() {
        assert_eq!(
            parse_proxy_path("/proxy/goproxy/ksogit.kingsoft.net/o/xfx/@v/list"),
            Some(("goproxy", "/ksogit.kingsoft.net/o/xfx/@v/list"))
        );
    }

    #[test]
    fn test_parse_proxy_path_bare_name() {
        assert_eq!(parse_proxy_path("/proxy/goproxy"), Some(("goproxy", "/")));
    }

    #[test]
    fn test_parse_proxy_path_trailing_slash() {
        assert_eq!(parse_proxy_path("/proxy/goproxy/"), Some(("goproxy", "/")));
    }

    #[test]
    fn test_parse_proxy_path_malformed() {
        assert_eq!(parse_proxy_path("/proxy/"), None);
        assert_eq!(parse_proxy_path("/proxy"), None);
        assert_eq!(parse_proxy_path("/healthz"), None);
        assert_eq!(parse_proxy_path("/proxy/goproxy/../secret"), None);
    }

    #[test]
    fn test_build_upstream_url_normalizes_slashes() {
        assert_eq!(
            build_upstream_url("https://mirrors.wps.cn/go/", "/ksogit/@v/list"),
            "https://mirrors.wps.cn/go/ksogit/@v/list"
        );
        assert_eq!(
            build_upstream_url("https://mirrors.wps.cn/go", "/ksogit/@v/list"),
            "https://mirrors.wps.cn/go/ksogit/@v/list"
        );
        assert_eq!(
            build_upstream_url("https://mirrors.wps.cn/go/", "/"),
            "https://mirrors.wps.cn/go/"
        );
    }

    #[test]
    fn test_from_pairs_and_lookup() {
        let cfg = ProxyConfig::from_pairs(vec![
            "goproxy=https://mirrors.wps.cn/go/".to_string(),
            "aiproxy=https://api.example.com".to_string(),
        ])
        .unwrap();
        assert_eq!(cfg.targets["goproxy"].upstream, "https://mirrors.wps.cn/go");
        assert_eq!(cfg.targets["aiproxy"].upstream, "https://api.example.com");
        assert!(!cfg.is_empty());
    }

    #[test]
    fn test_from_pairs_invalid() {
        assert!(ProxyConfig::from_pairs(vec!["noequals".to_string()]).is_err());
        assert!(ProxyConfig::from_pairs(vec!["x=ftp://bad".to_string()]).is_err());
        assert!(ProxyConfig::from_pairs(vec!["a/b=http://x".to_string()]).is_err());
    }

    #[test]
    fn test_empty_config() {
        let cfg = ProxyConfig::from_pairs(vec![]).unwrap();
        assert!(cfg.is_empty());
    }

    #[test]
    fn test_skip_headers() {
        assert!(skip_request_header("host"));
        assert!(skip_request_header("proxy-authorization"));
        assert!(!skip_request_header("authorization"));
        assert!(!skip_request_header("accept"));
        assert!(skip_response_header("transfer-encoding"));
        assert!(!skip_response_header("content-type"));
    }
}
