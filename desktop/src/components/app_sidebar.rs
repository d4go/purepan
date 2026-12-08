//! 云盘侧边栏:分组导航、设置与存储容量。
//! 导航项使用圆角整行高亮,选中时同步加深图标和文字。

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Animation, AnimationExt as _, App, ClickEvent, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, ease_in_out, img,
    px, relative,
};
use purepan_backend::netdisk::StorageQuota;

use crate::design::{Palette, font, icon, radius, space};
use crate::util;

/// 主导航页面。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Nav {
    Files,
    Local,
    Downloads,
    Uploads,
    Transfers,
    CloudDl,
    ShareSync,
    AutoBackup,
    Shares,
    Settings,
}

const NAV_GROUPS: &[&[Nav]] = &[
    &[Nav::Files, Nav::Local],
    &[Nav::Downloads, Nav::Uploads, Nav::Transfers, Nav::CloudDl],
    &[Nav::Shares, Nav::ShareSync, Nav::AutoBackup],
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StorageStatus {
    Loading,
    Ready(StorageQuota),
    Unavailable,
}

impl Nav {
    pub fn label(self) -> &'static str {
        match self {
            Nav::Files => "全部文件",
            Nav::Local => "本地文件",
            Nav::Downloads => "下载",
            Nav::Uploads => "上传",
            Nav::Transfers => "转存",
            Nav::CloudDl => "离线下载",
            Nav::ShareSync => "分享同步",
            Nav::AutoBackup => "自动备份",
            Nav::Shares => "分享管理",
            Nav::Settings => "设置",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Nav::Files => IconName::Folder,
            Nav::Local => IconName::HardDrive,
            Nav::Downloads => IconName::Download,
            Nav::Uploads => IconName::Upload,
            Nav::Transfers => IconName::FolderInput,
            Nav::CloudDl => IconName::CloudDownload,
            Nav::ShareSync => IconName::FolderSync,
            Nav::AutoBackup => IconName::RefreshCw,
            Nav::Shares => IconName::Share2,
            Nav::Settings => IconName::Settings,
        }
    }
}

pub fn build<G>(
    current: Nav,
    palette: &Palette,
    storage: StorageStatus,
    on_navigate: impl Fn(Nav) -> G,
) -> impl IntoElement
where
    G: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
{
    let p = palette;
    let nav_hover_bg = p.text.alpha(0.05);
    let nav_selected_bg = p.text.alpha(0.09);

    let nav_item = |nav: Nav| {
        let selected = nav == current;
        let foreground = if selected { p.text } else { p.muted };
        let hover_bg = if selected { nav_selected_bg } else { nav_hover_bg };
        h_flex()
            .id(nav.label())
            .h(px(36.))
            .px(space::MD)
            .gap(space::MD)
            .rounded(radius::MD)
            .cursor_pointer()
            .text_size(font::MD)
            .text_color(foreground)
            .hover(|s| s.bg(hover_bg))
            .when(selected, |d| d.bg(nav_selected_bg).font_weight(FontWeight::SEMIBOLD))
            .child(
                Icon::new(nav.icon())
                    .size(icon::MD)
                    .flex_shrink_0()
                    .text_color(foreground),
            )
            .child(div().truncate().child(nav.label()))
            .on_click(on_navigate(nav))
    };

    let nav_groups = v_flex()
        .flex_1()
        .gap(space::LG)
        .children(NAV_GROUPS.iter().map(|group| {
            v_flex()
                .gap(space::XXS)
                .children(group.iter().copied().map(&nav_item))
        }));

    let brand = h_flex()
        .items_center()
        .gap(space::SM)
        .px(space::MD)
        .child(img(util::app_logo()).size(px(28.)).rounded(radius::SM))
        .child(
            div()
                .text_size(font::SM)
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.muted)
                .child("PurePan"),
        );

    v_flex()
        .w(px(220.))
        .h_full()
        .flex_shrink_0()
        // 背景由 AppShell 的左列底色透出;顶部拖拽条浮在内容之上。
        // macOS 红绿灯压在左上角:首组导航让到它下面,左边缘与第一颗灯对齐;
        // 其余平台没有红绿灯,顶部与右侧面板顶边对齐,保持常规内边距。
        .pl(if cfg!(target_os = "macos") {
            px(9.)
        } else {
            space::LG
        })
        .pr(space::LG)
        .pt(if cfg!(target_os = "macos") {
            px(40.)
        } else {
            px(6.)
        })
        .pb(space::XL)
        .gap(space::XL)
        .child(brand)
        .child(nav_groups)
        .child(
            v_flex()
                .gap(space::LG)
                .child(render_storage(storage, p))
                .child(nav_item(Nav::Settings)),
        )
}

fn render_storage(storage: StorageStatus, p: &Palette) -> impl IntoElement {
    let details = match storage {
        StorageStatus::Ready(quota) => {
            let available = quota.total.saturating_sub(quota.used);
            let ratio = if quota.total == 0 {
                0.
            } else {
                (quota.used.min(quota.total) as f64 / quota.total as f64) as f32
            };
            v_flex()
                .gap(space::SM)
                .child(
                    div().h(px(3.)).w_full().rounded_full().bg(p.border).child(
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(p.primary)
                            .with_animation(
                                "storage-usage-fill",
                                Animation::new(Duration::from_millis(400)).with_easing(ease_in_out),
                                move |fill, progress| fill.w(relative(ratio * progress)),
                            ),
                    ),
                )
                .child(
                    h_flex()
                        .justify_between()
                        .gap(space::SM)
                        .child(format!("可用 {}", util::format_size(available)))
                        .child(format!("已用 {}", util::format_size(quota.used))),
                )
                .into_any_element()
        }
        StorageStatus::Loading => h_flex()
            .gap(space::SM)
            .child(Spinner::new().with_size(px(12.)).color(p.primary))
            .child("正在读取容量…")
            .into_any_element(),
        StorageStatus::Unavailable => div().child("暂无法获取容量").into_any_element(),
    };

    v_flex()
        .gap(space::SM)
        .p(space::MD)
        .rounded(radius::LG)
        .bg(p.card)
        .border(px(1.))
        .border_color(p.border)
        .text_size(font::XS)
        .text_color(p.muted)
        .child(div().font_weight(FontWeight::MEDIUM).child("网盘空间"))
        .child(details)
}
