//! 系统设置页:账号、下载/上传、安全与网络、窗口与关于。

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, ClickEvent, Context, Div, Entity,
    Focusable as _, FontWeight, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, Render, RenderImage, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, Subscription, Window, div, img, px,
};
use serde_json::{Value, json};

use crate::api::autobackup::EncryptionStatusResponse;
use crate::api::dto::AccountSummary;
use crate::api::{self};
use crate::app::AppController;
use crate::bridge::{EventHub, ToastKind, UiEvent};
use crate::components::dialogs::file_picker::{LocalFilePicker, PickerMode};
use crate::components::dialogs::update_dialog::UpdateDialog;
use crate::components::toast;
use crate::design::{self, Palette, font, icon, radius, space};
use crate::state::{Backend, ThemePref};
use crate::util;

pub struct SettingsView {
    controller: Entity<AppController>,
    config: Value,
    accounts: Vec<AccountSummary>,
    avatars: HashMap<u64, Arc<RenderImage>>,
    enc: Option<EncryptionStatusResponse>,
    proxy_status: String,
    // 编辑态
    download_dir: Entity<InputState>,
    dl_threads: Entity<InputState>,
    dl_concurrent: Entity<InputState>,
    dl_retries: Entity<InputState>,
    ul_threads: Entity<InputState>,
    ul_concurrent: Entity<InputState>,
    ul_retries: Entity<InputState>,
    ask_each_time: bool,
    skip_hidden: bool,
    close_behavior: usize, // 0=close,1=minimize_to_tray（后台运行）
    theme: usize,          // 0=light,1=dark,2=system
    show_minimized_progress: bool,
    check_update_on_startup: bool,
    saving: bool,
    action_busy: Option<String>,
    dirty: bool,
    window_handle: AnyWindowHandle,
    _subscriptions: Vec<Subscription>,
}

fn card(p: &Palette) -> Div {
    v_flex()
        .w_full()
        .rounded(radius::LG)
        .bg(p.card)
        .border_1()
        .border_color(p.border)
        .overflow_hidden()
}

fn divider(p: &Palette) -> Div {
    div().h(px(1.)).w_full().bg(p.border)
}

fn row_divider(p: &Palette) -> Div {
    div().h(px(1.)).mx(px(20.)).bg(p.border)
}

fn section_header(
    icon: IconName,
    title: &str,
    subtitle: &str,
    p: &Palette,
    action: Option<AnyElement>,
) -> AnyElement {
    h_flex()
        .w_full()
        .items_center()
        .gap(space::MD)
        .px(px(20.))
        .py(space::MD)
        .child(
            div()
                .size(px(32.))
                .flex_shrink_0()
                .rounded(radius::MD)
                .bg(p.primary_soft)
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(icon).size(icon::SM).text_color(p.primary)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(1.))
                .child(
                    div()
                        .text_size(font::MD)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .text_size(font::XS)
                        .text_color(p.muted)
                        .child(subtitle.to_string()),
                ),
        )
        .when_some(action, |d, action| d.child(action))
        .into_any_element()
}

fn setting_row(
    p: &Palette,
    label: &str,
    hint: Option<&str>,
    control: impl IntoElement,
) -> AnyElement {
    h_flex()
        .w_full()
        .items_center()
        .gap(space::LG)
        .px(px(20.))
        .py(px(14.))
        .min_h(px(60.))
        .child(
            v_flex()
                .w(px(210.))
                .flex_shrink_0()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(font::SM)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text)
                        .child(label.to_string()),
                )
                .when_some(hint, |d, hint| {
                    d.child(
                        div()
                            .text_size(font::XS)
                            .text_color(p.muted)
                            .child(hint.to_string()),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(space::SM)
                .child(control),
        )
        .into_any_element()
}

fn status_pill(label: &str, bg: gpui_kit::Hsla, fg: gpui_kit::Hsla) -> AnyElement {
    div()
        .px(space::SM)
        .py(px(2.))
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_size(font::XS)
        .font_weight(FontWeight::MEDIUM)
        .child(label.to_string())
        .into_any_element()
}

fn segmented(p: &Palette, items: Vec<AnyElement>) -> AnyElement {
    h_flex()
        .gap(px(2.))
        .p(px(3.))
        .rounded(radius::MD)
        .bg(p.inset)
        .border_1()
        .border_color(p.border)
        .children(items)
        .into_any_element()
}

fn num_field(label: &str, input: &Entity<InputState>, p: &Palette) -> AnyElement {
    h_flex()
        .gap(space::SM)
        .items_center()
        .child(
            div()
                .text_size(font::XS)
                .text_color(p.muted)
                .child(label.to_string()),
        )
        .child(Input::new(input).w(px(72.)))
        .into_any_element()
}

fn avatar(name: &str, p: &Palette) -> AnyElement {
    let initial = name
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".into());
    div()
        .size(px(40.))
        .flex_shrink_0()
        .rounded_full()
        .bg(p.primary_soft)
        .text_color(p.on_primary_soft)
        .text_size(font::MD)
        .font_weight(FontWeight::SEMIBOLD)
        .flex()
        .items_center()
        .justify_center()
        .child(initial)
        .into_any_element()
}

fn seg_item<G>(label: &'static str, selected: bool, p: &Palette, handler: G) -> AnyElement
where
    G: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
{
    let fg = if selected { p.text } else { p.muted };
    let hover_fg = p.text;
    h_flex()
        .id(label)
        .h(px(28.))
        .px(space::MD)
        .rounded(radius::SM)
        .cursor_pointer()
        .text_size(font::SM)
        .font_weight(if selected {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(fg)
        .hover(move |s| s.text_color(hover_fg))
        .when(selected, |d| d.bg(p.card).border_1().border_color(p.border))
        .child(label)
        .on_click(handler)
        .into_any_element()
}

impl SettingsView {
    pub fn new(
        controller: Entity<AppController>,
        hub: Entity<EventHub>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut mk = |cx: &mut Context<Self>, ph: &str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(ph))
        };
        let download_dir = mk(cx, "下载目录");
        let dl_threads = mk(cx, "下载线程");
        let dl_concurrent = mk(cx, "并发任务");
        let dl_retries = mk(cx, "重试次数");
        let ul_threads = mk(cx, "上传线程");
        let ul_concurrent = mk(cx, "并发任务");
        let ul_retries = mk(cx, "重试次数");
        let sub = cx.subscribe(&hub, |this, _, ev, cx| {
            if matches!(ev, UiEvent::AccountChanged { .. }) {
                this.load_accounts(cx);
            }
        });
        // 输入框失焦 / 回车时自动保存(仅在用户实际编辑后)
        let mut subs = vec![sub];
        let inputs = [
            download_dir.clone(),
            dl_threads.clone(),
            dl_concurrent.clone(),
            dl_retries.clone(),
            ul_threads.clone(),
            ul_concurrent.clone(),
            ul_retries.clone(),
        ];
        for input in inputs {
            let input_for_cb = input.clone();
            subs.push(
                cx.subscribe_in(&input, window, move |this, _, ev, window, cx| match ev {
                    InputEvent::Change => {
                        if input_for_cb.read(cx).focus_handle(cx).is_focused(window) {
                            this.dirty = true;
                        }
                    }
                    InputEvent::Blur | InputEvent::PressEnter { .. } => {
                        if this.dirty {
                            this.save(cx);
                        }
                    }
                    _ => {}
                }),
            );
        }
        let mut v = Self {
            controller,
            config: Value::Null,
            accounts: Vec::new(),
            avatars: HashMap::new(),
            enc: None,
            proxy_status: String::new(),
            download_dir,
            dl_threads,
            dl_concurrent,
            dl_retries,
            ul_threads,
            ul_concurrent,
            ul_retries,
            ask_each_time: false,
            skip_hidden: false,
            close_behavior: 0,
            theme: 2,
            show_minimized_progress: false,
            check_update_on_startup: true,
            saving: false,
            action_busy: None,
            dirty: false,
            window_handle: window.window_handle(),
            _subscriptions: subs,
        };
        v.load_all(cx);
        v
    }

    fn toast(&self, cx: &mut Context<Self>, kind: ToastKind, msg: impl Into<String>) {
        let msg = msg.into();
        let wh = self.window_handle;
        let _ = wh.update(cx, |_, w, cx| toast::show(w, cx, kind, msg.clone()));
    }

    fn load_all(&mut self, cx: &mut Context<Self>) {
        self.load_accounts(cx);
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let a = api.clone();
            let cfg = api::call_api(&rt, move || async move { a.get_config().await }).await;
            let a2 = api.clone();
            let enc = api::call_api(&rt, move || async move { a2.encryption_status().await })
                .await
                .ok();
            let a3 = api.clone();
            let proxy = api::call_api(&rt, move || async move { a3.get_proxy_status().await })
                .await
                .ok();
            let _ = this.update(cx, |this, cx| {
                if let Ok(c) = cfg {
                    this.config = serde_json::to_value(&c).unwrap_or(Value::Null);
                    this.populate_inputs(cx);
                }
                this.enc = enc;
                if let Some(p) = proxy {
                    this.proxy_status = p.status.as_str().unwrap_or("").to_string();
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_accounts(&mut self, cx: &mut Context<Self>) {
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let a = api.clone();
            let r = api::call_api(&rt, move || async move { a.list_accounts().await }).await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(resp) = r {
                    this.accounts = resp.accounts;
                    this.load_avatars(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 后台拉取账号头像(复用后端代理),解码后按 uid 缓存。
    fn load_avatars(&mut self, cx: &mut Context<Self>) {
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        let targets: Vec<(u64, String)> = self
            .accounts
            .iter()
            .filter_map(|a| a.avatar_url.clone().map(|u| (a.uid, u)))
            .filter(|(uid, _)| !self.avatars.contains_key(uid))
            .collect();
        for (uid, url) in targets {
            let (rt, api) = (rt.clone(), api.clone());
            cx.spawn(async move |this, cx| {
                let a = api.clone();
                let r = api::call_api(&rt, move || async move { a.fetch_avatar(&url).await }).await;
                if let Ok(bytes) = r {
                    if let Some(image) = util::decode_image_bytes(&bytes) {
                        let _ = this.update(cx, |this, cx| {
                            this.avatars.insert(uid, image);
                            cx.notify();
                        });
                    }
                }
            })
            .detach();
        }
    }

    fn populate_inputs(&mut self, cx: &mut Context<Self>) {
        let g = |path: &[&str]| -> String {
            let mut v = &self.config;
            for k in path {
                v = v.get(k).unwrap_or(&Value::Null);
            }
            match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => String::new(),
            }
        };
        self.ask_each_time = self.config["download"]["ask_each_time"]
            .as_bool()
            .unwrap_or(false);
        self.skip_hidden = self.config["upload"]["skip_hidden_files"]
            .as_bool()
            .unwrap_or(false);
        self.close_behavior =
            if self.config["ui"]["close_behavior"].as_str() == Some("minimize_to_tray") {
                1
            } else {
                0
            };
        self.theme = match self.config["ui"]["theme"].as_str() {
            Some("light") => 0,
            Some("dark") => 1,
            _ => 2,
        };
        self.check_update_on_startup = self.config["ui"]["check_update_on_startup"]
            .as_bool()
            .unwrap_or(true);
        self.show_minimized_progress = self.config["ui"]["show_minimized_progress"]
            .as_bool()
            .unwrap_or(false);
        let vals = [
            (self.download_dir.clone(), g(&["download", "download_dir"])),
            (
                self.dl_threads.clone(),
                g(&["download", "max_global_threads"]),
            ),
            (
                self.dl_concurrent.clone(),
                g(&["download", "max_concurrent_tasks"]),
            ),
            (self.dl_retries.clone(), g(&["download", "max_retries"])),
            (
                self.ul_threads.clone(),
                g(&["upload", "max_global_threads"]),
            ),
            (
                self.ul_concurrent.clone(),
                g(&["upload", "max_concurrent_tasks"]),
            ),
            (self.ul_retries.clone(), g(&["upload", "max_retries"])),
        ];
        let wh = self.window_handle;
        let _ = wh.update(cx, move |_, window, cx| {
            for (input, val) in vals {
                input.update(cx, |s, cx| s.set_value(val.clone(), window, cx));
            }
        });
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let rd = |e: &Entity<InputState>| e.read(cx).value().trim().to_string();
        let new_dir = rd(&self.download_dir);
        let new_dir_state = new_dir.clone();
        let dir_changed = self.config["download"]["download_dir"]
            .as_str()
            .map(str::trim)
            != Some(new_dir.as_str());
        let mut cfg = self.config.clone();
        cfg["download"]["download_dir"] = json!(new_dir);
        cfg["download"]["ask_each_time"] = json!(self.ask_each_time);
        if let Ok(n) = rd(&self.dl_threads).parse::<u64>() {
            cfg["download"]["max_global_threads"] = json!(n);
        }
        if let Ok(n) = rd(&self.dl_concurrent).parse::<u64>() {
            cfg["download"]["max_concurrent_tasks"] = json!(n);
        }
        if let Ok(n) = rd(&self.dl_retries).parse::<u64>() {
            cfg["download"]["max_retries"] = json!(n);
        }
        if let Ok(n) = rd(&self.ul_threads).parse::<u64>() {
            cfg["upload"]["max_global_threads"] = json!(n);
        }
        if let Ok(n) = rd(&self.ul_concurrent).parse::<u64>() {
            cfg["upload"]["max_concurrent_tasks"] = json!(n);
        }
        if let Ok(n) = rd(&self.ul_retries).parse::<u64>() {
            cfg["upload"]["max_retries"] = json!(n);
        }
        cfg["upload"]["skip_hidden_files"] = json!(self.skip_hidden);
        cfg["ui"]["close_behavior"] = json!(if self.close_behavior == 1 {
            "minimize_to_tray"
        } else {
            "close"
        });
        cfg["ui"]["theme"] = json!(match self.theme {
            0 => "light",
            1 => "dark",
            _ => "system",
        });
        cfg["ui"]["check_update_on_startup"] = json!(self.check_update_on_startup);
        let show_minimized_progress = self.show_minimized_progress;
        cfg["ui"]["show_minimized_progress"] = json!(show_minimized_progress);
        self.saving = true;
        cx.notify();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let (a, c) = (api.clone(), cfg.clone());
            let r = api::call_api(&rt, move || async move { a.update_config_value(c).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                match r {
                    Ok(_) => {
                        this.dirty = false;
                        this.config["download"]["download_dir"] = json!(new_dir_state);
                        this.config["ui"]["show_minimized_progress"] =
                            json!(show_minimized_progress);
                        this.controller.update(cx, |controller, _| {
                            controller.set_minimized_progress(show_minimized_progress);
                        });
                        if dir_changed {
                            // 本地文件视图是缓存复用的，需通知它重新解析下载根目录。
                            let hub = this.controller.read(cx).hub.clone();
                            hub.update(cx, |_, cx| cx.emit(UiEvent::DownloadDirChanged));
                        }
                        this.toast(cx, ToastKind::Success, "设置已保存");
                    }
                    Err(e) => {
                        this.show_minimized_progress = this.config["ui"]["show_minimized_progress"]
                            .as_bool()
                            .unwrap_or(false);
                        this.toast(cx, ToastKind::Error, e.message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_theme(&self, cx: &mut Context<Self>) {
        let pref = match self.theme {
            0 => ThemePref::Light,
            1 => ThemePref::Dark,
            _ => ThemePref::System,
        };
        crate::theme::apply_pref(pref, cx);
    }

    fn switch_account(&mut self, uid: u64, cx: &mut Context<Self>) {
        if self.action_busy.is_some() { return; }
        self.action_busy = Some(format!("switch:{uid}"));
        cx.notify();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let a = api.clone();
            let r = api::call_api(&rt, move || async move { a.switch_account(uid).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = None;
                if let Err(e) = r {
                    this.toast(cx, ToastKind::Error, e.message());
                } else {
                    this.load_accounts(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn delete_account(&mut self, uid: u64, cx: &mut Context<Self>) {
        if self.action_busy.is_some() { return; }
        self.action_busy = Some(format!("del-account:{uid}"));
        cx.notify();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let a = api.clone();
            let r = api::call_api(
                &rt,
                move || async move { a.delete_account(uid, true).await },
            )
            .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = None;
                if let Err(e) = r {
                    this.toast(cx, ToastKind::Error, e.message());
                } else {
                    this.load_accounts(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn gen_key(&mut self, cx: &mut Context<Self>) {
        if self.action_busy.is_some() { return; }
        self.action_busy = Some("gen-key".into());
        cx.notify();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let a = api.clone();
            let r = api::call_api(&rt, move || async move {
                a.generate_encryption_key(Some("aes-256-gcm")).await
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = None;
                match r {
                    Ok(_) => {
                        this.toast(cx, ToastKind::Success, "密钥已生成");
                        this.load_all(cx);
                    }
                    Err(e) => this.toast(cx, ToastKind::Error, e.message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn export_key(&mut self, cx: &mut Context<Self>) {
        if self.action_busy.is_some() { return; }
        self.action_busy = Some("export-key".into());
        cx.notify();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        let wh = self.window_handle;
        cx.spawn(async move |this, cx| {
            let a = api.clone();
            let r =
                api::call_api(&rt, move || async move { a.export_encryption_key().await }).await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = None;
                match r {
                    Ok(key) => {
                        let _ = wh.update(cx, |_, w, cx| {
                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(key.clone()));
                        });
                        this.toast(cx, ToastKind::Success, "密钥已复制到剪贴板");
                    }
                    Err(e) => this.toast(cx, ToastKind::Error, e.message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn delete_key(&mut self, cx: &mut Context<Self>) {
        if self.action_busy.is_some() { return; }
        self.action_busy = Some("del-key".into());
        cx.notify();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let a = api.clone();
            let r = api::call_api(
                &rt,
                move || async move { a.delete_encryption_key(true).await },
            )
            .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = None;
                if let Err(e) = r {
                    this.toast(cx, ToastKind::Error, e.message());
                } else {
                    this.toast(cx, ToastKind::Success, "密钥已删除");
                    this.load_all(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn test_proxy(&mut self, cx: &mut Context<Self>) {
        if self.action_busy.is_some() { return; }
        self.action_busy = Some("test-proxy".into());
        cx.notify();
        let proxy: purepan_backend::common::ProxyConfig =
            serde_json::from_value(self.config["network"]["proxy"].clone()).unwrap_or_default();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let (a, p) = (api.clone(), proxy.clone());
            let r = api::call_api(&rt, move || async move { a.test_proxy(&p).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = None;
                match r {
                    Ok(resp) if resp.success => this.toast(
                        cx,
                        ToastKind::Success,
                        format!("代理正常 ({}ms)", resp.latency_ms.unwrap_or(0)),
                    ),
                    Ok(resp) => this.toast(
                        cx,
                        ToastKind::Error,
                        resp.error.unwrap_or_else(|| "代理失败".into()),
                    ),
                    Err(e) => this.toast(cx, ToastKind::Error, e.message()),
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn account_avatar(&self, account: &AccountSummary, p: &Palette) -> AnyElement {
        if let Some(image) = self.avatars.get(&account.uid) {
            img(image.clone())
                .size(px(40.))
                .rounded_full()
                .object_fit(ObjectFit::Cover)
                .border_1()
                .border_color(p.border)
                .into_any_element()
        } else {
            let name = account
                .nickname
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| account.username.clone());
            avatar(&name, p)
        }
    }

    fn pick_download_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        let on_confirm: Rc<dyn Fn(Vec<String>, &mut Window, &mut App)> =
            Rc::new(move |paths, window, cx| {
                if let Some(dir) = paths.first().cloned() {
                    let _ = view.update(cx, move |v, cx| {
                        v.download_dir
                            .update(cx, |s, cx| s.set_value(dir.clone(), window, cx));
                        v.dirty = true;
                        v.save(cx);
                        cx.notify();
                    });
                }
            });
        let picker =
            cx.new(|cx| LocalFilePicker::new(PickerMode::Directory, None, on_confirm, window, cx));
        window.open_dialog(cx, move |d: Dialog, _, _| {
            d.title("选择下载目录")
                .width(px(640.))
                .child(picker.clone())
        });
    }

    fn open_update_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.new(UpdateDialog::new);
        window.open_dialog(cx, move |d: Dialog, _, _| {
            d.title("检查更新").width(px(520.)).child(dialog.clone())
        });
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = design::palette(cx);

        let header = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                v_flex()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(font::LG)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child("设置"),
                    )
                    .child(
                        div()
                            .text_size(font::XS)
                            .text_color(p.muted)
                            .child("管理账号、下载上传、安全与窗口偏好"),
                    ),
            )
            .child(if self.saving {
                h_flex()
                    .items_center()
                    .gap(space::XS)
                    .px(space::MD)
                    .py(px(5.))
                    .rounded_full()
                    .bg(p.primary_soft)
                    .text_size(font::XS)
                    .text_color(p.on_primary_soft)
                    .child(Spinner::new().with_size(px(12.)).color(p.primary))
                    .child("保存中…")
                    .into_any_element()
            } else {
                div()
                    .text_size(font::XS)
                    .text_color(p.muted)
                    .child("更改会自动保存")
                    .into_any_element()
            });

        // 账号
        let action_busy = self.action_busy.clone();
        let any_busy = action_busy.is_some();
        let add_account = Button::new("set-add-account")
            .small()
            .icon(IconName::Plus)
            .label("添加账号")
            .on_click(cx.listener(|this, _, _, cx| {
                this.controller.update(cx, |c, cx| c.add_account(cx));
            }))
            .into_any_element();
        let mut account_card = card(&p)
            .child(section_header(
                IconName::Users,
                "账号",
                "管理已登录的百度网盘账号",
                &p,
                Some(add_account),
            ))
            .child(divider(&p));
        if self.accounts.is_empty() {
            account_card = account_card.child(
                v_flex()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap(space::SM)
                    .px(px(20.))
                    .py(px(32.))
                    .child(
                        div()
                            .size(px(44.))
                            .rounded(radius::XL)
                            .bg(p.inset)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(IconName::UserRound)
                                    .size(icon::MD)
                                    .text_color(p.muted),
                            ),
                    )
                    .child(
                        div()
                            .text_size(font::SM)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text)
                            .child("尚未登录账号"),
                    )
                    .child(
                        div()
                            .text_size(font::XS)
                            .text_color(p.muted)
                            .child("添加百度网盘账号后即可管理文件与传输"),
                    ),
            );
        }
        for (index, a) in self.accounts.iter().enumerate() {
            if index > 0 {
                account_card = account_card.child(row_divider(&p));
            }
            let uid = a.uid;
            let active = a.is_active;
            let name = a
                .nickname
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| a.username.clone());
            let uid_switch = uid;
            let uid_del = uid;
            let switch_key = format!("switch:{uid}");
            let del_key = format!("del-account:{uid}");
            let switch_busy = action_busy.as_deref() == Some(switch_key.as_str());
            let del_busy = action_busy.as_deref() == Some(del_key.as_str());
            account_card = account_card.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(space::MD)
                    .px(px(20.))
                    .py(space::MD)
                    .min_h(px(64.))
                    .child(self.account_avatar(a, &p))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(space::SM)
                                    .min_w_0()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(font::MD)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text)
                                            .child(name),
                                    )
                                    .when(active, |d| {
                                        d.child(status_pill(
                                            "当前使用",
                                            p.success_soft,
                                            p.on_success_soft,
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(font::XS)
                                    .text_color(p.muted)
                                    .child(format!("UID {uid}")),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(space::XS)
                            .when(!active, |d| {
                                d.child(
                                    Button::new(format!("set-switch-{uid}"))
                                        .small()
                                        .label("切换")
                                        .loading(switch_busy)
                                        .disabled(any_busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.switch_account(uid_switch, cx)
                                        })),
                                )
                            })
                            .child(
                                Button::new(format!("set-del-{uid}"))
                                    .ghost()
                                    .small()
                                    .icon(IconName::Trash)
                                    .loading(del_busy)
                                    .disabled(any_busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.delete_account(uid_del, cx)
                                    })),
                            ),
                    ),
            );
        }

        // 下载
        let mut dl_card = card(&p)
            .child(section_header(
                IconName::Download,
                "下载",
                "下载目录、并发参数与下载前确认",
                &p,
                None,
            ))
            .child(divider(&p));
        dl_card = dl_card.child(setting_row(
            &p,
            "下载目录",
            Some("文件默认保存到该目录"),
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(space::SM)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.download_dir)),
                )
                .child(
                    Button::new("set-pick-dir")
                        .small()
                        .label("选择目录")
                        .h(px(32.))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.pick_download_dir(window, cx)),
                        ),
                ),
        ));
        dl_card = dl_card.child(row_divider(&p));
        dl_card = dl_card.child(setting_row(
            &p,
            "下载并发",
            Some("线程 / 并发任务 / 重试次数"),
            h_flex()
                .items_center()
                .gap(space::LG)
                .child(num_field("线程", &self.dl_threads, &p))
                .child(num_field("并发", &self.dl_concurrent, &p))
                .child(num_field("重试", &self.dl_retries, &p)),
        ));
        dl_card = dl_card.child(row_divider(&p));
        dl_card = dl_card.child(setting_row(
            &p,
            "每次下载前询问",
            Some("开始下载前逐个确认文件"),
            Switch::new("set-ask")
                .checked(self.ask_each_time)
                .on_change(cx.listener(|this, checked, _, cx| {
                    this.ask_each_time = *checked;
                    this.dirty = true;
                    this.save(cx);
                    cx.notify();
                })),
        ));

        // 上传
        let mut ul_card = card(&p)
            .child(section_header(
                IconName::Upload,
                "上传",
                "上传并发与文件过滤",
                &p,
                None,
            ))
            .child(divider(&p));
        ul_card = ul_card.child(setting_row(
            &p,
            "上传并发",
            Some("线程 / 并发任务 / 重试次数"),
            h_flex()
                .items_center()
                .gap(space::LG)
                .child(num_field("线程", &self.ul_threads, &p))
                .child(num_field("并发", &self.ul_concurrent, &p))
                .child(num_field("重试", &self.ul_retries, &p)),
        ));
        ul_card = ul_card.child(row_divider(&p));
        ul_card = ul_card.child(setting_row(
            &p,
            "跳过隐藏文件",
            Some("上传时忽略以 . 开头的文件"),
            Switch::new("set-hidden")
                .checked(self.skip_hidden)
                .on_change(cx.listener(|this, checked, _, cx| {
                    this.skip_hidden = *checked;
                    this.dirty = true;
                    this.save(cx);
                    cx.notify();
                })),
        ));

        // 安全与网络
        let has_key = matches!(&self.enc, Some(e) if e.has_key);
        let enc_text = match &self.enc {
            Some(e) if e.has_key => format!("已启用 · {}", e.algorithm),
            _ => "未配置密钥".to_string(),
        };
        let enc_pill = if has_key {
            status_pill(&enc_text, p.success_soft, p.on_success_soft)
        } else {
            status_pill(&enc_text, p.inset, p.muted)
        };
        let proxy_type = self.config["network"]["proxy"]["proxy_type"]
            .as_str()
            .unwrap_or("none");
        let proxy_text = if proxy_type == "none" {
            "直连（no_proxy）".to_string()
        } else {
            format!("代理（{proxy_type}）")
        };
        let mut sec_card = card(&p)
            .child(section_header(
                IconName::ShieldCheck,
                "安全与网络",
                "本地加密密钥与网络代理",
                &p,
                None,
            ))
            .child(divider(&p));
        sec_card = sec_card.child(setting_row(
            &p,
            "加密密钥",
            Some("用于加密保存登录会话与配置"),
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(space::SM)
                .child(div().flex_1().min_w_0().child(enc_pill))
                .child(
                    Button::new("set-gen-key")
                        .small()
                        .label("生成")
                        .loading(action_busy.as_deref() == Some("gen-key"))
                        .disabled(any_busy)
                        .on_click(cx.listener(|this, _, _, cx| this.gen_key(cx))),
                )
                .child(
                    Button::new("set-export-key")
                        .small()
                        .label("导出")
                        .loading(action_busy.as_deref() == Some("export-key"))
                        .disabled(any_busy)
                        .on_click(cx.listener(|this, _, _, cx| this.export_key(cx))),
                )
                .child(
                    Button::new("set-del-key")
                        .small()
                        .label("删除")
                        .bg(p.danger_soft)
                        .text_color(p.on_danger_soft)
                        .loading(action_busy.as_deref() == Some("del-key"))
                        .disabled(any_busy)
                        .on_click(cx.listener(|this, _, _, cx| this.delete_key(cx))),
                ),
        ));
        sec_card = sec_card.child(row_divider(&p));
        sec_card = sec_card.child(setting_row(
            &p,
            "网络代理",
            Some("访问网盘接口使用的代理模式"),
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(space::SM)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(space::SM)
                        .child(div().size(px(7.)).rounded_full().bg(p.success_text))
                        .child(
                            div()
                                .text_size(font::SM)
                                .text_color(p.text)
                                .child(proxy_text),
                        ),
                )
                .child(
                    Button::new("set-test-proxy")
                        .small()
                        .label("测试连接")
                        .loading(action_busy.as_deref() == Some("test-proxy"))
                        .disabled(any_busy)
                        .on_click(cx.listener(|this, _, _, cx| this.test_proxy(cx))),
                ),
        ));

        // 窗口与关于
        let mut win_card = card(&p)
            .child(section_header(
                IconName::AppWindow,
                "窗口与关于",
                "外观主题、后台行为与版本更新",
                &p,
                None,
            ))
            .child(divider(&p));
        win_card = win_card.child(setting_row(
            &p,
            "外观主题",
            Some("浅色、深色或跟随系统外观"),
            segmented(
                &p,
                vec![
                    seg_item(
                        "浅色",
                        self.theme == 0,
                        &p,
                        cx.listener(|this, _, _, cx| {
                            this.theme = 0;
                            this.apply_theme(cx);
                            this.dirty = true;
                            this.save(cx);
                            cx.notify();
                        }),
                    ),
                    seg_item(
                        "深色",
                        self.theme == 1,
                        &p,
                        cx.listener(|this, _, _, cx| {
                            this.theme = 1;
                            this.apply_theme(cx);
                            this.dirty = true;
                            this.save(cx);
                            cx.notify();
                        }),
                    ),
                    seg_item(
                        "跟随系统",
                        self.theme == 2,
                        &p,
                        cx.listener(|this, _, _, cx| {
                            this.theme = 2;
                            this.apply_theme(cx);
                            this.dirty = true;
                            this.save(cx);
                            cx.notify();
                        }),
                    ),
                ],
            ),
        ));
        win_card = win_card.child(row_divider(&p));
        win_card = win_card.child(setting_row(
            &p,
            "关闭按钮行为",
            Some("关闭窗口时退出程序或隐藏到系统托盘"),
            segmented(
                &p,
                vec![
                    seg_item(
                        "退出程序",
                        self.close_behavior == 0,
                        &p,
                        cx.listener(|this, _, _, cx| {
                            this.close_behavior = 0;
                            this.dirty = true;
                            this.save(cx);
                            cx.notify();
                        }),
                    ),
                    seg_item(
                        "后台运行",
                        self.close_behavior == 1,
                        &p,
                        cx.listener(|this, _, _, cx| {
                            this.close_behavior = 1;
                            this.dirty = true;
                            this.save(cx);
                            cx.notify();
                        }),
                    ),
                ],
            ),
        ));
        win_card = win_card.child(row_divider(&p));
        let progress_supported = crate::shell::task_progress::is_supported(window);
        let progress_switch = Switch::new("set-minimized-progress")
            .accessibility_label("后台运行时显示任务进度")
            .checked(self.show_minimized_progress)
            .disabled(self.saving || self.config.is_null() || !progress_supported)
            .on_change(cx.listener(|this, checked, _, cx| {
                this.show_minimized_progress = *checked;
                this.dirty = true;
                this.save(cx);
            }));
        let progress_control = if progress_supported {
            progress_switch
        } else {
            progress_switch.tooltip("当前窗口系统不支持任务进度悬浮条")
        };
        win_card = win_card.child(setting_row(
            &p,
            "后台运行时显示任务进度",
            Some("在桌面右下角显示可拖动的精简进度卡片"),
            progress_control,
        ));
        win_card = win_card.child(row_divider(&p));
        win_card = win_card.child(setting_row(
            &p,
            "启动时检查更新",
            Some("启动后静默检查新版本"),
            Switch::new("set-check-update")
                .checked(self.check_update_on_startup)
                .on_change(cx.listener(|this, checked, _, cx| {
                    this.check_update_on_startup = *checked;
                    this.dirty = true;
                    this.save(cx);
                    cx.notify();
                })),
        ));
        win_card = win_card.child(row_divider(&p));
        win_card = win_card.child(setting_row(
            &p,
            "版本",
            Some("当前应用版本与更新检查"),
            h_flex()
                .flex_1()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .px(space::SM)
                        .py(px(2.))
                        .rounded(radius::SM)
                        .bg(p.inset)
                        .text_size(font::XS)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.muted)
                        .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                )
                .child(
                    Button::new("set-check-update-now")
                        .small()
                        .label("检查更新")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_update_dialog(window, cx)),
                        ),
                ),
        ));

        let page = v_flex()
            .w_full()
            .max_w(px(900.))
            .gap(space::LG)
            .px(px(28.))
            .py(px(24.))
            .child(header)
            .child(account_card)
            .child(dl_card)
            .child(ul_card)
            .child(sec_card)
            .child(win_card);

        v_flex().flex_1().h_full().overflow_hidden().child(
            div()
                .flex_1()
                .overflow_y_scrollbar()
                .child(div().flex().justify_center().w_full().child(page)),
        )
    }
}
