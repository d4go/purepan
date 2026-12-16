use gpui_kit::component::{InteractiveElementExt as _, TitleBar};
use gpui_kit::{
    App, Context, Hsla, InteractiveElement as _, IntoElement, MouseButton, MouseMoveEvent, Render,
    Styled as _, Window, WindowControlArea, div, px,
};

pub const HEIGHT: gpui_kit::Pixels = px(28.);

/// 自定义标题栏:仅右侧窗口控制按钮(组件库自带),不显示 logo 与应用名。
/// 背景由调用方传入:主窗=内容面板色(与右侧白底连成一体),登录/启动窗=canvas。
/// 高度从组件默认 34px 压到 28px(macOS 原生规格),降低顶部视觉厚度。
/// 关闭行为统一走 shell::window(关闭到托盘逻辑)。
pub fn render(
    bg: Hsla,
    on_close: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> TitleBar {
    TitleBar::new()
        .h(HEIGHT)
        .bg(bg)
        .border_b_0()
        .on_close_window(on_close)
}

struct DragStripState {
    should_move: bool,
}

impl Render for DragStripState {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// 侧栏顶部的拖拽条:让窗口在侧栏一侧也能拖动(红绿灯就压在这条上)。
/// 手感与组件库 TitleBar 一致——按下后移动才算拖动,避免把点击误判成拖拽。
pub fn drag_strip(bg: Hsla, window: &mut Window, cx: &mut App) -> impl IntoElement {
    let state = window.use_state(cx, |_, _| DragStripState { should_move: false });
    div()
        .id("sidebar-drag-strip")
        .h(HEIGHT)
        .w_full()
        .flex_shrink_0()
        .bg(bg)
        .window_control_area(WindowControlArea::Drag)
        .on_mouse_down_out(window.listener_for(&state, |state, _, _, _| {
            state.should_move = false;
        }))
        .on_mouse_down(
            MouseButton::Left,
            window.listener_for(&state, |state, _, window, _| {
                state.should_move = !window.default_prevented();
            }),
        )
        .on_mouse_up(MouseButton::Left, window.listener_for(&state, |state, _, _, _| {
            state.should_move = false;
        }))
        .on_mouse_move(window.listener_for(
            &state,
            |state, event: &MouseMoveEvent, window, _| {
                if event.pressed_button != Some(MouseButton::Left) {
                    state.should_move = false;
                    return;
                }
                if state.should_move {
                    state.should_move = false;
                    window.start_window_move();
                }
            },
        ))
        .on_double_click(|_, window, _| {
            #[cfg(target_os = "macos")]
            window.titlebar_double_click();
            #[cfg(not(target_os = "macos"))]
            window.zoom_window();
        })
}
