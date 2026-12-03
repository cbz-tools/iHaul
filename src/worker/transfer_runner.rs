use super::{DeviceMessage, MessageSender};
use crate::device;
use std::collections::VecDeque;
use std::future::Future;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::Mutex;

static NEXT_TRANSFER_ID: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_transfer_id() -> u64 {
    NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed)
}

pub(super) enum TransferTaskOutcome {
    Success,
    Cancelled,
    FailureContinue,
    Failed,
}

pub(super) type TransferTaskHandler<T> = Arc<
    dyn for<'a> Fn(
            &'a mut device::house_arrest::DocumentsSession,
            u64,
            T,
        ) -> std::pin::Pin<Box<dyn Future<Output = TransferTaskOutcome> + 'a>>
        + Send
        + Sync,
>;

/// Shared parallel task runner for uploads, exports, and sync transfers.
pub(super) async fn run_transfer_workers<T: Send + 'static>(
    udid: &str,
    sessions: Vec<device::house_arrest::DocumentsSession>,
    task_queue: Arc<Mutex<VecDeque<(u64, T)>>>,
    handler: TransferTaskHandler<T>,
) -> Vec<(Option<device::house_arrest::DocumentsSession>, usize, usize)> {
    futures::future::join_all(sessions.into_iter().map(|mut session| {
        let task_queue = task_queue.clone();
        let handler = handler.clone();
        async move {
            let mut succeeded = 0usize;
            let mut failed = 0usize;
            loop {
                // Await every started task, including blocking local replacement.
                if matches!(device::is_device_connected(udid).await, Ok(false)) {
                    return (None, succeeded, failed);
                }
                let Some((id, task)) = task_queue.lock().await.pop_front() else {
                    return (Some(session), succeeded, failed);
                };
                match handler(&mut session, id, task).await {
                    TransferTaskOutcome::Success => succeeded += 1,
                    TransferTaskOutcome::Cancelled => failed += 1,
                    TransferTaskOutcome::FailureContinue => failed += 1,
                    TransferTaskOutcome::Failed => {
                        failed += 1;
                        return (None, succeeded, failed);
                    }
                }
            }
        }
    }))
    .await
}

pub(super) struct TransferTerminalGuard {
    tx: MessageSender,
    id: u64,
    filename: String,
    upload: bool,
    finished: bool,
}

impl TransferTerminalGuard {
    pub(super) fn new(tx: MessageSender, id: u64, filename: String, upload: bool) -> Self {
        Self {
            tx,
            id,
            filename,
            upload,
            finished: false,
        }
    }

    pub(super) fn done(&mut self) {
        if self.finished {
            return;
        }
        let message = if self.upload {
            DeviceMessage::UploadDone {
                id: self.id,
                filename: self.filename.clone(),
            }
        } else {
            DeviceMessage::DownloadDone {
                id: self.id,
                filename: self.filename.clone(),
            }
        };
        self.tx.send(message).ok();
        self.finished = true;
    }

    pub(super) fn failed(&mut self, error: impl Into<String>) {
        if self.finished {
            return;
        }
        let error = error.into();
        let message = if self.upload {
            DeviceMessage::UploadFailed {
                id: self.id,
                filename: self.filename.clone(),
                error,
            }
        } else {
            DeviceMessage::DownloadFailed {
                id: self.id,
                filename: self.filename.clone(),
                error,
            }
        };
        self.tx.send(message).ok();
        self.finished = true;
    }
}

impl Drop for TransferTerminalGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.failed("Transfer interrupted before completion");
        }
    }
}
