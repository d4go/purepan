//! 网盘文件浏览页:极简卡片网格(悬停多选 / 更多菜单 / 悬浮操作条)。
//! 数据层仍复用 FilesDelegate(分页 / 搜索 / 预热重试),展示层换成卡片网格。

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{
    Disableable as _, Icon, InteractiveElementExt as _, Sizable as _, TitleBar,
    WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Bounds, Context, Div, Entity, Focusable,
    FontWeight, InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _, Render,
    RenderImage, Stateful, StatefulInteractiveElement as _, Styled as _, StyledImage as _,
    Subscription, Task, WeakEntity, Window, WindowBounds, WindowOptions, div, img, px, size,
};
use purepan_backend::server::events::{TaskEvent, TransferEvent};
use purepan_backend::server::websocket::WsServerMessage;

use crate::api::file::{self, FileItemWithEncryption};
use crate::api::media::MAX_TEXT_PREVIEW_BYTES;
use crate::api::{self, ApiClient};
use crate::bridge::{EventHub, ToastKind, UiEvent};
use crate::components::app_sidebar::Nav;
use crate::components::dialogs::file_picker::{LocalFilePicker, PickerMode};
use crate::components::{file_browser, toast};
use crate::design::{self, Palette, font, icon, radius, space};
use crate::file_icons;
use crate::state::task_cache::v_str;
use crate::state::{AuthStore, Backend, TaskCache};
use crate::views::text_preview::TextPreviewView;
use crate::views::video_player::VideoPlayerView;
use crate::util;

const PAGE_SIZE: u32 = 50;
const SEARCH_PAGE_SIZE: u32 = 100;
const MAX_WARMUP_RETRIES: u32 = 120;
const COL_NAME_ICON: f32 = 30.;
const COL_SIZE_W: f32 = 92.;
const COL_TYPE_W: f32 = 88.;
const COL_TIME_W: f32 = 138.;
const COL_CHECK_W: f32 = 28.;

fn is_transfer_completed_event(event: &TaskEvent) -> bool {
    matches!(event, TaskEvent::Transfer(TransferEvent::Completed { .. }))
}

pub(crate) fn queue_upload_paths(
    paths: Vec<PathBuf>,
    remote_dir: String,
    uid: u64,
    window: &Window,
    cx: &App,
) {
    if paths.is_empty() {
        return;
    }
    let backend = cx.global::<Backend>();
    let (rt, api) = (backend.rt.clone(), backend.api.clone());
    let total = paths.len();
    window
        .spawn(cx, async move |cx| {
            let target = remote_dir.clone();
            let result = api::call_api(&rt, move || async move {
                api.queue_local_paths(paths, &target, uid).await
            })
            .await;
            let (kind, message) = match result {
                Ok(queued) if queued == total => (
                    ToastKind::Success,
                    format!("已加入上传队列 {queued} 项，目标目录 {remote_dir}"),
                ),
                Ok(queued) => (
                    ToastKind::Warning,
                    format!("已加入上传队列 {queued} 项，{} 项失败", total - queued),
                ),
                Err(error) => (ToastKind::Error, error.message()),
            };
            let _ = cx.update(|window, cx| toast::show(window, cx, kind, message));
        })
        .detach();
}

// ───────────────────────── 表格 Delegate ─────────────────────────

pub struct FilesDelegate {
    pub files: Vec<FileItemWithEncryption>,
    pub selected: HashSet<u64>,
    pub active_fs_id: Option<u64>,
    pub current_dir: String,
    pub has_more: bool,
    pub loading: bool,
    pub loading_more: bool,
    pub warming_up: bool,
    pub is_search: bool,
    pub search_keyword: String,
    page: u32,
    search_page: u32,
    search_has_more: bool,
    sort: Option<(usize, ColumnSort)>,
    request_version: u64,
    warmup_retries: u32,
    rt: tokio::runtime::Handle,
    api: Arc<ApiClient>,
    view: WeakEntity<FilesView>,
}

impl FilesDelegate {
    fn new(rt: tokio::runtime::Handle, api: Arc<ApiClient>, view: WeakEntity<FilesView>) -> Self {
        Self {
            files: Vec::new(),
            selected: HashSet::new(),
            active_fs_id: None,
            current_dir: "/".into(),
            has_more: true,
            loading: false,
            loading_more: false,
            warming_up: false,
            is_search: false,
            search_keyword: String::new(),
            page: 1,
            search_page: 1,
            search_has_more: false,
            sort: None,
            request_version: 0,
            warmup_retries: 0,
            rt,
            api,
            view,
        }
    }

    /// 加载目录(append=false 切目录/刷新;true 滚动下一页)。
    pub fn load_files(&mut self, dir: &str, append: bool, cx: &mut Context<TableState<Self>>) {
        if !append {
            self.warming_up = false;
            self.warmup_retries = 0;
        }
        self.request_files(dir, append, cx);
    }

    fn request_files(&mut self, dir: &str, append: bool, cx: &mut Context<TableState<Self>>) {
        if append && (self.loading || self.loading_more || !self.hasMore()) {
            return;
        }
        self.request_version += 1;
        let version = self.request_version;
        if append {
            self.loading_more = true;
        } else {
            self.loading = true;
            self.loading_more = false;
            self.page = 1;
            self.has_more = true;
        }
        let request_page = if append { self.page + 1 } else { 1 };
        let dir = dir.to_string();
        let (rt, api) = (self.rt.clone(), self.api.clone());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let (api2, dir2) = (api.clone(), dir.clone());
            let result = api::call_api(&rt, move || async move {
                api2.file_list(&dir2, request_page, PAGE_SIZE).await
            })
            .await;
            let _ = this.update(cx, |state, cx| {
                let d = state.delegate_mut();
                if d.request_version != version {
                    return;
                }
                d.warming_up = false;
                match result {
                    Ok(data) => {
                        d.warmup_retries = 0;
                        if append {
                            d.files.extend(data.list);
                        } else {
                            d.files = data.list;
                            d.current_dir = dir.clone();
                            d.selected.clear();
                        }
                        d.has_more = data.has_more;
                        d.page = data.page;
                        d.apply_sort();
                    }
                    Err(e) => {
                        d.has_more = false;
                        let msg = e.message();
                        if !append && msg.contains("未登录或客户端未初始化") {
                            d.warming_up = true;
                            d.warmup_retries += 1;
                            if d.warmup_retries > MAX_WARMUP_RETRIES {
                                d.warming_up = false;
                                d.warmup_retries = 0;
                                d.toast(cx, ToastKind::Error, "客户端初始化超时,请稍后手动刷新重试");
                            } else {
                                d.schedule_warmup_retry(dir.clone(), version, cx);
                            }
                        } else {
                            d.toast(cx, ToastKind::Error, msg);
                        }
                    }
                }
                d.loading = false;
                d.loading_more = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn schedule_warmup_retry(
        &self,
        dir: String,
        version: u64,
        cx: &mut Context<TableState<Self>>,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let _ = this.update(cx, |state, cx| {
                let d = state.delegate_mut();
                if d.warming_up && d.request_version == version {
                    d.request_files(&dir, false, cx);
                }
            });
        })
        .detach();
    }

    pub fn load_more_search(&mut self, cx: &mut Context<TableState<Self>>) {
        if self.loading || self.loading_more || !self.search_has_more {
            return;
        }
        self.loading_more = true;
        let version = self.request_version;
        let next_page = self.search_page + 1;
        let key = self.search_keyword.clone();
        let (rt, api) = (self.rt.clone(), self.api.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (api2, key2) = (api.clone(), key.clone());
            let result = api::call_api(&rt, move || async move {
                api2.search_files(&key2, next_page, SEARCH_PAGE_SIZE, 1).await
            })
            .await;
            let _ = this.update(cx, |state, cx| {
                let d = state.delegate_mut();
                if d.request_version != version {
                    return;
                }
                d.loading_more = false;
                if let Ok(data) = result {
                    d.files.extend(data.list);
                    d.search_has_more = data.has_more;
                    d.search_page = next_page;
                    d.apply_sort();
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn search(&mut self, key: &str, cx: &mut Context<TableState<Self>>) {
        self.is_search = true;
        self.search_keyword = key.to_string();
        self.search_page = 1;
        self.search_has_more = false;
        self.loading = true;
        self.loading_more = false;
        self.warming_up = false;
        self.files.clear();
        self.selected.clear();
        self.request_version += 1;
        let version = self.request_version;
        let key = key.to_string();
        let (rt, api) = (self.rt.clone(), self.api.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (api2, key2) = (api.clone(), key.clone());
            let result = api::call_api(&rt, move || async move {
                api2.search_files(&key2, 1, SEARCH_PAGE_SIZE, 1).await
            })
            .await;
            let _ = this.update(cx, |state, cx| {
                let d = state.delegate_mut();
                if d.request_version != version {
                    return;
                }
                d.loading = false;
                match result {
                    Ok(data) => {
                        d.files = data.list;
                        d.search_has_more = data.has_more;
                        d.apply_sort();
                    }
                    Err(e) => d.toast(cx, ToastKind::Error, e.message()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn exit_search(&mut self, cx: &mut Context<TableState<Self>>) {
        self.is_search = false;
        self.search_keyword.clear();
        let dir = self.current_dir.clone();
        self.load_files(&dir, false, cx);
    }

    fn hasMore(&self) -> bool {
        if self.is_search { self.search_has_more } else { self.has_more }
    }

    fn apply_sort(&mut self) {
        let Some((col, order)) = self.sort else { return };
        if order == ColumnSort::Default {
            return;
        }
        let asc = order == ColumnSort::Ascending;
        self.files.sort_by(|a, b| {
            // 文件夹始终排在文件前面,与网盘客户端习惯一致。
            let dir_ord = b.file.isdir.cmp(&a.file.isdir);
            if dir_ord != std::cmp::Ordering::Equal {
                return dir_ord;
            }
            let ord = match col {
                1 => util::display_name(a).to_lowercase().cmp(&util::display_name(b).to_lowercase()),
                2 => a.file.size.cmp(&b.file.size),
                3 => util::file_type(&util::display_name(a)).cmp(util::file_type(&util::display_name(b))),
                4 => a.file.server_mtime.cmp(&b.file.server_mtime),
                _ => std::cmp::Ordering::Equal,
            };
            if asc { ord } else { ord.reverse() }
        });
    }

    fn toast(&self, cx: &mut App, kind: ToastKind, msg: impl Into<String>) {
        let msg = msg.into();
        let _ = self.view.update(cx, |v, cx| v.toast(cx, kind, msg));
    }

    pub fn selected_files(&self) -> Vec<FileItemWithEncryption> {
        self.files
            .iter()
            .filter(|f| self.selected.contains(&f.file.fs_id))
            .cloned()
            .collect()
    }
}

impl TableDelegate for FilesDelegate {
    fn columns_count(&self, _: &App) -> usize {
        5
    }

    fn rows_count(&self, _: &App) -> usize {
        self.files.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        match col_ix {
            0 => Column::new("sel", "").width(px(48.)),
            1 => Column::new("name", "文件名").sortable().min_width(px(320.)),
            2 => Column::new("size", "大小").sortable().width(px(100.)),
            3 => Column::new("mtime", "修改时间").sortable().width(px(160.)),
            4 => Column::new("type", "类型").width(px(100.)),
            _ => Column::new("x", ""),
        }
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        self.sort = Some((col_ix, sort));
        self.apply_sort();
        cx.notify();
    }

    fn render_tr(&mut self, row_ix: usize, _window: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        let p = design::palette(cx);
        let view = self.view.clone();
        let Some((fs_id, is_dir, path)) = self.files.get(row_ix)
            .map(|f| (f.file.fs_id, f.file.isdir == 1, f.file.path.clone()))
        else {
            return div().id(("file-row", row_ix));
        };
        let active = self.active_fs_id == Some(fs_id);
        let view_click = view.clone();
        let view_dbl = view.clone();
        div()
            .id(("file-row", row_ix))
            .when(active, |d| d.bg(p.selected_bg))
            // 桌面端习惯:单击选中,双击打开目录 / 下载文件
            .on_click(move |_, _, cx| {
                let _ = view_click.update(cx, |v, cx| {
                    v.table.update(cx, |state, cx| {
                        state.delegate_mut().active_fs_id = Some(fs_id);
                        cx.notify();
                    });
                });
            })
            .on_double_click(move |_, window, cx| {
                if is_dir {
                    let _ = view_dbl.update(cx, |v, cx| v.navigate_to_dir(path.clone(), cx));
                } else {
                    let _ = view_dbl.update(cx, |v, cx| {
                        let f = v.delegate(cx).files.iter().find(|f| f.file.fs_id == fs_id).cloned();
                        if let Some(f) = f {
                            v.open_file(f, window, cx);
                        }
                    });
                }
            })
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(f) = self.files.get(row_ix).cloned() else { return menu };
        let view = self.view.clone();
        let mk = |label: &'static str, icon: IconName, action: FileAction| {
            let view = view.clone();
            let f = f.clone();
            PopupMenuItem::new(label)
                .icon(icon)
                .on_click(move |_, window, cx| {
                    let f = f.clone();
                    let _ = view.update(cx, |v, cx| v.handle_file_action(action, f, window, cx));
                })
        };
        let name = util::display_name(&f);
        let is_dir = f.file.isdir == 1;
        let encrypted = f.is_encrypted || f.is_encrypted_folder;
        let menu = if is_dir {
            menu.item(mk("打开", IconName::FolderOpen, FileAction::Open))
        } else if !encrypted && util::is_text_previewable(&name) {
            menu.item(mk("查看", IconName::FileText, FileAction::Open))
        } else if !encrypted && util::is_video_streamable(&name) {
            menu.item(mk("在线播放", IconName::CirclePlay, FileAction::Open))
        } else if !encrypted && util::is_audio_streamable(&name) {
            menu.item(mk("播放音乐", IconName::Music, FileAction::Open))
        } else {
            menu
        };
        menu.item(mk("下载", IconName::Download, FileAction::Download))
            .item(mk("分享", IconName::Share2, FileAction::Share))
            .item(mk("重命名", IconName::Pencil, FileAction::Rename))
            .item(mk("复制到…", IconName::Copy, FileAction::Copy))
            .item(mk("移动到…", IconName::Move, FileAction::Move))
            .item(PopupMenuItem::separator())
            .item(mk("删除", IconName::Trash, FileAction::Delete))
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(f) = self.files.get(row_ix).cloned() else { return div().into_any_element() };
        let p = design::palette(cx);
        match col_ix {
            0 => {
                let fs_id = f.file.fs_id;
                let checked = self.selected.contains(&fs_id);
                let view = self.view.clone();
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .child(
                        Checkbox::new(("sel", row_ix))
                            .checked(checked)
                            .on_change(move |checked, _, cx| {
                                let checked = *checked;
                                let _ = view.update(cx, |v, cx| {
                                    v.toggle_select(fs_id, checked, cx);
                                });
                            }),
                    )
                    .into_any_element()
            }
            1 => {
                let name = util::display_name(&f);
                let (icon, color) = if f.file.isdir == 1 {
                    (IconName::Folder, p.folder_icon)
                } else {
                    let (icon, _, fg) = design::file_visual(&name, p.is_dark);
                    (icon, fg)
                };
                let encrypted = f.is_encrypted || f.is_encrypted_folder;
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(Icon::new(icon).size(icon::MD).text_color(color))
                    .child(div().truncate().child(name))
                    .when(encrypted, |this| {
                        this.child(Icon::new(IconName::Lock).size(icon::SM).text_color(p.muted))
                    })
                    .into_any_element()
            }
            2 => div()
                .w_full()
                .text_right()
                .child(if f.file.isdir == 1 { "-".to_string() } else { util::format_size(f.file.size) })
                .into_any_element(),
            3 => div().child(util::format_timestamp(f.file.server_mtime)).into_any_element(),
            4 => div().child(if f.file.isdir == 1 { "文件夹".to_string() } else { util::file_type(&f.file.server_filename).to_string() }).into_any_element(),
            _ => div().into_any_element(),
        }
    }

    fn has_more(&self, _: &App) -> bool {
        self.hasMore()
    }

    fn load_more_threshold(&self) -> usize {
        10
    }

    fn load_more(&mut self, _window: &mut Window, cx: &mut Context<TableState<Self>>) {
        if self.is_search {
            self.load_more_search(cx);
        } else {
            let dir = self.current_dir.clone();
            self.load_files(&dir, true, cx);
        }
    }

    fn loading(&self, _: &App) -> bool {
        self.loading
    }

    fn render_empty(&mut self, _window: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let msg = if self.is_search { "未找到匹配的文件" } else { "当前目录为空" };
        let p = design::palette(cx);
        h_flex()
            .size_full()
            .justify_center()
            .items_center()
            .text_color(p.muted)
            .child(msg)
            .into_any_element()
    }
}

#[derive(Clone, Copy)]
pub enum FileAction {
    Open,
    Download,
    Share,
    Rename,
    Copy,
    Move,
    Delete,
}

fn card_menu(
    menu: PopupMenu,
    f: FileItemWithEncryption,
    view: WeakEntity<FilesView>,
) -> PopupMenu {
    let is_dir = f.file.isdir == 1;
    let mk = |label: &'static str, icon: IconName, action: FileAction| {
        let view = view.clone();
        let f = f.clone();
        PopupMenuItem::new(label)
            .icon(icon)
            .on_click(move |_, window, cx| {
                let f = f.clone();
                let _ = view.update(cx, |v, cx| v.handle_file_action(action, f, window, cx));
            })
    };
    let menu = if is_dir {
        menu.item(mk("打开", IconName::FolderOpen, FileAction::Open))
    } else {
        let name = util::display_name(&f);
        let encrypted = f.is_encrypted || f.is_encrypted_folder;
        if !encrypted && util::is_text_previewable(&name) {
            menu.item(mk("查看", IconName::FileText, FileAction::Open))
        } else if !encrypted && util::is_video_streamable(&name) {
            menu.item(mk("在线播放", IconName::CirclePlay, FileAction::Open))
        } else if !encrypted && util::is_audio_streamable(&name) {
            menu.item(mk("播放音乐", IconName::Music, FileAction::Open))
        } else {
            menu
        }
    };
    menu.item(mk("下载", IconName::Download, FileAction::Download))
        .item(mk("分享", IconName::Share2, FileAction::Share))
        .item(mk("重命名", IconName::Pencil, FileAction::Rename))
        .item(mk("复制到…", IconName::Copy, FileAction::Copy))
        .item(mk("移动到…", IconName::Move, FileAction::Move))
        .item(PopupMenuItem::separator())
        .item(mk("删除", IconName::Trash, FileAction::Delete))
}

/// 文件行悬停时显示的快捷操作图标按钮。
fn quick_action(
    id: (&'static str, u64),
    icon: IconName,
    file: FileItemWithEncryption,
    action: FileAction,
    view: WeakEntity<FilesView>,
    p: &Palette,
) -> AnyElement {
    let hover_bg = p.primary_soft;
    let color = p.primary_text;
    div()
        .id(id)
        .size(px(26.))
        .flex_shrink_0()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |style| style.bg(hover_bg))
        .child(Icon::new(icon).size(px(15.)).text_color(color))
        .on_mouse_down(gpui_kit::MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let file = file.clone();
            let _ = view.update(cx, |v, cx| v.handle_file_action(action, file, window, cx));
        })
        .into_any_element()
}

// ───────────────────────── 页面视图 ─────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Grid,
    List,
}

pub struct FilesView {
    pub table: Entity<TableState<FilesDelegate>>,
    search_input: Entity<InputState>,
    new_folder_input: Entity<InputState>,
    rename_input: Entity<InputState>,
    rename_target: Option<FileItemWithEncryption>,
    delete_targets: Vec<FileItemWithEncryption>,
    busy: bool,
    hovered: Option<u64>,
    open_menu: Option<u64>,
    view_mode: ViewMode,
    search_open: bool,
    avatar: Option<Arc<RenderImage>>,
    hub: Entity<EventHub>,
    window_handle: AnyWindowHandle,
    _subscriptions: Vec<Subscription>,
    _load_task: Option<Task<()>>,
}

impl FilesView {
    pub fn new(hub: Entity<EventHub>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        let view = cx.entity().downgrade();
        let table = cx.new(|cx| TableState::new(FilesDelegate::new(rt, api, view), window, cx));

        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索"));
        let new_folder_input = cx.new(|cx| InputState::new(window, cx).placeholder("请输入文件夹名称"));
        let rename_input = cx.new(|cx| InputState::new(window, cx).placeholder("输入新名称"));

        let mut subs = vec![cx.observe(&table, |_, _, cx| cx.notify())];
        subs.push(cx.subscribe_in(&search_input, window, |this, _, ev, _window, cx| match ev {
            InputEvent::PressEnter { .. } => this.do_search(cx),
            InputEvent::Change => {
                // 清空输入框(含内置清除按钮)时退出搜索态,恢复目录列表
                if this.search_input.read(cx).value().trim().is_empty() && this.delegate(cx).is_search {
                    this.table.update(cx, |state, cx| state.delegate_mut().exit_search(cx));
                    cx.notify();
                }
            }
            _ => {}
        }));
        subs.push(cx.subscribe(&hub, |this, _, ev, cx| match ev {
            UiEvent::AccountChanged { .. } => {
                this.navigate_to_dir("/".into(), cx);
                this.load_avatar(cx);
            }
            UiEvent::WsMessage(msg) => {
                let completed = match msg {
                    WsServerMessage::Event { event } => {
                        is_transfer_completed_event(&event.event)
                    }
                    WsServerMessage::EventBatch { events } => events
                        .iter()
                        .any(|e| is_transfer_completed_event(&e.event)),
                    _ => false,
                };
                if completed {
                    this.reload_current_dir(cx);
                }
            }
            _ => {}
        }));

        let mut view = Self {
            table,
            search_input,
            new_folder_input,
            rename_input,
            rename_target: None,
            delete_targets: Vec::new(),
            busy: false,
            hovered: None,
            open_menu: None,
            view_mode: ViewMode::List,
            search_open: false,
            avatar: None,
            hub,
            window_handle: window.window_handle(),
            _subscriptions: subs,
            _load_task: None,
        };
        view.navigate_to_dir("/".into(), cx);
        view.load_avatar(cx);
        view
    }

    /// 加载当前账号头像(与设置页一致,走后端代理下载)。
    fn load_avatar(&mut self, cx: &mut Context<Self>) {
        let Some(url) = cx
            .global::<AuthStore>()
            .active_account()
            .and_then(|a| a.avatar_url.clone())
        else {
            return;
        };
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let a = api.clone();
            let r = api::call_api(&rt, move || async move { a.fetch_avatar(&url).await }).await;
            if let Ok(bytes) = r {
                if let Some(image) = util::decode_image_bytes(&bytes) {
                    let _ = this.update(cx, |this, cx| {
                        this.avatar = Some(image);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn delegate<'a>(&self, cx: &'a App) -> &'a FilesDelegate {
        self.table.read(cx).delegate()
    }

    pub fn upload_target(&self, cx: &App) -> Option<String> {
        let directory = self.delegate(cx);
        (!directory.loading && !directory.warming_up).then(|| directory.current_dir.clone())
    }

    pub fn navigate_to_dir(&mut self, dir: String, cx: &mut Context<Self>) {
        self.hovered = None;
        self.open_menu = None;
        // 退出搜索态
        self.table.update(cx, |state, cx| {
            let d = state.delegate_mut();
            d.is_search = false;
            d.search_keyword.clear();
            d.load_files(&dir, false, cx);
        });
        cx.notify();
    }

    fn reload_current_dir(&mut self, cx: &mut Context<Self>) {
        let (dir, is_search) = {
            let d = self.delegate(cx);
            (d.current_dir.clone(), d.is_search)
        };
        if is_search || self.busy {
            return;
        }
        self.hovered = None;
        self.open_menu = None;
        self.table.update(cx, |state, cx| {
            state.delegate_mut().load_files(&dir, false, cx);
        });
        cx.notify();
    }

    fn do_search(&mut self, cx: &mut Context<Self>) {
        let key = self.search_input.read(cx).value().trim().to_string();
        if key.is_empty() {
            return;
        }
        self.hovered = None;
        self.open_menu = None;
        self.table.update(cx, |state, cx| state.delegate_mut().search(&key, cx));
        cx.notify();
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |s, cx| s.clean(window, cx));
        self.table.update(cx, |state, cx| state.delegate_mut().exit_search(cx));
        cx.notify();
    }

    pub fn toggle_select(&mut self, fs_id: u64, checked: bool, cx: &mut Context<Self>) {
        self.table.update(cx, |state, cx| {
            let d = state.delegate_mut();
            if checked { d.selected.insert(fs_id); } else { d.selected.remove(&fs_id); }
            cx.notify();
        });
        cx.notify();
    }

    fn select_all(&mut self, checked: bool, cx: &mut Context<Self>) {
        self.table.update(cx, |state, cx| {
            let d = state.delegate_mut();
            d.selected.clear();
            if checked {
                d.selected.extend(d.files.iter().map(|f| f.file.fs_id));
            }
            cx.notify();
        });
        cx.notify();
    }

    pub fn toast(&self, cx: &mut Context<Self>, kind: ToastKind, msg: impl Into<String>) {
        let msg = msg.into();
        let wh = self.window_handle;
        let _ = wh.update(cx, |_, window, cx| toast::show(window, cx, kind, msg.clone()));
    }

    /// 同步(点击/对话框回调)上下文里不能重入 `AnyWindowHandle::update`,
    /// 必须用回调提供的 window 直接弹 toast。
    pub fn toast_sync(&self, window: &mut Window, cx: &mut Context<Self>, kind: ToastKind, msg: impl Into<String>) {
        toast::show(window, cx, kind, msg.into());
    }

    pub fn handle_file_action(&mut self, action: FileAction, f: FileItemWithEncryption, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            FileAction::Open => {
                if f.file.isdir == 1 {
                    self.navigate_to_dir(f.file.path.clone(), cx);
                } else {
                    self.open_file(f, window, cx);
                }
            }
            FileAction::Rename => self.open_rename_dialog(f, window, cx),
            FileAction::Delete => self.open_delete_confirm(vec![f], window, cx),
            FileAction::Download => self.download_files(vec![f], window, cx),
            FileAction::Copy => self.open_copy_move_picker(false, vec![f], window, cx),
            FileAction::Move => self.open_copy_move_picker(true, vec![f], window, cx),
            FileAction::Share => self.open_share_dialog(vec![f], window, cx),
        }
    }

    /// 双击或右键“打开”:支持预览的文本/视频在应用内打开,其余走下载。
    fn open_file(&mut self, f: FileItemWithEncryption, window: &mut Window, cx: &mut Context<Self>) {
        let name = util::display_name(&f);
        let encrypted = f.is_encrypted || f.is_encrypted_folder;
        if !encrypted && util::is_text_previewable(&name) {
            self.open_text_viewer(f, window, cx);
        } else if !encrypted && util::is_video_streamable(&name) {
            self.open_video_player(f, window, cx);
        } else if !encrypted && util::is_audio_streamable(&name) {
            self.open_video_player(f, window, cx);
        } else {
            self.download_files(vec![f], window, cx);
        }
    }

    fn viewer_download_callback(
        &self,
        file: FileItemWithEncryption,
        cx: &mut Context<Self>,
    ) -> Rc<dyn Fn(&mut Window, &mut App)> {
        let main_window = self.window_handle;
        let download_view = cx.entity().downgrade();
        Rc::new(move |_window, cx| {
            let file = file.clone();
            let _ = main_window.update(cx, |_, window, cx| {
                window.activate_window();
                let _ = download_view.update(cx, |v, cx| {
                    v.download_files(vec![file], window, cx);
                });
            });
        })
    }

    fn open_text_viewer(
        &mut self,
        f: FileItemWithEncryption,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if f.is_encrypted || f.is_encrypted_folder {
            self.toast_sync(
                window,
                cx,
                ToastKind::Warning,
                "加密文件暂不支持在线查看，请下载后查看",
            );
            return;
        }
        if f.file.size > MAX_TEXT_PREVIEW_BYTES {
            self.toast_sync(
                window,
                cx,
                ToastKind::Warning,
                "文本文件超过 2MB，请下载后查看",
            );
            return;
        }
        let on_download = self.viewer_download_callback(f.clone(), cx);
        let file = f;
        cx.spawn_in(window, async move |_this, cx| {
            let task = cx.update(|_, app| {
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(1040.), px(700.)),
                        app,
                    ))),
                    window_min_size: Some(size(px(680.), px(480.))),
                    app_id: Some("com.d4go.PurePan".into()),
                    icon: Some(crate::util::app_icon()),
                    ..TitleBar::window_options()
                };
                let file = file.clone();
                let on_download = on_download.clone();
                gpui_kit::open_window(options, app, move |window, cx| {
                    let title = format!("{} - PurePan", util::display_name(&file));
                    window.set_window_title(&title);
                    cx.new(|cx| TextPreviewView::new(&file, on_download.clone(), window, cx))
                })
            });
            match task {
                Ok(task) => {
                    if let Err(e) = task.await {
                        tracing::error!("打开文本查看窗口失败: {e:#}");
                    }
                }
                Err(e) => tracing::error!("打开文本查看窗口失败: {e}"),
            }
        })
        .detach();
    }

    fn open_video_player(
        &mut self,
        f: FileItemWithEncryption,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if f.is_encrypted || f.is_encrypted_folder {
            self.toast_sync(
                window,
                cx,
                ToastKind::Warning,
                "加密文件暂不支持在线播放，请下载后查看",
            );
            return;
        }
        let is_audio = util::is_audio_streamable(&util::display_name(&f));
        let on_download = self.viewer_download_callback(f.clone(), cx);
        let file = f;
        cx.spawn_in(window, async move |_this, cx| {
            let task = cx.update(|_, app| {
                let (width, height, min_width, min_height) = if is_audio {
                    (560., 470., 460., 390.)
                } else {
                    (1120., 720., 800., 520.)
                };
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(width), px(height)),
                        app,
                    ))),
                    window_min_size: Some(size(px(min_width), px(min_height))),
                    app_id: Some("com.d4go.PurePan".into()),
                    icon: Some(crate::util::app_icon()),
                    ..TitleBar::window_options()
                };
                let file = file.clone();
                let on_download = on_download.clone();
                gpui_kit::open_window(options, app, move |window, cx| {
                    let title = format!("{} - PurePan", util::display_name(&file));
                    window.set_window_title(&title);
                    cx.new(|cx| VideoPlayerView::new(&file, on_download.clone(), window, cx))
                })
            });
            match task {
                Ok(task) => {
                    if let Err(e) = task.await {
                        tracing::error!("打开视频播放窗口失败: {e:#}");
                    }
                }
                Err(e) => tracing::error!("打开视频播放窗口失败: {e}"),
            }
        })
        .detach();
    }

    // ── 新建文件夹 ──
    fn open_new_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = false;
        let view = cx.entity().clone();
        let input = self.new_folder_input.clone();
        let dir = self.delegate(cx).current_dir.clone();
        input.update(cx, |s, cx| s.clean(window, cx));
        let busy_view = view.clone();
        window.open_dialog(cx, move |dialog: Dialog, _, cx| {
            let busy = busy_view.read(cx).busy;
            let p = design::palette(cx);
            let view3 = view.clone();
            let view_ok = view.clone();
            dialog
                .title("新建文件夹")
                .width(px(500.))
                .child(
                    v_flex().w_full().gap_3()
                        .child(design::form_row(Some("文件夹名"), p.input(&input).large().w_full(), &p))
                        .child(design::form_row(
                            Some("当前路径"),
                            div().w_full().min_w_0().truncate().text_size(font::SM).text_color(p.muted).child(dir.clone()),
                            &p,
                        )),
                )
                .footer(
                    h_flex().gap_2().justify_end()
                        .child(Button::new("nf-cancel").label("取消").disabled(busy).on_click(|_, w, cx| w.close_dialog(cx)))
                        .child(Button::new("nf-ok").primary().label("创建").loading(busy).disabled(busy).on_click(move |_, window, cx| {
                            view3.update(cx, |v, cx| v.create_folder(window, cx));
                        })),
                )
                .on_ok(move |_, window, cx| {
                    view_ok.update(cx, |v, cx| v.create_folder(window, cx));
                    false
                })
        });
    }

    fn create_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let name = self.new_folder_input.read(cx).value().trim().to_string();
        if let Some(err) = file::validate_filename(&name) {
            self.toast_sync(window, cx, ToastKind::Error, err);
            return;
        }
        self.busy = true;
        cx.notify();
        let dir = self.delegate(cx).current_dir.clone();
        let path = file::join_path(&dir, &name);
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let (api2, path2) = (api.clone(), path.clone());
            let result = api::call_api(&rt, move || async move { api2.create_folder(&path2).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(_) => {
                        let _ = this.window_handle.update(cx, |_, w, cx| w.close_all_dialogs(cx));
                        this.toast(cx, ToastKind::Success, "文件夹创建成功");
                        let dir = this.delegate(cx).current_dir.clone();
                        this.navigate_to_dir(dir, cx);
                    }
                    Err(e) => this.toast(cx, ToastKind::Error, e.message()),
                }
                cx.notify();
            });
        }).detach();
    }

    // ── 重命名 ──
    fn open_rename_dialog(&mut self, f: FileItemWithEncryption, window: &mut Window, cx: &mut Context<Self>) {
        self.rename_target = Some(f.clone());
        self.busy = false;
        let name = util::display_name(&f);
        let input = self.rename_input.clone();
        let view = cx.entity().clone();
        let original = name.clone();
        let dir = file::dirname(&f.file.path);
        input.update(cx, |s, cx| s.set_value(name.clone(), window, cx));
        let busy_view = view.clone();
        window.open_dialog(cx, move |dialog: Dialog, _, cx| {
            let busy = busy_view.read(cx).busy;
            let p = design::palette(cx);
            let view3 = view.clone();
            let view_ok = view.clone();
            dialog.title("重命名").width(px(500.))
                .child(v_flex().w_full().gap_3()
                    .child(design::form_row(
                        Some("原名称"),
                        div().w_full().min_w_0().truncate().text_size(font::SM).text_color(p.muted).child(original.clone()),
                        &p,
                    ))
                    .child(design::form_row(Some("新名称"), p.input(&input).large().w_full(), &p))
                    .child(design::form_row(
                        Some("所在目录"),
                        div().w_full().min_w_0().truncate().text_size(font::SM).text_color(p.muted).child(dir.clone()),
                        &p,
                    )))
                .footer(h_flex().gap_2().justify_end()
                    .child(Button::new("rn-cancel").label("取消").disabled(busy).on_click(|_, w, cx| w.close_dialog(cx)))
                    .child(Button::new("rn-ok").primary().label("确定").loading(busy).disabled(busy).on_click(move |_, window, cx| {
                        view3.update(cx, |v, cx| v.confirm_rename(window, cx));
                    })))
                .on_ok(move |_, window, cx| {
                    view_ok.update(cx, |v, cx| v.confirm_rename(window, cx));
                    false
                })
        });
    }

    fn confirm_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(target) = self.rename_target.clone() else { return };
        let newname = self.rename_input.read(cx).value().trim().to_string();
        if let Some(err) = file::validate_filename(&newname) {
            self.toast_sync(window, cx, ToastKind::Error, err);
            return;
        }
        self.busy = true;
        cx.notify();
        let item = file::RenameItem { path: target.file.path.clone(), newname, id: target.file.fs_id };
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let (api2, item2) = (api.clone(), item.clone());
            let result = api::call_api(&rt, move || async move { api2.rename_file(&item2).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(file::FileOperationOutcome::Success { .. }) => {
                        let _ = this.window_handle.update(cx, |_, w, cx| w.close_all_dialogs(cx));
                        this.toast(cx, ToastKind::Success, "重命名成功");
                        let dir = this.delegate(cx).current_dir.clone();
                        this.navigate_to_dir(dir, cx);
                    }
                    Ok(file::FileOperationOutcome::Failed { message, .. }) => this.toast(cx, ToastKind::Error, message),
                    Err(e) => this.toast(cx, ToastKind::Error, e.message()),
                }
                cx.notify();
            });
        }).detach();
    }

    // ── 删除 ──
    fn open_delete_confirm(&mut self, files: Vec<FileItemWithEncryption>, window: &mut Window, cx: &mut Context<Self>) {
        self.delete_targets = files;
        self.busy = false;
        let count = self.delete_targets.len();
        let view = cx.entity().clone();
        let busy_view = view.clone();
        window.open_dialog(cx, move |dialog: Dialog, _, cx| {
            let busy = busy_view.read(cx).busy;
            let view3 = view.clone();
            let view_ok = view.clone();
            dialog.title("删除确认").width(px(460.))
                .child(format!("确定删除选中的 {count} 项吗?删除后将移入回收站。"))
                .footer(h_flex().gap_2().justify_end()
                    .child(Button::new("del-cancel").label("取消").disabled(busy).on_click(|_, w, cx| w.close_dialog(cx)))
                    .child(Button::new("del-ok").danger().label("删除").loading(busy).disabled(busy).on_click(move |_, _, cx| {
                        view3.update(cx, |v, cx| v.confirm_delete(cx));
                    })))
                .on_ok(move |_, _, cx| {
                    view_ok.update(cx, |v, cx| v.confirm_delete(cx));
                    false
                })
        });
    }

    fn confirm_delete(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let paths: Vec<String> = self.delete_targets.iter().map(|f| f.file.path.clone()).collect();
        if paths.is_empty() { return; }
        self.busy = true;
        cx.notify();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let (api2, paths2) = (api.clone(), paths.clone());
            let result = api::call_api(&rt, move || async move { api2.delete_files(&paths2).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(data) => {
                        let _ = this.window_handle.update(cx, |_, w, cx| w.close_all_dialogs(cx));
                        if data.failed_paths.is_empty() {
                            this.toast(cx, ToastKind::Success, format!("已删除 {} 项", data.deleted_count));
                        } else {
                            this.toast(cx, ToastKind::Warning, format!("删除 {} 项,失败 {} 项", data.deleted_count, data.failed_paths.len()));
                        }
                        let dir = this.delegate(cx).current_dir.clone();
                        this.navigate_to_dir(dir, cx);
                    }
                    Err(api::ApiError::Business { code: 132, message }) => {
                        let _ = this.window_handle.update(cx, |_, w, cx| w.close_all_dialogs(cx));
                        this.toast(cx, ToastKind::Error, format!("{message}(触发风控,请前往 pan.baidu.com 验证)"));
                    }
                    Err(e) => this.toast(cx, ToastKind::Error, e.message()),
                }
                cx.notify();
            });
        }).detach();
    }

    // ── 复制 / 移动 ──
    fn open_copy_move_picker(&mut self, move_op: bool, files: Vec<FileItemWithEncryption>, window: &mut Window, cx: &mut Context<Self>) {
        if files.is_empty() {
            self.toast_sync(window, cx, ToastKind::Warning, "请先选择文件或文件夹");
            return;
        }
        // 禁选:同源父目录(精确);移动时还禁选源文件夹子树
        let mut blocked_exact: Vec<String> = files.iter().map(|f| file::dirname(&f.file.path)).collect();
        blocked_exact.sort();
        blocked_exact.dedup();
        let blocked_paths: Vec<String> = if move_op {
            files.iter().filter(|f| f.file.isdir == 1).map(|f| f.file.path.clone()).collect()
        } else {
            Vec::new()
        };
        let initial = self.delegate(cx).current_dir.clone();
        let view = cx.entity().downgrade();
        let title = if move_op { "选择移动目标文件夹" } else { "选择复制目标文件夹" };
        let on_confirm: std::rc::Rc<dyn Fn(String, &mut Window, &mut App)> = std::rc::Rc::new(move |dest, _window, cx| {
            let files = files.clone();
            let _ = view.update(cx, move |v, cx| v.do_copy_move(move_op, files, dest, cx));
        });
        let picker = cx.new(|cx| {
            crate::components::dialogs::netdisk_picker::NetdiskPicker::new(
                &initial, blocked_paths, blocked_exact, on_confirm, window, cx,
            )
        });
        window.open_dialog(cx, move |dialog: Dialog, _, _| dialog.title(title).width(px(560.)).child(picker.clone()));
    }

    fn do_copy_move(&mut self, move_op: bool, files: Vec<FileItemWithEncryption>, dest: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        let items: Vec<file::FileOperationItem> = files.iter().map(|f| file::FileOperationItem {
            path: f.file.path.clone(),
            dest: dest.clone(),
            newname: file::basename(&f.file.path),
        }).collect();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let result = if move_op {
                let (api2, items2) = (api.clone(), items.clone());
                api::call_api(&rt, move || async move { api2.move_files(&items2).await }).await
            } else {
                let (api2, items2) = (api.clone(), items.clone());
                api::call_api(&rt, move || async move { api2.copy_files(&items2).await }).await
            };
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                let verb = if move_op { "移动" } else { "复制" };
                match result {
                    Ok(file::FileOperationOutcome::Success { .. }) => {
                        this.toast(cx, ToastKind::Success, format!("{verb}成功"));
                        let dir = this.delegate(cx).current_dir.clone();
                        this.navigate_to_dir(dir, cx);
                    }
                    Ok(file::FileOperationOutcome::Failed { message, still_running, .. }) => {
                        if still_running {
                            this.toast(cx, ToastKind::Info, format!("{verb}任务仍在进行,请稍后刷新查看"));
                        } else {
                            this.toast(cx, ToastKind::Error, message);
                        }
                    }
                    Err(e) => this.toast(cx, ToastKind::Error, e.message()),
                }
                cx.notify();
            });
        }).detach();
    }

    // ── 下载(支持 ask_each_time 目录选择) ──
    fn download_files(&mut self, files: Vec<FileItemWithEncryption>, window: &mut Window, cx: &mut Context<Self>) {
        if files.is_empty() {
            self.toast_sync(window, cx, ToastKind::Warning, "请先选择要下载的文件或文件夹");
            return;
        }
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let cfg = api::call_api(&rt, { let api = api.clone(); move || async move { api.get_config().await } }).await;
            let (ask, default_dir) = match cfg {
                Ok(c) => (c.download.ask_each_time, c.download.download_dir.display().to_string()),
                Err(_) => (false, "downloads".into()),
            };
            let _ = this.update(cx, |this, cx| {
                if ask {
                    let view = cx.entity().downgrade();
                    let files2 = files.clone();
                    let on_confirm: std::rc::Rc<dyn Fn(Vec<String>, &mut Window, &mut App)> =
                        std::rc::Rc::new(move |paths, _w, cx| {
                            if let Some(dir) = paths.first() {
                                let dir = dir.clone();
                                let files = files2.clone();
                                let _ = view.update(cx, move |v, cx| v.do_download_batch(files, dir, cx));
                            }
                        });
                    let wh = this.window_handle;
                    let initial = default_dir.clone();
                    let _ = wh.update(cx, move |_, window, cx| {
                        let picker = cx.new(|cx| {
                            crate::components::dialogs::file_picker::LocalFilePicker::new(
                                crate::components::dialogs::file_picker::PickerMode::Directory,
                                Some(initial), on_confirm, window, cx,
                            )
                        });
                        window.open_dialog(cx, move |d: Dialog, _, _| d.title("选择下载目录").width(px(640.)).child(picker.clone()));
                    });
                } else {
                    this.do_download_batch(files.clone(), default_dir, cx);
                }
            });
        }).detach();
    }

    fn do_download_batch(&mut self, files: Vec<FileItemWithEncryption>, dir: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        let items: Vec<api::download::BatchDownloadItem> = files.iter().map(|f| api::download::BatchDownloadItem {
            fs_id: f.file.fs_id,
            path: f.file.path.clone(),
            name: util::display_name(f),
            is_dir: f.file.isdir == 1,
            size: if f.file.isdir == 1 { None } else { Some(f.file.size) },
            original_name: f.original_name.clone(),
        }).collect();
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        cx.spawn(async move |this, cx| {
            let (api2, items2, dir2) = (api.clone(), items.clone(), dir.clone());
            let result = api::call_api(&rt, move || async move {
                api2.create_downloads_batch(&items2, &dir2, None).await
            }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(resp) => {
                        let ok = resp.task_ids.len() + resp.folder_task_ids.len();
                        if resp.failed.is_empty() {
                            this.toast(cx, ToastKind::Success, format!("已加入下载队列({ok} 项)"));
                        } else {
                            this.toast(cx, ToastKind::Warning, format!("加入 {ok} 项,失败 {} 项", resp.failed.len()));
                        }
                    }
                    Err(e) => this.toast(cx, ToastKind::Error, e.message()),
                }
                cx.notify();
            });
        }).detach();
    }

    fn open_upload_picker(
        &mut self,
        mode: PickerMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(remote_dir) = self.upload_target(cx) else {
            return;
        };
        let Some(uid) = cx.global::<AuthStore>().signed_in_uid() else {
            return;
        };
        let on_confirm: std::rc::Rc<dyn Fn(Vec<String>, &mut Window, &mut App)> =
            std::rc::Rc::new(move |paths, window, cx| {
                let paths = paths.into_iter().map(PathBuf::from).collect();
                queue_upload_paths(paths, remote_dir.clone(), uid, window, cx);
            });
        let title = match mode {
            PickerMode::Files => "选择上传文件",
            PickerMode::Directory => "选择要上传的文件夹",
        };
        let picker = cx.new(|cx| LocalFilePicker::new(mode, None, on_confirm, window, cx));
        window.open_dialog(cx, move |d: Dialog, _, _| {
            d.title(title).width(px(640.)).child(picker.clone())
        });
    }

    // ── 分享 / 转存 ──
    fn open_share_dialog(&mut self, files: Vec<FileItemWithEncryption>, window: &mut Window, cx: &mut Context<Self>) {
        if files.is_empty() { self.toast_sync(window, cx, ToastKind::Warning, "请先选择要分享的文件"); return; }
        let paths: Vec<String> = files.iter().map(|f| f.file.path.clone()).collect();
        let dlg = cx.new(|cx| crate::components::dialogs::share_dialog::ShareDialog::new(paths.clone(), window, cx));
        window.open_dialog(cx, move |d: Dialog, _, _| d.title("分享").width(px(560.)).child(dlg.clone()));
    }

    fn open_transfer_dialog(&mut self, direct: bool, window: &mut Window, cx: &mut Context<Self>) {
        let initial = self.delegate(cx).current_dir.clone();
        let view = cx.entity().downgrade();
        let on_success: std::rc::Rc<dyn Fn(&mut Window, &mut App)> = std::rc::Rc::new(move |_w, cx| {
            let _ = view.update(cx, |v, cx| { let dir = v.delegate(cx).current_dir.clone(); v.navigate_to_dir(dir, cx); });
        });
        let dlg = cx.new(|cx| crate::components::dialogs::transfer_dialog::TransferDialog::new(direct, &initial, on_success, window, cx));
        let title = if direct { "分享直下" } else { "转存" };
        window.open_dialog(cx, move |d: Dialog, _, _| d.title(title).width(px(600.)).child(dlg.clone()));
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.table.update(cx, |state, cx| {
            state.delegate_mut().selected.clear();
            cx.notify();
        });
        cx.notify();
    }

    fn crumb(
        &self,
        label: String,
        path: String,
        current: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(gpui_kit::SharedString::from(format!("crumb:{path}")))
            .cursor_pointer()
            .truncate()
            .max_w(px(220.))
            .when(current, |d| {
                d.text_color(p.text).font_weight(FontWeight::MEDIUM)
            })
            .when(!current, |d| {
                d.text_color(p.muted).hover(|s| s.text_color(p.text))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.navigate_to_dir(path.clone(), cx)))
            .child(label)
            .into_any_element()
    }

    fn toggle_sort(&mut self, col: usize, cx: &mut Context<Self>) {
        self.table.update(cx, |state, cx| {
            let d = state.delegate_mut();
            let order = match d.sort {
                Some((c, ColumnSort::Ascending)) if c == col => ColumnSort::Descending,
                Some((c, ColumnSort::Descending)) if c == col => ColumnSort::Ascending,
                _ => ColumnSort::Ascending,
            };
            d.sort = Some((col, order));
            d.apply_sort();
            cx.notify();
        });
        cx.notify();
    }

    fn render_view_toggle_button(
        id: &'static str,
        icon: IconName,
        active: bool,
        mode: ViewMode,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active_bg = p.card;
        let active_fg = p.primary_text;
        let idle_fg = p.muted;
        let hover_fg = p.text;
        div()
            .id(id)
            .h(px(26.))
            .w(px(30.))
            .rounded(radius::SM)
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(active, |d| d.bg(active_bg))
            .text_color(if active { active_fg } else { idle_fg })
            .when(!active, |d| d.hover(move |style| style.text_color(hover_fg)))
            .child(Icon::new(icon).size(px(15.)).text_color(if active { active_fg } else { idle_fg }))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.view_mode != mode {
                    this.view_mode = mode;
                    this.hovered = None;
                    this.open_menu = None;
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    fn render_view_toggle(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .rounded(radius::MD)
            .bg(p.inset)
            .p(px(2.))
            .gap(px(1.))
            .child(Self::render_view_toggle_button(
                "files-view-list",
                IconName::List,
                self.view_mode == ViewMode::List,
                ViewMode::List,
                p,
                cx,
            ))
            .child(Self::render_view_toggle_button(
                "files-view-grid",
                IconName::LayoutGrid,
                self.view_mode == ViewMode::Grid,
                ViewMode::Grid,
                p,
                cx,
            ))
            .into_any_element()
    }

    fn render_sort_cell(
        &self,
        id: &'static str,
        label: &'static str,
        col: usize,
        width: Option<f32>,
        sort: Option<(usize, ColumnSort)>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = sort.and_then(|(c, order)| (c == col).then_some(order));
        let (arrow, arrow_color) = match active {
            Some(ColumnSort::Ascending) => (IconName::ChevronUp, p.primary_text),
            Some(ColumnSort::Descending) => (IconName::ChevronDown, p.primary_text),
            _ => (IconName::ArrowUpDown, p.faint.alpha(0.7)),
        };
        let fg = if active.is_some() { p.primary_text } else { p.muted };
        let hover_fg = p.text;
        let mut cell = div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(4.))
            .flex_shrink_0()
            .cursor_pointer()
            .text_size(font::XS)
            .font_weight(if active.is_some() {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .text_color(fg)
            .hover(move |style| style.text_color(hover_fg))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_sort(col, cx)))
            .child(label)
            .child(Icon::new(arrow).size(px(12.)).text_color(arrow_color));
        cell = match width {
            Some(width) => cell.w(px(width)),
            None => cell.flex_1().min_w_0().pl(px(COL_NAME_ICON + 8.)),
        };
        cell.into_any_element()
    }

    fn render_table_header(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let (all_selected, sort) = {
            let d = self.delegate(cx);
            let all_selected = !d.files.is_empty()
                && d.files.iter().all(|f| d.selected.contains(&f.file.fs_id));
            (all_selected, d.sort)
        };
        let view = cx.entity().downgrade();
        h_flex()
            .h(px(38.))
            .px(space::SM)
            .gap(space::MD)
            .items_center()
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .w(px(COL_CHECK_W))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .child(
                        Checkbox::new("files-select-all")
                            .checked(all_selected)
                            .on_change(move |checked, _, cx| {
                                let checked = *checked;
                                let _ = view.update(cx, |v, cx| v.select_all(checked, cx));
                            }),
                    ),
            )
            .child(self.render_sort_cell("files-sort-name", "文件名", 1, None, sort, p, cx))
            .child(self.render_sort_cell("files-sort-size", "大小", 2, Some(COL_SIZE_W), sort, p, cx))
            .child(self.render_sort_cell("files-sort-type", "类型", 3, Some(COL_TYPE_W), sort, p, cx))
            .child(self.render_sort_cell(
                "files-sort-time",
                "修改时间",
                4,
                Some(COL_TIME_W),
                sort,
                p,
                cx,
            ))
            .into_any_element()
    }

    fn render_breadcrumb(&self, dir: &str, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut row = h_flex().gap(space::SM).items_center().text_size(font::MD);
        if dir != "/" {
            let parent = file::dirname(dir);
            let hover_bg = p.primary_soft;
            row = row.child(
                div()
                    .id("files-back")
                    .flex_shrink_0()
                    .cursor_pointer()
                    .px(space::XS)
                    .py(px(2.))
                    .rounded(radius::SM)
                    .text_size(font::SM)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.primary_text)
                    .hover(move |style| style.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.navigate_to_dir(parent.clone(), cx);
                    }))
                    .child("返回上一级"),
            );
            row = row.child(div().flex_shrink_0().w(px(1.)).h(px(14.)).bg(p.border));
        }
        row = row.child(self.crumb("全部文件".into(), "/".into(), dir == "/", p, cx));
        let mut acc = String::new();
        let parts: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
        for (i, part) in parts.iter().enumerate() {
            acc.push('/');
            acc.push_str(part);
            let current = i + 1 == parts.len();
            row = row.child(
                Icon::new(IconName::ChevronRight)
                    .size(icon::SM)
                    .text_color(p.faint),
            );
            row = row.child(self.crumb((*part).to_string(), acc.clone(), current, p, cx));
        }
        row.into_any_element()
    }

    fn tool_icon(
        id: &'static str,
        icon: IconName,
        handler: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        Button::new(id)
            .ghost()
            .small()
            .icon(icon)
            .on_click(cx.listener(move |this, _, window, cx| handler(this, window, cx)))
            .into_any_element()
    }

    fn render_create_menu(pending: bool, cx: &Context<Self>) -> AnyElement {
        let button = Button::new("files-upload-new")
            .primary()
            .small()
            .icon(IconName::Plus)
            .label("上传 / 新建");
        if pending {
            return button.disabled(true).into_any_element();
        }

        let view = cx.entity().downgrade();
        button
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, _, _| {
                let item =
                    |label: &'static str,
                     icon: IconName,
                     open: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                        let view = view.clone();
                        PopupMenuItem::new(label)
                            .icon(icon)
                            .on_click(move |_, window, cx| {
                                let _ = view.update(cx, |this, cx| open(this, window, cx));
                            })
                    };
                menu.item(item(
                    "上传文件",
                    IconName::Upload,
                    |this, window, cx| {
                        this.open_upload_picker(PickerMode::Files, window, cx);
                    },
                ))
                .item(item(
                    "上传文件夹",
                    IconName::FolderUp,
                    |this, window, cx| {
                        this.open_upload_picker(PickerMode::Directory, window, cx);
                    },
                ))
                .item(item(
                    "新建文件夹",
                    IconName::FolderPlus,
                    Self::open_new_folder_dialog,
                ))
                .item(PopupMenuItem::separator())
                .item(item(
                    "转存分享链接",
                    IconName::FolderInput,
                    |this, window, cx| {
                        this.open_transfer_dialog(false, window, cx);
                    },
                ))
                .item(item(
                    "分享直下",
                    IconName::Download,
                    |this, window, cx| {
                        this.open_transfer_dialog(true, window, cx);
                    },
                ))
            })
            .into_any_element()
    }

    fn render_header(
        &self,
        dir: &str,
        is_search: bool,
        item_count: usize,
        pending: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view_toggle = self.render_view_toggle(p, cx);
        let hub = self.hub.clone();
        let search_btn = Self::tool_icon(
            "files-search",
            if self.search_open { IconName::Close } else { IconName::Search },
            move |this, window, cx| {
                this.search_open = !this.search_open;
                if this.search_open {
                    let handle = this.search_input.read(cx).focus_handle(cx);
                    window.focus(&handle, cx);
                } else {
                    this.search_input.update(cx, |s, cx| s.clean(window, cx));
                    if this.delegate(cx).is_search {
                        this.table
                            .update(cx, |state, cx| state.delegate_mut().exit_search(cx));
                    }
                }
                cx.notify();
            },
            cx,
        );

        let refresh_dir = dir.to_string();
        let refresh_btn = Self::tool_icon(
            "files-refresh",
            IconName::RefreshCw,
            move |this, _, cx| this.navigate_to_dir(refresh_dir.clone(), cx),
            cx,
        );

        let active_transfers = {
            let cache = cx.global::<TaskCache>();
            cache
                .downloads
                .values()
                .chain(cache.uploads.values())
                .filter(|v| {
                    matches!(
                        v_str(v, "status").as_str(),
                        "pending"
                            | "downloading"
                            | "uploading"
                            | "decrypting"
                            | "encrypting"
                            | "scanning"
                            | "checking_rapid"
                    )
                })
                .count()
        };
        let hub_transfer = hub.clone();
        let transfer_btn = div()
            .relative()
            .child(
                Button::new("files-transfers")
                    .ghost()
                    .small()
                    .icon(IconName::CircleArrowDown)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        hub_transfer.update(cx, |_, cx| {
                            cx.emit(UiEvent::Navigate(Nav::Downloads))
                        });
                    })),
            )
            .when(active_transfers > 0, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(-3.))
                        .right(px(-3.))
                        .min_w(px(14.))
                        .h(px(14.))
                        .px(space::XXS)
                        .rounded_full()
                        .bg(p.primary_btn)
                        .text_color(p.on_primary_btn)
                        .text_size(font::XS)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(active_transfers.to_string()),
                )
            });

        let hub_avatar = hub.clone();
        let avatar_inner: AnyElement = if let Some(image) = &self.avatar {
            img(image.clone())
                .size(px(28.))
                .rounded_full()
                .object_fit(ObjectFit::Cover)
                .border_1()
                .border_color(p.border)
                .into_any_element()
        } else {
            let username = cx.global::<AuthStore>().username();
            let initial = username
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "?".into());
            div()
                .size(px(28.))
                .rounded_full()
                .bg(p.primary_soft)
                .text_color(p.on_primary_soft)
                .text_size(font::XS)
                .font_weight(FontWeight::SEMIBOLD)
                .flex()
                .items_center()
                .justify_center()
                .child(initial)
                .into_any_element()
        };
        let avatar = div()
            .id("files-avatar")
            .size(px(28.))
            .cursor_pointer()
            .child(avatar_inner)
            .on_click(cx.listener(move |_, _, _, cx| {
                hub_avatar.update(cx, |_, cx| cx.emit(UiEvent::Navigate(Nav::Settings)));
            }));

        let search_field = self.search_open.then(|| {
            div().w(px(240.)).child(
                p.input(&self.search_input)
                    .small()
                    .cleanable(true)
                    .prefix(Icon::new(IconName::Search).size(icon::SM).text_color(p.faint)),
            )
        });

        file_browser::header(
            self.render_breadcrumb(dir, p, cx),
            (!pending).then_some(item_count),
            is_search,
            h_flex()
                .gap(space::SM)
                .items_center()
                .flex_shrink_0()
                .when_some(search_field, |this, field| this.child(field))
                .child(Self::render_create_menu(pending, cx))
                .child(view_toggle)
                .child(search_btn)
                .child(refresh_btn)
                .child(transfer_btn)
                .child(avatar),
            p,
        )
    }

    fn render_card(&self, f: &FileItemWithEncryption, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let fs_id = f.file.fs_id;
        let is_dir = f.file.isdir == 1;
        let name = util::display_name(f);
        let encrypted = f.is_encrypted || f.is_encrypted_folder;
        let selected = self.delegate(cx).selected.contains(&fs_id);
        let hovered = self.hovered == Some(fs_id);
        let menu_open = self.open_menu == Some(fs_id);
        let show_actions = hovered || menu_open || selected;
        let emphasized = hovered || menu_open;
        let icon = file_icons::render_icon(&name, is_dir, 58.);
        let meta = if is_dir {
            util::format_relative_time(f.file.server_mtime)
        } else {
            format!(
                "{} · {}",
                util::format_size(f.file.size),
                util::format_relative_time(f.file.server_mtime)
            )
        };
        let meta = if encrypted {
            h_flex()
                .gap(space::XXS)
                .items_center()
                .child(Icon::new(IconName::Lock).size(icon::SM).text_color(p.muted))
                .child(meta)
                .into_any_element()
        } else {
            meta.into_any_element()
        };

        let view_sel = cx.entity().downgrade();
        let checkbox = Checkbox::new(("card-sel", fs_id))
            .checked(selected)
            .on_change(move |checked, _, cx| {
                let checked = *checked;
                let _ = view_sel
                    .update(cx, move |v, cx| v.toggle_select(fs_id, checked, cx));
            });
        let f_more = f.clone();
        let view_more = cx.entity().downgrade();
        let view_open = cx.entity().downgrade();
        let open_id = fs_id;
        let more = Button::new(("card-more", fs_id))
            .ghost()
            .small()
            .icon(IconName::Ellipsis)
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, _, _| {
                card_menu(menu, f_more.clone(), view_more.clone())
            })
            .on_open_change(move |open, _, cx| {
                let open = *open;
                let _ = view_open.update(cx, |v, cx| {
                    if open {
                        v.open_menu = Some(open_id);
                    } else if v.open_menu == Some(open_id) {
                        v.open_menu = None;
                    }
                    cx.notify();
                });
            });

        let view_click = cx.entity().downgrade();
        let click_id = fs_id;
        let view_dbl = cx.entity().downgrade();
        let dbl_is_dir = is_dir;
        let dbl_path = f.file.path.clone();
        let dbl_file = f.clone();
        let view_ctx = cx.entity().downgrade();
        let ctx_file = f.clone();

        div()
            .id(("file-card", fs_id))
            .relative()
            .w(px(160.))
            .h(px(164.))
            .rounded(radius::LG)
            .bg(p.card)
            .border(px(1.))
            .border_color(if selected { p.primary } else { p.border })
            .shadow(p.card_shadow(hovered || selected))
            .cursor_pointer()
            .on_hover(cx.listener(move |this, hovered, _, cx| {
                let next = if *hovered {
                    Some(fs_id)
                } else if this.hovered == Some(fs_id) {
                    None
                } else {
                    this.hovered
                };
                if this.hovered != next {
                    this.hovered = next;
                    cx.notify();
                }
            }))
            .on_click(move |_, _, cx| {
                let _ = view_click.update(cx, |v, cx| {
                    v.table.update(cx, |state, cx| {
                        state.delegate_mut().active_fs_id = Some(click_id);
                        cx.notify();
                    });
                    cx.notify();
                });
            })
            .on_double_click(move |_, window, cx| {
                if dbl_is_dir {
                    let path = dbl_path.clone();
                    let _ = view_dbl.update(cx, move |v, cx| v.navigate_to_dir(path, cx));
                } else {
                    let f = dbl_file.clone();
                    let _ = view_dbl.update(cx, move |v, cx| v.open_file(f, window, cx));
                }
            })
            .child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap(space::SM)
                    .px(space::MD)
                    .child(icon)
                    .child(
                        div()
                            .w_full()
                            .text_center()
                            .truncate()
                            .text_size(font::SM)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if emphasized { p.primary_text } else { p.text })
                            .child(name),
                    )
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .flex()
                            .justify_center()
                            .text_size(font::XS)
                            .text_color(p.muted)
                            .child(meta),
                    ),
            )
            .when(show_actions, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(10.))
                        .left(px(10.))
                        .p(px(1.))
                        .rounded(radius::SM)
                        .bg(p.card)
                        .child(checkbox),
                )
            })
            .when(show_actions, |d| {
                d.child(div().absolute().top(px(8.)).right(px(8.)).child(more))
            })
            .context_menu(move |menu, _, _| {
                card_menu(menu, ctx_file.clone(), view_ctx.clone())
            })
            .into_any_element()
    }

    fn render_list_row(&self, f: &FileItemWithEncryption, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let fs_id = f.file.fs_id;
        let is_dir = f.file.isdir == 1;
        let name = util::display_name(f);
        let encrypted = f.is_encrypted || f.is_encrypted_folder;
        let selected = self.delegate(cx).selected.contains(&fs_id);
        let hovered = self.hovered == Some(fs_id);
        // 菜单展开期间保持按钮挂载,否则鼠标移到菜单上会卸载下拉菜单
        let menu_open = self.open_menu == Some(fs_id);
        let show_actions = hovered || menu_open;
        let emphasized = show_actions;
        let icon = file_icons::render_icon(&name, is_dir, COL_NAME_ICON);
        let size_text = if is_dir { "-".to_string() } else { util::format_size(f.file.size) };
        let type_text = if is_dir { "文件夹".to_string() } else { util::file_type(&name).to_string() };
        let time_text = util::format_list_time(f.file.server_mtime);

        let view_sel = cx.entity().downgrade();
        let checkbox = Checkbox::new(("row-sel", fs_id))
            .checked(selected)
            .on_change(move |checked, _, cx| {
                let checked = *checked;
                let _ = view_sel.update(cx, move |v, cx| v.toggle_select(fs_id, checked, cx));
            });
        let f_more = f.clone();
        let view_more = cx.entity().downgrade();
        let view_open = cx.entity().downgrade();
        let open_id = fs_id;
        let more = Button::new(("row-more", fs_id))
            .ghost()
            .small()
            .icon(IconName::Ellipsis)
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, _, _| {
                card_menu(menu, f_more.clone(), view_more.clone())
            })
            .on_open_change(move |open, _, cx| {
                let open = *open;
                let _ = view_open.update(cx, |v, cx| {
                    if open {
                        v.open_menu = Some(open_id);
                    } else if v.open_menu == Some(open_id) {
                        v.open_menu = None;
                    }
                    cx.notify();
                });
            });

        let view_share = cx.entity().downgrade();
        let view_download = cx.entity().downgrade();
        let view_delete = cx.entity().downgrade();
        let view_click = cx.entity().downgrade();
        let click_id = fs_id;
        let view_dbl = cx.entity().downgrade();
        let dbl_is_dir = is_dir;
        let dbl_path = f.file.path.clone();
        let dbl_file = f.clone();
        let view_ctx = cx.entity().downgrade();
        let ctx_file = f.clone();

        div()
            .id(("file-row-ui", fs_id))
            .flex()
            .h(px(50.))
            .px(space::SM)
            .gap(space::MD)
            .items_center()
            .border_b_1()
            .border_color(p.border)
            .cursor_pointer()
            .when(selected, |d| d.bg(p.primary_soft))
            .when(!selected && (hovered || menu_open), |d| d.bg(p.selected_bg))
            .on_hover(cx.listener(move |this, hovered, _, cx| {
                let next = if *hovered {
                    Some(fs_id)
                } else if this.hovered == Some(fs_id) {
                    None
                } else {
                    this.hovered
                };
                if this.hovered != next {
                    this.hovered = next;
                    cx.notify();
                }
            }))
            .on_click(move |_, _, cx| {
                let _ = view_click.update(cx, |v, cx| {
                    v.table.update(cx, |state, cx| {
                        state.delegate_mut().active_fs_id = Some(click_id);
                        cx.notify();
                    });
                    cx.notify();
                });
            })
            .on_double_click(move |_, window, cx| {
                if dbl_is_dir {
                    let path = dbl_path.clone();
                    let _ = view_dbl.update(cx, move |v, cx| v.navigate_to_dir(path, cx));
                } else {
                    let f = dbl_file.clone();
                    let _ = view_dbl.update(cx, move |v, cx| v.open_file(f, window, cx));
                }
            })
            .child(
                div()
                    .w(px(COL_CHECK_W))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .child(checkbox),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(space::SM)
                    .items_center()
                    .child(icon)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(4.))
                            .items_center()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(font::MD)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if emphasized { p.primary_text } else { p.text })
                                    .child(name.clone()),
                            )
                            .when(encrypted, |this| {
                                this.child(
                                    Icon::new(IconName::Lock)
                                        .size(icon::SM)
                                        .text_color(p.muted)
                                        .flex_shrink_0(),
                                )
                            }),
                    )
                    .when(show_actions, |this| {
                        this.child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(2.))
                                .child(quick_action(
                                    ("row-share", fs_id),
                                    IconName::Share2,
                                    f.clone(),
                                    FileAction::Share,
                                    view_share,
                                    p,
                                ))
                                .child(quick_action(
                                    ("row-download", fs_id),
                                    IconName::Download,
                                    f.clone(),
                                    FileAction::Download,
                                    view_download,
                                    p,
                                ))
                                .child(quick_action(
                                    ("row-delete", fs_id),
                                    IconName::Trash,
                                    f.clone(),
                                    FileAction::Delete,
                                    view_delete,
                                    p,
                                ))
                                .child(more),
                        )
                    }),
            )
            .child(
                div()
                    .w(px(COL_SIZE_W))
                    .text_size(font::XS)
                    .text_color(p.muted)
                    .child(size_text),
            )
            .child(
                div()
                    .w(px(COL_TYPE_W))
                    .text_size(font::XS)
                    .text_color(p.muted)
                    .child(type_text),
            )
            .child(
                div()
                    .w(px(COL_TIME_W))
                    .text_size(font::XS)
                    .text_color(p.muted)
                    .child(time_text),
            )
            .context_menu(move |menu, _, _| card_menu(menu, ctx_file.clone(), view_ctx.clone()))
            .into_any_element()
    }

    fn render_action_bar(&self, count: usize, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let bar = h_flex()
            .gap(space::XS)
            .items_center()
            .h(px(52.))
            .px(space::LG)
            .rounded_full()
            .bg(p.card)
            .border(px(1.))
            .border_color(p.border)
            .shadow(p.card_shadow(true))
            .child(
                div()
                    .px(space::SM)
                    .text_size(font::XS)
                    .text_color(p.muted)
                    .child(format!("已选择 {count} 项")),
            )
            .child(
                Button::new("fab-download")
                    .ghost()
                    .small()
                    .icon(IconName::Download)
                    .label("下载")
                    .on_click(cx.listener(|this, _, window, cx| {
                        let files = this.delegate(cx).selected_files();
                        this.download_files(files, window, cx);
                    })),
            )
            .child(
                Button::new("fab-share")
                    .ghost()
                    .small()
                    .icon(IconName::Share2)
                    .label("分享")
                    .on_click(cx.listener(|this, _, window, cx| {
                        let files = this.delegate(cx).selected_files();
                        this.open_share_dialog(files, window, cx);
                    })),
            )
            .child(
                Button::new("fab-copy")
                    .ghost()
                    .small()
                    .icon(IconName::Copy)
                    .label("复制")
                    .on_click(cx.listener(|this, _, window, cx| {
                        let files = this.delegate(cx).selected_files();
                        this.open_copy_move_picker(false, files, window, cx);
                    })),
            )
            .child(
                Button::new("fab-move")
                    .ghost()
                    .small()
                    .icon(IconName::Move)
                    .label("移动")
                    .on_click(cx.listener(|this, _, window, cx| {
                        let files = this.delegate(cx).selected_files();
                        this.open_copy_move_picker(true, files, window, cx);
                    })),
            )
            .when(count == 1, |d| {
                d.child(
                    Button::new("fab-rename")
                        .ghost()
                        .small()
                        .icon(IconName::Pencil)
                        .label("重命名")
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(f) = this.delegate(cx).selected_files().first().cloned() {
                                this.open_rename_dialog(f, window, cx);
                            }
                        })),
                )
            })
            .child(
                Button::new("fab-delete")
                    .ghost()
                    .small()
                    .icon(IconName::Trash)
                    .label("删除")
                    .on_click(cx.listener(|this, _, window, cx| {
                        let files = this.delegate(cx).selected_files();
                        this.open_delete_confirm(files, window, cx);
                    })),
            )
            .child(
                Button::new("fab-cancel")
                    .ghost()
                    .small()
                    .label("取消")
                    .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx))),
            );

        h_flex()
            .absolute()
            .bottom(px(24.))
            .left_0()
            .right_0()
            .justify_center()
            .child(bar)
            .into_any_element()
    }
}

impl Render for FilesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = design::palette(cx);
        let (dir, is_search, item_count, sel_count, warming, loading, loading_more, has_more) = {
            let d = self.delegate(cx);
            (
                d.current_dir.clone(),
                d.is_search,
                d.files.len(),
                d.selected.len(),
                d.warming_up,
                d.loading,
                d.loading_more,
                d.hasMore(),
            )
        };

        let pending = warming || loading;
        let header = self.render_header(&dir, is_search, item_count, pending, &palette, cx);

        let mut body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col();

        if pending {
            let label = if warming {
                "正在初始化客户端…"
            } else if is_search {
                "正在搜索…"
            } else {
                "正在加载文件夹…"
            };
            body = body.child(file_browser::loading_state(&palette, label));
        } else if item_count == 0 {
            let msg = if is_search { "未找到匹配的文件" } else { "当前目录为空" };
            body = body.child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(space::MD)
                    .text_color(palette.faint)
                    .child(Icon::new(IconName::FolderOpen).size(icon::XL))
                    .child(msg)
                    .when(!is_search, |empty| {
                        empty.child(div().text_size(font::XS).child("拖入本地文件或文件夹以上传"))
                    }),
            );
        } else {
            let files = self.delegate(cx).files.clone();
            let mut scroll = file_browser::scroll("files-scroll");
            match self.view_mode {
                ViewMode::Grid => {
                    let mut grid = div().flex().flex_wrap().gap(space::MD);
                    for f in &files {
                        grid = grid.child(self.render_card(f, &palette, cx));
                    }
                    scroll = scroll.child(grid);
                }
                ViewMode::List => {
                    let mut rows = v_flex();
                    rows = rows.child(self.render_table_header(&palette, cx));
                    for f in &files {
                        rows = rows.child(self.render_list_row(f, &palette, cx));
                    }
                    scroll = scroll.child(rows);
                }
            }
            if has_more {
                scroll = scroll.child(
                    h_flex().justify_center().py(space::XL).child(
                        Button::new("files-load-more")
                            .small()
                            .label(if loading_more { "加载中…" } else { "加载更多" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.table.update(cx, |state, cx| {
                                    let dir = state.delegate().current_dir.clone();
                                    if state.delegate().is_search {
                                        state.delegate_mut().load_more_search(cx);
                                    } else {
                                        state.delegate_mut().load_files(&dir, true, cx);
                                    }
                                });
                            })),
                    ),
                );
            }
            body = body.child(scroll);
        }

        if !pending && sel_count > 0 {
            body = body.child(self.render_action_bar(sel_count, &palette, cx));
        }
        if self.busy {
            body = body.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(palette.canvas.alpha(0.55))
                    .child(
                        h_flex()
                            .gap(space::SM)
                            .items_center()
                            .px(space::LG)
                            .py(space::MD)
                            .rounded(radius::MD)
                            .bg(palette.card)
                            .border(px(1.))
                            .border_color(palette.border)
                            .shadow(palette.card_shadow(true))
                            .child(Spinner::new().with_size(px(18.)).color(palette.primary))
                            .child(div().text_size(font::SM).text_color(palette.text).child("处理中…")),
                    ),
            );
        }

        v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .child(header)
            .child(body)
    }
}
