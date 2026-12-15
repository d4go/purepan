//! 全局操作反馈放在窗口底部，避开标题栏和工具栏。

use std::time::Duration;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{Anchor, App, SharedString, Window};

use crate::bridge::ToastKind;

pub fn show(
    window: &mut Window,
    cx: &mut App,
    kind: ToastKind,
    message: impl Into<SharedString>,
) {
    let message = message.into();
    // 同一类提示重复出现时更新原消息，保留不同内容和严重程度的提示。
    let key = format!("{kind:?}:{}", message);
    let note = match kind {
        ToastKind::Info => Notification::info(message),
        ToastKind::Success => Notification::success(message),
        ToastKind::Warning => Notification::warning(message),
        ToastKind::Error => Notification::error(message),
    }
    .placement(Anchor::BottomCenter)
    .id1::<ToastKind>(key);
    window.push_notification(note, cx);

    // 新提示追加在队尾。绑定本次实体，避免旧计时器提前关闭同名的新提示。
    let Some(note) = window.notifications(cx).last().map(|n| n.downgrade()) else {
        return;
    };
    let delay = Duration::from_millis(match kind {
        ToastKind::Success => 1500,
        ToastKind::Info => 2000,
        ToastKind::Warning => 2500,
        ToastKind::Error => 3500,
    });
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(delay).await;
        let _ = handle.update(cx, |_, window, cx| {
            let _ = note.update(cx, |note, cx| note.dismiss(window, cx));
        });
    })
    .detach();
}
