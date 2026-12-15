//! 发现视频同目录下的字幕文件(同名优先)。

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::netdisk::NetdiskClient;

const SUBTITLE_EXTS: [&str; 4] = ["srt", "ass", "ssa", "vtt"];
const MAX_PAGES: u32 = 5;
const PAGE_SIZE: u32 = 1000;
const MAX_CANDIDATES: usize = 80;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleFileInfo {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub same_name: bool,
}

pub async fn list_subtitle_candidates(
    client: &NetdiskClient,
    dir: &str,
    video_filename: &str,
) -> Result<Vec<SubtitleFileInfo>> {
    let video_stem = file_stem_lower(video_filename);
    let mut out = Vec::new();
    for page in 1..=MAX_PAGES {
        let resp = client.get_file_list(dir, page, PAGE_SIZE).await?;
        let count = resp.list.len();
        for item in resp.list {
            if item.isdir == 1 {
                continue;
            }
            let name = item.server_filename;
            let lower = name.to_lowercase();
            let Some((stem, ext)) = lower.rsplit_once('.') else {
                continue;
            };
            if !SUBTITLE_EXTS.contains(&ext) {
                continue;
            }
            if crate::encryption::EncryptionService::is_encrypted_filename(&name) {
                continue;
            }
            let same_name = !video_stem.is_empty()
                && (stem == video_stem
                    || stem
                        .strip_prefix(&video_stem)
                        .is_some_and(|rest| {
                            rest.starts_with('.') || rest.starts_with('_') || rest.starts_with(' ')
                        }));
            out.push(SubtitleFileInfo {
                path: item.path,
                name,
                size: item.size,
                same_name,
            });
            if out.len() >= MAX_CANDIDATES {
                break;
            }
        }
        if count < PAGE_SIZE as usize || out.len() >= MAX_CANDIDATES {
            break;
        }
    }
    out.sort_by(|a, b| {
        b.same_name
            .cmp(&a.same_name)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(out)
}

fn file_stem_lower(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, _)) => stem.to_lowercase(),
        None => name.to_lowercase(),
    }
}
