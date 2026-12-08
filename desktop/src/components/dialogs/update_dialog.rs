//! 检查更新对话框:版本说明 → 下载校验 → 安装并重启。

use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Context, FontWeight, IntoElement, ParentElement as _, Render, Styled as _,
    Task, Window, div, px,
};
use purepan_backend::update::{CheckResult, DownloadState, Phase};

use crate::api;
use crate::components::task_ui::{is_active_status, progress_bar};
use crate::design::{self, Palette, font, radius, space};
use crate::state::Backend;
use crate::util;

pub struct UpdateDialog {
    check: Option<CheckResult>,
    progress: Option<DownloadState>,
    checking: bool,
    polling: bool,
    installing: bool,
    /// 检查 / 下载 / 安装失败时的文案。
    error: Option<String>,
    /// 后端判定当前环境无法自动替换时的手动安装提示。
    manual_hint: Option<String>,
    _poll: Option<Task<()>>,
}

impl UpdateDialog {
    /// 打开后自行发起一次检查(设置页「检查更新」入口)。
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut v = Self {
            check: None,
            progress: None,
            checking: false,
            polling: false,
            installing: false,
            error: None,
            manual_hint: None,
            _poll: None,
        };
        v.run_check(cx);
        v
    }

    /// 已经拿到检查结果(启动自动检查入口),直接展示。
    pub fn with_result(result: CheckResult) -> Self {
        Self {
            check: Some(result),
            progress: None,
            checking: false,
            polling: false,
            installing: false,
            error: None,
            manual_hint: None,
            _poll: None,
        }
    }

    fn run_check(&mut self, cx: &mut Context<Self>) {
        self.checking = true;
        self.error = None;
        cx.notify();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let a = api.clone();
            let version = env!("CARGO_PKG_VERSION").to_string();
            let r = api::call_api(&rt, move || async move { a.check_update(version).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.checking = false;
                match r {
                    Ok(result) => this.check = Some(result),
                    Err(e) => this.error = Some(e.message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_download(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.manual_hint = None;
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let a = api.clone();
            let r = api::call_api(&rt, move || async move { a.start_update_download().await }).await;
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(state) => {
                        this.progress = Some(state);
                        this.start_poll(cx);
                    }
                    Err(e) => this.error = Some(e.message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_poll(&mut self, cx: &mut Context<Self>) {
        self.polling = true;
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                let a = api.clone();
                let Ok(state) =
                    api::call_api(&rt, move || async move { a.update_download_progress().await })
                        .await
                else {
                    continue;
                };
                let finished =
                    matches!(state.phase, Some(Phase::Ready | Phase::Failed | Phase::Idle));
                let keep = this
                    .update(cx, |this, cx| {
                        this.progress = Some(state);
                        cx.notify();
                        this.polling
                    })
                    .unwrap_or(false);
                if !keep || finished {
                    break;
                }
            }
        }));
    }

    fn cancel_download(&mut self, cx: &mut Context<Self>) {
        self.polling = false;
        self.progress = None;
        cx.notify();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let a = api.clone();
            let _ =
                api::call_api(&rt, move || async move { a.cancel_update_download().await }).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        if self.installing {
            return;
        }
        self.installing = true;
        self.error = None;
        cx.notify();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let a = api.clone();
            let r = api::call_api(&rt, move || async move { a.install_update().await }).await;
            let _ = this.update(cx, |this, cx| {
                this.installing = false;
                match r {
                    // 安装流程已脱离当前进程,立即退出把可执行文件与单实例锁让出来。
                    Ok(outcome) if outcome.restarted => cx.quit(),
                    Ok(outcome) => this.manual_hint = Some(outcome.message),
                    Err(e) => this.error = Some(e.message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn release_url(&self) -> Option<String> {
        self.check
            .as_ref()
            .map(|c| c.release_url.clone())
            .filter(|u| !u.is_empty())
    }

    fn open_release_page(&self) {
        if let Some(url) = self.release_url() {
            let _ = open::that(url);
        }
    }

    fn open_download_dir(&self) {
        let Some(path) = self.progress.as_ref().and_then(|s| s.file_path.clone()) else {
            return;
        };
        if let Some(dir) = std::path::Path::new(&path).parent() {
            let _ = open::that(dir);
        }
    }

    fn notes(&self, p: &Palette) -> AnyElement {
        let content = self
            .check
            .as_ref()
            .map(|c| c.notes.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "无更新说明".to_string());
        div()
            .max_h(px(220.))
            .overflow_y_scrollbar()
            .p(space::MD)
            .rounded(radius::MD)
            .bg(p.inset)
            .text_size(font::SM)
            .text_color(p.muted)
            .child(content)
            .into_any_element()
    }

    fn body(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = design::palette(cx);
        let mut rows: Vec<AnyElement> = Vec::new();

        if self.checking {
            rows.push(
                h_flex()
                    .gap(space::SM)
                    .items_center()
                    .child(Spinner::new().with_size(px(16.)).color(p.primary))
                    .child(line("正在检查更新…", &p, false))
                    .into_any_element(),
            );
            return rows;
        }

        let Some(check) = self.check.as_ref() else {
            rows.push(line("无法获取更新信息", &p, true));
            if let Some(err) = &self.error {
                rows.push(error_line(err.clone(), &p));
            }
            return rows;
        };

        if !check.has_update {
            rows.push(line(
                format!("已是最新版本 v{}", check.current_version),
                &p,
                true,
            ));
            return rows;
        }

        rows.push(line(
            format!(
                "发现新版本 v{}（当前 v{}）",
                check.latest_version, check.current_version
            ),
            &p,
            true,
        ));

        let phase = self.progress.as_ref().and_then(|s| s.phase);
        match phase {
            Some(Phase::Downloading | Phase::Verifying) => {
                let st = self.progress.clone().unwrap_or_default();
                let pct = if st.total > 0 {
                    st.received as f32 / st.total as f32
                } else {
                    0.0
                };
                rows.push(progress_bar(pct, p.primary, p.track));
                rows.push(line(
                    format!(
                        "{} / {} · {}",
                        util::format_size(st.received),
                        util::format_size(st.total),
                        util::format_speed(st.speed_bps)
                    ),
                    &p,
                    false,
                ));
                if phase == Some(Phase::Verifying) {
                    rows.push(line("正在校验安装包…", &p, false));
                }
            }
            Some(Phase::Ready) => {
                rows.push(line("更新包已下载并校验完成", &p, false));
                if has_active_tasks(cx) {
                    rows.push(line(
                        "当前有下载或上传任务正在进行，安装重启会中断它们。",
                        &p,
                        false,
                    ));
                }
            }
            Some(Phase::Failed) => {
                let msg = self
                    .progress
                    .as_ref()
                    .and_then(|s| s.error.clone())
                    .unwrap_or_else(|| "下载失败".into());
                rows.push(error_line(format!("下载失败：{msg}"), &p));
            }
            _ => {
                if self.manual_hint.is_none() {
                    rows.push(self.notes(&p));
                    if check.asset_name.is_none() {
                        rows.push(line(
                            "当前平台暂无安装包，请前往下载页手动安装。",
                            &p,
                            false,
                        ));
                    }
                }
            }
        }

        if let Some(hint) = &self.manual_hint {
            rows.push(error_line(format!("无法自动更新：{hint}"), &p));
        }
        if let Some(err) = &self.error {
            rows.push(error_line(err.clone(), &p));
        }
        rows
    }

    fn footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let phase = self.progress.as_ref().and_then(|s| s.phase);
        let mut buttons: Vec<AnyElement> = Vec::new();

        if !self.checking {
            if self.manual_hint.is_some() {
                buttons.push(
                    Button::new("upd-open-dir")
                        .label("打开下载目录")
                        .on_click(cx.listener(|this, _, _, cx| this.open_download_dir()))
                        .into_any_element(),
                );
            } else {
                match phase {
                    Some(Phase::Downloading) => buttons.push(
                        Button::new("upd-cancel")
                            .label("取消下载")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_download(cx)))
                            .into_any_element(),
                    ),
                    Some(Phase::Verifying) => {}
                    Some(Phase::Ready) => {
                        buttons.push(
                            Button::new("upd-later")
                                .ghost()
                                .label("稍后")
                                .on_click(|_, w, cx| w.close_dialog(cx))
                                .into_any_element(),
                        );
                        buttons.push(
                            Button::new("upd-install")
                                .primary()
                                .label(if self.installing {
                                    "正在安装…"
                                } else {
                                    "安装并重启"
                                })
                                .on_click(cx.listener(|this, _, _, cx| this.install(cx)))
                                .into_any_element(),
                        );
                    }
                    Some(Phase::Failed) => buttons.push(
                        Button::new("upd-retry")
                            .label("重试")
                            .on_click(cx.listener(|this, _, _, cx| this.start_download(cx)))
                            .into_any_element(),
                    ),
                    _ => match self.check.as_ref() {
                        Some(check) if check.has_update && check.asset_name.is_some() => {
                            buttons.push(
                                Button::new("upd-later")
                                    .ghost()
                                    .label("稍后")
                                    .on_click(|_, w, cx| w.close_dialog(cx))
                                    .into_any_element(),
                            );
                            buttons.push(
                                Button::new("upd-download")
                                    .primary()
                                    .label("立即更新")
                                    .on_click(cx.listener(|this, _, _, cx| this.start_download(cx)))
                                    .into_any_element(),
                            );
                        }
                        Some(_) => {}
                        None => buttons.push(
                            Button::new("upd-recheck")
                                .label("重试")
                                .on_click(cx.listener(|this, _, _, cx| this.run_check(cx)))
                                .into_any_element(),
                        ),
                    },
                }
            }
        }

        // 下载/校验/待安装期间不提供「前往下载页」与「关闭」,避免中断流程。
        let busy = self.manual_hint.is_none()
            && matches!(
                phase,
                Some(Phase::Downloading | Phase::Verifying | Phase::Ready)
            );
        if !busy {
            if self.release_url().is_some() {
                buttons.push(
                    Button::new("upd-release")
                        .ghost()
                        .label("前往下载页")
                        .on_click(cx.listener(|this, _, _, cx| this.open_release_page()))
                        .into_any_element(),
                );
            }
            buttons.push(
                Button::new("upd-close")
                    .ghost()
                    .label("关闭")
                    .on_click(|_, w, cx| w.close_dialog(cx))
                    .into_any_element(),
            );
        }

        h_flex()
            .gap(space::SM)
            .justify_end()
            .children(buttons)
            .into_any_element()
    }
}

impl Render for UpdateDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap(space::MD)
            .child(v_flex().gap(space::SM).children(self.body(cx)))
            .child(self.footer(cx))
    }
}

fn line(content: impl Into<String>, p: &Palette, strong: bool) -> AnyElement {
    div()
        .text_size(if strong { font::MD } else { font::SM })
        .font_weight(if strong {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .text_color(if strong { p.text } else { p.muted })
        .child(content.into())
        .into_any_element()
}

fn error_line(content: impl Into<String>, p: &Palette) -> AnyElement {
    div()
        .p(space::SM)
        .rounded(radius::MD)
        .bg(p.danger_soft)
        .text_size(font::SM)
        .text_color(p.on_danger_soft)
        .child(content.into())
        .into_any_element()
}

fn has_active_tasks(cx: &App) -> bool {
    let cache = cx.global::<crate::state::TaskCache>();
    cache
        .downloads
        .values()
        .chain(cache.uploads.values())
        .filter_map(|v| v.get("status").and_then(|s| s.as_str()))
        .any(is_active_status)
}
