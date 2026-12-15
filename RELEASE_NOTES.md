# PushToTalk v2.0.0

## ✨ 全新纯 Rust 原生架构

- 使用 **egui / eframe 0.38** 完全重写桌面界面，移除 Tauri 2、React、TypeScript 与 WebView2 依赖，单进程原生窗口
- 后台状态机与编排重构为 `app::Core` + 强类型 `EventBus`（取代旧版 40+ Tauri 命令和全局事件）
- 保持 `%APPDATA%\PushToTalk\config.json` 配置 schema 兼容（保留自动迁移 1-9）；历史记录迁移到 `history.json`（原子写入，最多 50 条），统计仍保存在 `stats.json`
- Windows 原生系统集成：`GetAsyncKeyState` 热键轮询与幽灵键检测、`SendInput` Unicode 直接注入、`CreateMutexW` 单实例、`tray-icon` 系统托盘、注册表自启动、Win32 静音会话跟踪、遵循系统代理的网络请求、minisign 校验自动更新器

## 🎯 界面与交互

- 主窗口（11 个页面：看板 / 语音识别引擎 / 自定义 ASR / LLM 模型配置 / 语句润色 / AI 助手 / 快捷键 / 词库 / 偏好 / 帮助 / 历史记录）+ 三个原生透明置顶浮窗（录音/结果选择 overlay、词库学习通知、AI 助手结果面板）
- 结果选择：多预设并行润色、逐条渐进显示；失败预设行内提供「重试」按钮；全部失败时保留选择面板且不自动插入
- 录音浮窗透明无边框（修复透明区域黑色面板与原生窗口方形边框）；字体改为 VS Code 风格（Segoe UI + 微软雅黑 / Consolas）
- 修复：模型「思考强度 = 关闭 (none)」现在会同时发送 `enable_thinking: false` 与 `thinking: {"type":"disabled"}`，Qwen3 等模型可真正关闭思考；连接测试使用相同的思考参数

## 🐛 重要 Bug 修复

- **快速连按录音键**：录音启动/停止按代际校验并串行化，修复重复停止、旧任务停掉新录音、插入重复文本等竞态
- **插入失败兜底**：未获取到可插入的目标窗口（桌面 / 任务栏 / 本程序自身窗口）或焦点恢复失败时，自动复制结果到剪贴板并提示，不再向未知窗口盲目输入
- **配置丢失**：修复旧版 `sanitized_for_frontend` 清空 provider API Key 导致前端保存时覆盖为未设置状态的问题
- **流式录音**：补全尾帧刷新、修复 VAD 截断、RNNoise / AEC 每轮状态残留
- **自定义 ASR**：`modes`（HTTP / Realtime WebSocket）、`sample_rate`、`response_format`（json / verbose_json / text / srt / vtt）、认证方式和自定义请求体完整生效；支持 **DeepSeek 官方 ASR**（`POST /v1/tools/asr`，multipart `file`）与 **小米 MiMo ASR**（OpenAI Chat Completions 兼容 `input_audio`）
- **其他**：剪贴板恢复支持文本/图片/清空；UIA 超时计数竞态；静音会话串话；草稿/配置、历史记录原子写入；录音/识别/润色/插入各阶段取消语义统一

## ⚠️ 升级说明

- 本版本为架构重写版（WebView/Tauri → 纯 Rust 原生应用），**请先卸载旧版 1.7.x 再安装 2.0.0**
- 卸载旧版不会删除 `%APPDATA%\PushToTalk` 下的配置、个人词库、历史记录和统计，新版会继续读取（首次启动自动迁移）
- 旧版 `src/`、`src-tauri/` 目录保留在仓库中仅供对照，不再参与构建
- 自动更新地址已指向本仓库 `xiong9151/push-2-talk`