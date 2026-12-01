# duct 部署指南

将 duct 部署为 systemd 系统服务，实现 HTTP/HTTPS 网络代理后台常驻与开机自启。

## 前提

- Rust 工具链已安装
- systemd 可用（WSL2 需确认 systemd 已启用）
- `sudo` 权限

## 快速部署

### 1. 编译并安装

```bash
cargo build --release
sudo cp target/release/duct /usr/local/bin/
```

### 2. 配置代理认证（可选）

```bash
sudo mkdir -p /etc/duct
sudo tee /etc/duct/env << 'EOF'
DUCT_USER=proxyuser
DUCT_PASSWD=change-me-to-a-strong-password
EOF
sudo chmod 600 /etc/duct/env
sudo chown root:root /etc/duct/env
```

`/etc/duct/env` 明文保存密码，应限制为仅 root 可读。未设置认证时，只应绑定本机或可信网络。

### 3. 创建 systemd 服务单元

```bash
sudo tee /etc/systemd/system/duct.service << 'EOF'
[Unit]
Description=duct HTTP/HTTPS Proxy
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
EnvironmentFile=-/etc/duct/env
ExecStart=/usr/local/bin/duct --bind 127.0.0.1 --port 11088
Restart=on-failure
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=full
ProtectHome=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
MemoryDenyWriteExecute=yes

[Install]
WantedBy=multi-user.target
EOF
```

如确需向局域网提供代理，将 `--bind` 改为对应内网地址；监听所有接口（`0.0.0.0`）时务必启用 Basic 认证并配置防火墙。

### 4. 启动服务并验证

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now duct
sudo systemctl status duct

# HTTP CONNECT 隧道
curl -x http://127.0.0.1:11088 https://httpbin.org/get

# HTTP 正向代理
curl -x http://127.0.0.1:11088 http://httpbin.org/get

# 进程存活探测
curl http://127.0.0.1:11088/healthz
```

启用认证后，为 curl 增加 `--proxy-user proxyuser:password`。

## 日志与管理

```bash
sudo journalctl -u duct -f
sudo systemctl restart duct
sudo systemctl stop duct
sudo systemctl start duct
```

更改监听地址或端口后执行 `sudo systemctl daemon-reload && sudo systemctl restart duct`。

## `/proxy/<name>` 透明转发网关

duct 可按 `name` 把 `/proxy/<name>/<rest>` 流式转发到固定配置的上游，用于让宿主经 duct 访问其网络可达的上游（如内网 Go module 镜像、AI provider）。

```bash
# 命令行（可重复 --proxy）
duct --proxy goproxy=https://mirrors.wps.cn/go/ --proxy aiproxy=https://api.example.com/

# 或环境变量（逗号分隔的 name=url）
DUCT_PROXY="goproxy=https://mirrors.wps.cn/go/,aiproxy=https://api.example.com/" duct
```

systemd 服务可将上游写入 `/etc/duct/env`：

```bash
sudo tee -a /etc/duct/env << 'EOF'
DUCT_PROXY=goproxy=https://mirrors.wps.cn/go/
EOF
sudo systemctl daemon-reload && sudo systemctl restart duct
```

要点：

- 未知 `<name>` 或未配置任何上游时返回 `404`；拒绝 `..` 越界路径（400）。
- **不做认证**：`/proxy/*` 不受 `--user`/`--passwd` 约束；客户端的 `Authorization` 原样转给上游、由上游校验。是否需要认证由接入方自行处理。
- **不做缓存**：每次请求回源；不透传/不追随上游重定向（状态码原样返回）；上游不可达 → 502，超时 → 504。
- 只转发到固定配置的上游，不是任意 host 的开放代理。
- Go 侧示例：`GOPROXY=http://127.0.0.1:11088/proxy/goproxy,https://goproxy.cn,direct`（私有模块按需设 `GONOSUMDB`）。

验证：

```bash
# 认证由上游处理：Authorization 原样透传
curl -H 'Authorization: Bearer <key>' http://127.0.0.1:11088/proxy/aiproxy/v1/models
```

注意：`mirrors.wps.cn/go/` 实测**不服务** `ksogit.kingsoft.net/*` 私有模块（返回 200 空 body，Go 不会回落），因此不要把 `/proxy/goproxy` 当作私有模块解法。私有模块走 `direct` + `?go-get=1` + git over SSH，用带认证的 `HTTPS_PROXY=http://user:pass@127.0.0.1:11088` 即可。

## SASE 容器接线（yunshu podman）

容器内 `/opt/duct/chrome` 由宿主 bind mount 覆盖为新版 duct，配置放在 `~/.config/yunshu/duct.env`：

```bash
# ~/.config/yunshu/duct.env（仅 root/本人可读）
DUCT_USER=...
DUCT_PASSWD=...
DUCT_PROXY=aiproxy=https://ai-kas.kso.net/codeplan
```

**二进制来自 GitHub Release，由 Nix 校验后挂入容器**。`nixos-config/hosts/common/yunshu-vpn.nix` 用 `pkgs.fetchurl` 拉取 CI 产出的 musl 静态 tarball，校验 sha256、解包到 Nix store，再 `-v <store>/bin/duct:/opt/duct/chrome:ro` 挂入。升级只需改 `ductVersion` 与 `hash`，`nrb` 重建即可。

**为什么必须是 musl 静态产物**：容器是 Ubuntu 22.04（glibc 2.35），Nix 默认构建产物的 ELF 解释器指向 `/nix/store/.../ld-linux`（glibc 2.42），容器里不存在，会报 `No such file or directory` 起不来。CI workflow（`.github/workflows/release.yml`）已固定用 musl 目标构建并校验无 ELF INTERP，本地开发一般不需要再手工构建；如需本地复现：

```bash
nix shell nixpkgs#legacyPackages.x86_64-linux.pkgsCross.musl64.stdenv.cc -c bash -c '
  export PATH="$HOME/.cargo/bin:$PATH"
  MUSL_GCC=$(command -v x86_64-unknown-linux-musl-gcc)
  CC_x86_64_unknown_linux_musl="$MUSL_GCC" \
  CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$MUSL_GCC" \
  cargo build --release --target x86_64-unknown-linux-musl
'
```

CI 产物（tag `v<version>` 触发 `.github/workflows/release.yml`）：`https://github.com/Slothtron/duct/releases`，asset 为 `duct-<version>-x86_64-unknown-linux-musl.tar.gz` + 同名 `.sha256`。手工下载校验：

```bash
gh release download v0.2.0 --repo Slothtron/duct
sha256sum -c duct-0.2.0-x86_64-unknown-linux-musl.tar.gz.sha256
```

验证（生产端口 11088）：

```bash
curl http://127.0.0.1:11088/healthz
curl -H 'Authorization: Bearer <wpsai-key>' http://127.0.0.1:11088/proxy/aiproxy/v1/models
```

## WSL2 systemd 支持

在 `/etc/wsl.conf` 中启用：

```ini
[boot]
systemd=true
```

然后在 Windows PowerShell 中执行 `wsl --shutdown`，重新进入 WSL 后确认服务状态：

```bash
systemctl list-units --type=service --state=running | grep duct
```

## 故障排查

- 服务启动失败：`sudo journalctl -u duct -n 50 --no-pager`
- 端口冲突：`sudo ss -tlnp | grep 11088`
- 检查服务监听：`sudo systemctl status duct`
- 检查认证配置权限：`sudo ls -l /etc/duct/env`
