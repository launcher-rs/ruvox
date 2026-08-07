# record_rs

基于 **rgpui** + **rgpui-component** 的 Windows 系统音频回环（loopback）录制工具。

## 功能

- 录制系统输出音频（通过 cpal 回环输入捕获）
- 支持选择单个输出设备或一键录制所有设备
- 实时电平表（随声音上下起伏）、录制时长与峰值显示
- 录音结果同时保存为 `.wav` 与 `.opus`（Ogg-Opus，libopus 编码）
- 录音过程中每 1 秒自动刷盘并修正 WAV 文件头，异常退出也不会丢失数据
- 停止后文件立即解锁，可直接播放

## 使用

```bash
cargo run
```

界面操作：

1. 在左侧设备列表选择要录制的输出设备（或打开「Record all devices」录制全部）
2. 点击「开始」开始录制，绿色电平表会随系统声音上下摆动
3. 点击「停止」结束录制，结果出现在下方「Recordings」列表中
4. 点击「Open folder」打开保存目录

录音文件默认保存在当前目录下的 `recordings/` 目录。

## 项目结构

```
src/
├── main.rs    # GPUI 界面：设备选择、录制控制、电平表、结果列表
└── audio.rs   # 音频逻辑：cpal 回环捕获、WAV 写入、WAV→Opus 转换
```

## 技术要点

- **回环录制**：通过 cpal 以输入流形式打开输出设备，捕获系统正在播放的声音
- **WAV 写入**：手写 RIFF 头，`flush()` 周期性修正文件大小字段，保证崩溃安全
- **Opus 编码**：把任意采样格式转 16-bit PCM，重采样到 48 kHz 后按 20 ms 帧编码，
  手写 Ogg 页封装（含 CRC）
- **实时电平表**：音频回调线程用原子变量累计峰值，界面线程读取并清零，
  再经感知曲线放大低/中音量，让电平表摆动明显
- **Ctrl+C 安全**：Windows 控制台处理器在进程退出前把已打开 WAV 刷到磁盘

## 依赖

- `rgpui` / `rgpui-component` / `rgpui-tokio` — GPUI 界面与组件库
- `cpal` — 音频设备访问与流处理
- `opus2`（bundled）— Opus 编码，自带编译 libopus
- `windows-sys` — Windows 控制台 Ctrl+C 处理
