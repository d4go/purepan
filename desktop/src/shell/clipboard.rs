//! 系统剪贴板变更计数:用于识别「复制事件」，即使复制的内容与上一次完全相同。

#[cfg(target_os = "macos")]
pub fn sequence() -> Option<u64> {
    let pasteboard = objc2_app_kit::NSPasteboard::generalPasteboard();
    Some(pasteboard.changeCount() as u64)
}

#[cfg(target_os = "windows")]
pub fn sequence() -> Option<u64> {
    Some(unsafe {
        windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() as u64
    })
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn sequence() -> Option<u64> {
    None
}
