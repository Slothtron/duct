# duct

轻量级 HTTP/HTTPS 网络代理：提供 CONNECT 隧道与 HTTP 正向代理，共用一个监听端口。

## 功能特性

- **HTTP CONNECT 隧道代理**：转发 HTTPS 流量
- **HTTP 正向代理**：支持浏览器代理插件（如 SwitchyOmega）和 HTTP 请求转发
- **`/proxy/<name>` 透明转发网关**：按 name 把请求流式转发到固定配置的上游（如 Go module 镜像、AI provider），无认证、无缓存
- **HTTP Basic 认证**：可选保护 CONNECT 与 HTTP 正向代理（`--user` / `--passwd` 或 `DUCT_USER` / `DUCT_PASSWD`）
- **进程名伪装**：通过 `--disguise` 指定进程名
- **探活**：`GET /healthz` 返回进程存活状态
- **轻量部署**：Rust + tokio，单二进制运行

## 安装

```bash
cargo build --release
sudo cp target/release/duct /usr/local/bin/
```

## 使用方法

默认监听 `127.0.0.1:11088`：

```bash
duct

# 指定端口、监听地址
 duct --port 8080 --bind 127.0.0.1

# 调试日志
 duct -v
```

### HTTP Basic 认证

```bash
# CLI 参数（适合本地测试）
duct --user alice --passwd 'change-me'

# systemd 等服务环境推荐通过环境变量传入
DUCT_USER=alice DUCT_PASSWD='change-me' duct

# curl 使用认证
curl -x http://127.0.0.1:11088 --proxy-user alice:change-me https://example.com/
```

`--user` 和 `--passwd` 必须同时提供；未提供时认证关闭。无认证时请仅绑定本机或可信网络，勿直接将代理暴露到公网。

### 配置浏览器代理

在 SwitchyOmega 等代理插件中新增 HTTP 代理：地址 `127.0.0.1`，端口 `11088`（或实际配置端口）。

### 命令行测试

```bash
# HTTPS：CONNECT 隧道
curl -x http://127.0.0.1:11088 https://httpbin.org/get

# HTTP 正向代理
curl -x http://127.0.0.1:11088 http://httpbin.org/get

# 探活
curl http://127.0.0.1:11088/healthz
```

### 进程名伪装

某些环境会按发起连接的进程名（argv[0]）进行访问控制时，可选择 re-exec 并设置进程名：

```bash
duct --disguise curl
```

## `/proxy/<name>` 透明转发网关

把 `/proxy/<name>/<rest>` 原样转发到配置的上游 `<url>/<rest>`：请求 method / headers / body 与响应 status / headers / body 均流式透传。用于让宿主经容器内 duct 访问其网络可达的上游（如内网 Go module 镜像、AI provider）。

```bash
# 配置上游表（可重复）；也可用 DUCT_PROXY="name=url,name=url"
duct --proxy goproxy=https://mirrors.wps.cn/go/ --proxy aiproxy=https://api.example.com/
```

- 未知 `<name>` 或未配置任何上游时返回 `404`。
- **不做认证**：是否需要认证由接入方自行处理；客户端的 `Authorization` 原样转给上游、由上游校验，duct 不持有/不注入凭据。`/proxy/*` 不受 `--user`/`--passwd` 影响。
- **不做缓存**：每次请求都回源上游。
- 只转发到固定配置的上游，不是任意 host 的开放代理。

Go 侧示例（私有模块经容器内镜像解析）：

```bash
GOPROXY=http://127.0.0.1:11088/proxy/goproxy,https://goproxy.cn,direct
GONOSUMDB=ksogit.kingsoft.net   # 私有模块跳过 checksum 数据库
```

## 工具链

Rust 由 mise 管理（`mise.toml` 固定 `1.100.1` + `rustfmt`/`clippy` components）：

```bash
mise trust && mise install   # 首次：信任项目配置并装工具链
mise exec -- cargo build --release
mise exec -- cargo fmt --check
mise exec -- cargo clippy --all-targets -- -D warnings
mise exec -- cargo test
```

若 shell 已 `mise activate`，可直接用 `cargo ...`。`gcc` / `pkg-config` 等原生构建依赖由 NixOS 系统配置提供（`nixos-config` 的 `hosts/nixos-wsl/default.nix`）；`gcc` 是 `reqwest` 的 rustls/`ring` 构建所需的 C 编译器/链接器。

仓库不提供独立 `flake.nix`；语言运行时统一走 mise，原生依赖走系统配置。

## 开发与测试

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```
