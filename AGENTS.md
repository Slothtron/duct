# AGENTS.md

`duct` 是一个 **Rust + tokio** 轻量级 HTTP/HTTPS 网络代理，单二进制、单端口提供：

- HTTP CONNECT 隧道代理
- HTTP absolute-form 正向代理
- `/proxy/<name>` 有界透明反向网关：按 name 转发到固定配置的上游，无认证、无缓存
- 可选 HTTP Basic 代理认证
- `/healthz` 进程存活探测

Before editing: `README.md` is the user-facing contract. Keep behavior and documentation aligned.

## Commands

Rust 由项目 `mise.toml` 管理（1.100.1 + rustfmt/clippy）；原生构建依赖（gcc/pkg-config）由 NixOS 系统配置提供。工具链未激活时用 `mise exec -- <cmd>`：

```bash
cargo build --release
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check

cargo run -- -v
RUST_LOG=debug cargo run -- -v
```

## Repository layout

```
Cargo.toml       # tokio/clap/tracing stack
src/
  main.rs        # CLI → process-name disguise → tracing → listener
  lib.rs         # public module exports
  server.rs      # TCP accept loop, healthz, /proxy, CONNECT/HTTP dispatch and auth
  connect.rs     # CONNECT tunnel and upstream connection timeout
  auth.rs        # HTTP Basic auth parsing and checking
  proxy.rs       # /proxy/<name> transparent relay to configured upstreams
tests/
  integration.rs # CONNECT, HTTP forward proxy, /proxy relay and authentication coverage
docs/
  deploy.md      # systemd deployment and proxy verification
  go-module-proxy.md # /proxy gateway design (goproxy/aiproxy relay)
```

## Core behavior

`server.rs::handle_connection` reads one request line:

```
GET /healthz                        → 200 ok
<method> /proxy/<name>/<rest>       → proxy::handle_relay (no auth, transparent stream relay)
CONNECT host:port                   → optional auth → connect::handle_connect
absolute-form HTTP request          → optional auth → rewrite path → upstream forward
other origin-form relative request  → 400 Bad Request
```

Basic authentication applies to CONNECT and HTTP forward-proxy requests. Keep `/healthz` and `/proxy/*` available without proxy authentication: `/healthz` for process-level liveness checks, `/proxy/*` because authentication is handled by the client/upstream (the client's `Authorization` header is forwarded verbatim and validated by the upstream).

`/proxy/<name>` is a bounded transparent reverse gateway, not an open proxy: it forwards only to fixed configured upstreams (`--proxy <name>=<url>`), does not inject or check credentials, and does not cache. An unknown `<name>` or an unconfigured gateway returns 404. Do not turn it into arbitrary-host forwarding, and keep CONNECT and absolute-form behavior unchanged. See `docs/go-module-proxy.md` for the design.

## Conventions

- Use structured `tracing` fields and keep comments concise and consistent with nearby code.
- Keep unit tests co-located in `src/` and end-to-end socket tests in `tests/integration.rs`.
- Preserve request-line/header size limits and test CONNECT, absolute-form forwarding, auth success/failure, health checks, unsupported relative paths, and `/proxy` relay (transparent GET/POST, streaming, unknown-name 404).
- `/proxy` relay must stream request and response bodies (never buffer a whole body), pass through upstream status codes verbatim, and forward `Authorization` without injecting credentials.
- Required gates: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`.
