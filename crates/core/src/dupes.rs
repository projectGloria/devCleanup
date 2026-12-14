//! Duplicate file finder. Files are grouped by size, then by a hash of their first and
//! last 64 KB, then by a full-content hash, and every member is finally compared byte for
//! byte with the group's first file. Removal only ever moves files to the Recycle Bin,
//! re-checks each file against its scan-time snapshot, and always keeps one copy.

use crate::cleanup::PreviewFile;
use crate::progress::Progress;
use serde::Serialize;
use std::collections::HashMap;
use std::fs::File;
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rayon::prelude::*;

const EDGE: usize = 64 * 1024;
/// Folders that hold tool-managed copies on purpose.
const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "$recycle.bin",
    "system volume information",
];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DupFile {
    pub id: usize,
    pub path: String,
    /// Seconds since the Unix epoch.
    pub modified: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    /// Size of one copy.
    pub bytes: u64,
    pub files: Vec<DupFile>,
}

#[derive(Default)]
pub struct Scan {
    pub groups: Vec<Group>,
    snapshots: Vec<(usize, PreviewFile)>, // (group index, file) by id
}

#[derive(Default, Serialize)]
pub struct RecycleReport {
    pub recycled: u64,
    pub bytes: u64,
    pub errors: Vec<String>,
}

/// Find duplicate files of at least `min_bytes` under `roots`.
pub fn find(roots: &[PathBuf], min_bytes: u64, progress: &Progress, cancel: &AtomicBool) -> Scan {
    progress.steps.store(3, Ordering::Relaxed);
    progress.set_phase("Listing files");
    let mut files: Vec<(u64, PathBuf)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for root in roots {
        // Overlapping roots (Documents inside a chosen folder) must not double-list files.
        list(root, min_bytes, progress, cancel, &mut files);
    }
    files.retain(|(_, p)| seen.insert(crate::excludes::norm(p)));
    progress.finish_step();

    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    for (len, path) in files {
        by_size.entry(len).or_default().push(path);
    }
    let candidates: Vec<(u64, Vec<PathBuf>)> =
        by_size.into_iter().filter(|(_, v)| v.len() > 1).collect();

    progress.set_phase("Comparing file beginnings and ends");
    progress.found.store(0, Ordering::Relaxed);
    progress.bytes.store(0, Ordering::Relaxed);
    let partial = split(candidates, progress, cancel, edge_hash);
    progress.finish_step();

    progress.set_phase("Comparing full contents");
    let full = split(partial, progress, cancel, |p, _| full_hash(p));
    let confirmed: Vec<(u64, Vec<PathBuf>)> = full
        .into_par_iter()
        .filter_map(|(len, paths)| {
            let first = paths[0].clone();
            let same: Vec<PathBuf> = std::iter::once(first.clone())
                .chain(
                    paths
                        .into_iter()
                        .skip(1)
                        .filter(|p| same_bytes(&first, p).unwrap_or(false)),
                )
                .collect();
            (same.len() > 1).then_some((len, same))
        })
        .collect();
    progress.finish_step();

    let mut scan = Scan::default();
    let future = SystemTime::now() + Duration::from_secs(86_400);
    let mut groups: Vec<(u64, Vec<PreviewFile>)> = confirmed
        .into_iter()
        .map(|(len, paths)| {
            let snaps: Vec<PreviewFile> = paths
                .into_iter()
                .filter_map(|p| PreviewFile::read(p, future).ok())
                .collect();
            (len, snaps)
        })
        .filter(|(_, snaps)| snaps.len() > 1)
        .collect();
    // Biggest waste first: (copies - 1) * size.
    groups.sort_by_key(|(len, s)| std::cmp::Reverse(len * (s.len() as u64 - 1)));
    for (len, mut snaps) in groups {
        snaps.sort_by(|a, b| a.path.cmp(&b.path));
        let gi = scan.groups.len();
        let mut files = Vec::new();
        for snap in snaps {
            let id = scan.snapshots.len();
            files.push(DupFile {
                id,
                path: display(&snap.path),
                modified: modified(&snap.path),
            });
            scan.snapshots.push((gi, snap));
        }
        scan.groups.push(Group { bytes: len, files });
    }
    scan
}

impl Scan {
    /// Move the chosen copies to the Recycle Bin. A group whose every copy is chosen is
    /// refused: one copy always stays.
    pub fn recycle(&self, ids: &[usize]) -> RecycleReport {
        let mut report = RecycleReport::default();
        let chosen: std::collections::HashSet<usize> = ids.iter().copied().collect();
        for (gi, group) in self.groups.iter().enumerate() {
            let picked: Vec<usize> = group
                .files
                .iter()
                .map(|f| f.id)
                .filter(|id| chosen.contains(id))
                .collect();
            if picked.is_empty() {
                continue;
            }
            if picked.len() == group.files.len() {
                report.errors.push(format!(
                    "{}: every copy was selected; kept all of them",
                    group.files[0].path
                ));
                continue;
            }
            for id in picked {
                let (owner, snap) = &self.snapshots[id];
                debug_assert_eq!(*owner, gi);
                match snap.recycle() {
                    Ok(()) => {
                        report.recycled += 1;
                        report.bytes += snap.bytes();
                    }
                    Err(e) => report.errors.push(format!("{}: {e}", display(&snap.path))),
                }
            }
        }
        report
    }
}

fn list(
    dir: &Path,
    min: u64,
    progress: &Progress,
    cancel: &AtomicBool,
    out: &mut Vec<(u64, PathBuf)>,
) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    progress.dirs.fetch_add(1, Ordering::Relaxed);
    progress.set_current(dir);
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            if !SKIP_DIRS.contains(&name.as_str()) {
                list(&e.path(), min, progress, cancel, out);
            }
        } else if ft.is_file() {
            let Ok(meta) = e.metadata() else { continue };
            if meta.len() >= min {
                progress.found.fetch_add(1, Ordering::Relaxed);
                progress.bytes.fetch_add(meta.len(), Ordering::Relaxed);
                out.push((meta.len(), e.path()));
            }
        }
    }
}

/// Re-group every bucket by `key`, keeping only sub-groups with 2+ members.
fn split(
    buckets: Vec<(u64, Vec<PathBuf>)>,
    progress: &Progress,
    cancel: &AtomicBool,
    key: impl Fn(&Path, u64) -> io::Result<u64> + Sync,
) -> Vec<(u64, Vec<PathBuf>)> {
    buckets
        .into_par_iter()
        .flat_map_iter(|(len, paths)| {
            let mut by: HashMap<u64, Vec<PathBuf>> = HashMap::new();
            for p in paths {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                progress.set_current(&p);
                progress.dirs.fetch_add(1, Ordering::Relaxed);
                if let Ok(k) = key(&p, len) {
                    by.entry(k).or_default().push(p);
                }
            }
            let groups: Vec<(u64, Vec<PathBuf>)> = by
                .into_values()
                .filter(|v| v.len() > 1)
                .map(|v| (len, v))
                .collect();
            for (len, v) in &groups {
                progress.found.fetch_add(v.len() as u64, Ordering::Relaxed);
                progress
                    .bytes
                    .fetch_add(len * (v.len() as u64 - 1), Ordering::Relaxed);
            }
            groups
        })
        .collect()
}

fn edge_hash(path: &Path, len: u64) -> io::Result<u64> {
    let mut f = File::open(path)?;
    let mut h = DefaultHasher::new();
    let mut buf = vec![0u8; EDGE];
    let n = read_full(&mut f, &mut buf)?;
    h.write(&buf[..n]);
    if len > EDGE as u64 * 2 {
        f.seek(SeekFrom::End(-(EDGE as i64)))?;
        let n = read_full(&mut f, &mut buf)?;
        h.write(&buf[..n]);
    }
    Ok(h.finish())
}

fn full_hash(path: &Path) -> io::Result<u64> {
    let mut f = File::open(path)?;
    let mut h = DefaultHasher::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(h.finish());
        }
        h.write(&buf[..n]);
    }
}

fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut fa, mut fb) = (File::open(a)?, File::open(b)?);
    let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        let na = read_full(&mut fa, &mut ba)?;
        let nb = read_full(&mut fb, &mut bb)?;
        if na != nb || ba[..na] != bb[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

fn read_full(f: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

fn modified(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn display(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_identical_files_and_ignores_lookalikes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let mut middle_differs = body.clone();
        middle_differs[150_000] ^= 1; // same size, same first/last 64 KB
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("a.bin"), &body).unwrap();
        std::fs::write(root.join("sub").join("a copy.bin"), &body).unwrap();
        std::fs::write(root.join("near.bin"), &middle_differs).unwrap();
        std::fs::write(root.join("small.txt"), b"x").unwrap();
        std::fs::write(root.join("small2.txt"), b"x").unwrap();

        let scan = find(
            &[root.clone(), root.join("sub")],
            1024,
            &Progress::default(),
            &AtomicBool::new(false),
        );
        assert_eq!(
            scan.groups.len(),
            1,
            "only the true pair; tiny files are below the minimum"
        );
        let g = &scan.groups[0];
        assert_eq!(g.bytes, body.len() as u64);
        assert_eq!(
            g.files.len(),
            2,
            "overlapping roots must not list a file twice"
        );

        // Selecting every copy is refused.
        let all: Vec<usize> = g.files.iter().map(|f| f.id).collect();
        let report = scan.recycle(&all);
        assert_eq!(report.recycled, 0);
        assert_eq!(report.errors.len(), 1);
        assert!(root.join("a.bin").exists() && root.join("sub").join("a copy.bin").exists());
    }
}
