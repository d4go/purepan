//! 文本文件直读与编码识别(UTF-8 / UTF-16 BOM / GB18030 回退)。

use anyhow::{bail, Context, Result};
use encoding_rs::{Encoding, GB18030, UTF_16BE, UTF_16LE};
use serde::{Deserialize, Serialize};

use crate::media::MediaStream;
use crate::netdisk::NetdiskClient;

pub const MAX_TEXT_PREVIEW_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextContent {
    pub content: String,
    pub encoding: String,
    pub size: u64,
    pub truncated: bool,
}

/// 直接从网盘读取文本内容,不落盘。
pub async fn read_text(
    client: &NetdiskClient,
    path: &str,
    size: u64,
    max_bytes: u64,
) -> Result<TextContent> {
    let filename = path.rsplit('/').next().unwrap_or(path);
    if crate::encryption::EncryptionService::is_encrypted_filename(filename) {
        bail!("加密文件暂不支持在线查看,请下载后查看");
    }
    let limit = max_bytes.clamp(1024, 8 * 1024 * 1024);
    let truncated = size > limit;
    let need = size.min(limit);
    let bytes = if need == 0 {
        Vec::new()
    } else {
        let stream = MediaStream::open_client(client.clone(), path, size).await?;
        stream.range(0, need - 1).await.context("读取文本内容失败")?
    };
    let effective_size = if size == 0 && !bytes.is_empty() {
        bytes.len() as u64
    } else {
        size
    };
    decode_text_bytes(&bytes, effective_size, truncated)
}

/// 将字节解码为文本;优先 BOM,其次 UTF-8,最后回退 GB18030(常见 GBK 字幕/txt)。
pub fn decode_text_bytes(bytes: &[u8], size: u64, truncated: bool) -> Result<TextContent> {
    let (content, encoding) = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        (String::from_utf8_lossy(rest).into_owned(), "UTF-8")
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        (decode_with(UTF_16LE, rest), "UTF-16 LE")
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        (decode_with(UTF_16BE, rest), "UTF-16 BE")
    } else {
        match std::str::from_utf8(bytes) {
            Ok(text) => (text.to_string(), "UTF-8"),
            Err(_) => (decode_with(GB18030, bytes), "GB18030"),
        }
    };

    if content.contains('\0') {
        bail!("该文件看起来不是文本文件");
    }
    Ok(TextContent {
        content,
        encoding: encoding.to_string(),
        size,
        truncated,
    })
}

fn decode_with(encoding: &'static Encoding, bytes: &[u8]) -> String {
    let (cow, _, _) = encoding.decode(bytes);
    cow.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_utf8_with_and_without_bom() {
        let plain = decode_text_bytes("你好, PurePan".as_bytes(), 15, false).unwrap();
        assert_eq!(plain.content, "你好, PurePan");
        assert_eq!(plain.encoding, "UTF-8");

        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(b"{\"a\":1}");
        let json = decode_text_bytes(&with_bom, with_bom.len() as u64, false).unwrap();
        assert_eq!(json.content, "{\"a\":1}");
        assert_eq!(json.encoding, "UTF-8");
    }

    #[test]
    fn decodes_utf16le_bom() {
        let bytes = [0xFF, 0xFE, 0x60, 0x4F, 0x7D, 0x59];
        let text = decode_text_bytes(&bytes, bytes.len() as u64, false).unwrap();
        assert_eq!(text.content, "你好");
        assert_eq!(text.encoding, "UTF-16 LE");
    }

    #[test]
    fn falls_back_to_gb18030() {
        // GBK 编码的 "中文"
        let bytes = [0xD6, 0xD0, 0xCE, 0xC4];
        let text = decode_text_bytes(&bytes, bytes.len() as u64, false).unwrap();
        assert_eq!(text.content, "中文");
        assert_eq!(text.encoding, "GB18030");
    }

    #[test]
    fn rejects_binary_with_nul() {
        let bytes = [0x50, 0x4B, 0x00, 0x01, 0x02];
        assert!(decode_text_bytes(&bytes, bytes.len() as u64, false).is_err());
    }
}
