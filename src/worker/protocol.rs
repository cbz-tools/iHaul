// Commands and messages exchanged with the device worker.
pub use crate::device::FileEntry;
use crate::device::{AppInfo, DeleteTarget, DeviceInfo};
use crate::sync::{SyncComparison, SyncDirection};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

// ─── Shared data types ──────────────────────────────────

/// File metadata: (size in bytes, last-modified string e.g. "2024/01/15 12:34").
pub type FileMetadata = (u64, String);

pub type TransferId = u64;

pub struct DeleteProgress {
    pub confirmed: usize,
    pub remaining: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncStage {
    ScanningLocal,
    ScanningIphone,
    Comparing,
    Transferring,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SyncSummary {
    pub transferred: usize,
    pub verified: usize,
    pub skipped: usize,
    pub failed: usize,
    pub cancelled: bool,
}

// ─── Commands (GUI → worker) ─────────────────────────────────────────────────

pub enum DeviceCommand {
    SelectApp {
        bundle_id: String,
        path: String,
    },
    NavigateTo {
        bundle_id: String,
        path: String,
    },
    UploadFiles {
        bundle_id: String,
        current_path: String,
        paths: Vec<PathBuf>,
        cancel: Arc<AtomicBool>,
        concurrency: usize,
    },
    DeleteFiles {
        bundle_id: String,
        current_path: String,
        targets: Vec<DeleteTarget>,
    },
    MkDir {
        bundle_id: String,
        current_path: String,
        new_path: String,
    },
    RenameFile {
        bundle_id: String,
        current_path: String,
        old_abs: String,
        new_abs: String,
    },
    ExportFiles {
        bundle_id: String,
        ios_paths: Vec<String>, // absolute iOS paths of selected items
        dest_dir: PathBuf,
        cancel: Arc<AtomicBool>,
        concurrency: usize,
    },
    CheckSyncFolder {
        bundle_id: String,
        path: String,
    },
    ListSyncFolders {
        bundle_id: String,
        path: String,
        cancel: Arc<tokio::sync::Notify>,
    },
    CompareSync {
        udid: String,
        bundle_id: String,
        local_root: PathBuf,
        ios_root: String,
        direction: SyncDirection,
        cancel: Arc<AtomicBool>,
    },
    StartSync {
        expected: Arc<SyncComparison>,
        configured_local_root: PathBuf,
        current_udid: String,
        current_bundle_id: String,
        cancel: Arc<AtomicBool>,
        concurrency: usize,
        refresh_path: String,
    },
}

// ─── Messages (worker → GUI) ─────────────────────────────────────────────────

#[allow(dead_code)]
pub enum DeviceMessage {
    ScanResult(Result<Option<(DeviceInfo, Vec<AppInfo>)>, String>),
    DeviceDisconnected {
        delete_progress: Option<DeleteProgress>,
    },
    StorageChanged {
        used: u64,
        total: u64,
    },
    FileListLoading,
    FileList(Result<(Vec<FileEntry>, HashMap<String, FileMetadata>), String>),
    CommandFinished,
    UploadQueued {
        id: TransferId,
        filename: String,
        bytes_total: u64,
    },
    UploadStarted {
        id: TransferId,
        filename: String,
    },
    UploadProgress {
        id: TransferId,
        bytes_done: u64,
        bytes_total: u64,
    },
    UploadDone {
        id: TransferId,
        filename: String,
    },
    UploadFailed {
        id: TransferId,
        filename: String,
        error: String,
    },
    DownloadQueued {
        id: TransferId,
        filename: String,
        bytes_total: u64,
    },
    DownloadStarted {
        id: TransferId,
        filename: String,
    },
    DownloadProgress {
        id: TransferId,
        bytes_done: u64,
        bytes_total: u64,
    },
    DownloadDone {
        id: TransferId,
        filename: String,
    },
    DownloadFailed {
        id: TransferId,
        filename: String,
        error: String,
    },
    OperationError(String),
    DeleteCompleted(usize),
    SyncFolderChecked(Result<Option<bool>, String>),
    SyncFolders(Result<Vec<String>, String>),
    SyncProgress {
        stage: SyncStage,
        completed: usize,
        total: usize,
    },
    SyncComparison(Result<SyncComparison, String>),
    SyncFinished(Result<SyncSummary, String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestId {
    pub generation: u64,
    pub sequence: u64,
}

pub struct CommandRequest {
    pub id: RequestId,
    pub listing_concurrency: usize,
    pub command: DeviceCommand,
}

pub struct WorkerEvent {
    pub generation: u64,
    pub request: Option<RequestId>,
    pub message: DeviceMessage,
}
