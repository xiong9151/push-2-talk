# PushToTalk 纯 Rust 重写审计与决策记录

> 审计基准：`native/` crate（`push-to-talk` v2.0.0，分支 `rewrite/rust-native`），对照旧后端 `src-tauri/src/`（v1.7.1）与旧前端 `src/`。
>
> 说明：本文档记录重写过程中发现的旧实现缺陷、含糊行为的确认结果与新实现对应位置。UI（`ui/`）、系统集成（`system.rs` / `updater.rs`）、主程序（`main.rs`）与回归测试已全部落地；最终状态：`cargo check --lib` / `cargo check --bin push-to-talk` 通过，`cargo test --lib` 222 passed，`cargo test --test rewrite_regression` 22 passed，`cargo build --bin push-to-talk` 成功并可最小化启动运行。

---

## 1. 重写背景与架构变化

### 1.1 技术栈变化

| 维度 | 旧实现（Tauri + React） | 新实现（纯 Rust + egui） |
|---|---|---|
| UI | React 18 + TypeScript + Tailwind + Vite，4 个 WebView 窗口（main / overlay / result_panel / notification） | 单进程 egui/eframe：主窗口（root viewport）+ overlay / notification / result_panel 三个 immediate viewport，无 WebView/JS（`ui/{main_window,pages,floating,theme,widgets,markdown,mod}.rs`） |
| 进程编排 | Tauri `lib.rs`（约 6100 行）+ 40 个 `#[tauri::command]` + 约 20 种全局事件 | `app::Core`（`app/mod.rs`）+ 子模块 `dictation.rs` / `assistant.rs` / `dictionary.rs` / `asr.rs`；Rust 方法调用替代 IPC |
| 事件通道 | `AppHandle::emit` 广播到所有 WebView | 进程内 `EventBus`（crossbeam channel）+ `AppEvent` 强类型枚举 + waker 唤醒 repaint（`events.rs`） |
| 配置 | `AppConfig::load()` / `load_with_migration()` 两条路径，热路径可能重复读盘；`save_config` 命令带“智能合并” | 启动加载一次，之后 `Core.config` 为唯一数据源；`load()` 统一委托 `load_with_migration()`；`save_config` / `patch_config_fields` = 校验 + 归一化 + 原子持久化 + `install_config` 热应用（重建 `RuntimeState` 并同步录音器/静音/热键） |
| 历史记录 | 前端 `localStorage` key `pushtotalk_history`（最多 50 条） | 迁移到 `%APPDATA%\PushToTalk\history.json`（`ui/main_window.rs::history_path/load_history/save_history`，最多 50 条，收到 `TranscriptionComplete`/`Error` 时写入；`.tmp` 写入后 rename 的原子替换，Windows 下回退为删除旧文件后 rename）。限制：旧 WebView `localStorage` 数据无法自动迁移 | 已实现 |
| 托盘 / 自启动 / 单实例 / 更新器 | Tauri 插件（autostart / updater / single-instance / tray-icon）与 JS 更新流程 | `system.rs`（tray-icon 托盘菜单/左键显示、`CreateMutexW` 单实例唤醒、`winreg` 开机自启、`ShellExecuteW` 打开链接、多显示器工作区查询）与 `updater.rs`（6 镜像、minisign 签名校验、NSIS passive 安装参数、release notes 聚合、遵循系统代理）；`ui/mod.rs` 负责托盘事件轮询、主窗隐藏到托盘与浮窗生命周期 | 已实现（需真机验证托盘/更新） |
| 平台 | Windows 专属（`windows` crate、Win32 API） | 保持 Windows 专属，不引入跨平台抽象（CLAUDE.md 约束） |

### 1.2 核心分层（`native/src`）

- **`config.rs`**：完整保留旧配置 schema（`%APPDATA%\PushToTalk\config.json`，含旧字段/迁移 1-9），新增 `normalize()`（不变量修复）与 `validate()`（保存前校验），`save_to_path()` 原子写入（`.tmp` → `.bak` → 替换）。
- **`app::Core`**：持有配置、运行时快照 `RuntimeState`、录音/处理状态 `RecordingState`、结果选择上下文 `SelectionContext`、助手会话 `ConversationSession`、录音器 / 实时 ASR 会话 / 静音管理器 / 学习状态 / 统计等；`events: EventBus` 驱动 UI。
- **音频**：`audio_recorder`（HTTP 模式，内存 WAV + 离线 AEC/AGC/RNNoise）、`streaming_recorder`（实时模式，分块输出 + 原始音频缓存）、`audio_utils`、`aec/`、`rnnoise_ffi`。
- **ASR**：`asr/http/{qwen,doubao,sensevoice}.rs`、`asr/realtime/{qwen,doubao}.rs`、`asr/doubao_ime.rs`、`asr/race_strategy.rs`、`asr/utils.rs`；统一 HTTP 分发/自定义 ASR/连接测试在 `app/asr.rs`。
- **文本处理**：`pipeline/normal.rs`（`prepare_text` = TNL + 候选仲裁；`polish_single` = 单预设润色）、`pipeline/focus.rs`（隐藏浮窗 + 恢复保存的目标窗口焦点）、`pipeline/types.rs`；多预设并行/选择编排上移到 `app/dictation.rs`。
- **LLM**：`openai_client.rs`、`llm_post_processor.rs`、`assistant_processor.rs`、`learning/llm_judge.rs`。
- **学习**：`learning/{coordinator,diff_analyzer,llm_judge,validator,store}.rs`。
- **系统集成**：`hotkey_service.rs`（Win32 `GetAsyncKeyState` 轮询，10ms）、`win32_input.rs`、`text_inserter.rs`（SendInput Unicode）、`clipboard_manager.rs`、`uia_text_reader.rs`、`audio_mute_manager.rs`、`beep_player.rs`、`builtin_dictionary_updater.rs`、`usage_stats.rs`。
- **UI**：`ui/mod.rs`（`run_app`、eframe App 的 `logic`/`ui`、事件分发、托盘轮询、主窗隐藏到托盘 + `RequestPaintWhileHidden`、浮窗 viewport 创建与定位）；`ui/main_window.rs` + `pages.rs`（11 个页面、右侧面板、弹窗、历史、快捷键录制、更新流程）；`ui/floating.rs`（overlay 波形/锁定控制/渐进多预设结果 + 重试按钮、学习通知卡片、助手结果面板）；`ui/{theme,widgets,markdown}.rs`（纸张主题/CJK 字体、通用控件、Markdown 渲染）。

---

## 2. 逻辑问题 / 缺陷清单

状态图例：**已修复**（新代码位置）/ **部分修复** / **已记录/保持兼容**（保留现状或有意的兼容）/ **待实现/待验证**（依赖尚未落地的模块）/ **N/A**（架构变化后不再适用）。

### 2.1 构建、测试与配置

| # | 原行为/位置（旧） | 问题 | 新实现处理 | 状态 |
|---|---|---|---|---|
| B1 | `config.rs:2177-2296`、`llm_post_processor.rs:597-833` | 单测结构体字面量缺新增字段，`cargo test` 无法编译 | `LlmPreset.selected_for_display` / `LlmProvider.reasoning_effort` / `extra_body` 已补齐；`cargo check --lib --tests` / `cargo check --bin push-to-talk` 与 `cargo test --lib` 均通过 | 已修复（core+lib tests 可编译） |
| B2 | `lib.rs:412-429`、`config.rs:2094-2096` | 完整配置（含 API Key）全局广播到所有 WebView | 无 WebView/IPC；配置仅存在进程内 `Core.config`，UI 直接读取 | N/A（架构消除） |
| B10 | `lib.rs:367-379`、`config.rs:1455-1521`、`CONFIG_LOCK` | `load()` 可能跳过迁移；热路径反复读盘/保存与 `CONFIG_LOCK` 竞争；poison 锁行为不一致 | `AppConfig::load()` 统一委托 `load_with_migration()`（单一加载/迁移路径）；`Core` 以内存配置为唯一数据源，修改走 `config_op` 串行化 + `install_config`；热路径只读 `config_snapshot()`。静态 `CONFIG_LOCK` 仍保留但核心不再依赖 | 已修复（`config.rs::load/load_with_migration_from_path`、`app/mod.rs::save_config/patch_config_fields/install_config`） |
| B11 | `lib.rs:874-983` | `save_config` “智能合并”：空词库/空预设/无效助手配置被旧值回填；运行时不同步；字段契约分裂 | `Core::save_config` 为**全量替换**：`normalize → validate → save → install_config`，可清空词库/替换预设；`patch_config_fields` 用于轻量补丁并同样热应用；运行时（LLM/ASR 客户端、词典、录音器参数、静音开关、热键）统一在 `install_config` 重建。注：空预设仍按 `validate()` 拒绝（至少一个预设） | 已修复（`app/mod.rs:232-343`） |
| B12 | `lib.rs:5818/1875/1919-1924`、`config.rs:1404-1410` | 三层默认值分歧（serde / AppState / start_app） | 统一为 `AppConfig::new()` + serde 默认函数；`build_runtime` 每次从配置推导，无独立内存默认值 | 已修复（`config.rs::new`、`app/mod.rs::build_runtime`） |
| B30d | `usage_stats.rs:80-90` | `UsageStats::save` 非原子 | 改为 `.tmp` 写入再 rename（Windows 失败回退删除后重试） | 已修复（`usage_stats.rs::save`） |

### 2.2 音频采集与系统静音

| # | 原行为/位置（旧） | 问题 | 新实现处理 | 状态 |
|---|---|---|---|---|
| B4a | `streaming_recorder.rs:285-328, 554-635` | 实时模式末尾 `<3200` 样本未 flush，丢最后约 200ms；`data_written` 轮询无同步作用 | `stop_streaming` drop 流后将 `pending_samples` 作为尾块 flush（AGC + RNNoise 后发送），移除 `data_written` 假同步；`start_streaming` 重置降噪/AEC 状态 | 已修复（`streaming_recorder.rs` 头注释与 `stop_streaming`） |
| B4b | `streaming_recorder.rs:292-312`、`audio_utils.rs:102-105` | VAD 在 AGC 之前，低电平麦克风语音被丢弃 | 统一处理管线：AEC → 音频级别 → AGC → VAD → RNNoise，VAD 位于 AGC 之后 | 已修复（`streaming_recorder.rs::StreamContext::process`） |
| B4c | `streaming_recorder.rs:315-321, 344-424, 437-520` | RNNoise 仅 F32 分支生效 | F32/I16/U16 统一转 f32 后进入同一 `StreamContext::process`，RNNoise 对所有格式生效 | 已修复（`streaming_recorder.rs` 三个回调分支） |
| B9 | `audio_mute_manager.rs:315-375, 393-507`；`lib.rs:2309-2319` | 仅按 PID 跟踪（多会话应用漏静音/漏恢复）；禁用时因 `active_sessions>0` 不恢复、看门狗跳过；WASAPI 在热键轮询线程同步执行 | 追踪改为会话 key（`GetSessionInstanceIdentifier`，退化 `pid#index`）；禁用时强制恢复（`abort_on_new_session=false`），看门狗在禁用状态下持续兜底恢复；热键回调只 `begin_session()`，实际 mute 在 `spawn_blocking` 中执行；`restore` 仅成功才移除 key、僵尸 key 清理 | 已修复（`audio_mute_manager.rs`、`app/mod.rs::handle_hotkey_start`；审计中该文件曾短暂编译失败，已于 23:30 修复） |
| B29a | `audio_utils.rs:260-300` | RNNoise 线性重采样无抗混叠、只处理整帧、跨录音状态未重置 | `NoiseReducer::reset()` 并在录音开始时重置；线性重采样与整帧截断仍保留（既有质量取舍） | 部分修复（重置已修；重采样质量保留） |
| B29b | `audio_recorder.rs:135-142, 267-270` | 启动失败时 `is_recording` 残留 true | `is_recording` 改为在 `stream.play()` 成功后才置位，设备/流创建失败不再残留 | 已修复（`audio_recorder.rs::start_recording`） |
| B29c | `audio_recorder.rs:536-541` | 诊断 WAV 未降噪、无尾帧 AEC，与生产路径不一致 | 生产路径保留 AEC 尾帧；诊断路径仍无尾帧（`stop_recording_with_diagnostics`），`processed_rms` 仍基于降噪前 | 部分修复/已记录（不影响 ASR 生产路径）；`audio_recorder.rs:308` 注释仍残留“环回监听”字样 |
| B29d | `streaming_recorder.rs` `unsafe impl Send/Sync` | 过宽 | 现为 `unsafe impl Send`，`AudioRecorder` 用 `SendStream` 隔离 `!Send` | 已修复 |

### 2.3 热键、录音状态机、取消与生命周期

| # | 原行为/位置（旧） | 问题 | 新实现处理 | 状态 |
|---|---|---|---|---|
| B3/B5 | `pipeline/normal.rs:377-405`、`lib.rs:4166-4248` | `items` 恒含原文：多预设全失败仍判 `has_llm=true`；`enable_result_selection=false` 时不自动插入而重开选择 UI；有效开关被绑成 `selection && live_transcript` | 编排在 `app/dictation.rs`：单结果路径直接 `polish_single` 并**始终自动插入**主结果（润色失败/无 LLM 回退 TNL/原文）；`enable_result_selection` 与 `enable_live_transcript` 独立；`enable_result_selection=true && items>1` 才显示选择；多预设有失败行时在对应选项位置显示“重试”按钮；全部失败时保留选择面板（原文可选 + 失败行可重试），不自动插入（见决策 2/3/11） | 已修复（`app/dictation.rs::handle_dictation_asr`、`handle_multi_preset_selection`、`retry_preset_result`；`ui/floating.rs` 重试按钮） |
| B6 | `lib.rs:2261-2279` | `on_start` 在重入守卫前重置 `is_processing_stop`、递增 generation | `handle_hotkey_start` 先检查 `running` / `Phase::Recording`，再在锁内一次性设置状态；处理中再次按下会明确 abort 上一轮（last press wins） | 已修复（`app/mod.rs::handle_hotkey_start`） |
| B7 | `lib.rs:2372-2376, 2391-2411` | F2 松手模式快速连按导致停止后又被置 locked | `locked = is_release` 在 `handle_hotkey_start` 同步设置；停止路径在同一状态锁内将 `phase=Processing, locked=false`，不再由异步任务补置；`RecordingLocked` 事件仅在仍为同一 generation 且录音中时发出 | 已修复（`app/mod.rs`、`app/dictation.rs::start_recording_task`） |
| 定时器 | `lib.rs:133-135`（`lock_timer_handle` 从未赋值） | 后端缺少 60 秒锁定录音超时，仅前端计时 | `handle_hotkey_start` 为 release 模式启动 60s 任务（校验 `phase/locked/generation` 后 `cancel_current(true)`）；停止/取消时 abort（`lock_timer_task`） | 已修复（`app/mod.rs:580-606`） |
| B8 | `lib.rs:4282-4337, 606-634` | `stop_app`/重启遗留 lock、trigger、mute、in-flight pipeline；退出不恢复静音 | `stop_service` 停热键 → `cancel_current(true)`（见下）→ 丢弃录音器释放设备；`restart_service` 复用同一流程 | 已修复（`app/mod.rs::stop_service/restart_service`；退出时 `main.rs` 再次调用 `stop_service`，托盘 Quit/关闭行为在 `ui/mod.rs` 中同样触发清理） |
| B25 | `lib.rs:4382-4451` | `cancel_transcription` 仅停硬件/会话，不重置锁/热键/mute/处理标志；取消后 toggle 状态错乱 | `cancel_current`：重置 `RecordingState`（phase/locked/trigger/release/target/started_at/generation）、递增 generation + 设 `cancel_generation`、abort `active_task`/`audio_sender`/`live_task`/`lock_timer_task`、清 `assistant_processing`/selection/conversation、停止录音器、恢复静音、异步关闭实时会话、`hotkey_service.reset_state()`、发 `OverlayHide`（可发 `TranscriptionCancelled`）；`cancel_pending_presets` 仍供提前选择使用 | 已修复（`app/mod.rs::cancel_current`） |
| 决策 7 | `hotkey_service.rs:446-462, 639-655` 注释“取消录音”但回调按完成处理 | F2 语义文档/日志与行为不一致 | 日志/注释改为“结束录音并转写”；行为统一为：松手模式第二次按 F2 / toggle 第二次按 / 浮窗完成按钮 = 完成并转写；取消按钮/Esc/`cancel_transcription` = 丢弃并复位（`finish_locked_recording` 校验锁定状态后走同一 stop 路径）。F2 仍仅听写模式 | 已修复（`hotkey_service.rs`、`app/mod.rs::stop_recording_internal/finish_locked_recording`） |
| B24a | `normal.rs:141-149`、`lib.rs:4204/4209` | `inserted` 恒 false；选择后不更新历史 | 自动插入/选择完成均以实际 `inserted` 值发出 `TranscriptionComplete`；选择完成事件在插入后发出（见决策 10）。`NormalPipeline::process` 作为兼容封装仍传 `false`，但生产编排已不使用它 | 已修复（生产路径 `app/dictation.rs`）；旧封装保留（已记录） |
| B24b | `lib.rs:2904-2914` vs `4166` | 统计口径不一致：听写最后按最终文本计字，助手在 LLM 前按指令计字 | 现状保持：听写按最终文本、助手按识别指令计字（均在 pipeline/LLM 前记录录音时长）；如需统一需产品决定 | 已记录/保持兼容 |

### 2.4 ASR 与网络

| # | 原行为/位置（旧） | 问题 | 新实现处理 | 状态 |
|---|---|---|---|---|
| B15 | `realtime/doubao.rs:277-285`、`doubao_ime.rs:1031-1034`、`lib.rs:4196-4236` | Doubao/IME 实时空结果当成功；听写不校验空文本 | 实时结果为空→视为失败并尝试 HTTP 备用（带完整缓存音频）；HTTP 侧 `ensure_non_empty` 把空串转为错误并触发 fallback；仍为空/失败→听写 `未识别到有效语音`、助手 `AI 助手处理失败: 未识别到有效语音`；音频跳过类错误（过短/无声音/空音频）保持静默取消 | 已修复（`app/dictation.rs::stop_and_collect_asr/handle_dictation_asr`、`app/asr.rs::ensure_non_empty`、`app/assistant.rs`） |
| B16 | `doubao_ime.rs:843-899` | 握手读 `TaskStarted`/`SessionStarted` 无超时；词典不生效；刷新触发条件有限 | 两处握手均加 10 秒超时；鉴权/Token 类错误时清凭据重注册再试；IME 仍不接收个人词库（协议未接入） | 部分修复（超时已修；IME 词库未支持，已记录） |
| B17 | `realtime/qwen.rs:271-407`、`lib.rs:1735-1744` | Qwen 实时接收/转发任务未保存/abort；等待 10s 而接收事件超时 90s；`ConnectionPool` 死代码 | `RealtimeSession` 保存读写任务 `JoinHandle`，`Drop` 时统一 `abort()`（修复任务泄漏）；`live_task`/`audio_sender` 在停止/取消时 abort/超时等待（3s）；正常停止 `commit+wait+close`，超时也会 `close`；接收事件单次 90s 超时与未复用的 `ConnectionPool` 仍保留 | 已修复（任务泄漏）；90s 单事件超时/死代码已记录 |
| B28 | `realtime/doubao.rs:181-208`、`realtime/qwen.rs` | Doubao 初始响应协议错误包（`0xf`）只 debug 日志；Qwen `response.done` 空文本未明确报错、提前退出逻辑 | Doubao 解析初始响应时识别 `message_type == 0x0f` 协议错误并立即失败（上层回退 HTTP）；Qwen `response.done` 空结果返回“未检测到语音输入”错误，`has_result` 立即返回保持原语义（依赖上层 HTTP 备用兜底） | 已修复（Doubao 错误包/Qwen 空响应）；其余协议细节保持兼容 |
| B22 | `lib.rs:3095-3314, 3175-3188, 5587-5592` | 仅 Qwen/Doubao+SenseVoice 并行竞速；DoubaoIme 无 fallback 报错；自定义 ASR 忽略字段、原始 JSON 当文本、每次读盘；测试逻辑重复 | `app/asr.rs`：统一 `transcribe_http`（竞速对保留；其他组合顺序主→备）；DoubaoIme HTTP 回退按 Qwen→Doubao→SenseVoice 选可用客户端，失败后再走配置的 fallback；自定义 ASR 与“测试”按钮共用 `asr::custom::transcribe_http`；响应仅从已知路径提取（含 `segments`），未知/空→错误，不再返回原始 JSON。**`sample_rate`**（HTTP 端 WAV 线性重采样 + 实时分块重采样）、**`response_format`**（json/verbose_json/text/srt/vtt 解析）、**`modes`**（新增 `asr/custom.rs` 的 OpenAI-Realtime 兼容 WebSocket 客户端并接入 Core 实时录音/会话）均已完整实现。Qwen HTTP 内部 3 次尝试、Doubao HTTP 无内部重试仍不对称（已记录） | 已修复（自定义 ASR 全字段实现） |
| 代理 | `asr/utils.rs:11`、`openai_client.rs:221` | ASR/LLM 强制 `.no_proxy()`，而内置词库走系统代理，行为分裂 | 已移除 `.no_proxy()`（`asr/utils.rs`、`openai_client.rs`），统一使用 reqwest 默认代理探测；`builtin_dictionary_updater` 默认客户端；更新器 `updater.rs` 使用默认代理客户端 | 已修复（移除强制 no_proxy；Windows 系统代理真机行为待验证，见 §4） |
| B30a | `config.rs:1194-1216` | endpoint 规范化可能重复追加 `/chat/completions` | 逻辑保留（已处理 `/chat/completions`、拼写 `/chat.completions`、尾斜杠）；自定义网关路径若不含后缀仍会追加 | 保持兼容（有单测覆盖） |

### 2.5 LLM 处理、结果选择与助手模式

| # | 原行为/位置（旧） | 问题 | 新实现处理 | 状态 |
|---|---|---|---|---|
| B19a | `llm_post_processor.rs:107-130` | 配置哈希只含当前激活预设解析结果，其它预设/Provider 字段变更不重建 | `compute_config_hash` 覆盖 providers（endpoint/key/model/reasoning_effort/extra_body）、全部预设（id/system_prompt/provider_id/model/selected_for_display）、active id、feature_override 等 | 已修复（`llm_post_processor.rs::compute_config_hash`） |
| B19b | `llm_post_processor.rs:493-525` | 每次预设调用新建 `OpenAiClient`，连接池失效 | 新增按配置键缓存的 `cached_client`（复用连接池） | 已修复（`llm_post_processor.rs::cached_client`） |
| B19c | `normal.rs:467-487` | 仅词库增强时多预设全用同一 dictionary-only prompt，重复调用 | 新编排仅在 `enable_post_process` 且开启结果选择时进入多预设并行；仅词库增强走单路径 | 已修复（`app/dictation.rs::handle_dictation_asr`） |
| B30b | `llm_judge.rs:28-34` | `LlmJudge` 丢弃 `reasoning_effort`/`extra_body` | 新增 `LlmJudge::from_resolved`，协调器使用该构造传入完整解析配置 | 已修复（`learning/llm_judge.rs`、`coordinator.rs`） |
| B30c | `llm_post_processor.rs:400-405` | 候选偏移未校验 UTF-8 边界，可能 panic | `replace_range` 前检查 `is_char_boundary(start/end)`，非法偏移记日志跳过 | 已修复（`llm_post_processor.rs::apply_candidate_arbitration_response`） |
| B30e | `lib.rs:5750-5758, 5711` | 调试录音硬编码桌面路径；播放临时文件名固定 | 使用 `dirs::desktop_dir()`（回退 `%USERPROFILE%\Desktop` / temp）并带时间戳文件名；播放临时文件带进程号；诊断录音应用当前降噪/AEC 配置 | 已修复（`app/dictionary.rs::debug_audio_recording/play_recorded_audio`） |
| B3 相关 | 旧浮窗 `confirmResult` 无 `isSubmitting` 守卫 | 双击 Enter 可重复插入 | `SelectionContext.selected` 在锁内先置位，重复调用直接返回 `Ok(())`（决策 9）；空文本检查在置位之前，不会留下“已选中但未插入”的卡死状态 | 已修复（`app/dictation.rs::select_transcription_result`） |
| 决策 2/10 | `lib.rs:4209` 先发 complete 再等待选择，选择后不更新历史 | 历史记录错误/无预设名 | 自动插入路径插入后以实际 `inserted` 发出 complete；选择路径在选择插入后发出带最终文本与 `inserted` 的 complete 并清空 selection；多预设结果按预设顺序（原始文本 + 各成功预设）给出 | 已修复（`app/dictation.rs`） |
| B20 | `beep_player.rs:59-108`、`lib.rs:4726-4743, 5704-5727` | 调试/提示音固定 sleep 5s/10s，截断长音频并阻塞线程；临时文件名固定 | `beep_player::play_wav_file` / `play_audio_buffer` 改为 `sink.sleep_until_end()` 播完即返回；异步路径经 `spawn_blocking` / 独立线程；`play_recorded_audio` 临时文件名含进程号；`play_processed_audio` 不再阻塞 Tokio worker | 已修复（`beep_player.rs`、`app/dictionary.rs`） |

### 2.6 学习、UIA、剪贴板、焦点与插入

| # | 原行为/位置（旧） | 问题 | 新实现处理 | 状态 |
|---|---|---|---|---|
| B13a | `normal.rs:113-128`、`lib.rs:4170` | 学习观察在插入前启动，可能观察未插入/被丢弃的文本 | 仅在 `insert_at_target` 成功且获得恢复后的目标 HWND 后调用 `start_learning_for_text`（听写自动插入、多预设全失败插入、结果选择、助手粘贴均如此） | 已修复（`app/dictation.rs`、`app/assistant.rs`、`app/mod.rs::start_learning_for_text`） |
| B13b | `coordinator.rs:106-119, 398-402` | 同窗口新旧观察并发、清理误删新任务条目、旧任务继续 UIA/LLM | `ACTIVE_OBSERVATIONS` 每窗口存 `{token, cancel, abort}`；新观察先取消并 abort 旧任务；`CleanupGuard` 仅在 token 仍匹配时移除；取消标志在观察循环与每个 diff 前检查 | 已修复（`learning/coordinator.rs`）；理论残留：任务 `spawn` 后才插入表项，极快结束可能留过期条目（观察至少 1s 且先 sleep 500ms，实际难触发） |
| B13c | `lib.rs:5091-5097` | `dismiss_learning_suggestion` 空实现，忽略词反复出现；默认时长文档 5s/注释 15s | 默认 15 秒；`Core.learning_dismissed: Arc<Mutex<HashSet<String>>>` 与分析任务共享；建议过滤已忽略词；`dismiss_learning_suggestion(id)` 通过 `pending_suggestions` 映射记入忽略集合（会话级）；`add_learned_word` 会从忽略集合移除。**缺口**：`note_learning_suggestion(id, word)` 目前无调用方（`ui/main_window.rs` 忽略学习建议事件），通知 UI 接入前忽略记忆不会生效 | 部分修复（核心逻辑就绪；UI 通知与映射接入待完成） |
| B13d | 事件名 `vocabulary_learning_suggestion` vs 文档 `learning_suggestion` | 文档不一致 | 进程内 `AppEvent::VocabularyLearningSuggestion` 强类型；文档已在此标注 | 已记录 |
| B14 | `uia_text_reader.rs:170-251` | 超时与完成竞态导致 `ACTIVE_UIA_WORKERS` 下溢；超时线程无限累积且无感知 | 改为 `AtomicU8` 状态机（RUNNING/TIMED_OUT/FINISHED）：配额仅由 `WorkerGuard` 释放并使用 `saturating_sub`；主线程超时仅 CAS 状态并更新监控计数，线程结束后同步扣减；饱和错误中报告超时未完成数。超时线程本身仍无硬上限（只能等系统返回） | 已修复（计数竞态）；超时线程无硬上限为已知限制 |
| B18a | `clipboard_manager.rs:26-60, 81-82` | `ClipboardGuard` 只保存非空文本，空/图片等剪贴板不恢复 | `OriginalClipboard::{Text, Image, Empty}`：保存文本或图片；空/其它格式用 `clear()`（失败退化为空文本）恢复；`restore()`/`Drop` 保证执行且只执行一次。仍无法保留文件列表等其它自定义格式（清空） | 已修复（文本/图片/空）；其它格式已知限制 |
| B18b | `clipboard_manager.rs:193-224`、`lib.rs:5120-5145` | `paste_latest_reply` 用 Ctrl+V 覆盖用户剪贴板；助手输出未统一 | 决策 4：助手 `paste_latest_reply` 改为 `insert_at_target`（SendInput Unicode），不经过剪贴板；目标窗口失效/焦点恢复失败→复制到剪贴板并提示；`insert_text_with_context` 仅保留为旧工具（生产未调用） | 已修复（`app/assistant.rs::paste_latest_reply`、`app/dictation.rs::insert_at_target`） |
| B18c | `lib.rs:4681-4691` | 结果选择优先当前前台窗口而非热键保存窗口 | `SelectionContext.target_hwnd` 固定为按下热键时的窗口；`focus::hide_overlay_and_restore_focus` 仅恢复该 HWND 并校验；失败返回 `None`→不键入未知窗口，复制到剪贴板并提示（决策 4） | 已修复（`pipeline/focus.rs`、`app/dictation.rs::insert_at_target/copy_fallback`） |
| B18d | `lib.rs:5110` | `paste_latest_reply` 先取走会话，出错时丢失会话/面板 | 统一为 SendInput 插入（目标失效/焦点恢复失败则复制到剪贴板并提示）；`turns` 为空或剪贴板复制失败时把 `ConversationSession` 放回 `Core.conversation`，会话不再丢失 | 已修复（`app/assistant.rs::paste_latest_reply`） |
| B18e | `win32_input.rs:223-262` | `release_all_modifiers` 释放所有物理按下的修饰键 | 逻辑保留（用于 Ctrl+C 前清理热键修饰键），可能影响同时按住的其它修饰键 | 已记录/保持兼容 |
| B18f | `lib.rs:4340-4355` | `hide_to_tray` 隐藏面板但保留会话，后续追问写入隐藏会话且不再显示 | `ui/mod.rs`：隐藏主窗到托盘时保留浮窗（`RequestPaintWhileHidden`）；结果面板 `ui/floating.rs` 在 `HideResultPanel`/`AssistantConversationCleared` 时清空本地会话，`dismiss_conversation` 结束会话并记历史；新录音/新会话覆盖旧会话时发历史（修复旧“隐藏后仍写隐藏会话”问题） | 已修复（`ui/mod.rs`、`ui/floating.rs`、`app/assistant.rs`）

### 2.7 错误处理、日志与其它

| # | 原行为/位置（旧） | 问题 | 新实现处理 | 状态 |
|---|---|---|---|---|
| B21a | `lib.rs:3882-4053` | 错误脱敏只替换首个匹配且通用规则可能破坏正常文本 | `app::sanitize_error_text`：按空白分词，`sk-` 且长度>8 → `sk-***(len)`；纯 ASCII 字母数字/`-_.+` 且长度>40 → `***(len)`；其它原样。限制：带标点紧邻的 `sk-`（如 `失败:sk-xxx`）不会被识别，空白会被规整 | 已修复（核心场景 + 回归测试）；边界限制已记录 |
| B21b | `openai_client.rs:141-149` | `mask_api_key` 按字节切片，多字节前缀 panic | 按字符计数/取前 4 字符，短 key 全掩码 | 已修复（`openai_client.rs::mask_api_key`） |
| B23 | `lib.rs:2064` 等 | `AssistantConfig.enabled` 被忽略；`SmartCommandConfig.enabled`、`TranscriptionMode`、`enable_release_lock`、`CustomAsrMode::Realtime` 等死字段 | 配置 schema 完整保留以兼容旧 `config.json`；助手仍按 `is_valid_with_shared` 可用（旧 UI 也标注“无需开关”）。`selected_result_preset_ids` 保留但结果选择使用预设的 `selected_for_display` | 已记录/保持兼容 |
| B24c | `audio_recorder.rs:298` 等 | 已移除的“环回监听”残留注释 | `streaming_recorder.rs` 已清理；`audio_recorder.rs::set_audio_processing_config` 注释仍含“环回监听” | 待清理（不影响功能） |
| B30g | `builtin_dictionary_updater.rs` | 顺序镜像最长 6×6s；缓存启动副作用 | 逻辑迁移保留（6 镜像、6s 超时、2MiB 限制、原子替换、6 小时后台刷新）；`app/dictionary.rs::start_builtin_dictionary_updater` 接入 | 保持兼容（测试仍非完全隔离，依赖用户配置目录者未改） |
| B30h | `test_api` 第二二进制 | 与生产请求字段不一致，易误导 | `Cargo.toml` 当前仅保留 `push-to-talk` 二进制，未迁移 `test_api` | 已移除/已记录 |
| B26 | `lib.rs:665-809` | 托盘切换先发事件后更新状态；竞态原子无 RAII；重启部分失败状态不一致；托盘子菜单不含 SiliconFlow/Custom | `Core::{toggle_post_process, toggle_dictionary_enhancement, switch_asr_provider_from_tray}`：统一 `save_config`→`install_config`（先校验持久化再热应用，无 stop/start 竞态；切换提供商后运行时快照立即更新，新录音生效）；托盘菜单在 `system.rs`（tray-icon）实现，`ui/mod.rs` 轮询 `TrayAction` 并 `sync_state` 同步勾选；ASR 切换通过 `save_config` 热应用 | 已修复（`system.rs`、`ui/mod.rs`）
| B27 | `lib.rs:4838-4999` | `update_runtime_config` 只在运行时生效且不持久化；字段覆盖不全；不更新实时词典 | 不再单独存在：`save_config` / `patch_config_fields` / 词典/托盘操作都持久化并重建全部运行时（HTTP/实时客户端、LLM/助手处理器、词典词表、TNL、录音参数、静音、热键），`install_config` 同步现有录音器参数；正在进行的实时会话仍使用旧词典（下一次录音生效） | 已修复（`app/mod.rs::install_config`） |
| 决策 8 | `asr/utils.rs`、`openai_client.rs` | `.no_proxy()` 强制 | 已移除；见 §2.4 代理行 | 已修复/真机待验证 |

### 2.8 旧前端（React）问题映射

> 说明：本节列出旧前端缺陷与新实现处理。UI 已全部落地（`ui/mod.rs`、`main_window.rs`、`pages.rs`、`floating.rs`、`widgets.rs`、`theme.rs`、`markdown.rs`）；无法由编译/单测自动验证的交互项标注“需人工走查”。

| # | 原行为/位置（旧） | 问题 | 新实现处理（egui 重写） | 状态 |
|---|---|---|---|---|
| F1 | `App.tsx:598-615` | 启动 `start_app` 硬编码 `useRealtime:true / enablePostProcess:false / enableDictionaryEnhancement:true`，忽略已加载配置 | 无 `start_app` 参数载荷；`Core` 从已加载并归一化的 `AppConfig` 构建运行时 | N/A（架构消除） |
| F2 | `CustomAsrPage.tsx:109-116, 391-394` | “添加”丢弃表单创建空 provider；取消残留空项 | `ui/pages.rs` 重写 CustomAsr 页面：添加表单直接保存输入值（不再丢弃）、取消编辑不残留空项、编辑/测试/删除完整；核心 `asr/custom.rs` 统一 HTTP/Realtime 与测试逻辑 | 已修复（UI 实现，交互需人工走查）
| F3 | `DictionaryPage.tsx:322-374` vs `useDictionary.ts:154-187` | 过滤态编辑索引错位；删除+添加非原子；可含 `\|` 破坏存储；切换筛选选择集残留 | 核心新增 `rename_dictionary_entry`（原子重命名 + 重名检查 + 拒绝 `\|`/换行）、`add_learned_word` 拒绝 `\|`/换行并校验来源；`ui/pages.rs` 词库页改为按词条字符串操作（修复筛选索引错位），切换筛选清理选择集 | 已修复（核心 + UI）
| F4 | `App.tsx`、`RightPanel.tsx:264`、`Preferences`、`resolveSaveConfig` | 结果选择状态三处来源不一致；Preferences 补丁未同步本地状态 | 配置单一 `enable_result_selection` 开关 + 预设 `selected_for_display`；`ConfigFieldPatch.enable_result_selection` 写入并热应用；`ui/pages.rs`/右侧面板统一读写该配置；核心判定见决策 2/3/11 | 已修复
| F5 | `useTauriEventListeners.ts:358-376` | 关闭总是先 `hide_to_tray`，`close_action`/确认框不可达 | 用户确认：`close_action = Some("close")` 直接退出（`stop_service` 后关闭窗口）；`Some("minimize")` 与 `None`（默认）隐藏主窗到托盘，并通过 `ViewportCommand::RequestPaintWhileHidden` 保持浮窗/托盘轮询运行（`ui/mod.rs`）。旧 CloseConfirmDialog 不再需要（保留 `close_action` 配置字段语义） | 已修复（`ui/mod.rs` pump/hide_main/quit） |
| F6 | `App.tsx:723-777`、`useAppServiceController.ts` | 双保存管道（防抖 save+stop/start 重启 vs 热更新）并发竞态；`start_app` 不携带部分字段 | 核心只有一套配置提交入口：`save_config` / `patch_config_fields` / 领域方法，全部 `install_config` 热应用，无需重启服务 | N/A（架构消除） |
| F7 | `useAppServiceController.ts:530-532`、`App.tsx` | 加载时修改默认预设数组；`noiseReductionStrength`/`enable_live_transcript` 外部更新未同步 UI；AEC 无 UI | 后端 `AppConfig` 独立值，无共享默认数组；`install_config` 同步音频参数到录音器；`ui/main_window.rs` 通过 `config_version` 同步外部变更（ConfigUpdated），`ui/pages.rs` 降噪/AEC 设置即时 patch | 已修复
| F8 | `OverlayWindow.tsx:448-488, 636-668` 等 | 全预设失败时空结果列表；`confirmResult` 可双击重复；preset gen 重置不全；15s 转写超时 / 60s 锁定超时仅前端 | 后端：双击选择守卫（决策 9）、全部/部分失败保持选择面板并提供“重试”按钮（决策 11）、60s 锁定超时移入 Core（决策 7）；浮窗（`ui/floating.rs`）：波形/锁定控制/转写动画/渐进多预设列表/重试按钮/键盘 Tab↑↓ Enter Esc/15s 转写超时/本地提交防抖，`gen` 水位过滤过期事件 | 已修复 |
| F9 | `ModelsPage.tsx`、`LlmConnectionConfig` | 测试状态未重置；允许空 `default_model`；不校验 JSON；`new URL(endpoint)` 可能抛异常 | 后端 `test_llm_provider` 校验 endpoint/key/model 并规范化 endpoint；`LlmProvider.extra_body` / `reasoning_effort` 已接入请求；`ui/pages.rs` 实现 Models 页添加/编辑弹窗、连接测试与延迟显示、删除级联清理、预设引用徽章与外链跳转；`LlmConnectionConfig` 等价物避免 URL 解析 panic | 已修复
| F10 | `NotificationWindow` / `VocabularyLearningToast` | 多卡片全局键盘监听互相影响；计时器重复 dismiss；初始空挂载隐藏 | 后端发强类型 `VocabularyLearningSuggestion`；`ui/mod.rs` 收到事件调用 `Core::note_learning_suggestion(id, word)`；`ui/floating.rs::NotificationState` 渲染最多 3 张卡片（5s 倒计时/悬停暂停/Enter 添加/Esc 忽略/空列表自动隐藏，修复全局键盘监听互相影响与计时器重复 dismiss） | 已修复（需人工走查）
| F11 | `ResultPanelWindow.tsx` | 隐藏窗口 300ms 轮询；不 hydrate pending/error；Escape 处理中关闭；复制走后端 | `ui/floating.rs::ResultPanelState`：事件驱动（AssistantTurnPending/Complete/Error/Cleared）+ 打开时拉取 `get_conversation_state`；Markdown 渲染（egui_commonmark）、时间统计、拖拽标题栏、文本追问、复制最新/全部、粘贴（SendInput，目标窗口固定）、Esc 关闭并记历史（inserted=false）；无需 300ms 轮询 | 已实现 |
| F12a | `HistoryPage` / `utils/history.ts` | 历史仅存 WebView `localStorage`，清缓存即丢失；搜索缺失 | 已迁移到 `%APPDATA%\PushToTalk\history.json`（`ui/main_window.rs`，最多 50 条，加载/保存，完成与失败均记录，原子写入）；旧 localStorage 数据不迁移（记录为限制） | 已实现 |
| F12b | `AsrPage` 备用模型/回退逻辑 | 重新开启 fallback 强制重置 siliconflow；`custom:` 空名无效；无 fallback API Key 输入 | 核心 `AsrSelection` 支持 `fallback_provider` / `fallback_custom_asr_name`，自定义 ASR 走 `custom_asr_providers`（含 api_key）；`ui/pages.rs` 实现主/备提供商选择与凭据输入（修复旧添加自定义 ASR 丢弃表单、编辑取消残留空项等问题） | 已修复/已实现 |
| F12c | 其他 UI 杂项（保存竞态、NoticeCapsule 死代码、重复默认值、`navigator.clipboard` 无错误处理、Help 外链等） | 旧前端重复/死代码与默认值多处复制 | egui 重写不再有 React 多页面/多 Context/多默认副本；配置默认值唯一来源 `AppConfig::new()`；外链/剪贴板/错误展示由 `ui/` 统一实现 | N/A / 待 UI 实现 |

---

## 3. 用户确认的语义决策

| # | 决策 | 理由 / 实现状态 |
|---|---|---|
| 1 | **完全纯 Rust 重写**（egui/eframe，无 Tauri/WebView/React）；保持 `%APPDATA%\PushToTalk\config.json` schema 兼容（读取旧配置并执行迁移 1-9）；顺带修复重写中发现的缺陷 | 去除 WebView/IPC 复杂度和多窗口配置广播；迁移逻辑完整保留在 `config.rs::load_with_migration_from_path`；旧字段（含 `dashscope_api_key`、旧 `hotkey_config`、旧扁平 `llm_config`/`assistant_config` 等）已由回归测试覆盖；历史记录已落盘到 `history.json` |
| 2 | **结果选择关闭时始终自动插入主结果**（启用润色的当前激活预设结果；无 LLM 或润色失败则用 TNL 规范化/原文）；开启且候选 ≥2 时显示选择 UI；多预设存在失败行时在对应选项位置显示“重试”按钮；全部失败时保留选择面板（原文可选 + 失败行可重试），不自动插入 | 旧代码因 `items` 恒含原文而误判 `has_llm`、重开选择浮窗。新实现：`enable_result_selection && items.len()>1` 才选择；`handle_multi_preset_selection` 全失败分支保留 `SelectionContext` 并发 `PolishingFailed` 提示；`Core::retry_preset_result(index, name)` + `PresetProgress` 的 `processing/done/error` 更新；`ui/floating.rs` 在 `status=="error"` 的预设行渲染“重试” |
| 3 | `enable_result_selection` 与 `enable_live_transcript` **相互独立** | 移除旧 `effective_result_selection = enable_result_selection && enable_live_transcript`；实时字幕仅控制 `LiveTranscript` 事件与启动 Qwen 转发任务 |
| 4 | **统一插入**：听写、结果选择、AI 助手回复均使用 Win32 `SendInput` Unicode 注入（绝不覆盖剪贴板）；目标窗口固定为按下热键时保存的窗口（非当前前台）；若目标窗口失效/焦点恢复失败→**不向未知窗口键入**，改为复制到剪贴板并通知 | `TextInserter`/`insert_at_target`；`SelectionContext.target_hwnd`、`ConversationSession.target_hwnd`；`focus::hide_overlay_and_restore_focus` 失败返回 `None`；`copy_fallback` 发错误通知。剪贴板仅在助手“捕获选中文本”（Ctrl+C，带 text/image/empty 恢复守卫）与显式复制按钮使用 |
| 5 | **学习观察仅在文本成功插入后启动**；默认时长仍为 15 秒；同窗口新观察取消/中止旧任务，清理用 token 守卫避免旧任务删除新条目；被忽略的建议词本会话内记住（旧 `dismiss_learning_suggestion` 为空操作） | `app/dictation.rs`/`app/assistant.rs` 仅在 `inserted && restored Some(hwnd)` 时启动；`coordinator.rs` token + abort；`Core.learning_dismissed` 以 `Arc<Mutex<HashSet>>` 共享给观察任务；`ui/mod.rs::dispatch_event` 在收到 `VocabularyLearningSuggestion` 时调用 `Core::note_learning_suggestion(id, word)`；`ui/floating.rs::NotificationState` 显示卡片并支持添加/忽略（5s 倒计时，悬停暂停，Enter/Esc） |
| 6 | **空 ASR 结果视为失败**并尝试备用提供商；仍空/失败→报错（听写“未识别到有效语音”，助手同理）；音频跳过类错误（“录音过短或无声音”/“音频数据为空”/“没有录制到音频数据”）保持静默跳过（隐藏浮窗、取消状态、不入历史） | `app/asr.rs::ensure_non_empty`、`app/dictation.rs`（实时空结果→HTTP 备用→错误；`is_audio_skip_error` 静默）、`app/assistant.rs` 同策略 |
| 7 | **取消/热键语义**：取消按钮 / Esc / cancel 命令丢弃当前录音或处理中任务，中止捕获/WebSocket/pipeline 任务，阻止后续插入，完整复位 lock/toggle/mute/session/hotkey 状态；60 秒锁定录音超时在后端 Core 实现自动取消；toggle 第二次按 / 浮窗完成按钮 / F2（松手模式快捷键）第二次按 = **结束录音并转写**；F2 仍仅听写；旧日志“取消录音”措辞已纠正 | `Core::cancel_current`、`finish_locked_recording`、`stop_recording_internal`、60s `lock_timer_task`；`hotkey_service.rs` 日志已改为“结束录音并转写” |
| 8 | **代理**：所有网络请求（ASR、LLM、内置词库、更新器）遵循系统代理；移除 ASR/LLM HTTP 客户端的强制 `.no_proxy()` | `asr/utils.rs`、`openai_client.rs` 已移除 `.no_proxy()`；自定义 ASR、内置词库、更新器均使用默认/无 `.no_proxy()` 的客户端（reqwest 默认读取系统代理环境；WinINET 特定配置需真机验证） |
| 9 | **结果选择双击确认有守卫**（旧浮窗可能重复调用插入） | `select_transcription_result` 先校验空文本再在锁内置位 `SelectionContext.selected`，重复确认直接忽略；`ui/floating.rs` 另有本地 `is_submitting` 防抖 |
| 10 | **选择完成时发出 `transcription_complete`**（`inserted` 反映实际插入结果），使历史记录体现所选文本/预设；旧实现选择前就发且不更新 | 自动插入与选择完成均在插入后发 `TranscriptionComplete`（`app/dictation.rs`）；多预设全失败不再自动回退（见决策 11）；助手历史由 `emit_conversation_history` 在粘贴/忽略/覆盖旧会话时发出 |
| 11 | **多预设失败可重试**：部分/全部预设失败时，在结果选择列表对应选项位置显示“重试”按钮；全部失败仍保持选择面板（原文可选） | 后端 `Core::retry_preset_result(index, name)` 重跑对应预设并发出 `PresetProgress(processing → done/error)`；成功后更新 `SelectionContext.items`；UI 仅对 error 行显示重试按钮 |
| 12 | **`close_action = None` 当作最小化到托盘**；`Some("close")` 直接退出；不再弹旧 CloseConfirmDialog | 旧前端实际始终先 `hide_to_tray`，导致 `close_action` 几乎不生效；重写按配置显式执行（`ui/mod.rs`） |
| 13 | **API Key 保持明文保存在 `config.json`**（兼容旧配置与配置迁移） | 用户确认；进程内无 WebView/IPC 暴露面，错误提示经 `sanitize_error_text` 脱敏 |
| 14 | **自定义 ASR 的 `modes` / `sample_rate` / `response_format` 完整实现** | HTTP：按 `sample_rate` 对 WAV 线性重采样，按 `response_format` 解析 json/verbose_json/text/srt/vtt；Realtime：`asr/custom.rs` 新增 OpenAI-Realtime 协议 WebSocket 客户端（`session.update` + `input_audio_buffer.append/commit`，支持 `input_audio_transcription.*` / `response.*` 事件、认证头、实时字幕），`Core` 在 `modes` 含 Realtime 且启用实时模式时走自定义实时会话，失败回退 HTTP |

---

## 4. 仍需关注 / 未决问题 & 已知限制

### 4.1 需要真机/人工验证的部分

1. **GUI 交互验证**：已验证 `cargo build --bin push-to-talk` 成功；通过截屏 + Win32 输入自动化实际走查了主窗口 11 个页面布局、鼠标点击侧栏切换页面、全局热键 Ctrl+Win 唤起录音浮窗、F2 锁定录音浮窗（取消/完成按钮）与 Esc 取消隐藏，均正常。走查中发现并修复：egui 0.38 `Frame::show` 在 `horizontal_wrapped` 中不换行导致右侧面板/词条 chip 溢出（改为基于 `allocate_exact_size` 的 wrap-aware `pill/badge/kbd` + 词条手动换行）、内容区缺少左右留白、浮窗唤起时需延迟多帧 `Focus` 才能接收键盘操作。托盘菜单点击、助手结果面板与学习通知卡片、更新流程仍需人工走查。
2. **全局热键与文本注入**：`GetAsyncKeyState` 轮询 + `SendInput` Unicode 注入逻辑保持旧实现（含 ghost key/看门狗），需在真实目标应用（含管理员权限窗口）中回归；F2 快速连按与取消语义新增了 `start_task` abort 保护，建议重点测试。
3. **托盘**：`system::Tray` 在 eframe 主线程 `AppCreator` 内创建（tray-icon 依赖主线程消息循环）；若创建失败会记录警告并继续运行（无托盘），需验证托盘菜单勾选状态同步与隐藏窗口后浮窗仍可显示（依赖 `ViewportCommand::RequestPaintWhileHidden`）。
4. **更新器**：6 镜像、`latest.json` 解析、minisign 公钥验证（沿用旧 `tauri.conf.json` 公钥）、NSIS `/P /UPDATE /R /ARGS` 参数与 passive 安装体验需真机端到端验证；当前 crate 版本 `2.0.0` 高于上游 `1.7.1`，`check_for_update` 会返回无更新属预期（如需发布 2.x 需更新上游 latest.json 或指向自建仓库）。
5. **自定义 ASR 实时协议**：按 OpenAI Realtime 风格事件协议实现（`session.update` / `input_audio_buffer.append` / `input_audio_buffer.commit`，解析 `conversation.item.input_audio_transcription.completed/done`、`response.audio_transcript.done`、`response.done`、`error` 及简单 `text/transcript` JSON）；对接真实自定义网关前需确认其事件名与是否要求 `response.create`。
6. **学习建议通知**：`ui/mod.rs` 已接入 `note_learning_suggestion`，通知窗口卡片由 `floating.rs::NotificationState` 实现（添加/忽略/5s 倒计时/键盘快捷键），需实测多卡片堆叠与自动隐藏。
7. **代理**：reqwest 默认代理会读取环境变量/系统代理配置，但 Windows WinINET/IE 代理在部分环境下可能不被 reqwest 自动读取，需按真实网络环境确认。

### 4.2 已确认并保留的兼容/配置项

- **API Key 明文保存在 `config.json`**（用户确认保持兼容）。
- **保留但未生效的旧字段**：`assistant_config.enabled`（UI 明确“AI 助手无需开关”，按 LLM 配置是否有效启用）、`transcription_mode`、`hotkey_config`（仅迁移用，不序列化）、`enable_release_lock`（弃用）、`selected_result_preset_ids`（实际使用预设的 `selected_for_display`）。
- **配置归一化新行为**：`normalize()` 发现非法双热键时重置为默认双热键；`validate()` 拒绝非法热键、空预设、不存在的 `active_preset_id`、`model.is_some() && provider_id.is_none()`、空词条；保存前自动校验。
- **`test_api` 二进制未迁移**（Cargo 仅 `push-to-talk`）。
- **旧 WebView localStorage 历史不迁移**：旧历史仅存浏览器存储，新实现落盘 `%APPDATA%\PushToTalk\history.json`（原子写入，最多 50 条）。
- **关闭确认对话框** 不再提供：`close_action = None` 视为最小化到托盘（用户确认）。

### 4.3 已知限制 / 小问题

1. **助手统计口径**：听写按润色后最终文本计字数，助手按识别指令文本计字数且在 LLM 前记录；`total_recording_ms` 均在处理前取值。如需统一需再确认。
2. **UIA 超时线程无硬上限**：计数竞态已修复（WorkerGuard 唯一扣减 + 饱和减法 + 状态机），卡死的 UIA 线程在退出前仍占用 2-worker 配额。
3. **学习观察登记顺序**：`tokio::spawn` 后写入 `ACTIVE_OBSERVATIONS`；首轮读取前有 ≥500ms sleep，正常不触发残留（仍可优化为先登记）。
4. **Qwen 实时**：会话 Drop 已 abort 读写任务；接收事件仍有 90s 单次超时（`wait_for_result` 10s 先返回并 close）；`ConnectionPool` 仍为未复用实现；`has_result` 后立即返回未等 `response.done`。
5. **Doubao IME 词库未支持**：协议层未传个人词库；鉴权失败刷新仅匹配特定错误串。
6. **ASR 重试/竞速不对称**：Qwen HTTP 内部 3 次尝试、Doubao HTTP 无内部重试；仅 Qwen/Doubao + SenseVoice 并行竞速，其它 fallback 顺序执行。
7. **剪贴板**：文件列表等非文本/非图片剪贴板格式捕获后恢复为空（清空）；`ClipboardGuard` 已支持文本/图片恢复；`release_all_modifiers` 会释放所有物理按下的修饰键；`insert_text_with_context` 为遗留工具函数（生产插入统一 SendInput）。
8. **音频**：RNNoise 线性重采样无抗混叠、仅整帧处理（尾部不足 160 样本保持原样）；`AudioRecorder::stop_recording_with_diagnostics` 无 AEC 尾帧且 `processed_rms` 为降噪前；AEC/降噪状态在每次录音开始时重置。
9. **错误脱敏**：`sanitize_error_text` 仅匹配独立空白 token 的 `sk-` 前缀与超长 ASCII token（带标点紧邻的密钥可能漏网）。
10. **`NormalPipeline::process` 兼容封装**：`PipelineResult.inserted` 固定 `false`，生产编排（`app/dictation.rs`）不使用它；保留公共 API 仅作单结果工具封装。
11. **`sanitized_for_frontend`**：仍为完整克隆（含 API Key），但已无跨进程/WebView 暴露面。
12. **既有单测非 hermetic**：`clipboard_manager` 单测操作真实剪贴板，并行运行会相互干扰（建议 `--test-threads=1`）；`builtin_dictionary_updater` 部分单测触碰用户配置目录。另有 7 个 FFI `SpeexEchoState_` 非 FFI-safe 编译警告（旧代码遗留）。
13. **`AudioRecorder`/`StreamingRecorder` 硬件依赖**：未做自动化测试，只验证了编译与启动。
14. **旧 `src/`、`src-tauri/` 目录仍保留在当前分支**：重写内容位于 `native/`；待确认无回归后可删除旧工程并将 `native/` 提升到仓库根目录。

## 5. 新旧对照与构建测试

### 5.1 模块/功能映射

| 旧位置（`src-tauri/src` / `src`） | 新位置（`native/src`） | 备注 |
|---|---|---|
| `lib.rs` 命令/事件/生命周期 | `app/mod.rs`（Core）、`app/{dictation,assistant,dictionary,asr}.rs`、`events.rs`、`types.rs` | 强类型事件 `AppEvent` 取代 Tauri 事件 |
| Tauri `save_config`/`patch_config_fields`/`load_config` | `Core::{save_config, patch_config_fields, install_config, config_snapshot}` | 单一内存配置源 + 原子持久化 |
| `config.rs`（schema、迁移 1-9） | `config.rs`（+ `normalize`/`validate`/`load_with_migration_from_path`/`save_to_path`） | 旧 schema 兼容 |
| `hotkey_service.rs` | `hotkey_service.rs`（+ Core 回调/取消/60s 定时） | F2 语义纠正 |
| `audio_recorder.rs` / `streaming_recorder.rs` / `audio_utils.rs` / `aec/*` / `rnnoise_ffi.rs` | 同名模块 | 流式尾块/VAD/RNNoise 修复 |
| `audio_mute_manager.rs` | `audio_mute_manager.rs` | 会话 key 跟踪、禁用兜底恢复、异步 mute |
| `asr/*` | `asr/*`（新增 `asr/custom.rs`）+ `app/asr.rs` | 统一 HTTP 分发/自定义 ASR（HTTP+Realtime 全字段）/测试 |
| `llm_post_processor.rs` / `assistant_processor.rs` / `openai_client.rs` | 同名模块 | 哈希/客户端缓存/字符边界修复 |
| `pipeline/normal.rs` / `focus.rs` / `types.rs` | `pipeline/*` + `app/dictation.rs` 编排 | 副作用上移，管道纯文本变换 |
| `learning/*` | `learning/*` | token/abort 协调、conversation 级忽略集合 |
| `tnl/*` | `tnl/*` | 结构保持，含大量原有单测 |
| `text_inserter.rs` / `win32_input.rs` / `clipboard_manager.rs` / `uia_text_reader.rs` | 同名模块 | SendInput 统一插入、剪贴板守卫增强、UIA 计数修复 |
| `beep_player.rs` / `usage_stats.rs` / `builtin_dictionary_updater.rs` / `dictionary_utils.rs` | 同名模块 | 播放不截断、原子统计保存 |
| `src/App.tsx` 等 React 页面/组件 | `ui/{main_window,pages,floating,widgets,theme,markdown,mod}.rs` | 11 个页面 + 3 个独立原生浮窗 + 主窗口/历史/更新/设置 |
| 系统托盘/单实例/自启动/更新器（Tauri 插件 + JS） | `system.rs`、`updater.rs`、`ui/mod.rs` | 托盘/单实例/自启动/更新器/隐藏到托盘与浮窗生命周期均已实现 |
| `src/utils/history.ts`（localStorage） | `ui/main_window.rs` → `%APPDATA%\PushToTalk\history.json` | 最多 50 条，原子写入 |
| `src-tauri/src/test_api.rs` | 未迁移 | 已移除 |

### 5.2 构建与测试

工作目录：`d:\git\push-2-talk\native`（MSVC 工具链；`.cargo/config.toml` 已设置 `CMAKE_POLICY_VERSION_MINIMUM=3.5` 供 Opus 构建）

```powershell
# 编译检查（库 + 可执行文件 + 测试目标）
cargo check --lib --tests
cargo check --bin push-to-talk

# 内联单元测试（clipboard 测试操作真实剪贴板，建议单线程）
cargo test --lib -- --test-threads=1

# 重写回归集成测试（22 个用例）
cargo test --test rewrite_regression

# 构建/运行（Windows；需要 MSVC C 编译器 + CMake 以编译 vendor RNNoise / SpeexDSP / Opus）
cargo build --bin push-to-talk
cargo run --bin push-to-talk
```

- 外部编译依赖：`build.rs` 编译 `vendor/rnnoise` 与（Feature `aec`）`vendor/speexdsp`；默认开启 `doubao-ime` 需要 CMake + libopus；`windows` crate 仅 Windows 目标。`native/.cargo/config.toml` 设置了 `CMAKE_POLICY_VERSION_MINIMUM=3.5`（旧 opus CMakeLists 需要）。
- 已完成的验证结果：
  - `cargo check --lib` / `cargo check --bin push-to-talk`：通过（仅 `aec/ffi.rs` 非 FFI-safe 警告与 `asr/custom.rs` 少量未读赋值警告）。
  - `cargo test --lib -- --test-threads=1`：**222 passed, 0 failed**。
  - `cargo test --test rewrite_regression`：**22 passed, 0 failed**。
  - `cargo build --bin push-to-talk`：成功；`push-to-talk.exe --minimized` 运行 6 秒无 panic（日志显示旧配置/统计加载、降噪/静音/热键线程启动、内置词库拉取成功）。
- 回归测试文件：`native/tests/rewrite_regression.rs`（配置默认值/归一化/校验、持久化与清除语义、迁移、内置词典解析与运行时词表、自定义 ASR 提取、错误脱敏、热键校验、词典工具、endpoint/预设解析、`prepare_text` 异步路径）。
- 审计文档：`native/REWRITE_AUDIT.md`（本文件）。
