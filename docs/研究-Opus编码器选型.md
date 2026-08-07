# Opus 编码器选型研究:opus-rs vs opus2

> 日期:2026-08-07
> 状态:基准实测完成
> 相关:`research-实时流式编码.md`、`设计-架构与可扩展性.md`(Encoder 抽象)

## 1. 背景

实时流式编码研究与「可插拔 Encoder」设计都假设代码里只有一个编码器(opus2)。
本报告用同一份录音实测替换候选 `opus-rs`,从**速度、体积、质量、可播放性、体积**五个维度
对比,为 `Encoder` 抽象层的默认实现选型提供数据。

## 2. 测试方法

- 测试工程:`temp/opus-bench`(不入 git)。
- 输入 WAV:`recordings/recording-20260807-142034.wav`,48kHz / 双声道 / 16bit,
  时长 149.8s,共 28,755,500 字节(27.4 MB)。Opus 原生 48 kHz,无需重采样。
- 两种编码器均手动打 Ogg-Opus(OpusHead + OpusTags + 数据页 + EOS 页),
  同一套 `ogg_page_packets` / `ogg_crc_table` 封装逻辑。
- 参数对齐:48 kHz 立体声、`Application::Audio`、**64 kbps**。
- 质量验证:用 ffmpeg 解码与原 WAV 前 5s 对比,取 mean abs diff(逐 byte)。
- 速度:release 构建,对整段 149.8s 编码计时,换算成 ×实时。
- 二进制体积:各自 build `--release`(opt-level=z, lto=fat, strip, panic=abort),
  用 feature 隔离,只链接一个编码器。
- 可播放性:`ffmpeg -v warning -xerror`(严格模式,任何错误即失败)加载解码。

## 3. 实测结果

| 维度 | opus2 (libopus) | opus-rs (Rust 重写) | 胜出者 | 备注 |
|------|----------------|--------------------|--------|------|
| 输出大小 | 1.22 MB | 1.21 MB | ≈ | 压缩比 23.5x vs 23.7x |
| 编码速度 | 7.3× 实时 (3.76s) | **37.9×** 实时 (0.72s) | **opus-rs** | 快 ~5 倍 |
| 解码质量 (mean abs diff) | **43** | 119 | **opus2** | 同 64kbps,质量差 ~3x |
| 可解码性 | ✓ ffmpeg -xerror 通过 | ✓ ffmpeg -xerror 通过 | ≈ | 均为有效标准 Ogg-Opus |
| 二进制体积 | 710 KB | **459 KB** | **opus-rs** | 小 39% |
| 预设/复杂度参数 | 有 (Bitrate/complexity) | 有 (bitrate_bps/complexity) | ≈ | |
| lookahead / preskip | 暴露 GetLookahead | **不暴露** | opus2 | 见 §5 |

> 速度与二进制为 release 单编码器构建实测;质量 mean abs diff 越低越好。

## 4. 讨论

### 4.1 为什么 opus-rs 更快、更小

- opus-rs 是纯 Rust RFC 6716 重实现,无 ffmpeg 之外依赖,二进制不捆绑 C 库,
  体积自然小(libopus + CC/sys 占大头)。
- 纯 Rust 易于 LTO 内联,单编码器构建时核小,故包小、启动快。

### 4.2 为什么 opus-rs 质量更差

同一 64 kbps、同差分 48 kHz 立体声下,opus-rs 的 mean abs diff(119)约为
opus2(43)的 3 倍。Opus 编码(心理声学、band allocation、MDCT/量化)经过多年
libopus 算法调优,纯 Rust 重写到同等质量需要投入相当多的算法细节,通常难以
直接追平。若只做「录音存档」这类对绝对音质不敏感的场景,差距可接受;
若追求与原声一致,opus2 更稳。

> 注:opus-rs 其实还有一个上游性能 fork `rusty-opus`(也是 Rust 官方团队),
> 以优化速度著称,但质量问题没有单独变好,研究价值不高。

### 4.3 preskip / lookahead 差异

- libopus 在编码开始时给出 lookahead 采样数,应写入 OpusHead 的 `preskip`,
  播放器据此跳过前 ~6.5ms 的预读延迟,保证起始对齐。
- opus-rs 不暴露 lookahead,只能写 `preskip=0`。实测两个文件经 ffmpeg 检查
  起始对齐、时长、EOS 都合规,长短差异在可忽略量级(149.760 vs 149.773s),
  区别主要是**严格播放器(如某些浏览器/硬件)可能在第一条音频页日志警告**,
  且开头可能多出一小段编码势崽。对录音场景(human-speech,非秒级同步)
  影响可忽略。

## 5. 结论与建议

对于 `record_rs`(录音 → 编码 → 存盘,对实时性要求高,对起始对齐不敏感):

| 候选 | 适用 | 取舍 |
|---|---|---|
| **opus2 (libopus)** | 默认首选 | 质量最稳、preskip 正确;包略大 |
| **opus-rs** | 需要更小、更快的路径 | 速度快 5x、体积小 39%,但质量差 ~3x、无 preskip |

**推荐**:默认保持 opus2;若未来要做「极致小体积 / 快速打包/嵌入式」,可作为可选
编码器接入 Encoder 抽象(两者 API 均支持按帧 encode,接入成本极低)。本测试
同时验证了:无论选哪种,手写 Ogg-Opus 封装都是可播放、标准兼容的。

## 6. 如何复现

```powershell
cd temp/opus-bench
$env:RUSTFLAGS=""   # 覆盖父目录 .cargo crt-static
cargo run --release -- "recordings\recording-20260807-142034.wav" .
```

产物:`bench-opus2.opus`、`bench-opusrs.opus`;验证:
```powershell
ffprobe -v error -show_entries format=duration -show_entries stream=codec_name,channels bench-opusrs.opus
```