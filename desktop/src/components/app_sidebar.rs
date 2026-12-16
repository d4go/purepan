//! 云盘侧边栏:品牌区、分组导航、设置与存储容量。
//! 导航项使用品牌柔底高亮,分组标签降低视觉层级;底部容量卡片展示用量概览。

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Animation, AnimationExt as _, App, ClickEvent, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    ease_in_out, img, px, relative, rgb,
};
use purepan_backend::netdisk::StorageQuota;

use crate::design::{Palette, font, radius, space};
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

const NAV_GROUPS: &[(&str, &[Nav])] = &[
    ("文件", &[Nav::Files, Nav::Local]),
    (
        "传输",
        &[Nav::Downloads, Nav::Uploads, Nav::Transfers, Nav::CloudDl],
    ),
    (
        "分享与备份",
        &[Nav::Shares, Nav::ShareSync, Nav::AutoBackup],
    ),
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
    let nav_hover_bg = if p.is_dark {
        rgb(0xFFFFFF).alpha(0.06).into()
    } else {
        p.text.alpha(0.05)
    };
    let nav_selected_bg: gpui_kit::Hsla = if p.is_dark {
        rgb(0xFFFFFF).alpha(0.14).into()
    } else {
        rgb(0xFFFFFF).alpha(0.62).into()
    };
    let nav_selected_border: gpui_kit::Hsla = if p.is_dark {
        rgb(0xFFFFFF).alpha(0.18).into()
    } else {
        rgb(0xFFFFFF).alpha(0.78).into()
    };
    let nav_clear_border = gpui_kit::transparent_black();

    let nav_item = |nav: Nav| {
        let selected = nav == current;
        let foreground = if selected { p.primary_text } else { p.muted };
        let icon_color = if selected { p.primary } else { p.muted };
        let hover_bg = if selected {
            nav_selected_bg
        } else {
            nav_hover_bg
        };
        let hover_fg = if selected { p.primary_text } else { p.text };
        h_flex()
            .id(nav.label())
            .h(px(34.))
            .px(space::MD)
            .gap(space::MD)
            .rounded(radius::MD)
            .border_1()
            .border_color(if selected {
                nav_selected_border
            } else {
                nav_clear_border
            })
            .cursor_pointer()
            .text_size(font::MD)
            .text_color(foreground)
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .when(selected, |d| {
                d.bg(nav_selected_bg).font_weight(FontWeight::SEMIBOLD)
            })
            .child(
                Icon::new(nav.icon())
                    .size(px(18.))
                    .flex_shrink_0()
                    .text_color(icon_color),
            )
            .child(div().min_w_0().truncate().child(nav.label()))
            .on_click(on_navigate(nav))
    };

    let nav_groups = v_flex()
        .flex_1()
        .gap(space::MD)
        .children(NAV_GROUPS.iter().map(|(title, group)| {
            v_flex()
                .gap(space::XXS)
                .child(
                    div()
                        .px(space::MD)
                        .pb(space::XS)
                        .text_size(font::XS)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.muted)
                        .child(*title),
                )
                .children(group.iter().copied().map(&nav_item))
        }));

    let brand = h_flex()
        .items_center()
        .gap(px(10.))
        .px(space::MD)
        .h(px(32.))
        .child(img(util::app_logo()).size(px(30.)).flex_shrink_0())
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child("PurePan"),
        );

    v_flex()
        .w(px(220.))
        .h_full()
        .flex_shrink_0()
        // 背景由 AppShell 的左列底色透出;顶部拖拽条浮在内容之上。
        // macOS 红绿灯压在左上角:品牌与首组导航让到它下面,左边缘与第一颗灯对齐;
        // Windows 品牌区与标题栏共享顶部空间，Linux 保留拖拽条高度。
        .pl(if cfg!(target_os = "macos") {
            px(9.)
        } else {
            space::LG
        })
        .pr(space::MD)
        .pt(if cfg!(target_os = "macos") {
            px(36.)
        } else if cfg!(target_os = "windows") {
            space::MD
        } else {
            px(34.)
        })
        .pb(space::MD)
        .gap(space::MD)
        .child(brand)
        .child(nav_groups)
        .child(
            v_flex()
                .gap(space::SM)
                .child(render_storage(storage, p))
                .child(nav_item(Nav::Settings)),
        )
}

fn render_storage(storage: StorageStatus, p: &Palette) -> impl IntoElement {
    let content = match storage {
        StorageStatus::Ready(quota) => {
            let available = quota.total.saturating_sub(quota.used);
            let ratio = if quota.total == 0 {
                0.
            } else {
                (quota.used.min(quota.total) as f64 / quota.total as f64) as f32
            };
            let percent = (ratio * 100.).round() as u32;
            v_flex()
                .gap(px(6.))
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text)
                                .child("网盘空间"),
                        )
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.primary_text)
                                .child(format!("{percent}%")),
                        ),
                )
                .child(div().h(px(5.)).w_full().rounded_full().bg(p.track).child(
                    div().h_full().rounded_full().bg(p.primary).with_animation(
                        "storage-usage-fill",
                        Animation::new(Duration::from_millis(400)).with_easing(ease_in_out),
                        move |fill, progress| fill.w(relative(ratio * progress)),
                    ),
                ))
                .child(
                    h_flex()
                        .justify_between()
                        .gap(space::SM)
                        .text_color(p.muted)
                        .child(format!("可用 {}", util::format_size(available)))
                        .child(format!("已用 {}", util::format_size(quota.used))),
                )
                .into_any_element()
        }
        StorageStatus::Loading => v_flex()
            .gap(px(8.))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text)
                    .child("网盘空间"),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(space::SM)
                    .text_color(p.muted)
                    .child(Spinner::new().with_size(px(12.)).color(p.primary))
                    .child("正在读取容量…"),
            )
            .into_any_element(),
        StorageStatus::Unavailable => v_flex()
            .gap(px(8.))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text)
                    .child("网盘空间"),
            )
            .child(div().text_color(p.muted).child("暂无法获取容量"))
            .into_any_element(),
    };

    let glass_border: gpui_kit::Hsla = if p.is_dark {
        rgb(0xFFFFFF).alpha(0.16).into()
    } else {
        rgb(0xFFFFFF).alpha(0.80).into()
    };
    v_flex()
        .p(space::MD)
        .rounded(radius::LG)
        .bg(p.card.alpha(if p.is_dark { 0.60 } else { 0.66 }))
        .border_1()
        .border_color(glass_border)
        .text_size(font::XS)
        .child(content)
}
