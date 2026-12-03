use crate::worker::TransferId;
use std::time::Instant;

// ─── Internal state types ────────────────────────────────────────────────────

pub(super) enum DeviceStatus {
    Unknown,
    Connected {
        udid: String,
        device_name: String,
        model_name: String,
        device_kind: crate::device::DeviceKind,
        storage_used: Option<u64>,
        storage_total: Option<u64>,
    },
    Disconnected,
    Error(String),
}

pub(super) enum FileLoadState {
    Empty,
    Loading,
    Loaded,
    Error(String),
}

pub(super) struct TransferItem {
    pub(super) id: TransferId,
    pub(super) filename: String,
    pub(super) is_upload: bool,
    pub(super) status: TransferStatus,
    pub(super) bytes_done: u64,
    pub(super) bytes_total: u64,
    pub(super) started_at: Option<Instant>,
}

pub(super) enum TransferStatus {
    Queued,
    Active,
    Done,
    Cancelled,
    Failed(String),
}

#[derive(PartialEq, Clone, Copy)]
pub(super) enum SortColumn {
    Name,
    Kind,
    Size,
    Modified,
}
