//! Shared data types and local-side validation for folder synchronization.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncDirection {
    #[default]
    Upload,
    Download,
}

impl Serialize for SyncDirection {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(match self {
            Self::Upload => "upload",
            Self::Download => "download",
        })
    }
}

impl<'de> Deserialize<'de> for SyncDirection {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(if value.eq_ignore_ascii_case("download") {
            Self::Download
        } else {
            Self::Upload
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncSetting {
    #[serde(default)]
    pub local_path: Option<PathBuf>,
    #[serde(default = "default_ios_path")]
    pub ios_path: String,
    #[serde(default)]
    pub direction: SyncDirection,
}

impl Default for SyncSetting {
    fn default() -> Self {
        Self {
            local_path: None,
            ios_path: default_ios_path(),
            direction: SyncDirection::Upload,
        }
    }
}

fn default_ios_path() -> String {
    "/Documents".to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub kind: EntryKind,
    pub size: u64,
    pub modified: Option<i128>,
    pub local_path: Option<PathBuf>,
    pub error: Option<String>,
}

impl TreeEntry {
    pub fn file(size: u64, local_path: Option<PathBuf>, modified: Option<i128>) -> Self {
        Self {
            kind: EntryKind::File,
            size,
            modified,
            local_path,
            error: None,
        }
    }

    pub fn directory(modified: Option<i128>) -> Self {
        Self {
            kind: EntryKind::Directory,
            size: 0,
            modified,
            local_path: None,
            error: None,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            kind: EntryKind::Error,
            size: 0,
            modified: None,
            local_path: None,
            error: Some(message.into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntrySnapshot {
    pub kind: EntryKind,
    pub size: u64,
    pub modified: Option<i128>,
}

pub fn snapshot_tree(tree: &BTreeMap<String, TreeEntry>) -> BTreeMap<String, EntrySnapshot> {
    tree.iter()
        .map(|(path, entry)| {
            (
                path.clone(),
                EntrySnapshot {
                    kind: entry.kind,
                    size: entry.size,
                    modified: entry.modified,
                },
            )
        })
        .collect()
}

pub fn modified_time_nanos(time: SystemTime) -> Option<i128> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i128::try_from(duration.as_nanos()).ok(),
        Err(error) => i128::try_from(error.duration().as_nanos())
            .ok()
            .map(|nanos| -nanos),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareResult {
    Identical,
    Different,
    LocalOnly,
    IphoneOnly,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncAction {
    Keep,
    Upload,
    Download,
    Replace,
    CreateFolder,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncRow {
    pub relative_path: String,
    pub result: CompareResult,
    pub action: SyncAction,
    pub is_directory: bool,
    pub local_path: Option<PathBuf>,
    pub ios_path: String,
    pub local_size: Option<u64>,
    pub ios_size: Option<u64>,
    pub local_modified: Option<i128>,
    pub ios_modified: Option<i128>,
    pub local_hash: Option<[u8; 20]>,
    pub ios_hash: Option<[u8; 20]>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncCounts {
    pub identical: usize,
    pub different: usize,
    pub local_only: usize,
    pub iphone_only: usize,
    pub errors: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncComparison {
    pub udid: String,
    pub bundle_id: String,
    pub local_root: PathBuf,
    pub ios_root: String,
    pub direction: SyncDirection,
    pub local_snapshot: BTreeMap<String, EntrySnapshot>,
    pub ios_snapshot: BTreeMap<String, EntrySnapshot>,
    pub rows: Vec<SyncRow>,
    pub counts: SyncCounts,
}

impl SyncComparison {
    pub fn transfer_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| {
                matches!(
                    row.action,
                    SyncAction::Upload | SyncAction::Download | SyncAction::Replace
                )
            })
            .count()
    }

    pub fn has_sync_actions(&self) -> bool {
        self.rows.iter().any(|row| {
            matches!(
                row.action,
                SyncAction::Upload
                    | SyncAction::Download
                    | SyncAction::Replace
                    | SyncAction::CreateFolder
            )
        })
    }

    pub fn can_sync(&self) -> bool {
        self.counts.errors == 0
            && self
                .rows
                .iter()
                .all(|row| row.result != CompareResult::Error)
    }
}

pub fn validate_ios_root(path: &str) -> Result<(), String> {
    if path != "/Documents" && !path.starts_with("/Documents/") {
        return Err("iOS path must be /Documents or a folder below it".to_owned());
    }
    if path.contains('\\') || path.contains('\0') {
        return Err("iOS path contains an invalid character".to_owned());
    }
    for component in path.split('/').skip(1) {
        if component.is_empty() || component == "." || component == ".." {
            return Err("iOS path contains an invalid component".to_owned());
        }
    }
    Ok(())
}

/// Recursively scans a local folder without following symlinks or Windows reparse points.
/// Any unreadable entry is retained as an error so it cannot be mistaken for absence.
pub fn scan_local_tree(
    root: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize),
) -> Result<BTreeMap<String, TreeEntry>, String> {
    let input_meta =
        fs::symlink_metadata(root).map_err(|e| format!("Cannot inspect local folder: {e}"))?;
    if input_meta.file_type().is_symlink() || is_reparse_point(&input_meta) {
        return Err(
            "The selected local folder cannot be a symbolic link or reparse point".to_owned(),
        );
    }
    let root = fs::canonicalize(root).map_err(|e| format!("Cannot open local folder: {e}"))?;
    let root_meta =
        fs::symlink_metadata(&root).map_err(|e| format!("Cannot inspect local folder: {e}"))?;
    if !root_meta.is_dir() || is_reparse_point(&root_meta) {
        return Err("The selected local path is not a regular folder".to_owned());
    }

    let mut tree = BTreeMap::new();
    let mut stack = vec![(root.clone(), String::new())];
    let mut count = 0usize;
    while let Some((directory, relative_dir)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_owned());
        }
        let read_dir = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(e) => {
                tree.insert(
                    relative_dir.clone(),
                    TreeEntry::error(format!("Cannot scan folder: {e}")),
                );
                count += 1;
                progress(count);
                continue;
            }
        };
        let mut children = Vec::new();
        for entry in read_dir {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".to_owned());
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    let key = if relative_dir.is_empty() {
                        "<scan error>".to_owned()
                    } else {
                        format!("{relative_dir}/<scan error>")
                    };
                    tree.insert(
                        key,
                        TreeEntry::error(format!("Cannot read folder entry: {e}")),
                    );
                    count += 1;
                    progress(count);
                    continue;
                }
            };
            let name = match entry.file_name().to_str() {
                Some(name) if is_safe_windows_component(name) => name.to_owned(),
                _ => {
                    let key = entry.file_name().to_string_lossy().into_owned();
                    let key = if relative_dir.is_empty() {
                        key
                    } else {
                        format!("{relative_dir}/{key}")
                    };
                    tree.insert(
                        key,
                        TreeEntry::error("Name cannot be represented safely on Windows"),
                    );
                    count += 1;
                    progress(count);
                    continue;
                }
            };
            let path = entry.path();
            let relative = if relative_dir.is_empty() {
                name.clone()
            } else {
                format!("{relative_dir}/{name}")
            };
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(e) => {
                    tree.insert(
                        relative,
                        TreeEntry::error(format!("Cannot inspect item: {e}")),
                    );
                    count += 1;
                    progress(count);
                    continue;
                }
            };
            if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
                tree.insert(
                    relative,
                    TreeEntry::error("Symbolic links and reparse points are not supported"),
                );
            } else if metadata.is_dir() {
                tree.insert(
                    relative.clone(),
                    TreeEntry::directory(metadata.modified().ok().and_then(modified_time_nanos)),
                );
                children.push((path, relative));
            } else if metadata.is_file() {
                tree.insert(
                    relative,
                    TreeEntry::file(
                        metadata.len(),
                        Some(path),
                        metadata.modified().ok().and_then(modified_time_nanos),
                    ),
                );
            } else {
                tree.insert(relative, TreeEntry::error("Unsupported filesystem object"));
            }
            count += 1;
            progress(count);
        }
        children.sort_by(|a, b| b.1.cmp(&a.1));
        stack.extend(children);
    }
    mark_case_collisions(&mut tree);
    Ok(tree)
}

#[cfg(windows)]
pub fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
pub fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

pub fn is_safe_windows_component(component: &str) -> bool {
    if component.is_empty()
        || component.encode_utf16().count() > 255
        || component == "."
        || component == ".."
        || component.ends_with('.')
        || component.ends_with(' ')
        || component
            .chars()
            .any(|c| c < ' ' || "<>:\"|?*/\\".contains(c))
    {
        return false;
    }
    let stem = component
        .split('.')
        .next()
        .unwrap_or(component)
        .trim_end_matches([' ', '.'])
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    );
    let device_suffix = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    let reserved_device = device_suffix.is_some_and(|suffix| {
        matches!(suffix, "¹" | "²" | "³")
            || (suffix.len() == 1 && matches!(suffix.as_bytes()[0], b'1'..=b'9'))
    });
    !reserved && !reserved_device
}

pub fn mark_case_collisions(tree: &mut BTreeMap<String, TreeEntry>) {
    let mut by_folded = BTreeMap::<String, Vec<String>>::new();
    for path in tree.keys() {
        by_folded
            .entry(path.to_lowercase())
            .or_default()
            .push(path.clone());
    }
    for paths in by_folded.values().filter(|paths| paths.len() > 1) {
        for path in paths {
            tree.insert(
                path.clone(),
                TreeEntry::error("Case-insensitive path collision"),
            );
        }
    }
}

pub fn compare_tree_metadata(
    local: &BTreeMap<String, TreeEntry>,
    remote: &BTreeMap<String, TreeEntry>,
    ios_root: &str,
    direction: SyncDirection,
) -> Result<Vec<SyncRow>, String> {
    let mut keys: HashSet<String> = local.keys().cloned().collect();
    keys.extend(remote.keys().cloned());
    let mut collisions = find_path_collisions(local, remote);
    let mut folded_paths = BTreeMap::<String, Vec<String>>::new();
    for path in local.keys().chain(remote.keys()) {
        folded_paths
            .entry(path.to_lowercase())
            .or_default()
            .push(path.clone());
    }
    for paths in folded_paths.values().filter(|paths| {
        paths
            .first()
            .is_some_and(|first| paths.iter().any(|path| path != first))
    }) {
        collisions.extend(paths.iter().cloned());
    }
    let mut rows = Vec::new();
    let mut ordered: Vec<_> = keys.into_iter().collect();
    ordered.sort();
    for relative in ordered {
        let left = local.get(&relative);
        let right = remote.get(&relative);
        let is_directory = left.is_some_and(|e| e.kind == EntryKind::Directory)
            || right.is_some_and(|e| e.kind == EntryKind::Directory);
        // Non-empty folders are represented by their files; only empty folders
        // need an explicit row to preserve their existence during a sync.
        if is_directory
            && directory_has_children(&relative, local, remote)
            && !collisions.contains(&relative)
            && left.is_some_and(|e| e.kind != EntryKind::Error)
            && right.is_some_and(|e| e.kind != EntryKind::Error)
        {
            continue;
        }
        if is_directory
            && !collisions.contains(&relative)
            && left.is_some_and(|e| e.kind == EntryKind::Directory)
            && right.is_some_and(|e| e.kind == EntryKind::Directory)
        {
            continue;
        }

        let (mut result, mut error) = if let Some(error) =
            left.and_then(|entry| entry.error.clone())
        {
            (CompareResult::Error, Some(error))
        } else if let Some(error) = right.and_then(|entry| entry.error.clone()) {
            (CompareResult::Error, Some(error))
        } else if collisions.contains(&relative) {
            (
                CompareResult::Error,
                Some("File/directory path collision".to_owned()),
            )
        } else {
            match (left, right) {
                (None, Some(_)) => (CompareResult::IphoneOnly, None),
                (Some(_), None) => (CompareResult::LocalOnly, None),
                (Some(left), Some(right)) if left.kind != right.kind => (
                    CompareResult::Error,
                    Some("File/directory path collision".to_owned()),
                ),
                (Some(left), Some(_right)) if left.kind == EntryKind::Directory => continue,
                (Some(left), Some(right)) if left.size != right.size => {
                    (CompareResult::Different, None)
                }
                (Some(left), Some(_right)) if left.size == 0 => (CompareResult::Identical, None),
                (Some(_), Some(_)) => (CompareResult::Different, None),
                (None, None) => continue,
            }
        };
        let ios_path = match relative_join(ios_root, &relative) {
            Ok(path) => path,
            Err(path_error) => {
                result = CompareResult::Error;
                error.get_or_insert(path_error);
                ios_root.to_owned()
            }
        };
        rows.push(SyncRow {
            relative_path: relative.clone(),
            result,
            action: action_for(result, direction, is_directory),
            is_directory,
            local_path: left.and_then(|entry| entry.local_path.clone()),
            ios_path,
            local_size: left
                .filter(|entry| entry.kind == EntryKind::File)
                .map(|entry| entry.size),
            ios_size: right
                .filter(|entry| entry.kind == EntryKind::File)
                .map(|entry| entry.size),
            local_modified: left.and_then(|entry| entry.modified),
            ios_modified: right.and_then(|entry| entry.modified),
            local_hash: None,
            ios_hash: None,
            error,
        });
    }
    Ok(rows)
}

fn directory_has_children(
    directory: &str,
    local: &BTreeMap<String, TreeEntry>,
    remote: &BTreeMap<String, TreeEntry>,
) -> bool {
    let prefix = format!("{directory}/");
    local
        .keys()
        .chain(remote.keys())
        .any(|path| path.starts_with(&prefix))
}

pub fn count_results(rows: &[SyncRow]) -> SyncCounts {
    let mut counts = SyncCounts::default();
    for row in rows {
        match row.result {
            CompareResult::Identical if !row.is_directory => counts.identical += 1,
            CompareResult::Different => counts.different += 1,
            CompareResult::LocalOnly => counts.local_only += 1,
            CompareResult::IphoneOnly => counts.iphone_only += 1,
            CompareResult::Error => counts.errors += 1,
            _ => {}
        }
    }
    counts
}

pub fn local_sha1(path: &Path, cancel: &AtomicBool) -> Result<[u8; 20], String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|e| format!("Cannot inspect local file: {e}"))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
        return Err("Local hash source is not a regular file".to_owned());
    }
    let mut file = fs::File::open(path).map_err(|e| format!("Cannot read local file: {e}"))?;
    let mut hasher = Sha1::new();
    let mut buffer = [0u8; 256 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_owned());
        }
        let n = file
            .read(&mut buffer)
            .map_err(|e| format!("Cannot hash local file: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hasher.finalize().into())
}

pub fn relative_join(base: &str, relative: &str) -> Result<String, String> {
    let relative_path = Path::new(relative);
    if relative_path
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err("Relative path escapes the selected folder".to_owned());
    }
    validate_ios_root(base)?;
    Ok(if base == "/" {
        format!("/{relative}")
    } else {
        format!("{base}/{relative}")
    })
}

pub fn create_local_directory(root: &Path, relative: &str) -> Result<(), String> {
    let root_metadata = fs::symlink_metadata(root).map_err(|e| e.to_string())?;
    if !root_metadata.is_dir()
        || root_metadata.file_type().is_symlink()
        || is_reparse_point(&root_metadata)
    {
        return Err("selected local folder is no longer a regular folder".to_owned());
    }
    let root = fs::canonicalize(root).map_err(|e| e.to_string())?;
    let mut current = root.clone();
    for component in Path::new(relative).components() {
        let Component::Normal(name) = component else {
            return Err("invalid local directory path".to_owned());
        };
        let name = name
            .to_str()
            .ok_or_else(|| "invalid local directory name".to_owned())?;
        if !is_safe_windows_component(name) {
            return Err(format!(
                "folder cannot be represented safely on Windows: {name}"
            ));
        }
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata)
                if metadata.is_dir()
                    && !metadata.file_type().is_symlink()
                    && !is_reparse_point(&metadata) =>
            {
                if !fs::canonicalize(&current)
                    .map_err(|e| e.to_string())?
                    .starts_with(&root)
                {
                    return Err("local folder path escapes the selected folder".to_owned());
                }
            }
            Ok(_) => {
                return Err(format!(
                    "local sync path is not a regular folder: {}",
                    current.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|e| e.to_string())?
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

/// Checks a local target and all existing parents without following links.
/// A missing parent or target is returned as `None`; callers may then create
/// the destination under the selected root.
pub fn inspect_local_target(root: &Path, target: &Path) -> Result<Option<fs::Metadata>, String> {
    let root_metadata = fs::symlink_metadata(root).map_err(|e| e.to_string())?;
    if !root_metadata.is_dir()
        || root_metadata.file_type().is_symlink()
        || is_reparse_point(&root_metadata)
    {
        return Err("selected local folder is no longer a regular folder".to_owned());
    }
    let canonical_root = fs::canonicalize(root).map_err(|e| e.to_string())?;
    let relative = target
        .strip_prefix(&canonical_root)
        .map_err(|_| "local target escapes the selected folder".to_owned())?;
    let components: Vec<_> = relative.components().collect();
    if components.is_empty()
        || components
            .iter()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err("invalid local target path".to_owned());
    }
    let mut current = canonical_root.clone();
    for component in &components[..components.len() - 1] {
        let Component::Normal(name) = component else {
            unreachable!()
        };
        let name = name
            .to_str()
            .ok_or_else(|| "invalid local target name".to_owned())?;
        if !is_safe_windows_component(name) {
            return Err(format!("local target name is not safe on Windows: {name}"));
        }
        current.push(name);
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || is_reparse_point(&metadata)
            || !fs::canonicalize(&current)
                .map_err(|e| e.to_string())?
                .starts_with(&canonical_root)
        {
            return Err("local target contains an unsafe parent folder".to_owned());
        }
    }
    let Component::Normal(filename) = components.last().expect("validated non-empty") else {
        unreachable!()
    };
    let filename = filename
        .to_str()
        .ok_or_else(|| "invalid local target name".to_owned())?;
    if !is_safe_windows_component(filename) {
        return Err(format!(
            "local target name is not safe on Windows: {filename}"
        ));
    }
    current.push(filename);
    match fs::symlink_metadata(current) {
        Ok(metadata)
            if metadata.is_file()
                && !metadata.file_type().is_symlink()
                && !is_reparse_point(&metadata) =>
        {
            Ok(Some(metadata))
        }
        Ok(_) => Err("local sync target is not a regular file".to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

pub fn action_for(
    result: CompareResult,
    direction: SyncDirection,
    is_directory: bool,
) -> SyncAction {
    use CompareResult::*;
    match (result, direction) {
        (Identical, _) => SyncAction::Keep,
        (Different, _) => SyncAction::Replace,
        (LocalOnly, SyncDirection::Upload) | (IphoneOnly, SyncDirection::Download) => {
            if is_directory {
                SyncAction::CreateFolder
            } else if direction == SyncDirection::Upload {
                SyncAction::Upload
            } else {
                SyncAction::Download
            }
        }
        (LocalOnly, SyncDirection::Download) | (IphoneOnly, SyncDirection::Upload) => {
            SyncAction::Keep
        }
        (Error, _) => SyncAction::Error,
    }
}

/// Detects any file/directory prefix clash, including a file on one side where the
/// other side has children beneath the same relative path.
pub fn find_path_collisions(
    local: &BTreeMap<String, TreeEntry>,
    remote: &BTreeMap<String, TreeEntry>,
) -> HashSet<String> {
    let mut clashes = HashSet::new();
    for path in local.keys().chain(remote.keys()) {
        if let (Some(left), Some(right)) = (local.get(path), remote.get(path))
            && left.kind != EntryKind::Error
            && right.kind != EntryKind::Error
            && left.kind != right.kind
        {
            clashes.insert(path.clone());
        }
        for (index, _) in path.match_indices('/') {
            let parent = &path[..index];
            if local.get(parent).is_some_and(|e| e.kind == EntryKind::File)
                || remote
                    .get(parent)
                    .is_some_and(|e| e.kind == EntryKind::File)
            {
                clashes.insert(parent.to_owned());
                clashes.insert(path.clone());
            }
        }
    }
    clashes
}
