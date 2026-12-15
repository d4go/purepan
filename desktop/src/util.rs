//! 通用工具(后续逐步移植 frontend/src/utils/fileUtils.ts 的格式化函数)。

use std::sync::{Arc, OnceLock};

use base64::Engine as _;
use gpui_kit::RenderImage;

/// 应用图标原始像素(窗口图标,Linux/X11 使用)。
pub fn app_icon() -> Arc<image::RgbaImage> {
    static ICON: OnceLock<Arc<image::RgbaImage>> = OnceLock::new();
    ICON.get_or_init(|| {
        let img = image::load_from_memory(include_bytes!("../assets/icons/icon.png"))
            .expect("内置应用图标损坏")
            .to_rgba8();
        Arc::new(img)
    })
    .clone()
}

/// 应用 Logo(GPUI 可渲染),用于侧栏品牌区。
pub fn app_logo() -> Arc<RenderImage> {
    static LOGO: OnceLock<Arc<RenderImage>> = OnceLock::new();
    LOGO.get_or_init(|| {
        let img = image::load_from_memory(include_bytes!("../assets/icons/icon.png"))
            .expect("内置应用图标损坏")
            .to_rgba8();
        into_render_image(img)
    })
    .clone()
}

/// GPUI 的 RenderImage 使用 BGRA 字节序;RGBA 直接塞入会导致红蓝互换(蓝色显示成黄色)。
fn into_render_image(mut img: image::RgbaImage) -> Arc<RenderImage> {
    for pixel in img.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(img)]))
}

/// 网络图片字节(PNG/JPEG) → GPUI 可渲染图。
pub fn decode_image_bytes(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    Some(into_render_image(img))
}

/// 同时解码原图与模糊图(扫码成功蒙层用)。
pub fn decode_data_uri_image_blurred(
    data_uri: &str,
    sigma: f32,
) -> Option<(Arc<RenderImage>, Arc<RenderImage>)> {
    let b64 = data_uri.split_once("base64,")?.1;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let img = image::load_from_memory(&bytes).ok()?.to_rgba8();
    let blurred = image::imageops::blur(&img, sigma);
    Some((into_render_image(img), into_render_image(blurred)))
}

/// 从分享文案中提取百度网盘链接和提取码，保留分享 ID 和提取码的大小写。
pub fn parse_share_link(text: &str) -> Option<(String, Option<String>)> {
    static LINK: OnceLock<regex::Regex> = OnceLock::new();
    static CODE: OnceLock<regex::Regex> = OnceLock::new();
    let link = LINK.get_or_init(|| {
        regex::Regex::new(
            r"(?i:(https?)://)?(?i:((?:pan|yun)\.baidu\.com))(/s/[A-Za-z0-9_-]+|/share/init)(\?[A-Za-z0-9%._~!$&*+,;=:@/?-]*)?",
        )
        .expect("百度网盘链接表达式有效")
    });
    let code = CODE.get_or_init(|| {
        regex::Regex::new(r#"提取码[\s:：=是【「『（\[("'“‘]*([A-Za-z0-9]{4})(?:[^A-Za-z0-9]|$)"#)
            .expect("提取码表达式有效")
    });

    for parts in link.captures_iter(text) {
        let matched = parts.get(0)?;
        let scheme = parts.get(1);
        if scheme.is_none()
            && text[..matched.start()]
                .ends_with(|c: char| c.is_ascii_alphanumeric() || ".-_/@".contains(c))
        {
            continue;
        }
        let host = parts[2].to_ascii_lowercase();
        let path = &parts[3];
        let query = parts.get(4).map_or("", |m| {
            m.as_str().trim_end_matches(['.', ',', ';', ':', '!', '?'])
        });
        let params = || {
            query
                .trim_start_matches('?')
                .split('&')
                .filter_map(|p| p.split_once('='))
        };
        if path == "/share/init"
            && (host != "pan.baidu.com"
                || !params().any(|(key, value)| {
                    key == "surl"
                        && !value.is_empty()
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                }))
        {
            continue;
        }

        let scheme = scheme.map_or("https".into(), |m| m.as_str().to_ascii_lowercase());
        let url = format!("{scheme}://{host}{path}{query}");
        let password = params()
            .find(|(k, v)| {
                (k.eq_ignore_ascii_case("pwd") || k.eq_ignore_ascii_case("password"))
                    && v.len() == 4
                    && v.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            .map(|(_, value)| value.to_string())
            .or_else(|| {
                code.captures(&text[matched.end()..])
                    .or_else(|| code.captures_iter(&text[..matched.start()]).last())
                    .map(|parts| parts[1].to_string())
            });
        return Some((url, password));
    }
    None
}

/// 手动填写的提取码优先，原样保留由后端验证的其它链接格式。
pub fn share_form_values(text: &str, password: &str) -> (String, Option<String>) {
    let (url, extracted) =
        parse_share_link(text).unwrap_or_else(|| (text.trim().to_string(), None));
    let password = password.trim();
    let password = if password.is_empty() {
        extracted
    } else {
        Some(password.to_string())
    };
    (url, password)
}

#[cfg(test)]
mod share_link_tests {
    use super::*;

    #[test]
    fn extracts_link_and_code_from_share_message() {
        for text in [
            "分享文件：资料合集\n链接：https://pan.baidu.com/s/1Ab_cd-9\n提取码：aB3D",
            "İ链接：【HTTPS://PAN.BAIDU.COM/s/1Ab_cd-9】提取码：【aB3D】",
            "提取码：aB3D 链接：pan.baidu.com/s/1Ab_cd-9。",
        ] {
            let (url, password) = parse_share_link(text).unwrap();
            assert_eq!(url, "https://pan.baidu.com/s/1Ab_cd-9");
            assert_eq!(password.as_deref(), Some("aB3D"));
        }
    }

    #[test]
    fn handles_query_password_and_older_share_links() {
        let (url, password) = parse_share_link(
            "网盘链接：https://pan.baidu.com/share/init?from=copy&surl=Ab_9&pwd=Z1aB，提取码：xxxx",
        )
        .unwrap();
        assert_eq!(
            url,
            "https://pan.baidu.com/share/init?from=copy&surl=Ab_9&pwd=Z1aB"
        );
        assert_eq!(password.as_deref(), Some("Z1aB"));
        assert_eq!(
            parse_share_link("资料http://yun.baidu.com/s/1abc。"),
            Some(("http://yun.baidu.com/s/1abc".into(), None))
        );
    }

    #[test]
    fn keeps_manually_entered_password_and_skips_unrelated_urls() {
        let text = "附件：https://notpan.baidu.com/s/abc 链接：pan.baidu.com/s/file?pwd=Ab12";
        let (url, password) = share_form_values(text, " C3dE ");
        assert_eq!(url, "https://pan.baidu.com/s/file?pwd=Ab12");
        assert_eq!(password.as_deref(), Some("C3dE"));
        assert_eq!(
            parse_share_link("https://example.com/pan.baidu.com/s/abc"),
            None
        );
        assert_eq!(parse_share_link("https://pan.baidu.com/s/"), None);
    }
}

/// 字节数 → 人类可读(移植 fileUtils.ts formatSize)。
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes == 0 {
        return "0 B".into();
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// 速度(移植 formatSpeed)。
pub fn format_speed(bytes_per_sec: u64) -> String {
    format!("{}/s", format_size(bytes_per_sec))
}

/// 剩余时间(移植 formatETA):None→计算中,0→即将完成。
pub fn format_eta(seconds: Option<u64>) -> String {
    match seconds {
        None => "计算中".into(),
        Some(0) => "即将完成".into(),
        Some(s) => {
            let h = s / 3600;
            let m = (s % 3600) / 60;
            let sec = s % 60;
            if h > 0 {
                format!("{h}小时{m}分")
            } else if m > 0 {
                format!("{m}分{sec}秒")
            } else {
                format!("{sec}秒")
            }
        }
    }
}

/// Unix 秒 → 本地时间字符串(移植 formatTimestamp,0 → "-")。
pub fn format_timestamp(ts: i64) -> String {
    if ts == 0 {
        return "-".into();
    }
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y/%m/%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "-".into())
}

/// Unix 秒 → 列表时间(YYYY-MM-DD HH:MM,0 → "-")。
pub fn format_list_time(ts: i64) -> String {
    if ts == 0 {
        return "-".into();
    }
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "-".into())
}

/// Unix 秒 → 相对时间(刚刚 / N分钟前 / 昨天 / N天前 / 日期)。
pub fn format_relative_time(ts: i64) -> String {
    if ts == 0 {
        return "-".into();
    }
    let now = chrono::Utc::now().timestamp();
    let diff = now - ts;
    if diff < 0 {
        return "刚刚".into();
    }
    if diff < 60 {
        "刚刚".into()
    } else if diff < 3600 {
        format!("{}分钟前", diff / 60)
    } else if diff < 86400 {
        format!("{}小时前", diff / 3600)
    } else if diff < 172800 {
        "昨天".into()
    } else if diff < 86400 * 30 {
        format!("{}天前", diff / 86400)
    } else {
        chrono::DateTime::from_timestamp(ts, 0)
            .map(|dt| dt.with_timezone(&chrono::Local).format("%Y/%m/%d").to_string())
            .unwrap_or_else(|| "-".into())
    }
}

/// 扩展名 → 中文类型(移植 FilesView.getFileType)。
pub fn file_type(filename: &str) -> &'static str {
    let lower = filename.to_ascii_lowercase();
    if let Some((stem, tail)) = lower.rsplit_once('.')
        && !tail.is_empty()
        && tail.chars().all(|c| c.is_ascii_digit())
        && let Some((_, base)) = stem.rsplit_once('.')
        && matches!(
            base,
            "7z" | "zip" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "iso"
        )
    {
        return "压缩包";
    }
    let ext = filename.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" | "bmp" | "tif" | "tiff" | "heic"
        | "heif" | "psd" | "ai" | "raw" | "cr2" | "nef" => "图片",
        "mp4" | "avi" | "mov" | "mkv" | "flv" | "wmv" | "webm" | "m4v" | "ts" | "mpg"
        | "mpeg" | "rm" | "rmvb" | "3gp" | "f4v" | "vob" => "视频",
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "m4b" | "m4r" | "ogg" | "oga" | "opus"
        | "mka" | "wma" | "ape" | "aiff" | "mid" | "midi" | "m3u" | "m3u8" => "音频",
        "pdf" => "PDF",
        "doc" | "docx" | "odt" | "pages" | "epub" | "mobi" | "azw3" => "文档",
        "txt" | "md" | "markdown" | "rtf" | "log" => "文本",
        "xls" | "xlsx" | "csv" | "ods" | "numbers" => "表格",
        "ppt" | "pptx" | "odp" | "key" => "演示文稿",
        "zip" | "rar" | "7z" | "cb7" | "cbz" | "cbr" | "tar" | "gz" | "tgz" | "bz2" | "xz"
        | "iso" => "压缩包",
        "exe" | "msi" | "app" | "apk" | "dmg" | "deb" | "rpm" | "pkg" | "ipa" | "appx"
        | "msix" | "jar" => "程序",
        "js" | "mjs" | "cjs" | "jsx" | "tsx" | "py" | "java" | "c" | "h" | "cpp"
        | "cc" | "cxx" | "hpp" | "rs" | "go" | "rb" | "php" | "swift" | "kt" | "sh"
        | "bash" | "zsh" | "bat" | "cmd" | "html" | "htm" | "css" | "scss" | "less"
        | "json" | "xml" | "yml" | "yaml" | "toml" | "sql" => "代码",
        "ttf" | "otf" | "woff" | "woff2" => "字体",
        "torrent" => "种子",
        _ => "文件",
    }
}

/// 文件显示名:加密文件/文件夹显示原始名(移植 getDisplayName)。
pub fn display_name(file: &crate::api::file::FileItemWithEncryption) -> String {
    if (file.is_encrypted || file.is_encrypted_folder)
        && let Some(name) = &file.original_name
    {
        return name.clone();
    }
    file.file.server_filename.clone()
}

/// 支持在应用内直接查看的文本类小文件扩展名。
pub fn is_text_previewable(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    matches!(
        ext,
        "txt" | "md" | "markdown" | "json" | "jsonc" | "json5" | "yaml" | "yml" | "toml"
            | "xml" | "csv" | "tsv" | "log" | "ini" | "conf" | "cfg" | "properties" | "env"
            | "gitignore" | "dockerignore" | "editorconfig" | "srt" | "vtt" | "ass" | "ssa"
            | "lrc" | "nfo" | "rst" | "tex" | "sql" | "html" | "htm" | "css" | "scss" | "less"
            | "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "rs" | "py" | "pyi" | "java"
            | "kt" | "kts" | "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "cs" | "go"
            | "rb" | "php" | "swift" | "m" | "mm" | "sh" | "bash" | "zsh" | "bat" | "cmd"
            | "ps1" | "lua" | "pl" | "r" | "dart" | "vue" | "svelte" | "gradle" | "diff"
            | "patch"
    ) || matches!(
        lower.as_str(),
        "dockerfile" | "makefile" | ".gitignore" | ".dockerignore" | ".editorconfig"
    )
}

/// 文本查看器的语法高亮语言名(None 表示纯文本)。
pub fn text_highlight_language(filename: &str) -> Option<&'static str> {
    let lower = filename.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    match ext {
        "json" | "jsonc" | "json5" => Some("json"),
        "md" | "markdown" => Some("markdown"),
        "yaml" | "yml" => Some("yaml"),
        "toml" => Some("toml"),
        "xml" => Some("xml"),
        "html" | "htm" => Some("html"),
        "css" | "scss" | "less" => Some("css"),
        "js" | "mjs" | "cjs" | "jsx" => Some("javascript"),
        "ts" | "tsx" => Some("typescript"),
        "rs" => Some("rust"),
        "py" | "pyi" => Some("python"),
        "java" => Some("java"),
        "kt" | "kts" => Some("kotlin"),
        "c" | "h" => Some("c"),
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => Some("cpp"),
        "cs" => Some("csharp"),
        "go" => Some("go"),
        "rb" => Some("ruby"),
        "php" => Some("php"),
        "swift" => Some("swift"),
        "sh" | "bash" | "zsh" => Some("bash"),
        "bat" | "cmd" => Some("batch"),
        "sql" => Some("sql"),
        "ini" | "conf" | "cfg" | "properties" | "editorconfig" => Some("ini"),
        "diff" | "patch" => Some("diff"),
        "lua" => Some("lua"),
        "dart" => Some("dart"),
        "vue" | "svelte" => Some("html"),
        _ => None,
    }
}

/// 支持在线流式播放的容器扩展名(当前解码链路支持 MP4/MOV/MKV 内的 H.264)。
pub fn is_video_streamable(filename: &str) -> bool {
    let ext = filename.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(ext.as_str(), "mp4" | "m4v" | "mov" | "mkv")
}

/// 支持在线流式播放的音频扩展名(音乐/音频文件)。
pub fn is_audio_streamable(filename: &str) -> bool {
    let ext = filename.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "mp3" | "flac" | "wav" | "aac" | "m4a" | "m4b" | "m4r" | "ogg" | "oga" | "opus" | "mka"
    )
}
