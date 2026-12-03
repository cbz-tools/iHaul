use crate::device;
use std::sync::mpsc;

mod browser_ops;
mod connection;
mod manual_transfer;
mod protocol;
mod sync_ops;
mod transfer_runner;

use browser_ops::{ChangeOutcome, delete_files, make_dir, refresh_file_list, rename_file};
use connection::{Connection, PollOutcome};
use manual_transfer::{export_files, upload_files};
pub use protocol::*;
use sync_ops::{
    check_sync_folder, compare_sync_folders, list_sync_folders, run_sync_transfer,
    validate_configured_root,
};

#[derive(Clone)]
struct MessageSender {
    sink: tokio::sync::mpsc::UnboundedSender<WorkerEvent>,
    generation: u64,
    request: Option<RequestId>,
}

impl MessageSender {
    fn send(&self, message: DeviceMessage) -> Result<(), ()> {
        self.sink
            .send(WorkerEvent {
                generation: self.generation,
                request: self.request,
                message,
            })
            .map_err(|_| ())
    }

    fn for_request(&self, request: RequestId) -> Self {
        Self {
            request: Some(request),
            ..self.clone()
        }
    }
}

pub fn spawn() -> (
    mpsc::Sender<CommandRequest>,
    tokio::sync::mpsc::UnboundedReceiver<WorkerEvent>,
) {
    let (commands, receiver) = mpsc::channel();
    let (sink, events) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        runtime.block_on(background_loop(
            receiver,
            MessageSender {
                sink,
                generation: 0,
                request: None,
            },
        ));
    });
    (commands, events)
}

struct CommandCompletion(MessageSender);

impl Drop for CommandCompletion {
    fn drop(&mut self) {
        self.0.send(DeviceMessage::CommandFinished).ok();
    }
}

fn notify_device_lost(pool: &mut device::DocumentsPool, msg_tx: &MessageSender) {
    log::info!("device disconnected during AFC operation");
    clear_disconnected_device(pool, msg_tx);
}

fn clear_disconnected_device(pool: &mut device::DocumentsPool, msg_tx: &MessageSender) {
    clear_disconnected_device_with_progress(pool, msg_tx, None);
}

fn clear_disconnected_device_with_progress(
    pool: &mut device::DocumentsPool,
    msg_tx: &MessageSender,
    delete_progress: Option<DeleteProgress>,
) {
    pool.clear();
    msg_tx
        .send(DeviceMessage::DeviceDisconnected { delete_progress })
        .ok();
}

async fn background_loop(cmd_rx: mpsc::Receiver<CommandRequest>, mut msg_tx: MessageSender) {
    let mut connection = Connection::default();
    let mut documents_pool = device::DocumentsPool::default();

    'worker: loop {
        let request = match cmd_rx.try_recv() {
            Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => {
                match connection.poll(&msg_tx).await {
                    PollOutcome::Connected(info, apps) => {
                        documents_pool.bind_device(info.udid.clone());
                        msg_tx.generation += 1;
                        msg_tx
                            .send(DeviceMessage::ScanResult(Ok(Some((info, apps)))))
                            .ok();
                    }
                    PollOutcome::Disconnected => {
                        clear_disconnected_device(&mut documents_pool, &msg_tx)
                    }
                    PollOutcome::Unchanged => {}
                }
                continue;
            }
            Ok(request) => request,
        };
        if connection.udid.is_none() || request.id.generation != msg_tx.generation {
            continue;
        }
        let msg_tx = msg_tx.for_request(request.id);
        let _completion = CommandCompletion(msg_tx.clone());
        connection.refresh_storage |= match &request.command {
            DeviceCommand::UploadFiles { .. }
            | DeviceCommand::DeleteFiles { .. }
            | DeviceCommand::MkDir { .. } => true,
            DeviceCommand::StartSync { expected, .. } => {
                expected.direction == crate::sync::SyncDirection::Upload
            }
            _ => false,
        };
        let listing_concurrency = request.listing_concurrency;
        match request.command {
            DeviceCommand::SelectApp { bundle_id, path } => {
                log::info!("app selected: {bundle_id}, path={path}");
                if refresh_file_list(
                    &mut documents_pool,
                    &bundle_id,
                    &path,
                    listing_concurrency,
                    &msg_tx,
                )
                .await
                {
                    connection.udid = None;
                    notify_device_lost(&mut documents_pool, &msg_tx);
                }
            }

            DeviceCommand::NavigateTo { bundle_id, path } => {
                log::info!("navigate: {path}");
                if refresh_file_list(
                    &mut documents_pool,
                    &bundle_id,
                    &path,
                    listing_concurrency,
                    &msg_tx,
                )
                .await
                {
                    connection.udid = None;
                    notify_device_lost(&mut documents_pool, &msg_tx);
                }
            }

            DeviceCommand::ListSyncFolders {
                bundle_id,
                path,
                cancel,
            } => {
                let Some(udid) = connection.udid.as_deref() else {
                    continue;
                };
                if list_sync_folders(
                    &mut documents_pool,
                    udid,
                    &bundle_id,
                    &path,
                    listing_concurrency,
                    &cancel,
                    &msg_tx,
                )
                .await
                {
                    connection.udid = None;
                    notify_device_lost(&mut documents_pool, &msg_tx);
                }
            }

            DeviceCommand::CheckSyncFolder { bundle_id, path } => {
                let (result, disconnected) =
                    check_sync_folder(&mut documents_pool, &bundle_id, &path, &msg_tx).await;
                if disconnected {
                    connection.udid = None;
                }
                msg_tx.send(DeviceMessage::SyncFolderChecked(result)).ok();
            }

            DeviceCommand::CompareSync {
                udid,
                bundle_id,
                local_root,
                ios_root,
                direction,
                cancel,
            } => {
                let result = compare_sync_folders(
                    &mut documents_pool,
                    &udid,
                    &bundle_id,
                    &local_root,
                    &ios_root,
                    direction,
                    cancel,
                    &msg_tx,
                )
                .await;
                msg_tx.send(DeviceMessage::SyncComparison(result)).ok();
            }

            DeviceCommand::StartSync {
                expected,
                configured_local_root,
                current_udid,
                current_bundle_id,
                cancel,
                concurrency,
                refresh_path,
            } => {
                if let Err(error) =
                    validate_configured_root(&configured_local_root, &expected).await
                {
                    msg_tx.send(DeviceMessage::SyncFinished(Err(error))).ok();
                    continue 'worker;
                }
                let result = run_sync_transfer(
                    &mut documents_pool,
                    &expected,
                    &current_udid,
                    &current_bundle_id,
                    cancel,
                    concurrency,
                    &msg_tx,
                )
                .await;
                if refresh_file_list(
                    &mut documents_pool,
                    &current_bundle_id,
                    &refresh_path,
                    listing_concurrency,
                    &msg_tx,
                )
                .await
                {
                    connection.udid = None;
                    notify_device_lost(&mut documents_pool, &msg_tx);
                }
                msg_tx.send(DeviceMessage::SyncFinished(result)).ok();
            }

            DeviceCommand::UploadFiles {
                bundle_id,
                current_path,
                paths,
                cancel,
                concurrency,
            } => {
                let should_refresh = upload_files(
                    &mut documents_pool,
                    &bundle_id,
                    &current_path,
                    paths,
                    cancel,
                    concurrency,
                    &msg_tx,
                    |pool| {
                        connection.udid = None;
                        notify_device_lost(pool, &msg_tx);
                    },
                )
                .await;
                if should_refresh
                    && refresh_file_list(
                        &mut documents_pool,
                        &bundle_id,
                        &current_path,
                        listing_concurrency,
                        &msg_tx,
                    )
                    .await
                {
                    connection.udid = None;
                    notify_device_lost(&mut documents_pool, &msg_tx);
                }
            }

            DeviceCommand::DeleteFiles {
                bundle_id,
                current_path,
                targets,
            } => {
                match delete_files(
                    &mut documents_pool,
                    &bundle_id,
                    &current_path,
                    &targets,
                    &msg_tx,
                )
                .await
                {
                    ChangeOutcome::Refresh => {}
                    ChangeOutcome::Aborted => continue 'worker,
                    ChangeOutcome::DeviceLost(delete_progress) => {
                        connection.udid = None;
                        clear_disconnected_device_with_progress(
                            &mut documents_pool,
                            &msg_tx,
                            delete_progress,
                        );
                        continue 'worker;
                    }
                }
                if refresh_file_list(
                    &mut documents_pool,
                    &bundle_id,
                    &current_path,
                    listing_concurrency,
                    &msg_tx,
                )
                .await
                {
                    connection.udid = None;
                    notify_device_lost(&mut documents_pool, &msg_tx);
                }
            }

            DeviceCommand::MkDir {
                bundle_id,
                current_path,
                new_path,
            } => {
                match make_dir(&mut documents_pool, &bundle_id, &new_path, &msg_tx).await {
                    ChangeOutcome::Refresh => {}
                    ChangeOutcome::Aborted => continue 'worker,
                    ChangeOutcome::DeviceLost(_) => {
                        connection.udid = None;
                        notify_device_lost(&mut documents_pool, &msg_tx);
                        continue 'worker;
                    }
                }
                if refresh_file_list(
                    &mut documents_pool,
                    &bundle_id,
                    &current_path,
                    listing_concurrency,
                    &msg_tx,
                )
                .await
                {
                    connection.udid = None;
                    notify_device_lost(&mut documents_pool, &msg_tx);
                }
            }

            DeviceCommand::RenameFile {
                bundle_id,
                current_path,
                old_abs,
                new_abs,
            } => {
                match rename_file(&mut documents_pool, &bundle_id, &old_abs, &new_abs, &msg_tx)
                    .await
                {
                    ChangeOutcome::Refresh => {}
                    ChangeOutcome::Aborted => continue 'worker,
                    ChangeOutcome::DeviceLost(_) => {
                        connection.udid = None;
                        notify_device_lost(&mut documents_pool, &msg_tx);
                        continue 'worker;
                    }
                }
                if refresh_file_list(
                    &mut documents_pool,
                    &bundle_id,
                    &current_path,
                    listing_concurrency,
                    &msg_tx,
                )
                .await
                {
                    connection.udid = None;
                    notify_device_lost(&mut documents_pool, &msg_tx);
                }
            }

            DeviceCommand::ExportFiles {
                bundle_id,
                ios_paths,
                dest_dir,
                cancel,
                concurrency,
            } => {
                export_files(
                    &mut documents_pool,
                    bundle_id,
                    ios_paths,
                    dest_dir,
                    cancel,
                    concurrency,
                    &msg_tx,
                    |pool| {
                        connection.udid = None;
                        notify_device_lost(pool, &msg_tx);
                    },
                )
                .await;
            }
        }
    }
}
