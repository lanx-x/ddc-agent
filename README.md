# ddc-agent

使用 Rust 编写的原生 macOS DDC/CI 显示器输入源切换工具，同时提供 **命令行（CLI）** 和 **HTTP API**，并内置 **状态持久化回退机制**。

## 核心特性

- **原生内嵌 DDC/CI 协议实现**：不依赖 `m1ddc`、`ddcctl` 等任何外部二进制文件。
  - **Apple Silicon (`arm64`)**：直接通过 FFI 调用 macOS `IOKit` 的 `DCPAVServiceProxy` / `IOAVService` (`IOAVServiceWriteI2C` / `IOAVServiceReadI2C`)。
  - **Intel Mac (`x86_64`)**：直接通过 FFI 调用 `IOFramebuffer` / `IOI2CInterface`。
- **CLI + HTTP 双模式**：既可以在终端/脚本/快捷指令中直接调用，也可以作为后台 HTTP 服务常驻运行。
- **内部状态持久化与自动回退**：
  - 许多显示器（特别是通过 USB-C / DP 连接或切离当前主机后）无法通过 DDC 读取 VCP `0x60` 当前输入源，或返回 `0x00`。
  - `ddc-agent` 会在本地持久化每个显示器的最近一次输入源及轮询列表（默认路径：`~/Library/Application Support/ddc-agent/state.json`）。
  - 读取输入源或执行 `cycle`（轮询切换）时，优先通过 DDC 实时读取；若 DDC 读取失败，自动回退到内部保存的状态，并在响应中标记 `"source": "cached"`。
- **原生 macOS LaunchAgent 支持**：由于 DDC/CI 依赖宿主机 IOKit 与图形会话（Aqua），不适合运行在 Docker 中；项目已提供开箱即用的 `launchd` 配置和安装脚本。

---

## 编译

```bash
cargo build --release
# 生成的二进制位于 target/release/ddc-agent
```

---

## 命令行使用（CLI）

```bash
# 查看已检测到的外接显示器及缓存状态
ddc-agent list

# 查看常用输入源名称与 VCP 0x60 编码对照表
ddc-agent inputs

# 获取当前输入源（支持 DDC 读取失败时自动回退到内部状态）
ddc-agent input get
ddc-agent input get --display 1 --json

# 切换输入源（支持名称如 hdmi1/hdmi2/dp1/dp2/usbc1，也支持十六进制 0x11 或十进制 17）
ddc-agent input set hdmi1
ddc-agent input set dp1 --display 1
ddc-agent input set 0x1B --display "LG"

# 在多个输入源之间循环切换（自动记住该列表，后续可省略参数直接 cycle）
ddc-agent input cycle hdmi1 dp1 usbc1
ddc-agent input cycle

# 读写任意 VCP 码（例如 0x10 为亮度）
ddc-agent vcp get 0x10
ddc-agent vcp set 0x10 60

# 查看内部持久化状态文件
ddc-agent state

# 启动 HTTP 服务
ddc-agent serve --host 127.0.0.1 --port 8765
# 如需开启 Bearer Token 鉴权（例如绑定到 0.0.0.0 供局域网调用）：
ddc-agent serve --host 0.0.0.0 --port 8765 --token "my-secret"
```

> 提示：加上 `--mock` 参数可以在不连接外接显示器的情况下使用内置模拟后端进行测试。

---

## HTTP API

默认监听 `http://127.0.0.1:8765`。若启动时指定了 `--token` 或环境变量 `DDC_AGENT_TOKEN`，则所有 `/api/v1/*` 请求需要携带请求头 `Authorization: Bearer <token>`。

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/health` | 健康检查 |
| `GET` | `/api/v1/displays` | 列出所有外接显示器及内部缓存状态 |
| `GET` | `/api/v1/input` | 获取默认（第 1 台）显示器当前输入源（支持 `?display=<id\|index\|name>`） |
| `POST` | `/api/v1/input` | 切换默认显示器输入源，Body: `{"input": "hdmi1"}` |
| `POST` | `/api/v1/input/cycle` | 轮询切换输入源，Body: `{"inputs": ["hdmi1", "dp1", "usbc1"]}`（可省略 `inputs`） |
| `GET` | `/api/v1/displays/{id}/input` | 获取指定显示器输入源（DDC 优先，失败自动回退内部缓存） |
| `POST` | `/api/v1/displays/{id}/input` | 切换指定显示器输入源，Body: `{"input": "dp1"}` |
| `POST` | `/api/v1/displays/{id}/input/cycle` | 轮询切换指定显示器输入源 |
| `GET` | `/api/v1/displays/{id}/vcp/{code}` | 读取指定 VCP 码（如 `0x10`） |
| `POST` | `/api/v1/displays/{id}/vcp/{code}` | 写入指定 VCP 码，Body: `{"value": 50}` |
| `GET` | `/api/v1/state` | 查看当前内部持久化状态快照 |

### `curl` 示例

```bash
# 健康检查
curl http://127.0.0.1:8765/health

# 列出显示器
curl http://127.0.0.1:8765/api/v1/displays

# 切换默认显示器到 HDMI 1
curl -X POST http://127.0.0.1:8765/api/v1/input \
  -H 'Content-Type: application/json' \
  -d '{"input": "hdmi1"}'

# 查询当前输入源（若显示器不支持读取则返回 source: "cached"）
curl http://127.0.0.1:8765/api/v1/input

# 在 HDMI 1 / DP 1 / USB-C 之间循环切换
curl -X POST http://127.0.0.1:8765/api/v1/input/cycle \
  -H 'Content-Type: application/json' \
  -d '{"inputs": ["hdmi1", "dp1", "usbc1"]}'
```

---

## macOS LaunchAgent 部署

由于 macOS 下通过 IOKit 访问显示器总线必须处于登录用户的图形会话（`Aqua`），应使用 **LaunchAgent**（`~/Library/LaunchAgents/`）而不是系统级 `LaunchDaemon` 或 Docker 容器。

配置文件位于 `launchd/com.ddc-agent.server.plist`。

### 一键编译并安装

```bash
chmod +x scripts/install-launchagent.sh
./scripts/install-launchagent.sh
# 默认安装到 ~/.local/bin/ddc-agent（无需 sudo）；如需安装到 /usr/local/bin：
./scripts/install-launchagent.sh /usr/local/bin/ddc-agent
```

### 手动管理服务

```bash
# 加载并启动
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.ddc-agent.server.plist

# 查看运行状态
launchctl print gui/$(id -u)/com.ddc-agent.server

# 重启服务
launchctl kickstart -k gui/$(id -u)/com.ddc-agent.server

# 停止并卸载
launchctl bootout gui/$(id -u)/com.ddc-agent.server
```
