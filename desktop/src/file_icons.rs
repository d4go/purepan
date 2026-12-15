//! 现代彩色文件类型图标集(微软 Fluent Color / Fluent Emoji Flat,MIT)
//! 与桌面端自定义资源源。图标以 SVG 形式内嵌,由 GPUI 自行栅格化并缓存。

use std::borrow::Cow;

use gpui_kit::assets::AllAssets;
use gpui_kit::{
    AnyElement, AssetSource, FontWeight, Hsla, IntoElement, ParentElement as _, Result,
    SharedString, Styled as _, div, img, px, rgb,
};

macro_rules! file_icon_assets {
    ($($name:literal),* $(,)?) => {
        const ICON_NAMES: &[&str] = &[$($name),*];

        fn load_icon(name: &str) -> Option<&'static [u8]> {
            match name {
                $($name => Some(include_bytes!(concat!("../assets/file_icons/", $name, ".svg"))),)*
                _ => None,
            }
        }

        fn icon_path(name: &str) -> Option<&'static str> {
            match name {
                $($name => Some(concat!("file-icons/", $name, ".svg")),)*
                _ => None,
            }
        }
    };
}

file_icon_assets!(
    "folder",
    "file",
    "document",
    "pdf",
    "note",
    "table",
    "slides",
    "video",
    "image",
    "audio",
    "archive",
    "7z",
    "app",
    "code",
    "book",
    "font",
    "link",
);

/// 桌面端资源源:优先返回内置彩色文件图标,其余资源委托给 gpui-kit 资源集。
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(rest) = path.strip_prefix("file-icons/") {
            let name = rest.strip_suffix(".svg").unwrap_or(rest);
            if let Some(bytes) = load_icon(name) {
                return Ok(Some(Cow::Borrowed(bytes)));
            }
        }
        AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = AllAssets.list(path)?;
        if path.is_empty() || "file-icons".starts_with(path) || path.starts_with("file-icons") {
            for name in ICON_NAMES {
                let full = format!("file-icons/{name}.svg");
                if path.is_empty() || full.starts_with(path) {
                    items.push(full.into());
                }
            }
        }
        Ok(items)
    }
}

pub fn folder_icon() -> &'static str {
    icon_path("folder").expect("内置文件夹图标存在")
}

pub fn generic_file_icon() -> &'static str {
    icon_path("file").expect("内置通用文件图标存在")
}

fn mapped_by_ext(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" | "ts" | "mpg"
        | "mpeg" | "rm" | "rmvb" | "3gp" | "f4v" | "vob" => "video",
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "m4r" | "ogg" | "oga" | "wma" | "ape"
        | "aiff" | "aif" | "mid" | "midi" | "m3u" | "m3u8" => "audio",
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "svg" | "tif" | "tiff" | "heic"
        | "heif" | "psd" | "ai" | "raw" | "cr2" | "nef" | "dng" | "ico" => "image",
        "pdf" => "pdf",
        "doc" | "docx" | "odt" | "pages" | "rtf" => "document",
        "txt" | "md" | "markdown" | "log" => "note",
        "epub" | "mobi" | "azw3" | "fb2" => "book",
        "xls" | "xlsx" | "csv" | "ods" | "numbers" => "table",
        "ppt" | "pptx" | "odp" | "key" => "slides",
        "7z" | "cb7" => "7z",
        "zip" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "iso" | "cab" | "cbz" | "cbr" => {
            "archive"
        }
        "exe" | "msi" | "apk" | "dmg" | "deb" | "rpm" | "pkg" | "ipa" | "appx" | "msix"
        | "app" | "jar" | "bin" | "dll" | "so" | "dylib" => "app",
        "js" | "mjs" | "cjs" | "jsx" | "tsx" | "py" | "java" | "c" | "h" | "cpp" | "cc"
        | "cxx" | "hpp" | "rs" | "go" | "rb" | "php" | "swift" | "kt" | "sh" | "bash"
        | "zsh" | "bat" | "cmd" | "html" | "htm" | "css" | "scss" | "less" | "json"
        | "xml" | "yml" | "yaml" | "toml" | "sql" => "code",
        "ttf" | "otf" | "woff" | "woff2" => "font",
        "torrent" => "link",
        _ => return None,
    })
}

fn mapped_icon(filename: &str) -> Option<&'static str> {
    let lower = filename.to_ascii_lowercase();
    let (stem, ext) = lower.rsplit_once('.')?;
    // 分卷压缩包/分卷文件:如 .7z.001、.zip.002、.rar.003,按去掉分卷号后的主扩展名识别。
    if !ext.is_empty() && ext.chars().all(|c| c.is_ascii_digit()) {
        let (_, base_ext) = stem.rsplit_once('.')?;
        let name = mapped_by_ext(base_ext)?;
        return icon_path(name);
    }
    let name = mapped_by_ext(ext)?;
    icon_path(name)
}

/// 按文件名/是否为目录返回内置彩色图标资源路径。
pub fn icon_path_for(filename: &str, is_dir: bool) -> &'static str {
    if is_dir {
        return folder_icon();
    }
    mapped_icon(filename).unwrap_or_else(generic_file_icon)
}

/// 未识别后缀的文件返回用于叠在白色默认文件图标上的后缀文字。
pub fn extension_label(filename: &str, is_dir: bool) -> Option<String> {
    if is_dir || mapped_icon(filename).is_some() {
        return None;
    }
    if filename.contains('/') || filename.contains('\\') || filename.contains("://") {
        return None;
    }
    let (_, ext) = filename.rsplit_once('.')?;
    let ext = ext.trim();
    if ext.is_empty() {
        return None;
    }
    let chars: Vec<char> = ext.chars().take(5).collect();
    Some(chars.into_iter().collect::<String>().to_uppercase())
}

/// 渲染文件/文件夹图标;未识别的后缀会叠在白色默认文件图标上。
pub fn render_icon(filename: &str, is_dir: bool, size: f32) -> AnyElement {
    let path = icon_path_for(filename, is_dir);
    let mut root = div()
        .size(px(size))
        .flex_shrink_0()
        .relative()
        .child(img(path).size(px(size)));
    if let Some(label) = extension_label(filename, is_dir) {
        let len = label.chars().count();
        let factor = match len {
            0..=2 => 0.27,
            3 => 0.22,
            4 => 0.18,
            _ => 0.15,
        };
        let font_size = (size * factor).max(3.0);
        let text_color: Hsla = rgb(0x5B6B82).into();
        root = root.child(
            div()
                .absolute()
                .top(px(size * 0.20))
                .bottom(px(size * 0.19))
                .left(px(size * 0.19))
                .right(px(size * 0.19))
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(px(font_size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(text_color)
                        .child(label),
                ),
        );
    }
    root.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_file_types() {
        assert_eq!(icon_path_for("电影.MP4", false), "file-icons/video.svg");
        assert_eq!(icon_path_for("文档.docx", false), "file-icons/document.svg");
        assert_eq!(icon_path_for("合同.pdf", false), "file-icons/pdf.svg");
        assert_eq!(icon_path_for("照片.jpeg", false), "file-icons/image.svg");
        assert_eq!(icon_path_for("压缩包.7z", false), "file-icons/7z.svg");
        assert_eq!(icon_path_for("分卷.7z.001", false), "file-icons/7z.svg");
        assert_eq!(icon_path_for("分卷.7Z.002", false), "file-icons/7z.svg");
        assert_eq!(icon_path_for("分卷.zip.001", false), "file-icons/archive.svg");
        assert_eq!(extension_label("分卷.7z.001", false), None);
        assert_eq!(icon_path_for("未知类型.bin2", false), "file-icons/file.svg");
        assert_eq!(icon_path_for("影视", true), "file-icons/folder.svg");
        assert_eq!(icon_path_for("main.rs", false), "file-icons/code.svg");
        assert_eq!(icon_path_for("表格.xlsx", false), "file-icons/table.svg");
        assert_eq!(icon_path_for("演示.pptx", false), "file-icons/slides.svg");
        assert_eq!(icon_path_for("音乐.flac", false), "file-icons/audio.svg");
        assert_eq!(extension_label("字幕.ass", false).as_deref(), Some("ASS"));
        assert_eq!(extension_label("帮助.chm", false).as_deref(), Some("CHM"));
        assert_eq!(extension_label("movie.mp4", false), None);
        assert_eq!(extension_label("无后缀", false), None);
        assert_eq!(extension_label("影视", true), None);
        assert_eq!(extension_label("https://example.com/a", false), None);
    }

    #[test]
    fn serves_embedded_svg_assets() {
        for name in ICON_NAMES {
            let path = format!("file-icons/{name}.svg");
            let data = AppAssets
                .load(&path)
                .expect("内置图标加载不报错")
                .expect("内置图标存在");
            assert!(data.starts_with(b"<svg"), "{path} 应为 SVG");
        }
    }
}
