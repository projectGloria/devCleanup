//! Windows cleanup with file snapshots and explicit Recycle Bin approval.

use crate::progress::Progress;
use crate::{DeleteReport, Size};
use serde::Serialize;
use std::ffi::OsString;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf, Prefix};
use std::ptr::null_mut;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};
use windows::core::PCWSTR;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    BHID_Transfer, FOLDERID_RecycleBinFolder, IShellItem, ITransferSource,
    SHCreateItemFromParsingName, SHGetKnownFolderItem, KF_FLAG_DEFAULT, SIGDN_FILESYSPATH,
    TSF_NORMAL,
};
use windows_sys::core::GUID;
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, GetFileInformationByHandle, GetFinalPathNameByHandleW,
    SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, VOLUME_NAME_DOS,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_LocalAppData,
    FOLDERID_Windows, SHEmptyRecycleBinW, SHGetKnownFolderPath, SHQueryRecycleBinW,
    KF_FLAG_DEFAULT_PATH, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHQUERYRBINFO,
};

const DAY: Duration = Duration::from_secs(86_400);
const ALL_DRIVES: [u16; 1] = [0];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: usize,
    pub name: String,
    pub path: String,
    pub size: Size,
    pub kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Temp,
    Installer,
    ShaderCache,
    RecycleBin,
    CrashDump,
    BrowserCache,
}

#[derive(Default, Serialize)]
pub struct CleanupReport {
    #[serde(flatten)]
    pub deleted: DeleteReport,
    pub recycled: u64,
}

struct Entry {
    item: Item,
    files: Vec<PreviewFile>,
}

#[derive(Default)]
pub struct Scan {
    entries: Vec<Entry>,
    pub notices: Vec<String>,
}

impl Scan {
    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.entries.iter().map(|entry| &entry.item)
    }

    fn add(&mut self, name: String, path: String, size: Size, kind: Kind, files: Vec<PreviewFile>) {
        self.entries.push(Entry {
            item: Item {
                id: self.entries.len(),
                name,
                path,
                size,
                kind,
            },
            files,
        });
    }

    pub fn clean(self, mut ids: Vec<usize>) -> Result<CleanupReport, String> {
        if ids.is_empty() || ids.iter().any(|&id| id >= self.entries.len()) {
            return Err("Select items from the current cleanup scan.".into());
        }
        ids.sort_unstable();
        ids.dedup();
        let has_kind = |kind| ids.iter().any(|&id| self.entries[id].item.kind == kind);
        if has_kind(Kind::Installer) && has_kind(Kind::RecycleBin) {
            return Err(
                "Move installers and empty the Recycle Bin in separate cleanup runs.".into(),
            );
        }
        let mut report = CleanupReport::default();
        for entry in self
            .entries
            .into_iter()
            .filter(|entry| ids.binary_search(&entry.item.id).is_ok())
        {
            match entry.item.kind {
                Kind::RecycleBin => report.deleted.merge(empty_recycle_bin(entry.item.size)),
                Kind::Installer => {
                    for file in entry.files {
                        match file.recycle() {
                            Ok(()) => report.recycled += 1,
                            Err(error) => report
                                .deleted
                                .errors
                                .push(format!("{}: {error}", display(&file.path))),
                        }
                    }
                }
                _ => {
                    for file in entry.files {
                        match file.remove() {
                            Ok(()) => {
                                report.deleted.freed += file.stamp.bytes;
                                report.deleted.files += 1;
                            }
                            Err(error) => report
                                .deleted
                                .errors
                                .push(format!("{}: {error}", display(&file.path))),
                        }
                    }
                }
            }
        }
        Ok(report)
    }
}

/// Locations checked by [`scan_with`]: user temp, Windows temp, shader cache,
/// crash dumps, error reports, browser caches, Downloads, Recycle Bin.
const SCAN_STEPS: u64 = 8;

pub fn scan() -> Scan {
    scan_with(&Progress::default())
}

/// [`scan`] that reports which location is being read, the folder it is in, and the
/// eligible files found so far.
pub fn scan_with(progress: &Progress) -> Scan {
    progress.steps.store(SCAN_STEPS, Ordering::Relaxed);
    let now = SystemTime::now();
    let mut scan = Scan::default();
    let local = known_folder(&FOLDERID_LocalAppData);
    let user_temp = local.as_ref().ok().map(|path| path.join("Temp"));
    let shader_cache = local.as_ref().ok().map(|path| path.join("D3DSCache"));
    for (name, root, age, kind) in [
        (
            "User temp",
            local.map(|path| path.join("Temp")),
            DAY,
            Kind::Temp,
        ),
        (
            "Windows temp",
            known_folder(&FOLDERID_Windows).map(|path| path.join("Temp")),
            7 * DAY,
            Kind::Temp,
        ),
    ] {
        add_folder(&mut scan, name, root, now - age, kind, progress);
        progress.finish_step();
    }
    if let Some(root) = shader_cache {
        add_folder(
            &mut scan,
            "DirectX shader cache",
            Ok(root),
            now - DAY,
            Kind::ShaderCache,
            progress,
        );
    }
    progress.finish_step();
    if let Ok(local) = known_folder(&FOLDERID_LocalAppData) {
        add_folder(
            &mut scan,
            "Crash dumps",
            Ok(local.join("CrashDumps")),
            now - DAY,
            Kind::CrashDump,
            progress,
        );
        progress.finish_step();
        add_folder(
            &mut scan,
            "Windows error reports",
            Ok(local.join("Microsoft").join("Windows").join("WER")),
            now - DAY,
            Kind::CrashDump,
            progress,
        );
        progress.finish_step();
        progress.set_phase("Browser caches");
        for (name, roots) in browser_caches(&local) {
            add_folders(
                &mut scan,
                name,
                roots,
                now - DAY,
                Kind::BrowserCache,
                progress,
            );
        }
    } else {
        progress.finish_step();
        progress.finish_step();
    }
    progress.finish_step();
    if let Some(configured) = std::env::var_os("TEMP").map(PathBuf::from) {
        if user_temp.is_some_and(|path| {
            !path
                .as_os_str()
                .eq_ignore_ascii_case(configured.as_os_str())
        }) {
            scan.notices
                .push("Custom %TEMP% locations are outside the cleanup scan.".into());
        }
    }

    progress.set_phase("Downloaded installers");
    match known_folder(&FOLDERID_Downloads).and_then(|root| checked_root(&root)) {
        Ok(root) => {
            let mut skipped = 0;
            let mut files = find_files(
                &root,
                now - 7 * DAY,
                Kind::Installer,
                &mut skipped,
                progress,
            );
            files.sort_by(|a, b| a.path.cmp(&b.path));
            for file in files {
                let name = file
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let size = Size {
                    bytes: file.stamp.bytes,
                    files: 1,
                };
                scan.add(name, display(&file.path), size, Kind::Installer, vec![file]);
            }
            report_skipped(&mut scan, "Downloads", skipped);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => scan.notices.push(format!("Downloads: {error}")),
    }
    progress.finish_step();

    progress.set_phase("Recycle Bin");
    let bin = recycle_bin_size();
    progress.finish_step();
    match bin {
        Ok(size) if size.files > 0 => {
            progress.found.fetch_add(size.files, Ordering::Relaxed);
            progress.bytes.fetch_add(size.bytes, Ordering::Relaxed);
            scan.add(
                "Recycle Bin".into(),
                "All drives".into(),
                size,
                Kind::RecycleBin,
                vec![],
            );
        }
        Ok(_) => {}
        Err(error) => scan.notices.push(format!("Recycle Bin: {error}")),
    }
    scan
}

fn add_folder(
    scan: &mut Scan,
    name: &str,
    root: io::Result<PathBuf>,
    cutoff: SystemTime,
    kind: Kind,
    progress: &Progress,
) {
    progress.set_phase(name);
    match root.and_then(|root| checked_root(&root)) {
        Ok(root) => {
            let mut skipped = 0;
            let files = find_files(&root, cutoff, kind, &mut skipped, progress);
            if !files.is_empty() {
                let size = Size {
                    bytes: files.iter().map(|file| file.stamp.bytes).sum(),
                    files: files.len() as u64,
                };
                scan.add(name.into(), display(&root), size, kind, files);
            }
            report_skipped(scan, name, skipped);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => scan.notices.push(format!("{name}: {error}")),
    }
}

/// Several roots reported as one item (one browser's caches across all profiles).
fn add_folders(
    scan: &mut Scan,
    name: &str,
    roots: Vec<PathBuf>,
    cutoff: SystemTime,
    kind: Kind,
    progress: &Progress,
) {
    let mut files = Vec::new();
    let mut skipped = 0;
    let mut shown = None;
    for root in roots {
        match checked_root(&root) {
            Ok(root) => {
                shown.get_or_insert_with(|| display(&root));
                files.extend(find_files(&root, cutoff, kind, &mut skipped, progress));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => skipped += 1,
        }
    }
    if !files.is_empty() {
        let size = Size {
            bytes: files.iter().map(|file| file.stamp.bytes).sum(),
            files: files.len() as u64,
        };
        scan.add(name.into(), shown.unwrap_or_default(), size, kind, files);
    }
    report_skipped(scan, name, skipped);
}

/// Disk caches of Chromium browsers (every profile) and Firefox. Only cache folders:
/// cookies, history, passwords, sessions and settings live elsewhere and are never read.
fn browser_caches(local: &Path) -> Vec<(&'static str, Vec<PathBuf>)> {
    let chromium = |user_data: PathBuf| -> Vec<PathBuf> {
        let Ok(rd) = fs::read_dir(&user_data) else {
            return Vec::new();
        };
        rd.flatten()
            .map(|e| e.path())
            .filter(|profile| profile.join("Preferences").is_file())
            .flat_map(|profile| {
                [
                    "Cache",
                    "Code Cache",
                    "GPUCache",
                    "DawnGraphiteCache",
                    "DawnWebGPUCache",
                ]
                .map(|c| profile.join(c))
            })
            .chain(["ShaderCache", "GrShaderCache", "GraphiteDawnCache"].map(|c| user_data.join(c)))
            .collect()
    };
    let firefox = fs::read_dir(local.join("Mozilla").join("Firefox").join("Profiles"))
        .map(|rd| rd.flatten().map(|e| e.path().join("cache2")).collect())
        .unwrap_or_default();
    vec![
        (
            "Microsoft Edge cache",
            chromium(local.join("Microsoft").join("Edge").join("User Data")),
        ),
        (
            "Google Chrome cache",
            chromium(local.join("Google").join("Chrome").join("User Data")),
        ),
        (
            "Brave cache",
            chromium(
                local
                    .join("BraveSoftware")
                    .join("Brave-Browser")
                    .join("User Data"),
            ),
        ),
        ("Firefox cache", firefox),
    ]
}

fn report_skipped(scan: &mut Scan, name: &str, skipped: usize) {
    if skipped > 0 {
        scan.notices.push(format!(
            "{name}: {skipped} inaccessible or changed entries skipped."
        ));
    }
}

fn checked_root(root: &Path) -> io::Result<PathBuf> {
    let resolved = root.canonicalize()?;
    if !root.is_absolute()
        || !matches!(root.components().next(), Some(std::path::Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        || !root
            .as_os_str()
            .eq_ignore_ascii_case(OsString::from(display(&resolved)).as_os_str())
        || !fs::symlink_metadata(root).is_ok_and(|m| m.is_dir() && !is_reparse(&m))
    {
        return Err(io::Error::other(
            "Expected a local folder without link redirection",
        ));
    }
    Ok(resolved)
}

fn display(path: &Path) -> String {
    let value = path.to_string_lossy();
    value.strip_prefix(r"\\?\").unwrap_or(&value).to_owned()
}

fn is_reparse(metadata: &Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn installer_name(path: &Path) -> bool {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("msi" | "msp" | "msix" | "msixbundle" | "appx" | "appxbundle") => true,
        Some("exe") => path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| {
                let stem = stem.to_ascii_lowercase();
                !stem.contains("uninstall")
                    && stem
                        .split(|ch: char| !ch.is_ascii_alphanumeric())
                        .any(|part| {
                            part == "install"
                                || part.ends_with("setup")
                                || part.ends_with("installer")
                        })
            }),
        _ => false,
    }
}

fn shader_cache_name(path: &Path) -> bool {
    // Leave application shader-session indexes, values, and locks together.
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dxcache"))
}

fn find_files(
    root: &Path,
    cutoff: SystemTime,
    kind: Kind,
    skipped: &mut usize,
    progress: &Progress,
) -> Vec<PreviewFile> {
    let mut files = Vec::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        progress.dirs.fetch_add(1, Ordering::Relaxed);
        progress.set_current(&dir);
        if !dir.canonicalize().is_ok_and(|resolved| resolved == dir) {
            *skipped += 1;
            continue;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            *skipped += 1;
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                *skipped += 1;
                continue;
            };
            let Ok(metadata) = entry.metadata() else {
                *skipped += 1;
                continue;
            };
            if is_reparse(&metadata) {
                continue;
            }
            let path = entry.path();
            if metadata.is_dir()
                && matches!(
                    kind,
                    Kind::Temp | Kind::ShaderCache | Kind::CrashDump | Kind::BrowserCache
                )
            {
                dirs.push(path);
            } else if eligible(&metadata, Some(cutoff), false)
                && match kind {
                    Kind::Installer => installer_name(&path),
                    Kind::ShaderCache => shader_cache_name(&path),
                    _ => true,
                }
            {
                match PreviewFile::read(path, cutoff) {
                    Ok(file) => {
                        progress.found.fetch_add(1, Ordering::Relaxed);
                        progress
                            .bytes
                            .fetch_add(file.stamp.bytes, Ordering::Relaxed);
                        files.push(file);
                    }
                    Err(_) => *skipped += 1,
                }
            }
        }
    }
    files
}

fn eligible(metadata: &Metadata, cutoff: Option<SystemTime>, allow_readonly: bool) -> bool {
    metadata.is_file()
        && !is_reparse(metadata)
        && (allow_readonly || !metadata.permissions().readonly())
        && cutoff.is_none_or(|c| {
            metadata.created().is_ok_and(|time| time <= c)
                && metadata.modified().is_ok_and(|time| time <= c)
        })
}

#[derive(PartialEq, Eq)]
struct Stamp {
    volume: u32,
    index: u64,
    created: u64,
    modified: u64,
    bytes: u64,
}

pub(crate) struct PreviewFile {
    pub(crate) path: PathBuf,
    cutoff: Option<SystemTime>,
    allow_readonly: bool,
    stamp: Stamp,
}

impl PreviewFile {
    pub(crate) fn bytes(&self) -> u64 {
        self.stamp.bytes
    }

    pub(crate) fn read(path: PathBuf, cutoff: SystemTime) -> io::Result<Self> {
        Self::read_with(path, Some(cutoff), false)
    }

    /// Snapshot any regular non-reparse file (including read-only files and any timestamp),
    /// canonicalizing the path so it matches `GetFinalPathNameByHandleW`.
    pub(crate) fn read_any(path: PathBuf) -> io::Result<Self> {
        let canonical = path.canonicalize()?;
        Self::read_with(canonical, None, true)
    }

    fn read_with(
        path: PathBuf,
        cutoff: Option<SystemTime>,
        allow_readonly: bool,
    ) -> io::Result<Self> {
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)?;
        let stamp = stamp(&file, &path, cutoff, allow_readonly)?;
        Ok(Self {
            path,
            cutoff,
            allow_readonly,
            stamp,
        })
    }

    fn remove(&self) -> io::Result<()> {
        // Holding an exclusive handle blocks competing reads, writes, and renames.
        // Validate and mark the same handle for deletion to avoid a path replacement race.
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES | DELETE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&self.path)?;
        if stamp(&file, &self.path, self.cutoff, self.allow_readonly)? != self.stamp {
            return Err(io::Error::other("File changed since the scan"));
        }
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        let ok = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn recycle(&self) -> io::Result<()> {
        let _apartment = ShellApartment::initialize().map_err(io::Error::other)?;
        recycle_shell_item(self).map(|_| ())
    }
}

struct ShellApartment;

impl ShellApartment {
    fn initialize() -> windows::core::Result<Self> {
        // The blocking worker owns this COM apartment until the Shell objects are dropped.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for ShellApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

// The caller keeps its COM apartment initialized until the returned item is released.
fn recycle_shell_item(snapshot: &PreviewFile) -> io::Result<IShellItem> {
    let path = &snapshot.path;
    // The Shell needs delete sharing for the move. Keep this guard open to refuse
    // writers and recheck the file identity after resolving the Shell item.
    let guard = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | DELETE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if stamp(&guard, path, snapshot.cutoff, snapshot.allow_readonly)? != snapshot.stamp {
        return Err(io::Error::other("File changed since the scan"));
    }
    let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let verbatim_prefix = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    let name = name.strip_prefix(&verbatim_prefix).unwrap_or(&name);
    unsafe {
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None).map_err(|error| {
                io::Error::other(format!(
                    "Could not open the file in Windows Shell: {error}"
                ))
            })?;
        let shell_path = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(io::Error::other)?;
        let matches_path = shell_path.as_wide() == &name[..name.len() - 1];
        CoTaskMemFree(shell_path.0.cast());
        if !matches_path {
            return Err(io::Error::other(
                "Windows Shell resolved a different file path",
            ));
        }
        let parent = item.GetParent().map_err(io::Error::other)?;
        let source: ITransferSource = parent
            .BindToHandler(None, &BHID_Transfer)
            .map_err(io::Error::other)?;
        let bin: IShellItem =
            SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None).map_err(
                |error| io::Error::other(format!("Could not open the Recycle Bin: {error}")),
            )?;
        if stamp(&guard, path, snapshot.cutoff, snapshot.allow_readonly)? != snapshot.stamp {
            return Err(io::Error::other("File changed since the scan"));
        }
        source
            .RecycleItem(&item, &bin, TSF_NORMAL.0 as u32)
            .map_err(|error| {
                io::Error::other(format!(
                    "Windows could not move the file to the Recycle Bin: {error}"
                ))
            })
    }
}

fn stamp(
    file: &File,
    expected: &Path,
    cutoff: Option<SystemTime>,
    allow_readonly: bool,
) -> io::Result<Stamp> {
    let metadata = file.metadata()?;
    if !eligible(&metadata, cutoff, allow_readonly) {
        return Err(io::Error::other("File is no longer eligible"));
    }
    let mut path = vec![0; 512];
    let read_path = |buffer: &mut [u16]| unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            VOLUME_NAME_DOS,
        )
    } as usize;
    let mut length = read_path(&mut path);
    if length >= path.len() {
        path.resize(length + 1, 0);
        length = read_path(&mut path);
    }
    if length == 0 || length >= path.len() {
        return Err(io::Error::last_os_error());
    }
    if OsString::from_wide(&path[..length]) != expected.as_os_str() {
        return Err(io::Error::other(
            "File path resolved through a link or has moved",
        ));
    }

    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.nNumberOfLinks != 1 {
        return Err(io::Error::other("File has multiple hard links"));
    }
    Ok(Stamp {
        volume: info.dwVolumeSerialNumber,
        index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        created: metadata.creation_time(),
        modified: metadata.last_write_time(),
        bytes: metadata.len(),
    })
}

/// The user's Downloads, Desktop and Documents folders, wherever they are redirected
/// (for example into OneDrive). Missing folders are left out.
pub fn user_folders() -> Vec<PathBuf> {
    [&FOLDERID_Downloads, &FOLDERID_Desktop, &FOLDERID_Documents]
        .into_iter()
        .filter_map(|id| known_folder_flags(id, 0).ok())
        .filter(|p| p.is_dir())
        .collect()
}

fn known_folder(id: &GUID) -> io::Result<PathBuf> {
    known_folder_flags(id, KF_FLAG_DEFAULT_PATH as u32)
}

fn known_folder_flags(id: &GUID, flags: u32) -> io::Result<PathBuf> {
    let mut raw = null_mut();
    let result = unsafe { SHGetKnownFolderPath(id, flags, null_mut(), &mut raw) };
    let path = if result >= 0 && !raw.is_null() {
        // The Shell returns a NUL-terminated allocation owned by the caller.
        let length = (0..)
            .take_while(|&index| unsafe { *raw.add(index) != 0 })
            .count();
        let wide = unsafe { std::slice::from_raw_parts(raw, length) };
        Ok(PathBuf::from(OsString::from_wide(wide)))
    } else {
        Err(io::Error::other(format!(
            "Windows folder lookup failed (0x{result:08X})"
        )))
    };
    unsafe { CoTaskMemFree(raw.cast()) };
    path
}

fn recycle_bin_size() -> Result<Size, String> {
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        i64Size: 0,
        i64NumItems: 0,
    };
    let result = unsafe { SHQueryRecycleBinW(ALL_DRIVES.as_ptr(), &mut info) };
    if result < 0 {
        return Err(format!(
            "Windows could not measure the Recycle Bin (0x{result:08X})"
        ));
    }
    Ok(Size {
        bytes: info.i64Size.max(0) as u64,
        files: info.i64NumItems.max(0) as u64,
    })
}

fn empty_recycle_bin(preview: Size) -> DeleteReport {
    let mut report = DeleteReport::default();
    let before = match recycle_bin_size() {
        Ok(size) if size.bytes == preview.bytes && size.files == preview.files => size,
        Ok(_) => {
            report
                .errors
                .push("The Recycle Bin changed. Scan it again before emptying it.".into());
            return report;
        }
        Err(error) => {
            report.errors.push(error);
            return report;
        }
    };
    let result = unsafe {
        SHEmptyRecycleBinW(
            null_mut(),
            ALL_DRIVES.as_ptr(),
            SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
        )
    };
    if result < 0 {
        report.errors.push(format!(
            "Windows could not completely empty the Recycle Bin (0x{result:08X})"
        ));
    }
    match recycle_bin_size() {
        Ok(after) => {
            report.freed = before.bytes.saturating_sub(after.bytes);
            report.files = before.files.saturating_sub(after.files);
        }
        Err(error) => report.errors.push(error),
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn browser_caches_cover_real_profiles_only() {
        let local = tempdir().unwrap();
        let edge = local
            .path()
            .join("Microsoft")
            .join("Edge")
            .join("User Data");
        for profile in ["Default", "Profile 1", "Crashpad"] {
            fs::create_dir_all(edge.join(profile)).unwrap();
        }
        fs::write(edge.join("Default").join("Preferences"), b"{}").unwrap();
        fs::write(edge.join("Profile 1").join("Preferences"), b"{}").unwrap();
        let ff = local
            .path()
            .join("Mozilla")
            .join("Firefox")
            .join("Profiles")
            .join("abc.default");
        fs::create_dir_all(&ff).unwrap();

        let found = browser_caches(local.path());
        let (_, edge_roots) = found.iter().find(|(n, _)| n.contains("Edge")).unwrap();
        assert!(edge_roots.contains(&edge.join("Default").join("Cache")));
        assert!(edge_roots.contains(&edge.join("Profile 1").join("Code Cache")));
        assert!(!edge_roots
            .iter()
            .any(|p| p.starts_with(edge.join("Crashpad"))));
        // Never anything that holds browsing data.
        assert!(!edge_roots.iter().any(|p| {
            let n = p.file_name().unwrap().to_string_lossy().to_lowercase();
            n.contains("cookie") || n.contains("history") || n.contains("login")
        }));
        let (_, ff_roots) = found.iter().find(|(n, _)| n.contains("Firefox")).unwrap();
        assert_eq!(ff_roots, &vec![ff.join("cache2")]);
    }

    #[test]
    #[ignore = "Requires an interactive Windows account with a local Recycle Bin"]
    fn native_recycle_moves_a_fixture() {
        let dir = tempdir().unwrap();
        let path = dir
            .path()
            .canonicalize()
            .unwrap()
            .join("devcleanup-recycle-fixture.msi");
        fs::write(&path, b"disposable devCleanup test fixture").unwrap();
        let snapshot = PreviewFile::read(path.clone(), SystemTime::now() + DAY).unwrap();
        let _apartment = ShellApartment::initialize().unwrap();
        let recycled = recycle_shell_item(&snapshot).unwrap();
        assert!(!path.exists());
        // Remove the exact disposable fixture returned by the Shell.
        use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
        use windows::Win32::UI::Shell::{
            FileOperation, IFileOperation, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        };
        unsafe {
            let operation: IFileOperation =
                CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER).unwrap();
            operation
                .SetOperationFlags(FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT)
                .unwrap();
            operation.DeleteItem(&recycled, None).unwrap();
            operation.PerformOperations().unwrap();
            assert!(!operation.GetAnyOperationsAborted().unwrap().as_bool());
        }
    }

    #[test]
    fn installer_preview_only_includes_old_top_level_packages() {
        let dir = tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("nested")).unwrap();
        for name in [
            "Editor-Setup.exe",
            "VSCodeUserSetup-x64.exe",
            "Tool.MSI",
            "Tool-Uninstall-Setup.exe",
            "portable.exe",
            "live.msi.part",
            "nested/other.msi",
        ] {
            fs::write(root.join(name), b"example").unwrap();
        }

        let mut skipped = 0;
        let files = find_files(
            &root,
            SystemTime::now(),
            Kind::Installer,
            &mut skipped,
            &Progress::default(),
        );
        let mut names: Vec<_> = files
            .iter()
            .map(|file| file.path.file_name().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["Editor-Setup.exe", "Tool.MSI", "VSCodeUserSetup-x64.exe"]
        );
        assert_eq!(skipped, 0);
        assert!(find_files(
            &root,
            SystemTime::now() - DAY,
            Kind::Installer,
            &mut skipped,
            &Progress::default()
        )
        .is_empty());
    }

    #[test]
    fn directx_preview_preserves_shader_session_files_and_other_data() {
        let dir = tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("adapter")).unwrap();
        for name in [
            "adapter/old.DXCACHE",
            "adapter/session.idx",
            "adapter/session.val",
            "adapter/session.lock",
            "settings.json",
        ] {
            fs::write(root.join(name), b"example").unwrap();
        }
        let mut skipped = 0;
        let items = find_files(
            &root,
            SystemTime::now(),
            Kind::ShaderCache,
            &mut skipped,
            &Progress::default(),
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, root.join("adapter/old.DXCACHE"));
        assert_eq!(skipped, 0);
    }

    #[test]
    fn recycling_and_emptying_the_bin_cannot_share_a_cleanup_run() {
        let mut scan = Scan::default();
        scan.add(
            "Installer".into(),
            "example.msi".into(),
            Size::default(),
            Kind::Installer,
            vec![],
        );
        scan.add(
            "Recycle Bin".into(),
            "All drives".into(),
            Size::default(),
            Kind::RecycleBin,
            vec![],
        );
        let result = scan.clean(vec![0, 1]);
        assert!(matches!(result, Err(message) if message.contains("separate cleanup runs")));
    }

    #[test]
    fn cleanup_keeps_replaced_or_open_files_and_deletes_only_approved_files() {
        let dir = tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let original = root.join("moving.tmp");
        let locked = root.join("locked.tmp");
        let approved = root.join("approved.tmp");
        let hardlinked = root.join("keep.tmp");
        for path in [&original, &locked, &approved, &hardlinked] {
            fs::write(path, b"old").unwrap();
        }
        fs::hard_link(&hardlinked, root.join("keep-link.tmp")).unwrap();
        let cutoff = SystemTime::now() + DAY;
        let mut skipped = 0;
        let files = find_files(
            &root,
            cutoff,
            Kind::Temp,
            &mut skipped,
            &Progress::default(),
        );
        assert_eq!(files.len(), 3);
        assert_eq!(skipped, 2);

        let mut scan = Scan::default();
        scan.add(
            "Temp".into(),
            display(&root),
            Size { bytes: 9, files: 3 },
            Kind::Temp,
            files,
        );
        let unselected = root.join("unselected.msi");
        fs::write(&unselected, b"old").unwrap();
        scan.add(
            "Installer".into(),
            display(&unselected),
            Size { bytes: 3, files: 1 },
            Kind::Installer,
            vec![PreviewFile::read(unselected.clone(), cutoff).unwrap()],
        );
        fs::rename(&original, root.join("previous.tmp")).unwrap();
        fs::write(&original, b"new").unwrap();
        let _open = File::open(&locked).unwrap();
        let report = scan.clean(vec![0, 0]).unwrap();

        assert_eq!(
            (
                report.deleted.files,
                report.deleted.freed,
                report.deleted.errors.len()
            ),
            (1, 3, 2)
        );
        assert_eq!(fs::read(&original).unwrap(), b"new");
        assert!(locked.is_file());
        assert!(!approved.exists());
        assert!(hardlinked.is_file());
        assert!(unselected.is_file());
    }
}
