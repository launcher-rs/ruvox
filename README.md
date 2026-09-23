# Ruvox · 拾声

<img src="assets/logo.png" width="128" alt="Ruvox logo" />

> **Ruvox（拾声）是一款基于 Rust 与 rgpui 构建的轻量级 Windows 录音工具，用于快速拾取系统正在播放的声音。**
>
> **Ruvox — A lightweight recording tool built with Rust and rgpui.**

## 名字含义

**拾声 = 拾取 + 声音**

- **拾**：拾取、收集、留存。从声卡输出中拾取一段声音。
- **声**：声音、所闻之声。系统正在播放的音频、会议、音乐、一瞬间的声音内容。

英文名 **Ruvox = Ru + Vox**：

- **Ru**：家族统一品牌前缀（与 Rupix 的 `Ru` 相同）。
- **Vox**：拉丁语 *vox*，声音、嗓音；现代产品命名中常用来表达 Voice / Audio / Sound。

> **以波形承载声音，以拾取留住所闻。**
>
> **听到 → 录制 → 留存**

与 **Rupix / 拾景**（拾取所见）对应：

> 拾景 —— 拾取所见
> 拾声 —— 拾取所闻

## 功能特性

- [x] 系统音频回环录制（通过 cpal 以输入流形式打开输出设备）
- [x] 单设备录制或一键录制全部设备（输出回环 + 麦克风等输入直采）
- [x] 左侧竖 tab 布局：录制 / 设置 / 历史记录，底部全局消息条
- [x] 每次录制一个会话文件夹（分轨按设备命名归档，多设备时自动混一轨 `mix`，开箱即用）
- [x] 文件名纯 ASCII（`序号-output/input-设备标识` + `mix`），中文只出现在界面与历史里
- [x] 输出格式可选 WAV / Opus（FLAC 计划中）
- [x] 实时电平表（随声音上下起伏）、录制时长与峰值显示
- [x] 录音过程周期性刷盘并修正 WAV 文件头，异常退出不丢数据
- [x] 停止后文件立即解锁，可直接播放；录制历史持久化，可回看
- [x] 托盘常驻（关闭窗口隐藏到托盘，左键 / 双击唤回；仅托盘菜单「退出」真正退出）
- [x] 单实例防护（二次启动唤起已有窗口，不重复录制）
- [x] 麦克风 / 输入设备采集（输出回环录不到外部声音时，选“输入”设备或打开“录制所有设备”）
- [ ] 输入 + 回环混音到单个文件
- [ ] 傻瓜模式（一键录制默认设备，见 `docs/设计-双界面UI.md`）

## 技术栈

```text
Rust + rgpui + rgpui-platform
```

| 依赖             | 用途                                  |
| ---------------- | ------------------------------------- |
| `rgpui`          | UI 渲染与交互框架                     |
| `rgpui-platform` | 跨平台窗口 / 事件支持                 |
| `cpal`           | 音频设备访问与回环流处理              |
| `opus2` / `opus-rs` | Opus 编码后端二选一（libopus / 纯 Rust） |
| `windows-sys`    | 单实例互斥锁、时区、控制台 Ctrl+C 处理 |
| `embed-resource` | Windows exe 图标嵌入（构建依赖）       |
| `serde` / `serde_json` | 设置与录制历史持久化             |

Rust 版本要求：见 `Cargo.toml` 中 `edition = "2024"`，建议使用最新 stable 工具链。

编码器后端二选一（`cargo build --features`）：

- `backend-opus-rs`（默认）：纯 Rust 实现，速度快、体积小
- `backend-opus2`：libopus C 实现（bundled），音质最稳、preskip 正确

## 项目结构

```text
ruvox/
├── assets/              应用图标与托盘图标（logo.png / app.ico / tray_idle.png / tray_recording.png）
├── build.rs             Windows exe 图标嵌入
├── src/
│   ├── main.rs          程序入口（单实例守卫、托盘、主窗口）
│   ├── single_instance.rs  单实例互斥锁 + 二次启动唤起
│   ├── ui/
│   │   ├── app.rs       主界面：设备选择、录制控制、电平表、结果列表
│   │   └── tray.rs      托盘扩展（计划）
│   └── audio/
│       ├── device.rs    设备枚举、录音/配置目录（含 record_rs 旧配置迁移）
│       ├── pipeline.rs  录制流程编排
│       ├── capture/     cpal 回环捕获
│       ├── encode/      WAV 写入与 WAV→Opus 转换
│       ├── resample.rs  重采样到 48 kHz
│       ├── history.rs   录制历史持久化
│       └── config.rs    输出格式与用户设置持久化
├── Cargo.toml           包配置与依赖（含 release 优化）
├── README.md            项目说明（本文件）
├── AGENTS.md            AI 协作与代码规范说明
└── docs/                设计与研究文档（架构、双界面 UI、Opus 选型）
```

录音文件默认保存在当前目录下的 `recordings/`，每次录制一个 `recording-时间戳/` 会话文件夹：
分轨按 `序号-output/input-设备标识` 存放（如 `00-output-Realtek(R)-Audio.wav`），多设备时另有 `mix.{wav,opus}` 成品；
设置与历史存于 `%APPDATA%\ruvox\`
（曾用名 `record_rs` 时期的旧配置首次启动自动迁移）。

## 快速开始

```bash
# ruvox 目录下执行
cargo run              # 本地运行

# 构建 release（已配 opt-level="z" / fat LTO / strip，体积最小）
cargo build --release

# 使用 libopus 后端构建
cargo build --release --no-default-features --features backend-opus2

# 代码检查（提交前必须通过）
cargo fmt --check
cargo clippy -- -D warnings
cargo test
```

界面操作：

界面操作（左侧竖 tab）：

- 录制页：在设备列表选择要录制的设备（“输出”录系统声音，“输入”录麦克风等外部声音；或打开「录制所有设备」全部录制），点击「开始录音」/「停止录音」
- 设置页：输出格式（WAV / Opus）、保存目录、是否自动合成混音轨
- 历史记录页：分轨与 `mix` 成品列表，点击记录直接打开文件；「清空历史」只移除记录、不删除音频文件

## 贡献

欢迎提交 Issue 与 PR。提交代码前请阅读 `AGENTS.md`。

## License

Apache-2.0，见 `LICENSE-APACHE`。
