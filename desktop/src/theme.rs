//! 外观主题:浅色 / 深色 / 跟随系统。
//! 偏好持久化在 `[ui] theme` 配置中,启动时由 probe_boot 读取并应用;
//! 运行中可在设置页切换,系统外观变化时由窗口观察者自动同步(System 模式)。

use std::rc::Rc;

use gpui_kit::App;
use gpui_kit::component::{Theme, ThemeMode, ThemeSet};
use gpui_kit::WindowAppearance;

use purepan_backend::config::ThemeSetting;

use crate::state::{ThemePref, UiPrefs};

/// 与 `design::Palette` 同源的主题配置,让组件库控件与自绘界面共用一套色。
const PUREPAN_THEME: &str = include_str!("../assets/purepan-theme.json");

pub fn init(cx: &mut App) {
    // 兜底:首帧先跟随系统,probe_boot 读到配置后会覆盖
    Theme::sync_system_appearance(None, cx);
    install_purepan_theme(cx);
}

/// `Theme::change` 只读 `Theme.light_theme` / `dark_theme`,注册表里的自定义主题不会
/// 自动成为默认主题,因此这里直接替换这两个字段,再触发一次重载使其生效。
fn install_purepan_theme(cx: &mut App) {
    let set: ThemeSet = serde_json::from_str(PUREPAN_THEME).expect("内嵌主题 JSON 解析失败");
    let (mut light, mut dark) = (None, None);
    for theme in set.themes {
        if theme.mode.is_dark() {
            dark = Some(Rc::new(theme));
        } else {
            light = Some(Rc::new(theme));
        }
    }
    let (Some(light), Some(dark)) = (light, dark) else {
        panic!("内嵌主题 JSON 需要同时包含亮色与暗色两套主题");
    };
    Theme::update(cx, |theme| {
        theme.light_theme = light;
        theme.dark_theme = dark;
    });
    let mode = Theme::global(cx).mode;
    Theme::change(mode, None, cx);
}

fn pref_from_setting(setting: ThemeSetting) -> ThemePref {
    match setting {
        ThemeSetting::Light => ThemePref::Light,
        ThemeSetting::Dark => ThemePref::Dark,
        ThemeSetting::System => ThemePref::System,
    }
}

/// 应用主题偏好:同时切换组件库主题与原生窗口外观(标题栏/边框)。
pub fn apply_pref(pref: ThemePref, cx: &mut App) {
    cx.set_global(UiPrefs { theme: pref });
    match pref {
        ThemePref::Light => {
            cx.set_window_appearance(Some(WindowAppearance::Light));
            Theme::change(ThemeMode::Light, None, cx);
        }
        ThemePref::Dark => {
            cx.set_window_appearance(Some(WindowAppearance::Dark));
            Theme::change(ThemeMode::Dark, None, cx);
        }
        ThemePref::System => {
            cx.set_window_appearance(None);
            Theme::sync_system_appearance(None, cx);
        }
    }
}

/// 从后端配置应用主题(启动探测时调用)。
pub fn apply_setting(setting: ThemeSetting, cx: &mut App) {
    apply_pref(pref_from_setting(setting), cx);
}

/// System 模式下,窗口外观变化时重新同步主题。
pub fn sync_if_system(window: &mut gpui_kit::Window, cx: &mut App) {
    if cx.global::<UiPrefs>().theme == ThemePref::System {
        Theme::sync_system_appearance(Some(window), cx);
    }
}
