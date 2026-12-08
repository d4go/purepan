//! 应用内更新：拉取 GitHub Release 的 `latest.json`、按平台选包、下载校验、替换安装并重启。

pub mod download;
pub mod feed;
pub mod install;

use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use serde::{Deserialize, Serialize};

use feed::{AssetEntry, LatestManifest};

pub use download::{DownloadState, Phase};
pub use install::InstallOutcome;

/// 检查更新的结果（桌面端直接复用本类型）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub current_version: String,
    pub latest_version: String,
    /// 版本是否有更新（不含「当前平台是否有包」，由 `asset_name` 表达）。
    pub has_update: bool,
    pub notes: String,
    pub release_url: String,
    /// 当前平台键，如 `macos-arm64`；未知平台为空串。
    pub platform: String,
    /// 当前平台对应的安装包；`None` 表示该平台未发布产物。
    pub asset_name: Option<String>,
    pub asset_size: u64,
}

/// 最近一次成功拉取的清单。下载/安装只信任它，避免前端传入任意 URL。
fn manifest_slot() -> &'static Mutex<Option<LatestManifest>> {
    static SLOT: OnceLock<Mutex<Option<LatestManifest>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

pub(crate) fn store_manifest(manifest: LatestManifest) {
    *lock(&manifest_slot()) = Some(manifest);
}

pub(crate) fn stored_manifest() -> Option<LatestManifest> {
    lock(&manifest_slot()).clone()
}

/// 当前平台在清单中的安装包。
pub(crate) fn asset_for_current_platform() -> Option<AssetEntry> {
    let manifest = stored_manifest()?;
    let key = feed::current_platform_key()?;
    manifest.assets.get(&key).cloned()
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
