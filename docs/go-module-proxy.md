# duct `/proxy/*` 通用流量转发网关 — 设计方案

> 状态：设计草案 v5（2026-12-01）
> 范围：通用 `/proxy/<name>` **透明流量转发**——按 `name` 把请求转给固定配置的上游，原样转发 method / headers / body，流式透传响应。
> **不做 auth**（是否认证、凭据提供由接入方自行处理，`Authorization` 原样透传，上游校验）；**不做缓存**；不取模块、不解析应用语义。
> 首批实例：`/proxy/goproxy` → Go module 镜像（如 `https://mirrors.wps.cn/go/`）；`/proxy/aiproxy` → AI provider。
> 关联问题：`~/dev/work/kso/sap` 的 `make gen` / `go mod tidy` 解析私有模块时宿主到不了上游；duct 所在容器有 SASE 内网路由，可代为转发。

---

## 1. 背景与依据

- `duct` 已是 Rust + tokio 单端口代理，监听 `127.0.0.1:11088`，提供 CONNECT 隧道、absolute-form 正向代理和 `/healthz`，并支持 `--disguise` 进程名伪装（容器中以 `chrome` 运行）。
- SASE 客户端所在容器内 `/opt/duct/chrome` 即为本项目的二进制（entrypoint 以 `--disguise chrome --bind 0.0.0.0 --port 11088` 启动）。容器有 `tun0` 和内网路由，能到达宿主到不了的内网服务。
- **机理**：宿主到不了的上游（内网 Go 镜像、AI provider），由容器内的 duct 代为转发。对 Go 而言，一旦模块由 GOPROXY 端点供给，就**不再发 `?go-get=1` 发现请求**。
- **运行前提（须确认）**：每个配置的上游必须 **从 duct 所在网络可达**。relay 本身不取内容、不做认证——上游服务什么、要不要认证，都由上游/接入方决定。

## 2. 目标 / 非目标

**目标**
- 在 `11088` 同一端口增加 `/proxy/<name>` 前缀路由，按 `name` 查表转发到**固定配置的上游**。
- **透明转发**：原样转发请求 method / headers / body，**流式透传**响应 status / headers / body（含 404/410，让 Go 回落）。
- 多上游**零代码扩展**：加上游 = 加一行配置。
- 现有 CONNECT / absolute-form / `/healthz` 行为不变。

**非目标**
- **不做 auth**：不注入凭据、不要求认证、不校验认证。是否需要 auth 由**接入方自行处理**；客户端的 `Authorization` 原样透传给上游，由上游校验。duct 不持有任何凭据。
- **不做任何缓存**：每次请求都回源上游。
- **不取模块 / 不解析应用语义**：不做 git2 / SSH / zip / pseudo-version；不区分 goproxy/aiproxy 的业务含义，一律透明转发。
- **不做任意 host 转发**：只转给固定配置的上游，不是开放代理。
- 不把 duct 变成通用反向代理网关之外的东西；不替代公共镜像。

### 2.1 路线决策

- **为什么泛化**：relay 核心对所有上游同构（剥前缀 → 拼 URL → 转发 → 流式透传）。`/proxy/<name>` + `name → upstream` 表把「加路由」变「加配置」，goproxy/aiproxy 只是表项。
- **为什么不用 Caddy**：纯转发在普通环境本该用 Caddy/nginx，但此处不行：(1) Caddy 原生不支持 CONNECT 正向代理，替代不了 duct 本体（`ssh-proxy-yunshu.py` / `yunshu-cli` 依赖）；(2) SASE 按进程名（argv[0]）放行/路由 egress，独立 `caddy` 进程大概率出不了网，转发必须跑在 `--disguise chrome` 的 duct 进程内；(3) 单二进制/单端口/极简容器/厂商 entrypoint 约束。故用 `reqwest`+`rustls` 在 duct 内写少量胶水。**待验证**：SASE 是否确按进程名控制 egress。
- **历史张力（须自觉接受）**：`913005a refactor: remove aiproxy and MCP forwarding, keep only network proxy` 刚把应用转发删掉以回归纯网络代理。本方案以「通用透明网关」形式重新引入应用转发，是一次**身份转变**：duct = 网络正向代理 + 有界透明反向网关。

## 3. 契约变更（实施前必须处理）

`AGENTS.md` 当前写明：

> The service is a forward proxy, not a reverse proxy; do not add application-specific routes or upstream configuration.

`/proxy/<name>` 正是应用特定路由 + 固定上游配置。实施本方案时必须同步：

1. 更新 `AGENTS.md` 的 Core behavior / Conventions：把 `/proxy/<name>` 定义为 duct 的一等子路由（**有界透明反向网关**：固定上游、无 auth、无缓存），声明 relative-path 例外（「除 `/healthz`、`/proxy/*` 外一律 400」）。如实反映 §2.1 的身份转变。
2. 更新 `README.md`（用户契约）：`/proxy/<name>` 配置与转发语义、Go 侧 `GOPROXY` 示例、auth 由接入方自理的说明。
3. 更新 `tests/integration.rs`：新增 `/proxy/*` 用例，保证既有 CONNECT / absolute-form / auth / healthz 回归通过。

## 4. 对外接口

**路由**：`/proxy/<name>/<rest>` → 查 `name` 的上游 → 剥掉 `/proxy/<name>` → 拼到上游 base path → 透明转发。未知 `name` → 404。

| 实例 | 上游示例 | 说明 |
| --- | --- | --- |
| `/proxy/goproxy/<module>/@v/...` | `https://mirrors.wps.cn/go/` | Go module 协议端点（list/.info/.mod/.zip/@latest）原样透传 |
| `/proxy/aiproxy/v1/chat/completions` | `https://<ai-provider>/` | AI provider API，POST body / SSE 响应原样透传 |

**Go 侧配置**

```
GOPROXY=http://127.0.0.1:11088/proxy/goproxy,https://goproxy.cn,direct
GONOSUMDB=ksogit.kingsoft.net   # 私有模块跳过 checksum 数据库；按上游覆盖范围调整
```

**转发语义（透明）**
- 请求：method（GET/POST/…）、headers、body 原样转发；`Host` 重写为上游 host；客户端 `Authorization` **原样透传**；不转发 `Proxy-Authorization`。
- 响应：status / headers / body **流式透传**，不吞掉/改写上游状态码。

**认证（duct 不参与）**
- `/proxy/*` **免 duct 认证**（不走 `--user`/`--passwd` 的 `Proxy-Authorization` 检查，类比 `/healthz`）。
- 是否需要认证、凭据从哪来，由**接入方自行处理**：客户端自带 `Authorization`（如 AI API key），duct 原样转给上游，上游校验。
- **duct 不持有/不注入任何凭据**，故无「存了 key 被白嫖」风险；访问控制由接入方/上游 + 网络隔离负责。
- 容器 entrypoint 是 `--bind 0.0.0.0`，`/proxy/*` 无 duct 认证；**网络隔离（宿主 `-p 127.0.0.1:` 收口）是主要边界**。`main.rs` 的「0.0.0.0 无认证」告警应在启用 `/proxy/*` 时升级提示。

**状态码语义（`GOPROXY` 用 `,` 时仅 404/410 回落，其它错误停止）**
- 上游 `200/404/410/5xx` **原样透传**。
- duct 自身错误：上游连接失败 → `502`；连接超时 → `504`；请求路径非法 → `400`；未知 `name` → `404`。
- 未配置任何上游时 `/proxy/*` 返回 `404`，默认行为不变。

## 5. 代码改造点

### 5.1 `src/server.rs::handle_connection`

在「relative path → 400」（`server.rs:127`）之前插入 `/proxy/` 分支：

```
GET/POST/… /proxy/<name>/<rest>  → read_headers(MAX_HTTP_REQUEST_BYTES)
                                 → proxy::handle_relay(name, rest, &headers, &cfg, &mut stream).await
```

约束：
- 请求侧 headers 沿用 `read_headers` 与现有上限；**请求 body 与响应 body 均流式转发，不整体缓冲**。
- 不改 `parse_proxy_url` / `rebuild_request_line` / `check_auth` 的既有语义；`/proxy/*` 绕过 `check_auth`。
- **配置穿透**：`run` / `run_from_listener(listener, auth)`（`server.rs:15`）需新增 `ProxyConfig`（`name → RelayTarget` 表）穿过 `handle_connection`，并同步改测试 helper `start_duct_with_auth`。
- tracing 结构化字段：`name`、`upstream`、`method`、`path`、`status`、`outcome`。

### 5.2 新模块 `src/proxy.rs`

- `pub mod proxy;` 加入 `src/lib.rs`。
- 共享 relay + 路由表：

```rust
struct RelayTarget { upstream: Url }            // 仅上游；无 auth/无缓存字段
struct ProxyConfig { targets: HashMap<String, RelayTarget> }
```

- 职责：
  - **name 路由**：取 `/proxy/` 后首段为 `name`，查表；未知 → 404。
  - **URL 构造**：剥 `/proxy/<name>`，拼上游 base path；保留 escaped 路径中的 `/`、`!`；归一化斜杠避免 `//`；拒绝非法/越界路径。
  - **请求转发**：原样 method + headers（`Host` 重写、`Authorization` 透传）+ **body 流式**（Content-Length / chunked）。
  - **响应透传**：status + headers + body **流式**写回；支持定长（zip）与 chunked/SSE（逐块 flush）。
  - **错误映射**：连接失败 → 502，超时 → 504，路径非法 → 400。
- 独立于现有 raw-TCP 正向代理的新代码路径（现有 forward proxy 不做 TLS 客户端，无法取 `https://` 上游）。

### 5.3 CLI / 配置（`src/main.rs`）

| CLI | 环境变量 | 含义 |
| --- | --- | --- |
| `--proxy <name>=<url>`（可重复） | `DUCT_PROXY`（`name=url` 逗号分隔） | 上游表，如 `--proxy goproxy=https://mirrors.wps.cn/go/ --proxy aiproxy=https://<ai-provider>/`。**未配置时 `/proxy/*` 返回 404** |

- 纯转发后每路由配置只剩上游 URL，故**可重复 CLI 足够**，保持 duct 的 CLI/env 风格，不引入配置文件机制。
- 注意：`DUCT_PROXY` 以逗号分隔 `name=url`，上游 URL 含逗号时会冲突——若将来 URL 复杂或需 per-route knob（超时等），再升级为配置文件（`--proxy-config <path>`，TOML）。
- v2–v4 的 allowlist / SSH 凭据 / 缓存 / upstream-auth / require_auth 配置**全部移除**：透明转发不取模块、不缓存、不做 auth。

### 5.4 依赖面

当前 `Cargo.toml` 极简（tokio/clap/tracing/anyhow）。需新增 **HTTP 客户端 + TLS**（如 `reqwest` + `rustls-tls`，启用 stream，支持请求体流式）。纯 Rust 栈、无原生 git 依赖，轻量；但仍是身份扩张（正向代理 → 有界透明反向网关），需契约接受。Nix 按常规 Rust crate 打包。

## 6. 转发语义（核心）

- **URL 拼接**：`/proxy/<name>/<rest>` → `<upstream-base> + <rest>`。例：`/proxy/goproxy/ksogit…/@v/list` + `https://mirrors.wps.cn/go/` → `https://mirrors.wps.cn/go/ksogit…/@v/list`。base 末尾斜杠与 rest 前导斜杠归一化。
- **请求头**：`Host` 重写为上游 host；`Authorization` 等原样透传；不转发 `Proxy-Authorization`。
- **请求 body**：GET 无 body；POST（aiproxy）把客户端 body **流式**转给上游（按 Content-Length 或 chunked），不整体缓冲。
- **响应**：透传 status 与 headers；body 流式（`reqwest` bytes stream → 逐块写回）。定长 zip 透传 `content-length`；SSE 无 content-length、chunked、**逐块即时 flush**。**禁止把整个 body 读进内存**。
- **超时**：连接超时复用 `connect::UPSTREAM_CONNECT_TIMEOUT`（10s）；body 流式不设短总超时（大 zip / 长推理需要时间），可配空闲超时。
- **回落**：上游 404/410 原样透传，Go 自动试 chain 下一项；5xx 透传，Go 停止。

## 7. 并发与流式（无缓存、无 auth）

- 每个请求独立回源上游，duct 不保存任何内容、不持有凭据。
- 无共享可变状态 → 无需锁/原子写/TTL；并发由 tokio 任务 + `reqwest` 连接池天然处理。
- 大 body（zip 可达 500MiB）与 SSE 长连接均逐块流式，禁止整体缓冲（见 §6）。

## 8. NixOS / 部署接线

- 本项目二进制可直接替换容器内 `/opt/duct/chrome`：保持 `--disguise chrome --bind ... --port ...` 兼容，bind mount 挂入，无需改厂商 entrypoint；写明回滚方式。
- **无需挂载 SSH key / known_hosts / 缓存 / 任何凭据**（透明转发，不取内容、不缓存、不做 auth）。
- 启动追加 `--proxy goproxy=https://mirrors.wps.cn/go/`（及按需 `--proxy aiproxy=...`，或经 `DUCT_PROXY`）。须确认容器到各上游可达且 TLS 证书可校验。
- 宿主端口不变（`127.0.0.1:11088`），`ssh-proxy-yunshu.py` 与 `yunshu-cli` 的 CONNECT 路径完全无感。

## 9. 测试计划（遵循仓库 gates）

- `src/proxy.rs` 单元测试：name 路由（命中/未知 404）、URL 拼接（前缀剥离、斜杠归一化、escaped 路径保留、非法路径拒绝）、错误映射（502/504/400）、header 处理（Host 重写、Authorization 透传、不转 Proxy-Authorization）。
- `tests/integration.rs` socket 测试：起 **mock 上游 HTTP server**，验证 `/proxy/<name>` 透传 GET/POST、请求 body 转发、200/404/5xx 透传、大 body 与 SSE 流式（不整体缓冲）、`/proxy/*` 免 duct 认证、`Authorization` 原样透传、未知 name 404、未配置 404；CONNECT / absolute-form / healthz 回归。
- **端到端裁判**：真实 `go` 经 `GOPROXY=http://127.0.0.1:<port>/proxy/goproxy` 下载模块成功、404 回落；（可选）AI client 经 `/proxy/aiproxy` 跑通 POST/SSE。
- 必跑：`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`。

## 10. 拆分计划

> 关键路径：**P0 → P1 → P2**。透明转发、无缓存、无 auth、无 git2，P1 即核心且低风险。
> 每个任务标注：改动 / 验收 / 依赖。所有任务收尾必过三道 gates。

### P0 — 契约与骨架（低风险，先落地）

- **T0.1 契约文档**
  - 改动：`AGENTS.md`（`/proxy/<name>` 有界透明反向网关、无 auth/无缓存、relative-path 例外、身份转变）、`README.md`（配置 + 转发语义 + auth 接入方自理）。
  - 验收：文档与 §3/§4 一致；明确接受 §5.4 身份扩张与 §2.1 历史张力。
  - 依赖：无。
- **T0.2 `proxy.rs` 骨架 + 配置表**
  - 改动：`pub mod proxy;`；`ProxyConfig`/`RelayTarget`、name 路由、URL 拼接/路径校验、未知 name 404、未配置 404、非法路径 400。
  - 验收：name 路由与 URL 拼接单元测试绿。
  - 依赖：T0.1。
- **T0.3 `server.rs` 路由分支 + 配置穿透**
  - 改动：`server.rs:127` 前插入 `/proxy/` 分支（绕过 check_auth）；`ProxyConfig` 穿过 `run`/`run_from_listener`/`handle_connection`；改 `start_duct_with_auth`。
  - 验收：`/proxy/*` 命中骨架；CONNECT/absolute-form/healthz 不变。
  - 依赖：T0.2。
- **T0.4 集成回归**
  - 改动：`tests/integration.rs` 增 `/proxy/*` 未知 name 404/非法 400/免 duct 认证 + 既有回归。
  - 验收：`cargo test` 全绿，默认行为不变。
  - 依赖：T0.3。

### P1 — 透明转发打通（核心）

- **T1.1 HTTP 客户端 + TLS 依赖**
  - 改动：引入 `reqwest`（`rustls-tls` + stream，请求体流式）；Nix 打包验证。
  - 验收：能对 `https://` 上游发请求并校验证书；构建可复现。
  - 依赖：P0。
- **T1.2 透明转发（method/headers/body + 响应流式）**
  - 改动：Host 重写、Authorization 透传、请求 body 流式（GET/POST）；响应 status/header 透传 + body 流式（定长 zip / SSE 即时 flush）。
  - 验收：mock 上游 GET/POST、200/404/5xx 原样透传；大 body 与 SSE 不整体缓冲。
  - 依赖：T1.1。
- **T1.3 错误映射 + 超时**
  - 改动：连接失败 → 502、超时 → 504（复用 `UPSTREAM_CONNECT_TIMEOUT`）；body 空闲超时可选。
  - 验收：上游不可达/超时状态码正确。
  - 依赖：T1.2。
- **T1.4 集成 + 真实 go 验证**
  - 改动：mock 上游集成测试（GET/POST/SSE/404/5xx）；真实 `go` 经 relay 下载模块、404 回落。
  - 验收：端到端通；三道 gates 绿。
  - 依赖：T1.3。

### P2 — 端到端与部署

- **T2.1 容器接线**
  - 改动：替换/挂载二进制；追加 `--proxy goproxy=...`（及 aiproxy）；确认容器到上游可达 + TLS；回滚方式。
  - 验收：容器内 `/proxy/goproxy` 可用，CONNECT 路径无感。
  - 依赖：P1。
- **T2.2 无代理 env 端到端**
  - 改动：**不设任何 HTTP_PROXY** 跑 `make gen`、`make genmock`、`go mod tidy`。
  - 验收：原问题（§1）解决（前提：上游服务私有模块）。
  - 依赖：T2.1。
- **T2.3 可观测性与加固**
  - 改动：tracing 字段 `name/upstream/method/path/status/outcome`；0.0.0.0 告警升级。
  - 验收：日志可定位；安全姿态符合 §4/§8。
  - 依赖：T2.1。

## 11. 风险

- **契约冲突 / 身份转变**：AGENTS.md 禁应用路由 + 上游配置，且 `913005a` 刚移除应用转发；必须先改文档、自觉接受「正向代理 + 有界透明反向网关」（见 §2.1/§3）。
- **上游可达性 / 覆盖范围**：relay 不取内容；上游须从容器可达，goproxy 上游须服务私有模块，否则不解决原问题（见 §1，部署侧须验证）。
- **SASE 进程路由假设**：转发留在 duct 内依赖「按进程名放行 egress」假设；若推翻，Caddy 支线可重评（见 §2.1）。
- **依赖面 / 身份扩张**：新增 HTTP-client + TLS（纯 Rust），需契约接受（见 §5.4）。
- **大 body / SSE 内存**：zip 可达 500MiB、SSE 长连接，必须流式 + 即时 flush，禁止整体缓冲（见 §6/§7）。
- **TLS 证书校验**：容器内对上游证书链须可校验；不可关闭校验。
- **认证边界**：duct 对 `/proxy/*` 不做 auth、不持凭据；访问控制由接入方/上游 + 网络隔离负责。固定上游（非任意 host）使风险有界；容器侧勿改 `0.0.0.0` 对外发布而不加网络保护（见 §4）。
- **既有行为回归**：CONNECT 与 absolute-form 是核心契约，任何改动都必须跑既有集成测试。