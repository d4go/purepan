//! 应用内文本查看页:直接读取网盘小文件内容并以只读代码编辑器展示。

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity,
    FontWeight, IntoElement, ParentElement as _, Render, Styled as _, Window, div, px,
};

use crate::api::file::FileItemWithEncryption;
use crate::api::media::MAX_TEXT_PREVIEW_BYTES;
use crate::api::{self, ApiClient};
use crate::bridge::ToastKind;
use crate::components::{app_title_bar, toast};
use crate::design::{self, Palette, font, icon, radius, space};
use crate::file_icons;
use crate::state::Backend;
use crate::util;

enum TextState {
    Loading,
    Ready {
        size: u64,
        encoding: String,
        lines: usize,
        truncated: bool,
    },
    Error(String),
}

pub struct TextPreviewView {
    file_name: String,
    file_path: String,
    file_size: u64,
    content: String,
    state: TextState,
    editor: Option<Entity<EditorState>>,
    rt: tokio::runtime::Handle,
    api: Arc<ApiClient>,
    on_download: Rc<dyn Fn(&mut Window, &mut App)>,
}

impl TextPreviewView {
    pub fn new(
        file: &FileItemWithEncryption,
        on_download: Rc<dyn Fn(&mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let b = cx.global::<Backend>();
        let (rt, api) = (b.rt.clone(), b.api.clone());
        let file_name = util::display_name(file);
        let mut view = Self {
            file_path: file.file.path.clone(),
            file_size: file.file.size,
            file_name,
            content: String::new(),
            state: TextState::Loading,
            editor: None,
            rt,
            api,
            on_download,
        };
        view.load(window, cx);
        view
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state = TextState::Loading;
        self.editor = None;
        cx.notify();
        let rt = self.rt.clone();
        let api = self.api.clone();
        let path = self.file_path.clone();
        let size = self.file_size;
        cx.spawn_in(window, async move |this, cx| {
            let api2 = api.clone();
            let result = api::call_api(&rt, move || async move {
                api2.read_text(&path, size, MAX_TEXT_PREVIEW_BYTES).await
            })
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(text) => {
                        let lines = if text.content.is_empty() {
                            0
                        } else {
                            text.content.lines().count()
                        };
                        let language = util::text_highlight_language(&this.file_name);
                        let content = text.content.clone();
                        let editor = cx.new(|cx| {
                            let state = EditorState::new(window, cx);
                            let state = match language {
                                Some(lang) => state.language(lang),
                                None => state,
                            };
                            state.default_value(content)
                        });
                        this.editor = Some(editor);
                        this.content = text.content;
                        this.state = TextState::Ready {
                            size: text.size,
                            encoding: text.encoding,
                            lines,
                            truncated: text.truncated,
                        };
                    }
                    Err(e) => {
                        this.state = TextState::Error(e.message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_header(&self, p: &Palette) -> AnyElement {
        let download = self.on_download.clone();
        let mut meta = format!(
            "{} · {}",
            util::file_type(&self.file_name),
            util::format_size(self.file_size)
        );
        if let TextState::Ready {
            size,
            encoding,
            lines,
            truncated,
        } = &self.state
        {
            meta = format!(
                "{} · {} · {} 行{}",
                util::format_size(*size),
                encoding,
                lines,
                if *truncated { " · 已截断" } else { "" }
            );
        }
        let copy_btn = matches!(self.state, TextState::Ready { .. }).then(|| {
            let content = self.content.clone();
            Button::new("text-copy")
                .ghost()
                .small()
                .icon(IconName::Copy)
                .label("复制")
                .on_click(move |_, window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(content.clone()));
                    toast::show(window, cx, ToastKind::Success, "已复制全部内容");
                })
        });

        h_flex()
            .h(px(56.))
            .px(space::XL)
            .gap(space::SM)
            .items_center()
            .flex_shrink_0()
            .child(
                div()
                    .flex_shrink_0()
                    .child(file_icons::render_icon(&self.file_name, false, 22.)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .truncate()
                            .text_size(font::MD)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text)
                            .child(self.file_name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(font::XS)
                            .text_color(p.muted)
                            .child(meta),
                    ),
            )
            .when_some(copy_btn, |row, btn| row.child(btn))
            .child(
                Button::new("text-download")
                    .secondary()
                    .small()
                    .icon(IconName::Download)
                    .label("下载")
                    .on_click(move |_, window, cx| download(window, cx)),
            )
            .into_any_element()
    }

    fn render_body(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        match &self.state {
            TextState::Loading => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(space::MD)
                .text_size(font::MD)
                .text_color(p.muted)
                .child(Spinner::new().with_size(px(24.)).color(p.primary))
                .child("正在读取文本内容…")
                .into_any_element(),
            TextState::Error(message) => {
                let retry_view = cx.entity().downgrade();
                let download = self.on_download.clone();
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(space::MD)
                    .child(Icon::new(IconName::CircleAlert).size(icon::XL).text_color(p.danger))
                    .child(
                        div()
                            .max_w(px(460.))
                            .text_center()
                            .text_size(font::MD)
                            .text_color(p.text)
                            .child(message.clone()),
                    )
                    .child(
                        h_flex()
                            .gap(space::SM)
                            .child(
                                Button::new("text-retry")
                                    .secondary()
                                    .small()
                                    .icon(IconName::RefreshCw)
                                    .label("重试")
                                    .on_click(move |_, window, cx| {
                                        let _ = retry_view.update(cx, |this, cx| {
                                            this.load(window, cx);
                                        });
                                    }),
                            )
                            .child(
                                Button::new("text-download-err")
                                    .primary()
                                    .small()
                                    .icon(IconName::Download)
                                    .label("下载文件")
                                    .on_click(move |_, window, cx| download(window, cx)),
                            ),
                    )
                    .into_any_element()
            }
            TextState::Ready { .. } => {
                let body: AnyElement = match &self.editor {
                    Some(editor) => div()
                        .size_full()
                        .child(
                            Editor::new(editor)
                                .readonly(true)
                                .bordered(false)
                                .appearance(false)
                                .size_full(),
                        )
                        .into_any_element(),
                    None => div().into_any_element(),
                };
                div()
                    .flex_1()
                    .min_h_0()
                    .px(space::LG)
                    .pb(space::LG)
                    .child(
                        v_flex()
                            .size_full()
                            .min_h_0()
                            .overflow_hidden()
                            .rounded(radius::MD)
                            .border_1()
                            .border_color(p.border)
                            .bg(p.card)
                            .child(body),
                    )
                    .into_any_element()
            }
        }
    }
}

impl Render for TextPreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = design::palette(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .min_w_0()
            .overflow_hidden()
            .bg(p.card)
            .child(app_title_bar::render(p.card, |_, window, _| window.remove_window()))
            .child(self.render_header(&p))
            .child(self.render_body(&p, cx))
    }
}
