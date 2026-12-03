#![windows_subsystem = "windows"]
#![allow(linker_messages)]

mod device;
mod i18n;
mod settings;
mod sync;
mod theme;
mod ui;

#[cfg(windows)]
mod windows_titlebar;
mod worker;

fn init_log() {
    let dir = settings::Settings::app_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let current = dir.join("ihaul.log");
    let old = dir.join("ihaul.log.old");
    if current.exists() {
        let _ = std::fs::rename(&current, &old);
    }
    if let Ok(file) = std::fs::File::create(&current) {
        let mut config = simplelog::ConfigBuilder::new();
        let _ = config.set_time_offset_to_local();
        let config = config.set_time_format_rfc3339().build();
        let _ = simplelog::WriteLogger::init(simplelog::LevelFilter::Info, config, file);
    }
}

fn main() {
    use gpui_kit::*;
    init_log();
    log::info!("iHaul {} started", env!("CARGO_PKG_VERSION"));
    let mut saved = settings::Settings::load();
    let (commands, events) = worker::spawn();
    gpui_kit::application()
        .with_assets(assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            ui::bind_button_keys(cx);
            theme::register(cx);
            saved.theme = theme::apply(&saved.theme, cx);
            component::set_locale(saved.lang.locale());
            component::Theme::set_scrollbar_mode(component::scroll::ScrollbarMode::Always, cx);
            let size = size(
                px(saved.window_w.unwrap_or(960.0)),
                px(saved.window_h.unwrap_or(580.0)),
            );
            let bounds = match (saved.window_x, saved.window_y) {
                (Some(x), Some(y)) => Bounds::new(point(px(x), px(y)), size),
                _ => Bounds::centered(None, size, cx),
            };
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("iHaul".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            if let Err(error) = gpui_kit::open_window(options, cx, |window, cx| {
                #[cfg(windows)]
                windows_titlebar::sync_native_titlebar_theme(window, cx);
                cx.new(|cx| ui::IHaulRoot::new(saved, commands, events, window, cx))
            }) {
                log::error!("Failed to open iHaul: {error}");
                cx.quit();
            }
        });
}
