//! "What is taking space": a read-only size tree of a folder or drive.
//!
//! The walk is parallel and never follows links or junctions. To keep memory bounded on
//! a full drive, folders and files below [`KEEP`] are folded into one "smaller items"
//! entry per folder; everything at or above it can be drilled into.

use crate::progress::Progress;
use rayon::prelude::*;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Entries smaller than this are summarised instead of listed.
pub const KEEP: u64 = 1 << 20;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    pub name: String,
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    /// 0 folder, 1 file, 2 folded smaller items.
    pub kind: u8,
    #[serde(skip)]
    pub children: Vec<Node>,
}

pub const DIR: u8 = 0;
pub const FILE: u8 = 1;
pub const REST: u8 = 2;

impl Node {
    fn leaf(name: String, bytes: u64, kind: u8) -> Node {
        Node {
            name,
            bytes,
            files: u64::from(kind == FILE),
            dirs: 0,
            kind,
            children: Vec::new(),
        }
    }
}

/// Measure `root`. `cancel` stops the walk early; the partial tree is still returned.
pub fn measure(root: &Path, progress: &Progress, cancel: &AtomicBool) -> Node {
    let name = root
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    let mut node = walk(root, progress, cancel);
    node.name = name;
    node
}

fn walk(dir: &Path, progress: &Progress, cancel: &AtomicBool) -> Node {
    let mut node = Node {
        name: dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        bytes: 0,
        files: 0,
        dirs: 0,
        kind: DIR,
        children: Vec::new(),
    };
    if cancel.load(Ordering::Relaxed) {
        return node;
    }
    progress.dirs.fetch_add(1, Ordering::Relaxed);
    progress.set_current(dir);
    let Ok(rd) = std::fs::read_dir(dir) else {
        return node;
    };

    let mut subdirs: Vec<PathBuf> = Vec::new();
    let (mut rest, mut rest_files) = (0u64, 0u64);
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        // Symlinks and junctions report neither is_dir nor is_file: never followed.
        if ft.is_dir() {
            subdirs.push(e.path());
        } else if ft.is_file() {
            let len = e.metadata().map(|m| m.len()).unwrap_or(0);
            node.bytes += len;
            node.files += 1;
            progress.found.fetch_add(1, Ordering::Relaxed);
            progress.bytes.fetch_add(len, Ordering::Relaxed);
            if len >= KEEP {
                node.children.push(Node::leaf(
                    e.file_name().to_string_lossy().into_owned(),
                    len,
                    FILE,
                ));
            } else {
                rest += len;
                rest_files += 1;
            }
        }
    }

    let subs: Vec<Node> = subdirs
        .par_iter()
        .map(|d| walk(d, progress, cancel))
        .collect();
    for sub in subs {
        node.bytes += sub.bytes;
        node.files += sub.files;
        node.dirs += sub.dirs + 1;
        if sub.bytes >= KEEP {
            node.children.push(sub);
        } else {
            rest += sub.bytes;
            rest_files += sub.files;
        }
    }
    if rest > 0 {
        let mut folded = Node::leaf(String::new(), rest, REST);
        folded.files = rest_files;
        node.children.push(folded);
    }
    node.children.sort_by_key(|c| std::cmp::Reverse(c.bytes));
    node
}

/// Follow `path` (child indexes from the root) down the tree.
pub fn find<'a>(root: &'a Node, path: &[usize]) -> Option<&'a Node> {
    path.iter().try_fold(root, |node, &i| node.children.get(i))
}

/// Absolute path of the node at `path`, or `None` for folded entries.
pub fn full_path(root: &Node, path: &[usize]) -> Option<PathBuf> {
    let mut out = PathBuf::from(&root.name);
    let mut node = root;
    for &i in path {
        node = node.children.get(i)?;
        if node.kind == REST {
            return None;
        }
        out.push(&node.name);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_roll_up_and_small_entries_fold() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big");
        std::fs::create_dir_all(big.join("deeper")).unwrap();
        std::fs::write(
            big.join("deeper").join("blob.bin"),
            vec![0u8; 2 * KEEP as usize],
        )
        .unwrap();
        std::fs::write(dir.path().join("small.txt"), b"hello").unwrap();
        std::fs::create_dir(dir.path().join("tiny")).unwrap();
        std::fs::write(dir.path().join("tiny").join("a"), b"12345678").unwrap();

        let root = measure(dir.path(), &Progress::default(), &AtomicBool::new(false));
        assert_eq!(root.bytes, 2 * KEEP + 13);
        assert_eq!(root.files, 3);
        assert_eq!(root.children[0].name, "big");
        assert_eq!(root.children[0].kind, DIR);
        let rest = root.children.iter().find(|c| c.kind == REST).unwrap();
        assert_eq!((rest.bytes, rest.files), (13, 2));
        let blob = find(&root, &[0, 0, 0]).unwrap();
        assert_eq!((blob.kind, blob.bytes), (FILE, 2 * KEEP));
        assert_eq!(
            full_path(&root, &[0, 0, 0]).unwrap(),
            dir.path().join("big").join("deeper").join("blob.bin")
        );
        assert!(full_path(&root, &[1]).is_none());
    }
}
