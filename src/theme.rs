use gpui_kit::{
    App,
    component::{Theme, ThemeRegistry},
};

pub const DEFAULT: &str = "Default Light";
pub const NAMES: [&str; 8] = [
    DEFAULT,
    "Default Dark",
    "Tokyo Night",
    "Catppuccin Mocha",
    "Everforest Dark",
    "Gruvbox Dark",
    "Solarized Light",
    "Flexoki Light",
];

const BUNDLED: [&str; 6] = [
    include_str!("../assets/themes/tokyonight.json"),
    include_str!("../assets/themes/catppuccin.json"),
    include_str!("../assets/themes/everforest.json"),
    include_str!("../assets/themes/gruvbox.json"),
    include_str!("../assets/themes/solarized.json"),
    include_str!("../assets/themes/flexoki.json"),
];

pub fn register(cx: &mut App) {
    for definition in BUNDLED {
        if let Err(error) = ThemeRegistry::global_mut(cx).load_themes_from_str(definition) {
            log::warn!("Could not register a bundled theme: {error}");
        }
    }
}

pub fn normalize(name: Option<&str>) -> &str {
    name.filter(|name| NAMES.contains(name)).unwrap_or(DEFAULT)
}

pub fn apply(name: &str, cx: &mut App) -> String {
    let registry = ThemeRegistry::global(cx);
    let config = registry
        .themes()
        .get(normalize(Some(name)))
        .unwrap_or_else(|| registry.default_light_theme())
        .clone();
    if Theme::global(cx).theme_name() != &config.name {
        Theme::update(cx, |theme| theme.apply_config(&config));
    }
    config.name.to_string()
}
