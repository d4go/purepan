//! 本地文件选择器(移植 FilePickerModal 的核心:路径导航 + 列表选择 + 分页)。
//! Files 模式多选文件/文件夹(上传用);Directory 模式选择当前目录(下载目标用)。

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputEvent, InputState};
#[cfg(windows)]
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
#[cfg(windows)]
use gpui_kit::Focusable as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    div, px,
};

use crate::api::filesystem::{EntryType, FileEntry};
use crate::api::{self, ApiClient};
use crate::file_icons;
use crate::state::Backend;
use crate::util;
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PickerMode {
    Files,
    Directory,
}

type ConfirmFn = Rc<dyn Fn(Vec<String>, &mut Window, &mut App)>;

#[cfg(windows)]
fn split_drive(path: &str) -> (&str, &str) {
    match path.as_bytes() {
        [letter, b':', ..] if letter.is_ascii_alphabetic() => path.split_at(2),
        _ => ("此电脑", path),
    }
}

pub struct LocalFilePicker {
    mode: PickerMode,
    // Windows 用空路径表示“此电脑”，不传给文件系统，也不能作为下载目录。
    current_path: String,
    parent_path: Option<String>,
    #[cfg(windows)]
    roots: Rc<[FileEntry]>,
    directory_loaded: bool,
    entries: Vec<FileEntry>,
    selected: HashSet<String>,
    has_more: bool,
    page: usize,
    loading: bool,
    loading_more: bool,
    back: Vec<String>,
    forward: Vec<String>,
    path_input: Entity<InputState>,
    rt: tokio::runtime::Handle,
    api: Arc<ApiClient>,
    on_confirm: ConfirmFn,
    window_handle: AnyWindowHandle,
    _subscriptions: Vec<Subscription>,
}

impl LocalFilePicker {
    pub fn new(
        mode: PickerMode,
        initial_path: Option<String>,
        on_confirm: ConfirmFn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        let path_input = cx.new(|cx| InputState::new(window, cx).placeholder("输入路径后回车"));
        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(&path_input, window, |this, _input, ev, _window, cx| {
            match ev {
                InputEvent::PressEnter { .. } => {
                    this.goto_input(cx);
                    #[cfg(windows)]
                    _window.blur(cx);
                }
                #[cfg(windows)]
                InputEvent::Focus | InputEvent::Blur => {
                    let value = this.path_text(matches!(ev, InputEvent::Focus));
                    _input.update(cx, |s, cx| s.set_value(value, _window, cx));
                    cx.notify();
                }
                _ => {}
            }
        }));
        let mut picker = Self {
            mode,
            current_path: String::new(),
            parent_path: None,
            #[cfg(windows)]
            roots: Rc::default(),
            directory_loaded: false,
            entries: Vec::new(),
            selected: HashSet::new(),
            has_more: false,
            page: 0,
            loading: true,
            loading_more: false,
            back: Vec::new(),
            forward: Vec::new(),
            path_input,
            rt,
            api,
            on_confirm,
            window_handle: window.window_handle(),
            _subscriptions: subs,
        };
        picker.init(initial_path, cx);
        picker
    }

    fn init(&mut self, initial: Option<String>, cx: &mut Context<Self>) {
        let (rt, api) = (self.rt.clone(), self.api.clone());
        cx.spawn(async move |this, cx| {
            let initial = initial.filter(|p| !p.is_empty());
            // Windows 即使指定了起始目录，也需要后端返回的驱动器或白名单目录。
            let roots = if cfg!(windows) || initial.is_none() {
                api::call_api(&rt, move || async move { api.get_roots().await }).await.ok()
            } else {
                None
            };
            let _ = this.update(cx, |this, cx| {
                let default_path = roots.and_then(|r| {
                    #[cfg(windows)]
                    {
                        this.roots = r.roots.into();
                    }
                    r.default_path
                });
                this.current_path = initial
                    .or(default_path)
                    .or_else(|| dirs::home_dir().map(|p| p.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| "/".into());
                this.load_entries(false, cx);
            });
        }).detach();
    }

    fn load_entries(&mut self, append: bool, cx: &mut Context<Self>) {
        if append && (self.loading || self.loading_more || !self.has_more) {
            return;
        }
        if append {
            self.loading_more = true;
        } else {
            self.loading = true;
            self.directory_loaded = false;
            self.page = 0;
        }
        let path = self.current_path.clone();
        let page = if append { self.page + 1 } else { 0 };
        let (rt, api) = (self.rt.clone(), self.api.clone());
        cx.notify();
        #[cfg(windows)]
        if path.is_empty() {
            self.parent_path = None;
            self.has_more = false;
            cx.spawn(async move |this, cx| {
                let result = api::call_api(&rt, move || async move { api.get_roots().await }).await;
                let _ = this.update(cx, |this, cx| {
                    if !this.current_path.is_empty() { return; }
                    this.loading = false;
                    this.loading_more = false;
                    match result {
                        Ok(data) => this.roots = data.roots.into(),
                        Err(e) => {
                            this.roots = Rc::default();
                            let _ = this.window_handle.update(cx, |_, w, cx| {
                                crate::components::toast::show(w, cx, crate::bridge::ToastKind::Error, e.message())
                            });
                        }
                    }
                    this.entries = this.roots.to_vec();
                    this.sync_path_input(cx);
                    cx.notify();
                });
            }).detach();
            return;
        }
        cx.spawn(async move |this, cx| {
            let (api2, path2) = (api.clone(), path.clone());
            let result = api::call_api(&rt, move || async move {
                api2.list_directory(&path2, page, 100, "name", "asc", None).await
            }).await;
            let _ = this.update(cx, |this, cx| {
                if this.current_path != path {
                    return;
                }
                this.loading = false;
                this.loading_more = false;
                match result {
                    Ok(data) => {
                        this.directory_loaded = true;
                        if append { this.entries.extend(data.entries); } else { this.entries = data.entries; }
                        this.current_path = data.current_path;
                        this.parent_path = data.parent_path;
                        #[cfg(windows)]
                        if this.parent_path.is_none() {
                            this.parent_path = Some(String::new());
                        }
                        this.has_more = data.has_more;
                        this.page = data.page;
                        this.sync_path_input(cx);
                    }
                    Err(e) => {
                        if !append {
                            this.entries.clear();
                            this.parent_path = None;
                            this.has_more = false;
                            this.sync_path_input(cx);
                        }
                        let msg = match &e {
                            api::ApiError::Business { code, message } => crate::api::filesystem::friendly_error(*code, message),
                            _ => e.message(),
                        };
                        let wh = this.window_handle;
                        let _ = wh.update(cx, |_, w, cx| crate::components::toast::show(w, cx, crate::bridge::ToastKind::Error, msg));
                    }
                }
                cx.notify();
            });
        }).detach();
    }

    #[cfg(windows)]
    fn path_text(&self, editing: bool) -> String {
        if editing || self.roots.is_empty() {
            self.current_path.clone()
        } else {
            split_drive(&self.current_path).1.to_string()
        }
    }

    fn sync_path_input(&self, cx: &mut Context<Self>) {
        let input = self.path_input.clone();
        let wh = self.window_handle;
        let _ = wh.update(cx, |_, w, cx| {
            #[cfg(windows)]
            let path = self.path_text(input.read(cx).focus_handle(cx).is_focused(w));
            #[cfg(not(windows))]
            let path = self.current_path.clone();
            input.update(cx, |s, cx| s.set_value(path, w, cx));
        });
    }

    fn navigate(&mut self, path: String, cx: &mut Context<Self>) {
        if self.current_path != path {
            self.back.push(self.current_path.clone());
            self.forward.clear();
        }
        self.current_path = path;
        self.selected.clear();
        self.load_entries(false, cx);
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.back.pop() {
            self.forward.push(self.current_path.clone());
            self.current_path = p;
            self.selected.clear();
            self.load_entries(false, cx);
        }
    }

    fn go_forward(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.forward.pop() {
            self.back.push(self.current_path.clone());
            self.current_path = p;
            self.selected.clear();
            self.load_entries(false, cx);
        }
    }

    fn go_up(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.parent_path.clone() {
            self.navigate(p, cx);
        }
    }

    fn goto_input(&mut self, cx: &mut Context<Self>) {
        let path = self.path_input.read(cx).value().trim().to_string();
        if path.is_empty() { return; }
        let (rt, api) = (self.rt.clone(), self.api.clone());
        cx.spawn(async move |this, cx| {
            let (api2, path2) = (api.clone(), path.clone());
            let result = api::call_api(&rt, move || async move { api2.goto_path(&path2).await }).await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(g) = result {
                    if g.valid {
                        let resolved = g.resolved_path.clone();
                        this.navigate(resolved, cx);
                    }
                }
            });
        }).detach();
    }

    fn toggle(&mut self, path: String, checked: bool, cx: &mut Context<Self>) {
        if checked { self.selected.insert(path); } else { self.selected.remove(&path); }
        cx.notify();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.directory_loaded { return; }
        let paths = match self.mode {
            PickerMode::Directory => vec![self.current_path.clone()],
            PickerMode::Files => self.selected.iter().cloned().collect(),
        };
        if paths.is_empty() { return; }
        (self.on_confirm)(paths, window, cx);
        window.close_dialog(cx);
    }
}

impl Render for LocalFilePicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::design::palette(cx);
        let mode = self.mode;
        let sel_count = self.selected.len();

        // 导航栏
        let path_bar = p.input(&self.path_input).large();
        #[cfg(windows)]
        let editing = self.path_input.read(cx).focus_handle(cx).is_focused(_window);
        #[cfg(windows)]
        let path_bar = path_bar.when(!editing && !self.roots.is_empty(), |bar| {
            let picker = cx.entity().downgrade();
            let roots = self.roots.clone();
            let label = split_drive(&self.current_path).0.to_string();
            bar.prefix(
                Button::new("fp-drives").ghost().small().label(label).icon(IconName::ChevronDown)
                    .dropdown_menu_with_anchor(gpui_kit::Anchor::TopLeft, move |menu, _, _| {
                        let home = picker.clone();
                        let mut menu = menu.scrollable(true).max_h(px(260.))
                            .item(PopupMenuItem::new("此电脑").on_click(move |_, _, cx| {
                                let _ = home.update(cx, |this, cx| this.navigate(String::new(), cx));
                            }))
                            .item(PopupMenuItem::separator());
                        for root in roots.iter() {
                            let picker = picker.clone();
                            let path = root.path.clone();
                            menu = menu.item(PopupMenuItem::new(root.name.clone())
                                .on_click(move |_, _, cx| {
                                    let _ = picker.update(cx, |this, cx| this.navigate(path.clone(), cx));
                                }));
                        }
                        menu
                    }),
            )
        });
        let nav = h_flex().gap_1().items_center()
            .child(Button::new("fp-back").ghost().small().icon(IconName::ArrowLeft).disabled(self.back.is_empty()).on_click(cx.listener(|this, _, _, cx| this.go_back(cx))))
            .child(Button::new("fp-fwd").ghost().small().icon(IconName::ArrowRight).disabled(self.forward.is_empty()).on_click(cx.listener(|this, _, _, cx| this.go_forward(cx))))
            .child(Button::new("fp-up").ghost().small().icon(IconName::ArrowUp).disabled(self.loading || self.parent_path.is_none()).on_click(cx.listener(|this, _, _, cx| this.go_up(cx))))
            .child(Button::new("fp-refresh").ghost().small().icon(IconName::RefreshCw).on_click(cx.listener(|this, _, _, cx| { let p = this.current_path.clone(); this.navigate(p, cx); })))
            .child(div().flex_1().min_w_0().child(path_bar));

        // 列表
        let picker = cx.entity().downgrade();
        let mut list = v_flex().gap_0p5().max_h(px(360.)).overflow_y_scrollbar();
        if self.loading {
            list = list.child(div().py_4().text_center().child("加载中..."));
        } else if self.entries.is_empty() {
            let message = if self.current_path.is_empty() {
                "没有可用的驱动器或目录"
            } else if self.directory_loaded {
                "空目录"
            } else {
                "无法读取目录"
            };
            list = list.child(div().py_4().text_center().text_color(p.muted).child(message));
        } else {
            for (ix, e) in self.entries.iter().enumerate() {
                let is_dir = e.entry_type == EntryType::Directory;
                let path = e.path.clone();
                let name = e.name.clone();
                let size = e.size;
                let enter_path = path.clone();
                let checked = self.selected.contains(&path);
                let icon = file_icons::render_icon(&name, is_dir, 20.);
                let mut row = h_flex()
                    .id(("fp-entry", ix))
                    .gap_2()
                    .items_center()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(p.text.alpha(0.05)));
                if mode == PickerMode::Files && self.directory_loaded {
                    let picker = picker.clone();
                    let sel_path2 = path.clone();
                    row = row.child(
                        div().on_mouse_down(gpui_kit::MouseButton::Left, |_, w, cx| { w.prevent_default(); cx.stop_propagation(); })
                            .child(Checkbox::new(("fp-sel", ix)).checked(checked).on_change(move |c, _, cx| {
                                let c = *c;
                                let p = sel_path2.clone();
                                let _ = picker.update(cx, |this, cx| this.toggle(p, c, cx));
                            })),
                    );
                }
                row = row
                    .child(icon)
                    .child(div().flex_1().truncate().child(name))
                    .child(div().text_color(p.muted).child(if is_dir { "-".to_string() } else { size.map(util::format_size).unwrap_or_else(|| "-".into()) }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_dir {
                            this.navigate(enter_path.clone(), cx);
                        } else if mode == PickerMode::Files {
                            let checked = this.selected.contains(&enter_path);
                            this.toggle(enter_path.clone(), !checked, cx);
                        }
                    }));
                list = list.child(row);
            }
            if self.has_more {
                list = list.child(
                    Button::new("fp-more").ghost().small().label("加载更多")
                        .on_click(cx.listener(|this, _, _, cx| this.load_entries(true, cx))),
                );
            }
        }

        let confirm_label = match mode {
            PickerMode::Directory => "选择此目录",
            PickerMode::Files => "上传",
        };
        let confirm_disabled = !self.directory_loaded || (mode == PickerMode::Files && sel_count == 0);

        v_flex().gap_3().w(px(560.))
            .child(nav)
            .child(list)
            .child(
                h_flex().w_full().gap_2().justify_between().items_center()
                    .child(div().text_color(p.muted).child(match mode {
                        PickerMode::Files => format!("已选择 {sel_count} 项"),
                        PickerMode::Directory if cfg!(windows) && self.current_path.is_empty() => "请选择驱动器或目录".into(),
                        PickerMode::Directory => self.current_path.clone(),
                    }))
                    .child(h_flex().gap_2()
                        .child(Button::new("fp-cancel").label("取消").on_click(|_, w, cx| w.close_dialog(cx)))
                        .child(Button::new("fp-confirm").primary().label(confirm_label).disabled(confirm_disabled)
                            .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))))),
            )
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::split_drive;

    #[test]
    fn drive_prefix_keeps_root_separator_and_unicode() {
        assert_eq!(split_drive("C:\\"), ("C:", "\\"));
        assert_eq!(split_drive(r"d:\下载\项目"), ("d:", r"\下载\项目"));
    }

    #[test]
    fn computer_and_network_paths_have_no_drive_prefix() {
        for path in ["", r"\\server\共享", "下载"] {
            assert_eq!(split_drive(path), ("此电脑", path));
        }
    }
}
