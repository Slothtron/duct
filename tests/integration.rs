use duct::auth::AuthConfig;
use duct::proxy::ProxyConfig;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

/// Start an HTTP echo server that reads a request and sends back a canned response.
/// Returns the port it's listening on.
async fn start_http_echo_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(conn) => conn,
                Err(_) => break,
            };
            tokio::spawn(async move {
                // Read the full HTTP request (headers + optional body)
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let request = String::from_utf8_lossy(&buf[..n]);

                // Extract method and path
                let first_line = request.lines().next().unwrap_or("");
                let parts: Vec<&str> = first_line.split_whitespace().collect();
                let method = *parts.first().unwrap_or(&"GET");
                let path = *parts.get(1).unwrap_or(&"/");

                // Send canned HTTP response
                let body = format!("{{ \"method\": \"{method}\", \"path\": \"{path}\" }}");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{}",
                    body.len(),
                    body
                );
                // write_all returns a Result, we ignore errors
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    port
}

/// Start a duct server on a random port and return its address.
async fn start_duct() -> std::net::SocketAddr {
    start_duct_with_auth(None).await
}

/// Start a duct server with optional authentication.
async fn start_duct_with_auth(auth: Option<AuthConfig>) -> std::net::SocketAddr {
    start_duct_full(auth, ProxyConfig::default()).await
}

/// Start a duct server with auth and a /proxy routing table.
async fn start_duct_full(
    auth: Option<AuthConfig>,
    proxy_config: ProxyConfig,
) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        duct::server::run_from_listener(listener, auth, proxy_config)
            .await
            .unwrap();
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    addr
}

// ── Existing CONNECT tests ──

#[tokio::test]
async fn test_e2e_connect_tunnel_success() {
    let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_addr = echo_listener.local_addr().unwrap();
    let echo = tokio::spawn(async move {
        let (mut stream, _) = echo_listener.accept().await.unwrap();
        let mut buf = [0u8; 1024];
        let n = stream.read(&mut buf).await.unwrap();
        stream.write_all(&buf[..n]).await.unwrap();
    });

    let duct_addr = start_duct().await;

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    let req = format!(
        "CONNECT 127.0.0.1:{} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
        echo_addr.port(),
        echo_addr.port()
    );
    conn.write_all(req.as_bytes()).await.unwrap();

    let mut buf = [0u8; 1024];
    let n = conn.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).contains("200 Connection Established"));

    conn.write_all(b"hello").await.unwrap();
    let mut buf = [0u8; 1024];
    let n = conn.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], b"hello");

    echo.await.unwrap();
}

#[tokio::test]
async fn test_e2e_bad_request_non_connect() {
    let duct_addr = start_duct().await;

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    conn.write_all(b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n")
        .await
        .unwrap();

    let mut buf = [0u8; 1024];
    let n = conn.read(&mut buf).await.unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).contains("400 Bad Request"));
}

#[tokio::test]
async fn test_e2e_malformed_connect_request() {
    let duct_addr = start_duct().await;

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    conn.write_all(b"CONNECT host HTTP/1.1\r\n\r\n")
        .await
        .unwrap();

    let mut buf = [0u8; 1024];
    let n = conn.read(&mut buf).await.unwrap();
    assert!(
        String::from_utf8_lossy(&buf[..n]).contains("400 Bad Request"),
        "expected 400, got: {}",
        String::from_utf8_lossy(&buf[..n])
    );
}

#[tokio::test]
async fn test_e2e_unreachable_upstream() {
    let duct_addr = start_duct().await;

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    conn.write_all(b"CONNECT 127.0.0.1:1 HTTP/1.1\r\nHost: 127.0.0.1:1\r\n\r\n")
        .await
        .unwrap();

    let mut buf = [0u8; 1024];
    let n = conn.read(&mut buf).await.unwrap();
    let response = String::from_utf8_lossy(&buf[..n]);
    assert!(
        response.contains("502 Bad Gateway") || response.contains("504"),
        "expected 502 or 504, got: {response}"
    );
}

// ── HTTP forward proxy tests ──

#[tokio::test]
async fn test_e2e_http_proxy_get() {
    let upstream_port = start_http_echo_server().await;
    let duct_addr = start_duct().await;

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    let req = format!(
        "GET http://127.0.0.1:{}/hello HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUser-Agent: test\r\n\r\n",
        upstream_port, upstream_port
    );
    conn.write_all(req.as_bytes()).await.unwrap();

    // Read the full HTTP response
    let mut buf = vec![0u8; 4096];
    let n = conn.read(&mut buf).await.unwrap();
    let response = String::from_utf8_lossy(&buf[..n]);
    eprintln!("HTTP proxy GET response:\n{response}");

    assert!(
        response.contains("200 OK"),
        "expected 200 OK, got: {response}"
    );
    assert!(
        response.contains(r#""path": "/hello""#),
        "expected path /hello, got: {response}"
    );
    assert!(
        response.contains(r#""method": "GET""#),
        "expected method GET, got: {response}"
    );
}

#[tokio::test]
async fn test_e2e_http_proxy_post() {
    let upstream_port = start_http_echo_server().await;
    let duct_addr = start_duct().await;

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    let body = "key=value&name=test";
    let req = format!(
        "POST http://127.0.0.1:{}/api/data HTTP/1.1\r\n\
         Host: 127.0.0.1:{}\r\n\
         Content-Type: application/x-www-form-urlencoded\r\n\
         Content-Length: {}\r\n\
         \r\n\
         {}",
        upstream_port,
        upstream_port,
        body.len(),
        body
    );
    conn.write_all(req.as_bytes()).await.unwrap();

    // Read the full HTTP response
    let mut buf = vec![0u8; 4096];
    let n = conn.read(&mut buf).await.unwrap();
    let response = String::from_utf8_lossy(&buf[..n]);
    eprintln!("HTTP proxy POST response:\n{response}");

    assert!(
        response.contains("200 OK"),
        "expected 200 OK, got: {response}"
    );
    assert!(
        response.contains(r#""path": "/api/data""#),
        "expected path /api/data, got: {response}"
    );
}

#[tokio::test]
async fn test_e2e_http_proxy_malformed_url() {
    let duct_addr = start_duct().await;

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    // No absolute URL — should get 400
    conn.write_all(b"GET /just/a/path HTTP/1.1\r\nHost: example.com\r\n\r\n")
        .await
        .unwrap();

    let mut buf = [0u8; 1024];
    let n = conn.read(&mut buf).await.unwrap();
    let response = String::from_utf8_lossy(&buf[..n]);
    assert!(
        response.contains("400 Bad Request"),
        "expected 400, got: {response}"
    );
}

#[tokio::test]
async fn test_e2e_http_proxy_unreachable_upstream() {
    let duct_addr = start_duct().await;

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    // Port 1 is unreachable
    let req = "GET http://127.0.0.1:1/test HTTP/1.1\r\nHost: 127.0.0.1:1\r\n\r\n";
    conn.write_all(req.as_bytes()).await.unwrap();

    let mut buf = [0u8; 1024];
    let n = conn.read(&mut buf).await.unwrap();
    let response = String::from_utf8_lossy(&buf[..n]);
    assert!(
        response.contains("502") || response.contains("504"),
        "expected 502 or 504, got: {response}"
    );
}

#[tokio::test]
async fn test_e2e_http_proxy_with_query_string() {
    let upstream_port = start_http_echo_server().await;
    let duct_addr = start_duct().await;

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    let req = format!(
        "GET http://127.0.0.1:{}/search?q=rust&page=1 HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
        upstream_port, upstream_port
    );
    conn.write_all(req.as_bytes()).await.unwrap();

    let mut buf = vec![0u8; 4096];
    let n = conn.read(&mut buf).await.unwrap();
    let response = String::from_utf8_lossy(&buf[..n]);
    eprintln!("HTTP proxy query string response:\n{response}");

    assert!(
        response.contains("200 OK"),
        "expected 200 OK, got: {response}"
    );
    // The rebuild should preserve the query string: /search?q=rust&page=1
    assert!(
        response.contains(r#""path": "/search"#),
        "expected path with /search, got: {response}"
    );
}

// ── Authentication tests ──

fn auth_header(username: &str, password: &str) -> String {
    let credentials = format!("{}:{}", username, password);
    let encoded = base64_simple(&credentials);
    format!("Proxy-Authorization: Basic {}", encoded)
}

fn base64_simple(input: &str) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = input.as_bytes();
    let mut result = String::new();

    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;

        result.push(CHARS[((triple >> 18) & 0x3F) as usize] as char);
        result.push(CHARS[((triple >> 12) & 0x3F) as usize] as char);

        if chunk.len() > 1 {
            result.push(CHARS[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            result.push('=');
        }

        if chunk.len() > 2 {
            result.push(CHARS[(triple & 0x3F) as usize] as char);
        } else {
            result.push('=');
        }
    }
    result
}

#[tokio::test]
async fn test_e2e_connect_valid_auth() {
    let auth = AuthConfig {
        username: "alice".to_string(),
        password: "p@ss123".to_string(),
    };
    let duct_addr = start_duct_with_auth(Some(auth)).await;

    let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_addr = echo_listener.local_addr().unwrap();
    let echo = tokio::spawn(async move {
        let (mut stream, _) = echo_listener.accept().await.unwrap();
        let mut buf = [0u8; 1024];
        let n = stream.read(&mut buf).await.unwrap();
        stream.write_all(&buf[..n]).await.unwrap();
    });

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    let req = format!(
        "CONNECT 127.0.0.1:{} HTTP/1.1\r\n\
         Host: 127.0.0.1:{}\r\n\
         {}\r\n\
         \r\n",
        echo_addr.port(),
        echo_addr.port(),
        auth_header("alice", "p@ss123")
    );
    conn.write_all(req.as_bytes()).await.unwrap();

    let mut buf = [0u8; 1024];
    let n = conn.read(&mut buf).await.unwrap();
    let response = String::from_utf8_lossy(&buf[..n]);
    assert!(
        response.contains("200 Connection Established"),
        "expected 200, got: {response}"
    );

    conn.write_all(b"hello through auth tunnel").await.unwrap();
    let mut buf = [0u8; 1024];
    let n = conn.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], b"hello through auth tunnel");

    echo.await.unwrap();
}

#[tokio::test]
async fn test_e2e_connect_without_auth_returns_407() {
    let auth = AuthConfig {
        username: "alice".to_string(),
        password: "p@ss123".to_string(),
    };
    let duct_addr = start_duct_with_auth(Some(auth)).await;

    let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_addr = echo_listener.local_addr().unwrap();

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    let req = format!(
        "CONNECT 127.0.0.1:{} HTTP/1.1\r\n\
         Host: 127.0.0.1:{}\r\n\
         \r\n",
        echo_addr.port(),
        echo_addr.port()
    );
    conn.write_all(req.as_bytes()).await.unwrap();

    let mut buf = [0u8; 1024];
    let n = conn.read(&mut buf).await.unwrap();
    let response = String::from_utf8_lossy(&buf[..n]);
    assert!(response.contains("407"), "expected 407, got: {response}");
    assert!(
        response.contains("Proxy Authentication Required"),
        "expected Proxy Authentication Required, got: {response}"
    );
}

#[tokio::test]
async fn test_e2e_connect_wrong_password_returns_407() {
    let auth = AuthConfig {
        username: "alice".to_string(),
        password: "p@ss123".to_string(),
    };
    let duct_addr = start_duct_with_auth(Some(auth)).await;

    let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_addr = echo_listener.local_addr().unwrap();

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    let req = format!(
        "CONNECT 127.0.0.1:{} HTTP/1.1\r\n\
         Host: 127.0.0.1:{}\r\n\
         {}\r\n\
         \r\n",
        echo_addr.port(),
        echo_addr.port(),
        auth_header("alice", "wrongpass")
    );
    conn.write_all(req.as_bytes()).await.unwrap();

    let mut buf = [0u8; 1024];
    let n = conn.read(&mut buf).await.unwrap();
    let response = String::from_utf8_lossy(&buf[..n]);
    assert!(response.contains("407"), "expected 407, got: {response}");
}

#[tokio::test]
async fn test_e2e_http_proxy_valid_auth() {
    let auth = AuthConfig {
        username: "alice".to_string(),
        password: "p@ss123".to_string(),
    };
    let duct_addr = start_duct_with_auth(Some(auth)).await;
    let upstream_port = start_http_echo_server().await;

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    let req = format!(
        "GET http://127.0.0.1:{}/auth-test HTTP/1.1\r\n\
         Host: 127.0.0.1:{}\r\n\
         {}\r\n\
         \r\n",
        upstream_port,
        upstream_port,
        auth_header("alice", "p@ss123")
    );
    conn.write_all(req.as_bytes()).await.unwrap();

    let mut buf = vec![0u8; 4096];
    let n = conn.read(&mut buf).await.unwrap();
    let response = String::from_utf8_lossy(&buf[..n]);
    assert!(
        response.contains("200 OK"),
        "expected 200 OK, got: {response}"
    );
}

#[tokio::test]
async fn test_e2e_http_proxy_without_auth_returns_407() {
    let auth = AuthConfig {
        username: "alice".to_string(),
        password: "p@ss123".to_string(),
    };
    let duct_addr = start_duct_with_auth(Some(auth)).await;
    let upstream_port = start_http_echo_server().await;

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    let req = format!(
        "GET http://127.0.0.1:{}/test HTTP/1.1\r\n\
         Host: 127.0.0.1:{}\r\n\
         \r\n",
        upstream_port, upstream_port
    );
    conn.write_all(req.as_bytes()).await.unwrap();

    let mut buf = [0u8; 1024];
    let n = conn.read(&mut buf).await.unwrap();
    let response = String::from_utf8_lossy(&buf[..n]);
    assert!(response.contains("407"), "expected 407, got: {response}");
}

#[tokio::test]
async fn test_e2e_auth_disabled_backward_compat() {
    // Without auth, existing behavior should still work
    let duct_addr = start_duct().await; // no auth
    let upstream_port = start_http_echo_server().await;

    let mut conn = tokio::net::TcpStream::connect(duct_addr).await.unwrap();
    let req = format!(
        "GET http://127.0.0.1:{}/compat HTTP/1.1\r\n\
         Host: 127.0.0.1:{}\r\n\
         \r\n",
        upstream_port, upstream_port
    );
    conn.write_all(req.as_bytes()).await.unwrap();

    let mut buf = vec![0u8; 4096];
    let n = conn.read(&mut buf).await.unwrap();
    let response = String::from_utf8_lossy(&buf[..n]);
    assert!(
        response.contains("200 OK"),
        "expected 200 OK (auth disabled), got: {response}"
    );
}

// ── /proxy transparent relay tests ──

/// Mock upstream: reads request headers + Content-Length body, returns a canned
/// JSON response echoing method / path / authorization / body.
async fn start_proxy_upstream() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(c) => c,
                Err(_) => break,
            };
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end;
                loop {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let first = head.lines().next().unwrap_or("").to_string();
                let parts: Vec<&str> = first.split_whitespace().collect();
                let method = parts.first().copied().unwrap_or("GET");
                let path = parts.get(1).copied().unwrap_or("/");
                let authz = head
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                    .and_then(|l| l.split_once(':'))
                    .map(|(_, v)| v.trim().to_string())
                    .unwrap_or_default();
                let clen: usize = head
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                    .and_then(|l| l.split_once(':'))
                    .and_then(|(_, v)| v.trim().parse().ok())
                    .unwrap_or(0);
                let mut body = buf[header_end..].to_vec();
                while body.len() < clen {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&tmp[..n]);
                }
                let body_str = String::from_utf8_lossy(&body).to_string();
                let resp_body = format!(
                    "{{\"method\":\"{method}\",\"path\":\"{path}\",\"authorization\":\"{authz}\",\"body\":\"{body_str}\"}}"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    port
}

/// Read a full HTTP response until the server closes the connection.
async fn read_response(conn: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let _ = conn.read_to_end(&mut buf).await;
    String::from_utf8_lossy(&buf).to_string()
}

#[tokio::test]
async fn test_proxy_get_passthrough_and_path_rewrite() {
    let up = start_proxy_upstream().await;
    let cfg = ProxyConfig::from_pairs(vec![format!("goproxy=http://127.0.0.1:{up}")]).unwrap();
    let duct = start_duct_full(None, cfg).await;

    let mut conn = tokio::net::TcpStream::connect(duct).await.unwrap();
    conn.write_all(b"GET /proxy/goproxy/foo/@v/list HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .await
        .unwrap();
    let resp = read_response(&mut conn).await;
    assert!(resp.contains("200 OK"), "expected 200, got: {resp}");
    assert!(
        resp.contains(r#""path":"/foo/@v/list""#),
        "path rewrite wrong: {resp}"
    );
    assert!(resp.contains(r#""method":"GET""#));
}

#[tokio::test]
async fn test_proxy_post_body_forwarded() {
    let up = start_proxy_upstream().await;
    let cfg = ProxyConfig::from_pairs(vec![format!("aiproxy=http://127.0.0.1:{up}")]).unwrap();
    let duct = start_duct_full(None, cfg).await;

    let mut conn = tokio::net::TcpStream::connect(duct).await.unwrap();
    let body = "{\"prompt\":\"hi\"}";
    let req = format!(
        "POST /proxy/aiproxy/v1/chat HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    conn.write_all(req.as_bytes()).await.unwrap();
    let resp = read_response(&mut conn).await;
    assert!(resp.contains("200 OK"), "expected 200, got: {resp}");
    assert!(resp.contains(r#""method":"POST""#));
    assert!(resp.contains(r#""path":"/v1/chat""#));
    assert!(resp.contains("prompt"), "body not forwarded: {resp}");
}

#[tokio::test]
async fn test_proxy_authorization_passed_through() {
    let up = start_proxy_upstream().await;
    let cfg = ProxyConfig::from_pairs(vec![format!("aiproxy=http://127.0.0.1:{up}")]).unwrap();
    let duct = start_duct_full(None, cfg).await;

    let mut conn = tokio::net::TcpStream::connect(duct).await.unwrap();
    conn.write_all(
        b"GET /proxy/aiproxy/v1/models HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer sk-test\r\n\r\n",
    )
    .await
    .unwrap();
    let resp = read_response(&mut conn).await;
    assert!(
        resp.contains("Bearer sk-test"),
        "Authorization not passed: {resp}"
    );
}

#[tokio::test]
async fn test_proxy_unknown_name_404() {
    let up = start_proxy_upstream().await;
    let cfg = ProxyConfig::from_pairs(vec![format!("goproxy=http://127.0.0.1:{up}")]).unwrap();
    let duct = start_duct_full(None, cfg).await;

    let mut conn = tokio::net::TcpStream::connect(duct).await.unwrap();
    conn.write_all(b"GET /proxy/nope/x HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .await
        .unwrap();
    let resp = read_response(&mut conn).await;
    assert!(resp.contains("404"), "expected 404, got: {resp}");
}

#[tokio::test]
async fn test_proxy_unconfigured_404() {
    let duct = start_duct().await; // empty proxy table
    let mut conn = tokio::net::TcpStream::connect(duct).await.unwrap();
    conn.write_all(b"GET /proxy/goproxy/x HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .await
        .unwrap();
    let resp = read_response(&mut conn).await;
    assert!(resp.contains("404"), "expected 404, got: {resp}");
}

#[tokio::test]
async fn test_proxy_bypasses_duct_auth() {
    let up = start_proxy_upstream().await;
    let cfg = ProxyConfig::from_pairs(vec![format!("goproxy=http://127.0.0.1:{up}")]).unwrap();
    let auth = AuthConfig {
        username: "alice".to_string(),
        password: "p@ss123".to_string(),
    };
    let duct = start_duct_full(Some(auth), cfg).await;

    // No Proxy-Authorization: /proxy must still work (auth handled by upstream).
    let mut conn = tokio::net::TcpStream::connect(duct).await.unwrap();
    conn.write_all(b"GET /proxy/goproxy/foo HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .await
        .unwrap();
    let resp = read_response(&mut conn).await;
    assert!(
        resp.contains("200 OK"),
        "/proxy should bypass duct auth, got: {resp}"
    );
}

#[tokio::test]
async fn test_proxy_upstream_unreachable_502() {
    let cfg = ProxyConfig::from_pairs(vec!["goproxy=http://127.0.0.1:1".to_string()]).unwrap();
    let duct = start_duct_full(None, cfg).await;
    let mut conn = tokio::net::TcpStream::connect(duct).await.unwrap();
    conn.write_all(b"GET /proxy/goproxy/x HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .await
        .unwrap();
    let resp = read_response(&mut conn).await;
    assert!(
        resp.contains("502") || resp.contains("504"),
        "expected 502/504, got: {resp}"
    );
}

#[tokio::test]
async fn test_proxy_sse_stream_passthrough() {
    // Upstream emits an SSE stream (chunked, no Content-Length) in two flushes.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf).await;
        let _ = stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            )
            .await;
        let chunk = |data: &str| format!("{:x}\r\n{}\r\n", data.len(), data);
        let _ = stream.write_all(chunk("data: first\n\n").as_bytes()).await;
        let _ = stream.flush().await;
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let _ = stream.write_all(chunk("data: second\n\n").as_bytes()).await;
        let _ = stream.write_all(b"0\r\n\r\n").await;
        let _ = stream.flush().await;
    });

    let cfg = ProxyConfig::from_pairs(vec![format!("aiproxy=http://127.0.0.1:{up}")]).unwrap();
    let duct = start_duct_full(None, cfg).await;
    let mut conn = tokio::net::TcpStream::connect(duct).await.unwrap();
    conn.write_all(b"GET /proxy/aiproxy/v1/stream HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .await
        .unwrap();
    let resp = read_response(&mut conn).await;
    assert!(
        resp.contains("text/event-stream"),
        "SSE content-type lost: {resp}"
    );
    assert!(resp.contains("data: first"), "first SSE event lost: {resp}");
    assert!(
        resp.contains("data: second"),
        "second SSE event lost: {resp}"
    );
}
