//! 媒体在线预览 API(进程内直调 + 流句柄)。

use purepan_backend::server::inproc;

pub use purepan_backend::media::{
    MediaStream, SubtitleFileInfo, TextContent, MAX_TEXT_PREVIEW_BYTES,
};

use super::{ApiClient, ApiError};

impl ApiClient {
    pub async fn read_text(
        &self,
        path: &str,
        size: u64,
        max_bytes: u64,
    ) -> Result<TextContent, ApiError> {
        let path = path.to_string();
        self.request(move |s| inproc::media::read_text(s, path, size, max_bytes))
            .await
    }

    pub async fn list_subtitles(
        &self,
        dir: &str,
        video_name: &str,
    ) -> Result<Vec<SubtitleFileInfo>, ApiError> {
        let dir = dir.to_string();
        let video_name = video_name.to_string();
        self.request(move |s| inproc::media::list_subtitles(s, dir, video_name))
            .await
    }

    /// 打开网盘文件的可随机读取流句柄(供播放器线程使用)。
    pub async fn open_media_stream(
        &self,
        path: &str,
        size: u64,
    ) -> Result<MediaStream, ApiError> {
        let state = self.state().await?;
        let path = path.to_string();
        MediaStream::open_state(&state, &path, size)
            .await
            .map_err(|e| ApiError::Business {
                code: 500,
                message: format!("{e:#}"),
            })
    }
}
