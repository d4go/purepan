//! 应用内更新进程内门面。
//!
//! 下载与安装只使用 `check` 拉到的清单，桌面端不传 URL，避免被诱导下载任意文件。

use std::path::Path;

use serde_json::Value;

use super::{to_json, InprocError};
use crate::server::AppState;
use crate::update::{self, CheckResult};

pub async fn check(state: AppState, current_version: String) -> Result<Value, InprocError> {
    let proxy = state.config.read().await.network.proxy.clone();
    let manifest = update::feed::fetch(&proxy)
        .await
        .map_err(|e| InprocError::new(-1, format!("检查更新失败: {e}")))?;
    update::store_manifest(manifest.clone());

    let platform = update::feed::current_platform_key().unwrap_or_default();
    let asset = manifest.assets.get(&platform);
    to_json(CheckResult {
        has_update: update::feed::is_newer(&manifest.version, &current_version),
        latest_version: manifest.version,
        notes: manifest.notes,
        release_url: manifest.release_url,
        asset_name: asset.map(|a| a.name.clone()),
        asset_size: asset.map(|a| a.size).unwrap_or(0),
        current_version,
        platform,
    })
}

pub async fn download(state: AppState) -> Result<Value, InprocError> {
    let asset = update::asset_for_current_platform()
        .ok_or_else(|| InprocError::new(404, "当前平台暂无安装包"))?;
    let proxy = state.config.read().await.network.proxy.clone();
    update::download::start(asset, proxy).map_err(|e| InprocError::new(409, e))?;
    to_json(update::download::state())
}

pub fn progress() -> Result<Value, InprocError> {
    to_json(update::download::state())
}

pub fn cancel() -> Result<Value, InprocError> {
    update::download::cancel();
    to_json(update::download::state())
}

pub fn install() -> Result<Value, InprocError> {
    let state = update::download::state();
    if state.phase != Some(update::download::Phase::Ready) {
        return Err(InprocError::new(409, "更新包尚未就绪"));
    }
    let path = state
        .file_path
        .ok_or_else(|| InprocError::new(409, "更新包尚未就绪"))?;
    let outcome = update::install::install_and_restart(Path::new(&path))
        .map_err(|e| InprocError::new(-1, format!("安装失败: {e}")))?;
    to_json(outcome)
}
