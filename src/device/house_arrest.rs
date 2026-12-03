// App Documents container operations via house_arrest + AFC.

use super::{DeleteKind, DeleteTarget};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use idevice::{
    IdeviceService,
    afc::{
        AfcClient,
        errors::AfcError,
        opcode::{AfcFopenMode, AfcOpcode},
    },
    house_arrest::HouseArrestClient,
    provider::IdeviceProvider,
};

static SYNC_TEMP_ID: AtomicU64 = AtomicU64::new(1);

const EMPTY_SHA1: [u8; 20] = [
    0xda, 0x39, 0xa3, 0xee, 0x5e, 0x6b, 0x4b, 0x0d, 0x32, 0x55, 0xbf, 0xef, 0x95, 0x60, 0x18, 0x90,
    0xaf, 0xd8, 0x07, 0x09,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteTargetExpectation {
    Any,
    Absent,
    Match {
        size: u64,
        modified: Option<i128>,
        hash: Option<[u8; 20]>,
    },
}

/// One exclusive AFC connection to an app's Documents container.
///
/// `DocumentsPool` owns idle instances and lends each one to exactly one
/// operation at a time.
pub struct DocumentsSession {
    afc: AfcClient,
    udid: String,
    bundle_id: String,
}

pub async fn open_documents_session(
    provider: &dyn IdeviceProvider,
    udid: &str,
    bundle_id: &str,
) -> Result<DocumentsSession, Box<dyn std::error::Error>> {
    let ha = HouseArrestClient::connect(provider).await?;
    Ok(DocumentsSession {
        afc: ha.vend_documents(bundle_id).await?,
        udid: udid.to_owned(),
        bundle_id: bundle_id.to_owned(),
    })
}

impl DocumentsSession {
    pub(super) async fn list_names(
        &mut self,
        path: &str,
    ) -> Result<Vec<String>, idevice::IdeviceError> {
        self.afc.list_dir(path).await
    }

    pub(super) async fn listing_metadata(
        &mut self,
        path: &str,
    ) -> Result<idevice::services::afc::FileInfo, idevice::IdeviceError> {
        self.afc.get_file_info(path).await
    }

    /// Recursively collects an iOS tree using AFC metadata. Every failed
    /// directory listing or metadata lookup is retained as an error entry.
    pub async fn scan_sync_tree(
        &mut self,
        root: &str,
        cancel: &std::sync::atomic::AtomicBool,
        mut progress: impl FnMut(usize),
    ) -> Result<BTreeMap<String, crate::sync::TreeEntry>, Box<dyn std::error::Error>> {
        use crate::sync::TreeEntry;
        crate::sync::validate_ios_root(root)?;
        let mut tree = BTreeMap::new();
        let root_info = self.afc.get_file_info(root).await?;
        if root_info.st_ifmt != "S_IFDIR" {
            return Err(format!("iOS path is not a directory: {root}").into());
        }
        let mut stack = vec![(root.to_owned(), String::new())];
        let mut count = 0usize;
        while let Some((directory, relative_dir)) = stack.pop() {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let names = match self.afc.list_dir(&directory).await {
                Ok(names) => names,
                Err(error) => {
                    tree.insert(
                        relative_dir,
                        TreeEntry::error(format!("Cannot list iOS folder: {error}")),
                    );
                    count += 1;
                    progress(count);
                    continue;
                }
            };
            let mut children = Vec::new();
            for name in names.into_iter().filter(|name| name != "." && name != "..") {
                if cancel.load(Ordering::Relaxed) {
                    return Err("cancelled".into());
                }
                let relative = if relative_dir.is_empty() {
                    name.clone()
                } else {
                    format!("{relative_dir}/{name}")
                };
                if !crate::sync::is_safe_windows_component(&name) {
                    tree.insert(
                        relative,
                        TreeEntry::error("Name cannot be represented safely on Windows"),
                    );
                    count += 1;
                    progress(count);
                    continue;
                }
                let child = format!("{directory}/{name}");
                let info = match self.afc.get_file_info(&child).await {
                    Ok(info) => info,
                    Err(error) => {
                        tree.insert(
                            relative,
                            TreeEntry::error(format!("Cannot inspect iOS item: {error}")),
                        );
                        count += 1;
                        progress(count);
                        continue;
                    }
                };
                match info.st_ifmt.as_str() {
                    "S_IFDIR" => {
                        tree.insert(
                            relative.clone(),
                            TreeEntry::directory(ios_modified_time(&info.modified)),
                        );
                        children.push((child, relative));
                    }
                    "S_IFREG" => {
                        tree.insert(
                            relative,
                            TreeEntry::file(
                                info.size as u64,
                                None,
                                ios_modified_time(&info.modified),
                            ),
                        );
                    }
                    _ => {
                        tree.insert(
                            relative,
                            TreeEntry::error(format!(
                                "Unsupported iOS file type: {}",
                                info.st_ifmt
                            )),
                        );
                    }
                }
                count += 1;
                progress(count);
            }
            children.sort_by(|a, b| b.1.cmp(&a.1));
            stack.extend(children);
        }
        crate::sync::mark_case_collisions(&mut tree);
        Ok(tree)
    }

    /// AFC GetFileHash (0x1D) with the NUL-terminated path required by AFC.
    pub async fn get_sync_file_hash(
        &mut self,
        path: &str,
    ) -> Result<[u8; 20], Box<dyn std::error::Error>> {
        let mut path_bytes = path.as_bytes().to_vec();
        path_bytes.push(0);
        let response = self
            .afc
            .send_op(AfcOpcode::GetFileHash, path_bytes, Vec::new())
            .await?;
        response.payload.as_slice().try_into().map_err(|_| {
            format!(
                "AFC GetFileHash returned {} bytes; expected 20",
                response.payload.len()
            )
            .into()
        })
    }

    pub async fn sync_file_metadata(
        &mut self,
        path: &str,
    ) -> Result<(bool, u64, Option<i128>), Box<dyn std::error::Error>> {
        let info = self.afc.get_file_info(path).await?;
        if info.st_ifmt != "S_IFREG" && info.st_ifmt != "S_IFDIR" {
            return Err(format!("Unsupported iOS item type at {path}: {}", info.st_ifmt).into());
        }
        Ok((
            info.st_ifmt == "S_IFDIR",
            info.size as u64,
            ios_modified_time(&info.modified),
        ))
    }

    pub async fn sync_folder_exists(
        &mut self,
        path: &str,
    ) -> Result<Option<bool>, idevice::IdeviceError> {
        match self.afc.get_file_info(path).await {
            Ok(info) => Ok(Some(info.st_ifmt == "S_IFDIR")),
            Err(error) if afc_not_found(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn optional_sync_file_metadata(
        &mut self,
        path: &str,
    ) -> Result<Option<(bool, u64, Option<i128>)>, Box<dyn std::error::Error>> {
        match self.afc.get_file_info(path).await {
            Ok(info) => {
                if info.st_ifmt != "S_IFREG" && info.st_ifmt != "S_IFDIR" {
                    return Err(
                        format!("Unsupported iOS item type at {path}: {}", info.st_ifmt).into(),
                    );
                }
                Ok(Some((
                    info.st_ifmt == "S_IFDIR",
                    info.size as u64,
                    ios_modified_time(&info.modified),
                )))
            }
            Err(error) if afc_not_found(&error) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn sync_file_hash_for_size(
        &mut self,
        path: &str,
        size: u64,
    ) -> Result<[u8; 20], Box<dyn std::error::Error>> {
        if size == 0 {
            Ok(EMPTY_SHA1)
        } else {
            self.get_sync_file_hash(path).await
        }
    }

    async fn remove_remote_if_present(
        &mut self,
        path: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        match self.afc.get_file_info(path).await {
            Ok(info) if info.st_ifmt == "S_IFREG" => {
                self.afc.remove(path).await?;
                Ok(())
            }
            Ok(_) => Err(format!("Refusing to remove non-file recovery path: {path}").into()),
            Err(error) if afc_not_found(&error) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn unused_remote_path(&mut self, path: &str) -> Result<(), Box<dyn std::error::Error>> {
        match self.afc.get_file_info(path).await {
            Err(error) if afc_not_found(&error) => Ok(()),
            Err(error) => Err(error.into()),
            Ok(_) => Err(format!("iOS path already exists: {path}").into()),
        }
    }

    fn recovery_path(&self, destination: &str) -> PathBuf {
        let key = serde_json::to_vec(&(&self.udid, &self.bundle_id, destination))
            .expect("strings always serialize");
        crate::settings::Settings::app_data_dir()
            .join("transfer-recovery")
            .join(format!("{:x}.jsonl", Sha1::digest(key)))
    }

    async fn prepare_remote_upload(
        &mut self,
        destination: &str,
    ) -> Result<(String, String), Box<dyn std::error::Error>> {
        crate::sync::validate_ios_root(destination)?;
        let (parent, _) = destination
            .rsplit_once('/')
            .ok_or("invalid iOS file path")?;
        let suffix = temporary_suffix();
        let temp = format!("{parent}/.ihaul-upload-{suffix}.tmp");
        let backup = format!("{parent}/.ihaul-backup-{suffix}.tmp");
        self.unused_remote_path(&temp).await?;
        if destination == temp || destination == backup {
            return Err("Temporary path conflicts with iOS destination".into());
        }
        let recovery = self.recovery_path(destination);
        match std::fs::symlink_metadata(&recovery) {
            Ok(_) => {
                return Err(format!(
                    "iOS destination requires manual inspection: {destination}; record={}",
                    recovery.display()
                )
                .into());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok((temp, backup))
    }

    async fn commit_remote_replacement(
        &mut self,
        destination: &str,
        temp: &str,
        backup: &str,
        expectation: RemoteTargetExpectation,
        cancel: &std::sync::atomic::AtomicBool,
        preserve_temp: &mut bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Write;
        let current = self.optional_sync_file_metadata(destination).await?;
        let previous = match (expectation, current) {
            (RemoteTargetExpectation::Any | RemoteTargetExpectation::Absent, None) => false,
            (RemoteTargetExpectation::Any, Some((false, _, _))) => true,
            (
                RemoteTargetExpectation::Match {
                    size,
                    modified,
                    hash,
                },
                Some((false, actual, time)),
            ) if size == actual && modified.is_none_or(|value| Some(value) == time) => {
                let actual_hash = self.sync_file_hash_for_size(destination, size).await?;
                if hash.is_some_and(|expected| expected != actual_hash) {
                    return Err(format!("iOS target content changed: {destination}").into());
                }
                true
            }
            _ => return Err(format!("Unexpected iOS target state: {destination}").into()),
        };

        self.unused_remote_path(backup).await?;
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }

        let record_path = self.recovery_path(destination);
        let record = serde_json::json!({
            "udid": self.udid, "bundle_id": self.bundle_id,
            "destination": destination, "backup": backup, "temp": temp,
            "previous_file": previous,
            "error": "Replacement interrupted before its result was recorded",
        });
        std::fs::create_dir_all(record_path.parent().unwrap())?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&record_path)
            .map_err(|error| {
                format!(
                    "Cannot reserve replacement for {destination}; inspect {}: {error}",
                    record_path.display()
                )
            })?;
        let saved = writeln!(file, "{record}").and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = saved {
            let _ = std::fs::remove_file(&record_path);
            return Err(error.into());
        }

        // After the first mutation, only acknowledged operations justify cleanup.
        *preserve_temp = true;
        let result = async {
            if previous {
                self.afc.rename(destination, backup).await?;
            }
            let install = async {
                self.unused_remote_path(destination).await?;
                self.afc.rename(temp, destination).await?;
                Ok::<_, Box<dyn std::error::Error>>(())
            }
            .await;
            if let Err(error) = install {
                if previous
                    && matches!(
                        error.downcast_ref::<idevice::IdeviceError>(),
                        Some(idevice::IdeviceError::Afc(_))
                    )
                    && self.unused_remote_path(destination).await.is_ok()
                {
                    match self.afc.rename(backup, destination).await {
                        Ok(()) => {
                            *preserve_temp = false;
                            return Err(format!(
                                "iOS replacement failed; original restored: {error}"
                            )
                            .into());
                        }
                        Err(restore) => {
                            return Err(format!(
                                "iOS replacement failed ({error}); restore failed ({restore})"
                            )
                            .into());
                        }
                    }
                }
                return Err(error);
            }
            if previous && let Err(error) = self.remove_remote_if_present(backup).await {
                log::warn!("Upload installed; backup cleanup failed: {record}; error={error}");
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        }
        .await;

        if let Err(error) = &result
            && *preserve_temp
        {
            if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(&record_path) {
                let cause = serde_json::json!({ "error": error.to_string() });
                let _ = writeln!(file, "{cause}").and_then(|()| file.sync_all());
            }
            let message = format!(
                "iOS replacement requires manual inspection: {record}; cause={error}; record={}",
                record_path.display()
            );
            log::error!("{message}");
            return Err(message.into());
        }
        if let Err(error) = std::fs::remove_file(&record_path) {
            log::warn!(
                "Resolved iOS replacement record remains at {}: {error}",
                record_path.display()
            );
        }
        result
    }

    /// Uploads to an adjacent temporary file, verifies it, then swaps it into
    /// place while preserving the previous target until the verified rename.
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_sync_file<F>(
        &mut self,
        local_root: &Path,
        local_path: &Path,
        ios_path: &str,
        expected_size: u64,
        expected_source_hash: Option<[u8; 20]>,
        expected_target: RemoteTargetExpectation,
        cancel: &std::sync::atomic::AtomicBool,
        mut on_progress: F,
    ) -> Result<(), Box<dyn std::error::Error>>
    where
        F: FnMut(u64, u64),
    {
        use tokio::io::AsyncReadExt;
        let metadata = crate::sync::inspect_local_target(local_root, local_path)
            .map_err(std::io::Error::other)?
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "local source disappeared")
            })?;
        if !metadata.is_file() {
            return Err("upload source is no longer a regular file".into());
        }
        let initial_modified = metadata
            .modified()
            .ok()
            .and_then(crate::sync::modified_time_nanos);
        let destination = ios_path;
        let (temp, backup) = self.prepare_remote_upload(destination).await?;
        let mut created = false;
        let mut preserve_temp = false;
        let result = async {
            let mut source = tokio::fs::File::open(local_path).await?;
            let mut target = self.afc.open(&temp, AfcFopenMode::WrOnly).await?;
            created = true;
            let mut buffer = vec![0u8; 256 * 1024];
            let mut hash = Sha1::new();
            let mut written = 0u64;
            let write_result: Result<bool, Box<dyn std::error::Error>> = async {
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        return Ok(true);
                    }
                    let n = source.read(&mut buffer).await?;
                    if n == 0 {
                        return Ok(false);
                    }
                    target.write_entire(&buffer[..n]).await?;
                    hash.update(&buffer[..n]);
                    written += n as u64;
                    on_progress(written, expected_size);
                }
            }
            .await;
            let close_result = target.close().await;
            let cancelled = write_result?;
            close_result?;
            if cancelled {
                return Err("cancelled".into());
            }
            if written != expected_size {
                return Err("local file changed during sync".into());
            }
            let source_after = crate::sync::inspect_local_target(local_root, local_path)
                .map_err(std::io::Error::other)?
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "local source disappeared during sync",
                    )
                })?;
            if !source_after.is_file()
                || source_after.len() != expected_size
                || initial_modified.is_some_and(|expected| {
                    source_after
                        .modified()
                        .ok()
                        .and_then(crate::sync::modified_time_nanos)
                        != Some(expected)
                })
            {
                return Err("local file changed during sync".into());
            }
            let source_hash: [u8; 20] = hash.finalize().into();
            if expected_source_hash.is_some_and(|expected| expected != source_hash) {
                return Err("local source content changed during sync".into());
            }
            let target_info = self.afc.get_file_info(&temp).await?;
            if target_info.st_ifmt != "S_IFREG"
                || target_info.size as u64 != expected_size
                || self.sync_file_hash_for_size(&temp, expected_size).await? != source_hash
            {
                return Err("uploaded file verification failed".into());
            }
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            self.commit_remote_replacement(
                destination,
                &temp,
                &backup,
                expected_target,
                cancel,
                &mut preserve_temp,
            )
            .await
        }
        .await;
        if result.is_err()
            && created
            && !preserve_temp
            && let Err(error) = self.remove_remote_if_present(&temp).await
        {
            log::warn!("Could not clean up iOS temporary file {temp}: {error}");
        }
        result
    }

    /// Downloads to an adjacent local temporary file and verifies both its
    /// length and SHA-1 before replacing any existing destination.
    #[allow(clippy::too_many_arguments)]
    pub async fn download_sync_file<F>(
        &mut self,
        ios_path: &str,
        local_path: &Path,
        expected_size: u64,
        expected_hash: [u8; 20],
        expected_target: Option<(u64, Option<i128>, Option<[u8; 20]>)>,
        local_root: &Path,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        mut on_progress: F,
    ) -> Result<(), Box<dyn std::error::Error>>
    where
        F: FnMut(u64, u64),
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        ensure_safe_local_parents(local_root, local_path).await?;
        let temp = local_temp_sibling(local_path, "sync-tmp")?;
        let backup = local_temp_sibling(local_path, "sync-backup")?;
        let mut temp_cleanup = LocalTempCleanup::new(temp.clone());
        let temp_file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        temp_cleanup.created = true;
        let mut target = tokio::fs::File::from_std(temp_file);
        async {
            let mut source = self.afc.open(ios_path, AfcFopenMode::RdOnly).await?;
            let mut buffer = vec![0u8; 256 * 1024];
            let mut read = 0u64;
            let read_result: Result<bool, Box<dyn std::error::Error>> = async {
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        return Ok(true);
                    }
                    let n = source.read(&mut buffer).await?;
                    if n == 0 {
                        return Ok(false);
                    }
                    target.write_all(&buffer[..n]).await?;
                    read += n as u64;
                    on_progress(read, expected_size);
                }
            }
            .await;
            let close_result = source.close().await;
            let cancelled = read_result?;
            close_result?;
            if cancelled {
                return Err("cancelled".into());
            }
            target.flush().await?;
            target.sync_all().await?;
            drop(target);
            let temp_for_hash = temp.clone();
            let cancel_hash = cancel.clone();
            let (saved_size, actual_hash) = tokio::task::spawn_blocking(move || {
                let metadata =
                    std::fs::symlink_metadata(&temp_for_hash).map_err(|error| error.to_string())?;
                if !metadata.is_file()
                    || metadata.file_type().is_symlink()
                    || crate::sync::is_reparse_point(&metadata)
                {
                    return Err("downloaded temporary path is not a regular file".to_owned());
                }
                let size = metadata.len();
                let hash = crate::sync::local_sha1(&temp_for_hash, &cancel_hash)?;
                Ok::<_, String>((size, hash))
            })
            .await
            .map_err(std::io::Error::other)??;
            if read != expected_size || saved_size != expected_size || actual_hash != expected_hash
            {
                return Err("downloaded file verification failed".into());
            }
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            temp_cleanup.preserve = true;
            if let Err(error) = replace_local_verified(
                &temp,
                local_path,
                &backup,
                local_root,
                expected_target,
                cancel,
            )
            .await
            {
                temp_cleanup.preserve = local_error_needs_recovery(&error.to_string());
                return Err(error);
            }
            Ok(())
        }
        .await
    }

    pub async fn make_dir(&mut self, path: &str) -> Result<(), Box<dyn std::error::Error>> {
        self.afc.mk_dir(path).await?;
        Ok(())
    }

    /// Deletes all requested paths with this same AFC connection.
    pub async fn delete_items(
        &mut self,
        current_path: &str,
        targets: &[DeleteTarget],
        deleted: &mut usize,
    ) -> Result<(), Box<dyn std::error::Error>> {
        crate::sync::validate_ios_root(current_path)?;
        let mut first_error = None;
        for target in targets {
            match self.delete_item(current_path, target).await {
                Ok(()) => *deleted += 1,
                Err(error) => {
                    log::warn!("delete skipped or incomplete: {}: {error}", target.path);
                    first_error.get_or_insert_with(|| format!("{}: {error}", target.path));
                }
            }
        }
        if let Some(error) = first_error {
            return Err(std::io::Error::other(error).into());
        }
        Ok(())
    }

    async fn delete_item(
        &mut self,
        current_path: &str,
        target: &DeleteTarget,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let path = &target.path;
        crate::sync::validate_ios_root(path)?;
        if !path
            .rsplit_once('/')
            .is_some_and(|(parent, _)| parent == current_path)
        {
            return Err("Delete target is outside the current directory".into());
        }
        let kind = target.kind.ok_or("Delete target type was not confirmed")?;
        let mut ancestor = String::new();
        for part in current_path.split('/').skip(1) {
            ancestor.push('/');
            ancestor.push_str(part);
            if self.afc.get_file_info(ancestor.as_str()).await?.st_ifmt != "S_IFDIR" {
                return Err(format!("Delete parent is not a directory: {ancestor}").into());
            }
        }
        let info = self.afc.get_file_info(path).await?;
        if DeleteKind::from_afc(&info.st_ifmt) != Some(kind) {
            return Err("Delete target type changed or could not be confirmed".into());
        }
        match kind {
            DeleteKind::File => self.afc.remove(path).await?,
            DeleteKind::Directory => self.afc.remove_all(path).await?,
        }
        Ok(())
    }

    pub async fn rename_file(
        &mut self,
        old_abs: &str,
        new_abs: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.afc.rename(old_abs, new_abs).await?;
        Ok(())
    }

    /// Uploads to a temporary name before replacing the final file.
    pub async fn upload_file_with_progress<F>(
        &mut self,
        local_path: &std::path::Path,
        current_dir: &str,
        filename: &str,
        cancel: &std::sync::atomic::AtomicBool,
        mut on_progress: F,
    ) -> Result<(), Box<dyn std::error::Error>>
    where
        F: FnMut(u64, u64),
    {
        use tokio::io::AsyncReadExt;
        let metadata = tokio::fs::symlink_metadata(local_path).await?;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || crate::sync::is_reparse_point(&metadata)
        {
            return Err("upload source is no longer a regular file".into());
        }
        let dest = format!("{current_dir}/{filename}");
        let total = metadata.len();
        let destination = &dest;
        let (temp, backup) = self.prepare_remote_upload(destination).await?;
        let mut created = false;
        let mut preserve_temp = false;
        let result = async {
            let mut local_file = tokio::fs::File::open(local_path).await?;
            let mut ios_file = self.afc.open(&temp, AfcFopenMode::WrOnly).await?;
            created = true;
            let mut buf = vec![0u8; 256 * 1024];
            let mut written = 0u64;
            let write_result: Result<bool, Box<dyn std::error::Error>> = async {
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        return Ok(true);
                    }
                    let n = local_file.read(&mut buf).await?;
                    if n == 0 {
                        return Ok(false);
                    }
                    ios_file.write_entire(&buf[..n]).await?;
                    written += n as u64;
                    on_progress(written, total);
                }
            }
            .await;
            let close_result = ios_file.close().await;
            let cancelled = write_result?;
            close_result?;
            if cancelled {
                return Err("cancelled".into());
            }
            if written != total {
                return Err("local file changed during upload".into());
            }
            let target_info = self.afc.get_file_info(&temp).await?;
            if target_info.st_ifmt != "S_IFREG" || target_info.size as u64 != total {
                return Err("uploaded file verification failed".into());
            }
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            self.commit_remote_replacement(
                destination,
                &temp,
                &backup,
                RemoteTargetExpectation::Any,
                cancel,
                &mut preserve_temp,
            )
            .await
        }
        .await;
        if result.is_err()
            && created
            && !preserve_temp
            && let Err(error) = self.remove_remote_if_present(&temp).await
        {
            log::warn!("Could not clean up iOS temporary file {temp}: {error}");
        }
        result
    }

    /// Downloads a file in chunks and explicitly closes its AFC handle.
    pub async fn download_file_with_progress<F>(
        &mut self,
        current_dir: &str,
        filename: &str,
        dest_path: &std::path::Path,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        mut on_progress: F,
    ) -> Result<(), Box<dyn std::error::Error>>
    where
        F: FnMut(u64, u64),
    {
        use std::sync::atomic::Ordering;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let path = format!("{current_dir}/{filename}");
        let info = self.afc.get_file_info(&path).await?;
        if info.st_ifmt != "S_IFREG" {
            return Err("iOS export source is not a regular file".into());
        }
        let total = info.size as u64;
        let temp = local_temp_sibling(dest_path, "export-tmp")?;
        let backup = local_temp_sibling(dest_path, "export-backup")?;
        let mut temp_cleanup = LocalTempCleanup::new(temp.clone());
        let temp_file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        temp_cleanup.created = true;
        let mut local_file = tokio::fs::File::from_std(temp_file);
        async {
            let mut ios_file = self.afc.open(path, AfcFopenMode::RdOnly).await?;
            let mut buf = vec![0u8; 256 * 1024];
            let mut read_bytes = 0u64;
            let read_result: Result<bool, Box<dyn std::error::Error>> = async {
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        return Ok(true);
                    }
                    let n = ios_file.read(&mut buf).await?;
                    if n == 0 {
                        return Ok(false);
                    }
                    local_file.write_all(&buf[..n]).await?;
                    read_bytes += n as u64;
                    on_progress(read_bytes, total);
                }
            }
            .await;
            let close_result = ios_file.close().await;
            let cancelled = read_result?;
            close_result?;
            if cancelled {
                return Err("cancelled".into());
            }
            if read_bytes != total {
                return Err("iOS file size changed during export".into());
            }
            local_file.flush().await?;
            local_file.sync_all().await?;
            drop(local_file);
            if tokio::fs::metadata(&temp).await?.len() != total {
                return Err("saved export size verification failed".into());
            }
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            temp_cleanup.preserve = true;
            if let Err(error) = replace_local_unconditional(&temp, dest_path, &backup, cancel).await
            {
                temp_cleanup.preserve = local_error_needs_recovery(&error.to_string());
                return Err(error);
            }
            Ok(())
        }
        .await
    }

    /// Recursively scans selected paths using this same AFC connection.
    pub async fn scan_for_download(
        &mut self,
        selected: &[String],
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<(Vec<DownloadTask>, Vec<PathBuf>, u64), Box<dyn std::error::Error>> {
        let mut tasks = Vec::new();
        let mut directories = Vec::new();
        let mut total_bytes = 0u64;

        for ios_path in selected {
            crate::sync::validate_ios_root(ios_path)?;
            let name = ios_path.rsplit('/').next().unwrap_or(ios_path.as_str());
            if !crate::sync::is_safe_windows_component(name) {
                return Err("iOS item name cannot be represented safely on Windows".into());
            }
            let fi = self.afc.get_file_info(ios_path).await?;
            if fi.st_ifmt == "S_IFDIR" {
                let prefix = PathBuf::from(name);
                directories.push(prefix.clone());
                let tree = self.scan_sync_tree(ios_path, cancel, |_| {}).await?;
                for (relative, entry) in tree {
                    let local_rel = prefix.join(&relative);
                    match entry.kind {
                        crate::sync::EntryKind::Directory => directories.push(local_rel),
                        crate::sync::EntryKind::File => {
                            total_bytes += entry.size;
                            tasks.push(DownloadTask {
                                ios_abs: format!("{ios_path}/{relative}"),
                                local_rel,
                                size: entry.size,
                            });
                        }
                        crate::sync::EntryKind::Error => {
                            return Err(entry
                                .error
                                .unwrap_or_else(|| "iOS folder scan failed".to_owned())
                                .into());
                        }
                    }
                }
            } else if fi.st_ifmt == "S_IFREG" {
                total_bytes += fi.size as u64;
                tasks.push(DownloadTask {
                    ios_abs: ios_path.clone(),
                    local_rel: PathBuf::from(name),
                    size: fi.size as u64,
                });
            } else {
                return Err(format!("Unsupported iOS item type: {}", fi.st_ifmt).into());
            }
        }
        let mut destinations = HashSet::new();
        for path in directories
            .iter()
            .chain(tasks.iter().map(|task| &task.local_rel))
        {
            let key = path.to_string_lossy().replace('\\', "/").to_uppercase();
            if !destinations.insert(key) {
                return Err(format!("Export destination collision: {}", path.display()).into());
            }
        }
        directories.sort();
        Ok((tasks, directories, total_bytes))
    }
}

fn afc_not_found(error: &idevice::IdeviceError) -> bool {
    matches!(error, idevice::IdeviceError::Afc(AfcError::ObjectNotFound))
}

fn ios_modified_time(modified: &chrono::NaiveDateTime) -> Option<i128> {
    modified.and_utc().timestamp_nanos_opt().map(i128::from)
}

fn local_temp_sibling(
    path: &Path,
    label: &str,
) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    let parent = path.parent().ok_or("local sync target has no parent")?;
    Ok(parent.join(format!(".ihaul-{label}-{}.tmp", temporary_suffix())))
}

fn temporary_suffix() -> String {
    let id = SYNC_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{timestamp:x}-{:x}-{id:x}", std::process::id())
}

struct LocalTempCleanup {
    path: PathBuf,
    created: bool,
    preserve: bool,
}

impl LocalTempCleanup {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            created: false,
            preserve: false,
        }
    }
}

impl Drop for LocalTempCleanup {
    fn drop(&mut self) {
        if !self.created || self.preserve {
            return;
        }
        if let Err(error) = std::fs::remove_file(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!(
                "could not remove incomplete local transfer temp {}: {error}",
                self.path.display()
            );
        }
    }
}

fn local_error_needs_recovery(error: &str) -> bool {
    error.contains("preserved")
        || error.contains("remains at")
        || error.contains("restore also failed")
}

pub async fn ensure_safe_local_parents(
    root: &Path,
    target: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let root_metadata = tokio::fs::symlink_metadata(root).await?;
    if !root_metadata.is_dir()
        || root_metadata.file_type().is_symlink()
        || crate::sync::is_reparse_point(&root_metadata)
    {
        return Err("selected local folder is no longer a regular folder".into());
    }
    let root = tokio::fs::canonicalize(root).await?;
    let relative = target
        .strip_prefix(&root)
        .map_err(|_| "local sync path escapes its selected folder")?;
    let parent = relative.parent().unwrap_or_else(|| Path::new(""));
    let mut current = root.clone();
    for component in parent.components() {
        let std::path::Component::Normal(name) = component else {
            return Err("invalid local sync path component".into());
        };
        current.push(name);
        match tokio::fs::symlink_metadata(&current).await {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if metadata.file_attributes() & 0x400 != 0 {
                        return Err("local sync path contains a reparse point".into());
                    }
                }
                let canonical = tokio::fs::canonicalize(&current).await?;
                if !canonical.starts_with(&root) {
                    return Err("local sync path escapes its selected folder".into());
                }
            }
            Ok(_) => return Err("local sync path contains a non-directory parent".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                tokio::fs::create_dir(&current).await?
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

async fn replace_local_verified(
    temp: &Path,
    destination: &Path,
    backup: &Path,
    root: &Path,
    expected_target: Option<(u64, Option<i128>, Option<[u8; 20]>)>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), Box<dyn std::error::Error>> {
    let temp = temp.to_owned();
    let destination = destination.to_owned();
    let backup = backup.to_owned();
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_owned());
        }
        let current = crate::sync::inspect_local_target(&root, &destination)?;
        match (expected_target, current) {
            (Some((size, modified, expected_hash)), Some(metadata)) => {
                if !metadata.is_file() || metadata.len() != size {
                    return Err("local sync target changed after comparison".to_owned());
                }
                if modified.is_some_and(|expected| {
                    metadata
                        .modified()
                        .ok()
                        .and_then(crate::sync::modified_time_nanos)
                        != Some(expected)
                }) {
                    return Err("local sync target changed after comparison".to_owned());
                }
                if let Some(expected_hash) = expected_hash {
                    let actual = crate::sync::local_sha1(&destination, &cancel)?;
                    if actual != expected_hash {
                        return Err("local sync target content changed after comparison".to_owned());
                    }
                }
            }
            (Some(_), None) => {
                return Err("local sync target disappeared after comparison".to_owned());
            }
            (None, Some(_)) => {
                return Err("local sync target appeared after comparison".to_owned());
            }
            (None, None) => {}
        }
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_owned());
        }
        replace_local_file_sync(&temp, &destination, &backup, "sync")
    })
    .await
    .map_err(std::io::Error::other)?
    .map_err(std::io::Error::other)?;
    Ok(())
}

async fn replace_local_unconditional(
    temp: &Path,
    destination: &Path,
    backup: &Path,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), Box<dyn std::error::Error>> {
    let temp = temp.to_owned();
    let destination = destination.to_owned();
    let backup = backup.to_owned();
    tokio::task::spawn_blocking(move || {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_owned());
        }
        replace_local_file_sync(&temp, &destination, &backup, "export")
    })
    .await
    .map_err(std::io::Error::other)?
    .map_err(std::io::Error::other)?;
    Ok(())
}

fn replace_local_file_sync(
    temp: &Path,
    destination: &Path,
    backup: &Path,
    operation: &str,
) -> Result<(), String> {
    let temp_metadata = std::fs::symlink_metadata(temp)
        .map_err(|error| format!("cannot inspect temporary file {}: {error}", temp.display()))?;
    if !temp_metadata.is_file()
        || temp_metadata.file_type().is_symlink()
        || crate::sync::is_reparse_point(&temp_metadata)
    {
        return Err(format!(
            "{operation} temporary path is not a regular file: {}",
            temp.display()
        ));
    }
    let target = match std::fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
            if crate::sync::is_reparse_point(&metadata) {
                return Err(format!(
                    "{operation} target is a reparse point: {}",
                    destination.display()
                ));
            }
            true
        }
        Ok(_) => {
            return Err(format!(
                "{operation} target is not a regular file: {}",
                destination.display()
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(format!(
                "cannot inspect target {}: {error}",
                destination.display()
            ));
        }
    };

    if target {
        match std::fs::symlink_metadata(backup) {
            Ok(_) => {
                return Err(format!(
                    "{operation} backup path already exists; target was not changed: {}",
                    backup.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "cannot inspect {operation} backup path {}: {error}",
                    backup.display()
                ));
            }
        }
        #[cfg(windows)]
        let result = windows_replace::replace_file(destination, temp, backup);
        #[cfg(not(windows))]
        let result = {
            if let Err(error) = std::fs::rename(destination, backup) {
                Err(error)
            } else if let Err(error) = std::fs::rename(temp, destination) {
                let restore = std::fs::rename(backup, destination);
                return Err(match restore {
                    Ok(()) => format!("replacement failed; original restored: {error}"),
                    Err(restore) => format!(
                        "replacement failed ({error}); original remains at {} and temp remains at {} (restore failed: {restore})",
                        backup.display(),
                        temp.display()
                    ),
                });
            } else {
                Ok(())
            }
        };
        if let Err(error) = result {
            let destination_absent = std::fs::symlink_metadata(destination)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
            let backup_is_file = std::fs::symlink_metadata(backup).is_ok_and(|metadata| {
                metadata.is_file() && !crate::sync::is_reparse_point(&metadata)
            });
            if destination_absent && backup_is_file {
                #[cfg(windows)]
                let restored = windows_replace::move_file(backup, destination);
                #[cfg(not(windows))]
                let restored = std::fs::rename(backup, destination);
                if let Err(restore) = restored {
                    return Err(format!(
                        "replacement failed ({error}); restore also failed ({restore}); previous file: {}, replacement temp: {}, destination: {}",
                        backup.display(),
                        temp.display(),
                        destination.display()
                    ));
                }
                return Err(format!(
                    "replacement failed ({error}); previous file restored at {}",
                    destination.display()
                ));
            }
            return Err(format!(
                "replacement failed ({error}); preserved destination {}, backup {}, and temp {} for recovery",
                destination.display(),
                backup.display(),
                temp.display()
            ));
        }
        if let Err(error) = std::fs::remove_file(backup) {
            log::warn!(
                "{operation} installed but old-file backup could not be removed: backup={}, destination={}, error={error}",
                backup.display(),
                destination.display()
            );
        }
    } else {
        #[cfg(windows)]
        let result = windows_replace::move_file(temp, destination);
        #[cfg(not(windows))]
        let result = std::fs::rename(temp, destination);
        if let Err(error) = result {
            return Err(format!(
                "cannot install replacement ({error}); temp remains at {} and destination is {}",
                temp.display(),
                destination.display()
            ));
        }
    }
    Ok(())
}

#[cfg(windows)]
mod windows_replace {
    use std::{io, os::windows::ffi::OsStrExt, path::Path, ptr};

    #[link(name = "Kernel32")]
    unsafe extern "system" {
        fn ReplaceFileW(
            replaced_file: *const u16,
            replacement_file: *const u16,
            backup_file: *const u16,
            flags: u32,
            exclude: *mut std::ffi::c_void,
            reserved: *mut std::ffi::c_void,
        ) -> i32;
        fn MoveFileExW(existing_file: *const u16, new_file: *const u16, flags: u32) -> i32;
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub(super) fn replace_file(
        destination: &Path,
        replacement: &Path,
        backup: &Path,
    ) -> Result<(), io::Error> {
        let destination = wide(destination);
        let replacement = wide(replacement);
        let backup = wide(backup);
        let result = unsafe {
            ReplaceFileW(
                destination.as_ptr(),
                replacement.as_ptr(),
                backup.as_ptr(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub(super) fn move_file(source: &Path, destination: &Path) -> Result<(), io::Error> {
        const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;
        let source = wide(source);
        let destination = wide(destination);
        let result = unsafe {
            MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_WRITE_THROUGH,
            )
        };
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

/// A single file task produced by the recursive export scan.
pub struct DownloadTask {
    pub ios_abs: String,
    pub local_rel: std::path::PathBuf,
    pub size: u64,
}
