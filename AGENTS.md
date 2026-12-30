# AGENTS.md — Ruvox · 拾声 AI 协作规范

本文件面向所有参与本项目的人类与 AI 协作者（Codex / Muse / opencode 等）。
凡修改本仓库代码，必须遵守以下规范。
与 Rupix（`rupix/AGENTS.md`）保持同结构、同风格，两项目构成 `Ru*` 产品家族：

```text
Ru*
├── Rupix / 拾景   拾取所见（截图）
└── Ruvox / 拾声   拾取所闻（录音）
```

## 1. 项目简介

- 项目名：**Ruvox（拾声）**
- 定位：基于 **Rust + rgpui** 的轻量级 Windows 录音工具（系统音频回环录制）。
- 理念：**听到 → 录制 → 留存**，从声卡输出中拾取所闻之声。
- 技术栈：`rgpui`（UI 渲染与交互）+ `rgpui-platform`（跨平台窗口 / 事件）+ `cpal`（音频捕获）。
- 入口：`src/main.rs`；包配置：`Cargo.toml`（`edition = "2024"`，包名 `ruvox`）。
- 曾用名 `record_rs`：残留引用视作待清理项，见 §7。

## 2. 构建 / 检查命令

所有命令均在 `ruvox/` 目录下执行：

```bash
cargo run              # 本地运行
cargo build --release  # 发布构建（体积最小档）
cargo build --release --no-default-features --features backend-opus2  # libopus 后端
cargo fmt --check      # 格式检查（提交前必须通过）
cargo clippy -- -D warnings  # lint 检查（提交前必须通过）
cargo test             # 运行测试（如有）
```

- 不要升级 `rgpui` 大版本，除非用户明确要求。
- 新增第三方依赖前，先说明理由，优先使用标准库与 rgpui 内建能力。
- 编码器后端二选一（`backend-opus2` / `backend-opus-rs`），默认 `backend-opus-rs`；切换后端需完整跑一遍 `cargo test`。

## 3. 代码风格

- 使用 `cargo fmt` 默认风格，4 空格缩进。
- 文件 / 模块按功能划分：`main.rs`（入口、自定义标题栏窗口选项、托盘、单实例接线）/ `single_instance.rs`（命名互斥锁防多开 + 唤起）/ `autostart.rs`（开机启动注册表登记，对齐 Rupix）/ `log.rs`（诊断日志，写入 `%APPDATA%\ruvox\ruvox.log`）/ `updater.rs`（GitHub Releases 更新检查，走 WinHTTP 零新增依赖）/ `ui/app.rs`（傻瓜 / 高级双界面状态机与渲染、自定义 TitleBar、rgpui-render 矢量声波条，含「关于」Tab）/ `ui/tray.rs`（托盘图标、提示、右键菜单与开始/停止录制）/ `audio/device.rs`（设备枚举、录音/配置目录）/ `audio/pipeline.rs`（录制流程编排、Goertzel 24 频段实时频谱）/ `audio/mix.rs`（多设备分轨混音）/ `audio/capture/`（回环捕获）/ `audio/encode/`（WAV 写入与 Opus 转换）/ `audio/resample.rs`（重采样）/ `audio/history.rs`（历史持久化）/ `audio/config.rs`（格式与设置持久化）/ `audio/player.rs`（内置录音回放）。新增模块同步更新此行。
- 公开 API 必须有文档注释，内部复杂逻辑必须有行内注释。
- 错误处理优先返回 `Result<_, String>` 或自定义错误，禁止在库逻辑中直接 `unwrap()` / `expect()`（示例与测试代码除外）。
- UI 文案默认中文，措辞与 `README.md` 操作说明保持一致。

## 4. 中文注释规范（强制）

> **本项目要求：所有新增与修改的 Rust 代码，必须添加中文注释。**

### 4.1 强制要求

1. **模块级**：每个文件顶部必须有 `//!` 中文模块注释，说明该模块的职责。
2. **公开项**：每个 `pub struct / pub enum / pub fn / pub trait / pub mod` 必须有 `///` 中文文档注释，说明用途、参数、返回值。
3. **复杂逻辑**：关键算法、平台相关分支（Windows / macOS / Linux）、rgpui 生命周期回调，必须用 `//` 中文行内注释解释“为什么这么做”。
4. **注释语言**：一律使用简体中文。专有名词（Loopback、Clipboard、rgpui、View 等）可保留英文原词，但解释部分用中文。

### 4.2 检查清单（提交前自查）

- [ ] 新文件有 `//!` 中文模块注释？
- [ ] 新增 `pub` 项有 `///` 中文文档注释？
- [ ] 平台分支 / 回调 / 算法关键步骤有中文行内注释？
- [ ] `cargo fmt --check` 与 `cargo clippy` 通过？

未满足以上要求时，视为未完成，禁止声称“已完成”。

## 5. 提交规范

- 提交信息使用中文简述，格式：`<类型>: <简述>`，类型可选 `feat / fix / docs / refactor / chore`。
- 示例：`feat: 实现单设备回环录制`、`docs: 补充拾声命名说明`。
- 一次提交只做一件事，保持 diff 最小化。

## 6. AI 协作注意事项

- 修改前先 `Read` 相关文件，禁止凭空编造 API；对不确定的 rgpui / cpal API，先查阅本地依赖源码或文档再下结论。
- 优先编辑已有文件，禁止随意新增文件；新增模块需同步更新本文件 §3 中的模块划分说明。
- 回答用户时使用简体中文，简洁直接，引用代码时标注 `文件路径:行号`。

## 7. 家族一致性（Rupix 对齐）

- 品牌呈现统一用 `Ruvox · 拾声`（窗口标题、托盘提示、README 首行），对标 `Rupix · 拾景`。
- 资源布局对标 Rupix：`assets/logo.png`（展示用）/ `assets/app.ico`（exe 图标）/ `assets/ruvox.rc`（资源脚本）/ `build.rs`（`embed-resource` 嵌入）。
- 用户可见标识统一为 `ruvox`：二进制名、单实例互斥锁（`Local\ruvox_*`）、配置目录（`%APPDATA%\ruvox`）、Ogg-Opus vendor 字段。
- 例外需保留差异并注明原因：`tray_idle.png` / `tray_recording.png` 双托盘图标（录制状态切换必需，Rupix 只有单图标）；`recordings/` 默认录音目录（行为变更需单独评审，不随改名顺手改）；旧 `%APPDATA%\record_rs\` 只做一次性只读迁移，不删除。
