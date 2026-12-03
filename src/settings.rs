use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::sync::{SyncDirection, SyncSetting};

const FAVORITES_FORMAT_VERSION: u8 = 1;

fn default_concurrency() -> usize {
    2
}

fn sanitize_concurrency(concurrency: usize) -> usize {
    if (1..=8).contains(&concurrency) {
        concurrency
    } else {
        default_concurrency()
    }
}

#[derive(Serialize, Clone)]
pub struct Settings {
    #[serde(default)]
    pub favorites_by_device: HashMap<String, Vec<String>>,
    #[serde(default)]
    pub sync_by_device: HashMap<String, HashMap<String, SyncSetting>>,
    pub window_x: Option<f32>,
    pub window_y: Option<f32>,
    pub window_w: Option<f32>,
    pub window_h: Option<f32>,
    #[serde(default)]
    pub lang: crate::i18n::Lang,
    pub theme: String,
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    #[serde(default)]
    pub open_top_favorite_on_startup: bool,
    #[serde(rename = "favorites_format_version")]
    favorites_format_version: u8,
}

impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawSettings {
            #[serde(default)]
            favorites_by_device: HashMap<String, Vec<String>>,
            #[serde(default)]
            sync_by_device: serde_json::Value,
            window_x: Option<f32>,
            window_y: Option<f32>,
            window_w: Option<f32>,
            window_h: Option<f32>,
            #[serde(default)]
            lang: crate::i18n::Lang,
            #[serde(default)]
            theme: serde_json::Value,
            #[serde(default = "default_concurrency")]
            concurrency: usize,
            #[serde(default)]
            open_top_favorite_on_startup: bool,
            #[serde(default)]
            favorites_format_version: Option<u8>,
        }

        let raw = RawSettings::deserialize(deserializer)?;
        let mut favorites_by_device = raw.favorites_by_device;
        let sync_by_device = parse_sync_by_device(raw.sync_by_device);
        if raw.favorites_format_version != Some(FAVORITES_FORMAT_VERSION) {
            // The legacy HashSet format also serialized as arrays. A missing or
            // unknown marker therefore means legacy order, which is migrated
            // deterministically without discarding the rest of the settings.
            for favorites in favorites_by_device.values_mut() {
                favorites.sort();
            }
        }

        Ok(Self {
            favorites_by_device,
            sync_by_device,
            window_x: raw.window_x,
            window_y: raw.window_y,
            window_w: raw.window_w,
            window_h: raw.window_h,
            lang: raw.lang,
            theme: crate::theme::normalize(raw.theme.as_str()).to_owned(),
            concurrency: raw.concurrency,
            open_top_favorite_on_startup: raw.open_top_favorite_on_startup,
            favorites_format_version: FAVORITES_FORMAT_VERSION,
        })
    }
}

fn parse_sync_by_device(value: serde_json::Value) -> HashMap<String, HashMap<String, SyncSetting>> {
    let Some(devices) = value.as_object() else {
        return HashMap::new();
    };
    let mut parsed = HashMap::new();
    for (udid, apps_value) in devices {
        let Some(apps) = apps_value.as_object() else {
            continue;
        };
        let mut app_settings = HashMap::new();
        for (bundle_id, setting_value) in apps {
            let Some(setting) = setting_value.as_object() else {
                continue;
            };
            let local_path = setting
                .get("local_path")
                .and_then(serde_json::Value::as_str)
                .map(PathBuf::from);
            let ios_path = setting
                .get("ios_path")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("/Documents")
                .to_owned();
            let direction = match setting.get("direction").and_then(serde_json::Value::as_str) {
                Some(value) if value.eq_ignore_ascii_case("download") => SyncDirection::Download,
                _ => SyncDirection::Upload,
            };
            app_settings.insert(
                bundle_id.clone(),
                SyncSetting {
                    local_path,
                    ios_path,
                    direction,
                },
            );
        }
        if !app_settings.is_empty() {
            parsed.insert(udid.clone(), app_settings);
        }
    }
    parsed
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            favorites_by_device: HashMap::new(),
            sync_by_device: HashMap::new(),
            window_x: None,
            window_y: None,
            window_w: None,
            window_h: None,
            lang: crate::i18n::Lang::default(),
            theme: crate::theme::DEFAULT.to_owned(),
            concurrency: default_concurrency(),
            open_top_favorite_on_startup: false,
            favorites_format_version: FAVORITES_FORMAT_VERSION,
        }
    }
}

impl Settings {
    pub fn app_data_dir() -> PathBuf {
        std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir())
            .join("ihaul")
    }

    fn path() -> PathBuf {
        Self::app_data_dir().join("settings.json")
    }

    pub fn load() -> Self {
        let path = Self::path();
        let mut settings: Self = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        settings.concurrency = sanitize_concurrency(settings.concurrency);
        settings
    }

    pub fn save(&self) -> io::Result<()> {
        static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

        let dir = Self::app_data_dir();
        let path = Self::path();
        let json = serde_json::to_vec_pretty(self)?;
        std::fs::create_dir_all(&dir)?;
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(
            ".settings-{}-{timestamp}-{sequence}.tmp",
            std::process::id()
        ));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        let written = file.write_all(&json).and_then(|()| file.sync_all());
        drop(file);
        let result = written.and_then(|()| std::fs::rename(&temp, path));
        if result.is_err() {
            let _ = std::fs::remove_file(temp);
        }
        result
    }
}
