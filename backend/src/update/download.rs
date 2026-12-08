//! 更新包下载：流式落盘到数据目录 `updates/`，边写边算 SHA256，完成后与清单比对。
//!
//! 同一时刻只允许一个下载任务；进度状态存内存供桌面端轮询。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use super::feed::AssetEntry;
use super::lock;
use crate::common::ProxyConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Idle,
    Downloading,
    Verifying,
    Ready,
    Failed,
}

/// 下载进度快照（桌面端直接复用本类型）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DownloadState {
    pub phase: Option<Phase>,
    pub received: u64,
    pub total: u64,
    pub speed_bps: u64,
    pub error: Option<String>,
    pub file_path: Option<String>,
}

struct Shared {
    state: Mutex<DownloadState>,
    cancel: Mutex<Option<CancellationToken>>,
}

fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| Shared {
        state: Mutex::new(DownloadState {
            phase: Some(Phase::Idle),
            ..Default::default()
        }),
        cancel: Mutex::new(None),
    })
}

pub fn state() -> DownloadState {
    lock(&shared().state).clone()
}

fn update(f: impl FnOnce(&mut DownloadState)) {
    f(&mut lock(&shared().state));
}

/// 数据目录下的更新包存放位置（后端路径都相对 CWD）。
pub fn updates_dir() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("updates")
}

fn part_path(asset: &AssetEntry) -> PathBuf {
    updates_dir().join(format!("{}.part", asset.name))
}

/// 开始下载并立即返回；进度通过 [`state`] 轮询。
pub fn start(asset: AssetEntry, proxy: ProxyConfig) -> Result<(), String> {
    let sh = shared();
    {
        let mut st = lock(&sh.state);
        if matches!(st.phase, Some(Phase::Downloading | Phase::Verifying)) {
            return Err("已有更新包正在下载".into());
        }
        *st = DownloadState {
            phase: Some(Phase::Downloading),
            total: asset.size,
            ..Default::default()
        };
    }
    let token = CancellationToken::new();
    *lock(&sh.cancel) = Some(token.clone());

    tokio::spawn(async move {
        let result = run(&asset, &proxy, &token).await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(part_path(&asset)).await;
        }
        update(|st| match result {
            Ok(path) => {
                st.phase = Some(Phase::Ready);
                st.speed_bps = 0;
                st.file_path = Some(path.to_string_lossy().into_owned());
            }
            Err(message) => {
                st.phase = Some(Phase::Failed);
                st.speed_bps = 0;
                st.error = Some(message);
            }
        });
    });
    Ok(())
}

pub fn cancel() {
    if let Some(token) = lock(&shared().cancel).take() {
        token.cancel();
    }
}

async fn run(
    asset: &AssetEntry,
    proxy: &ProxyConfig,
    token: &CancellationToken,
) -> Result<PathBuf, String> {
    let dir = updates_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("创建更新目录失败: {e}"))?;

    if asset.size > 0 {
        let free = available_space(&dir);
        if free > 0 && free < asset.size {
            return Err(format!(
                "磁盘空间不足，至少需要 {} MB",
                asset.size / 1024 / 1024 + 1
            ));
        }
    }

    let builder = reqwest::Client::builder().user_agent("PurePan-Desktop");
    let client = proxy
        .apply_to_builder(builder)
        .and_then(|b| b.build().map_err(Into::into))
        .map_err(|e| format!("创建下载客户端失败: {e}"))?;
    let resp = client
        .get(&asset.url)
        .send()
        .await
        .map_err(|e| format!("下载失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载失败 ({})", resp.status().as_u16()));
    }
    update(|st| st.total = resp.content_length().unwrap_or(asset.size));

    let part = part_path(asset);
    let mut file = tokio::fs::File::create(&part)
        .await
        .map_err(|e| format!("创建安装包失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut received = 0u64;
    let mut tick = Instant::now();
    let mut tick_bytes = 0u64;
    let mut stream = resp.bytes_stream();
    loop {
        tokio::select! {
            _ = token.cancelled() => return Err("下载已取消".into()),
            chunk = stream.next() => {
                let Some(chunk) = chunk else { break };
                let chunk = chunk.map_err(|e| format!("下载中断: {e}"))?;
                file.write_all(&chunk)
                    .await
                    .map_err(|e| format!("写入安装包失败: {e}"))?;
                hasher.update(&chunk);
                received += chunk.len() as u64;
                let elapsed = tick.elapsed();
                if elapsed >= Duration::from_millis(250) {
                    let speed = ((received - tick_bytes) as f64 / elapsed.as_secs_f64()) as u64;
                    update(|st| {
                        st.received = received;
                        st.speed_bps = speed;
                    });
                    tick = Instant::now();
                    tick_bytes = received;
                }
            }
        }
    }
    file.flush()
        .await
        .map_err(|e| format!("写入安装包失败: {e}"))?;
    drop(file);

    update(|st| {
        st.phase = Some(Phase::Verifying);
        st.received = received;
        st.speed_bps = 0;
    });

    let digest = hex::encode(hasher.finalize());
    if !digest.eq_ignore_ascii_case(asset.sha256.trim()) {
        return Err("校验失败：安装包与更新清单不一致".into());
    }

    let target = dir.join(&asset.name);
    tokio::fs::rename(&part, &target)
        .await
        .map_err(|e| format!("保存安装包失败: {e}"))?;
    Ok(target)
}

/// 目标目录所在文件系统的可用空间；无法探测时返回 0（跳过预检）。
fn available_space(dir: &Path) -> u64 {
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .iter()
        .filter(|d| dir.starts_with(d.mount_point()))
        .map(|d| d.available_space())
        .max()
        .unwrap_or(0)
}
