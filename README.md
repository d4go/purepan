# PurePan

<div align="center">

![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)
![Rust](https://img.shields.io/badge/Rust-1.95%2B-orange.svg)
![GPUI](https://img.shields.io/badge/UI-GPUI%20%2B%20gpui--kit-blueviolet.svg)

基于 Rust + GPUI 的百度网盘第三方桌面客户端

[下载](https://github.com/d4go/purepan/releases) • [功能](#-功能) • [快速开始](#-快速开始) • [配置](#️-配置) • [贡献](#-贡献)

</div>

---

## 🎯 项目初衷

官方百度网盘客户端越来越臃肿：往里塞模型、塞一堆用不上的功能，后台常驻就能吃掉 1GB 以上内存 

So Baidu, F**K You!🖕。

PurePan 只做网盘该做的事：下载、上传、转存、备份，不塞任何多余的东西。

| | 官方客户端 | PurePan |
|---|---|---|
| 空闲内存 | 1GB+ | 50–100MB |
| 下载时内存 |   1GB+ | 100–200MB |

> 数值随平台、网络与任务规模变化，仅供参考。

---

## ✨ 功能

- **下载**：多线程分片、断点续传、限速、文件夹/批量下载、冲突策略、CDN 链接自动刷新
- **上传**：文件/文件夹/批量上传、秒传、冲突策略、进度与 ETA
- **转存**：分享链接转存（支持提取码），可转存后自动下载
- **分享同步**：订阅分享链接，定时对比快照，只同步变动文件
- **离线下载**：HTTP / magnet / ed2k，由百度服务器代下到网盘，完成后可自动下载到本地
- **自动备份**：本地 ↔ 云端双向，文件监听 + 定时轮询兜底
- **客户端加密**：AES-256-GCM，下载自动解密
- **在线预览**：文本/代码等小文件（≤2MB，txt / md / json / 代码等）无需下载直接在独立窗口中查看，支持语法高亮与复制
- **在线播放**：通过网盘 Range 直链在独立播放器窗口中流式播放视频（MP4 / MOV / MKV；H.264 / HEVC / VP9 / AV1 视频；AAC / MP3 / MP2 / FLAC / Vorbis / Opus / AC3 / EAC3 / DTS / TrueHD / ALAC / PCM 音频），支持播放/暂停、快进快退、倍速、音量、真全屏（含快捷键与双击切换）、内嵌字幕与同目录外挂字幕（SRT / ASS / SSA / VTT）
- **音乐播放**：MP3 / FLAC / AAC / WAV / Ogg Vorbis / Opus / M4A 等音频文件无需下载即可在独立播放器中在线播放，支持进度拖动、倍速、音量与后台流式缓存
- **多账号**：按账号隔离会话与任务队列，线程按会员等级分配
- **代理**：HTTP / SOCKS5，支持认证、连通性测试、故障自动回退
- **登录**：APP 扫码，或直接粘贴浏览器 Cookie
- **界面**：GPUI 原生桌面 UI，实时进度，暂停/继续/重试/批量操作

桌面端与后端运行在**同一进程**：UI 通过进程内门面（`backend/src/server/inproc`）直调后端，不监听本地端口、无令牌认证。`purepan-backend` 仍可作为独立 HTTP/WebSocket 服务单独部署。

---

## 🚀 快速开始

### 下载安装包

预编译产物见 [Releases](https://github.com/d4go/purepan/releases)：

| 平台 | 产物 |
|---|---|
| Windows x64 | NSIS 安装包 |
| macOS（Apple Silicon / Intel） | `.app`（zip） |
| Linux x64 / ARM64 | tar.gz（含 `.desktop` 与图标） |

### 登录

打开应用后用百度网盘 APP 扫码，或粘贴浏览器 DevTools 里复制的完整 Cookie。

扫码后**保持 APP 在前台、不要切后台**，直到应用提示登录成功；会话会自动持久化，过期后跳回登录页。

### 从源码构建

```bash
cargo run -p purepan-desktop          # 开发运行
cargo build --release -p purepan-desktop
```

前提：Rust stable（>= 1.95）。Linux 需 `libfontconfig-dev libwayland-dev libxkbcommon-x11-dev libx11-xcb-dev libssl-dev libzstd-dev libvulkan1 libasound2-dev pkg-config` 与 Vulkan 驱动；macOS 需 Xcode Command Line Tools；Windows 需 VS 2022 C++ 生成工具 + CMake。

二进制位于 `target/{debug,release}/purepan`。无需 Node.js 或浏览器运行时。

### 数据目录

- **debug**：`desktop/`（配置在 `desktop/config/app.toml`）
- **release**：系统数据目录下的 `com.d4go.PurePan`
- 可用 `PUREPAN_DATA_DIR` 覆盖

---

## ⚙️ 配置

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

### ⚠️ 加密文件请务必备份

启用客户端加密后，以下文件丢失将导致已加密文件**无法解密**：

- `config/encryption.json`：加密密钥（建议同时用界面的「导出密钥」备份）
- `config/baidu-pcs.db`：加密文件与原始文件名的映射表

数据目录中的 `accounts.json`、`session.json` 含百度账号凭据，已在 `.gitignore` 中忽略，请勿提交。

---

## 🔓 decrypt-cli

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

## 🤝 贡献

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
