use super::ViewLinks;
use super::helpers::entry_kind;
use super::types::{DeviceStatus, FileLoadState, SortColumn, TransferItem, TransferStatus};
use crate::device::{AppInfo, DeviceKind};
use crate::settings::Settings;
use crate::sync::{SyncComparison, SyncDirection, SyncSetting};
use crate::worker::{
    CommandRequest, DeviceCommand, DeviceMessage, FileEntry, FileMetadata, RequestId, SyncStage,
    SyncSummary, WorkerEvent,
};
use gpui_kit::App;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Instant,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SyncUiPhase {
    Configure,
    Comparing { direct: bool },
    Results,
    Transferring { direct: bool },
    Complete,
}

#[derive(Default)]
pub(super) struct SettingsDraft {
    pub(super) lang: crate::i18n::Lang,
    pub(super) theme: String,
    pub(super) concurrency: usize,
    pub(super) open_top_favorite: bool,
}

pub(super) struct SessionModel {
    pub(super) device_status: DeviceStatus,
    pub(super) generation: u64,
    pub(super) request_sequence: u64,
    pub(super) apps: Vec<AppInfo>,
    pub(super) selected_bundle: Option<String>,
    pub(super) auto_open_attempted: bool, // reset for each device connection/session
}

struct BrowserListing {
    request: RequestId,
    udid: String,
    bundle_id: String,
    path: String,
    complete: bool,
}

pub(super) struct BrowserModel {
    listing: Option<BrowserListing>,
    pub(super) file_load_state: FileLoadState,
    pub(super) list_request: Option<RequestId>,
    pub(super) files: Vec<FileEntry>,
    pub(super) file_info: HashMap<String, FileMetadata>,
    pub(super) display_indices: Vec<usize>,
    pub(super) selected_files: HashSet<String>,
    pub(super) anchor_file: Option<String>,
    pub(super) cursor_file: Option<String>,
    pub(super) sort_column: SortColumn,
    pub(super) sort_ascending: bool,
    pub(super) filter_text: String,
    pub(super) current_path: String,
    pub(super) back_stack: Vec<String>,
    pub(super) forward_stack: Vec<String>,
}

#[derive(Clone, Copy)]
enum TransferOperation {
    Upload,
    Export,
    Delete,
    Rename,
    CreateFolder,
}

pub(super) struct TransferModel {
    pub(super) transfers: Vec<TransferItem>,
    operation: Option<(RequestId, TransferOperation)>,
    pub(super) transfer_cancel: Option<Arc<AtomicBool>>,
    pub(super) speed_checkpoints: VecDeque<(Instant, u64)>,
    pub(super) status_msg: Option<(String, Instant)>,
}

pub(super) enum FolderCheckAction {
    Validate,
    Compare(bool),
    Run,
}

pub(super) struct SyncModel {
    device_kind: DeviceKind,
    pub(super) sync_phase: SyncUiPhase,
    target: Option<(u64, String, String)>,
    pub(super) request: Option<RequestId>,
    folder_check_request: Option<RequestId>,
    folder_check: Option<(String, FolderCheckAction)>,
    pub(super) ios_valid: bool,
    pub(super) picker_request: Option<RequestId>,
    picker_cancel: Option<Arc<tokio::sync::Notify>>,
    pub(super) sync_local_path: Option<PathBuf>,
    pub(super) local_valid: bool,
    pub(super) sync_ios_path: String,
    pub(super) sync_direction: SyncDirection,
    pub(super) sync_comparison: Option<Arc<SyncComparison>>,
    pub(super) sync_differences: Vec<usize>,
    pub(super) sync_error: Option<String>,
    pub(super) sync_progress: Option<(SyncStage, usize, usize)>,
    pub(super) sync_summary: Option<SyncSummary>,
    pub(super) sync_cancel: Option<Arc<AtomicBool>>,
    pub(super) picker_path: Option<String>,
    pub(super) picker_branches: HashMap<String, Result<Vec<String>, String>>,
}
type SettingsSaveRequest = (Settings, Option<mpsc::SyncSender<Result<(), String>>>);

pub(super) struct SettingsModel {
    value: Settings,
    writer: mpsc::Sender<SettingsSaveRequest>,
    errors: tokio::sync::mpsc::UnboundedSender<String>,
}

impl SettingsModel {
    fn new(value: Settings, errors: tokio::sync::mpsc::UnboundedSender<String>) -> Self {
        let (writer, queue) = mpsc::channel::<SettingsSaveRequest>();
        let worker_errors = errors.clone();
        std::thread::spawn(move || {
            while let Ok((settings, flushed)) = queue.recv() {
                let result = settings
                    .save()
                    .map_err(|error| format!("Could not save settings: {error}"));
                if let Some(done) = flushed {
                    done.send(result).ok();
                } else if let Err(error) = result {
                    worker_errors.send(error).ok();
                }
            }
        });
        Self {
            value,
            writer,
            errors,
        }
    }

    pub(super) fn save(&self) {
        if self.writer.send((self.value.clone(), None)).is_err() {
            self.errors
                .send("Could not save settings: writer unavailable".to_owned())
                .ok();
        }
    }

    pub(super) fn save_on_close(&self) -> Result<(), String> {
        let unavailable = || "Could not save settings: writer unavailable".to_owned();
        let (done, wait) = mpsc::sync_channel(0);
        self.writer
            .send((self.value.clone(), Some(done)))
            .map_err(|_| unavailable())?;
        wait.recv().map_err(|_| unavailable())?
    }
}

impl std::ops::Deref for SettingsModel {
    type Target = Settings;
    fn deref(&self) -> &Self::Target {
        &self.value
    }
}
impl std::ops::DerefMut for SettingsModel {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.value
    }
}

pub(super) struct Models {
    pub(super) views: Option<ViewLinks>,
    pub(super) sync: SyncModel,
    pub(super) transfer: TransferModel,
    pub(super) browser: BrowserModel,
    pub(super) session: SessionModel,
    // Sync dialog and asynchronous picker/worker state.
    pub(super) settings: SettingsModel,
    // Channels
    pub(super) cmd_tx: mpsc::Sender<CommandRequest>,
}

impl Models {
    pub(super) fn new(
        cmd_tx: mpsc::Sender<CommandRequest>,
        settings: Settings,
        settings_errors: tokio::sync::mpsc::UnboundedSender<String>,
    ) -> Self {
        Self {
            views: None,
            sync: SyncModel {
                device_kind: DeviceKind::Other,
                sync_phase: SyncUiPhase::Configure,
                target: None,
                request: None,
                folder_check_request: None,
                folder_check: None,
                ios_valid: false,
                picker_request: None,
                picker_cancel: None,
                sync_local_path: None,
                local_valid: false,
                sync_ios_path: "/Documents".to_owned(),
                sync_direction: SyncDirection::Upload,
                sync_comparison: None,
                sync_differences: Vec::new(),
                sync_error: None,
                sync_progress: None,
                sync_summary: None,
                sync_cancel: None,
                picker_path: None,
                picker_branches: HashMap::new(),
            },
            transfer: TransferModel {
                transfers: Vec::new(),
                operation: None,
                transfer_cancel: None,
                speed_checkpoints: VecDeque::new(),
                status_msg: None,
            },
            browser: BrowserModel {
                listing: None,
                file_load_state: FileLoadState::Empty,
                list_request: None,
                files: Vec::new(),
                file_info: HashMap::new(),
                display_indices: Vec::new(),
                selected_files: HashSet::new(),
                anchor_file: None,
                cursor_file: None,
                sort_column: SortColumn::Name,
                sort_ascending: true,
                filter_text: String::new(),
                current_path: "/Documents".to_string(),
                back_stack: Vec::new(),
                forward_stack: Vec::new(),
            },
            session: SessionModel {
                device_status: DeviceStatus::Unknown,
                generation: 0,
                request_sequence: 0,
                apps: Vec::new(),
                selected_bundle: None,
                auto_open_attempted: false,
            },
            settings: SettingsModel::new(settings, settings_errors),
            cmd_tx,
        }
    }

    pub(super) fn send_command(&mut self, command: DeviceCommand) -> Result<(), ()> {
        self.session.request_sequence += 1;
        let id = RequestId {
            generation: self.session.generation,
            sequence: self.session.request_sequence,
        };
        let operation = match command {
            DeviceCommand::UploadFiles { .. } => Some(TransferOperation::Upload),
            DeviceCommand::ExportFiles { .. } => Some(TransferOperation::Export),
            DeviceCommand::DeleteFiles { .. } => Some(TransferOperation::Delete),
            DeviceCommand::RenameFile { .. } => Some(TransferOperation::Rename),
            DeviceCommand::MkDir { .. } => Some(TransferOperation::CreateFolder),
            _ => None,
        };
        let listing_target = match &command {
            DeviceCommand::SelectApp { bundle_id, path }
            | DeviceCommand::NavigateTo { bundle_id, path } => Some((bundle_id, path)),
            DeviceCommand::UploadFiles {
                bundle_id,
                current_path,
                ..
            }
            | DeviceCommand::DeleteFiles {
                bundle_id,
                current_path,
                ..
            }
            | DeviceCommand::RenameFile {
                bundle_id,
                current_path,
                ..
            }
            | DeviceCommand::MkDir {
                bundle_id,
                current_path,
                ..
            } => Some((bundle_id, current_path)),
            DeviceCommand::StartSync {
                current_bundle_id,
                refresh_path,
                ..
            } => Some((current_bundle_id, refresh_path)),
            _ => None,
        };
        if let Some((bundle_id, path)) = listing_target {
            self.browser.list_request = Some(id);
            self.browser.listing = self.connected_udid().map(|udid| BrowserListing {
                request: id,
                udid,
                bundle_id: bundle_id.clone(),
                path: path.clone(),
                complete: false,
            });
        }
        self.cmd_tx
            .send(CommandRequest {
                id,
                listing_concurrency: self.settings.concurrency,
                command: {
                    match &command {
                        DeviceCommand::SelectApp { .. }
                        | DeviceCommand::NavigateTo { .. }
                        | DeviceCommand::UploadFiles { .. }
                        | DeviceCommand::DeleteFiles { .. }
                        | DeviceCommand::MkDir { .. }
                        | DeviceCommand::RenameFile { .. } => {}
                        DeviceCommand::CheckSyncFolder { .. } => {
                            self.sync.folder_check_request = Some(id)
                        }
                        DeviceCommand::ListSyncFolders { .. } => {
                            self.sync.picker_request = Some(id)
                        }
                        DeviceCommand::CompareSync { .. } => self.sync.request = Some(id),
                        DeviceCommand::StartSync { .. } => {
                            self.sync.request = Some(id);
                        }
                        DeviceCommand::ExportFiles { .. } => {}
                    }
                    command
                },
            })
            .map_err(|_| ())?;
        if let Some(operation) = operation {
            self.transfer.operation = Some((id, operation));
        }
        Ok(())
    }

    pub(super) fn accepts_event(&self, event: &WorkerEvent) -> bool {
        use DeviceMessage::*;
        if matches!(event.message, ScanResult(Ok(Some(_)))) {
            return event.generation > self.session.generation;
        }
        if event.generation != self.session.generation {
            return false;
        }
        if !matches!(event.message, DeviceDisconnected { .. })
            && event.request.is_some()
            && !matches!(self.session.device_status, DeviceStatus::Connected { .. })
        {
            return false;
        }
        match &event.message {
            FileListLoading | FileList(_) => event.request == self.browser.list_request,
            SyncFolderChecked(_) => {
                event.request.is_some() && event.request == self.sync.folder_check_request
            }
            SyncFolders(_) => event.request.is_some() && event.request == self.sync.picker_request,
            SyncProgress { .. } | SyncComparison(_) | SyncFinished(_) => {
                event.request == self.sync.request
            }
            CommandFinished => self
                .transfer
                .operation
                .is_some_and(|(id, _)| Some(id) == event.request),
            _ => true,
        }
    }

    pub(super) fn apply_message(&mut self, event: WorkerEvent, cx: &mut gpui_kit::Context<Self>) {
        if matches!(event.message, DeviceMessage::ScanResult(Ok(Some(_)))) {
            self.session.generation = event.generation;
        }
        match event.message {
            DeviceMessage::ScanResult(Ok(Some((info, mut apps)))) => {
                let device_udid = info.udid.clone();
                self.session.device_status = DeviceStatus::Connected {
                    udid: info.udid,
                    device_name: info.device_name,
                    model_name: info.model_name,
                    device_kind: info.device_kind,
                    storage_used: info.storage_used,
                    storage_total: info.storage_total,
                };
                apps.sort_by_cached_key(|app| app.display_name.to_lowercase());
                self.session.apps = apps;
                self.reset_file_state();
                if !self.session.auto_open_attempted {
                    self.session.auto_open_attempted = true;
                    if self.settings.open_top_favorite_on_startup {
                        let top_favorite = self
                            .settings
                            .favorites_by_device
                            .get(&device_udid)
                            .and_then(|favorites| favorites.first())
                            .cloned();
                        if let Some(bundle_id) = top_favorite {
                            self.select_app(bundle_id);
                        }
                    }
                }
            }
            DeviceMessage::ScanResult(Ok(None)) => {
                self.session.device_status = DeviceStatus::Disconnected;
                self.session.apps.clear();
                self.session.selected_bundle = None;
                self.session.auto_open_attempted = false;
                self.reset_file_state();
            }
            DeviceMessage::ScanResult(Err(e)) => {
                self.session.device_status = DeviceStatus::Error(e);
            }
            DeviceMessage::DeviceDisconnected { delete_progress } => {
                self.cancel_operations();
                self.session.device_status = DeviceStatus::Disconnected;
                self.session.apps.clear();
                self.session.selected_bundle = None;
                self.session.auto_open_attempted = false;
                self.reset_file_state();
                let strings = crate::i18n::strings(self.settings.lang);
                let msg = match delete_progress {
                    Some(progress) => strings
                        .delete_disconnected_msg
                        .replace("{confirmed}", &progress.confirmed.to_string())
                        .replace("{remaining}", &progress.remaining.to_string()),
                    None => strings.disconnected_msg.to_owned(),
                };
                self.set_status(msg, cx);
                self.sync.sync_cancel = None;
                self.sync.request = None;
                self.clear_folder_picker();
                self.clear_folder_check();
                self.sync.sync_comparison = None;
                self.sync.sync_phase = SyncUiPhase::Complete;
                self.sync.sync_summary = None;
                self.sync.sync_error = Some(
                    crate::i18n::strings(self.settings.lang)
                        .disconnected_msg
                        .to_owned(),
                );
            }
            DeviceMessage::StorageChanged { used, total } => {
                if let DeviceStatus::Connected {
                    storage_used,
                    storage_total,
                    ..
                } = &mut self.session.device_status
                {
                    *storage_used = Some(used);
                    *storage_total = Some(total);
                }
            }
            DeviceMessage::FileListLoading => {
                self.browser.file_load_state = FileLoadState::Loading;
                if let Some(listing) = &mut self.browser.listing {
                    listing.complete = false;
                }
            }
            DeviceMessage::CommandFinished => {
                if self
                    .transfer
                    .operation
                    .is_some_and(|(id, _)| Some(id) == event.request)
                {
                    self.transfer.operation = None;
                    self.transfer.transfer_cancel = None;
                }
            }
            DeviceMessage::FileList(Ok((entries, info))) => {
                if let Some(listing) = &mut self.browser.listing {
                    listing.complete = Some(listing.request) == event.request
                        && info.len() == entries.len()
                        && entries.iter().all(|entry| info.contains_key(&entry.name));
                }
                let names: HashSet<String> = entries.iter().map(|e| e.name.clone()).collect();
                self.browser.selected_files.retain(|s| names.contains(s));
                if self
                    .browser
                    .anchor_file
                    .as_ref()
                    .is_some_and(|name| !names.contains(name))
                {
                    self.browser.anchor_file = None;
                    self.browser.cursor_file = None;
                }
                if self
                    .browser
                    .cursor_file
                    .as_ref()
                    .is_some_and(|name| !names.contains(name))
                {
                    self.browser.cursor_file = None;
                }
                self.browser.files = entries;
                self.browser.file_info = info;
                self.browser.file_load_state = FileLoadState::Loaded;
                self.rebuild_display();
            }
            DeviceMessage::FileList(Err(e)) => {
                self.browser.listing = None;
                self.browser.file_load_state = FileLoadState::Error(e);
            }
            DeviceMessage::UploadQueued {
                id,
                filename,
                bytes_total,
            } => {
                self.push_transfer_queued(id, filename, bytes_total, true);
            }
            DeviceMessage::UploadStarted { id, .. } => {
                self.handle_transfer_started(id, true);
            }
            DeviceMessage::UploadProgress {
                id,
                bytes_done,
                bytes_total,
            } => {
                self.handle_transfer_progress(id, bytes_done, bytes_total, true);
            }
            DeviceMessage::UploadDone { id, .. } => {
                self.mark_transfer_done(id, true);
            }
            DeviceMessage::UploadFailed { id, error, .. } => {
                self.mark_transfer_failed(id, true, error);
            }
            DeviceMessage::DownloadQueued {
                id,
                filename,
                bytes_total,
            } => {
                self.push_transfer_queued(id, filename, bytes_total, false);
            }
            DeviceMessage::DownloadStarted { id, .. } => {
                self.handle_transfer_started(id, false);
            }
            DeviceMessage::DownloadProgress {
                id,
                bytes_done,
                bytes_total,
            } => {
                self.handle_transfer_progress(id, bytes_done, bytes_total, false);
            }
            DeviceMessage::DownloadDone { id, .. } => {
                self.mark_transfer_done(id, false);
            }
            DeviceMessage::DownloadFailed { id, error, .. } => {
                self.mark_transfer_failed(id, false, error);
            }
            DeviceMessage::DeleteCompleted(deleted) => {
                self.set_status(format!("Deleted {deleted}; failed or not run: 0."), cx);
            }
            DeviceMessage::OperationError(e) => {
                let prefix = crate::i18n::strings(self.settings.lang).error_prefix;
                self.set_status(format!("{prefix}{e}"), cx);
            }
            DeviceMessage::SyncFolderChecked(result) => {
                self.sync.folder_check_request = None;
                if let Some((path, action)) = self.sync.folder_check.take()
                    && path == self.sync.sync_ios_path
                    && self.sync.target.is_some()
                    && self.sync_selection().is_some()
                {
                    self.sync.ios_valid = matches!(result, Ok(Some(true)));
                    if self.sync.ios_valid {
                        match action {
                            FolderCheckAction::Validate => {}
                            FolderCheckAction::Compare(direct) => self.compare_sync(direct),
                            FolderCheckAction::Run => self.start_sync(None),
                        }
                    } else {
                        let strings = self.strings();
                        self.sync.sync_error = Some(match result {
                            Ok(None) => strings.sync_picker_missing.to_owned(),
                            Ok(Some(false)) => {
                                self.sync_device_text(strings.sync_ios_not_directory)
                            }
                            Err(error) => format!(
                                "{} {error}",
                                self.sync_device_text(strings.sync_ios_check_error)
                            ),
                            Ok(Some(true)) => unreachable!(),
                        });
                        self.invalidate_sync_plan();
                    }
                }
            }
            DeviceMessage::SyncFolders(result) => {
                self.sync.picker_cancel = None;
                self.sync.picker_request = None;
                if let Some(path) = self.sync.picker_path.take() {
                    self.sync.picker_branches.insert(path, result);
                }
            }
            DeviceMessage::SyncProgress {
                stage,
                completed,
                total,
            } => {
                self.sync.sync_progress = Some((stage, completed, total));
            }
            DeviceMessage::SyncComparison(result) => {
                let SyncUiPhase::Comparing { direct } = self.sync.sync_phase else {
                    return;
                };
                let Some(cancel) = self.sync.sync_cancel.take() else {
                    return;
                };
                let cancelled = cancel.load(Ordering::Relaxed)
                    || matches!(&result, Err(error) if error == "cancelled");
                if cancelled {
                    self.sync.sync_summary = Some(SyncSummary {
                        cancelled: true,
                        ..Default::default()
                    });
                    self.sync.sync_phase = SyncUiPhase::Complete;
                    return;
                }
                match result {
                    Ok(comparison) => {
                        self.sync.sync_differences = comparison
                            .rows
                            .iter()
                            .enumerate()
                            .filter_map(|(index, row)| {
                                (row.result != crate::sync::CompareResult::Identical)
                                    .then_some(index)
                            })
                            .collect();
                        self.sync.sync_comparison = Some(Arc::new(comparison));
                        self.sync.sync_error = None;
                        if direct {
                            self.sync.sync_phase = SyncUiPhase::Complete;
                            self.start_sync(Some(cancel));
                        } else {
                            self.sync.sync_phase = SyncUiPhase::Results;
                        }
                    }
                    Err(error) => {
                        self.sync.sync_comparison = None;
                        self.sync.sync_phase = if direct {
                            SyncUiPhase::Complete
                        } else {
                            SyncUiPhase::Configure
                        };
                        self.sync.sync_error = Some(error);
                    }
                }
            }
            DeviceMessage::SyncFinished(result) => {
                let result = match result {
                    Err(error) if error == "cancelled" => Ok(SyncSummary {
                        cancelled: true,
                        ..Default::default()
                    }),
                    other => other,
                };
                let SyncUiPhase::Transferring { direct } = self.sync.sync_phase else {
                    return;
                };
                self.sync.sync_cancel = None;
                match result {
                    Ok(summary) => {
                        self.sync.sync_summary = Some(summary);
                        self.sync.sync_error = None;
                        self.sync.sync_phase = SyncUiPhase::Complete;
                    }
                    Err(error) => {
                        let stale = error.contains("changed")
                            || error.contains("Compare again")
                            || error.contains("disconnected");
                        if direct {
                            self.sync.sync_comparison = None;
                            self.sync.sync_phase = SyncUiPhase::Complete;
                        } else if stale {
                            self.sync.sync_comparison = None;
                            self.sync.sync_phase = SyncUiPhase::Configure;
                        } else {
                            self.sync.sync_phase = SyncUiPhase::Results;
                        }
                        self.sync.sync_error = Some(error);
                    }
                }
            }
        }
    }

    pub(super) fn cancel_operations(&self) {
        for cancel in self
            .transfer
            .transfer_cancel
            .iter()
            .chain(&self.sync.sync_cancel)
        {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn reset_file_state(&mut self) {
        self.browser.files.clear();
        self.browser.file_info.clear();
        self.browser.display_indices.clear();
        self.browser.selected_files.clear();
        self.browser.anchor_file = None;
        self.browser.cursor_file = None;
        self.browser.filter_text.clear();
        self.rebuild_display();
        self.browser.list_request = None;
        self.browser.listing = None;
        self.browser.file_load_state = FileLoadState::Empty;
        self.clear_transfers();
        if let Some(cancel) = self.transfer.transfer_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.transfer.operation = None;
        self.browser.current_path = "/Documents".to_string();
        self.browser.back_stack.clear();
        self.browser.forward_stack.clear();
    }

    pub(super) fn push_transfer_queued(
        &mut self,
        id: u64,
        filename: String,
        bytes_total: u64,
        is_upload: bool,
    ) {
        self.transfer.transfers.push(TransferItem {
            id,
            filename,
            is_upload,
            status: TransferStatus::Queued,
            bytes_done: 0,
            bytes_total,
            started_at: None,
        });
    }

    pub(super) fn handle_transfer_started(&mut self, id: u64, is_upload: bool) {
        if let Some(t) = self.transfer.transfers.iter_mut().find(|t| {
            t.id == id && t.is_upload == is_upload && matches!(t.status, TransferStatus::Queued)
        }) {
            t.status = TransferStatus::Active;
            if !is_upload {
                t.started_at = Some(Instant::now());
            }
        }
    }

    pub(super) fn handle_transfer_progress(
        &mut self,
        id: u64,
        bytes_done: u64,
        bytes_total: u64,
        is_upload: bool,
    ) {
        if let Some(t) = self.transfer.transfers.iter_mut().find(|t| {
            t.id == id && t.is_upload == is_upload && matches!(t.status, TransferStatus::Active)
        }) {
            if is_upload && t.started_at.is_none() && bytes_done > 0 {
                t.started_at = Some(Instant::now());
            }
            t.bytes_done = bytes_done;
            t.bytes_total = bytes_total;
        }
        let cum: u64 = self
            .transfer
            .transfers
            .iter()
            .filter(|t| t.is_upload == is_upload && !matches!(t.status, TransferStatus::Failed(_)))
            .map(|t| t.bytes_done)
            .sum();
        let now = Instant::now();
        self.transfer.speed_checkpoints.push_back((now, cum));
        let cutoff = now - std::time::Duration::from_secs(3);
        while self.transfer.speed_checkpoints.len() > 2 {
            if self
                .transfer
                .speed_checkpoints
                .front()
                .map(|(t, _)| *t < cutoff)
                .unwrap_or(false)
            {
                self.transfer.speed_checkpoints.pop_front();
            } else {
                break;
            }
        }
    }

    pub(super) fn mark_transfer_done(&mut self, id: u64, is_upload: bool) {
        if let Some(t) = self.transfer.transfers.iter_mut().find(|t| {
            t.id == id
                && t.is_upload == is_upload
                && !matches!(t.status, TransferStatus::Done | TransferStatus::Failed(_))
        }) {
            t.status = TransferStatus::Done;
        }
    }

    pub(super) fn mark_transfer_failed(&mut self, id: u64, is_upload: bool, error: String) {
        if let Some(t) = self.transfer.transfers.iter_mut().find(|t| {
            t.id == id
                && t.is_upload == is_upload
                && !matches!(t.status, TransferStatus::Done | TransferStatus::Failed(_))
        }) {
            t.status = if error == "cancelled" {
                TransferStatus::Cancelled
            } else {
                TransferStatus::Failed(error)
            };
        }
    }

    pub(super) fn set_status(&mut self, msg: String, cx: &mut gpui_kit::Context<Self>) {
        let timestamp = Instant::now();
        self.transfer.status_msg = Some((msg, timestamp));
        if let Some(views) = &self.views {
            App::notify(cx, views.device);
        }
        cx.spawn(async move |model, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(4))
                .await;
            let _ = model.update(cx, |state, cx| {
                if state
                    .transfer
                    .status_msg
                    .as_ref()
                    .is_some_and(|(_, time)| *time == timestamp)
                {
                    state.transfer.status_msg = None;
                    if let Some(views) = &state.views {
                        App::notify(cx, views.device);
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn has_active_transfers(&self) -> bool {
        self.transfer
            .transfers
            .iter()
            .any(|t| matches!(t.status, TransferStatus::Queued | TransferStatus::Active))
    }

    pub(super) fn selected_bundle_id(&self) -> Option<String> {
        self.session.selected_bundle.clone()
    }

    pub(super) fn select_app(&mut self, bundle_id: String) {
        if !self
            .session
            .apps
            .iter()
            .any(|app| app.bundle_id == bundle_id)
        {
            return;
        }
        self.clear_folder_picker();
        self.session.selected_bundle = Some(bundle_id.clone());
        self.reset_file_state();
        self.browser.file_load_state = FileLoadState::Loading;
        if self
            .send_command(DeviceCommand::SelectApp {
                bundle_id,
                path: "/Documents".to_string(),
            })
            .is_err()
        {
            self.browser.file_load_state =
                FileLoadState::Error(self.strings().sync_worker_unavailable.to_owned());
        }
    }

    pub(super) fn clear_transfers(&mut self) {
        self.transfer.transfers.clear();
        self.transfer.speed_checkpoints.clear();
    }

    pub(super) fn clear_transfers_if_idle(&mut self) {
        if !self.has_active_transfers() {
            self.clear_transfers();
        }
    }

    pub(super) fn has_current_op(&self) -> bool {
        self.transfer.operation.is_some()
            || matches!(
                self.sync.sync_phase,
                SyncUiPhase::Comparing { .. } | SyncUiPhase::Transferring { .. }
            )
            || matches!(self.browser.file_load_state, FileLoadState::Loading)
            || self.has_active_transfers()
    }

    pub(super) fn current_op_label<'a>(&self, s: &'a crate::i18n::S) -> Option<&'a str> {
        if let Some((_, operation)) = self.transfer.operation {
            return Some(match operation {
                TransferOperation::Upload | TransferOperation::Export => s.op_preparing,
                TransferOperation::Delete => s.op_deleting,
                TransferOperation::Rename => s.op_renaming,
                TransferOperation::CreateFolder => s.op_creating_folder,
            });
        }
        match self.sync.sync_phase {
            SyncUiPhase::Comparing { .. } => return Some(s.sync_comparing),
            SyncUiPhase::Transferring { .. } => return Some(s.sync_transferring),
            _ => {}
        }
        matches!(self.browser.file_load_state, FileLoadState::Loading).then_some(s.op_loading)
    }

    pub(super) fn new_cancel_flag(&mut self) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        self.transfer.transfer_cancel = Some(flag.clone());
        flag
    }

    pub(super) fn trigger_export(&mut self, bundle_id: &str, dest: std::path::PathBuf) {
        let cur = self.browser.current_path.clone();
        let ios_paths: Vec<String> = self
            .browser
            .selected_files
            .iter()
            .map(|f| format!("{cur}/{f}"))
            .collect();
        self.clear_transfers_if_idle();
        let cancel = self.new_cancel_flag();
        let concurrency = self.settings.concurrency;
        self.send_command(DeviceCommand::ExportFiles {
            bundle_id: bundle_id.to_owned(),
            ios_paths,
            dest_dir: dest,
            cancel,
            concurrency,
        })
        .ok();
    }

    pub(super) fn connected_udid(&self) -> Option<String> {
        match &self.session.device_status {
            DeviceStatus::Connected { udid, .. } => Some(udid.clone()),
            _ => None,
        }
    }

    pub(super) fn sync_device_text(&self, template: &str) -> String {
        let label = match self.sync.device_kind {
            DeviceKind::Iphone => "iPhone",
            DeviceKind::Ipad => "iPad",
            DeviceKind::Other => self.strings().sync_device,
        };
        template.replace("{device}", label)
    }

    pub(super) fn open_sync_dialog(&mut self) {
        let (Some(udid), Some(bundle_id)) = (self.connected_udid(), self.selected_bundle_id())
        else {
            return;
        };
        let setting = self
            .settings
            .sync_by_device
            .get(&udid)
            .and_then(|apps| apps.get(&bundle_id))
            .cloned()
            .unwrap_or_default();
        self.sync.device_kind = match &self.session.device_status {
            DeviceStatus::Connected { device_kind, .. } => *device_kind,
            _ => DeviceKind::Other,
        };
        self.sync.target = Some((self.session.generation, udid, bundle_id));
        self.sync.sync_local_path = setting.local_path;
        self.sync.local_valid = false;
        self.sync.sync_ios_path = setting.ios_path;
        self.sync.sync_direction = setting.direction;
        self.sync.sync_comparison = None;
        self.sync.sync_differences.clear();
        self.sync.sync_error = None;
        self.sync.sync_progress = None;
        self.sync.sync_summary = None;
        self.sync.sync_phase = SyncUiPhase::Configure;
        self.clear_folder_check();
        self.check_sync_folder(FolderCheckAction::Validate);
    }

    pub(super) fn back_to_sync_configuration(&mut self) -> bool {
        if self.sync.sync_phase != SyncUiPhase::Results {
            return false;
        }
        self.clear_folder_check();
        self.sync.request = None;
        self.sync.sync_cancel = None;
        self.sync.sync_error = None;
        self.sync.sync_progress = None;
        self.sync.sync_summary = None;
        self.sync.local_valid = false;
        self.invalidate_sync_plan();
        self.check_sync_folder(FolderCheckAction::Validate);
        true
    }

    pub(super) fn clear_folder_check(&mut self) {
        self.sync.folder_check = None;
        self.sync.folder_check_request = None;
        self.sync.ios_valid = false;
    }

    fn invalidate_sync_plan(&mut self) {
        self.sync.sync_comparison = None;
        self.sync.sync_differences.clear();
        self.sync.sync_phase = SyncUiPhase::Configure;
    }

    pub(super) fn check_sync_folder(&mut self, action: FolderCheckAction) {
        if self.sync.folder_check.is_some()
            || (!matches!(action, FolderCheckAction::Validate) && !self.sync.ios_valid)
        {
            return;
        }
        self.sync.ios_valid = false;
        let Some((_, bundle_id)) = self.sync_selection() else {
            self.invalidate_sync_plan();
            return;
        };
        let path = self.sync.sync_ios_path.clone();
        self.sync.sync_error = None;
        if let Err(error) = crate::sync::validate_ios_root(&path) {
            self.sync.sync_error = Some(error);
        } else if self
            .send_command(DeviceCommand::CheckSyncFolder {
                bundle_id,
                path: path.clone(),
            })
            .is_ok()
        {
            self.sync.folder_check = Some((path, action));
            return;
        } else {
            self.sync.sync_error = Some(self.strings().sync_worker_unavailable.to_owned());
        }
        self.invalidate_sync_plan();
    }

    pub(super) fn clear_folder_picker(&mut self) {
        if let Some(cancel) = self.sync.picker_cancel.take() {
            cancel.notify_one();
        }
        self.sync.picker_request = None;
        self.sync.picker_path = None;
        self.sync.picker_branches.clear();
    }

    pub(super) fn request_sync_folders(&mut self, path: String) {
        if self.sync.picker_path.is_some() {
            return;
        }
        let Some(bundle_id) = self.selected_bundle_id() else {
            return;
        };
        if crate::sync::validate_ios_root(&path).is_err() {
            return;
        }
        if let Some(listing) = &self.browser.listing
            && listing.complete
            && Some(listing.request) == self.browser.list_request
            && listing.request.generation == self.session.generation
            && self.connected_udid().as_ref() == Some(&listing.udid)
            && self
                .sync
                .target
                .as_ref()
                .is_some_and(|(generation, udid, app)| {
                    *generation == listing.request.generation
                        && udid == &listing.udid
                        && app == &bundle_id
                })
            && listing.bundle_id == bundle_id
            && listing.path == path
            && self.browser.current_path == path
            && matches!(self.browser.file_load_state, FileLoadState::Loaded)
        {
            let mut folders: Vec<_> = self
                .browser
                .files
                .iter()
                .filter(|entry| entry.is_dir && crate::sync::is_safe_windows_component(&entry.name))
                .map(|entry| format!("{path}/{}", entry.name))
                .collect();
            folders.sort();
            self.sync.picker_branches.insert(path, Ok(folders));
            return;
        }
        let cancel = Arc::new(tokio::sync::Notify::new());
        if self
            .send_command(DeviceCommand::ListSyncFolders {
                bundle_id,
                path: path.clone(),
                cancel: cancel.clone(),
            })
            .is_ok()
        {
            self.sync.picker_path = Some(path);
            self.sync.picker_cancel = Some(cancel);
        } else {
            self.sync
                .picker_branches
                .insert(path, Err(self.strings().sync_worker_unavailable.to_owned()));
        }
    }

    pub(super) fn sync_selection(&mut self) -> Option<(String, String)> {
        let strings = crate::i18n::strings(self.settings.lang);
        let Some(udid) = self.connected_udid() else {
            self.sync.sync_error = Some(strings.sync_no_device.to_owned());
            return None;
        };
        let Some(bundle_id) = self.selected_bundle_id() else {
            self.sync.sync_error = Some(strings.sync_no_app.to_owned());
            return None;
        };
        if let Some((generation, target_udid, target_bundle)) = &self.sync.target {
            if *generation != self.session.generation || target_udid != &udid {
                self.sync.sync_error = Some(strings.sync_device_changed.to_owned());
                return None;
            }
            if target_bundle != &bundle_id {
                self.sync.sync_error = Some(strings.sync_app_changed.to_owned());
                return None;
            }
        }
        Some((udid, bundle_id))
    }

    fn compare_sync(&mut self, direct: bool) {
        let Some(local_root) = self.sync.sync_local_path.clone() else {
            self.sync.sync_error = Some(
                crate::i18n::strings(self.settings.lang)
                    .sync_choose_local
                    .to_owned(),
            );
            return;
        };
        if !self.sync.local_valid {
            self.sync.sync_error = Some(
                crate::i18n::strings(self.settings.lang)
                    .sync_local_missing
                    .to_owned(),
            );
            return;
        }
        if let Err(error) = crate::sync::validate_ios_root(&self.sync.sync_ios_path) {
            self.sync.sync_error = Some(error);
            return;
        }
        let Some((udid, bundle_id)) = self.sync_selection() else {
            return;
        };
        self.settings
            .sync_by_device
            .entry(udid.clone())
            .or_default()
            .insert(
                bundle_id.clone(),
                SyncSetting {
                    local_path: Some(local_root.clone()),
                    ios_path: self.sync.sync_ios_path.clone(),
                    direction: self.sync.sync_direction,
                },
            );
        self.settings.save();
        self.sync.sync_error = None;
        self.sync.sync_comparison = None;
        self.sync.sync_summary = None;
        self.sync.sync_progress = None;
        self.sync.sync_phase = SyncUiPhase::Comparing { direct };
        let cancel = Arc::new(AtomicBool::new(false));
        self.sync.sync_cancel = Some(cancel.clone());
        if self
            .send_command(DeviceCommand::CompareSync {
                udid,
                bundle_id,
                local_root,
                ios_root: self.sync.sync_ios_path.clone(),
                direction: self.sync.sync_direction,
                cancel,
            })
            .is_err()
        {
            self.sync.sync_phase = SyncUiPhase::Configure;
            self.sync.sync_cancel = None;
            self.sync.sync_error = Some(
                crate::i18n::strings(self.settings.lang)
                    .sync_worker_unavailable
                    .to_owned(),
            );
        }
    }

    fn start_sync(&mut self, comparison_cancel: Option<Arc<AtomicBool>>) {
        let Some(expected) = self.sync.sync_comparison.clone() else {
            return;
        };
        if comparison_cancel.is_none() && !expected.has_sync_actions() {
            return;
        }
        if !expected.can_sync() {
            self.sync.sync_error = Some(
                crate::i18n::strings(self.settings.lang)
                    .sync_errors_block
                    .to_owned(),
            );
            return;
        }
        let Some((current_udid, current_bundle_id)) = self.sync_selection() else {
            return;
        };
        let strings = crate::i18n::strings(self.settings.lang);
        let ios_changed = self.sync_device_text(strings.sync_ios_changed);
        let mismatch = if expected.udid != current_udid {
            Some(strings.sync_device_changed)
        } else if expected.bundle_id != current_bundle_id {
            Some(strings.sync_app_changed)
        } else if self.sync.sync_ios_path != expected.ios_root {
            Some(ios_changed.as_str())
        } else if self.sync.sync_direction != expected.direction {
            Some(strings.sync_direction_changed)
        } else {
            None
        };
        if let Some(error) = mismatch {
            self.sync.sync_error = Some(error.to_owned());
            self.sync.sync_comparison = None;
            if comparison_cancel.is_none() {
                self.sync.sync_phase = SyncUiPhase::Configure;
            }
            return;
        }
        let Some(configured_local_root) = self.sync.sync_local_path.clone() else {
            self.sync.sync_error = Some(strings.sync_local_changed.to_owned());
            return;
        };
        let direct = comparison_cancel.is_some();
        let cancel = comparison_cancel.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        self.sync.sync_cancel = Some(cancel.clone());
        self.sync.sync_phase = SyncUiPhase::Transferring { direct };
        self.sync.sync_summary = None;
        self.sync.sync_progress = None;
        self.clear_transfers_if_idle();
        if self
            .send_command(DeviceCommand::StartSync {
                expected,
                configured_local_root,
                current_udid,
                current_bundle_id,
                cancel,
                concurrency: self.settings.concurrency,
                refresh_path: self.browser.current_path.clone(),
            })
            .is_err()
        {
            self.sync.sync_phase = if direct {
                SyncUiPhase::Complete
            } else {
                SyncUiPhase::Results
            };
            self.sync.sync_cancel = None;
            self.sync.sync_error = Some(
                crate::i18n::strings(self.settings.lang)
                    .sync_worker_unavailable
                    .to_owned(),
            );
        }
    }

    pub(super) fn do_navigate(&mut self, path: String) {
        self.clear_transfers_if_idle();
        self.browser.current_path = path.clone();
        self.browser.file_load_state = FileLoadState::Loading;
        self.browser.selected_files.clear();
        self.browser.anchor_file = None;
        self.browser.cursor_file = None;
        self.browser.files.clear();
        self.browser.file_info.clear();
        self.browser.display_indices.clear();
        if let Some(bundle_id) = self.selected_bundle_id()
            && self
                .send_command(DeviceCommand::NavigateTo { bundle_id, path })
                .is_err()
        {
            self.browser.file_load_state =
                FileLoadState::Error(self.strings().sync_worker_unavailable.to_owned());
        }
    }

    pub(super) fn navigate_to(&mut self, path: String) {
        if path == self.browser.current_path {
            return;
        }
        self.browser
            .back_stack
            .push(self.browser.current_path.clone());
        self.browser.forward_stack.clear();
        self.do_navigate(path);
    }

    pub(super) fn navigate_back(&mut self) {
        if let Some(prev) = self.browser.back_stack.pop() {
            self.browser
                .forward_stack
                .push(self.browser.current_path.clone());
            self.do_navigate(prev);
        }
    }

    pub(super) fn navigate_forward(&mut self) {
        if let Some(next) = self.browser.forward_stack.pop() {
            self.browser
                .back_stack
                .push(self.browser.current_path.clone());
            self.do_navigate(next);
        }
    }

    pub(super) fn navigate_up(&mut self) {
        if self.browser.current_path == "/Documents" {
            return;
        }
        if let Some(pos) = self.browser.current_path.rfind('/') {
            let parent = self.browser.current_path[..pos].to_string();
            let parent = if parent.is_empty() {
                "/Documents".to_string()
            } else {
                parent
            };
            self.navigate_to(parent);
        }
    }

    pub(super) fn apply_selection(
        selected_files: &mut HashSet<String>,
        anchor_file: &mut Option<String>,
        sel: (usize, String, bool, bool),
        files: &[FileEntry],
        display_indices: &[usize],
    ) {
        let (idx, name, ctrl, shift) = sel;
        if shift {
            let anchor_i = anchor_file
                .as_deref()
                .and_then(|af| {
                    display_indices
                        .iter()
                        .position(|&file_idx| files[file_idx].name == af)
                })
                .unwrap_or(idx);
            let lo = anchor_i.min(idx);
            let hi = anchor_i
                .max(idx)
                .min(display_indices.len().saturating_sub(1));
            if !ctrl {
                selected_files.clear();
            }
            for &file_idx in display_indices.iter().take(hi + 1).skip(lo) {
                selected_files.insert(files[file_idx].name.clone());
            }
        } else if ctrl {
            if selected_files.contains(&name) {
                selected_files.remove(&name);
            } else {
                selected_files.insert(name.clone());
                *anchor_file = Some(name);
            }
        } else if selected_files.len() == 1 && selected_files.contains(&name) {
            selected_files.clear();
            *anchor_file = None;
        } else {
            selected_files.clear();
            selected_files.insert(name.clone());
            *anchor_file = Some(name);
        }
    }

    pub(super) fn rebuild_display(&mut self) {
        let folder_kind = self.strings().folder_kind;
        let browser = &mut self.browser;
        let query = browser.filter_text.to_lowercase();
        let matches = |name: &str| query.is_empty() || name.to_lowercase().contains(&query);
        browser.display_indices.clear();
        browser.display_indices.extend(
            browser
                .files
                .iter()
                .enumerate()
                .filter_map(|(index, file)| matches(&file.name).then_some(index)),
        );
        browser.selected_files.retain(|name| matches(name));
        if browser
            .anchor_file
            .as_deref()
            .is_some_and(|anchor| !matches(anchor))
        {
            browser.anchor_file = None;
        }
        if browser
            .cursor_file
            .as_deref()
            .is_some_and(|cursor| !matches(cursor))
        {
            browser.cursor_file = None;
        }
        let sort = browser.sort_column;
        let ascending = browser.sort_ascending;
        let metadata = |name: &str| browser.file_info.get(name);
        browser.display_indices.sort_by(|&left, &right| {
            let a = &browser.files[left];
            let b = &browser.files[right];
            b.is_dir.cmp(&a.is_dir).then_with(|| {
                let order = match sort {
                    SortColumn::Name => a.name.cmp(&b.name),
                    SortColumn::Kind => entry_kind(a, folder_kind).cmp(&entry_kind(b, folder_kind)),
                    SortColumn::Size => metadata(&a.name)
                        .map(|(bytes, _)| *bytes)
                        .unwrap_or_default()
                        .cmp(
                            &metadata(&b.name)
                                .map(|(bytes, _)| *bytes)
                                .unwrap_or_default(),
                        ),
                    SortColumn::Modified => metadata(&a.name)
                        .map(|(_, modified)| modified.as_str())
                        .unwrap_or_default()
                        .cmp(
                            metadata(&b.name)
                                .map(|(_, modified)| modified.as_str())
                                .unwrap_or_default(),
                        ),
                };
                if ascending { order } else { order.reverse() }
            })
        });
    }
}

impl Models {
    pub(super) fn strings(&self) -> &'static crate::i18n::S {
        crate::i18n::strings(self.settings.lang)
    }

    pub(super) fn refresh_views(&self, cx: &mut App) {
        if let Some(views) = &self.views {
            views.actions(cx);
        }
    }

    pub(super) fn toggle_favorite(&mut self, id: &str, cx: &mut App) {
        let Some(udid) = self.connected_udid() else {
            return;
        };
        let favorites = self.settings.favorites_by_device.entry(udid).or_default();
        if let Some(index) = favorites.iter().position(|favorite| favorite == id) {
            favorites.remove(index);
        } else {
            favorites.push(id.to_owned());
        }
        self.settings.save();
        if let Some(views) = &self.views {
            cx.notify(views.sidebar);
        }
    }

    pub(super) fn move_favorite(&mut self, source: &str, target: &str, cx: &mut App) {
        let Some(udid) = self.connected_udid() else {
            return;
        };
        let Some(favorites) = self.settings.favorites_by_device.get_mut(&udid) else {
            return;
        };
        let (Some(from), Some(to)) = (
            favorites.iter().position(|id| id == source),
            favorites.iter().position(|id| id == target),
        ) else {
            return;
        };
        let id = favorites.remove(from);
        favorites.insert(to, id);
        self.settings.save();
        if let Some(views) = &self.views {
            cx.notify(views.sidebar);
        }
    }
}
