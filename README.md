<p align="center">
  <img src="desktop/assets/icons/icon.png" width="112" height="112" alt="PurePan Logo">
</p>

<h1 align="center">PurePan</h1>

<p align="center">轻量的百度网盘第三方桌面客户端，支持 Windows、macOS 和 Linux。</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache%202.0-blue.svg" alt="Apache 2.0"></a>
  <img src="https://img.shields.io/badge/Rust-1.95%2B-orange.svg" alt="Rust 1.95+">
  <img src="https://img.shields.io/badge/UI-GPUI%20%2B%20gpui--kit-blueviolet.svg" alt="GPUI + gpui-kit">
</p>

<p align="center">
  <strong><a href="https://github.com/d4go/purepan/releases/latest">下载最新版</a></strong> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="#功能一览">功能一览</a> ·
  <a href="#配置">配置</a> ·
  <a href="#从源码构建">从源码构建</a> ·
  <a href="CONTRIBUTING.md">贡献指南</a>
</p>

PurePan 专注于文件传输和备份。你可以批量下载整个文件夹，订阅经常更新的分享链接，或把本地目录加密后自动备份到网盘。

桌面端使用 Rust 和 GPUI 构建，界面与后端运行在同一进程中，无需单独启动服务，也不监听本地端口。

## 快速开始

从 [GitHub Releases](https://github.com/d4go/purepan/releases) 选择与你的系统和处理器匹配的安装包。

| 系统 | 文件名后缀 | 安装方式 |
|---|---|---|
| Windows x64 | `windows-x64-setup.exe` | 运行安装程序 |
| macOS · Apple Silicon | `macos-arm64.zip` | 解压后将 PurePan.app 拖入「应用程序」 |
| macOS · Intel | `macos-x64.zip` | 同上 |
| Linux x64 / ARM64 | `linux-x64.tar.gz` / `linux-arm64.tar.gz` | 进入解压后的目录，运行 `./usr/bin/purepan` |

首次打开 PurePan 时，用百度网盘 App 扫码并确认登录。**请保持手机端 App 在前台，直到桌面端提示登录成功。** PurePan 会保存会话，过期后会自动返回登录页。

也可以粘贴从浏览器开发者工具复制的完整 Cookie 登录。Cookie 包含账号凭据，请勿在截图、日志或 Issue 中公开。

## 功能一览

| 场景 | 功能 |
|---|---|
| 下载 | 多线程分片、断点续传、限速、批量下载文件夹、处理同名文件、自动刷新下载链接 |
| 上传 | 批量上传文件和文件夹、秒传、处理同名文件、显示进度和预计剩余时间 |
| 分享转存 | 支持带提取码的链接，转存后可自动下载到本地 |
| 分享同步 | 订阅分享链接，定时比较文件列表，只同步有变化的文件 |
| 离线下载 | 由百度服务器将 HTTP、Magnet 或 ED2K 资源下载到网盘，完成后可自动下载到本地 |
| 自动备份 | 支持本地到云端、云端到本地两个方向，结合文件监听和定时检查 |
| 客户端加密 | 使用 AES-256-GCM 加密，下载时自动解密。启用前请阅读[密钥备份说明](#密钥与文件名映射备份) |
| 在线预览 | 直接查看不超过 2 MB 的文本、Markdown、JSON 和代码文件，支持语法高亮与复制 |
| 影音播放 | 流式播放视频和音乐，支持拖动进度、倍速、音量调节、视频全屏和字幕 |
| 多账号与任务管理 | 各账号独立保存会话和任务队列，按会员等级分配线程，可批量暂停、继续和重试 |
| 网络代理 | 支持 HTTP 和 SOCKS5 代理、身份认证、连通性测试及故障自动回退 |

<details>
<summary>查看支持的影音格式与字幕</summary>

- 视频封装格式包括 MP4、MOV 和 MKV，视频编码支持 H.264、HEVC、VP9 和 AV1。
- 音乐播放器支持 MP3、FLAC、AAC、WAV、Ogg Vorbis、Opus 和 M4A 等格式，支持后台流式缓存。
- 视频音轨支持 AAC、MP3、MP2、FLAC、Vorbis、Opus、AC3、EAC3、DTS、TrueHD、ALAC 和 PCM。
- 支持内嵌字幕和同目录下的 SRT、ASS、SSA、VTT 外挂字幕。可用快捷键或双击切换全屏。

</details>

## 配置

### 数据目录

- **debug**：`desktop/`（配置在 `desktop/config/app.toml`）
- **release**：系统数据目录下的 `com.d4go.PurePan`
- 可用 `PUREPAN_DATA_DIR` 覆盖

### 下载设置

配置文件为 `config/app.toml`（桌面端开发环境位于 `desktop/config/app.toml`）：

```toml
[download]
download_dir = "downloads"
max_global_threads = 10
max_concurrent_tasks = 2
chunk_size_mb = 10
max_retries = 3
```

| 参数 | 说明 |
|---|---|
| `max_global_threads` | 所有下载任务共享的并发分片数 |
| `max_concurrent_tasks` | 最大同时下载文件数 |
| `chunk_size_mb` | 单个分片大小（MB） |
| `max_retries` | 失败重试次数 |

**线程数怎么设**：普通用户建议 `max_global_threads = 1`、`max_concurrent_tasks = 1`；SVIP 建议 10–20。调大线程数只会在短时间内提速，且极易触发限速，导致账号在各客户端长时间接近 0 速。

`[server]` 段仅在独立后端模式下生效，桌面端不监听端口。

### 密钥与文件名映射备份

启用客户端加密后，请将以下两个文件备份到安全的位置。**丢失所有密钥副本将无法解密文件**，丢失映射表则可能无法恢复原始文件名。

- `config/encryption.json`：加密密钥（建议同时用界面的「导出密钥」备份）
- `config/baidu-pcs.db`：加密文件与原始文件名的映射表

数据目录中的 `accounts.json`、`session.json` 含百度账号凭据，已在 `.gitignore` 中忽略，请勿提交。

---

## 独立解密工具

独立的命令行解密工具，无需主程序即可解密 `.dat` 文件。

```bash
# 批量：按映射文件恢复原始目录结构（加 --mirror 则镜像输入目录结构）
decrypt-cli decrypt --key-file encryption.json --map mapping.json \
  --in-dir ./encrypted --out-dir ./decrypted

# 单文件：自动尝试所有密钥（可用 --key-version N 指定版本）
decrypt-cli decrypt --key-file encryption.json --in file.dat --out file.txt
```

构建：`cargo build --release -p decrypt-cli`。支持 AES-256-GCM 与 ChaCha20-Poly1305。

---

## 从源码构建

安装 Rust stable 1.95 或更高版本，并按平台准备构建环境。

- **macOS** 需要 Xcode Command Line Tools。
- **Windows** 需要 VS 2022 C++ 生成工具和 CMake。
- **Linux** 需要 Vulkan 驱动。Debian / Ubuntu 可用以下命令安装依赖。

```bash
sudo apt install libfontconfig-dev libwayland-dev libxkbcommon-x11-dev \
  libx11-xcb-dev libssl-dev libzstd-dev libvulkan1 libasound2-dev pkg-config
```

在仓库根目录运行以下命令。

```bash
cargo run -p purepan-desktop             # 开发运行
cargo build --release -p purepan-desktop # 构建发布版本
```

发布版本位于 `target/release/purepan`（Windows 为 `purepan.exe`），无需 Node.js 或浏览器运行时。

<details>
<summary><b>🖥️ 独立后端模式（可选）</b>（点击展开）</summary>

```bash
cargo run -p purepan-backend    # HTTP API + WebSocket 实时推送
```

若需要保护 API 访问，在工作目录的 `config/app.toml` 中配置：

```toml
[web_auth]
enabled = false
mode = "none"    # none | password | totp | password_totp
```

启用 `totp` / `password_totp` 后，通过 `/api/v1/web-auth` 完成密码设置、TOTP 绑定与恢复码生成（恢复码一次性使用）。配置错误导致无法访问时，把 `enabled` 改回 `false` 并重启后端即可。

</details>

<details>
<summary><b>📁 项目结构</b>（点击展开）</summary>

```
purepan/
├── backend/          # 后端核心库 + 独立 HTTP/WebSocket 服务
│   └── src/          # auth / netdisk / downloader / uploader / transfer /
│                     # share_sync / autobackup / encryption / persistence / server
├── desktop/          # GPUI 桌面端（二进制 purepan）
│   └── src/          # api / views / components / state / shell
├── decrypt-cli/      # 独立解密 CLI
├── config/           # 配置模板
├── scripts/ tests/   # 诊断脚本与集成/性能测试
└── Cargo.toml        # workspace 定义
```

</details>

---

## 🧪 测试

```bash
cargo test --workspace
./tests/integration_test.sh
./tests/performance_test.sh
```

---

## 🗺️ 路线图

- [ ] 下载/上传 SSD 缓冲区（面向 NAS 用户：减少 HDD 活跃时间、让硬盘更多休眠；仅网速 > 磁盘速度时提升传输效率）

---

## 贡献

提交前请阅读[贡献指南](CONTRIBUTING.md)。

1. Fork 本仓库，创建特性分支
2. 提交信息遵循 [Conventional Commits](https://www.conventionalcommits.org/)（`feat`/`fix`/`docs`/`chore` 等），CI 会校验 PR 标题与每个 commit
3. 开启 Pull Request

代码风格：`cargo fmt` + `cargo clippy`；GPUI / gpui-kit 的改动需在真实窗口中验证交互。

---

## 📄 许可证与免责声明

本项目采用 [Apache License 2.0](LICENSE) 许可证。仅供学习和研究使用，请勿用于商业用途；使用本工具产生的任何问题与本项目无关。

---

## 🙏 致谢

- [komorebiCarry/BaiduPCS-Rust](https://github.com/komorebiCarry/BaiduPCS-Rust)
- [qjfoidnh/BaiduPCS-Go](https://github.com/qjfoidnh/BaiduPCS-Go)
- [GangZhuo/BaiduPCS](https://github.com/GangZhuo/BaiduPCS)
- [Rust](https://www.rust-lang.org/) • [GPUI](https://gpui.rs/) • [gpui-kit](https://gpui-kit.com/)

<div align="center">

**⭐ 如果这个项目对你有帮助，请给一个 Star！**

</div>
