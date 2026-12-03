use crate::worker::FileEntry;
use std::path::PathBuf;

pub(super) fn read_clipboard_files() -> Vec<PathBuf> {
    use clipboard_win::{Clipboard, Getter, formats};
    if let Ok(_clip) = Clipboard::new_attempts(3) {
        let mut files: Vec<PathBuf> = Vec::new();
        if formats::FileList.read_clipboard(&mut files).is_ok() && !files.is_empty() {
            return files;
        }
        let mut text = String::new();
        if formats::Unicode.read_clipboard(&mut text).is_ok() {
            let paths: Vec<PathBuf> = text
                .lines()
                .map(|l| PathBuf::from(l.trim().trim_matches('"')))
                .filter(|p| p.exists())
                .collect();
            if !paths.is_empty() {
                return paths;
            }
        }
    }
    vec![]
}

/// `folder_label` is provided by the caller from i18n (e.g. `s.folder_kind`).
pub(super) fn entry_kind(entry: &FileEntry, folder_label: &str) -> String {
    if entry.is_dir {
        return folder_label.to_string();
    }
    entry
        .name
        .rfind('.')
        .map(|i| entry.name[i + 1..].to_uppercase())
        .unwrap_or_else(|| "—".to_string())
}

// ─── Formatting ──────────────────────────────────────────────────────────────

pub(super) fn format_size(bytes: u64) -> String {
    if bytes < 1_024 {
        format!("{} B", bytes)
    } else if bytes < 1_024 * 1_024 {
        format!("{:.1} KB", bytes as f64 / 1_024.0)
    } else if bytes < 1_024 * 1_024 * 1_024 {
        format!("{:.1} MB", bytes as f64 / (1_024.0 * 1_024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1_024.0 * 1_024.0 * 1_024.0))
    }
}
