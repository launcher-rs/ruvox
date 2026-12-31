# 发版与检查更新

本文面向维护者，说明 Ruvox 的本地检查、GitHub Release 约定，以及应用内「检查更新」如何与之配合。
用户安装 / 使用说明见仓库根目录的 [README](../README.md)。

## 1. 本地检查（提交前）

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

## 2. 版本与 tag 约定

- `Cargo.toml` 的 `version` 与推送的 tag 必须一致，格式为 `vMAJOR.MINOR.PATCH`
  （如 `v0.3.0`）。应用内检查更新会直接解析 `Cargo.toml` 的版本和 Release 的 `tag_name`
  做三元组比较，tag 不带 `v` 前缀也可识别，但不要使用 `v1.2` 这类不完整格式。
- 发正式版时打 tag 并推送：

```bash
git tag v0.3.0
git push origin v0.3.0
```

- 推送 `v*` tag 会触发 `.github/workflows/release.yml`：校验 tag 与 `Cargo.toml` 版本一致后，
  自动创建 **正式 Release**（不勾 `draft` / `prerelease`）并上传 `ruvox-windows-x86_64.zip`
  （内含 `ruvox.exe`、`README.md`、`LICENSE-APACHE`），无需手工建 Release 或传附件。
  只有正式 Release 会被 `/releases/latest` 返回，从而被应用内更新检查识别。

## 2.1 GitHub Actions 工作流

目前仅支持 Windows，三个工作流均跑在 `windows-latest`：

| 工作流 | 触发方式 | 作用 |
| --- | --- | --- |
| `ci.yml` | push `main` / PR / 手动 | `fmt`、`clippy`、`build --release`、`--version`/`--help` 冒烟、单测 |
| `release.yml` | push `v*` tag | 版本校验 + 正式 Release + 上传 `ruvox-windows-x86_64.zip` |
| `verify.yml` | 手动 | 发版前全量校验并产出 Actions artifacts（保留 7 天），不发布 Release |

冒烟依赖 `ruvox --version` / `--help` 立即打印版本或用法并退出，不会占用单实例锁或启动界面。

## 3. 应用内检查更新机制

入口：设置页「关于」Tab 的「检查更新」按钮，以及托盘右键菜单「检查更新」；
网络请求在后台线程执行，不阻塞 UI 与录音。

实现位于 `src/updater.rs`，复用 Windows 自带 WinHTTP，不引入第三方 HTTP 依赖：

1. 请求 `https://api.github.com/repos/launcher-rs/ruvox/releases/latest`，
   连接 / 发送 / 接收超时各 5 秒，响应体上限 256 KB；
2. 解析 `tag_name`、`html_url`、`body`，跳过 `draft` / `prerelease`；
3. 与 `env!("CARGO_PKG_VERSION")` 比较：
   - 有新版本：界面显示版本号与发布说明摘要，提供「前往下载」打开发布页；
   - 已是最新：提示「当前已是最新版本」；
   - HTTP 404（尚未开源 / 无 Release）：提示「仓库暂无正式 Release」；
   - HTTP 403（GitHub 未认证 API 限流）：给出「稍后重试或前往仓库 Releases 页查看」；
   - 其他网络 / 解析错误：写诊断日志并在状态栏提示原因。
4. 当前只做「检查 + 提示 + 打开发布页」，不自动替换运行中的 exe；
   用户下载新版覆盖安装后，开机启动登记会在下次开启时按新 exe 路径自愈。

## 4. 发布检查清单

1. 更新 `Cargo.toml` 的 `version`（同步 `Cargo.lock`）；
2. 在 `CHANGELOG.md` 补上本次版本条目与日期；
3. 推送 `main`，确认本地检查全部通过；
4. 打与版本号一致的 tag 并推送，等待 `release.yml` 自动创建正式 Release 并上传 Windows zip；
5. 下载产物冒烟：启动 → 录制一次 → 停止 → 打开「关于」页检查更新，确认能识别新版本。
