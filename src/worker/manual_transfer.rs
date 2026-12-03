use super::connection::{GuardError, guard_device};
use super::transfer_runner::{
    TransferTaskHandler, TransferTaskOutcome, TransferTerminalGuard, next_transfer_id,
    run_transfer_workers,
};
use super::{DeviceMessage, MessageSender};
use crate::device;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::Mutex;
use unicode_normalization::UnicodeNormalization;

type UploadTask = (PathBuf, String);

fn collect_upload_tasks(
    paths: &[std::path::PathBuf],
    ios_base: &str,
) -> Result<(Vec<UploadTask>, Vec<String>), String> {
    let mut file_tasks: Vec<UploadTask> = Vec::new();
    let mut ios_dirs: Vec<String> = Vec::new();

    for path in paths {
        let metadata = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if metadata.file_type().is_symlink() || crate::sync::is_reparse_point(&metadata) {
            return Err(format!(
                "Symbolic links and reparse points cannot be uploaded: {}",
                path.display()
            ));
        }
        if metadata.is_dir() {
            let folder_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| format!("Invalid folder name: {}", path.display()))?;
            if !crate::sync::is_safe_windows_component(folder_name) {
                return Err(format!(
                    "Folder name cannot be represented on iOS: {folder_name}"
                ));
            }
            let ios_top = format!("{ios_base}/{folder_name}");
            ios_dirs.push(ios_top.clone());
            let cancel = AtomicBool::new(false);
            let tree = crate::sync::scan_local_tree(path, &cancel, |_| {})?;
            for (relative, entry) in tree {
                match entry.kind {
                    crate::sync::EntryKind::Directory => {
                        ios_dirs.push(format!("{ios_top}/{relative}"))
                    }
                    crate::sync::EntryKind::File => {
                        let source = entry
                            .local_path
                            .ok_or_else(|| format!("Missing local file path: {relative}"))?;
                        let parent = std::path::Path::new(&relative)
                            .parent()
                            .unwrap_or_else(|| std::path::Path::new(""));
                        let parent = parent.to_string_lossy().replace('\\', "/");
                        let dest = if parent.is_empty() {
                            ios_top.clone()
                        } else {
                            format!("{ios_top}/{parent}")
                        };
                        file_tasks.push((source, dest));
                    }
                    crate::sync::EntryKind::Error => {
                        return Err(format!(
                            "Cannot upload folder {}: {}",
                            path.display(),
                            entry
                                .error
                                .unwrap_or_else(|| "folder scan failed".to_owned())
                        ));
                    }
                }
            }
        } else if metadata.is_file() {
            let filename = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| format!("Invalid file name: {}", path.display()))?;
            if !crate::sync::is_safe_windows_component(filename) {
                return Err(format!(
                    "File name cannot be represented safely on iOS: {filename}"
                ));
            }
            file_tasks.push((path.clone(), ios_base.to_string()));
        } else {
            return Err(format!("Unsupported filesystem object: {}", path.display()));
        }
    }

    let mut destinations = HashMap::new();
    for dest in ios_dirs
        .iter()
        .cloned()
        .chain(file_tasks.iter().map(|(source, dir)| {
            format!(
                "{dir}/{}",
                source.file_name().unwrap_or_default().to_string_lossy()
            )
        }))
    {
        let key: String = dest.nfc().collect();
        if let Some(previous) = destinations.insert(key, dest.clone()) {
            return Err(format!(
                "Upload destination collision: {previous} and {dest}"
            ));
        }
    }

    // Shallowest dirs first so parents exist before children are created
    ios_dirs.sort_by_key(|d| d.bytes().filter(|&b| b == b'/').count());
    Ok((file_tasks, ios_dirs))
}

async fn fail_pending_uploads(
    queue: &Arc<Mutex<VecDeque<(u64, UploadTask)>>>,
    tx: &MessageSender,
    error: &str,
) {
    let remaining = std::mem::take(&mut *queue.lock().await);
    for (id, (path, _)) in remaining {
        let filename = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        tx.send(DeviceMessage::UploadFailed {
            id,
            filename,
            error: format!("Not started: {error}"),
        })
        .ok();
    }
}

async fn fail_pending_downloads(
    queue: &Arc<Mutex<VecDeque<(u64, device::house_arrest::DownloadTask)>>>,
    tx: &MessageSender,
    error: &str,
) {
    let remaining = std::mem::take(&mut *queue.lock().await);
    for (id, task) in remaining {
        let filename = task.local_rel.to_string_lossy().replace('\\', "/");
        tx.send(DeviceMessage::DownloadFailed {
            id,
            filename,
            error: format!("Not started: {error}"),
        })
        .ok();
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn upload_files(
    documents_pool: &mut device::DocumentsPool,
    bundle_id: &str,
    current_path: &str,
    paths: Vec<PathBuf>,
    cancel: Arc<AtomicBool>,
    concurrency: usize,
    msg_tx: &MessageSender,
    on_disconnect: impl FnOnce(&mut device::DocumentsPool),
) -> bool {
    let (file_tasks, ios_dirs) = match collect_upload_tasks(&paths, current_path) {
        Ok((tasks, dirs)) => (
            tasks
                .into_iter()
                .map(|(path, dir)| (next_transfer_id(), path, dir))
                .collect::<Vec<_>>(),
            dirs,
        ),
        Err(error) => {
            msg_tx.send(DeviceMessage::OperationError(error)).ok();
            return false;
        }
    };
    log::info!(
        "upload started: files={}, dirs={}, concurrency={concurrency}",
        file_tasks.len(),
        ios_dirs.len()
    );

    // Directory creation is a regular pooled operation. It uses one lease
    // sequentially, before the transfer takes its parallel leases.
    for ios_dir in &ios_dirs {
        let udid = match documents_pool.prepare(bundle_id).await {
            Ok(udid) => udid,
            Err(e) => {
                log::warn!("mkdir {ios_dir}: {e}");
                continue;
            }
        };
        match guard_device(&udid, documents_pool.make_dir(bundle_id, ios_dir)).await {
            Ok(()) => {}
            Err(GuardError::Operation(e)) => log::warn!("mkdir {ios_dir}: {e}"),
            Err(GuardError::DeviceLost) => {
                on_disconnect(documents_pool);
                return false;
            }
        }
    }

    let (udid, sessions) = match documents_pool
        .take_transfer_sessions(bundle_id, concurrency)
        .await
    {
        Ok(leases) => leases,
        Err(e) => {
            log::error!("upload AFC lease failed: {e}");
            msg_tx.send(DeviceMessage::OperationError(e)).ok();
            return false;
        }
    };

    for (id, path, _) in &file_tasks {
        let filename = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let bytes_total = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        msg_tx
            .send(DeviceMessage::UploadQueued {
                id: *id,
                filename,
                bytes_total,
            })
            .ok();
    }

    let tasks = Arc::new(Mutex::new(VecDeque::from(
        file_tasks
            .into_iter()
            .map(|(id, path, dir)| (id, (path, dir)))
            .collect::<Vec<_>>(),
    )));
    let handler: TransferTaskHandler<UploadTask> = {
        let tx = msg_tx.clone();
        let cancel = cancel.clone();
        Arc::new(move |session, id, (path, ios_dest_dir)| {
            let tx = tx.clone();
            let cancel = cancel.clone();
            Box::pin(async move {
                let filename = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let mut terminal =
                    TransferTerminalGuard::new(tx.clone(), id, filename.clone(), true);
                if cancel.load(Ordering::Relaxed) {
                    terminal.failed("cancelled");
                    return TransferTaskOutcome::Cancelled;
                }

                tx.send(DeviceMessage::UploadStarted {
                    id,
                    filename: filename.clone(),
                })
                .ok();
                let tx_progress = tx.clone();
                let result = session
                    .upload_file_with_progress(
                        &path,
                        &ios_dest_dir,
                        &filename,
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
                    .map_err(|e| e.to_string());
                match result {
                    Ok(()) => {
                        log::info!("upload done: {filename}");
                        terminal.done();
                        TransferTaskOutcome::Success
                    }
                    Err(error) if error == "cancelled" => {
                        terminal.failed(error);
                        TransferTaskOutcome::Cancelled
                    }
                    Err(error) => {
                        log::error!("upload failed: file={filename}, error={error}");
                        terminal.failed(error);
                        TransferTaskOutcome::Failed
                    }
                }
            })
        })
    };
    let results = run_transfer_workers(&udid, sessions, tasks.clone(), handler).await;
    if results.iter().any(|(session, _, _)| session.is_none())
        && matches!(device::is_device_connected(&udid).await, Ok(false))
    {
        on_disconnect(documents_pool);
        fail_pending_uploads(&tasks, msg_tx, "Device disconnected during upload").await;
        return false;
    }
    let healthy_sessions: Vec<_> = results
        .into_iter()
        .filter_map(|(session, _, _)| session)
        .collect();
    documents_pool.return_transfer_sessions(&udid, bundle_id, healthy_sessions);
    let remaining = std::mem::take(&mut *tasks.lock().await);
    for (id, (path, _)) in remaining {
        let filename = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        msg_tx
            .send(DeviceMessage::UploadFailed {
                id,
                filename,
                error: "Not started: AFC session unavailable".to_string(),
            })
            .ok();
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn export_files(
    documents_pool: &mut device::DocumentsPool,
    bundle_id: String,
    ios_paths: Vec<String>,
    dest_dir: PathBuf,
    cancel: Arc<AtomicBool>,
    concurrency: usize,
    msg_tx: &MessageSender,
    on_disconnect: impl FnOnce(&mut device::DocumentsPool),
) {
    log::info!("export: scanning {} selected items", ios_paths.len());

    let dest_dir = match tokio::fs::canonicalize(&dest_dir).await {
        Ok(path) => path,
        Err(error) => {
            msg_tx
                .send(DeviceMessage::OperationError(format!(
                    "Cannot open export folder: {error}"
                )))
                .ok();
            return;
        }
    };

    // Phase 1: recursive scan uses one ordinary Documents pool lease.
    let udid = match documents_pool.prepare(&bundle_id).await {
        Ok(udid) => udid,
        Err(e) => {
            msg_tx.send(DeviceMessage::OperationError(e)).ok();
            return;
        }
    };
    let (tasks, directories, _total) = match guard_device(
        &udid,
        documents_pool.scan_export(&bundle_id, &ios_paths, &cancel),
    )
    .await
    {
        Ok(result) => result,
        Err(GuardError::Operation(e)) => {
            log::error!("export scan failed: {e}");
            msg_tx.send(DeviceMessage::OperationError(e)).ok();
            return;
        }
        Err(GuardError::DeviceLost) => {
            on_disconnect(documents_pool);
            return;
        }
    };

    for directory in directories {
        let relative = directory.to_string_lossy().replace('\\', "/");
        if let Err(error) = crate::sync::create_local_directory(&dest_dir, &relative) {
            msg_tx
                .send(DeviceMessage::OperationError(format!(
                    "Cannot create export folder {relative}: {error}"
                )))
                .ok();
            return;
        }
    }
    let tasks: Vec<_> = tasks
        .into_iter()
        .map(|task| (next_transfer_id(), task))
        .collect();

    log::info!("export: {} files to download", tasks.len());

    let (transfer_udid, sessions) = match documents_pool
        .take_transfer_sessions(&bundle_id, concurrency)
        .await
    {
        Ok(leases) => leases,
        Err(e) => {
            log::error!("export AFC lease failed: {e}");
            msg_tx.send(DeviceMessage::OperationError(e)).ok();
            return;
        }
    };

    for (id, task) in &tasks {
        let display = task.local_rel.to_string_lossy().replace('\\', "/");
        msg_tx
            .send(DeviceMessage::DownloadQueued {
                id: *id,
                filename: display,
                bytes_total: task.size,
            })
            .ok();
    }

    // Phase 2: each lane owns one exclusive Documents AFC session.
    let tasks = Arc::new(Mutex::new(VecDeque::from(tasks)));
    let handler: TransferTaskHandler<device::house_arrest::DownloadTask> = {
        let tx = msg_tx.clone();
        let cancel = cancel.clone();
        let dest_dir = dest_dir.clone();
        Arc::new(move |session, id, task| {
            let tx = tx.clone();
            let cancel = cancel.clone();
            let dest_dir = dest_dir.clone();
            Box::pin(async move {
                let display = task.local_rel.to_string_lossy().replace('\\', "/");
                let mut terminal =
                    TransferTerminalGuard::new(tx.clone(), id, display.clone(), false);
                if cancel.load(Ordering::Relaxed) {
                    terminal.failed("cancelled");
                    return TransferTaskOutcome::Cancelled;
                }

                let local_dest = dest_dir.join(&task.local_rel);
                if let Err(error) =
                    device::house_arrest::ensure_safe_local_parents(&dest_dir, &local_dest).await
                {
                    terminal.failed(error.to_string());
                    return TransferTaskOutcome::FailureContinue;
                }

                tx.send(DeviceMessage::DownloadStarted {
                    id,
                    filename: display.clone(),
                })
                .ok();
                let (ios_dir, ios_filename) = task
                    .ios_abs
                    .rsplit_once('/')
                    .unwrap_or(("", task.ios_abs.as_str()));
                let tx_progress = tx.clone();
                let result = session
                    .download_file_with_progress(
                        ios_dir,
                        ios_filename,
                        &local_dest,
                        cancel,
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
                    .map_err(|e| e.to_string());
                match result {
                    Ok(()) => {
                        log::info!("export done: {display}");
                        terminal.done();
                        TransferTaskOutcome::Success
                    }
                    Err(error) if error == "cancelled" => {
                        terminal.failed(error);
                        TransferTaskOutcome::Cancelled
                    }
                    Err(error) => {
                        log::error!("export failed: file={display}, error={error}");
                        terminal.failed(error);
                        TransferTaskOutcome::Failed
                    }
                }
            })
        })
    };

    let results = run_transfer_workers(&transfer_udid, sessions, tasks.clone(), handler).await;
    if results.iter().any(|(session, _, _)| session.is_none())
        && matches!(device::is_device_connected(&transfer_udid).await, Ok(false))
    {
        on_disconnect(documents_pool);
        fail_pending_downloads(&tasks, msg_tx, "Device disconnected during export").await;
        return;
    }
    let healthy_sessions: Vec<_> = results
        .into_iter()
        .filter_map(|(session, _, _)| session)
        .collect();
    documents_pool.return_transfer_sessions(&transfer_udid, &bundle_id, healthy_sessions);
    let remaining = std::mem::take(&mut *tasks.lock().await);
    for (id, task) in remaining {
        let filename = task.local_rel.to_string_lossy().replace('\\', "/");
        msg_tx
            .send(DeviceMessage::DownloadFailed {
                id,
                filename,
                error: "Not started: AFC session unavailable".to_string(),
            })
            .ok();
    }
    log::info!("export finished");
}
