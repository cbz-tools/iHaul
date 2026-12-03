use super::connection::{GuardError, guard_device};
use super::{DeleteProgress, DeviceMessage, MessageSender};
use crate::device::{self, DeleteTarget};

pub(super) enum ChangeOutcome {
    Refresh,
    Aborted,
    DeviceLost(Option<DeleteProgress>),
}

/// Fetches a directory listing with metadata through the Documents AFC pool.
pub(super) async fn refresh_file_list(
    pool: &mut device::DocumentsPool,
    bundle_id: &str,
    current_path: &str,
    concurrency: usize,
    msg_tx: &MessageSender,
) -> bool {
    msg_tx.send(DeviceMessage::FileListLoading).ok();
    let udid = match pool.prepare(bundle_id).await {
        Ok(udid) => udid,
        Err(e) => {
            msg_tx.send(DeviceMessage::FileList(Err(e))).ok();
            return false;
        }
    };
    match guard_device(
        &udid,
        pool.list_dir_with_metadata(bundle_id, current_path, concurrency),
    )
    .await
    {
        Err(GuardError::DeviceLost) => true,
        Err(GuardError::Operation(e)) => {
            msg_tx.send(DeviceMessage::FileList(Err(e))).ok();
            false
        }
        Ok((entries, info)) => {
            msg_tx
                .send(DeviceMessage::FileList(Ok((entries, info))))
                .ok();
            false
        }
    }
}

pub(super) async fn delete_files(
    pool: &mut device::DocumentsPool,
    bundle_id: &str,
    current_path: &str,
    targets: &[DeleteTarget],
    msg_tx: &MessageSender,
) -> ChangeOutcome {
    let total = targets.len();
    log::info!("delete started: files={total}");
    for target in targets {
        log::info!("delete: {}", target.path);
    }
    let udid = match pool.prepare(bundle_id).await {
        Ok(udid) => udid,
        Err(e) => {
            msg_tx
                .send(DeviceMessage::OperationError(format!(
                    "Deleted 0; failed or not run: {total}. {e}"
                )))
                .ok();
            return ChangeOutcome::Aborted;
        }
    };
    let mut deleted = 0;
    let result = guard_device(
        &udid,
        pool.delete_items(bundle_id, current_path, targets, &mut deleted),
    )
    .await;
    let remaining = total - deleted;
    match result {
        Ok(()) => {
            log::info!("delete completed");
            msg_tx.send(DeviceMessage::DeleteCompleted(deleted)).ok();
        }
        Err(GuardError::Operation(e)) => {
            let message = format!("Deleted {deleted}; failed or not run: {remaining}. {e}");
            log::error!("delete failed: {message}");
            msg_tx.send(DeviceMessage::OperationError(message)).ok();
        }
        Err(GuardError::DeviceLost) => {
            log::warn!(
                "device disconnected during deletion: confirmed={deleted}, remaining={remaining}"
            );
            return ChangeOutcome::DeviceLost(Some(DeleteProgress {
                confirmed: deleted,
                remaining,
            }));
        }
    }
    ChangeOutcome::Refresh
}

pub(super) async fn make_dir(
    pool: &mut device::DocumentsPool,
    bundle_id: &str,
    new_path: &str,
    msg_tx: &MessageSender,
) -> ChangeOutcome {
    log::info!("mkdir: {new_path}");
    let udid = match pool.prepare(bundle_id).await {
        Ok(udid) => udid,
        Err(e) => {
            msg_tx.send(DeviceMessage::OperationError(e)).ok();
            return ChangeOutcome::Aborted;
        }
    };
    match guard_device(&udid, pool.make_dir(bundle_id, new_path)).await {
        Ok(()) => {}
        Err(GuardError::Operation(e)) => {
            log::error!("mkdir failed: {e}");
            msg_tx.send(DeviceMessage::OperationError(e)).ok();
        }
        Err(GuardError::DeviceLost) => {
            return ChangeOutcome::DeviceLost(None);
        }
    }
    ChangeOutcome::Refresh
}

pub(super) async fn rename_file(
    pool: &mut device::DocumentsPool,
    bundle_id: &str,
    old_abs: &str,
    new_abs: &str,
    msg_tx: &MessageSender,
) -> ChangeOutcome {
    log::info!("rename: {old_abs} -> {new_abs}");
    let udid = match pool.prepare(bundle_id).await {
        Ok(udid) => udid,
        Err(e) => {
            msg_tx.send(DeviceMessage::OperationError(e)).ok();
            return ChangeOutcome::Aborted;
        }
    };
    match guard_device(&udid, pool.rename_file(bundle_id, old_abs, new_abs)).await {
        Ok(()) => {}
        Err(GuardError::Operation(e)) => {
            log::error!("rename failed: {e}");
            msg_tx.send(DeviceMessage::OperationError(e)).ok();
        }
        Err(GuardError::DeviceLost) => {
            return ChangeOutcome::DeviceLost(None);
        }
    }
    ChangeOutcome::Refresh
}
