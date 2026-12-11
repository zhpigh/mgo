# mgo

[![CI (3-OS)](https://github.com/zhpigh/mgo/actions/workflows/ci.yml/badge.svg)](https://github.com/zhpigh/mgo/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
[![Rust Edition 2024](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](Cargo.toml)

> **开源、纯原生、高速、可审计的本机与双向跨设备控制平台——人类与 AI Harness 共享同一个本地 `mgo-daemon` 会话。**
>
> *An open-source, pure-native, high-speed, auditable local + bidirectional cross-device control platform where humans and AI Harnesses share a single local `mgo-daemon` session.*

---

## 核心定位

`mgo`（v2）旨在消除“桌面自动化、手机投屏反控、移动端自控、跨设备远程协作”各自为政的割裂局面：

- **人机共享同一会话**：无论是人类在原生镜像窗口里直接点击/输入，还是 AI 通过 MCP / Skill / CLI / 脚本执行操作，全部流经同一个本地回环 `mgo-daemon` 仲裁器。
- **人类优先（0ms 抢占）**：只要人类接管或触发任意指针/键盘/触控输入，控制权立即切换为 `Human` 并递增单调 `fence_epoch`，后续 AI 与远端写入在 0ms 内被确定性拦截（`HUMAN_CONTROL_ACTIVE`）。
- **单一统一模型**：所有平台与控制方向共用同一套 `MgoNode` + `ControlBackend` + 会话状态机 + 安全审批 + 脱敏审计体系，零协议碎片化。
- **全平台统一产品命名 `mgo`**：在所有桌面端与移动端平台上，本软件面向用户的名称统一为 **`mgo`**（不使用 `Mgo`、`MgoApp` 等分裂的产品名；下文如 `mobile/ios/MgoApp/` 仅为源码工程目录路径）。

```text
  ┌──────────────────────────┐        ┌─────────────────────────────────────────┐
  │   人类操作 (Human UX)     │        │      AI Harness (全方向一等公民)         │
  │  • mgo-desktop (Rust GPU)│        │  • MCP Server (`mgo mcp`, 14 tools)     │
  │  • 移动/2in1 超薄原生壳   │        │  • Agent Skill (`skills/mgo-control`)   │
  │  • Mirror UI (Web 回退)  │        │  • Scriptable CLI (`mgo ... --json`)    │
  └────────────┬─────────────┘        │  • 自定义脚本 (Loopback HTTP / WS API)   │
               │                      └────────────────────┬────────────────────┘
               └─────────────────────┬─────────────────────┘
                                     ▼
                ┌──────────────────────────────────────────┐
                │   本地 mgo-daemon (127.0.0.1:17320)       │
                │  0ms 人类抢占 · 单调 fence_epoch · 三态幂等 │
                │  HMAC 高风险审批 · 4层效果验证 · 脱敏审计   │
                └────────────────────┬─────────────────────┘
                                     │ 统一 ControlBackend / MgoNode
       ┌──────────────────┬──────────┴──────────┬───────────────────────┐
       ▼                  ▼                     ▼                       ▼
  方向 A              方向 B                方向 C                  方向 D
  桌面 → 本机桌面     桌面 → 挂载手机       手机 → 本机应用         手机 ↔ 桌面 / 跨设备网状双向
  LocalDesktop        AttachedPhone         LocalMobile             PairedRemote (AEAD)
```

---

## 全平台覆盖：4 大桌面 + 3 大移动（7 OS · 4 统一方向）

`mgo` 面向 **7 大操作系统（4 个桌面 OS + 3 个移动 OS）** 设计统一的 `MgoNode` + `ControlBackend` 架构，完整拓扑覆盖 **56 条有向链路（7 条本机自控 + 49 条跨设备双向控制）**：

| 分类 | 操作系统 | 核心承载 / 后端 |
|---|---|---|
| **4 大桌面 OS** | **macOS** | `MacosDesktopBackend`（只读 TCC + CoreGraphics + `screencapture`）+ `mgo-desktop`（Metal / VideoToolbox）+ 原生 `mgo.app` 打包器 |
| | **Linux** | `LinuxDesktopBackend`（纯 Rust `x11rb` + `xtest` X11/Xvfb，以及 Wayland `xdg-desktop-portal` 路径隔离，无 portal 时显式 fail-closed）+ `mgo-desktop`（Vulkan / GLES）+ XDG 桌面打包器 |
| | **Windows** | `WindowsDesktopBackend`（Win32 GDI + `SendInput`；安全桌面 fail-closed）+ `mgo-desktop`（DX12 / Vulkan）+ 原生 Windows 桌面打包器 |
| | **HarmonyOS Desktop (PC / `2in1`)** | [`mobile/harmonyos/`](mobile/harmonyos/README.md) 统一 Stage Model 包（`deviceTypes: ["phone", "tablet", "2in1"]`），宽屏多机 Grid + 鼠标/滚轮/物理键盘 0ms 抢占与弹窗按键隔离 |
| **3 大移动 OS** | **iOS** | 挂载控制 `IosBackend`（CoreMediaIO + VideoToolbox USB 镜像恢复 + 5-iPhone 并发 UDID 隔离 + 零 AX `/health` + MIT `ios-runner` XCUITest）；本机端 [`mobile/ios/MgoApp/`](mobile/ios/MgoApp/README.md)（SwiftUI + `mgo-mobile-ffi`） |
| | **Android** | 挂载控制 `AndroidBackend`（Apache-2.0 `scrcpy-server 5.0.1` 已验证原生二进制控制协议路由：中文/Unicode 剪贴板粘贴、滚轮、键码与 10-Android SCID/端口隔离 + `adb`）；本机端 [`mobile/android/`](mobile/android/app/README.md)（Kotlin + `MediaCodec` + `MgoSelfBridgeService`） |
| | **HarmonyOS Mobile** | 挂载控制 `HarmonyOsBackend`（`hdc` + `uitest` 采集/UI 树/防注入控制）；本机端 [`mobile/harmonyos/`](mobile/harmonyos/README.md)（ArkTS + `MgoSelfBridgeExtension`） |

### 4 大统一控制方向（同一会话、安全与审计模型）

| 方向 | 控制关系 | `TargetKind` | 说明 |
|---|---|---|---|
| **A** | **桌面 → 本机桌面应用** | `local_desktop` | macOS / Windows / Linux / HarmonyOS Desktop 本机桌面观测与控制 |
| **B** | **桌面 → 挂载手机** | `attached_phone` | USB 热插拔与局域网发现；支持单机与多手机并发实时镜像及人类/AI 反向控制 |
| **C** | **手机 → 本机移动应用** | `local_mobile` | 端侧回环桥接（[`mobile/README.md`](mobile/README.md)）；iOS 遵循 App Sandbox 边界（无 Developer Mode XCUITest 时 fail-closed） |
| **D** | **手机 ↔ 桌面 / 跨设备双向控制** | `paired_remote` | 经配对与显式授权的加密 Peer Mesh；权威矩阵 [`docs/phase1-matrix.md`](docs/phase1-matrix.md) 已覆盖全部 **7 OS / 56 条有向链路**（7 条本机自控 + 49 条跨设备控制，其中方向 D 包含 37 条剩余跨设备链路及全部 49 对远端回退） |

---

## AI Harness 一等公民接入（全方向通用）

无论目标是本机桌面、USB 挂载手机、端侧移动运行环境还是已授权远端节点，AI Harness 均通过 **4 种统一原生表面** 驱动：

1. **MCP Server（`mgo mcp`，14 个 stdio JSON-RPC 2.0 工具）**
   - 完整 14 工具：`mgo_devices`、`mgo_open_session`、`mgo_session_status`、`mgo_observe`、`mgo_ai_acquire`、`mgo_action`、`mgo_launch_app`、`mgo_human_takeover`、`mgo_human_release`、`mgo_peer_list`、`mgo_peer_pair`、`mgo_audit`、`mgo_metrics`、`mgo_doctor`。
   - 适用于 Claude Code / Claude Desktop / Codex / Antigravity / Cursor 等 MCP 客户端的即贴配置：
     ```json
     {
       "mcpServers": {
         "mgo": {
           "command": "mgo",
           "args": ["mcp", "--daemon-url", "http://127.0.0.1:17320"]
         }
       }
     }
     ```
2. **Agent Skill（开箱即用）**
   - 直接安装 [`skills/mgo-control/SKILL.md`](skills/mgo-control/SKILL.md)，内建“先观测再操作”标准闭环以及 `HUMAN_CONTROL_ACTIVE`、`APPROVAL_REQUIRED`、`OUTCOME_UNKNOWN`、`pairing != authorization` 强制安全规约。
3. **可脚本化 CLI（`mgo ... --json`）**
   - 全子命令统一支持 `--json` 输出结构化 JSON，内置跨平台环境体检 `mgo doctor --json/--strict`，并提供可预测退出码（`0` 成功，非零表示错误或控制被拒绝）。
4. **自定义 AI 脚本与本地 Loopback API**
   - 直接调用本地回环 REST v2（`/api/v2/*`）与实时镜像 WebSocket（`/ws/v2/sessions/{id}/mirror`），仓库提供完整参考脚本：
     - [`examples/scripts/drive-target.sh`](examples/scripts/drive-target.sh)（Shell + CLI `--json`）
     - [`examples/scripts/mcp-smoke.py`](examples/scripts/mcp-smoke.py)（Python MCP stdio）
     - [`examples/scripts/mcp-smoke.mjs`](examples/scripts/mcp-smoke.mjs)（Node.js MCP stdio）
     - [`examples/scripts/multi-phone-mcp-demo.py`](examples/scripts/multi-phone-mcp-demo.py)（多手机并发 MCP 编排与高风险审批参考脚本）
     - [`examples/scripts/verify-macos-a1.py`](examples/scripts/verify-macos-a1.py)（macOS 实机 CLI + MCP 综合校验）
     - [`examples/scripts/verify-android-d10-to-mac.py`](examples/scripts/verify-android-d10-to-mac.py)（Android ↔ Mac 双向 AEAD 加密控制真机校验）
     - [`examples/scripts/verify-ios-d2-to-mac.py`](examples/scripts/verify-ios-d2-to-mac.py)（iPhone ↔ Mac 双向 AEAD 加密控制真机校验）
     - [`examples/scripts/verify-dual-phone-d22-d20.py`](examples/scripts/verify-dual-phone-d22-d20.py)（iPhone 12 Pro ↔ OPPO Android 12 手机双向 AEAD 互控真机校验，D22 + D20）

---

## 极简 Apple iPhone Mirroring 体验 · 纯原生架构 · 多机并发

### 1. 纯原生 Rust + GPU 桌面镜像（`crates/mgo-desktop`）

- **零 Electron / 零 WebView**：基于 `winit` + `wgpu` 自动选择图形后端（Metal / DX12 / Vulkan / GLES + 软件回退），macOS arm64 `strip` 后二进制仅约 **10 MiB**（实测 `10.02 MiB`，详见 [`evidence/native-gpu-desktop-2026-12-11.md`](evidence/native-gpu-desktop-2026-12-11.md)）。
- **硬件优先解码**：macOS 直连原生 Apple VideoToolbox 硬件 H.264 解码，跨平台及异常时自动回退至 BSD-2-Clause `openh264` 软解（无外部运行时依赖），同时兼容 PNG 帧流。
- **极简无边框透明机身与自然人机交互**：借鉴 Apple iPhone Mirroring 的紧凑无边框透明手机外框（frameless transparent Apple-bezel），配备触控圆点光标（touch-point cursor）、校准低延迟滑动、键盘与 **800ms 有界剪贴板粘贴** WebSocket 转发、**1–15 台设备多机网格（multi-grid）**、多显示器实时 HiDPI 适配，以及与会话严格隔离的**极简按需高风险审批栏**；插线即发现设备（默认排除宿主机 `LocalDesktop` 避免“镜中镜”，需要时可通过 `--include-local-desktop` 显式开启）。
- **浏览器轻量回退**：`mgo-daemon` 同时在 `http://127.0.0.1:17320/` 内嵌零依赖 Web Mirror UI（[`apps/mirror-ui/index.html`](apps/mirror-ui/index.html)，WebCodecs H.264 `<canvas>` + PNG 回退）。

### 2. 共享 Rust 移动核心 + 超薄原生壳（`crates/mgo-mobile-ffi` + `mobile/`）

- **零 Flutter / 零 React Native（三端统一命名 `mgo`）**：所有移动端与 HarmonyOS `2in1` 客户端面向用户均统一命名为 **`mgo`**，并共享同一个 panic-safe Rust 核心（`libmgo_mobile_ffi`，`aarch64-apple-ios` strip 后约 **5.29 MiB**，详见 [`evidence/mobile-ffi-and-shells-2026-12-11.md`](evidence/mobile-ffi-and-shells-2026-12-11.md)），采用全局句柄注册表彻底杜绝跨线程 UAF / double-free。
- **三套零冗余原生绑定**：
  - **iOS**：C-ABI（[`crates/mgo-mobile-ffi/include/mgo_mobile.h`](crates/mgo-mobile-ffi/include/mgo_mobile.h)）→ SwiftUI + VideoToolbox `AVSampleBufferDisplayLayer`（[`mobile/ios/MgoApp/`](mobile/ios/MgoApp/README.md)）
  - **Android**：精确 UTF-16 JNI（[`crates/mgo-mobile-ffi/src/jni_bridge.rs`](crates/mgo-mobile-ffi/src/jni_bridge.rs)）→ Kotlin + `MediaCodec` + `MgoSelfBridgeService`（[`mobile/android/`](mobile/android/app/README.md)）
  - **HarmonyOS 手机 / 平板 / 桌面 `2in1`**：C11 N-API 胶水（[`mobile/harmonyos/entry/src/main/cpp/mgo_napi.c`](mobile/harmonyos/entry/src/main/cpp/mgo_napi.c)）→ ArkTS 响应式多机 Grid + 触控/鼠标/滚轮/物理键盘 0ms 抢占（[`mobile/harmonyos/`](mobile/harmonyos/README.md)）

### 3. 多手机高并发镜像与人机协作

- 面向单台主机同时挂载多台手机的并发场景设计（目标规模示例：**5 台 iPhone + 10 台 Android = 15 台并发**）。
- 每台设备拥有完全隔离的会话、转发端口、独立视频解码与帧流通道、精确 HiDPI 坐标映射以及独立的 `fence_epoch` 抢占栅栏——一台设备触发人类接管不会中断其余设备的正常镜像与任务。
- 已完成两层合成并发回归验证（`is_mock: true`，非物理 USB 真机实测）：`crates/mgo-desktop` 内置 15 路无头烟测（`mgo-desktop --smoke-mock --mock-devices 15`），且真实回环 `mgo-daemon` 的 1 / 5 / 15 路并发压测（[`evidence/phase2-15device-stress-2026-12-11.md`](evidence/phase2-15device-stress-2026-12-11.md)）在 15 设备（10 Android + 5 iOS 模拟配置）Release 下实测 WS 投递延迟 **`p50=1ms / p95=1ms`**、单机 0ms 抢占对其余 **`14/14`** 设备零干扰、卸载后 `0` 泄露流与任务。

### 4. Phase 2 已落地核心能力（同步至 `master` `4a16d66`）

- **原生桌面交互进阶（`mgo-desktop`）**：无边框透明 Apple 机身、触控光标、键盘与 800ms 有界剪贴板粘贴、1–15 设备多机网格、多显示器实时 HiDPI 适配与按需高风险审批栏。
- **Android 原生二进制控制与 10 机隔离**：经验证的 `scrcpy 5.0.1` 原生二进制控制协议路由（支持中文/Unicode 剪贴板粘贴、滚轮、键码，带写入超时保护与剪贴板序列化）及 10-Android 独立 SCID / 转发端口隔离。
- **iOS 5 机并发与采集韧性**：5-iPhone 并发 UDID 隔离、零 Accessibility（zero-AX）`/health` 探测与 CoreMediaIO USB 采集异常自恢复。
- **Linux Wayland + X11 双路径**：新增 Wayland `xdg-desktop-portal` 观测/采集支持（含符号链接/TOCTOU 路径约束），与 `x11rb` + `Xvfb` 实测路径并存。
- **Peer Mesh 韧性与生产级运维**：AEAD 远端镜像指数退避自动重连（backoff reconnect）、跨平台 `mgo doctor --json/--strict`、`SIGINT`/`SIGTERM` 优雅停机排空与 **16 MiB 有界审计日志轮转**。
- **原生桌面打包与永久合规门禁**：Clean-room 原生 macOS `mgo.app` 打包器（[`scripts/package-macos-app.sh`](scripts/package-macos-app.sh)）与 Linux XDG 桌面打包器（[`scripts/package-linux-desktop.sh`](scripts/package-linux-desktop.sh)）已接入 [`.github/workflows/release.yml`](.github/workflows/release.yml)；3-OS CI 永久运行零 GPL 许可证门禁（[`scripts/check-licenses.py`](scripts/check-licenses.py)）。

---

## 安全、确定性与开源协议红线

| 不变量 | 工程实现与 fail-closed 约束 |
|---|---|
| **单一仲裁 & 0ms 人类抢占** | 所有动作必须经本地回环 `mgo-daemon` 租约与单调 `fence_epoch` 校验；任意人类接管或指针/键盘/触控输入立即切换至 `Human` 并拒绝旧租约（`HTTP 409 / HUMAN_CONTROL_ACTIVE`）。 |
| **设备级输入 & 泛化应用启动** | 驱动挂载手机始终发往目标 `device_id` 的设备级通道，**绝不劫持宿主机鼠标/键盘去点投屏窗口**；`LaunchApp` 仅接受通用校验后的 `app_id`，零业务 App 硬编码。 |
| **配对 ≠ 授权（信任分离）** | Ed25519 签名局域网 UDP 发现（`239.255.173.20:17321`）+ 120s 短时 6 位验证码 X25519 双向密钥协商；确认配对后进入 `PairedUnauth`（**零观察/流/审计/控制权限**），必须显式授权作用域后方可观察或远控；所有远端请求与镜像流强制 **ChaCha20-Poly1305 AEAD** 加密 + HMAC-SHA256 鉴权，**0ms 撤销**（`PEER_REVOKED`）同步掐断活跃流与后续控制。 |
| **高风险操作服务端签名审批** | 涉及支付、转账、账号删除、系统设置等高风险动作默认 fail-closed 返回 `APPROVAL_REQUIRED`；必须由 `mgo-daemon` 签发一次性 **HMAC-SHA256** 短 TTL（默认 60s，上限 300s）`ApprovalToken`，强绑定 `(device_id, app_id, action_kind, payload_digest, nonce, expires_at_ms)`。 |
| **三态幂等与永久封存** | 动作结果严格收敛为 `Sent \| NotSent \| OutcomeUnknown`；重复 `operation_id` 直接返回缓存结果不重复执行；一旦落入 `OutcomeUnknown` 即被守护进程永久封存，防止重复扣款/重复提交。 |
| **4 层效果验证与有界脱敏审计** | 像素差分 + 状态栏白名单 + 连通区域聚类判定动作效果（`Confirmed \| Unchanged \| Ambiguous \| Skipped`）；所有事件写入带序号、缺口统计与 **16 MiB 有界自动轮转**的脱敏 JSONL 审计日志，支持优雅停机排空，**绝不落盘原始截图或明文用户输入**。 |
| **开源协议红线与 CI 门禁** | 仓库采用 [`Apache-2.0`](LICENSE) 协议，3-OS CI 通过 [`scripts/check-licenses.py`](scripts/check-licenses.py) 永久执行 **MIT / Apache-2.0 / BSD** 依赖红线，**零 GPL / AGPL 代码**。 |

---

## 架构与仓库目录（Workspace Map）

### 6 个 Rust Workspace Crates（[`Cargo.toml`](Cargo.toml)）

| Crate | 核心职责 |
|---|---|
| [`crates/mgo-core`](crates/mgo-core/Cargo.toml) | 领域模型（DTO）、0ms 抢占会话状态机与 `fence_epoch`、`operation_id` 三态幂等与 `OutcomeUnknown` 封存、HMAC-SHA256 高风险审批策略、4 层 RGBA 效果验证器、脱敏 JSONL 审计日志、`PeerRegistry`（Ed25519 发现 + X25519 协商 + ChaCha20-Poly1305 AEAD）、统一 `ControlBackend` / `CompositeBackend` Trait。 |
| [`crates/mgo-backends`](crates/mgo-backends/Cargo.toml) | 全平台后端实现：`macos`、`windows`、`linux`、`android`（`scrcpy-server 5.0.1` + `adb`）、`ios`（CoreMediaIO + `ios-runner` / Windows AMDS 探测）、`harmonyos`（`hdc` + `uitest`）、`mobile_self`（方向 C）、`remote_peer`（方向 D AEAD 代理）及显式 `--mock` 后端。 |
| [`crates/mgo-daemon`](crates/mgo-daemon/Cargo.toml) | 本地回环（默认 `127.0.0.1:17320`）`tokio` + `axum` 守护进程：提供 REST v2、加密 Peer Mesh 路由、LAN UDP 发现广播、H.264/PNG 实时镜像 WebSocket、0ms 人类抢占及内嵌 Mirror UI。 |
| [`crates/mgo-cli`](crates/mgo-cli/Cargo.toml) | 统一 `mgo` 命令行二进制：`daemon`、`ui`（别名 `desktop`）、`doctor`、`stats`、`verify`、`devices`、`sessions`、`observe`、`action`、`approve`、`takeover`、`release`、`audit`、`peer`（别名 `pair`）与 `mcp`（14 工具 stdio MCP Server）。 |
| [`crates/mgo-desktop`](crates/mgo-desktop/Cargo.toml) | 纯原生 Rust + GPU（`winit` + `wgpu`）极简多设备桌面镜像客户端，内置 VideoToolbox 硬件解码 + `openh264` 软解与 `--smoke-mock` 无头回归验证。 |
| [`crates/mgo-mobile-ffi`](crates/mgo-mobile-ffi/Cargo.toml) | 面向 iOS / Android / HarmonyOS（含 `2in1`）的共享 Rust 核心静态/动态库（C-ABI + UTF-16 JNI），内置本地 `mgo-daemon`、方向 C 端侧桥接与 AEAD Peer Mesh。 |

### 配套组件与文档目录

| 路径 | 用途 |
|---|---|
| [`apps/mirror-ui/`](apps/mirror-ui/index.html) | 内嵌于 `mgo-daemon` 的零构建轻量浏览器回退 Mirror UI（WebCodecs H.264 + PNG） |
| [`ios-runner/`](ios-runner/README.md) | 零第三方依赖 Clean-room MIT Apple XCUITest 设备级控制 Runner（仅绑定设备回环 `127.0.0.1:8187`，经 `/var/run/usbmuxd` 通信） |
| [`mobile/`](mobile/README.md) | 方向 C 端侧协议与三端超薄原生壳：[`mobile/ios/MgoApp/`](mobile/ios/MgoApp/README.md)、[`mobile/android/`](mobile/android/app/README.md)、[`mobile/harmonyos/`](mobile/harmonyos/README.md)（含 HarmonyOS Desktop `2in1`） |
| [`skills/mgo-control/`](skills/mgo-control/SKILL.md) | 面向 AI Harness 的标准 Agent Skill 定义 |
| `examples/scripts/` | CLI `--json`、MCP stdio 与真机验证脚本（[`drive-target.sh`](examples/scripts/drive-target.sh)、[`mcp-smoke.py`](examples/scripts/mcp-smoke.py)、[`mcp-smoke.mjs`](examples/scripts/mcp-smoke.mjs)、[`multi-phone-mcp-demo.py`](examples/scripts/multi-phone-mcp-demo.py)、[`verify-macos-a1.py`](examples/scripts/verify-macos-a1.py)、[`verify-android-d10-to-mac.py`](examples/scripts/verify-android-d10-to-mac.py)、[`verify-ios-d2-to-mac.py`](examples/scripts/verify-ios-d2-to-mac.py)、[`verify-dual-phone-d22-d20.py`](examples/scripts/verify-dual-phone-d22-d20.py)） |
| `scripts/` | 跨平台安装、原生打包与合规门禁（[`install.sh`](scripts/install.sh)、[`install.ps1`](scripts/install.ps1)、[`package-macos-app.sh`](scripts/package-macos-app.sh)、[`package-linux-desktop.sh`](scripts/package-linux-desktop.sh)、[`package-windows-desktop.ps1`](scripts/package-windows-desktop.ps1)、[`check-licenses.py`](scripts/check-licenses.py)） |
| `docs/` | 权威链路矩阵 [`docs/phase1-matrix.md`](docs/phase1-matrix.md) 与真机验收手册 [`docs/hardware-verification-runbook.md`](docs/hardware-verification-runbook.md) |
| `evidence/` | 可复现的真机证据、二进制体积、并发烟测与代码/CI 审计记录（如 [`a1-macos-local`](evidence/a1-macos-local-2026-12-10.md)、[`b1-mac-android`](evidence/b1-mac-android-2026-12-11.md)、[`b2-mac-iphone`](evidence/b2-mac-iphone-2026-12-10.md)、[`c1-android-self`](evidence/c1-android-self-2026-12-11.md)、[`c2-iphone-self`](evidence/c2-iphone-self-2026-12-11.md)、[`d10-android-to-mac`](evidence/d10-android-to-mac-2026-12-11.md)、[`d2-iphone-to-mac`](evidence/d2-iphone-to-mac-2026-12-11.md)、[`d22-d20-iphone-android-dual`](evidence/d22-d20-iphone-android-dual-2026-12-11.md)） |
| 开源治理文档 | [`LICENSE`](LICENSE)（Apache-2.0）、[`SECURITY.md`](SECURITY.md)、[`CONTRIBUTING.md`](CONTRIBUTING.md)、[`CHANGELOG.md`](CHANGELOG.md) |

---

## 快速开始（Quick Start）

### 1. 从源码构建并快速体验

需要 Rust 稳定版工具链（支持 Edition 2024）：

```sh
# 1. 编译 CLI 与纯原生 GPU 桌面镜像客户端
cargo build --release -p mgo-cli -p mgo-desktop

# 2. 探测本机环境与可用工具链（只读，不修改系统；支持 --strict 严格门禁模式）
./target/release/mgo doctor --json

# 3. 运行自包含端到端不变量验证（显式 --mock，覆盖 0ms 抢占/审批/幂等/双节点 Peer）
./target/release/mgo verify --mock --json
```

### 2. 启动守护进程、原生镜像与 AI Harness 接入

```sh
# 启动本地回环守护进程（真实设备；如需启用局域网 Peer 发现可附加 --peer-bind 0.0.0.0:17321）
mgo daemon

# 或直接用合成设备体验完整流程（浏览器回退 UI 位于 http://127.0.0.1:17320/）
mgo daemon --mock

# 启动纯原生 Rust + GPU 极简桌面镜像窗口（支持 --spawn-daemon / --mock / --smoke-mock）
mgo ui --mock

# 列出已发现的本机/挂载/端侧/已授权远端设备
mgo devices --json

# 发现局域网内启用了 --peer-bind 的 MgoNode 节点
mgo peer discover --json

# 启动 14 工具 stdio JSON-RPC 2.0 MCP Server 供 AI Harness 连接
mgo mcp --daemon-url http://127.0.0.1:17320
```

> 也可以在开发期直接使用 `cargo run -p mgo-cli -- <subcommand>` 或运行 `just check`（执行 `fmt`、`clippy -D warnings`、`cargo test --workspace`、`verify --mock --json` 与 `mgo-desktop --smoke-mock`）。

### 3. 使用安装脚本或原生桌面打包器

> **注意**：预编译的 GitHub Release 归档包（含 3-OS 平台包、macOS `mgo.app` 压缩包与 Linux XDG 桌面包）仅在打正式 `v*` Release Tag（由 [`.github/workflows/release.yml`](.github/workflows/release.yml) 构建并生成 `SHA256SUMS.txt`）后发布。当前在尚未发布正式 Tag 之前，请先源码编译再通过 `--from-local` / `-FromLocal` 安装，或直接运行本地打包脚本；从 Release 下载时脚本默认强制校验 SHA-256，缺失校验和时 fail-closed。

**macOS / Linux（[`scripts/install.sh`](scripts/install.sh)）：**

```sh
cargo build --release -p mgo-cli -p mgo-desktop
./scripts/install.sh --from-local target/release --install-skill
```

**构建原生桌面应用包（macOS `mgo.app` / Linux XDG）：**

```sh
# macOS：构建纯 Rust 原生 dist/mgo.app（零 Electron，含 mgo.icns 与 ad-hoc 签名）
./scripts/package-macos-app.sh --bin-dir target/release --out dist

# Linux：构建含 mgo.svg / mgo.desktop / install-desktop.sh 的 XDG 桌面包
./scripts/package-linux-desktop.sh --bin-dir target/release --out dist
```

**Windows PowerShell（[`scripts/install.ps1`](scripts/install.ps1) / [`scripts/package-windows-desktop.ps1`](scripts/package-windows-desktop.ps1)）：**

```powershell
cargo build --release -p mgo-cli -p mgo-desktop
.\scripts\install.ps1 -FromLocal .\target\release -InstallSkill

# 构建零外部依赖的 Windows 桌面应用包（含 mgo.ico 与开始菜单 install/uninstall-desktop.ps1）
.\scripts\package-windows-desktop.ps1 -BinDir .\target\release -OutDir .\dist
```

安装完成后，脚本会自动检查可选平台工具（`adb`、`scrcpy-server`、`xcdevice`、`hdc`、`ffmpeg`、`xdotool`），打印即贴 MCP JSON 配置，并立即执行 `mgo doctor --json`。

---

## 当前诚实进度与三阶段路线图

`mgo` 严格区分 **代码与 3-OS CI 验证** 与 **物理真机硬件验证**——绝不将 `--mock` 或仿真输出冒充真机能力，任何未留存具名真机证据的链路均诚实标注为 `awaiting_hardware`。

### 当前验证状态快照

| 维度 | 当前状态 | 证据与入口 |
|---|---|---|
| **代码实现与 3-OS CI** | **`56/56` 全 7 OS 链路代码实现并经 3-OS CI 确定性验证**（`ubuntu-latest` + `Xvfb`、`windows-latest`、`macos-latest`），永久执行零 GPL 许可证门禁（`scripts/check-licenses.py`）、`mgo doctor --json` 与 `multi-phone-mcp-demo.py --mock` 烟测，覆盖 HarmonyOS `const.product.devicetype` 手机/`2in1` 桌面形态探测、Wayland `xdg-desktop-portal` + X11/Xvfb、`scrcpy 5.0.1` 二进制控制与 10-Android / 5-iPhone 并发隔离、真实回环 `mgo-daemon` 1/5/15 路合成并发压测（WS `p50=1ms / p95=1ms`，`14/14` 零干扰抢占）、优雅停机与 16 MiB 审计轮转、`mgo-desktop` 无头烟测，以及 `mgo-mobile-ffi` C-ABI / JNI / N-API 宿主与 `aarch64-apple-ios` / `aarch64-linux-android` 交叉编译校验 | [`.github/workflows/ci.yml`](.github/workflows/ci.yml) · [`scripts/check-licenses.py`](scripts/check-licenses.py) · [`docs/phase1-matrix.md`](docs/phase1-matrix.md) · [`evidence/phase2-15device-stress-2026-12-11.md`](evidence/phase2-15device-stress-2026-12-11.md) · [`evidence/native-gpu-desktop-2026-12-11.md`](evidence/native-gpu-desktop-2026-12-11.md) · [`evidence/mobile-ffi-and-shells-2026-12-11.md`](evidence/mobile-ffi-and-shells-2026-12-11.md) · [`evidence/phase1-peer-and-mobile-self-2026-12-11.md`](evidence/phase1-peer-and-mobile-self-2026-12-11.md) · [`evidence/harmonyos-backend-code-ready-2026-12-11.md`](evidence/harmonyos-backend-code-ready-2026-12-11.md) · [`evidence/v2-release-packaging-2026-12-11.md`](evidence/v2-release-packaging-2026-12-11.md) |
| **物理真机硬件验证** | **严格 `9/56` 已完成具名真机验证**（P0 `2/4`、本机 `3/7`、跨设备 `6/49`，`is_mock: false`；**A / B / C / D 全部 4 大方向及手机↔手机双向互控均已有真机验证链路**）：<br>• **A1（`macOS → macOS`）**：macOS 15.8.1 arm64 隔离演练窗口全链路实测（CLI + MCP + 0ms 抢占 + 审计）<br>• **B1（`macOS → Android`）**：物理 OPPO `PDYM20`（Android 12）有线 USB `scrcpy 5.0.1` 实时 H.264 流（`1072×2400`，`frames_dropped: 0`）+ 原生二进制控制 + 高风险审批 + 0ms 抢占与审计<br>• **B2（`macOS → iPhone 12 Pro`）**：iOS 18.7.8 有线 USB CoreMediaIO H.264 实时流（`1170×2532`，帧投递 `p50=1ms`，`frames_dropped_delta: 0`）+ MIT XCUITest 控制 + 高风险审批 + 0ms 抢占 + MCP 幂等与审计<br>• **C1（`Android → Android`）**：物理 OPPO `PDYM20`（Android 12）端侧运行静态 `aarch64-unknown-linux-musl` `mgo` 与回环自控桥（`1080×2400` 实时镜像 + 观测 + 高风险审批 + `LaunchApp`/`Home` 4 层效果确认 + 0ms 抢占 + 脱敏审计）<br>• **C2（`iPhone → iPhone`）**：物理 iPhone 12 Pro（iOS 18.7.8）实装签名 arm64 `MgoApp.app`（静态链接 `libmgo_mobile_ffi.a` + 本机回环 MIT XCUITest），完成设备发现、实时镜像、观测、`LaunchApp`/`Home` 4 层效果确认、幂等去重、1ms 抢占与 12 条脱敏审计<br>• **D10（`Android → macOS`）**：物理 OPPO `PDYM20`（Android 12）↔ 已解锁 macOS 15.8.1 全链路实测：6 位 X25519 互信配对、`PairedUnauth` 四通道 fail-closed（`403`）、ChaCha20-Poly1305 AEAD 实时镜像与观测（`1440×900`，`non_black_ratio: 0.997`）、远端点击与文本输入命中隔离 Cocoa 演练窗口（`mouse_down_count: 1` @ `[330, 250]`、`key_down_count: 15` 精确回执 `"mgo-d10-android"` + `EffectVerdict::Confirmed`）、0ms Mac 人类抢占（`409 HUMAN_CONTROL_ACTIVE`）、0ms 撤销（`6ms` 断流 + `403 PEER_REVOKED`）及双端完整脱敏审计<br>• **D13（`iOS → macOS`）**：物理 iPhone 12 Pro（iOS 18.7.8）↔ 已解锁 macOS 15.8.1 全链路实测：Ed25519 发现（`532ms`）+ 6 位 X25519 互信配对（`8ms`）、`PairedUnauth` 四通道 fail-closed（`403`）、ChaCha20-Poly1305 AEAD 实时镜像与观测（`1440×900`）、远端点击与文本输入命中隔离 Cocoa 演练窗口（`mouse_down_count: 1` @ `[330, 250]`、`key_down_count: 10` 精确回执 `"mgo-d2-ios"` + `EffectVerdict::Confirmed`）、PR #66 跨端 AEAD 加密 `403 APPROVAL_REQUIRED` 实测、真机远控 macOS 计算器（`1024+2048=3072`，`EffectVerdict::Confirmed`）、0ms Mac 人类抢占（`409 HUMAN_CONTROL_ACTIVE`）、0ms 撤销（`46ms` 断流 + `403 PEER_REVOKED`）及双端完整脱敏审计<br>• **D22（`iOS → Android`）**：物理 iPhone 12 Pro（`MgoApp.app`）↔ 物理 OPPO `PDYM20`（Android 12 端侧 `mgo` + `android_self_bridge`）全链路实测：6 位 X25519 配对（`77ms`）、`PairedUnauth` 四通道 fail-closed（`403`）、ChaCha20-Poly1305 AEAD 实时 `1080×2400` 镜像（`non_black_ratio: 0.9999`）与观测、PR #66 跨端高风险审批闭环（`LaunchApp("com.android.settings")` AEAD `403 APPROVAL_REQUIRED` → OPPO 本机回环签发一次性 HMAC `ApprovalToken` → iPhone 转发执行 `EffectVerdict::Confirmed` + 幂等去重）、`Key("Home")` `EffectVerdict::Confirmed`、0ms OPPO 人类抢占（`409`）、0ms 撤销（`604ms` 断流 + `403 PEER_REVOKED`）及双手机完整脱敏审计（`10/10` + `15/15`）<br>• **D20（`Android → iOS`）**：物理 OPPO `PDYM20`（端侧 `mgo` + `verify_android_ondevice --mode d20`）↔ 物理 iPhone 12 Pro（`MgoApp.app` `--peer-bind` + 本机回环 MIT XCUITest）全链路实测：6 位 X25519 配对（`64ms`）、`PairedUnauth` 四通道 fail-closed（`403`）、ChaCha20-Poly1305 AEAD 实时 `1170×2532` 镜像（Settings `0.634` / Home `0.994`）与观测、PR #66 跨端高风险审批闭环（`LaunchApp("com.apple.Preferences")` AEAD `403 APPROVAL_REQUIRED` → iPhone 本机回环签发一次性 HMAC `ApprovalToken` → OPPO 转发执行 `EffectVerdict::Confirmed` + 幂等去重）、`Key("Home")` `EffectVerdict::Confirmed`、0ms iPhone 人类抢占（`409`）、0ms 撤销（`91ms` 断流 + `403 PEER_REVOKED`）及双手机完整脱敏审计（`12/12` + `16/16`） | [`evidence/a1-macos-local-2026-12-10.md`](evidence/a1-macos-local-2026-12-10.md) · [`evidence/b1-mac-android-2026-12-11.md`](evidence/b1-mac-android-2026-12-11.md) · [`evidence/b2-mac-iphone-2026-12-10.md`](evidence/b2-mac-iphone-2026-12-10.md) · [`evidence/c1-android-self-2026-12-11.md`](evidence/c1-android-self-2026-12-11.md) · [`evidence/c2-iphone-self-2026-12-11.md`](evidence/c2-iphone-self-2026-12-11.md) · [`evidence/d10-android-to-mac-2026-12-11.md`](evidence/d10-android-to-mac-2026-12-11.md) · [`evidence/d2-iphone-to-mac-2026-12-11.md`](evidence/d2-iphone-to-mac-2026-12-11.md) · [`evidence/d22-d20-iphone-android-dual-2026-12-11.md`](evidence/d22-d20-iphone-android-dual-2026-12-11.md) |
| **待真机验证（`awaiting_hardware`）** | 其余 **`47/56`** 链路——包括 Windows/Linux → Android（B4/B5）、HarmonyOS 手机/平板/`2in1` 桌面（A4/B3/B7/B9/B10–B12/C3）、Windows/Linux 实机桌面（A2/A3）、Android/HarmonyOS 移动原生壳真机安装与其余跨设备 Peer Mesh（D 系列） | 真机上手即验手册：[`docs/hardware-verification-runbook.md`](docs/hardware-verification-runbook.md) |

### 三阶段路线图

- **Phase 1 — 全平台底座、极简 UX、3-OS CI 与首轮真机闭环（已完成）**
  - 完成 6 个 Rust Crates、纯原生 GPU 极简桌面镜像、共享 Rust 移动核心与 iOS/Android/HarmonyOS（含 `2in1`）超薄原生壳、12 工具 MCP / Skill / CLI、`install.sh`/`install.ps1`、3-OS GitHub Actions CI、56 链路真机 Runbook、1/5/15 路回环并发压测基线以及首轮具名真机闭环（A1 + B2 + C2）。
- **Phase 2 — 原生交互深化、多机隔离韧性、打包合规与真机 Sweep（核心工程已落地，真机 Sweep 进行中）**
  - 已在 `master` 落地：无边框透明 Apple 机身 `mgo-desktop`（触控光标、键盘与 800ms 有界剪贴板粘贴、1–15 多机网格、多显示器 HiDPI、按需审批栏）、Android `scrcpy 5.0.1` 原生二进制控制与 10-Android 隔离、5-iPhone 并发 UDID 隔离与 CoreMediaIO 恢复、Linux Wayland `xdg-desktop-portal` + X11/Xvfb、Peer Mesh AEAD 退避重连、`mgo doctor --json/--strict`、优雅停机与 16 MiB 审计轮转、原生 macOS `mgo.app` 与 Linux XDG 打包器，以及永久 3-OS CI 零 GPL 许可证门禁。
  - 持续推进：在真实 USB Hub 环境下完成 15 设备（5 iPhone + 10 Android）物理真机并发验证，推进剩余 47/56 链路真机 Sweep。
- **Phase 3 — 正式 Tag 发布、分发渠道与开源生态共建**
  - 发布带 `SHA256SUMS.txt` 校验的正式 `v*` 3-OS GitHub Releases（含原生 macOS `mgo.app` 与 Linux XDG 桌面包），完善包管理器分发、社区后端/AI Harness 生态插件与开放贡献规范。

---

## License

本项目采用 [Apache License 2.0](LICENSE) 开源，所有工作区及传递依赖通过 [`scripts/check-licenses.py`](scripts/check-licenses.py) 严格遵守 MIT / Apache-2.0 / BSD 许可红线（零 GPL / AGPL）。安全披露请参阅 [`SECURITY.md`](SECURITY.md)，贡献流程请参阅 [`CONTRIBUTING.md`](CONTRIBUTING.md)，版本变更请参阅 [`CHANGELOG.md`](CHANGELOG.md)。
