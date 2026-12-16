//! 系统设置页:通用、传输、账号和安全与网络。

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, ClickEvent, Context, Div, Entity,
    Focusable as _, FontWeight, IntoElement, ObjectFit, ParentElement as _, Render, RenderImage,
    Styled as _, StyledImage as _, Subscription, Window, div, img, px,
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
use crate::file_icons;
use crate::state::{Backend, ThemePref, UiPrefs};
use crate::util;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    General,
    Transfers,
    Accounts,
    Security,
}

pub struct SettingsView {
    section: Section,
    controller: Entity<AppController>,
    config: Value,
    loading: bool,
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
    save_queued: bool,
    saved_once: bool,
    action_busy: Option<String>,
    dirty: bool,
    window_handle: AnyWindowHandle,
    _subscriptions: Vec<Subscription>,
}

fn card(p: &Palette) -> Div {
    v_flex()
        .w_full()
        .rounded(radius::LG)
        .shadow(p.card_shadow(false))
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
                .w(px(186.))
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
                .justify_end()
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
    v_flex()
        .gap(space::XS)
        .child(
            div()
                .text_size(font::XS)
                .text_color(p.muted)
                .child(label.to_string()),
        )
        .child(p.input(input).w(px(84.)))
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
    Button::new(label)
        .ghost()
        .small()
        .toggled(selected)
        .label(label)
        .text_color(if selected { p.primary_text } else { p.muted })
        .when(selected, |button| button.bg(p.card))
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
        let dl_concurrent = mk(cx, "同时下载");
        let dl_retries = mk(cx, "重试次数");
        let ul_threads = mk(cx, "上传线程");
        let ul_concurrent = mk(cx, "同时上传");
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
                        if !this.dirty && input_for_cb.read(cx).focus_handle(cx).is_focused(window)
                        {
                            this.dirty = true;
                            cx.notify();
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
            section: Section::General,
            controller,
            config: Value::Null,
            loading: true,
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
            save_queued: false,
            saved_once: false,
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
        self.loading = true;
        cx.notify();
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
                this.loading = false;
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
        // 快速切换主题时，先完成当前写入，再保存最后选择，避免旧请求覆盖新值。
        if self.saving {
            self.save_queued = true;
            cx.notify();
            return;
        }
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
        let icons = cx.global::<UiPrefs>().icon_theme;
        cfg["ui"]["icon_theme"] = json!(icons);
        cfg["ui"]["theme"] = json!(match self.theme {
            0 => "light",
            1 => "dark",
            _ => "system",
        });
        cfg["ui"]["check_update_on_startup"] = json!(self.check_update_on_startup);
        let show_minimized_progress = self.show_minimized_progress;
        cfg["ui"]["show_minimized_progress"] = json!(show_minimized_progress);
        self.dirty = false;
        self.saving = true;
        cx.notify();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let (a, c) = (api.clone(), cfg.clone());
            let r = api::call_api(&rt, move || async move { a.update_config_value(c).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                let queued = std::mem::take(&mut this.save_queued);
                match r {
                    Ok(_) => {
                        this.config["ui"]["icon_theme"] = json!(icons);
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
                        this.saved_once = true;
                    }
                    Err(e) if !queued => {
                        this.dirty = true;
                        let previous =
                            serde_json::from_value(this.config["ui"]["icon_theme"].clone())
                                .unwrap_or_default();
                        crate::theme::apply_icon_theme(previous, cx);
                        this.show_minimized_progress = this.config["ui"]["show_minimized_progress"]
                            .as_bool()
                            .unwrap_or(false);
                        this.toast(cx, ToastKind::Error, e.message());
                    }
                    Err(_) => {}
                }
                if queued {
                    this.save(cx);
                } else {
                    cx.notify();
                }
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
        if self.action_busy.is_some() {
            return;
        }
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

    fn confirm_removal(
        action: &'static str,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        confirm: impl Fn(&mut Self, &mut Context<Self>) + Copy + 'static,
    ) {
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog: Dialog, _, _| {
            let view = view.clone();
            dialog
                .title(format!("{action}？"))
                .width(px(440.))
                .child(message.clone())
                .footer(
                    h_flex()
                        .gap(space::SM)
                        .justify_end()
                        .child(
                            Button::new("settings-cancel")
                                .label("取消")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("settings-remove")
                                .danger()
                                .label(action)
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = view.update(cx, confirm);
                                }),
                        ),
                )
        });
    }

    fn delete_account(&mut self, uid: u64, cx: &mut Context<Self>) {
        if self.action_busy.is_some() {
            return;
        }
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
        if self.action_busy.is_some() {
            return;
        }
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
        if self.action_busy.is_some() {
            return;
        }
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
                        let _ = wh.update(cx, |_, _, cx| {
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
        if self.action_busy.is_some() {
            return;
        }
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
        if self.action_busy.is_some() {
            return;
        }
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
                        format!("连接正常，延迟 {} 毫秒", resp.latency_ms.unwrap_or(0)),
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
        let current = self.download_dir.read(cx).value().trim().to_string();
        let initial = if current.is_empty() {
            self.config["download"]["download_dir"]
                .as_str()
                .map(str::to_string)
        } else {
            Some(current)
        };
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
        let picker = cx.new(|cx| {
            LocalFilePicker::new(PickerMode::Directory, initial, on_confirm, window, cx)
        });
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

// 用同一套简化窗口示意三种外观，跟随系统使用明暗各半的预览。
fn appearance_preview(mode: usize) -> Div {
    let pane = |dark: bool| {
        let (base, bar, ink) = if dark {
            (0x242C3A, 0x38445A, 0x64748B)
        } else {
            (0xFFFFFF, 0xE7EEFA, 0xC7D3E6)
        };
        v_flex()
            .flex_1()
            .h_full()
            .bg(gpui_kit::rgb(base))
            .child(div().h(px(10.)).bg(gpui_kit::rgb(bar)))
            .child(
                v_flex()
                    .gap(px(5.))
                    .p(space::SM)
                    .child(
                        div()
                            .h(px(4.))
                            .w_1_2()
                            .rounded_full()
                            .bg(gpui_kit::rgb(0x5382F6)),
                    )
                    .child(
                        div()
                            .h(px(4.))
                            .w_full()
                            .rounded_full()
                            .bg(gpui_kit::rgb(ink)),
                    )
                    .child(
                        div()
                            .h(px(4.))
                            .w_2_3()
                            .rounded_full()
                            .bg(gpui_kit::rgb(ink)),
                    ),
            )
    };
    h_flex()
        .w_full()
        .h(px(49.))
        .rounded(radius::SM)
        .overflow_hidden()
        .when(mode != 1, |d| d.child(pane(false)))
        .when(mode != 0, |d| d.child(pane(true)))
}

fn choice_tile(
    group: &'static str,
    index: usize,
    label: &'static str,
    active: bool,
    preview: Div,
    p: &Palette,
) -> Button {
    Button::new((group, index))
        .ghost()
        .accessibility_label(label)
        .toggled(active)
        .flex_1()
        .h(px(98.))
        .p(px(3.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(space::XS)
                .p(space::SM)
                .rounded(radius::MD)
                .border_1()
                .border_color(if active { p.primary } else { p.border })
                .bg(if active { p.primary_soft } else { p.inset })
                .child(preview)
                .child(
                    h_flex()
                        .justify_center()
                        .gap(space::XS)
                        .text_size(font::SM)
                        .text_color(if active { p.primary_text } else { p.muted })
                        .when(active, |d| {
                            d.child(Icon::new(IconName::Check).size(px(14.)))
                        })
                        .child(label),
                ),
        )
}

impl SettingsView {
    fn accounts_panel(&self, cx: &Context<Self>) -> Div {
        let p = design::palette(cx);
        // 账号
        let action_busy = self.action_busy.clone();
        let any_busy = action_busy.is_some();
        let add_account = Button::new("set-add-account")
            .primary()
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
                "在这台设备上添加或切换百度网盘账号",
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
                            .child("还没有添加账号"),
                    )
                    .child(
                        div()
                            .text_size(font::XS)
                            .text_color(p.muted)
                            .child("点击右上角的“添加账号”登录百度网盘"),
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
            let remove_message =
                format!("将从这台设备移除账号“{name}”（UID {uid}），并停止该账号正在运行的任务。");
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
                                    .tooltip("从此设备移除账号")
                                    .loading(del_busy)
                                    .disabled(any_busy)
                                    .on_click(cx.listener(move |_, _, window, cx| {
                                        Self::confirm_removal(
                                            "移除账号",
                                            remove_message.clone(),
                                            window,
                                            cx,
                                            move |view, cx| view.delete_account(uid, cx),
                                        )
                                    })),
                            ),
                    ),
            );
        }

        account_card
    }

    fn transfer_panel(&self, cx: &Context<Self>) -> Div {
        let p = design::palette(cx);
        // 下载
        let mut dl_card = card(&p)
            .child(section_header(
                IconName::Download,
                "下载",
                "设置保存位置和下载任务数量",
                &p,
                None,
            ))
            .child(divider(&p));
        dl_card = dl_card.child(setting_row(
            &p,
            "默认保存位置",
            None,
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(space::SM)
                .child(div().flex_1().min_w_0().child(p.input(&self.download_dir)))
                .child(Button::new("set-pick-dir").label("选择目录").on_click(
                    cx.listener(|this, _, window, cx| this.pick_download_dir(window, cx)),
                )),
        ));
        dl_card = dl_card.child(row_divider(&p));
        dl_card = dl_card.child(setting_row(
            &p,
            "下载任务上限",
            None,
            h_flex()
                .items_center()
                .gap(space::LG)
                .child(num_field("总线程数", &self.dl_threads, &p))
                .child(num_field("同时下载", &self.dl_concurrent, &p))
                .child(num_field("重试次数", &self.dl_retries, &p)),
        ));
        dl_card = dl_card.child(row_divider(&p));
        dl_card = dl_card.child(setting_row(
            &p,
            "每次询问保存位置",
            Some("下载前先选择文件夹"),
            Switch::new("set-ask")
                .accessibility_label("每次询问保存位置")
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
                "设置任务上限和文件夹上传规则",
                &p,
                None,
            ))
            .child(divider(&p));
        ul_card = ul_card.child(setting_row(
            &p,
            "上传任务上限",
            None,
            h_flex()
                .items_center()
                .gap(space::LG)
                .child(num_field("总线程数", &self.ul_threads, &p))
                .child(num_field("同时上传", &self.ul_concurrent, &p))
                .child(num_field("重试次数", &self.ul_retries, &p)),
        ));
        ul_card = ul_card.child(row_divider(&p));
        ul_card = ul_card.child(setting_row(
            &p,
            "跳过隐藏文件",
            Some("上传文件夹时，忽略名称以点号开头的文件和文件夹"),
            Switch::new("set-hidden")
                .accessibility_label("跳过隐藏文件")
                .checked(self.skip_hidden)
                .on_change(cx.listener(|this, checked, _, cx| {
                    this.skip_hidden = *checked;
                    this.dirty = true;
                    this.save(cx);
                    cx.notify();
                })),
        ));

        v_flex().gap(space::LG).child(dl_card).child(ul_card)
    }

    fn security_panel(&self, cx: &Context<Self>) -> Div {
        let p = design::palette(cx);
        let action_busy = self.action_busy.clone();
        let any_busy = action_busy.is_some();
        // 安全与网络
        let has_key = matches!(&self.enc, Some(e) if e.has_key);
        let enc_text = match &self.enc {
            Some(e) if e.has_key => format!("已设置 · {}", e.algorithm),
            Some(_) => "未设置".to_string(),
            None => "状态未知".to_string(),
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
            "直接连接".to_string()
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
            Some("用于加密备份文件，请妥善保管"),
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(space::SM)
                .flex_wrap()
                .child(enc_pill)
                .child(
                    Button::new("set-gen-key")
                        .small()
                        .label(if has_key { "生成新密钥" } else { "生成密钥" })
                        .loading(action_busy.as_deref() == Some("gen-key"))
                        .disabled(any_busy)
                        .on_click(cx.listener(|this, _, _, cx| this.gen_key(cx))),
                )
                .child(
                    Button::new("set-export-key")
                        .small()
                        .label("复制密钥")
                        .loading(action_busy.as_deref() == Some("export-key"))
                        .disabled(any_busy || !has_key)
                        .on_click(cx.listener(|this, _, _, cx| this.export_key(cx))),
                )
                .child(
                    Button::new("set-del-key")
                        .small()
                        .label("清除全部密钥")
                        .bg(p.danger_soft)
                        .text_color(p.on_danger_soft)
                        .loading(action_busy.as_deref() == Some("del-key"))
                        .disabled(any_busy)
                        .on_click(cx.listener(|_, _, window, cx| {
                            let message = "将永久删除本机当前和历史密钥，影响所有账号。没有对应密钥的备份，就无法解密已加密的文件。";
                            Self::confirm_removal("清除全部密钥", message.into(), window, cx, Self::delete_key)
                        })),
                ),
        ));
        sec_card = sec_card.child(row_divider(&p));
        sec_card = sec_card.child(setting_row(
            &p,
            "网络代理",
            Some("当前访问网盘的连接方式"),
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

        sec_card
    }

    fn general_panel(&self, window: &mut Window, cx: &Context<Self>) -> Div {
        let p = design::palette(cx);
        let mut previews = h_flex().gap(space::MD).px(px(20.)).pb(space::LG);
        for (mode, label) in ["浅色", "深色", "跟随系统"].into_iter().enumerate() {
            let active = self.theme == mode;
            previews = previews.child(
                choice_tile(
                    "appearance",
                    mode,
                    label,
                    active,
                    appearance_preview(mode),
                    &p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.theme != mode {
                        this.theme = mode;
                        this.apply_theme(cx);
                        this.dirty = true;
                        this.save(cx);
                    }
                })),
            );
        }
        let appearance = card(&p)
            .child(section_header(
                IconName::AppWindow,
                "外观",
                "跟随系统时，窗口会随系统外观切换",
                &p,
                None,
            ))
            .child(previews);
        let mut samples = h_flex().gap(space::MD).px(px(20.)).pb(space::LG);
        for (index, (theme, label)) in file_icons::THEMES.into_iter().enumerate() {
            let active = cx.global::<UiPrefs>().icon_theme == theme;
            let mut preview = h_flex()
                .w_full()
                .h(px(49.))
                .justify_center()
                .gap(space::SM)
                .rounded(radius::SM)
                .bg(p.card);
            for (name, folder) in [
                ("", true),
                ("clip.mp4", false),
                ("photo.png", false),
                ("song.flac", false),
            ] {
                let base = file_icons::icon_path_for(name, folder);
                preview = preview.child(img(file_icons::themed_path(theme, base)).size(px(26.)));
            }
            samples = samples.child(
                choice_tile("icon-theme", index, label, active, preview, &p).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if cx.global::<UiPrefs>().icon_theme != theme {
                            crate::theme::apply_icon_theme(theme, cx);
                            this.save(cx);
                        }
                    },
                )),
            );
        }
        let icon_themes = card(&p)
            .child(section_header(
                IconName::Folder,
                "图标主题",
                "为网盘、本地文件和传输列表选择图标样式",
                &p,
                None,
            ))
            .child(samples);
        // 窗口与关于
        let mut win_card = card(&p)
            .child(section_header(
                IconName::AppWindow,
                "窗口与更新",
                "管理后台任务和版本更新",
                &p,
                None,
            ))
            .child(divider(&p));
        win_card = win_card.child(setting_row(
            &p,
            "关闭主窗口时",
            None,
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
            .accessibility_label("显示任务进度悬浮窗")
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
            "显示任务进度悬浮窗",
            Some("后台运行时，在桌面显示传输进度"),
            progress_control,
        ));
        win_card = win_card.child(row_divider(&p));
        win_card = win_card.child(setting_row(
            &p,
            "启动时检查更新",
            None,
            Switch::new("set-check-update")
                .accessibility_label("启动时检查更新")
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
            "当前版本",
            None,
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

        v_flex()
            .gap(space::LG)
            .child(appearance)
            .child(icon_themes)
            .child(win_card)
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = design::palette(cx);
        let header = h_flex()
            .w_full()
            .items_center()
            .gap(space::MD)
            .child(
                div()
                    .text_size(px(22.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text)
                    .child("设置"),
            )
            .child(if self.config.is_null() {
                div().into_any_element()
            } else if self.saving {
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
            } else if self.saved_once && !self.dirty {
                h_flex()
                    .items_center()
                    .gap(space::XS)
                    .text_size(font::XS)
                    .text_color(p.success_text)
                    .child(Icon::new(IconName::Check).size(px(14.)))
                    .child("已保存")
                    .into_any_element()
            } else {
                div()
                    .text_size(font::XS)
                    .text_color(p.muted)
                    .child(if self.dirty {
                        "有未保存的更改"
                    } else {
                        "更改会自动保存"
                    })
                    .into_any_element()
            });

        let mut tabs = h_flex().gap(space::XS);
        for (section, label, icon) in [
            (Section::General, "通用", IconName::AppWindow),
            (Section::Transfers, "传输", IconName::Download),
            (Section::Accounts, "账号", IconName::Users),
            (Section::Security, "安全与网络", IconName::ShieldCheck),
        ] {
            let selected = self.section == section;
            tabs = tabs.child(
                Button::new(label)
                    .ghost()
                    .icon(icon)
                    .label(label)
                    .toggled(selected)
                    .when(selected, |b| {
                        b.bg(p.primary_soft).text_color(p.on_primary_soft)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = section;
                        cx.notify();
                    })),
            );
        }
        let panel = match self.section {
            Section::Accounts => self.accounts_panel(cx),
            _ if self.config.is_null() => {
                let state = card(&p)
                    .items_center()
                    .gap(space::MD)
                    .py(space::XXL)
                    .text_size(font::SM)
                    .text_color(p.muted);
                if self.loading {
                    state
                        .child(Spinner::new().color(p.primary))
                        .child("正在读取设置…")
                } else {
                    state.child("暂时无法读取设置").child(
                        Button::new("settings-retry")
                            .label("重新加载")
                            .on_click(cx.listener(|this, _, _, cx| this.load_all(cx))),
                    )
                }
            }
            Section::General => self.general_panel(window, cx),
            Section::Transfers => self.transfer_panel(cx),
            Section::Security => self.security_panel(cx),
        };
        let column = || v_flex().w_full().max_w(px(860.)).px(space::XL);
        v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .child(
                h_flex().justify_center().flex_shrink_0().child(
                    column()
                        .pt(space::XL)
                        .gap(space::MD)
                        .pb(space::LG)
                        .child(header)
                        .child(tabs),
                ),
            )
            .child(
                div().flex_1().min_h_0().overflow_y_scrollbar().child(
                    div()
                        .flex()
                        .justify_center()
                        .w_full()
                        .child(column().pt(space::XS).pb(space::XL).child(panel)),
                ),
            )
    }
}
