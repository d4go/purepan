//! 转存对话框(移植 TransferDialog.vue 核心):输入分享链接/提取码/保存路径 →
//! 预览分享文件(可勾选)→ 创建转存任务。保持同步字段在 P5 接入。

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use serde_json::Value;

use crate::api::file::{self, FileItemWithEncryption};
use crate::api::transfer::{CreateTransferRequest, SharedFileInfo};
use crate::api::{self, ApiClient};
use crate::bridge::ToastKind;
use crate::components::toast;
use crate::state::Backend;
use crate::util;

use crate::design::{icon, radius, space};
type SuccessFn = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct TransferDialog {
    share_url: Entity<InputState>,
    password: Entity<InputState>,
    save_path: String,
    save_folders: Vec<FileItemWithEncryption>,
    folders_loading: bool,
    new_folder_input: Entity<InputState>,
    folder_creating: bool,
    auto_download: bool,
    files: Vec<SharedFileInfo>,
    selected: HashSet<u64>,
    share_info: Option<Value>,
    previewed: bool,
    loading: bool,
    creating: bool,
    rt: tokio::runtime::Handle,
    api: Arc<ApiClient>,
    on_success: SuccessFn,
    window_handle: AnyWindowHandle,
    /// 分享直下模式:目标为本地目录,save_path 由后端自动生成临时目录
    direct_mode: bool,
}

impl TransferDialog {
    pub fn new(direct_mode: bool, initial_path: &str, on_success: SuccessFn, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        let share_url = cx.new(|cx| InputState::new(window, cx).placeholder("分享链接,如 https://pan.baidu.com/s/xxxx"));
        let password = cx.new(|cx| InputState::new(window, cx).placeholder("提取码(可选,4 位)"));
        let new_folder_input = cx.new(|cx| InputState::new(window, cx).placeholder("文件夹名称"));
        let save_path = {
            let path = file::normalize_path(initial_path);
            if path.is_empty() { "/".to_string() } else { path }
        };
        let mut dialog = Self {
            share_url, password,
            save_path,
            save_folders: Vec::new(),
            folders_loading: false,
            new_folder_input,
            folder_creating: false,
            auto_download: false,
            files: Vec::new(), selected: HashSet::new(), share_info: None,
            previewed: false, loading: false, creating: false,
            rt, api, on_success, window_handle: window.window_handle(), direct_mode,
        };
        dialog.load_save_folders(cx);
        dialog
    }

    fn load_save_folders(&mut self, cx: &mut Context<Self>) {
        if self.direct_mode {
            return;
        }
        let dir = self.save_path.clone();
        self.folders_loading = true;
        cx.notify();
        let (rt, api) = (self.rt.clone(), self.api.clone());
        cx.spawn(async move |this, cx| {
            let (api2, dir2) = (api.clone(), dir.clone());
            let result = api::call_api(&rt, move || async move { api2.file_list(&dir2, 1, 200).await }).await;
            let _ = this.update(cx, |this, cx| {
                if this.save_path != dir {
                    return;
                }
                this.folders_loading = false;
                if let Ok(data) = result {
                    this.save_folders = data.list.into_iter().filter(|f| f.file.isdir == 1).collect();
                } else {
                    this.save_folders.clear();
                }
                cx.notify();
            });
        }).detach();
    }

    fn set_save_path(&mut self, path: String, cx: &mut Context<Self>) {
        let path = file::normalize_path(&path);
        let path = if path.is_empty() { "/".to_string() } else { path };
        if self.save_path == path {
            return;
        }
        self.save_path = path;
        self.save_folders.clear();
        self.load_save_folders(cx);
        cx.notify();
    }

    fn toast(&self, cx: &mut Context<Self>, kind: ToastKind, msg: impl Into<String>) {
        let msg = msg.into();
        let wh = self.window_handle;
        let _ = wh.update(cx, |_, w, cx| toast::show(w, cx, kind, msg.clone()));
    }

    /// 预填分享链接与提取码(剪贴板识别、外部带参打开)。
    pub fn set_share(&mut self, url: &str, pwd: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        self.share_url.update(cx, |s, cx| s.set_value(url.to_string(), window, cx));
        let pwd = pwd.unwrap_or("").to_string();
        self.password.update(cx, |s, cx| s.set_value(pwd, window, cx));
        self.previewed = false;
        self.files.clear();
        self.selected.clear();
        self.share_info = None;
        cx.notify();
    }

    fn preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (url, pwd) = self.share_input(cx);
        if url.is_empty() { toast::show(window, cx, ToastKind::Warning, "请输入分享链接"); return; }
        self.loading = true;
        cx.notify();
        let (rt, api) = (self.rt.clone(), self.api.clone());
        cx.spawn(async move |this, cx| {
            let (api2, url2, pwd2) = (api.clone(), url.clone(), pwd.clone());
            let result = api::call_api(&rt, move || async move {
                api2.preview_share_files(&url2, pwd2.as_deref(), 1, 100).await
            }).await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok(resp) => {
                        this.files = resp.files;
                        this.share_info = resp.share_info;
                        this.selected = this.files.iter().map(|f| f.fs_id).collect();
                        this.previewed = true;
                    }
                    Err(api::ApiError::Business { code: 1001, .. }) => this.toast(cx, ToastKind::Warning, "该分享需要提取码,请输入"),
                    Err(api::ApiError::Business { code: 1002, .. }) => this.toast(cx, ToastKind::Error, "提取码错误"),
                    Err(e) => this.toast(cx, ToastKind::Error, e.message()),
                }
                cx.notify();
            });
        }).detach();
    }

    fn share_input(&self, cx: &App) -> (String, Option<String>) {
        util::share_form_values(&self.share_url.read(cx).value(), &self.password.read(cx).value())
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        if self.creating {
            return;
        }
        let (url, password) = self.share_input(cx);
        if url.is_empty() { self.toast(cx, ToastKind::Warning, "请输入分享链接"); return; }
        let selected_files: Vec<SharedFileInfo> = if self.previewed {
            self.files.iter().filter(|f| self.selected.contains(&f.fs_id)).cloned().collect()
        } else {
            Vec::new()
        };
        if self.previewed && selected_files.is_empty() {
            self.toast(cx, ToastKind::Warning, "请至少选择一个要转存的文件");
            return;
        }
        let selected_fs_ids = self.previewed.then(|| {
            selected_files.iter().map(|f| f.fs_id).collect::<Vec<u64>>()
        });
        let selected_files = self.previewed.then_some(selected_files);
        let save_path = if self.direct_mode {
            String::new()
        } else if self.save_path.trim().is_empty() {
            "/".to_string()
        } else {
            self.save_path.trim().to_string()
        };
        let req = CreateTransferRequest {
            share_url: url,
            password,
            save_path,
            save_fs_id: 0,
            auto_download: Some(self.auto_download || self.direct_mode),
            local_download_path: None,
            is_share_direct_download: self.direct_mode,
            selected_fs_ids,
            selected_files,
            uid: None,
        };
        self.creating = true;
        cx.notify();
        let (rt, api) = (self.rt.clone(), self.api.clone());
        let on_success = self.on_success.clone();
        let wh = self.window_handle;
        cx.spawn(async move |this, cx| {
            let (api2, req2) = (api.clone(), req.clone());
            let result = api::call_api(&rt, move || async move { api2.create_transfer(&req2).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.creating = false;
                match result {
                    Ok(resp) if !resp.need_password => {
                        this.toast(cx, ToastKind::Success, "转存任务已创建");
                        let _ = wh.update(cx, |_, w, cx| { (on_success)(w, cx); w.close_dialog(cx); });
                    }
                    Ok(_) => this.toast(cx, ToastKind::Warning, "需要提取码"),
                    Err(api::ApiError::Business { code: 1001, .. }) => this.toast(cx, ToastKind::Warning, "该分享需要提取码"),
                    Err(api::ApiError::Business { code: 1002, .. }) => this.toast(cx, ToastKind::Error, "提取码错误"),
                    Err(e) => this.toast(cx, ToastKind::Error, e.message()),
                }
                cx.notify();
            });
        }).detach();
    }

    fn pick_save_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        let current = self.save_path.clone();
        let on_confirm: Rc<dyn Fn(String, &mut Window, &mut App)> = Rc::new(move |path, _w, cx| {
            let _ = view.update(cx, |this, cx| this.set_save_path(path, cx));
        });
        let picker = cx.new(|cx| crate::components::dialogs::netdisk_picker::NetdiskPicker::new(
            &current, Vec::new(), Vec::new(), on_confirm, window, cx,
        ));
        window.open_dialog(cx, move |d: gpui_kit::component::dialog::Dialog, _, _| d.title("选择保存路径").width(px(560.)).child(picker.clone()));
    }

    fn open_new_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.folder_creating = false;
        let view = cx.entity().clone();
        let busy_view = view.clone();
        let input = self.new_folder_input.clone();
        let parent = self.save_path.clone();
        input.update(cx, |s, cx| s.clean(window, cx));
        window.open_dialog(cx, move |dialog: gpui_kit::component::dialog::Dialog, _, cx| {
            let busy = busy_view.read(cx).folder_creating;
            let p = crate::design::palette(cx);
            let view_ok = view.clone();
            let view_btn = view.clone();
            dialog.title("新建文件夹").width(px(460.))
                .child(
                    v_flex().w_full().gap_3()
                        .child(crate::design::form_row(
                            Some("父目录"),
                            div().w_full().min_w_0().truncate().text_size(crate::design::font::SM).text_color(p.muted).child(parent.clone()),
                            &p,
                        ))
                        .child(crate::design::form_row(
                            Some("文件夹名"),
                            Input::new(&input).large().w_full(),
                            &p,
                        )),
                )
                .footer(h_flex().gap_2().justify_end()
                    .child(Button::new("td-nf-cancel").label("取消").disabled(busy).on_click(|_, w, cx| w.close_dialog(cx)))
                    .child(Button::new("td-nf-ok").primary().label("创建").loading(busy).disabled(busy).on_click(move |_, window, cx| {
                        view_btn.update(cx, |this, cx| this.create_save_folder(window, cx));
                    })))
                .on_ok(move |_, window, cx| {
                    view_ok.update(cx, |this, cx| this.create_save_folder(window, cx));
                    false
                })
        });
    }

    fn create_save_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.folder_creating {
            return;
        }
        let name = self.new_folder_input.read(cx).value().trim().to_string();
        if let Some(err) = file::validate_filename(&name) {
            toast::show(window, cx, ToastKind::Error, err);
            return;
        }
        let parent = self.save_path.clone();
        let path = file::join_path(&parent, &name);
        self.folder_creating = true;
        cx.notify();
        let (rt, api) = (self.rt.clone(), self.api.clone());
        cx.spawn(async move |this, cx| {
            let (api2, path2) = (api.clone(), path.clone());
            let result = api::call_api(&rt, move || async move { api2.create_folder(&path2).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.folder_creating = false;
                match result {
                    Ok(_) => {
                        let _ = this.window_handle.update(cx, |_, w, cx| w.close_dialog(cx));
                        this.toast(cx, ToastKind::Success, "文件夹创建成功");
                        this.set_save_path(path.clone(), cx);
                    }
                    Err(e) => this.toast(cx, ToastKind::Error, e.message()),
                }
                cx.notify();
            });
        }).detach();
    }
}

impl Render for TransferDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::design::palette(cx);
        let mut form = v_flex().gap_3().w(px(520.));
        form = form
            .child(crate::design::form_row(Some("分享链接"), Input::new(&self.share_url).large().w_full(), &p))
            .child(crate::design::form_row(Some("提取码"), Input::new(&self.password).large().w_full(), &p));
        if !self.direct_mode {
            let view_weak = cx.entity().downgrade();
            let path_now = self.save_path.clone();
            let folders = self.save_folders.clone();
            let loading_folders = self.folders_loading;
            let path_display = if path_now.is_empty() { "/".to_string() } else { path_now.clone() };
            let path_field = Button::new("td-save-path")
                .w_full()
                .h(px(38.5))
                .px(space::MD)
                .rounded(radius::SM)
                .border_1()
                .border_color(p.border_strong)
                .bg(p.card)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(space::SM)
                        .child(
                            h_flex()
                                .items_center()
                                .gap(space::SM)
                                .min_w_0()
                                .child(Icon::new(IconName::Folder).size(icon::SM).text_color(p.folder_icon))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(crate::design::font::MD)
                                        .text_color(p.text)
                                        .child(path_display),
                                ),
                        )
                        .child(Icon::new(IconName::ChevronDown).size(icon::SM).text_color(p.muted)),
                )
                .dropdown_menu_with_anchor(gpui_kit::Anchor::TopLeft, move |menu, _, _| {
                    let mut menu = menu
                        .scrollable(true)
                        .min_w(px(428.))
                        .max_w(px(428.))
                        .max_h(px(240.));
                    let view_new = view_weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new("新建文件夹…")
                            .icon(IconName::FolderPlus)
                            .on_click(move |_, window, cx| {
                                let _ = view_new.update(cx, |this, cx| this.open_new_folder_dialog(window, cx));
                            }),
                    );
                    let view_pick = view_weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new("选择其他文件夹…")
                            .icon(IconName::FolderOpen)
                            .on_click(move |_, window, cx| {
                                let _ = view_pick.update(cx, |this, cx| this.pick_save_path(window, cx));
                            }),
                    );
                    menu = menu.item(PopupMenuItem::separator());
                    if path_now != "/" {
                        let parent = file::dirname(&path_now);
                        let view = view_weak.clone();
                        menu = menu.item(
                            PopupMenuItem::new("返回上一级")
                                .icon(IconName::ArrowUp)
                                .on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |this, cx| this.set_save_path(parent.clone(), cx));
                                }),
                        );
                    }
                    {
                        let view = view_weak.clone();
                        menu = menu.item(
                            PopupMenuItem::new("根目录 /")
                                .icon(IconName::HardDrive)
                                .checked(path_now == "/")
                                .on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |this, cx| this.set_save_path("/".into(), cx));
                                }),
                        );
                    }
                    menu = menu.item(PopupMenuItem::separator());
                    if loading_folders {
                        menu = menu.item(PopupMenuItem::new("正在加载文件夹…").disabled(true));
                    } else if folders.is_empty() {
                        menu = menu.item(PopupMenuItem::new("当前目录没有子文件夹").disabled(true));
                    } else {
                        for folder in &folders {
                            let path = folder.file.path.clone();
                            let name = util::display_name(folder);
                            let view = view_weak.clone();
                            menu = menu.item(
                                PopupMenuItem::new(name)
                                    .icon(IconName::Folder)
                                    .on_click(move |_, _, cx| {
                                        let _ = view.update(cx, |this, cx| this.set_save_path(path.clone(), cx));
                                    }),
                            );
                        }
                    }
                    menu
                });
            form = form.child(crate::design::form_row(Some("保存路径"), path_field, &p));
        }
        form = form.child(crate::design::form_row(
            None,
            Switch::new("td-auto-dl").label(if self.direct_mode { "下载到本地(分享直下)" } else { "转存后自动下载" })
                .checked(self.auto_download || self.direct_mode)
                .on_change(cx.listener(|this, c, _, cx| { this.auto_download = *c; cx.notify(); })),
            &p,
        ));

        if self.previewed {
            let mut list = v_flex().max_h(px(260.)).overflow_y_scrollbar().border_1().border_color(p.border).rounded_md();
            let picker = cx.entity().downgrade();
            for (ix, f) in self.files.iter().enumerate() {
                let fs_id = f.fs_id;
                let checked = self.selected.contains(&fs_id);
                let picker = picker.clone();
                list = list.child(
                    h_flex().gap_2().items_center().px_2().py_1()
                        .child(Checkbox::new(("td-file", ix)).checked(checked).on_change(move |c, _, cx| {
                            let c = *c;
                            let _ = picker.update(cx, |this, cx| {
                                if c { this.selected.insert(fs_id); } else { this.selected.remove(&fs_id); }
                                cx.notify();
                            });
                        }))
                        .child(Icon::new(if f.is_dir { IconName::Folder } else { IconName::FileText }).size(icon::SM))
                        .child(div().flex_1().truncate().child(f.name.clone()))
                        .child(div().text_color(p.muted).child(if f.is_dir { "-".to_string() } else { util::format_size(f.size) })),
                );
            }
            form = form.child(list);
        }

        let previewed = self.previewed;
        let loading = self.loading;
        let creating = self.creating;
        let direct_mode = self.direct_mode;
        form = form.child(
            h_flex().w_full().gap_2().justify_end()
                .child(Button::new("td-cancel").label("取消").disabled(loading || creating).on_click(|_, w, cx| w.close_dialog(cx)))
                .when(!previewed, |this| this
                    .child(
                        Button::new("td-preview")
                            .loading(loading)
                            .disabled(loading || creating)
                            .label("预览文件")
                            .on_click(cx.listener(|this, _, window, cx| this.preview(window, cx))),
                    )
                    .child(
                        Button::new("td-save")
                            .primary()
                            .loading(creating)
                            .disabled(loading || creating)
                            .label(if direct_mode { "直接直下" } else { "直接保存" })
                            .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
                    ))
                .when(previewed, |this| this.child(
                    Button::new("td-create")
                        .primary()
                        .loading(creating)
                        .disabled(creating)
                        .label(if direct_mode { "开始直下" } else { "开始转存" })
                        .on_click(cx.listener(|this, _, _, cx| this.create(cx))))),
        );
        form
    }
}
