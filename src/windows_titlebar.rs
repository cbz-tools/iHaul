use gpui_kit::{App, Global, Hsla, Window, component::ActiveTheme};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::HWND,
    Graphics::Dwm::{DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DwmSetWindowAttribute},
};

struct LastTitlebarColors {
    hwnd: isize,
    caption: u32,
    text: u32,
}

impl Global for LastTitlebarColors {}

pub(crate) fn sync_native_titlebar_theme(window: &Window, cx: &mut App) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = handle.hwnd.get();
    let theme = cx.theme();
    let caption = colorref(theme.background);
    let text = colorref(theme.foreground);
    if cx
        .try_global::<LastTitlebarColors>()
        .is_some_and(|last| last.hwnd == hwnd && last.caption == caption && last.text == text)
    {
        return;
    }

    for (attribute, color) in [(DWMWA_CAPTION_COLOR, caption), (DWMWA_TEXT_COLOR, text)] {
        // The HWND comes from the live GPUI window and DWM reads the COLORREF synchronously.
        let result = unsafe {
            DwmSetWindowAttribute(
                HWND(hwnd as *mut _),
                attribute,
                (&color as *const u32).cast(),
                size_of::<u32>() as u32,
            )
        };
        if let Err(error) = result {
            log::debug!("Native titlebar color was rejected by DWM: {error}");
        }
    }
    cx.set_global(LastTitlebarColors {
        hwnd,
        caption,
        text,
    });
}

fn colorref(color: Hsla) -> u32 {
    let rgb = color.to_rgb();
    let byte = |channel: f32| (channel.clamp(0., 1.) * 255.).round() as u32;
    byte(rgb.r) | (byte(rgb.g) << 8) | (byte(rgb.b) << 16)
}
