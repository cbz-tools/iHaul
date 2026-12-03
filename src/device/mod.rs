// idevice wrapper layer
// All idevice imports are confined to this module to limit
// the blast radius of library upgrades.

use futures::stream::{FuturesUnordered, StreamExt};
use idevice::IdeviceService;
use idevice::services::afc::{AfcClient, FileInfo};
use idevice::services::lockdown::LockdownClient;
use idevice::usbmuxd::{UsbmuxdAddr, UsbmuxdConnection, UsbmuxdDevice};
use std::collections::HashMap;

pub mod apps;
pub mod house_arrest;

use house_arrest::DocumentsSession;

pub struct DeviceInfo {
    pub device_kind: DeviceKind,
    #[allow(dead_code)]
    pub udid: String,
    pub device_name: String, // user-assigned device name (e.g. "John's iPhone")
    pub model_name: String,  // marketing name (e.g. "iPhone 14")
    pub storage_used: Option<u64>, // bytes used (None if unavailable)
    pub storage_total: Option<u64>, // total capacity in bytes
}

pub struct AppInfo {
    pub bundle_id: String,
    pub display_name: String,
    pub icon_png: Option<Vec<u8>>, // PNG bytes fetched from SpringBoard
}

pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub kind: Option<DeleteKind>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DeleteKind {
    File,
    Directory,
}

impl DeleteKind {
    fn from_afc(value: &str) -> Option<Self> {
        match value {
            "S_IFREG" => Some(Self::File),
            "S_IFDIR" => Some(Self::Directory),
            _ => None,
        }
    }
}

pub struct DeleteTarget {
    pub path: String,
    pub kind: Option<DeleteKind>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct DocumentsPoolKey {
    udid: String,
    bundle_id: String,
}

/// Idle Documents AFC sessions for one device/app container.
/// The background worker is the sole owner; every session is lent exclusively.
#[derive(Default)]
pub struct DocumentsPool {
    connected_udid: Option<String>,
    key: Option<DocumentsPoolKey>,
    idle: Vec<DocumentsSession>,
}

impl DocumentsPool {
    pub fn bind_device(&mut self, udid: String) {
        if self.connected_udid.as_ref() != Some(&udid) {
            self.clear();
            self.connected_udid = Some(udid);
        }
    }

    async fn connected_device(&self) -> Result<UsbmuxdDevice, String> {
        let expected = self
            .connected_udid
            .as_deref()
            .ok_or("No connected device")?;
        let (devices, _) = connect_first_device().await?;
        devices
            .into_iter()
            .find(|device| device.udid == expected)
            .ok_or_else(|| "Device disconnected".to_owned())
    }

    pub async fn prepare(&mut self, bundle_id: &str) -> Result<String, String> {
        let udid = self.connected_device().await?.udid;
        let key = DocumentsPoolKey {
            udid: udid.clone(),
            bundle_id: bundle_id.to_owned(),
        };
        if self.key.as_ref() != Some(&key) {
            self.clear();
            log::info!("AFC pool scope: device={udid}, app={bundle_id}");
            self.key = Some(key);
        }
        Ok(udid)
    }

    pub fn clear(&mut self) {
        if let Some(key) = self.key.take() {
            log::info!(
                "AFC pool discarded: device={}, app={}, idle={}",
                key.udid,
                key.bundle_id,
                self.idle.len()
            );
        }
        self.idle.clear();
    }

    fn active_udid(&self) -> Option<&str> {
        self.key.as_ref().map(|key| key.udid.as_str())
    }

    async fn open_session(&self, bundle_id: &str) -> Result<DocumentsSession, String> {
        let device = self.connected_device().await?;
        if self.active_udid() != Some(device.udid.as_str()) {
            return Err("device changed while opening AFC session".to_string());
        }
        let provider = device.to_provider(UsbmuxdAddr::default(), "ihaul");
        house_arrest::open_documents_session(&provider, &device.udid, bundle_id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn take_session(&mut self, bundle_id: &str) -> Result<DocumentsSession, String> {
        self.prepare(bundle_id).await?;
        if let Some(session) = self.idle.pop() {
            log::debug!(
                "AFC pool lease: reused idle session (idle={})",
                self.idle.len()
            );
            return Ok(session);
        }
        let session = self.open_session(bundle_id).await?;
        log::info!("AFC pool lease: opened session");
        Ok(session)
    }

    fn return_session(&mut self, session: DocumentsSession) {
        self.idle.push(session);
        log::debug!("AFC pool return: idle={}", self.idle.len());
    }

    pub async fn list_dir_with_metadata(
        &mut self,
        bundle_id: &str,
        path: &str,
        concurrency: usize,
    ) -> Result<(Vec<FileEntry>, HashMap<String, (u64, String)>), String> {
        let listing = self
            .list_entries(bundle_id, path, concurrency, false)
            .await?;
        let mut entries = Vec::with_capacity(listing.len());
        let mut metadata = HashMap::with_capacity(listing.len());
        for (name, info) in listing {
            let is_dir = info.as_ref().is_some_and(|info| info.st_ifmt == "S_IFDIR");
            let kind = info
                .as_ref()
                .and_then(|info| DeleteKind::from_afc(&info.st_ifmt));
            if let Some(info) = info {
                metadata.insert(
                    name.clone(),
                    (
                        info.size as u64,
                        info.modified.format("%Y/%m/%d %H:%M").to_string(),
                    ),
                );
            }
            entries.push(FileEntry { name, is_dir, kind });
        }
        Ok((entries, metadata))
    }

    pub async fn list_subdirectories(
        &mut self,
        bundle_id: &str,
        path: &str,
        concurrency: usize,
    ) -> Result<Vec<String>, String> {
        let listing = self
            .list_entries(bundle_id, path, concurrency, true)
            .await?;
        Ok(listing
            .into_iter()
            .filter(|(_, info)| info.as_ref().is_some_and(|info| info.st_ifmt == "S_IFDIR"))
            .map(|(name, _)| format!("{path}/{name}"))
            .collect())
    }

    async fn list_entries(
        &mut self,
        bundle_id: &str,
        path: &str,
        concurrency: usize,
        folders_only: bool,
    ) -> Result<Vec<(String, Option<FileInfo>)>, String> {
        let mut first = self.take_session(bundle_id).await?;
        let mut names = first
            .list_names(path)
            .await
            .map_err(|error| error.to_string())?;
        names.retain(|name| {
            name != "."
                && name != ".."
                && (!folders_only || crate::sync::is_safe_windows_component(name))
        });
        names.sort_unstable();

        let count = concurrency.clamp(1, 8).min(names.len());
        let mut idle = vec![first];
        for _ in 1..count {
            if let Some(session) = self.idle.pop() {
                idle.push(session);
            } else if let Ok(session) = self.open_session(bundle_id).await {
                idle.push(session);
            } else {
                break;
            }
        }

        let mut listing: Vec<_> = names.into_iter().map(|name| (name, None)).collect();
        let mut pending = 0..listing.len();
        let mut in_flight = FuturesUnordered::new();
        while let Some(session) = idle.pop() {
            let Some(index) = pending.next() else {
                idle.push(session);
                break;
            };
            in_flight.push(read_listing_entry(
                session,
                index,
                format!("{path}/{}", listing[index].0),
            ));
        }

        let mut error = None;
        loop {
            if let Some((index, session, result)) = in_flight.next().await {
                match result {
                    Ok(info) => {
                        listing[index].1 = Some(info);
                        if let Some(next) = pending.next() {
                            in_flight.push(read_listing_entry(
                                session,
                                next,
                                format!("{path}/{}", listing[next].0),
                            ));
                        } else {
                            idle.push(session);
                        }
                    }
                    Err(failure) if folders_only => {
                        error = Some(failure.to_string());
                        break;
                    }
                    Err(_) => {
                        // Keep the failed entry without metadata and drop the uncertain session.
                    }
                }
            } else if let Some(index) = pending.next() {
                // All leases failed. Try a fresh connection for the remaining entries.
                let Ok(session) = self.take_session(bundle_id).await else {
                    break;
                };
                in_flight.push(read_listing_entry(
                    session,
                    index,
                    format!("{path}/{}", listing[index].0),
                ));
            } else {
                break;
            }
        }
        // Dropping in-flight futures also drops their exclusive sessions.
        drop(in_flight);
        self.idle.extend(idle);
        match error {
            Some(error) => Err(error),
            None => Ok(listing),
        }
    }

    pub async fn make_dir(&mut self, bundle_id: &str, path: &str) -> Result<(), String> {
        let mut session = self.take_session(bundle_id).await?;
        let result = session.make_dir(path).await.map_err(|e| e.to_string());
        if result.is_ok() {
            self.return_session(session);
        }
        result
    }

    pub async fn delete_items(
        &mut self,
        bundle_id: &str,
        current_path: &str,
        targets: &[DeleteTarget],
        deleted: &mut usize,
    ) -> Result<(), String> {
        let mut session = self.take_session(bundle_id).await?;
        let result = session
            .delete_items(current_path, targets, deleted)
            .await
            .map_err(|e| e.to_string());
        if result.is_ok() {
            self.return_session(session);
        }
        result
    }

    pub async fn rename_file(
        &mut self,
        bundle_id: &str,
        old_abs: &str,
        new_abs: &str,
    ) -> Result<(), String> {
        let mut session = self.take_session(bundle_id).await?;
        let result = session
            .rename_file(old_abs, new_abs)
            .await
            .map_err(|e| e.to_string());
        if result.is_ok() {
            self.return_session(session);
        }
        result
    }

    pub async fn scan_export(
        &mut self,
        bundle_id: &str,
        ios_paths: &[String],
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<
        (
            Vec<house_arrest::DownloadTask>,
            Vec<std::path::PathBuf>,
            u64,
        ),
        String,
    > {
        let mut session = self.take_session(bundle_id).await?;
        let result = session
            .scan_for_download(ios_paths, cancel)
            .await
            .map_err(|e| e.to_string());
        if result.is_ok() {
            self.return_session(session);
        }
        result
    }

    pub async fn take_transfer_sessions(
        &mut self,
        bundle_id: &str,
        count: usize,
    ) -> Result<(String, Vec<DocumentsSession>), String> {
        let udid = self.prepare(bundle_id).await?;
        let count = count.clamp(1, 8);
        let mut sessions = Vec::with_capacity(count);
        while sessions.len() < count {
            if let Some(session) = self.idle.pop() {
                sessions.push(session);
            } else {
                match self.open_session(bundle_id).await {
                    Ok(session) => sessions.push(session),
                    Err(e) if sessions.is_empty() => return Err(e),
                    Err(e) => {
                        log::warn!("AFC pool transfer lease reduced: {e}");
                        break;
                    }
                }
            }
        }
        log::info!("AFC pool transfer lease: sessions={}", sessions.len());
        Ok((udid, sessions))
    }

    pub fn return_transfer_sessions(
        &mut self,
        udid: &str,
        bundle_id: &str,
        sessions: Vec<DocumentsSession>,
    ) {
        let expected = DocumentsPoolKey {
            udid: udid.to_owned(),
            bundle_id: bundle_id.to_owned(),
        };
        if self.key.as_ref() != Some(&expected) {
            return;
        }
        self.idle.extend(sessions);
        log::info!("AFC pool transfer return: idle={}", self.idle.len());
    }
}

async fn read_listing_entry(
    mut session: DocumentsSession,
    index: usize,
    path: String,
) -> (
    usize,
    DocumentsSession,
    Result<FileInfo, idevice::IdeviceError>,
) {
    let result = session.listing_metadata(&path).await;
    (index, session, result)
}

// ─── Internal helpers ─────────────────────────────────────────────────────────

async fn connect_first_device() -> Result<(Vec<UsbmuxdDevice>, usize), String> {
    let mut mux = UsbmuxdConnection::default()
        .await
        .map_err(|e| e.to_string())?;
    let devices: Vec<UsbmuxdDevice> = mux.get_devices().await.map_err(|e| e.to_string())?;
    if devices.is_empty() {
        return Err("no device found".to_string());
    }
    Ok((devices, 0))
}

#[derive(Clone, Copy, Debug, Default)]
pub enum DeviceKind {
    Iphone,
    Ipad,
    #[default]
    Other,
}

impl DeviceKind {
    fn from_product_type(value: &str) -> Self {
        if value.starts_with("iPhone") {
            Self::Iphone
        } else if value.starts_with("iPad") {
            Self::Ipad
        } else {
            Self::Other
        }
    }
}

/// Fetches DeviceName, ProductType, and disk capacity from lockdownd.
async fn fetch_device_info(
    provider: &impl idevice::provider::IdeviceProvider,
    udid: &str,
) -> DeviceInfo {
    let mut lock = match LockdownClient::connect(provider).await {
        Ok(c) => c,
        Err(e) => {
            log::warn!("lockdownd connect failed: {e}");
            return DeviceInfo {
                udid: udid.to_owned(),
                device_name: udid.to_owned(),
                model_name: String::new(),
                device_kind: DeviceKind::Other,
                storage_used: None,
                storage_total: None,
            };
        }
    };

    let str_val = |v: plist::Value| -> Option<String> {
        if let plist::Value::String(s) = v {
            Some(s)
        } else {
            None
        }
    };
    let device_name = lock
        .get_value(Some("DeviceName"), None)
        .await
        .ok()
        .and_then(str_val)
        .unwrap_or_else(|| udid.to_string());

    let product_type = lock
        .get_value(Some("ProductType"), None)
        .await
        .ok()
        .and_then(str_val)
        .unwrap_or_default();

    let (storage_used, storage_total) = match fetch_storage(provider).await {
        Ok((used, total)) => (Some(used), Some(total)),
        Err(error) => {
            log::warn!("AFC storage query failed: {error}");
            (None, None)
        }
    };
    DeviceInfo {
        udid: udid.to_owned(),
        device_name,
        model_name: product_type_to_name(&product_type),
        device_kind: DeviceKind::from_product_type(&product_type),
        storage_used,
        storage_total,
    }
}

async fn fetch_storage(
    provider: &impl idevice::provider::IdeviceProvider,
) -> Result<(u64, u64), String> {
    // Lockdown disk usage requires a session. Use the same AFC service as the initial scan.
    let mut afc = AfcClient::connect(provider)
        .await
        .map_err(|error| error.to_string())?;
    let info = afc
        .get_device_info()
        .await
        .map_err(|error| error.to_string())?;
    let total = info.total_bytes as u64;
    Ok((total.saturating_sub(info.free_bytes as u64), total))
}

pub async fn refresh_storage(udid: &str) -> Result<(u64, u64), String> {
    let (devices, _) = connect_first_device().await?;
    let device = devices
        .into_iter()
        .find(|device| device.udid == udid)
        .ok_or_else(|| "Device disconnected".to_owned())?;
    let provider = device.to_provider(UsbmuxdAddr::default(), "ihaul");
    fetch_storage(&provider).await
}

/// Converts a ProductType string (e.g. "iPhone14,7") to its marketing name.
/// Unknown models are returned as-is.
fn product_type_to_name(pt: &str) -> String {
    use std::{collections::HashMap, sync::LazyLock};

    static NAMES: LazyLock<Option<HashMap<String, String>>> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../assets/ios-device-identifiers.json")).ok()
    });

    if pt.is_empty() {
        return String::new();
    }
    NAMES
        .as_ref()
        .and_then(|names| names.get(pt))
        .map_or(pt, String::as_str)
        .to_owned()
}

/// Fetches app icons from SpringBoard in bulk and stores them in AppInfo.icon_png.
/// Connection failures and per-icon failures are logged and silently skipped.
async fn fetch_app_icons(provider: &impl idevice::provider::IdeviceProvider, apps: &mut [AppInfo]) {
    use idevice::services::springboardservices::SpringBoardServicesClient;
    let mut sb = match SpringBoardServicesClient::connect(provider).await {
        Ok(c) => c,
        Err(e) => {
            log::warn!("SpringBoard connect failed: {e}");
            return;
        }
    };
    for app in apps.iter_mut() {
        match sb.get_icon_pngdata(app.bundle_id.clone()).await {
            Ok(png) => {
                app.icon_png = Some(png);
            }
            Err(e) => {
                log::warn!("get_icon_pngdata({}) failed: {e}", app.bundle_id);
            }
        }
    }
}

// ─── Public API ───────────────────────────────────────────────────────────────

/// Checks for this exact device. Errors are intentionally distinct from a
/// confirmed absence so a usbmuxd hiccup is not treated as DeviceLost.
pub async fn is_device_connected(udid: &str) -> Result<bool, String> {
    let mut mux = UsbmuxdConnection::default()
        .await
        .map_err(|e| e.to_string())?;
    let devices: Vec<UsbmuxdDevice> = mux.get_devices().await.map_err(|e| e.to_string())?;
    Ok(devices.iter().any(|device| device.udid == udid))
}

/// Scans for a connected device and returns its file-sharing app list.
/// Returns Ok(None) if no device is connected.
pub async fn scan_and_list() -> Result<Option<(DeviceInfo, Vec<AppInfo>)>, String> {
    let mut mux = UsbmuxdConnection::default().await.map_err(|e| {
        let s = e.to_string();
        log::error!("usbmuxd connect failed: {s}");
        s
    })?;
    let devices: Vec<UsbmuxdDevice> = mux.get_devices().await.map_err(|e| {
        let s = e.to_string();
        log::error!("get_devices failed: {s}");
        s
    })?;

    if devices.is_empty() {
        return Ok(None);
    }

    let device = &devices[0];
    let provider = device.to_provider(UsbmuxdAddr::default(), "ihaul");

    let info = fetch_device_info(&provider, &device.udid).await;

    let mut app_list = apps::list_apps_info(&provider).await.map_err(|e| {
        let s = e.to_string();
        log::error!("list_apps failed: {s}");
        s
    })?;

    // fetch icons from SpringBoard (failures do not prevent the app list from being returned)
    fetch_app_icons(&provider, &mut app_list).await;

    Ok(Some((info, app_list)))
}
