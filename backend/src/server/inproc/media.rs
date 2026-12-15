//! 媒体在线预览进程内门面(文本直读 / 字幕候选发现)。

use serde_json::Value;

use super::{to_json, InprocError};
use crate::media;
use crate::server::AppState;

fn no_client() -> InprocError {
    InprocError::new(401, "未登录或客户端未初始化")
}

pub async fn read_text(
    state: AppState,
    path: String,
    size: u64,
    max_bytes: u64,
) -> Result<Value, InprocError> {
    let client = state.active_client().await.ok_or_else(no_client)?;
    let content = media::read_text(&client, &path, size, max_bytes)
        .await
        .map_err(|e| InprocError::new(500, format!("读取文本内容失败: {e:#}")))?;
    to_json(content)
}

pub async fn list_subtitles(
    state: AppState,
    dir: String,
    video_name: String,
) -> Result<Value, InprocError> {
    let client = state.active_client().await.ok_or_else(no_client)?;
    let list = media::list_subtitle_candidates(&client, &dir, &video_name)
        .await
        .map_err(|e| InprocError::new(500, format!("获取字幕列表失败: {e:#}")))?;
    to_json(list)
}
