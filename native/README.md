# PushToTalk 2.0.0 — 纯 Rust 重写版（native/）

Tauri 2 + React/TypeScript + WebView2 的旧实现已被一个**纯 Rust 桌面应用**替代：

- **UI**：egui / eframe 0.38（主窗口 + overlay / notification / result_panel 三个原生 always-on-top 透明窗口，无 WebView）
- **编排**：`src/app/`（`Core` + 强类型 `EventBus`）替代旧 `lib.rs` 的 40+ Tauri 命令与全局事件
- **后端**：音频/ASR/TNL/LLM/学习/词库/UIA/热键/静音等模块从旧 `src-tauri/src/` 移植并逐项审计修复
- **系统集成**：Win32（Win32 `GetAsyncKeyState` 热键轮询、`SendInput` Unicode 注入、`CreateMutexW` 单实例、`winreg` 自启动、`tray-icon` 托盘、`ShellExecuteW` 打开链接、minisign 校验的更新器）
- **配置兼容**：继续读取 `%APPDATA%\PushToTalk\config.json`（schema 不变，自动执行旧迁移 1-9）；统计仍在 `stats.json`；历史记录迁移为 `history.json`

## 构建与运行（Windows 10/11，MSVC 工具链）

前置：Rust stable MSVC 工具链、MSVC C 编译器、CMake（用于编译 Opus；`doubao-ime` 默认开启）。

```powershell
cd native
cargo build --bin push-to-talk            # 或 cargo run --bin push-to-talk
```

- 全局热键 / 向管理员窗口注入文本建议以管理员身份运行。
- `.cargo/config.toml` 已设置 `CMAKE_POLICY_VERSION_MINIMUM=3.5`（旧版 opus CMakeLists 需要）。
- 首次运行会读取旧配置；迁移后的配置会自动回写。

## 测试

```powershell
cargo test --lib -- --test-threads=1      # 225 个内联单测（clipboard 测试需单线程）
cargo test --test rewrite_regression      # 22 个重写回归测试
```

## 安装包（NSIS）

```powershell
cargo build --release --bin push-to-talk
# 需要安装 NSIS 3 并将 makensis 加入 PATH
New-Item -ItemType Directory -Force -Path dist | Out-Null
makensis installer\installer.nsi
# 输出：dist\PushToTalk-2.0.0-x64-setup.exe（需 UTF-8 BOM 保存的 installer.nsi）
```

卸载时保留 `%APPDATA%\PushToTalk` 下的用户配置、词库、历史与统计。

## 目录结构

| 路径 | 说明 |
|---|---|
| `src/main.rs` | 入口：日志、单实例、配置/统计/内置词库加载、tokio runtime、`Core` 启动、egui |
| `src/app/` | 应用核心：`mod.rs`（Core/生命周期/配置）、`dictation.rs`（听写状态机/多结果选择/重试）、`assistant.rs`（多轮对话/结果面板）、`dictionary.rs`（词库/诊断/播放）、`asr.rs`（HTTP 分发/连接测试） |
| `src/ui/` | egui 界面：`mod.rs`（eframe App/多窗口/托盘轮询/事件分发）、`main_window.rs` + `pages.rs`（11 个页面）、`floating.rs`（overlay/通知/结果面板）、`widgets.rs`、`theme.rs`、`markdown.rs` |
| `src/asr/` | ASR 客户端：Qwen/Doubao/SenseVoice HTTP、Qwen/Doubao/Doubao IME 实时、`custom.rs`（自定义 ASR HTTP + Realtime） |
| `src/config.rs` | 配置 schema、默认值、归一化/校验、迁移、原子保存 |
| `src/pipeline/` | TNL 预处理、候选仲裁、单预设润色、焦点恢复 |
| `src/learning/`、`src/tnl/`、`src/aec/`、`src/audio_*.rs`、`src/streaming_recorder.rs` | 音频/降噪/AEC、学习、规范化等模块 |
| `src/system.rs`、`src/updater.rs` | Windows 系统集成与自动更新 |
| `tests/rewrite_regression.rs` | 重写回归测试 |
| `REWRITE_AUDIT.md` | 旧实现缺陷审计、歧义确认决策、修复对照与已知限制（**必读**） |
| `vendor/`、`resources/`、`icons/`、`hotwords.txt` | 内置 C 库（RNNoise/SpeexDSP）、提示音与测试音频、图标、内置热词 |

## 说明

- 旧工程（`../src/`、`../src-tauri/`、`../package.json` 等）在本分支中仍保留用于对照，未删除；新应用完全位于 `native/`，不依赖 Node/WebView2/Tauri。
- 重写过程中的语义决策（结果选择/失败重试、统一 SendInput 插入、取消语义、学习观察时机、代理、空识别结果、自定义 ASR 全字段等）与修复详情见 [`REWRITE_AUDIT.md`](REWRITE_AUDIT.md)。