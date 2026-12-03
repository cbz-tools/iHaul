use super::{DeviceMessage, MessageSender};
use crate::device;
use std::future::Future;

#[derive(Default)]
pub(super) struct Connection {
    pub(super) udid: Option<String>,
    pub(super) refresh_storage: bool,
    storage: Option<(u64, u64)>,
    last_check: Option<std::time::Instant>,
}

pub(super) enum PollOutcome {
    Connected(device::DeviceInfo, Vec<device::AppInfo>),
    Disconnected,
    Unchanged,
}

impl Connection {
    pub(super) async fn poll(&mut self, msg_tx: &MessageSender) -> PollOutcome {
        // connected: lightweight disconnect check (1 s interval)
        // disconnected: full scan for auto-connect (2 s interval)
        let interval = if self.udid.is_some() {
            std::time::Duration::from_secs(1)
        } else {
            std::time::Duration::from_secs(2)
        };
        let should_poll = self.last_check.is_none_or(|t| t.elapsed() >= interval);

        if should_poll {
            self.last_check = Some(std::time::Instant::now());
            if let Some(udid) = &self.udid {
                // lightweight check: usbmuxd only (no lockdownd/AFC)
                match device::is_device_connected(udid).await {
                    Ok(true) => {
                        if std::mem::take(&mut self.refresh_storage)
                            && let Ok(Ok((used, total))) = tokio::time::timeout(
                                std::time::Duration::from_secs(3),
                                device::refresh_storage(udid),
                            )
                            .await
                            && self.storage != Some((used, total))
                        {
                            self.storage = Some((used, total));
                            msg_tx
                                .send(DeviceMessage::StorageChanged { used, total })
                                .ok();
                        }
                    }
                    Ok(false) => {
                        self.udid = None;
                        log::info!("device disconnected (polling)");
                        return PollOutcome::Disconnected;
                    }
                    Err(e) => log::warn!("device monitor unavailable: {e}"),
                }
            } else {
                // full scan: lockdownd + app list
                match device::scan_and_list().await {
                    Ok(Some((info, apps))) => {
                        log::info!(
                            "auto-scan: device={}, apps={}",
                            info.device_name,
                            apps.len()
                        );
                        self.udid = Some(info.udid.clone());
                        self.storage = info.storage_used.zip(info.storage_total);
                        self.refresh_storage = false;
                        return PollOutcome::Connected(info, apps);
                    }
                    Ok(None) => {} // no device found, wait for next poll
                    Err(e) => log::warn!("auto-scan error: {e}"),
                }
            }
        } else {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        PollOutcome::Unchanged
    }
}

pub(super) enum GuardError {
    DeviceLost,
    Operation(String),
}

/// Runs one AFC operation while independently confirming that its device remains present.
/// A usbmuxd transport error is only logged; an empty matching-UDID result is DeviceLost.
pub(super) async fn guard_device<F, T>(udid: &str, operation: F) -> Result<T, GuardError>
where
    F: Future<Output = Result<T, String>>,
{
    let mut operation = std::pin::pin!(operation);
    let mut poll = tokio::time::interval(std::time::Duration::from_secs(1));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            result = &mut operation => match result {
                Ok(value) => return Ok(value),
                Err(error) => match device::is_device_connected(udid).await {
                    Ok(false) => return Err(GuardError::DeviceLost),
                    Ok(true) => return Err(GuardError::Operation(error)),
                    Err(e) => {
                        log::warn!("device monitor unavailable for {udid}: {e}");
                        return Err(GuardError::Operation(error));
                    }
                },
            },
            _ = poll.tick() => match device::is_device_connected(udid).await {
                Ok(true) => {}
                Ok(false) => return Err(GuardError::DeviceLost),
                Err(e) => log::warn!("device monitor unavailable for {udid}: {e}"),
            }
        }
    }
}
