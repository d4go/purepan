//! 媒体在线预览:文本直读、视频流 Range 读取、字幕候选发现。

pub mod stream;
pub mod subtitles;
pub mod text;

pub use stream::MediaStream;
pub use subtitles::{list_subtitle_candidates, SubtitleFileInfo};
pub use text::{decode_text_bytes, read_text, TextContent, MAX_TEXT_PREVIEW_BYTES};

use anyhow::{anyhow, Result};

use crate::server::AppState;

impl MediaStream {
    /// 通过当前活跃账号打开一个网盘文件的可随机读取流。
    pub async fn open_state(state: &AppState, path: &str, size: u64) -> Result<MediaStream> {
        let client = state
            .active_client()
            .await
            .ok_or_else(|| anyhow!("未登录或客户端未初始化"))?;
        MediaStream::open_client((*client).clone(), path, size).await
    }
}
