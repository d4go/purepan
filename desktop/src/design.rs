//! 极简云盘视觉规范的设计 token(颜色 / 尺度 / 阴影 / 图标底色)。
//! 亮暗两套取自设计稿,文字与胶囊配色按 WCAG 2.x 实测(正文 ≥4.5:1,
//! 交互边界与图标 ≥3:1);组件库主题由 `theme.rs` 对齐同一套色。
//!
//! 约定:颜色分「填充级」与「文字级」——`primary` / `danger` 用于填充、图标、
//! 进度条;`primary_text` / `danger_text` / `*_soft` 配对用于文字与胶囊。

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::{
    AnyElement, App, Background, BoxShadow, Entity, Hsla, IntoElement, ParentElement as _, Styled as _,
    div, linear_color_stop, linear_gradient, px, rgb,
};

/// 间距阶梯(与 gpui-base `SpacingTokens` 同值)。
pub mod space {
    use gpui_kit::{Pixels, px};

    pub const XXS: Pixels = px(2.);
    pub const XS: Pixels = px(4.);
    pub const SM: Pixels = px(8.);
    pub const MD: Pixels = px(12.);
    pub const LG: Pixels = px(16.);
    pub const XL: Pixels = px(24.);
    pub const XXL: Pixels = px(32.);
}

/// 圆角阶梯:控件 / 列表行 / 卡片与图标砖 / 弹层。
pub mod radius {
    use gpui_kit::{Pixels, px};

    pub const SM: Pixels = px(6.);
    pub const MD: Pixels = px(10.);
    pub const LG: Pixels = px(14.);
    pub const XL: Pixels = px(20.);
}

/// 字号阶梯:辅助 / 次要 / 正文 / 页标题。
pub mod font {
    use gpui_kit::{Pixels, px};

    pub const XS: Pixels = px(12.);
    pub const SM: Pixels = px(13.);
    pub const MD: Pixels = px(14.);
    pub const LG: Pixels = px(18.);
}

/// 图标尺寸阶梯:行内 / 常规 / 强调 / 空状态主图标。
pub mod icon {
    use gpui_kit::{Pixels, px};

    pub const SM: Pixels = px(16.);
    pub const MD: Pixels = px(20.);
    pub const LG: Pixels = px(24.);
    pub const XL: Pixels = px(28.);
}

pub struct Palette {
    pub canvas: Hsla,
    /// 窗口 chrome 底色(实色):sidebar 叠加 canvas 的合成色,
    /// 主窗顶栏/侧栏/内容区外沿统一用它,内容面板浮于其上。
    pub chrome: Hsla,
    pub sidebar: Hsla,
    pub card: Hsla,
    /// 装饰性细线(卡片/分隔线),刻意保持极轻。
    pub border: Hsla,
    /// 承载交互语义的边界(输入框/选中态),≥3:1。
    pub border_strong: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    /// 仅用于占位符/禁用/装饰,禁止用于正文。
    pub faint: Hsla,
    /// 文件夹图标色(暖阳黄,图标级 ≥3:1)。
    pub folder_icon: Hsla,
    /// 文件夹渐变砖上的图标/文字前景。
    pub on_folder_tile: Hsla,
    /// 内凹面(分段控件轨道、提示块、次级按钮底)。
    pub inset: Hsla,
    /// 进度条轨道底色。
    pub track: Hsla,
    /// 进度条暂停态填充色(琥珀,与其状态胶囊同语言)。
    pub paused_fill: Hsla,
    /// 填充级品牌色:按钮底以外的图标、进度条、选中描边。
    pub primary: Hsla,
    /// 文字级品牌色:链接、文字强调。
    pub primary_text: Hsla,
    /// 主按钮底色与前景。
    pub primary_btn: Hsla,
    pub on_primary_btn: Hsla,
    /// 品牌柔和底(胶囊/图标砖)与其上的文字色。
    pub primary_soft: Hsla,
    pub on_primary_soft: Hsla,
    pub selected_bg: Hsla,
    /// 焦点环。
    pub ring: Hsla,
    pub success_text: Hsla,
    pub success_soft: Hsla,
    pub on_success_soft: Hsla,
    pub warning_text: Hsla,
    pub warning_soft: Hsla,
    pub on_warning_soft: Hsla,
    /// 填充级危险色(图标/进度)。
    pub danger: Hsla,
    pub danger_text: Hsla,
    pub danger_soft: Hsla,
    pub on_danger_soft: Hsla,
    pub is_dark: bool,
}

impl Palette {
    fn light() -> Self {
        Self {
            canvas: rgb(0xFCFDFF).into(),
            chrome: rgb(0xF6F8FD).into(),
            sidebar: rgb(0xF4F7FC).alpha(0.78).into(),
            card: rgb(0xFFFFFF).into(),
            border: rgb(0x0F172A).alpha(0.10).into(),
            border_strong: rgb(0x8A93A2).into(),
            text: rgb(0x1F2937).into(),
            muted: rgb(0x6B7280).into(),
            faint: rgb(0x7B8494).into(),
            folder_icon: rgb(0xD97706).into(),
            on_folder_tile: rgb(0xFFFFFF).alpha(0.92).into(),
            inset: rgb(0xE9EDF5).into(),
            track: rgb(0x7B8494).alpha(0.18).into(),
            paused_fill: rgb(0xB45309).into(),
            primary: rgb(0x3B82F6).into(),
            primary_text: rgb(0x2563EB).into(),
            primary_btn: rgb(0x2563EB).into(),
            on_primary_btn: rgb(0xFFFFFF).into(),
            primary_soft: rgb(0x2563EB).alpha(0.10).into(),
            on_primary_soft: rgb(0x1D4ED8).into(),
            selected_bg: rgb(0x3B82F6).alpha(0.04).into(),
            ring: rgb(0x2563EB).into(),
            success_text: rgb(0x047857).into(),
            success_soft: rgb(0x047857).alpha(0.10).into(),
            on_success_soft: rgb(0x047857).into(),
            warning_text: rgb(0xB45309).into(),
            warning_soft: rgb(0xB45309).alpha(0.10).into(),
            on_warning_soft: rgb(0x92400E).into(),
            danger: rgb(0xEF4444).into(),
            danger_text: rgb(0xDC2626).into(),
            danger_soft: rgb(0xDC2626).alpha(0.10).into(),
            on_danger_soft: rgb(0xB91C1C).into(),
            is_dark: false,
        }
    }

    fn dark() -> Self {
        Self {
            canvas: rgb(0x16181D).into(),
            chrome: rgb(0x1B1D21).into(),
            sidebar: rgb(0x1C1E22).alpha(0.85).into(),
            card: rgb(0x20232A).into(),
            border: rgb(0xFFFFFF).alpha(0.10).into(),
            border_strong: rgb(0x64748B).into(),
            text: rgb(0xE5E7EB).into(),
            muted: rgb(0x9CA3AF).into(),
            faint: rgb(0x8A93A2).into(),
            folder_icon: rgb(0xFBBF24).into(),
            on_folder_tile: rgb(0xFFFFFF).alpha(0.92).into(),
            inset: rgb(0x2A2E37).into(),
            track: rgb(0x8A93A2).alpha(0.18).into(),
            paused_fill: rgb(0xFBBF24).into(),
            primary: rgb(0x3B82F6).into(),
            primary_text: rgb(0x60A5FA).into(),
            primary_btn: rgb(0x2563EB).into(),
            on_primary_btn: rgb(0xFFFFFF).into(),
            primary_soft: rgb(0x60A5FA).alpha(0.16).into(),
            on_primary_soft: rgb(0x60A5FA).into(),
            selected_bg: rgb(0x3B82F6).alpha(0.10).into(),
            ring: rgb(0x60A5FA).into(),
            success_text: rgb(0x34D399).into(),
            success_soft: rgb(0x34D399).alpha(0.16).into(),
            on_success_soft: rgb(0x34D399).into(),
            warning_text: rgb(0xFBBF24).into(),
            warning_soft: rgb(0xFBBF24).alpha(0.16).into(),
            on_warning_soft: rgb(0xFBBF24).into(),
            danger: rgb(0xF87171).into(),
            danger_text: rgb(0xF87171).into(),
            danger_soft: rgb(0xFCA5A5).alpha(0.16).into(),
            on_danger_soft: rgb(0xFCA5A5).into(),
            is_dark: true,
        }
    }

    /// 统一表单和搜索框的内底色，边框和聚焦提示由组件主题控制。
    pub fn input(&self, state: &Entity<InputState>) -> Input {
        let fill = if self.is_dark { 0x1B2230 } else { 0xF8FAFD };
        Input::new(state).bg(rgb(fill)).px(px(10.))
    }

    /// 卡片投影:默认极轻,悬停加深。
    pub fn card_shadow(&self, hovered: bool) -> Vec<BoxShadow> {
        let (dy, blur, alpha) = if hovered {
            (10.0, 28.0, if self.is_dark { 0.45 } else { 0.07 })
        } else {
            (4.0, 20.0, if self.is_dark { 0.35 } else { 0.03 })
        };
        vec![
            BoxShadow::new(px(0.), px(dy), rgb(0x0F172A).alpha(alpha).into()).blur_radius(px(blur)),
        ]
    }

    /// 文件夹图标底色:暖阳黄 / 重要文件夹冰川蓝。
    pub fn folder_tile(&self, important: bool) -> Background {
        if important {
            linear_gradient(
                135.,
                linear_color_stop(rgb(0xBFDBFE), 0.),
                linear_color_stop(rgb(0x60A5FA), 1.),
            )
        } else {
            linear_gradient(
                135.,
                linear_color_stop(rgb(0xFDE68A), 0.),
                linear_color_stop(rgb(0xF59E0B), 1.),
            )
        }
    }
}

pub fn palette(cx: &App) -> Palette {
    if cx.theme().is_dark() {
        Palette::dark()
    } else {
        Palette::light()
    }
}

/// 弹窗表单统一标签列宽(4 个中文字以内)。
pub const FORM_LABEL_W: f32 = 80.;

/// 弹窗/表单统一行:左侧固定宽度标签列,右侧控件列自动撑满,保证各行输入框左右对齐。
pub fn form_row(
    label: Option<&'static str>,
    control: impl IntoElement,
    p: &Palette,
) -> AnyElement {
    let label_el = div()
        .w(px(FORM_LABEL_W))
        .flex_shrink_0()
        .text_size(font::MD)
        .text_color(p.text);
    let label_el = match label {
        Some(text) => label_el.child(text),
        None => label_el,
    };
    h_flex()
        .w_full()
        .gap(space::MD)
        .items_center()
        .child(label_el)
        .child(div().flex_1().min_w_0().child(control))
        .into_any_element()
}

/// 主界面背景与悬浮卡片共用的主题色玻璃材质(配合窗口 Blurred 背景)。
pub fn glass_surface(p: &Palette) -> Background {
    if p.is_dark {
        linear_gradient(
            160.,
            linear_color_stop(rgb(0x1B2230).alpha(0.80), 0.0),
            linear_color_stop(rgb(0x17283F).alpha(0.64), 1.0),
        )
    } else {
        linear_gradient(
            160.,
            linear_color_stop(rgb(0xF8FBFF).alpha(0.84), 0.0),
            linear_color_stop(rgb(0xDDEAFF).alpha(0.66), 1.0),
        )
    }
}

/// 文件类型 → (图标, 柔和底色, 前景色)。下载页与全部文件页共用,
/// 保证视频/音乐/图片/压缩包/程序/表格/PDF/文档/代码等图标与配色一致。
/// 暗色主题下底色退化为前景色的低透明度。
pub fn file_visual(filename: &str, is_dark: bool) -> (IconName, Hsla, Hsla) {
    let ext = filename.rsplit('.').next().unwrap_or("").to_lowercase();
    let (icon, bg, fg): (IconName, u32, u32) = match ext.as_str() {
        "mp4" | "avi" | "mov" | "mkv" | "flv" | "webm" => {
            (IconName::FileVideoCamera, 0xEDE9FE, 0x7C3AED)
        }
        "zip" | "rar" | "7z" | "tar" | "gz" => (IconName::FileArchive, 0xDBEAFE, 0x2563EB),
        "exe" | "msi" | "app" | "apk" | "dmg" | "deb" | "rpm" | "pkg" | "ipa" | "appx" | "msix" => {
            (IconName::AppWindow, 0xFFEDD5, 0xEA580C)
        }
        "pdf" => (IconName::FileText, 0xFEE2E2, 0xDC2626),
        "xls" | "xlsx" | "csv" => (IconName::FileSpreadsheet, 0xD1FAE5, 0x059669),
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" | "bmp" => {
            (IconName::FileImage, 0xFCE7F3, 0xDB2777)
        }
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "m4b" | "m4r" | "ogg" | "oga" | "opus" | "mka" => {
            (IconName::FileMusic, 0xE0F2FE, 0x0284C7)
        }
        "js" | "ts" | "py" | "java" | "cpp" | "rs" | "go" | "json" => {
            (IconName::FileCode, 0xF3E8FF, 0x9333EA)
        }
        "doc" | "docx" | "txt" | "md" | "ppt" | "pptx" => (IconName::FileText, 0xE0E7FF, 0x4F46E5),
        _ => (IconName::FileText, 0xF1F5F9, 0x64748B),
    };
    let fg: Hsla = rgb(fg).into();
    let bg: Hsla = if is_dark {
        fg.alpha(0.16)
    } else {
        rgb(bg).into()
    };
    (icon, bg, fg)
}
