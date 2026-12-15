//! 更新源：GitHub Release 资产 `latest.json`。
//!
//! 走 `releases/latest/download` 别名而非 Releases API：不消耗 API 限频，
//! 对国内网络也比 `api.github.com` 更容易连通。

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::common::ProxyConfig;

/// 固定更新源：`latest` 别名永远指向最新一个非草稿、非预发布的 Release。
pub const FEED_URL: &str = "https://github.com/d4go/purepan/releases/latest/download/latest.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatestManifest {
    pub version: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub release_url: String,
    /// 键为 `{platform}-{arch}`，如 `windows-x64` / `macos-arm64`。
    #[serde(default)]
    pub assets: BTreeMap<String, AssetEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetEntry {
    pub name: String,
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
}

/// 当前运行平台在清单中的资产键。
pub fn current_platform_key() -> Option<String> {
    let os = match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "macos",
        "linux" => "linux",
        _ => return None,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => return None,
    };
    Some(format!("{os}-{arch}"))
}

/// 仅当 latest 严格高于 current 时视为有更新（semver 语义下预发布低于正式版）。
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (semver::Version::parse(latest), semver::Version::parse(current)) {
        (Ok(l), Ok(c)) => l > c,
        _ => false,
    }
}

pub async fn fetch(proxy: &ProxyConfig) -> anyhow::Result<LatestManifest> {
    let builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent("PurePan-Desktop");
    let client = proxy.apply_to_builder(builder)?.build()?;
    let resp = client.get(FEED_URL).send().await?;
    let status = resp.status();
    if !status.is_success() {
        anyhow::bail!("更新源返回 {}", status.as_u16());
    }
    Ok(resp.json().await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "version": "0.1.9",
        "notes": "修复若干问题",
        "release_url": "https://github.com/d4go/purepan/releases/tag/v0.1.9",
        "assets": {
            "windows-x64": {
                "name": "PurePan-0.1.9-windows-x64-setup.exe",
                "url": "https://example.com/a.exe",
                "sha256": "ABCDEF",
                "size": 123
            },
            "macos-arm64": {
                "name": "PurePan-0.1.9-macos-arm64.zip",
                "url": "https://example.com/a.zip",
                "sha256": "123456",
                "size": 0
            }
        }
    }"#;

    #[test]
    fn parses_manifest() {
        let m: LatestManifest = serde_json::from_str(SAMPLE).unwrap();
        assert_eq!(m.version, "0.1.9");
        assert_eq!(m.assets.len(), 2);
        let win = &m.assets["windows-x64"];
        assert_eq!(win.size, 123);
        assert_eq!(win.sha256, "ABCDEF");
        // size 缺省时归零
        assert_eq!(m.assets["macos-arm64"].size, 0);
    }

    #[test]
    fn parses_manifest_without_optional_fields() {
        let m: LatestManifest = serde_json::from_str(r#"{"version":"0.1.9"}"#).unwrap();
        assert!(m.notes.is_empty());
        assert!(m.release_url.is_empty());
        assert!(m.assets.is_empty());
    }

    #[test]
    fn compares_versions() {
        for (latest, current, expected) in [
            ("0.1.9", "0.1.8", true),
            ("0.1.10", "0.1.9", true),
            ("0.2.0", "0.1.9", true),
            ("0.1.8", "0.1.8", false),
            ("0.1.7", "0.1.8", false),
            ("0.2.0-beta.1", "0.1.9", true),
            ("0.2.0-beta.1", "0.2.0", false),
            ("v0.1.9", "0.1.8", false),
            ("", "0.1.8", false),
        ] {
            assert_eq!(is_newer(latest, current), expected, "{latest} vs {current}");
        }
    }
}
