//! Safe browsing, text editing and plugin/mod installation for one server
//! folder.
//!
//! Browser targets are relative to the server folder and existing targets are
//! canonicalised back under that root. Install sources may live anywhere, but a
//! source name is sanitised into a single child of plugins/ or mods/ and the
//! copy job checks its canonical parent again, so neither a crafted name nor a
//! symlink can turn a destination into an escape.

use std::fmt;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// A raw text editor has to stay responsive and bounded. Larger files are
/// still listed and can be managed, but not opened here.
pub const MAX_EDIT_BYTES: u64 = 1024 * 1024;

/// A plugin or mod can legitimately be a large archive, but an accidental
/// world backup or installer must not be copied through this path forever.
pub const MAX_INSTALL_BYTES: u64 = 250 * 1024 * 1024;

/// Largest file that may be uploaded or downloaded through the chunked node
/// transfer operations. Larger files are refused on the node before any bytes
/// are written or sent.
pub const MAX_TRANSFER_BYTES: u64 = 64 * 1024 * 1024;
/// Largest single transfer chunk. Base64 JSON stays well below the node HTTP
/// body limit and the web panel request limit.
pub const TRANSFER_CHUNK_BYTES: usize = 512 * 1024;

/// Limits for extracting uploaded ZIP archives. They stop a small crafted
/// archive from expanding without bound while still fitting modpacks and
/// worlds.
pub const MAX_EXTRACT_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_EXTRACT_ENTRIES: usize = 20_000;

/// Result of extracting one ZIP archive inside a server folder. `destination`
/// is relative to the server folder.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZipExtractResult {
    pub destination: PathBuf,
    pub entries: u32,
    pub bytes: u64,
}

const INSTALL_TEMP_PREFIX: &str = ".crafthost-install-";
const UPLOAD_TEMP_PREFIX: &str = ".crafthost-upload-";

/// A plain next step when an operating-system error means the storage is full.
/// Covers Linux ENOSPC (28) and Windows ERROR_DISK_FULL (112) messages.
pub fn storage_full_hint(message: &str) -> Option<&'static str> {
    let lower = message.to_ascii_lowercase();
    let full = lower.contains("no space left on device")
        || lower.contains("there is not enough space on the disk")
        || lower.contains("not enough space")
        || lower.contains("disk full")
        || lower.contains("os error 28")
        || lower.contains("os error 112");
    full.then_some("The storage is full. Free some space and try again.")
}

/// Appends [`storage_full_hint`] to an error message when it applies, so file,
/// upload, extraction and install errors explain what to do about a full disk.
pub fn with_storage_hint(message: String) -> String {
    match storage_full_hint(&message) {
        Some(hint) if !message.contains(hint) => format!("{message} {hint}"),
        _ => message,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallDestination {
    #[default]
    Plugins,
    Mods,
}

impl InstallDestination {
    pub fn folder(self) -> &'static str {
        match self {
            Self::Plugins => "plugins",
            Self::Mods => "mods",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Plugins => "Plugins",
            Self::Mods => "Mods",
        }
    }

    pub(crate) fn accepts(self, extension: &str) -> bool {
        match self {
            Self::Plugins => extension.eq_ignore_ascii_case("jar"),
            Self::Mods => {
                extension.eq_ignore_ascii_case("jar") || extension.eq_ignore_ascii_case("zip")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    Directory,
    File,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    /// Path relative to the server folder, using the platform's separator.
    pub relative: PathBuf,
    pub kind: EntryKind,
    pub size: u64,
    #[serde(with = "system_time_opt")]
    pub modified: Option<SystemTime>,
}

mod system_time_opt {
    use super::{Duration, SystemTime, UNIX_EPOCH};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        value: &Option<SystemTime>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let encoded = value.and_then(|time| {
            time.duration_since(UNIX_EPOCH)
                .ok()
                .map(|elapsed| (elapsed.as_secs(), elapsed.subsec_nanos()))
        });
        serializer.serialize_some(&encoded)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<SystemTime>, D::Error> {
        let encoded = Option::<Option<(u64, u32)>>::deserialize(deserializer)?;
        Ok(encoded.flatten().and_then(|(secs, nanos)| {
            UNIX_EPOCH.checked_add(Duration::new(secs, nanos.min(999_999_999)))
        }))
    }
}

#[derive(Clone, Debug)]
pub struct FileEditor {
    pub relative: PathBuf,
    pub text: String,
    /// Text as it was read or last saved; the difference is the dirty state.
    pub original: String,
}

impl FileEditor {
    pub fn new(relative: PathBuf, text: String) -> Self {
        Self {
            relative,
            original: text.clone(),
            text,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.text != self.original
    }
}

/// The entry being renamed, with the text field's current contents. The draft
/// lives until Enter renames it, Escape cancels it, or a reload finds that the
/// entry is gone.
#[derive(Clone, Debug)]
pub struct RenameDraft {
    pub relative: PathBuf,
    pub name: String,
    /// Focus the field on the next frame, once the menu that opened it closed.
    pub focus: bool,
}

/// Per-server state of the Files tab. It survives tab switches and resets when
/// the server folder itself changes.
#[derive(Clone, Debug, Default)]
pub struct FilesState {
    pub root: PathBuf,
    pub relative: PathBuf,
    pub entries: Vec<FileEntry>,
    /// The file the toolbar acts on. Folders are opened with a click instead
    /// of being selected, so only a file can be here.
    pub selected: Option<PathBuf>,
    pub loaded: bool,
    pub error: Option<String>,
    pub editor: Option<FileEditor>,
    pub new_folder_open: bool,
    pub folder_name: String,
    pub rename: Option<RenameDraft>,
    pub pending_delete: Option<PathBuf>,
    /// The install form is open. Keeping its source text lets a refusal show a
    /// toast without making the user retype the path.
    pub install_open: bool,
    pub install_source: String,
    pub install_destination: InstallDestination,
    /// Destination relative path waiting for an explicit Replace click.
    pub install_replace: Option<PathBuf>,
    /// Set when the Files tab is entered, so it re-reads a folder a background
    /// job may have changed while another tab was open.
    pub reload_requested: bool,
    /// A folder-owning job was active on the previous frame; when it ends the
    /// listing is reloaded automatically.
    pub was_busy: bool,
}

impl FilesState {
    /// Binds the view to a server folder. A changed folder starts at the root
    /// with no stale editor or confirmation left over.
    pub fn ensure_root(&mut self, root: &Path) {
        if self.root != root {
            *self = Self {
                root: root.to_path_buf(),
                ..Self::default()
            };
        }
    }

    pub fn reload(&mut self) {
        let listing = list_directory(&self.root, &self.relative);
        self.apply_listing(listing);
    }

    /// Applies a listing returned by the node interface. One code path handles
    /// both local and future remote listings.
    pub fn apply_listing(&mut self, listing: Result<Vec<FileEntry>, String>) {
        match listing {
            Ok(entries) => {
                self.entries = entries;
                self.error = None;
            }
            Err(error) => {
                self.entries.clear();
                self.error = Some(error);
            }
        }
        if self.selected.as_ref().is_some_and(|selected| {
            !self
                .entries
                .iter()
                .any(|entry| entry.kind == EntryKind::File && &entry.relative == selected)
        }) {
            self.selected = None;
        }
        if self.rename.as_ref().is_some_and(|draft| {
            !self
                .entries
                .iter()
                .any(|entry| entry.relative == draft.relative)
        }) {
            self.rename = None;
        }
        self.loaded = true;
    }

    pub fn begin_navigate(&mut self, relative: PathBuf) {
        self.relative = safe_relative(&relative).unwrap_or_default();
        self.selected = None;
        self.editor = None;
        self.rename = None;
        self.pending_delete = None;
        self.new_folder_open = false;
        self.folder_name.clear();
        self.close_install();
    }

    pub fn navigate(&mut self, relative: PathBuf) {
        self.begin_navigate(relative);
        self.reload();
    }

    /// Opens the rename field for one entry and closes every other pending
    /// form, so two actions cannot change the same row.
    pub fn begin_rename(&mut self, relative: PathBuf) {
        let Some(name) = relative
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            return;
        };
        self.rename = Some(RenameDraft {
            relative,
            name,
            focus: true,
        });
        self.pending_delete = None;
        self.new_folder_open = false;
        self.folder_name.clear();
        self.close_install();
    }

    /// Updates the listing after a successful rename without re-reading the
    /// folder, so the scroll offset and the open subfolder stay where they are.
    pub fn apply_rename(&mut self, from: &Path, to: PathBuf) {
        let Some(name) = to
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            return;
        };
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.relative == from) {
            entry.name = name;
            entry.relative = to.clone();
        }
        sort_entries(&mut self.entries);
        if self.selected.as_deref() == Some(from) {
            self.selected = Some(to);
        }
    }

    /// Closes the install form and clears its one-shot confirmation. The
    /// destination choice is kept for the next install; a folder change resets
    /// the whole state instead.
    pub fn close_install(&mut self) {
        self.install_open = false;
        self.install_source.clear();
        self.install_replace = None;
    }
}

/// Accepts only normal components, so absolute paths and `..` cannot escape.
pub fn safe_relative(path: &Path) -> Result<PathBuf, String> {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => clean.push(name),
            Component::CurDir => {}
            _ => return Err("That path is outside the server folder.".to_string()),
        }
    }
    Ok(clean)
}

/// A portable, single-folder name. Rejecting Windows' reserved names and
/// characters here gives the same clear error on every platform.
pub fn validate_name(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter a folder name.".to_string());
    }
    if name == "." || name == ".." {
        return Err("That name is reserved.".to_string());
    }
    if name.chars().any(|c| {
        c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
    }) {
        return Err("Use a name without < > : \" / \\ | ? *.".to_string());
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err("Windows does not allow a name ending in a dot or space.".to_string());
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || (stem.len() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        return Err(format!("\"{name}\" is a reserved Windows name."));
    }
    Ok(())
}

fn display_path(relative: &Path) -> String {
    display_relative(relative)
}

/// Forward-slash display form, independent of the platform separator.
pub fn display_relative(relative: &Path) -> String {
    let clean = safe_relative(relative).unwrap_or_default();
    let parts: Vec<String> = clean
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        "server folder".to_string()
    } else {
        parts.join("/")
    }
}

/// The root `server.properties`, including Windows' case-variant spellings.
/// Nested or differently named files are not the file Settings owns.
pub fn is_server_properties(relative: &Path) -> bool {
    let Ok(clean) = safe_relative(relative) else {
        return false;
    };
    let mut components = clean.components();
    let Some(Component::Normal(name)) = components.next() else {
        return false;
    };
    if components.next().is_some() {
        return false;
    }
    let name = name.to_string_lossy();
    if cfg!(windows) {
        name.eq_ignore_ascii_case("server.properties")
    } else {
        name == "server.properties"
    }
}

/// Cumulative path segments for breadcrumb buttons.
pub fn breadcrumbs(relative: &Path) -> Vec<(String, PathBuf)> {
    let clean = safe_relative(relative).unwrap_or_default();
    let mut path = PathBuf::new();
    clean
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => {
                path.push(name);
                Some((name.to_string_lossy().to_string(), path.clone()))
            }
            _ => None,
        })
        .collect()
}

fn canonical_root(root: &Path) -> Result<PathBuf, String> {
    fs::canonicalize(root).map_err(|error| {
        format!(
            "Could not open the server folder {}: {error}",
            root.display()
        )
    })
}

/// Resolves an existing target and proves it is still inside `root`.
fn resolve_existing(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    let clean = safe_relative(relative)?;
    let root = canonical_root(root)?;
    let target = root.join(&clean);
    let canonical = fs::canonicalize(&target).map_err(|error| {
        format!(
            "Could not open {}: {error}",
            if clean.as_os_str().is_empty() {
                "the server folder".to_string()
            } else {
                display_path(&clean)
            }
        )
    })?;
    if !canonical.starts_with(&root) {
        return Err("That path is outside the server folder.".to_string());
    }
    Ok(canonical)
}

/// Lists one directory, directories first and then names case-insensitively.
pub fn list_directory(root: &Path, relative: &Path) -> Result<Vec<FileEntry>, String> {
    let relative = safe_relative(relative)?;
    let directory = resolve_existing(root, &relative)?;
    let metadata =
        fs::metadata(&directory).map_err(|error| format!("Could not read that folder: {error}"))?;
    if !metadata.is_dir() {
        return Err("That is a file, not a folder.".to_string());
    }

    let mut entries = Vec::new();
    let read = fs::read_dir(&directory)
        .map_err(|error| format!("Could not read {}: {error}", display_path(&relative)))?;
    for item in read {
        let Ok(item) = item else {
            continue;
        };
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        // The installer's half-written temp file and an in-progress chunked
        // upload are implementation details, never server files the user
        // should see or try to edit.
        if name.starts_with(INSTALL_TEMP_PREFIX) || name.starts_with(UPLOAD_TEMP_PREFIX) {
            continue;
        }
        let path = item.path();
        // Follow a symlink only to decide whether it is a folder or a file;
        // opening it later canonicalises again and rejects an outside target.
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        let kind = if metadata.is_dir() {
            EntryKind::Directory
        } else if metadata.is_file() {
            EntryKind::File
        } else {
            continue;
        };
        let mut entry_relative = relative.clone();
        entry_relative.push(&name);
        entries.push(FileEntry {
            name,
            relative: entry_relative,
            kind,
            size: if kind == EntryKind::File {
                metadata.len()
            } else {
                0
            },
            modified: metadata.modified().ok(),
        });
    }

    sort_entries(&mut entries);
    Ok(entries)
}

/// Folders first, then names case-insensitively. One order for a fresh
/// listing and for a row renamed in place.
fn sort_entries(entries: &mut [FileEntry]) {
    entries.sort_by(|a, b| {
        let a_directory = a.kind == EntryKind::Directory;
        let b_directory = b.kind == EntryKind::Directory;
        b_directory
            .cmp(&a_directory)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
}

/// Reads an existing UTF-8 text file. Binary, invalid UTF-8 and oversized
/// files are reported instead of being shown as editable text.
pub fn read_text(root: &Path, relative: &Path) -> Result<String, String> {
    let path = resolve_existing(root, relative)?;
    let metadata =
        fs::metadata(&path).map_err(|error| format!("Could not read that file: {error}"))?;
    if !metadata.is_file() {
        return Err("That is a folder, not a file.".to_string());
    }
    if metadata.len() > MAX_EDIT_BYTES {
        return Err(format!(
            "{} is too large to edit here ({} KiB limit).",
            display_path(relative),
            MAX_EDIT_BYTES / 1024
        ));
    }
    let bytes = fs::read(&path)
        .map_err(|error| format!("Could not read {}: {error}", display_path(relative)))?;
    if bytes.contains(&0) {
        return Err(format!(
            "{} looks like a binary file.",
            display_path(relative)
        ));
    }
    String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8 text.", display_path(relative)))
}

/// Saves an existing text file in place, but only when it still contains
/// `expected` or the new text already matches what is on disk. The target is
/// canonicalised again, and Settings, a plugin or another editor may have
/// changed the file while it was open; overwriting that would lose it.
pub fn write_text_checked(
    root: &Path,
    relative: &Path,
    expected: &str,
    text: &str,
) -> Result<(), String> {
    let path = resolve_existing(root, relative)?;
    let metadata =
        fs::metadata(&path).map_err(|error| format!("Could not read that file: {error}"))?;
    if !metadata.is_file() {
        return Err("That is a folder, not a file.".to_string());
    }
    if text.len() as u64 > MAX_EDIT_BYTES {
        return Err(format!(
            "The edited {} is larger than the {} MiB editor limit and was not saved.",
            display_path(relative),
            MAX_EDIT_BYTES / (1024 * 1024)
        ));
    }
    let current = fs::read_to_string(&path).map_err(|error| {
        format!(
            "Could not re-read {} before saving: {error}",
            display_path(relative)
        )
    })?;
    if current != expected && current != text {
        return Err(format!(
            "{} changed on disk since it was opened. Use Reload file to load the new content, or close and reopen the editor.",
            display_path(relative)
        ));
    }
    fs::write(&path, text).map_err(|error| {
        with_storage_hint(format!(
            "Could not save {}: {error}",
            display_path(relative)
        ))
    })
}

/// Reads one bounded chunk of an existing file inside the server folder.
/// Returns `(bytes, total_size, eof)`. The path is canonicalised and checked
/// against the server root, and files above [`MAX_TRANSFER_BYTES`] are refused.
pub fn read_chunk(
    root: &Path,
    relative: &Path,
    offset: u64,
    max_bytes: u32,
) -> Result<(Vec<u8>, u64, bool), String> {
    let path = resolve_existing(root, relative)?;
    let metadata =
        fs::metadata(&path).map_err(|error| format!("Could not read that file: {error}"))?;
    if !metadata.is_file() {
        return Err("That is a folder, not a file.".to_string());
    }
    let total = metadata.len();
    if total > MAX_TRANSFER_BYTES {
        return Err(format!(
            "{} is larger than the {} MiB transfer limit.",
            display_path(relative),
            MAX_TRANSFER_BYTES / (1024 * 1024)
        ));
    }
    if offset > total {
        return Err("The download offset is past the end of the file.".to_string());
    }
    let limit = (max_bytes as usize).clamp(1, TRANSFER_CHUNK_BYTES);
    let want = ((total - offset) as usize).min(limit);
    let mut file = fs::File::open(&path)
        .map_err(|error| format!("Could not open {}: {error}", display_path(relative)))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| format!("Could not seek {}: {error}", display_path(relative)))?;
    let mut data = vec![0u8; want];
    let mut read_total = 0;
    while read_total < want {
        let read = file
            .read(&mut data[read_total..])
            .map_err(|error| format!("Could not read {}: {error}", display_path(relative)))?;
        if read == 0 {
            break;
        }
        read_total += read;
    }
    data.truncate(read_total);
    let eof = offset + read_total as u64 >= total;
    Ok((data, total, eof))
}

/// Writes one chunk of a chunked upload into a hidden temp file inside the
/// server folder. The destination path is validated on every chunk, the temp
/// file must grow in exact offset order, and the final chunk atomically swaps
/// the completed file into place. Any failure removes the temp file.
pub fn write_chunk(
    root: &Path,
    relative: &Path,
    upload_id: &str,
    offset: u64,
    data: &[u8],
    total: u64,
    last: bool,
) -> Result<u64, String> {
    if upload_id.len() < 8
        || upload_id.len() > 64
        || !upload_id
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return Err("The upload id is not valid.".to_string());
    }
    let root = canonical_root(root)?;
    let temp = root.join(format!("{UPLOAD_TEMP_PREFIX}{upload_id}.part"));
    let backup = root.join(format!("{UPLOAD_TEMP_PREFIX}{upload_id}.old"));
    let result = (|| -> Result<u64, String> {
        let clean = safe_relative(relative)?;
        let name = clean
            .file_name()
            .ok_or_else(|| "Choose a file name for the upload.".to_string())?
            .to_string_lossy()
            .into_owned();
        validate_name(&name)?;
        if total > MAX_TRANSFER_BYTES {
            return Err(format!(
                "That file is larger than the {} MiB transfer limit.",
                MAX_TRANSFER_BYTES / (1024 * 1024)
            ));
        }
        if data.len() > TRANSFER_CHUNK_BYTES {
            return Err(format!(
                "The upload chunk is larger than the {} KiB limit.",
                TRANSFER_CHUNK_BYTES / 1024
            ));
        }
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or_else(|| "The upload offset is not valid.".to_string())?;
        if end > total {
            return Err("The upload chunk goes past the declared file size.".to_string());
        }
        if last && end != total {
            return Err(
                "The final upload chunk does not match the declared file size.".to_string(),
            );
        }

        let parent_relative = clean.parent().unwrap_or_else(|| Path::new(""));
        let parent = resolve_existing(&root, parent_relative)?;
        let metadata = fs::metadata(&parent)
            .map_err(|error| format!("Could not read that folder: {error}"))?;
        if !metadata.is_dir() {
            return Err("That is a file, not a folder.".to_string());
        }
        let destination = parent.join(&name);
        if let Ok(existing) = fs::symlink_metadata(&destination) {
            if existing.is_dir() {
                return Err(format!("\"{name}\" is a folder, not a file."));
            }
            let canonical = fs::canonicalize(&destination)
                .map_err(|error| format!("Could not verify {name}: {error}"))?;
            if !canonical.starts_with(&root) {
                return Err("That path is outside the server folder.".to_string());
            }
        }

        if offset == 0 {
            let mut file = fs::File::create(&temp)
                .map_err(|error| format!("Could not start the upload for {name}: {error}"))?;
            file.write_all(data)
                .and_then(|()| file.sync_all())
                .map_err(|error| format!("Could not write the upload for {name}: {error}"))?;
        } else {
            let mut file = fs::OpenOptions::new()
                .append(true)
                .open(&temp)
                .map_err(|_| {
                    "The upload session is no longer active. Start the upload again.".to_string()
                })?;
            let current = file
                .metadata()
                .map_err(|error| format!("Could not check the upload for {name}: {error}"))?
                .len();
            if current != offset {
                return Err(
                    "The upload chunk arrived out of order. Start the upload again.".to_string(),
                );
            }
            file.write_all(data)
                .and_then(|()| file.sync_all())
                .map_err(|error| format!("Could not write the upload for {name}: {error}"))?;
        }
        if !last {
            return Ok(end);
        }
        if destination.exists() {
            let _ = fs::remove_file(&backup);
            fs::rename(&destination, &backup)
                .map_err(|error| format!("Could not replace {name}: {error}"))?;
            if let Err(error) = fs::rename(&temp, &destination) {
                let restored = fs::rename(&backup, &destination).is_ok();
                return Err(if restored {
                    format!("Could not replace {name}: {error}. The old file was kept.")
                } else {
                    format!(
                        "Could not replace {name}: {error}. The old file is at {}.",
                        backup.display()
                    )
                });
            }
            let _ = fs::remove_file(&backup);
        } else {
            fs::rename(&temp, &destination)
                .map_err(|error| format!("Could not finish the upload for {name}: {error}"))?;
        }
        Ok(total)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(with_storage_hint)
}

/// Creates a new folder or accepts an existing empty folder. Used when a
/// server is moved to another node, so files never mix with foreign content.
pub fn ensure_empty_folder(dir: &Path) -> Result<(), String> {
    if dir.exists() {
        let metadata = fs::metadata(dir)
            .map_err(|error| format!("Could not read {}: {error}", dir.display()))?;
        if !metadata.is_dir() {
            return Err(format!("{} is a file, not a folder.", dir.display()));
        }
        let mut entries = fs::read_dir(dir)
            .map_err(|error| format!("Could not read {}: {error}", dir.display()))?;
        if entries.next().is_some() {
            return Err(format!(
                "The folder {} is not empty. Choose a new or empty folder.",
                dir.display()
            ));
        }
        return Ok(());
    }
    fs::create_dir_all(dir).map_err(|error| format!("Could not create {}: {error}", dir.display()))
}

/// Creates one folder directly inside the current directory.
pub fn create_directory(root: &Path, parent: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    validate_name(name)?;
    let parent = safe_relative(parent)?;
    let parent_path = resolve_existing(root, &parent)?;
    let metadata = fs::metadata(&parent_path)
        .map_err(|error| format!("Could not read that folder: {error}"))?;
    if !metadata.is_dir() {
        return Err("That is a file, not a folder.".to_string());
    }
    let mut relative = parent.clone();
    relative.push(name);
    let target = parent_path.join(name);
    if target.exists() {
        return Err(format!("\"{name}\" already exists."));
    }
    fs::create_dir(&target).map_err(|error| {
        with_storage_hint(format!(
            "Could not create folder {}: {error}",
            display_relative(&relative)
        ))
    })?;
    let root = canonical_root(root)?;
    let canonical = fs::canonicalize(&target)
        .map_err(|error| format!("Could not verify the new folder: {error}"))?;
    if !canonical.starts_with(&root) {
        let _ = fs::remove_dir(&target);
        return Err("That path is outside the server folder.".to_string());
    }
    Ok(relative)
}

/// Renames one existing file or folder in its own folder. Only the last path
/// segment changes; the parent is resolved and checked first, so `..`, a
/// separator, or an absolute name cannot move anything. An existing target is
/// refused before the rename and again by the no-replace move.
pub fn rename_entry(root: &Path, relative: &Path, new_name: &str) -> Result<PathBuf, String> {
    let clean = safe_relative(relative)?;
    let file_name = clean
        .file_name()
        .ok_or_else(|| "The server folder cannot be renamed here.".to_string())?;
    let old_name = file_name.to_string_lossy().into_owned();
    let new_name = new_name.trim();
    if new_name.is_empty() {
        return Err("Enter a new name.".to_string());
    }
    validate_name(new_name)?;
    let parent = clean.parent().unwrap_or_else(|| Path::new(""));
    let root = canonical_root(root)?;
    let parent_path = resolve_existing(&root, parent)?;
    // Follow the entry once to prove it does not point outside the server.
    // The rename itself still acts on the name in its parent, so a link is
    // renamed, never its target.
    resolve_existing(&root, &clean)?;
    if new_name == old_name {
        return Ok(clean);
    }
    let source = parent_path.join(file_name);
    let target = parent_path.join(new_name);
    let mut renamed = parent.to_path_buf();
    renamed.push(new_name);
    if fs::symlink_metadata(&target).is_ok() {
        // Windows compares names without case. Allow a case-only rename of
        // this same entry, but never let one entry replace another.
        let same_entry = matches!(
            (fs::canonicalize(&source), fs::canonicalize(&target)),
            (Ok(source), Ok(target)) if source == target
        );
        let case_only = old_name != new_name && old_name.eq_ignore_ascii_case(new_name);
        if !(same_entry && case_only) {
            return Err(name_exists_error(new_name));
        }
    }
    match rename_no_replace(&source, &target) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(name_exists_error(new_name));
        }
        Err(error) => {
            return Err(format!(
                "Could not rename {}: {error}",
                display_path(&clean)
            ));
        }
    }
    resolve_existing(&root, &renamed)?;
    Ok(renamed)
}

fn name_exists_error(name: &str) -> String {
    format!("\"{name}\" already exists in this folder. Choose another name.")
}

/// Moves a name without replacing anything. Windows exposes this directly;
/// elsewhere the caller's existence check is repeated immediately before the
/// rename, which is the strongest portable no-replace move for folders.
#[cfg(windows)]
fn rename_no_replace(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    let source = wide(source);
    let target = wide(target);
    // Omitting MOVEFILE_REPLACE_EXISTING makes Windows refuse an existing
    // target instead of replacing it.
    let moved = unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if moved == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn rename_no_replace(source: &Path, target: &Path) -> std::io::Result<()> {
    if fs::symlink_metadata(target).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "the target already exists",
        ));
    }
    fs::rename(source, target)
}

/// Deletes one file. Folders are deliberately not recursive here.
pub fn delete_file(root: &Path, relative: &Path) -> Result<(), String> {
    let clean = safe_relative(relative)?;
    let root = canonical_root(root)?;
    // Prove the full entry resolves inside, while removing the entry from a
    // canonical parent. Removing the canonical target would delete a symlink's
    // target instead of unlinking the symlink itself.
    resolve_existing(&root, &clean)?;
    let parent = clean.parent().unwrap_or_else(|| Path::new(""));
    let name = clean
        .file_name()
        .ok_or_else(|| "Only files can be deleted here.".to_string())?;
    let path = resolve_existing(&root, parent)?.join(name);
    let metadata =
        fs::metadata(&path).map_err(|error| format!("Could not read that file: {error}"))?;
    if !metadata.is_file() {
        return Err("Only files can be deleted here.".to_string());
    }
    fs::remove_file(&path)
        .map_err(|error| format!("Could not delete {}: {error}", display_path(relative)))
}

/// Deletes one file or folder inside the server folder. Folders are removed
/// recursively, but every step stays under the canonical server root and the
/// root itself cannot be deleted.
pub fn delete_entry(root: &Path, relative: &Path) -> Result<(), String> {
    let clean = safe_relative(relative)?;
    if clean.as_os_str().is_empty() {
        return Err("The server folder itself cannot be deleted.".to_string());
    }
    let root = canonical_root(root)?;
    resolve_existing(&root, &clean)?;
    let parent = clean.parent().unwrap_or_else(|| Path::new(""));
    let name = clean
        .file_name()
        .ok_or_else(|| "Choose a file or folder to delete.".to_string())?;
    let path = resolve_existing(&root, parent)?.join(name);
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| format!("Could not read {}: {error}", display_path(&clean)))?;
    let result = if metadata.file_type().is_symlink() || metadata.is_file() {
        fs::remove_file(&path)
    } else if metadata.is_dir() {
        fs::remove_dir_all(&path)
    } else {
        return Err(format!(
            "{} is not a file or folder that can be deleted here.",
            display_path(&clean)
        ));
    };
    result.map_err(|error| format!("Could not delete {}: {error}", display_path(&clean)))
}

/// Creates the directory chain for a relative path inside `root`, checking each
/// existing step for symlinks and canonical containment before continuing.
fn ensure_directory_path(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    let clean = safe_relative(relative)?;
    let mut current = root.to_path_buf();
    for component in clean.components() {
        let Component::Normal(name) = component else {
            return Err("That path is outside the server folder.".to_string());
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err("That path is outside the server folder.".to_string());
                }
                if !metadata.is_dir() {
                    return Err(format!("{} is a file, not a folder.", display_path(&clean)));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|error| {
                    format!("Could not create folder {}: {error}", display_path(&clean))
                })?;
            }
            Err(error) => {
                return Err(format!(
                    "Could not open folder {}: {error}",
                    display_path(&clean)
                ));
            }
        }
        let canonical = fs::canonicalize(&current)
            .map_err(|error| format!("Could not open folder {}: {error}", display_path(&clean)))?;
        if !canonical.starts_with(root) {
            return Err("That path is outside the server folder.".to_string());
        }
    }
    Ok(current)
}

/// Validates one ZIP entry name and returns its relative path. Backslashes,
/// absolute paths, drive prefixes and parent components are refused before the
/// archive is extracted anywhere.
fn zip_entry_path(name: &str) -> Result<PathBuf, String> {
    if name.is_empty() {
        return Err("The ZIP archive contains an empty path.".to_string());
    }
    if name.contains('\\') || name.starts_with('/') || name.contains(':') {
        return Err(format!(
            "The ZIP archive contains a path outside the server folder: {name}"
        ));
    }
    let mut path = PathBuf::new();
    for segment in name.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(format!(
                "The ZIP archive contains a path outside the server folder: {name}"
            ));
        }
        validate_name(segment).map_err(|error| {
            format!("The ZIP archive contains an invalid entry name {name}: {error}")
        })?;
        path.push(segment);
    }
    if path.as_os_str().is_empty() {
        return Err(format!("The ZIP archive contains an empty path: {name}"));
    }
    Ok(path)
}

/// Extracts an uploaded ZIP archive into `destination` inside the server
/// folder. Entry names are checked first, symlinks are refused and every
/// destination folder is re-checked against the canonical root. A damaged or
/// non-ZIP file gives a clear error before anything is written.
pub fn extract_zip(
    root: &Path,
    archive_relative: &Path,
    destination: &Path,
) -> Result<ZipExtractResult, String> {
    let root = canonical_root(root)?;
    let archive_relative = safe_relative(archive_relative)?;
    if archive_relative.as_os_str().is_empty() {
        return Err("Choose a ZIP file to extract.".to_string());
    }
    if !archive_relative
        .to_string_lossy()
        .to_ascii_lowercase()
        .ends_with(".zip")
    {
        return Err("Only .zip files can be extracted.".to_string());
    }
    let archive_path = resolve_existing(&root, &archive_relative)?;
    let metadata = fs::metadata(&archive_path).map_err(|error| {
        format!(
            "Could not read {}: {error}",
            display_path(&archive_relative)
        )
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "{} is a folder, not a ZIP file.",
            display_path(&archive_relative)
        ));
    }
    let destination_clean = safe_relative(destination)?;
    ensure_directory_path(&root, &destination_clean)?;
    let archive_name = display_path(&archive_relative);
    let file = fs::File::open(&archive_path)
        .map_err(|error| format!("Could not open {archive_name}: {error}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|error| {
        format!("The ZIP archive {archive_name} is damaged or not a ZIP file: {error}")
    })?;
    if archive.len() > MAX_EXTRACT_ENTRIES {
        return Err(format!(
            "The ZIP archive {archive_name} has too many entries ({} limit).",
            MAX_EXTRACT_ENTRIES
        ));
    }
    let mut planned_bytes: u64 = 0;
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|error| format!("The ZIP archive {archive_name} is damaged: {error}"))?;
        zip_entry_path(entry.name())?;
        if entry
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            return Err(format!(
                "The ZIP archive {archive_name} contains a symbolic link: {} Extract refused.",
                entry.name()
            ));
        }
        planned_bytes = planned_bytes
            .checked_add(entry.size())
            .filter(|total| *total <= MAX_EXTRACT_BYTES)
            .ok_or_else(|| {
                format!(
                    "The ZIP archive {archive_name} expands to more than the {} MiB extraction limit.",
                    MAX_EXTRACT_BYTES / (1024 * 1024)
                )
            })?;
    }
    let mut entries: u32 = 0;
    let mut bytes: u64 = 0;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("The ZIP archive {archive_name} is damaged: {error}"))?;
        let relative = zip_entry_path(entry.name())?;
        let target_relative = destination_clean.join(&relative);
        if entry.is_dir() {
            ensure_directory_path(&root, &target_relative)?;
            continue;
        }
        let parent_rel = target_relative
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let parent = ensure_directory_path(&root, &parent_rel)?;
        let Some(file_name) = target_relative.file_name() else {
            return Err(format!(
                "The ZIP archive {archive_name} contains an invalid entry name: {}",
                entry.name()
            ));
        };
        let target = parent.join(file_name);
        if let Ok(existing) = fs::symlink_metadata(&target) {
            if existing.file_type().is_symlink() {
                return Err(format!(
                    "Refusing to overwrite symbolic link {} while extracting {archive_name}.",
                    display_path(&target_relative)
                ));
            }
            if existing.is_dir() {
                return Err(format!(
                    "{} is a folder and cannot be replaced by a file from {archive_name}.",
                    display_path(&target_relative)
                ));
            }
        }
        let mut out = fs::File::create(&target).map_err(|error| {
            with_storage_hint(format!(
                "Could not extract {}: {error}",
                display_path(&target_relative)
            ))
        })?;
        let remaining = MAX_EXTRACT_BYTES.saturating_sub(bytes);
        let copied =
            std::io::copy(&mut (&mut entry).take(remaining + 1), &mut out).map_err(|error| {
                with_storage_hint(format!(
                    "Could not extract {} from {archive_name}: {error}",
                    display_path(&target_relative)
                ))
            })?;
        if copied > remaining {
            return Err(format!(
                "The ZIP archive {archive_name} expands to more than the {} MiB extraction limit.",
                MAX_EXTRACT_BYTES / (1024 * 1024)
            ));
        }
        bytes += copied;
        entries += 1;
    }
    Ok(ZipExtractResult {
        destination: destination_clean,
        entries,
        bytes,
    })
}

/// Why an install was refused, or what failed while copying it. The variants
/// carry enough detail for an honest toast rather than a generic failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallError {
    Source {
        path: PathBuf,
        detail: String,
    },
    SourceNotAFile(PathBuf),
    UnsupportedType {
        name: String,
        destination: InstallDestination,
    },
    UnsafeName(String),
    TooLarge {
        size: u64,
        max: u64,
    },
    Exists(PathBuf),
    OutsideRoot,
    Io(String),
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source { path, detail } => {
                write!(
                    f,
                    "Could not read the source file {}: {detail}",
                    path.display()
                )
            }
            Self::SourceNotAFile(path) => {
                write!(
                    f,
                    "{} is not a file, so it cannot be installed.",
                    path.display()
                )
            }
            Self::UnsupportedType { name, destination } => match destination {
                InstallDestination::Plugins => {
                    write!(f, "Plugins must be .jar files; {name} is not a .jar.")
                }
                InstallDestination::Mods => {
                    write!(f, "Mods must be .jar or .zip files; {name} is neither.")
                }
            },
            Self::UnsafeName(reason) => f.write_str(reason),
            Self::TooLarge { size, max } => write!(
                f,
                "That file is {} MiB; installing is limited to {} MiB.",
                size.div_ceil(1024 * 1024),
                max / (1024 * 1024)
            ),
            Self::Exists(relative) => write!(
                f,
                "{} already exists. Confirm replacing it.",
                display_relative(relative)
            ),
            Self::OutsideRoot => f.write_str("That destination is outside the server folder."),
            Self::Io(message) => match storage_full_hint(message) {
                Some(hint) => write!(f, "{message} {hint}"),
                None => f.write_str(message),
            },
        }
    }
}

/// A validated install. The UI previews it, then hands it to a background job.
#[derive(Clone, Debug)]
pub struct InstallPlan {
    /// Canonical server folder, checked again by the copy job.
    pub root: PathBuf,
    pub source: PathBuf,
    /// Server-relative destination, e.g. `plugins/My Plugin.jar`.
    pub relative: PathBuf,
    pub destination_kind: InstallDestination,
    pub overwrite: bool,
}

impl InstallPlan {
    pub fn file_name(&self) -> String {
        self.relative
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// Makes a source file name safe for a child of plugins/ or mods/. Path
/// separators and characters Windows cannot store become `_`; trailing dots
/// and spaces are removed. A result that is empty or a reserved device name
/// is refused rather than guessed at.
pub fn sanitize_install_name(raw: &str) -> Result<String, InstallError> {
    let mut cleaned = String::with_capacity(raw.len());
    for character in raw.trim().chars() {
        if character.is_control()
            || matches!(
                character,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            )
        {
            cleaned.push('_');
        } else {
            cleaned.push(character);
        }
    }
    let cleaned = cleaned
        .trim()
        .trim_end_matches([' ', '.'])
        .trim()
        .to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return Err(InstallError::UnsafeName(
            "The source file name is empty after sanitizing.".to_string(),
        ));
    }
    validate_name(&cleaned).map_err(InstallError::UnsafeName)?;
    Ok(cleaned)
}

/// Builds the only kind of destination the installer accepts: exactly one
/// sanitized name directly under plugins/ or mods/. Any separator, parent
/// component or absolute prefix is refused here as a second line of defence.
pub fn destination_relative(
    destination: InstallDestination,
    name: &str,
) -> Result<PathBuf, InstallError> {
    let clean = safe_relative(Path::new(name)).map_err(|_| InstallError::OutsideRoot)?;
    let mut components = clean.components();
    let Some(Component::Normal(only)) = components.next() else {
        return Err(InstallError::OutsideRoot);
    };
    if components.next().is_some() {
        return Err(InstallError::OutsideRoot);
    }
    let mut relative = PathBuf::from(destination.folder());
    relative.push(only);
    Ok(relative)
}

/// Canonicalises an existing plugins/ or mods/ folder and proves it is still
/// inside the server root. A missing folder is safe because it is joined under
/// that canonical root and created by the copy job.
fn install_parent(root: &Path, parent: &Path) -> Result<PathBuf, InstallError> {
    let path = root.join(parent);
    if !path.exists() {
        return Ok(path);
    }
    let metadata = fs::metadata(&path).map_err(|error| {
        InstallError::Io(format!(
            "Could not read the install folder {}: {error}",
            display_relative(parent)
        ))
    })?;
    if !metadata.is_dir() {
        return Err(InstallError::Io(format!(
            "{} is a file, not an install folder.",
            display_relative(parent)
        )));
    }
    let canonical = fs::canonicalize(&path).map_err(|error| {
        InstallError::Io(format!(
            "Could not verify the install folder {}: {error}",
            display_relative(parent)
        ))
    })?;
    if !canonical.starts_with(root) {
        return Err(InstallError::OutsideRoot);
    }
    Ok(canonical)
}

/// Validates a source path and produces the plan shown to the user. This reads
/// metadata only; the actual copy happens in a background job.
pub fn plan_install(
    root: &Path,
    source: &Path,
    destination: InstallDestination,
    overwrite: bool,
) -> Result<InstallPlan, InstallError> {
    if source.as_os_str().is_empty() {
        return Err(InstallError::Source {
            path: source.to_path_buf(),
            detail: "Enter a source file path.".to_string(),
        });
    }
    let metadata = fs::metadata(source).map_err(|error| InstallError::Source {
        path: source.to_path_buf(),
        detail: error.to_string(),
    })?;
    if !metadata.is_file() {
        return Err(InstallError::SourceNotAFile(source.to_path_buf()));
    }
    let raw_name = source
        .file_name()
        .ok_or_else(|| InstallError::UnsafeName("The source path has no file name.".to_string()))?
        .to_str()
        .ok_or_else(|| {
            InstallError::UnsafeName("The source file name is not valid UTF-8.".to_string())
        })?;
    let name = sanitize_install_name(raw_name)?;
    let extension = Path::new(&name)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("");
    if !destination.accepts(extension) {
        return Err(InstallError::UnsupportedType { name, destination });
    }
    if metadata.len() > MAX_INSTALL_BYTES {
        return Err(InstallError::TooLarge {
            size: metadata.len(),
            max: MAX_INSTALL_BYTES,
        });
    }
    let relative = destination_relative(destination, &name)?;
    let root = canonical_root(root).map_err(InstallError::Io)?;
    let parent_relative = relative.parent().ok_or(InstallError::OutsideRoot)?;
    let parent = install_parent(&root, parent_relative)?;
    let destination_path = parent.join(relative.file_name().ok_or(InstallError::OutsideRoot)?);
    if destination_path.is_dir() {
        return Err(InstallError::Io(format!(
            "{} is a folder, not a file, so it cannot be replaced.",
            display_relative(&relative)
        )));
    }
    if !overwrite && destination_path.exists() {
        return Err(InstallError::Exists(relative));
    }
    Ok(InstallPlan {
        root,
        source: source.to_path_buf(),
        relative,
        destination_kind: destination,
        overwrite,
    })
}

/// Removes an unswapped temp file even if a panic unwinds the copy job.
struct TempGuard {
    path: PathBuf,
    keep: bool,
}

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, keep: false }
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Copies a planned plugin or mod in bounded chunks. The bytes land in a
/// hidden temp file in the destination folder and are synced before a rename
/// makes them visible under the real name; a failure removes the temp and
/// puts an existing destination back. If that rollback itself fails, the error
/// names the retained backup. Runs on a job thread, never the UI thread.
pub fn copy_install(
    plan: &InstallPlan,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<(), InstallError> {
    copy_install_inner(plan, progress, None)
}

/// The copy seam also accepts an injected reader so the mid-copy failure path
/// can be tested without a real disk error.
fn copy_install_inner(
    plan: &InstallPlan,
    progress: &mut dyn FnMut(f32, &str),
    injected_reader: Option<&mut dyn Read>,
) -> Result<(), InstallError> {
    // Rebuild the destination from the canonical server root and the safe
    // relative path before creating any parent folder; a tampered plan must not
    // create a directory outside the server.
    let root = canonical_root(&plan.root).map_err(InstallError::Io)?;
    let relative = safe_relative(&plan.relative).map_err(|_| InstallError::OutsideRoot)?;
    let parent_relative = relative.parent().ok_or(InstallError::OutsideRoot)?;
    let parent = root.join(parent_relative);
    if !parent.starts_with(&root) {
        return Err(InstallError::OutsideRoot);
    }
    let parent = match fs::symlink_metadata(&parent) {
        Ok(metadata) => {
            // A symlink/junction is resolved and checked below; a file is not
            // an install folder. A dangling link must not be followed into a
            // newly created outside target.
            if !metadata.is_dir() && !metadata.file_type().is_symlink() {
                return Err(InstallError::Io(format!(
                    "{} is a file, not an install folder.",
                    display_relative(parent_relative)
                )));
            }
            let canonical = fs::canonicalize(&parent).map_err(|error| {
                InstallError::Io(format!(
                    "Could not open the install folder {}: {error}",
                    display_relative(parent_relative)
                ))
            })?;
            if !canonical.starts_with(&root) {
                return Err(InstallError::OutsideRoot);
            }
            canonical
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(&parent).map_err(|error| {
                InstallError::Io(format!(
                    "Could not create the {} install folder: {error}",
                    plan.destination_kind.folder()
                ))
            })?;
            let canonical = fs::canonicalize(&parent).map_err(|error| {
                InstallError::Io(format!("Could not verify the install folder: {error}"))
            })?;
            if !canonical.starts_with(&root) {
                let _ = fs::remove_dir(&parent);
                return Err(InstallError::OutsideRoot);
            }
            canonical
        }
        Err(error) => {
            return Err(InstallError::Io(format!(
                "Could not read the install folder: {error}"
            )))
        }
    };
    let name = relative
        .file_name()
        .ok_or_else(|| InstallError::UnsafeName("The destination has no file name.".to_string()))?;
    let destination = parent.join(name);
    let name_display = name.to_string_lossy();
    if destination.is_dir() {
        return Err(InstallError::Io(format!(
            "{} is a folder, not a file, so it cannot be replaced.",
            display_relative(&plan.relative)
        )));
    }
    if !plan.overwrite && destination.exists() {
        return Err(InstallError::Exists(plan.relative.clone()));
    }
    let source_metadata = fs::metadata(&plan.source).map_err(|error| InstallError::Source {
        path: plan.source.clone(),
        detail: error.to_string(),
    })?;
    if !source_metadata.is_file() {
        return Err(InstallError::SourceNotAFile(plan.source.clone()));
    }
    if source_metadata.len() > MAX_INSTALL_BYTES {
        return Err(InstallError::TooLarge {
            size: source_metadata.len(),
            max: MAX_INSTALL_BYTES,
        });
    }

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp = parent.join(format!(
        "{INSTALL_TEMP_PREFIX}{}-{nonce}.tmp",
        std::process::id()
    ));
    let backup = parent.join(format!(
        ".crafthost-backup-{}-{nonce}.tmp",
        std::process::id()
    ));
    let mut guard = TempGuard::new(temp.clone());

    {
        let mut source_file = if injected_reader.is_some() {
            None
        } else {
            Some(
                fs::File::open(&plan.source).map_err(|error| InstallError::Source {
                    path: plan.source.clone(),
                    detail: error.to_string(),
                })?,
            )
        };
        let source: &mut dyn Read = match injected_reader {
            Some(reader) => reader,
            None => match source_file.as_mut() {
                Some(file) => file,
                None => {
                    return Err(InstallError::Source {
                        path: plan.source.clone(),
                        detail: "the source file was not opened".to_string(),
                    });
                }
            },
        };
        let mut target = fs::File::create(&temp).map_err(|error| {
            InstallError::Io(format!(
                "Could not create a temporary file next to {}: {error}",
                display_relative(&plan.relative)
            ))
        })?;
        let total = source_metadata.len().max(1);
        let mut copied = 0u64;
        let mut buffer = vec![0u8; 1024 * 1024];
        loop {
            let read = source.read(&mut buffer).map_err(|error| {
                InstallError::Io(format!("Could not read the source file: {error}"))
            })?;
            if read == 0 {
                break;
            }
            copied += read as u64;
            if copied > MAX_INSTALL_BYTES {
                return Err(InstallError::TooLarge {
                    size: copied,
                    max: MAX_INSTALL_BYTES,
                });
            }
            target.write_all(&buffer[..read]).map_err(|error| {
                InstallError::Io(format!(
                    "Could not write to the temporary install file: {error}"
                ))
            })?;
            let fraction = (copied as f32 / total as f32).clamp(0.0, 0.98);
            progress(fraction, &format!("Copying {name_display}"));
        }
        target.sync_all().map_err(|error| {
            InstallError::Io(format!(
                "Could not flush the temporary install file: {error}"
            ))
        })?;
    }

    if plan.overwrite && destination.exists() {
        fs::rename(&destination, &backup).map_err(|error| {
            InstallError::Io(format!(
                "Could not set aside the old {}: {error}",
                display_relative(&plan.relative)
            ))
        })?;
        if let Err(error) = fs::rename(&temp, &destination) {
            let restored = fs::rename(&backup, &destination).is_ok();
            return Err(InstallError::Io(if restored {
                format!(
                    "Could not replace {}: {error}. The old file was kept.",
                    display_relative(&plan.relative)
                )
            } else {
                format!(
                    "Could not replace {}: {error}. The old file is at {}.",
                    display_relative(&plan.relative),
                    backup.display()
                )
            }));
        }
        let _ = fs::remove_file(&backup);
        guard.keep = true;
    } else {
        // A hard link is an atomic no-overwrite publish where the filesystem
        // supports it. Fall back to rename only after rechecking, which keeps
        // Windows' own no-replace rename behaviour.
        match fs::hard_link(&temp, &destination) {
            Ok(()) => {
                let _ = fs::remove_file(&temp);
                guard.keep = true;
            }
            Err(_) if destination.exists() => {
                return Err(InstallError::Exists(plan.relative.clone()));
            }
            Err(_) => {
                fs::rename(&temp, &destination).map_err(|error| {
                    if destination.exists() {
                        InstallError::Exists(plan.relative.clone())
                    } else {
                        InstallError::Io(format!(
                            "Could not move the completed file into {}: {error}",
                            display_relative(&plan.relative)
                        ))
                    }
                })?;
                guard.keep = true;
            }
        }
    }
    progress(1.0, &format!("Installed {name_display}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(tag: &str) -> (Scratch, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("crafthost-files-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        (Scratch(dir.clone()), dir)
    }

    #[test]
    fn relative_paths_accept_only_components_inside_the_root() {
        assert_eq!(
            safe_relative(Path::new("plugins/config")).unwrap(),
            PathBuf::from("plugins/config")
        );
        assert_eq!(
            safe_relative(Path::new("./plugins/./config")).unwrap(),
            PathBuf::from("plugins/config")
        );
        assert!(safe_relative(Path::new("../outside")).is_err());
        assert!(safe_relative(Path::new("plugins/../outside")).is_err());
        assert!(safe_relative(Path::new("/outside")).is_err());
        assert_eq!(safe_relative(Path::new("")).unwrap(), PathBuf::new());
    }

    #[test]
    fn folder_names_reject_portable_windows_traps() {
        for valid in ["configs", "my world", "plug-ins_2", ".hidden"] {
            assert!(validate_name(valid).is_ok(), "{valid} should be valid");
        }
        for invalid in ["", "   ", ".", "..", "a/b", "a\\b", "a:b", "bad*", "trail."] {
            assert!(
                validate_name(invalid).is_err(),
                "{invalid:?} should be rejected"
            );
        }
        for reserved in ["CON", "nul.txt", "Com1", "LPT9.log", "conin$"] {
            assert!(
                validate_name(reserved).is_err(),
                "{reserved:?} should be reserved"
            );
        }
    }

    #[test]
    fn listing_puts_folders_first_and_reports_sizes() {
        let (_scratch, root) = scratch("listing");
        fs::create_dir(root.join("plugins")).unwrap();
        fs::write(root.join("b.txt"), b"two").unwrap();
        fs::write(root.join("A.txt"), b"one!").unwrap();

        let entries = list_directory(&root, Path::new("")).unwrap();
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["plugins", "A.txt", "b.txt"]);
        assert_eq!(entries[0].kind, EntryKind::Directory);
        assert_eq!(entries[1].kind, EntryKind::File);
        assert_eq!(entries[1].size, 4);
        assert_eq!(entries[1].relative, PathBuf::from("A.txt"));
        assert!(entries[1].modified.is_some());

        fs::write(root.join(".crafthost-install-1.tmp"), b"partial").unwrap();
        let names: Vec<String> = list_directory(&root, Path::new(""))
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert!(!names
            .iter()
            .any(|name| name.starts_with(INSTALL_TEMP_PREFIX)));
    }

    #[test]
    fn text_reading_refuses_binary_invalid_utf8_oversized_and_folders() {
        let (_scratch, root) = scratch("reading");
        fs::write(root.join("ok.yml"), b"enabled: true\n").unwrap();
        fs::write(root.join("binary.dat"), [0xff, 0x00, 0x41]).unwrap();
        fs::write(root.join("invalid.dat"), [0xc3, 0x28]).unwrap();
        fs::write(
            root.join("big.txt"),
            vec![b'a'; MAX_EDIT_BYTES as usize + 1],
        )
        .unwrap();
        fs::create_dir(root.join("plugins")).unwrap();

        assert_eq!(
            read_text(&root, Path::new("ok.yml")).unwrap(),
            "enabled: true\n"
        );
        assert!(read_text(&root, Path::new("binary.dat"))
            .unwrap_err()
            .contains("binary"));
        assert!(read_text(&root, Path::new("invalid.dat"))
            .unwrap_err()
            .contains("UTF-8"));
        assert!(read_text(&root, Path::new("big.txt"))
            .unwrap_err()
            .contains("too large"));
        assert!(read_text(&root, Path::new("plugins"))
            .unwrap_err()
            .contains("folder"));
        assert!(read_text(&root, Path::new("../outside.txt")).is_err());
    }

    #[test]
    fn writing_and_deleting_never_leave_the_root_or_touch_folders() {
        let (_scratch, root) = scratch("writing");
        fs::write(root.join("server.properties"), b"motd=old\n").unwrap();
        fs::create_dir(root.join("plugins")).unwrap();

        write_text_checked(
            &root,
            Path::new("server.properties"),
            "motd=old\n",
            "motd=new\n",
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(root.join("server.properties")).unwrap(),
            "motd=new\n"
        );
        let oversized = "a".repeat(MAX_EDIT_BYTES as usize + 1);
        assert!(write_text_checked(
            &root,
            Path::new("server.properties"),
            "motd=new\n",
            &oversized
        )
        .unwrap_err()
        .contains("editor limit"));
        assert_eq!(
            fs::read_to_string(root.join("server.properties")).unwrap(),
            "motd=new\n",
            "an oversized save must leave the file alone"
        );
        // A save refuses to clobber a file changed by Settings or another writer.
        assert!(write_text_checked(
            &root,
            Path::new("server.properties"),
            "motd=old\n",
            "motd=mine\n"
        )
        .unwrap_err()
        .contains("changed on disk"));
        assert_eq!(
            fs::read_to_string(root.join("server.properties")).unwrap(),
            "motd=new\n"
        );
        write_text_checked(
            &root,
            Path::new("server.properties"),
            "motd=new\n",
            "motd=fresh\n",
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(root.join("server.properties")).unwrap(),
            "motd=fresh\n"
        );
        assert!(write_text_checked(&root, Path::new("plugins"), "", "not a file").is_err());
        assert!(write_text_checked(&root, Path::new("../outside.txt"), "", "no").is_err());

        delete_file(&root, Path::new("server.properties")).unwrap();
        assert!(!root.join("server.properties").exists());
        assert!(delete_file(&root, Path::new("plugins")).is_err());
        assert!(delete_file(&root, Path::new("../outside.txt")).is_err());
    }

    #[test]
    fn install_names_are_sanitized_and_containment_is_explicit() {
        assert_eq!(
            sanitize_install_name("My Plugin.jar").unwrap(),
            "My Plugin.jar"
        );
        assert_eq!(
            sanitize_install_name("bad/name.jar").unwrap(),
            "bad_name.jar"
        );
        assert_eq!(
            sanitize_install_name(".._still_a_file.jar").unwrap(),
            ".._still_a_file.jar"
        );
        assert!(sanitize_install_name("...").is_err());
        assert!(sanitize_install_name("   ").is_err());
        assert!(sanitize_install_name("CON.jar").is_err());
        assert!(sanitize_install_name("").is_err());

        assert_eq!(
            destination_relative(InstallDestination::Plugins, "Foo.jar").unwrap(),
            PathBuf::from("plugins/Foo.jar")
        );
        assert_eq!(
            destination_relative(InstallDestination::Mods, "Foo.zip").unwrap(),
            PathBuf::from("mods/Foo.zip")
        );
        assert!(destination_relative(InstallDestination::Plugins, "").is_err());
        assert!(destination_relative(InstallDestination::Plugins, "../escape.jar").is_err());
        assert!(destination_relative(InstallDestination::Plugins, "sub/Foo.jar").is_err());
        assert!(destination_relative(InstallDestination::Plugins, "/Foo.jar").is_err());
        #[cfg(windows)]
        assert!(destination_relative(InstallDestination::Plugins, "C:\\Foo.jar").is_err());

        // The sanitizer removes separators, so even a hostile raw name is a
        // single safe component before it reaches the filesystem.
        let sanitized = sanitize_install_name("../escape.jar").unwrap();
        let relative = destination_relative(InstallDestination::Plugins, &sanitized).unwrap();
        assert_eq!(relative, PathBuf::from("plugins/.._escape.jar"));
        assert!(safe_relative(&relative).is_ok());
    }

    #[test]
    fn install_types_and_size_limits_are_checked() {
        let (_scratch, root) = scratch("install-types");
        fs::create_dir(root.join("plugins")).unwrap();
        fs::write(root.join("Plugin.jar"), b"jar").unwrap();
        fs::write(root.join("Upper.JAR"), b"jar").unwrap();
        fs::write(root.join("Pack.zip"), b"zip").unwrap();
        fs::write(root.join("Notes.txt"), b"text").unwrap();

        assert!(matches!(
            plan_install(
                &root,
                &root.join("Notes.txt"),
                InstallDestination::Plugins,
                false
            ),
            Err(InstallError::UnsupportedType { .. })
        ));
        assert!(matches!(
            plan_install(
                &root,
                &root.join("Pack.zip"),
                InstallDestination::Plugins,
                false
            ),
            Err(InstallError::UnsupportedType { .. })
        ));
        assert!(plan_install(
            &root,
            &root.join("Plugin.jar"),
            InstallDestination::Plugins,
            false
        )
        .is_ok());
        assert!(plan_install(
            &root,
            &root.join("Upper.JAR"),
            InstallDestination::Plugins,
            false
        )
        .is_ok());
        assert!(plan_install(
            &root,
            &root.join("Pack.zip"),
            InstallDestination::Mods,
            false
        )
        .is_ok());
        assert!(matches!(
            plan_install(
                &root,
                &root.join("plugins"),
                InstallDestination::Plugins,
                false
            ),
            Err(InstallError::SourceNotAFile(_))
        ));

        let huge = root.join("Huge.jar");
        fs::File::create(&huge)
            .unwrap()
            .set_len(MAX_INSTALL_BYTES + 1)
            .unwrap();
        assert!(matches!(
            plan_install(&root, &huge, InstallDestination::Plugins, false),
            Err(InstallError::TooLarge { .. })
        ));
    }

    #[test]
    fn install_requires_confirmation_then_replaces_and_cleans_temps() {
        let (_scratch, root) = scratch("install-overwrite");
        fs::create_dir(root.join("plugins")).unwrap();
        let source = root.join("Incoming.jar");
        fs::write(&source, b"new-plugin").unwrap();
        let destination = root.join("plugins/Incoming.jar");
        fs::write(&destination, b"old-plugin").unwrap();

        assert!(matches!(
            plan_install(
                &root,
                &source,
                InstallDestination::Plugins,
                false
            ),
            Err(InstallError::Exists(relative)) if relative == Path::new("plugins/Incoming.jar")
        ));
        let plan = plan_install(&root, &source, InstallDestination::Plugins, true).unwrap();
        let mut fractions = Vec::new();
        copy_install(&plan, &mut |fraction, _| fractions.push(fraction)).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"new-plugin");
        assert!(!fractions.is_empty());
        assert_eq!(fractions.last().copied(), Some(1.0));
        let leftovers: Vec<String> = fs::read_dir(root.join("plugins"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".crafthost-"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    #[test]
    fn install_copy_rejects_a_tampered_relative_escape() {
        let (_scratch, root) = scratch("install-containment");
        let (_outside_scratch, outside) = scratch("install-containment-outside");
        fs::create_dir(root.join("plugins")).unwrap();
        let source = root.join("Contained.jar");
        fs::write(&source, b"contained").unwrap();
        // A plan built outside the normal planner cannot make the copy walk
        // up from the canonical root; the relative path is checked first.
        let plan = InstallPlan {
            root: fs::canonicalize(&root).unwrap(),
            source,
            relative: PathBuf::from("../outside/Contained.jar"),
            destination_kind: InstallDestination::Plugins,
            overwrite: false,
        };
        assert!(matches!(
            copy_install(&plan, &mut |_, _| {}),
            Err(InstallError::OutsideRoot)
        ));
        assert!(!outside.join("Contained.jar").exists());
    }

    struct FailingReader {
        sent: bool,
    }

    impl Read for FailingReader {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if self.sent {
                return Err(std::io::Error::other("injected read failure"));
            }
            self.sent = true;
            let bytes = b"part";
            buffer[..bytes.len()].copy_from_slice(bytes);
            Ok(bytes.len())
        }
    }

    #[test]
    fn a_mid_copy_read_failure_removes_the_temp_and_keeps_the_destination() {
        let (_scratch, root) = scratch("install-mid-copy");
        fs::create_dir(root.join("plugins")).unwrap();
        let source = root.join("Reader.jar");
        fs::write(&source, b"unused-source").unwrap();
        let destination = root.join("plugins/Reader.jar");
        fs::write(&destination, b"old-plugin").unwrap();
        let plan = plan_install(&root, &source, InstallDestination::Plugins, true).unwrap();
        let mut reader = FailingReader { sent: false };
        let error = copy_install_inner(&plan, &mut |_, _| {}, Some(&mut reader)).unwrap_err();
        assert!(matches!(error, InstallError::Io(_)));
        assert_eq!(fs::read(&destination).unwrap(), b"old-plugin");
        assert!(
            fs::read_dir(root.join("plugins")).unwrap().all(|entry| {
                !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(INSTALL_TEMP_PREFIX)
            }),
            "a failed copy must remove the partial temp and leave the old file"
        );
    }

    #[test]
    fn temp_guard_removes_a_partial_file_on_drop() {
        let (_scratch, root) = scratch("install-guard");
        let removed = root.join(".crafthost-install-1.tmp");
        fs::write(&removed, b"partial").unwrap();
        drop(TempGuard::new(removed.clone()));
        assert!(!removed.exists(), "an unswapped temp must be removed");

        let kept = root.join(".crafthost-install-2.tmp");
        fs::write(&kept, b"published").unwrap();
        let mut guard = TempGuard::new(kept.clone());
        guard.keep = true;
        drop(guard);
        assert!(kept.exists(), "a published file must not be cleaned up");
    }

    #[test]
    fn failed_install_copy_leaves_the_destination_and_no_temp_behind() {
        let (_scratch, root) = scratch("install-failure");
        fs::create_dir(root.join("plugins")).unwrap();
        let source = root.join("Gone.jar");
        fs::write(&source, b"new-plugin").unwrap();
        let destination = root.join("plugins/Gone.jar");
        fs::write(&destination, b"old-plugin").unwrap();
        let plan = plan_install(&root, &source, InstallDestination::Plugins, true).unwrap();
        fs::remove_file(&source).unwrap();

        assert!(matches!(
            copy_install(&plan, &mut |_, _| {}),
            Err(InstallError::Source { .. })
        ));
        assert_eq!(fs::read(&destination).unwrap(), b"old-plugin");
        assert!(fs::read_dir(root.join("plugins")).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".crafthost-")
        }));
    }

    fn write_test_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for (name, data) in entries {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn extracting_zip_archives_validates_paths_and_corrupt_files() {
        let (_scratch, root) = scratch("extract");
        write_test_zip(
            &root.join("pack.zip"),
            &[("config.yml", b"motd: Hi\n"), ("mods/example.jar", b"jar")],
        );
        let result = extract_zip(&root, Path::new("pack.zip"), Path::new("world")).unwrap();
        assert_eq!(result.destination, PathBuf::from("world"));
        assert_eq!(result.entries, 2);
        assert_eq!(result.bytes, 12);
        assert_eq!(
            fs::read(root.join("world/config.yml")).unwrap(),
            b"motd: Hi\n"
        );
        assert_eq!(
            fs::read(root.join("world/mods/example.jar")).unwrap(),
            b"jar"
        );

        fs::write(root.join("broken.zip"), b"not a zip archive").unwrap();
        let broken = extract_zip(&root, Path::new("broken.zip"), Path::new("out")).unwrap_err();
        assert!(broken.contains("damaged or not a ZIP file"), "{broken}");

        for (index, name) in [
            "../escape.txt",
            "/absolute.txt",
            "..\\escape.txt",
            "folder/../../escape.txt",
            "C:/escape.txt",
        ]
        .into_iter()
        .enumerate()
        {
            let archive_name = format!("evil{index}.zip");
            write_test_zip(&root.join(&archive_name), &[(name, b"evil")]);
            let error =
                extract_zip(&root, Path::new(&archive_name), Path::new("evil-out")).unwrap_err();
            assert!(
                error.contains("outside the server folder"),
                "{name}: {error}"
            );
        }
        assert!(!root.join("escape.txt").exists());
        assert!(!root.join("absolute.txt").exists());
        assert!(!root.join("evil-out/escape.txt").exists());

        let not_zip = extract_zip(&root, Path::new("config.yml"), Path::new("out"));
        assert!(not_zip.is_err());
    }

    #[test]
    fn deleting_entries_removes_folders_recursively_but_not_the_root() {
        let (_scratch, root) = scratch("delete-entry");
        fs::create_dir_all(root.join("world/region")).unwrap();
        fs::write(root.join("world/region/r.0.0.mca"), b"region").unwrap();
        fs::write(root.join("keep.txt"), b"keep").unwrap();

        delete_entry(&root, Path::new("world")).unwrap();
        assert!(!root.join("world").exists());
        delete_entry(&root, Path::new("keep.txt")).unwrap();
        assert!(!root.join("keep.txt").exists());
        assert!(delete_entry(&root, Path::new("")).is_err());
        assert!(delete_entry(&root, Path::new("../outside")).is_err());
        assert!(root.exists());
    }

    #[test]
    fn deleting_a_symlink_unlinks_the_link_not_its_target() {
        let (_scratch, root) = scratch("symlink");
        fs::write(root.join("important.txt"), b"data").unwrap();
        let link = root.join("link.txt");
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(root.join("important.txt"), &link);
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(root.join("important.txt"), &link);
        #[cfg(not(any(windows, unix)))]
        let created: std::io::Result<()> = Err(std::io::Error::other("symlinks unavailable"));
        if created.is_err() {
            // Creating symlinks needs developer mode or elevation on Windows.
            eprintln!("skipping symlink deletion test: this host cannot create symlinks");
            return;
        }

        delete_file(&root, Path::new("link.txt")).unwrap();
        assert!(!link.exists(), "the link itself must be gone");
        assert!(
            root.join("important.txt").exists(),
            "the link target must survive"
        );
    }

    #[test]
    fn new_folders_are_single_level_and_validated() {
        let (_scratch, root) = scratch("folders");
        fs::create_dir(root.join("plugins")).unwrap();

        let created = create_directory(&root, Path::new("plugins"), "configs").unwrap();
        assert_eq!(created, PathBuf::from("plugins/configs"));
        assert!(root.join("plugins/configs").is_dir());
        assert!(create_directory(&root, Path::new("plugins"), "configs").is_err());
        assert!(create_directory(&root, Path::new("plugins"), "a/b").is_err());
        assert!(create_directory(&root, Path::new("plugins"), "..").is_err());
        assert!(create_directory(&root, Path::new("missing"), "child").is_err());
        assert!(create_directory(&root, Path::new("../outside"), "child").is_err());
    }

    #[test]
    fn server_properties_identity_is_root_only_and_platform_aware() {
        assert!(is_server_properties(Path::new("server.properties")));
        assert!(!is_server_properties(Path::new(
            "plugins/server.properties"
        )));
        assert!(!is_server_properties(Path::new("other.properties")));
        assert!(!is_server_properties(Path::new("")));
        assert!(!is_server_properties(Path::new("../server.properties")));
        assert_eq!(
            is_server_properties(Path::new("Server.properties")),
            cfg!(windows)
        );
    }

    #[test]
    fn breadcrumbs_and_display_paths_are_forward_slash_paths() {
        assert_eq!(display_relative(Path::new("")), "server folder");
        assert_eq!(
            display_relative(Path::new("plugins/config")),
            "plugins/config"
        );
        let crumbs = breadcrumbs(Path::new("plugins/config"));
        assert_eq!(
            crumbs,
            vec![
                ("plugins".to_string(), PathBuf::from("plugins")),
                ("config".to_string(), PathBuf::from("plugins/config")),
            ]
        );
    }

    #[test]
    fn changing_the_server_folder_resets_navigation_and_the_editor() {
        let (_scratch, root) = scratch("state");
        fs::create_dir(root.join("plugins")).unwrap();
        let mut state = FilesState::default();
        state.ensure_root(&root);
        state.reload();
        assert_eq!(state.entries.len(), 1);
        state.navigate(PathBuf::from("plugins"));
        state.editor = Some(FileEditor::new(
            PathBuf::from("plugins/example.yml"),
            "old".to_string(),
        ));
        state.folder_name = "pending".to_string();

        state.ensure_root(&root.join("other"));
        assert_eq!(state.root, root.join("other"));
        assert!(state.relative.as_os_str().is_empty());
        assert!(state.editor.is_none());
        assert!(state.folder_name.is_empty());
    }

    #[test]
    fn renaming_changes_only_the_last_segment_and_keeps_contents() {
        let (_scratch, root) = scratch("rename");
        fs::create_dir(root.join("plugins")).unwrap();
        fs::write(root.join("plugins/example.yml"), "enabled: true\n").unwrap();

        let renamed = rename_entry(&root, Path::new("plugins/example.yml"), "renamed.yml").unwrap();
        assert_eq!(renamed, PathBuf::from("plugins/renamed.yml"));
        assert!(!root.join("plugins/example.yml").exists());
        assert_eq!(
            fs::read_to_string(root.join("plugins/renamed.yml")).unwrap(),
            "enabled: true\n",
            "a rename must not change the file contents"
        );

        fs::create_dir_all(root.join("config/old")).unwrap();
        fs::write(root.join("config/old/keep.txt"), "keep\n").unwrap();
        let renamed = rename_entry(&root, Path::new("config/old"), "new").unwrap();
        assert_eq!(renamed, PathBuf::from("config/new"));
        assert!(root.join("config/new/keep.txt").is_file());
        assert!(!root.join("config/old").exists());
        assert_eq!(
            fs::read_to_string(root.join("config/new/keep.txt")).unwrap(),
            "keep\n"
        );

        // The same name is a no-op, not a delete and recreate.
        assert_eq!(
            rename_entry(&root, Path::new("config/new"), "new").unwrap(),
            PathBuf::from("config/new")
        );
    }

    #[test]
    fn rename_rejects_empty_reserved_separator_existing_and_outside_targets() {
        let (_scratch, root) = scratch("rename-refusals");
        fs::write(root.join("a.txt"), b"a").unwrap();
        fs::write(root.join("b.txt"), b"b").unwrap();

        for name in ["", "   ", ".", "..", "sub/a.txt", "sub\\a.txt", "../a.txt"] {
            let error = rename_entry(&root, Path::new("a.txt"), name).unwrap_err();
            assert!(!error.is_empty(), "{name:?} must explain the refusal");
        }
        let error = rename_entry(&root, Path::new("a.txt"), "b.txt").unwrap_err();
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"a");
        assert_eq!(
            fs::read(root.join("b.txt")).unwrap(),
            b"b",
            "an existing target must keep its contents"
        );

        // A source outside the server folder is refused before any change.
        assert!(rename_entry(&root, Path::new("../a.txt"), "c.txt").is_err());
        assert!(root.join("a.txt").is_file());
        // The server folder itself is not a row and cannot be renamed here.
        assert!(rename_entry(&root, Path::new(""), "other").is_err());
    }

    #[test]
    fn renaming_a_link_that_points_outside_is_refused() {
        let (_scratch, root) = scratch("rename-symlink");
        let (_outside_scratch, outside) = scratch("rename-symlink-outside");
        fs::write(outside.join("secret.txt"), b"secret").unwrap();
        let link = root.join("linked-folder");
        #[cfg(windows)]
        let created = {
            let direct = std::os::windows::fs::symlink_dir(&outside, &link);
            if direct.is_ok() {
                Ok(())
            } else {
                // A junction needs neither developer mode nor elevation, so
                // this check still runs on a locked-down Windows host.
                match std::process::Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .arg(&link)
                    .arg(&outside)
                    .output()
                {
                    Ok(output) if output.status.success() => Ok(()),
                    Ok(output) => Err(std::io::Error::other(
                        String::from_utf8_lossy(&output.stderr).trim().to_string(),
                    )),
                    Err(error) => Err(error),
                }
            }
        };
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&outside, &link);
        #[cfg(not(any(windows, unix)))]
        let created: std::io::Result<()> = Err(std::io::Error::other("symlinks unavailable"));
        if created.is_err() {
            eprintln!("skipping link rename test: this host cannot create a link");
            return;
        }

        let error = rename_entry(&root, Path::new("linked-folder"), "moved-folder").unwrap_err();
        assert!(error.contains("outside"), "{error}");
        assert!(outside.join("secret.txt").exists());
        assert!(!root.join("moved-folder").exists());
        assert!(
            fs::symlink_metadata(&link).is_ok(),
            "a refused rename must leave the link in place"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_case_only_rename_keeps_the_same_file() {
        let (_scratch, root) = scratch("rename-case");
        fs::write(root.join("eula.txt"), b"eula").unwrap();

        let renamed = rename_entry(&root, Path::new("eula.txt"), "EULA.txt").unwrap();
        assert_eq!(renamed, PathBuf::from("EULA.txt"));
        assert_eq!(fs::read_to_string(root.join("EULA.txt")).unwrap(), "eula");
        assert_eq!(
            fs::read_dir(&root).unwrap().count(),
            1,
            "a case-only rename must not leave two copies"
        );
    }

    #[test]
    fn a_rename_updates_the_row_without_reloading_the_folder() {
        let (_scratch, root) = scratch("rename-state");
        fs::create_dir(root.join("notes")).unwrap();
        fs::write(root.join("notes/keep.txt"), b"keep").unwrap();
        let mut state = FilesState::default();
        state.ensure_root(&root);
        state.navigate(PathBuf::from("notes"));
        state.selected = Some(PathBuf::from("notes/keep.txt"));
        state.begin_rename(PathBuf::from("notes/keep.txt"));
        let draft = state.rename.take().expect("rename draft");
        assert_eq!(draft.name, "keep.txt");

        let to = rename_entry(&root, Path::new("notes/keep.txt"), "kept.txt").unwrap();
        state.apply_rename(Path::new("notes/keep.txt"), to);
        assert_eq!(state.relative, PathBuf::from("notes"));
        assert_eq!(state.selected, Some(PathBuf::from("notes/kept.txt")));
        assert!(state.rename.is_none());
        assert_eq!(state.entries.len(), 1);
        assert_eq!(state.entries[0].name, "kept.txt");
        assert_eq!(state.entries[0].relative, PathBuf::from("notes/kept.txt"));
    }

    #[test]
    fn chunked_transfer_round_trips_and_enforces_limits() {
        let (_scratch, root) = scratch("chunks");
        fs::create_dir(root.join("plugins")).unwrap();
        let upload_id = "0123456789abcdef";
        let first = write_chunk(
            &root,
            Path::new("plugins/data.bin"),
            upload_id,
            0,
            b"hello ",
            11,
            false,
        )
        .unwrap();
        assert_eq!(first, 6);
        let names: Vec<String> = list_directory(&root, Path::new(""))
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert!(!names
            .iter()
            .any(|name| name.starts_with(UPLOAD_TEMP_PREFIX)));
        let size = write_chunk(
            &root,
            Path::new("plugins/data.bin"),
            upload_id,
            6,
            b"world",
            11,
            true,
        )
        .unwrap();
        assert_eq!(size, 11);
        assert_eq!(
            fs::read(root.join("plugins/data.bin")).unwrap(),
            b"hello world"
        );

        let (data, total, eof) = read_chunk(&root, Path::new("plugins/data.bin"), 0, 4).unwrap();
        assert_eq!((data.as_slice(), total, eof), (&b"hell"[..], 11, false));
        let (data, total, eof) = read_chunk(&root, Path::new("plugins/data.bin"), 8, 4).unwrap();
        assert_eq!((data.as_slice(), total, eof), (&b"rld"[..], 11, true));
        assert!(read_chunk(&root, Path::new("plugins/data.bin"), 12, 4).is_err());

        assert!(read_chunk(&root, Path::new("../outside"), 0, 4).is_err());
        assert!(write_chunk(&root, Path::new("../outside"), upload_id, 0, b"x", 1, true).is_err());
        assert!(write_chunk(
            &root,
            Path::new("big.bin"),
            upload_id,
            0,
            b"x",
            MAX_TRANSFER_BYTES + 1,
            false
        )
        .is_err());
        assert!(write_chunk(&root, Path::new("bad.bin"), "short", 0, b"x", 1, true).is_err());
        assert!(write_chunk(
            &root,
            Path::new("short.bin"),
            "fedcba9876543210",
            0,
            b"ab",
            4,
            true
        )
        .is_err());
        assert!(!root.join("short.bin").exists());

        let order_id = "abcdef0123456789";
        write_chunk(&root, Path::new("order.bin"), order_id, 0, b"ab", 4, false).unwrap();
        assert!(write_chunk(&root, Path::new("order.bin"), order_id, 3, b"c", 4, true).is_err());
        assert!(!root
            .join(format!("{UPLOAD_TEMP_PREFIX}{order_id}.part"))
            .exists());

        fs::write(root.join("replace.txt"), b"old").unwrap();
        write_chunk(
            &root,
            Path::new("replace.txt"),
            "1111222233334444",
            0,
            b"new",
            3,
            true,
        )
        .unwrap();
        assert_eq!(fs::read(root.join("replace.txt")).unwrap(), b"new");
    }

    #[test]
    fn full_disk_errors_get_a_plain_next_step() {
        for raw in [
            "Could not save server.properties: No space left on device (os error 28)",
            "Could not write the upload for world.zip: There is not enough space on the disk. (os error 112)",
            "Could not create folder plugins: disk full",
        ] {
            let message = with_storage_hint(raw.to_string());
            assert!(
                message.ends_with("The storage is full. Free some space and try again."),
                "missing disk hint in: {message}"
            );
            assert_eq!(with_storage_hint(message.clone()), message);
        }
        let unrelated = "Could not save server.properties: Permission denied".to_string();
        assert_eq!(with_storage_hint(unrelated.clone()), unrelated);
    }
}
