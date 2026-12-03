// i18n/mod.rs — internationalization
mod en;
mod ja;
mod zh_cn;

#[derive(Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Lang {
    #[default]
    En,
    Ja,
    ZhCn,
}

impl Lang {
    pub fn locale(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ja => "ja",
            Self::ZhCn => "zh-CN",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Ja => "日本語",
            Self::ZhCn => "中文",
        }
    }
}

/// All static UI strings for a single locale.
pub struct S {
    // status bar
    pub waiting: &'static str,
    pub connect_failed: &'static str,
    pub error_prefix: &'static str,
    pub disconnected_msg: &'static str,
    pub delete_disconnected_msg: &'static str,
    pub storage_free: &'static str,
    pub storage_used: &'static str,
    pub storage_total: &'static str,
    // sidebar
    #[allow(dead_code)]
    pub apps: &'static str,
    pub no_apps: &'static str,
    pub sidebar_favorites: &'static str,
    pub sidebar_all_apps: &'static str,
    // file panel
    pub select_app: &'static str,
    pub no_files: &'static str,
    pub no_match: &'static str,
    pub filter_hint: &'static str,
    pub selected_suffix: &'static str, // " selected" / "件選択中" / "个已选"
    pub items_unit: &'static str,      // " items" / "件" / "个"
    pub folder_kind: &'static str,
    // column headers
    pub col_name: &'static str,
    pub col_kind: &'static str,
    pub col_size: &'static str,
    pub col_modified: &'static str,
    // toolbar tooltips
    pub tip_back: &'static str,
    pub tip_forward: &'static str,
    pub tip_up: &'static str,
    pub tip_upload: &'static str,
    pub tip_new_folder: &'static str,
    pub tip_export: &'static str,
    pub tip_rename: &'static str,
    pub tip_delete: &'static str,
    pub tip_cancel: &'static str,
    pub tip_paste: &'static str,
    pub tip_settings: &'static str,
    // operation labels
    pub op_renaming: &'static str,
    pub op_deleting: &'static str,
    pub op_creating_folder: &'static str,
    pub op_loading: &'static str,
    pub op_preparing: &'static str,
    // context menu
    pub ctx_new_folder: &'static str,
    pub ctx_export: &'static str,
    pub ctx_rename: &'static str,
    pub ctx_delete: &'static str,
    pub ctx_add_favorite: &'static str,
    pub ctx_remove_favorite: &'static str,
    // buttons
    pub btn_ok: &'static str,
    pub btn_delete: &'static str,
    pub btn_cancel: &'static str,
    pub btn_change: &'static str,
    pub btn_create: &'static str,
    // delete dialog
    pub del_confirm_title: &'static str,
    pub del_confirm_single: &'static str, // single item: shown as-is
    pub del_confirm_pre_multi: &'static str, // 2+: "{pre_multi}{n}{suf_multi}"
    pub del_confirm_suf_multi: &'static str,
    pub del_warn_folder: &'static str,
    // rename dialog
    pub rename_title: &'static str,
    pub rename_current_prefix: &'static str,
    // new folder dialog
    pub new_folder_title: &'static str,
    pub new_folder_hint: &'static str,
    // transfer progress
    pub failed_suffix: &'static str, // "件失敗" / " failed" / "个失败"
    pub per_sec: &'static str,       // "/s"
    pub xfer_active_pre: &'static str, // "転送中" / "" / "传输中"
    pub xfer_active_suf: &'static str, // "" / " active" / ""
    // time units
    pub time_sec: &'static str,         // "秒" / "s" / "秒"
    pub time_min: &'static str,         // "分" / "m " / "分"
    pub remaining_prefix: &'static str, // "残り" / "" / "剩余"
    pub remaining_suffix: &'static str, // "" / " remaining" / ""
    // command bar short labels
    pub lbl_upload: &'static str, // "Upload" / "追加" / "上传"
    pub lbl_export: &'static str, // "Export" / "エクスポート" / "导出"
    pub lbl_sync: &'static str,
    pub lbl_new_folder: &'static str, // "New folder" / "新規フォルダ" / "新建"
    pub lbl_rename: &'static str,     // "Rename" / "変更" / "重命名"
    pub lbl_delete: &'static str,     // "Delete" / "削除" / "删除"
    pub lbl_paste: &'static str,      // "Paste" / "貼り付け" / "粘贴"
    pub lbl_cancel: &'static str,     // "Cancel" / "キャンセル" / "取消"
    pub tip_sync: &'static str,
    // sync dialog
    pub sync_title: &'static str,
    pub sync_app: &'static str,
    pub sync_local: &'static str,
    pub sync_device: &'static str,
    pub sync_ios: &'static str,
    pub sync_direction: &'static str,
    pub sync_upload_direction: &'static str,
    pub sync_download_direction: &'static str,
    pub sync_pick_local: &'static str,
    pub sync_pick_ios: &'static str,
    pub sync_choose_local: &'static str,
    pub sync_local_missing: &'static str,
    pub sync_local_not_set: &'static str,
    pub sync_folder_picker: &'static str,
    pub sync_picker_missing: &'static str,
    pub sync_ios_not_directory: &'static str,
    pub sync_ios_check_error: &'static str,
    pub sync_current_folder: &'static str,
    pub sync_loading_folders: &'static str,
    pub sync_scanning_local: &'static str,
    pub sync_scanning_ios: &'static str,
    pub sync_scanned_count: &'static str,
    pub sync_comparing: &'static str,
    pub sync_transferring: &'static str,
    pub sync_identical: &'static str,
    pub sync_different: &'static str,
    pub sync_local_only: &'static str,
    pub sync_iphone_only: &'static str,
    pub sync_error: &'static str,
    pub sync_path_header: &'static str,
    pub sync_result_header: &'static str,
    pub sync_action_header: &'static str,
    pub sync_action_upload: &'static str,
    pub sync_action_download: &'static str,
    pub sync_action_replace: &'static str,
    pub sync_action_keep: &'static str,
    pub sync_action_create_folder: &'static str,
    pub sync_action_error: &'static str,
    pub sync_compare: &'static str,
    pub sync_close: &'static str,
    pub sync_back: &'static str,
    pub sync_run: &'static str,
    pub sync_summary_title: &'static str,
    pub sync_transferred: &'static str,
    pub sync_verified: &'static str,
    pub sync_skipped: &'static str,
    pub sync_failed: &'static str,
    pub sync_cancelled: &'static str,
    pub sync_no_changes: &'static str,
    pub sync_no_device: &'static str,
    pub sync_no_app: &'static str,
    pub sync_device_changed: &'static str,
    pub sync_app_changed: &'static str,
    pub sync_local_changed: &'static str,
    pub sync_ios_changed: &'static str,
    pub sync_direction_changed: &'static str,
    pub sync_errors_block: &'static str,
    pub sync_worker_unavailable: &'static str,
    // settings
    pub settings_title: &'static str,
    pub settings_language: &'static str,
    pub settings_theme: &'static str,
    pub settings_threads: &'static str,
    pub settings_open_top_favorite: &'static str,
    pub settings_reset_defaults: &'static str,
    // about dialog
    pub about_title: &'static str,
    pub about_version: &'static str,
    pub about_github: &'static str,
    pub about_latest_release: &'static str,
    pub about_close: &'static str,
}

impl S {
    pub fn format_duration(&self, secs: u64) -> String {
        if secs < 60 {
            format!("{}{}", secs, self.time_sec)
        } else {
            format!(
                "{}{}{}{}",
                secs / 60,
                self.time_min,
                secs % 60,
                self.time_sec
            )
        }
    }

    pub fn format_remaining(&self, secs: u64) -> String {
        let dur = self.format_duration(secs);
        format!("{}{}{}", self.remaining_prefix, dur, self.remaining_suffix)
    }
}

pub fn strings(lang: Lang) -> &'static S {
    match lang {
        Lang::En => &en::S,
        Lang::Ja => &ja::S,
        Lang::ZhCn => &zh_cn::S,
    }
}
