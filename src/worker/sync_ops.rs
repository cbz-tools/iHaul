use super::connection::{GuardError, guard_device};
use super::transfer_runner::{
    TransferTaskHandler, TransferTaskOutcome, TransferTerminalGuard, next_transfer_id,
    run_transfer_workers,
};
use super::{
    DeviceMessage, MessageSender, SyncStage, SyncSummary, clear_disconnected_device,
    notify_device_lost,
};
use crate::device;
use std::collections::VecDeque;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::Mutex;

#[allow(clippy::too_many_arguments)]
pub(super) async fn compare_sync_folders(
    pool: &mut device::DocumentsPool,
    expected_udid: &str,
    bundle_id: &str,
    local_root: &std::path::Path,
    ios_root: &str,
    direction: crate::sync::SyncDirection,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    msg_tx: &MessageSender,
) -> Result<crate::sync::SyncComparison, String> {
    use crate::sync::{CompareResult, SyncComparison};
    crate::sync::validate_ios_root(ios_root)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".to_owned());
    }
    msg_tx
        .send(DeviceMessage::SyncProgress {
            stage: SyncStage::ScanningLocal,
            completed: 0,
            total: 0,
        })
        .ok();
    let root_for_scan = local_root.to_path_buf();
    let scan_root = local_root.to_path_buf();
    let scan_cancel = cancel.clone();
    let scan_tx = msg_tx.clone();
    let local_tree = tokio::task::spawn_blocking(move || {
        crate::sync::scan_local_tree(&scan_root, &scan_cancel, |completed| {
            scan_tx
                .send(DeviceMessage::SyncProgress {
                    stage: SyncStage::ScanningLocal,
                    completed,
                    total: 0,
                })
                .ok();
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    let local_root = tokio::fs::canonicalize(&root_for_scan)
        .await
        .map_err(|e| e.to_string())?;

    msg_tx
        .send(DeviceMessage::SyncProgress {
            stage: SyncStage::ScanningIphone,
            completed: 0,
            total: 0,
        })
        .ok();
    let (udid, mut sessions) = pool.take_transfer_sessions(bundle_id, 1).await?;
    if udid != expected_udid {
        pool.return_transfer_sessions(&udid, bundle_id, sessions);
        return Err("The connected device changed. Compare again.".to_owned());
    }
    let mut session = sessions
        .pop()
        .ok_or_else(|| "Could not open an AFC session".to_owned())?;
    let operation = async {
        let remote_tree = session
            .scan_sync_tree(ios_root, &cancel, |completed| {
                msg_tx
                    .send(DeviceMessage::SyncProgress {
                        stage: SyncStage::ScanningIphone,
                        completed,
                        total: 0,
                    })
                    .ok();
            })
            .await
            .map_err(|e| e.to_string())?;
        let local_snapshot = crate::sync::snapshot_tree(&local_tree);
        let ios_snapshot = crate::sync::snapshot_tree(&remote_tree);
        let mut rows =
            crate::sync::compare_tree_metadata(&local_tree, &remote_tree, ios_root, direction)?;
        let total = rows.len();
        for (index, row) in rows.iter_mut().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".to_owned());
            }
            msg_tx
                .send(DeviceMessage::SyncProgress {
                    stage: SyncStage::Comparing,
                    completed: index,
                    total,
                })
                .ok();
            if row.result == CompareResult::Different
                && row.local_size.is_some()
                && row.local_size == row.ios_size
                && row.local_size.unwrap_or(0) > 0
            {
                let Some(local_path) = row.local_path.clone() else {
                    row.result = CompareResult::Error;
                    row.action = crate::sync::SyncAction::Error;
                    row.error = Some("Local file path is unavailable".to_owned());
                    continue;
                };
                let hash_cancel = cancel.clone();
                let local_hash = tokio::task::spawn_blocking(move || {
                    crate::sync::local_sha1(&local_path, &hash_cancel)
                })
                .await
                .map_err(|e| e.to_string())?;
                match local_hash {
                    Ok(local_hash) => {
                        row.local_hash = Some(local_hash);
                        if cancel.load(Ordering::Relaxed) {
                            return Err("cancelled".to_owned());
                        }
                        match session.get_sync_file_hash(&row.ios_path).await {
                            Ok(ios_hash) => {
                                if cancel.load(Ordering::Relaxed) {
                                    return Err("cancelled".to_owned());
                                }
                                row.ios_hash = Some(ios_hash);
                                row.result = if local_hash == ios_hash {
                                    CompareResult::Identical
                                } else {
                                    CompareResult::Different
                                };
                                row.action = crate::sync::action_for(row.result, direction, false);
                            }
                            Err(error) => {
                                row.result = CompareResult::Error;
                                row.action = crate::sync::SyncAction::Error;
                                row.error = Some(format!("iOS SHA-1 failed: {error}"));
                            }
                        }
                    }
                    Err(error) if error == "cancelled" => return Err(error),
                    Err(error) => {
                        row.result = CompareResult::Error;
                        row.action = crate::sync::SyncAction::Error;
                        row.error = Some(error);
                    }
                }
            }
        }
        msg_tx
            .send(DeviceMessage::SyncProgress {
                stage: SyncStage::Comparing,
                completed: total,
                total,
            })
            .ok();
        let counts = crate::sync::count_results(&rows);
        Ok(SyncComparison {
            udid: udid.clone(),
            bundle_id: bundle_id.to_owned(),
            local_root: local_root.clone(),
            ios_root: ios_root.to_owned(),
            direction,
            local_snapshot,
            ios_snapshot,
            rows,
            counts,
        })
    };
    match guard_device(&udid, operation).await {
        Ok(comparison) => {
            if comparison.counts.errors == 0 {
                pool.return_transfer_sessions(&udid, bundle_id, vec![session]);
            }
            Ok(comparison)
        }
        Err(GuardError::Operation(error)) => Err(error),
        Err(GuardError::DeviceLost) => {
            clear_disconnected_device(pool, msg_tx);
            Err("Device disconnected during comparison".to_owned())
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_sync_transfer(
    pool: &mut device::DocumentsPool,
    expected: &crate::sync::SyncComparison,
    current_udid: &str,
    current_bundle_id: &str,
    cancel: Arc<AtomicBool>,
    concurrency: usize,
    msg_tx: &MessageSender,
) -> Result<SyncSummary, String> {
    use crate::sync::{SyncAction, SyncDirection};
    if expected.udid != current_udid || expected.bundle_id != current_bundle_id {
        return Err("The selected device or app changed. Compare again.".to_owned());
    }
    if !expected.can_sync() {
        return Err("The comparison contains errors. Resolve them and compare again.".to_owned());
    }

    msg_tx
        .send(DeviceMessage::SyncProgress {
            stage: SyncStage::ScanningLocal,
            completed: 0,
            total: 0,
        })
        .ok();
    let root = expected.local_root.clone();
    let scan_cancel = cancel.clone();
    let scan_tx = msg_tx.clone();
    let local_tree = tokio::task::spawn_blocking(move || {
        crate::sync::scan_local_tree(&root, &scan_cancel, |completed| {
            scan_tx
                .send(DeviceMessage::SyncProgress {
                    stage: SyncStage::ScanningLocal,
                    completed,
                    total: 0,
                })
                .ok();
        })
    })
    .await
    .map_err(|error| error.to_string())??;
    let local_snapshot = crate::sync::snapshot_tree(&local_tree);
    if local_snapshot != expected.local_snapshot {
        return Err(
            "Files or folders changed after comparison. Compare again before syncing.".to_owned(),
        );
    }
    msg_tx
        .send(DeviceMessage::SyncProgress {
            stage: SyncStage::ScanningIphone,
            completed: 0,
            total: 0,
        })
        .ok();
    let (scan_udid, mut scan_sessions) = pool.take_transfer_sessions(current_bundle_id, 1).await?;
    if scan_udid != current_udid {
        pool.return_transfer_sessions(&scan_udid, current_bundle_id, scan_sessions);
        return Err("The connected device changed. Compare again.".to_owned());
    }
    let mut scan_session = scan_sessions
        .pop()
        .ok_or_else(|| "Could not open an AFC session".to_owned())?;
    let scan_tx = msg_tx.clone();
    let scan_cancel = cancel.clone();
    let remote_scan = async {
        let tree = scan_session
            .scan_sync_tree(&expected.ios_root, &scan_cancel, |completed| {
                scan_tx
                    .send(DeviceMessage::SyncProgress {
                        stage: SyncStage::ScanningIphone,
                        completed,
                        total: 0,
                    })
                    .ok();
            })
            .await
            .map_err(|error| error.to_string())?;
        Ok::<_, String>(crate::sync::snapshot_tree(&tree))
    };
    let ios_snapshot = match guard_device(current_udid, remote_scan).await {
        Ok(snapshot) => {
            pool.return_transfer_sessions(current_udid, current_bundle_id, vec![scan_session]);
            snapshot
        }
        Err(GuardError::Operation(error)) => return Err(error),
        Err(GuardError::DeviceLost) => {
            clear_disconnected_device(pool, msg_tx);
            return Err("Device disconnected while validating the sync plan".to_owned());
        }
    };
    if ios_snapshot != expected.ios_snapshot {
        return Err(
            "Files or folders changed after comparison. Compare again before syncing.".to_owned(),
        );
    }

    // Create missing directories before transferring any file. Existing items
    // are never removed, and a directory creation failure stops the operation.
    let mut directories: Vec<_> = expected
        .rows
        .iter()
        .filter(|row| row.is_directory && row.action == SyncAction::CreateFolder)
        .cloned()
        .collect();
    directories.sort_by_key(|row| row.relative_path.matches('/').count());
    for row in directories {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_owned());
        }
        match expected.direction {
            SyncDirection::Upload => {
                let udid = pool.prepare(current_bundle_id).await?;
                match guard_device(&udid, pool.make_dir(current_bundle_id, &row.ios_path)).await {
                    Ok(()) => {}
                    Err(GuardError::Operation(error)) => {
                        return Err(format!(
                            "Cannot create iOS folder {}: {error}",
                            row.relative_path
                        ));
                    }
                    Err(GuardError::DeviceLost) => {
                        clear_disconnected_device(pool, msg_tx);
                        return Err("Device disconnected while creating folders".to_owned());
                    }
                }
            }
            SyncDirection::Download => {
                crate::sync::create_local_directory(&expected.local_root, &row.relative_path)?
            }
        }
    }

    let mut tasks: VecDeque<_> = expected
        .rows
        .iter()
        .filter(|row| {
            !row.is_directory
                && matches!(
                    row.action,
                    SyncAction::Upload | SyncAction::Download | SyncAction::Replace
                )
        })
        .cloned()
        .map(|row| (next_transfer_id(), row))
        .collect();
    let total_files = tasks.len();
    let skipped = expected
        .rows
        .iter()
        .filter(|row| row.action == SyncAction::Keep)
        .count();
    let mut summary = SyncSummary {
        skipped,
        ..Default::default()
    };
    if total_files == 0 {
        return Ok(summary);
    }

    let (transfer_udid, sessions) = pool
        .take_transfer_sessions(current_bundle_id, concurrency)
        .await?;
    if transfer_udid != current_udid {
        pool.return_transfer_sessions(&transfer_udid, current_bundle_id, sessions);
        return Err("The connected device changed. Compare again.".to_owned());
    }
    msg_tx
        .send(DeviceMessage::SyncProgress {
            stage: SyncStage::Transferring,
            completed: 0,
            total: total_files,
        })
        .ok();
    for (id, row) in &tasks {
        let filename = row.relative_path.clone();
        let (is_upload, bytes_total) = match expected.direction {
            SyncDirection::Upload => (true, row.local_size.unwrap_or(0)),
            SyncDirection::Download => (false, row.ios_size.unwrap_or(0)),
        };
        let queued = if is_upload {
            DeviceMessage::UploadQueued {
                id: *id,
                filename,
                bytes_total,
            }
        } else {
            DeviceMessage::DownloadQueued {
                id: *id,
                filename,
                bytes_total,
            }
        };
        msg_tx.send(queued).ok();
    }
    let task_queue = Arc::new(Mutex::new(std::mem::take(&mut tasks)));
    let direction = expected.direction;
    let local_root = expected.local_root.clone();
    let completed_count = Arc::new(AtomicUsize::new(0));
    let handler: TransferTaskHandler<crate::sync::SyncRow> = {
        let cancel = cancel.clone();
        let tx = msg_tx.clone();
        let local_root = local_root.clone();
        let completed_count = completed_count.clone();
        Arc::new(move |session, id, row| {
            Box::pin(transfer_sync_task(
                session,
                id,
                row,
                direction,
                local_root.clone(),
                cancel.clone(),
                tx.clone(),
                total_files,
                completed_count.clone(),
            ))
        })
    };
    let results = run_transfer_workers(&transfer_udid, sessions, task_queue.clone(), handler).await;
    let had_unhealthy_session = results.iter().any(|(session, _, _)| session.is_none());
    if had_unhealthy_session
        && matches!(device::is_device_connected(&transfer_udid).await, Ok(false))
    {
        clear_disconnected_device(pool, msg_tx);
        fail_pending_sync_tasks(
            &task_queue,
            direction,
            msg_tx,
            "Device disconnected during sync",
            total_files,
            &completed_count,
        )
        .await;
        return Err("Device disconnected during sync".to_owned());
    }
    for (session, succeeded, failed) in results {
        summary.transferred += succeeded;
        summary.verified += succeeded;
        summary.failed += failed;
        if let Some(session) = session {
            pool.return_transfer_sessions(&transfer_udid, current_bundle_id, vec![session]);
        }
    }
    let remaining = std::mem::take(&mut *task_queue.lock().await);
    for (id, row) in remaining {
        let filename = row.relative_path;
        if direction == SyncDirection::Upload {
            msg_tx
                .send(DeviceMessage::UploadFailed {
                    id,
                    filename,
                    error: "Not started: AFC session unavailable".to_owned(),
                })
                .ok();
        } else {
            msg_tx
                .send(DeviceMessage::DownloadFailed {
                    id,
                    filename,
                    error: "Not started: AFC session unavailable".to_owned(),
                })
                .ok();
        }
        summary.failed += 1;
        let completed = completed_count.fetch_add(1, Ordering::Relaxed) + 1;
        msg_tx
            .send(DeviceMessage::SyncProgress {
                stage: SyncStage::Transferring,
                completed,
                total: total_files,
            })
            .ok();
    }
    summary.cancelled = cancel.load(Ordering::Relaxed);
    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
async fn transfer_sync_task(
    session: &mut device::house_arrest::DocumentsSession,
    id: u64,
    row: crate::sync::SyncRow,
    direction: crate::sync::SyncDirection,
    local_root: std::path::PathBuf,
    cancel: Arc<AtomicBool>,
    tx: MessageSender,
    total_files: usize,
    completed_count: Arc<AtomicUsize>,
) -> TransferTaskOutcome {
    use crate::sync::CompareResult;
    use crate::sync::SyncDirection;
    use device::house_arrest::RemoteTargetExpectation;

    let display = row.relative_path.clone();
    let is_upload = direction == SyncDirection::Upload;
    let mut terminal = TransferTerminalGuard::new(tx.clone(), id, display.clone(), is_upload);
    if cancel.load(Ordering::Relaxed) {
        terminal.failed("cancelled");
        report_sync_transfer_progress(&tx, total_files, &completed_count);
        return TransferTaskOutcome::Cancelled;
    }

    let result: Result<(), String> = async {
        if is_upload {
            let local_path = row
                .local_path
                .as_ref()
                .ok_or_else(|| "local source path is missing".to_owned())?;
            let meta = crate::sync::inspect_local_target(&local_root, local_path)?
                .ok_or_else(|| "local source changed after comparison".to_owned())?;
            let modified = meta
                .modified()
                .ok()
                .and_then(crate::sync::modified_time_nanos);
            if !meta.is_file()
                || Some(meta.len()) != row.local_size
                || row
                    .local_modified
                    .is_some_and(|expected| Some(expected) != modified)
            {
                return Err("local source changed after comparison".to_owned());
            }
            let remote_target = match session
                .optional_sync_file_metadata(&row.ios_path)
                .await
                .map_err(|e| e.to_string())?
            {
                Some((false, size, modified))
                    if row.result == CompareResult::Different
                        && Some(size) == row.ios_size
                        && !row
                            .ios_modified
                            .is_some_and(|expected| Some(expected) != modified) =>
                {
                    RemoteTargetExpectation::Match {
                        size,
                        modified: row.ios_modified,
                        hash: row.ios_hash,
                    }
                }
                None if row.result == CompareResult::LocalOnly => RemoteTargetExpectation::Absent,
                _ => return Err("iOS target changed after comparison".to_owned()),
            };
            tx.send(DeviceMessage::UploadStarted {
                id,
                filename: display.clone(),
            })
            .ok();
            let tx_progress = tx.clone();
            session
                .upload_sync_file(
                    &local_root,
                    local_path,
                    &row.ios_path,
                    row.local_size.unwrap_or(0),
                    row.local_hash,
                    remote_target,
                    &cancel,
                    move |done, total| {
                        tx_progress
                            .send(DeviceMessage::UploadProgress {
                                id,
                                bytes_done: done,
                                bytes_total: total,
                            })
                            .ok();
                    },
                )
                .await
                .map_err(|e| e.to_string())
        } else {
            let (is_dir, size, modified) = session
                .sync_file_metadata(&row.ios_path)
                .await
                .map_err(|e| e.to_string())?;
            if is_dir
                || Some(size) != row.ios_size
                || row
                    .ios_modified
                    .is_some_and(|expected| Some(expected) != modified)
            {
                return Err("iOS source changed after comparison".to_owned());
            }
            let ios_hash = match row.ios_hash {
                Some(compare_hash) => compare_hash,
                None => session
                    .sync_file_hash_for_size(&row.ios_path, size)
                    .await
                    .map_err(|e| e.to_string())?,
            };
            let local_path = local_root.join(&row.relative_path);
            let local_meta = crate::sync::inspect_local_target(&local_root, &local_path)?;
            match local_meta {
                Some(meta)
                    if row.result == CompareResult::Different
                        && meta.is_file()
                        && !meta.file_type().is_symlink()
                        && !crate::sync::is_reparse_point(&meta)
                        && Some(meta.len()) == row.local_size
                        && !row.local_modified.is_some_and(|expected| {
                            meta.modified()
                                .ok()
                                .and_then(crate::sync::modified_time_nanos)
                                != Some(expected)
                        }) =>
                {
                    // The atomic replacement rechecks this target immediately
                    // before swapping and hashes it only when comparison did.
                }
                None if row.result == CompareResult::IphoneOnly => {}
                _ => return Err("local target changed after comparison".to_owned()),
            }
            let target = if row.result == CompareResult::Different {
                Some((
                    row.local_size.unwrap_or(0),
                    row.local_modified,
                    row.local_hash,
                ))
            } else {
                None
            };
            tx.send(DeviceMessage::DownloadStarted {
                id,
                filename: display.clone(),
            })
            .ok();
            let tx_progress = tx.clone();
            session
                .download_sync_file(
                    &row.ios_path,
                    &local_path,
                    size,
                    ios_hash,
                    target,
                    &local_root,
                    cancel.clone(),
                    move |done, total| {
                        tx_progress
                            .send(DeviceMessage::DownloadProgress {
                                id,
                                bytes_done: done,
                                bytes_total: total,
                            })
                            .ok();
                    },
                )
                .await
                .map_err(|e| e.to_string())
        }
    }
    .await;

    let outcome = match result {
        Ok(()) => {
            terminal.done();
            TransferTaskOutcome::Success
        }
        Err(error) => {
            terminal.failed(error.clone());
            if error == "cancelled" {
                TransferTaskOutcome::Cancelled
            } else {
                TransferTaskOutcome::Failed
            }
        }
    };
    report_sync_transfer_progress(&tx, total_files, &completed_count);
    outcome
}

fn report_sync_transfer_progress(
    tx: &MessageSender,
    total_files: usize,
    completed_count: &AtomicUsize,
) {
    let completed = completed_count.fetch_add(1, Ordering::Relaxed) + 1;
    tx.send(DeviceMessage::SyncProgress {
        stage: SyncStage::Transferring,
        completed,
        total: total_files,
    })
    .ok();
}

async fn fail_pending_sync_tasks(
    queue: &Arc<Mutex<VecDeque<(u64, crate::sync::SyncRow)>>>,
    direction: crate::sync::SyncDirection,
    tx: &MessageSender,
    error: &str,
    total_files: usize,
    completed_count: &Arc<AtomicUsize>,
) {
    let remaining = std::mem::take(&mut *queue.lock().await);
    for (id, row) in remaining {
        let filename = row.relative_path;
        if direction == crate::sync::SyncDirection::Upload {
            tx.send(DeviceMessage::UploadFailed {
                id,
                filename,
                error: format!("Not started: {error}"),
            })
            .ok();
        } else {
            tx.send(DeviceMessage::DownloadFailed {
                id,
                filename,
                error: format!("Not started: {error}"),
            })
            .ok();
        }
        report_sync_transfer_progress(tx, total_files, completed_count);
    }
}

pub(super) async fn list_sync_folders(
    pool: &mut device::DocumentsPool,
    udid: &str,
    bundle_id: &str,
    path: &str,
    listing_concurrency: usize,
    cancel: &tokio::sync::Notify,
    msg_tx: &MessageSender,
) -> bool {
    let list = async {
        crate::sync::validate_ios_root(path)?;
        pool.list_subdirectories(bundle_id, path, listing_concurrency)
            .await
    };
    let result = tokio::select! {
        biased;
        _ = cancel.notified() => return false,
        result = guard_device(udid, list) => result,
    };
    match result {
        Ok(folders) => {
            msg_tx.send(DeviceMessage::SyncFolders(Ok(folders))).ok();
        }
        Err(GuardError::Operation(error)) => {
            msg_tx.send(DeviceMessage::SyncFolders(Err(error))).ok();
        }
        Err(GuardError::DeviceLost) => {
            return true;
        }
    }
    false
}

pub(super) async fn check_sync_folder(
    pool: &mut device::DocumentsPool,
    bundle_id: &str,
    path: &str,
    msg_tx: &MessageSender,
) -> (Result<Option<bool>, String>, bool) {
    let mut disconnected = false;
    let result = async {
        crate::sync::validate_ios_root(path)?;
        let udid = pool.prepare(bundle_id).await?;
        let (lease_udid, mut sessions) = pool.take_transfer_sessions(bundle_id, 1).await?;
        let mut session = sessions
            .pop()
            .ok_or_else(|| "Could not open an AFC session".to_owned())?;
        if lease_udid != udid {
            pool.return_transfer_sessions(&lease_udid, bundle_id, vec![session]);
            return Err("Device changed while opening the folder picker".to_owned());
        }
        match guard_device(&udid, async {
            session
                .sync_folder_exists(path)
                .await
                .map_err(|error| error.to_string())
        })
        .await
        {
            Ok(folders) => {
                pool.return_transfer_sessions(&udid, bundle_id, vec![session]);
                Ok(folders)
            }
            Err(GuardError::Operation(error)) => Err(error),
            Err(GuardError::DeviceLost) => {
                disconnected = true;
                notify_device_lost(pool, msg_tx);
                Err("Device disconnected while listing folders".to_owned())
            }
        }
    }
    .await;
    (result, disconnected)
}

pub(super) async fn validate_configured_root(
    configured_local_root: &std::path::Path,
    expected: &crate::sync::SyncComparison,
) -> Result<(), String> {
    let normalized = tokio::fs::canonicalize(configured_local_root).await;
    if !matches!(normalized.as_ref(), Ok(path) if path == &expected.local_root) {
        return Err("Local folder changed after comparison. Compare again.".to_owned());
    }
    Ok(())
}
