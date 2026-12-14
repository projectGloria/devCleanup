// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use devclean_core::{
    caches, fsutil, usage, Candidate, Progress, RuleSet, ScanOptions, ScanStats, Snapshot,
};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::ipc::Channel;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_notification::NotificationExt;

/// The backend keeps the authoritative candidate list. `delete_items` takes ids, never
/// paths: the UI cannot ask to delete anything the scanner didn't classify.
#[derive(Default)]
struct AppState {
    candidates: Mutex<HashMap<u64, Candidate>>,
    cancel: Mutex<Arc<AtomicBool>>,
    scan_id: std::sync::atomic::AtomicU64,
    #[cfg(windows)]
    cleanup: Mutex<(u32, Option<devclean_core::cleanup::Scan>)>,
    /// Last space-usage tree; the UI asks for one level at a time.
    usage: Mutex<Option<usage::Node>>,
    usage_cancel: Mutex<Arc<AtomicBool>>,
    #[cfg(windows)]
    dupes: Mutex<(u32, Option<devclean_core::dupes::Scan>)>,
    dupes_cancel: Mutex<Arc<AtomicBool>>,
}

/// Swap in a fresh cancel flag, cancelling whatever used the old one.
fn fresh_cancel(slot: &Mutex<Arc<AtomicBool>>) -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut slot = slot.lock().unwrap();
    slot.store(true, Ordering::Relaxed);
    *slot = Arc::clone(&cancel);
    cancel
}

#[derive(Serialize, Clone)]
#[serde(tag = "type", rename_all = "camelCase")]
enum ScanEvent {
    Batch {
        items: Vec<Candidate>,
    },
    /// `queued`: discovered folders not read yet. `sizing`: candidates being measured.
    /// `current`: the folder a worker touched most recently.
    Progress {
        dirs: u64,
        found: u64,
        bytes: u64,
        errors: u64,
        queued: u64,
        sizing: u64,
        current: String,
    },
    #[serde(rename_all = "camelCase")]
    Done {
        dirs: u64,
        errors: u64,
        ms: u64,
        cancelled: bool,
    },
}

#[derive(Serialize, Clone)]
#[serde(tag = "type", rename_all = "camelCase")]
enum DeleteEvent {
    /// Folders renamed out of the way — gone from the user's point of view.
    Staged { ids: Vec<u64>, failed: Vec<u64> },
    /// Periodic snapshot (every `TICK`) of everything in flight.
    Progress {
        done: usize,
        total: usize,
        freed: u64,
        files: u64,
        ms: u64,
        active: Vec<Active>,
    },
    /// One folder fully purged.
    Item {
        id: u64,
        freed: u64,
        files: u64,
        errors: usize,
    },
    Done {
        freed: u64,
        files: u64,
        ms: u64,
        errors: Vec<String>,
    },
}

#[derive(Serialize, Clone)]
struct Active {
    id: u64,
    freed: u64,
    files: u64,
    /// Sub-folder being emptied right now, shown relative to the original folder name.
    current: Option<String>,
}

/// One folder being purged. `state`: 0 queued, 1 running, 2 finished.
struct Job {
    id: u64,
    name: String,
    staged: PathBuf,
    live: fsutil::Live,
    state: AtomicU8,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Drive {
    path: String,
    total: u64,
    free: u64,
    removable: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CacheResult {
    id: String,
    freed: u64,
    errors: Vec<String>,
}

/// Batching interval for streaming results. One IPC message per candidate would make
/// React re-render thousands of times during a full-drive scan; 16 flushes/s is smooth
/// enough to look live and cheap enough to be invisible in a profile.
const FLUSH: Duration = Duration::from_millis(60);
/// Delete progress cadence: ~10 fps is smooth for bars without flooding IPC.
const TICK: Duration = Duration::from_millis(100);

#[tauri::command]
fn start_scan(
    roots: Vec<String>,
    excludes: Option<Vec<String>>,
    on_event: Channel<ScanEvent>,
    state: State<'_, Arc<AppState>>,
) {
    let cancel = Arc::new(AtomicBool::new(false));
    let current_scan_id = state.scan_id.fetch_add(1, Ordering::Relaxed) + 1;
    // Cancel any scan still running, then swap in this scan's flag.
    {
        let mut slot = state.cancel.lock().unwrap();
        slot.store(true, Ordering::Relaxed);
        *slot = Arc::clone(&cancel);
    }
    state.candidates.lock().unwrap().clear();
    let state = state.inner().clone();

    std::thread::spawn(move || {
        let t0 = Instant::now();
        let rules = RuleSet::embedded();
        let mut opts = ScanOptions::new(roots.into_iter().map(PathBuf::from).collect());
        opts.cancel = Arc::clone(&cancel);
        // The user's "Never touch" list: the walker neither enters nor matches these.
        for ex in excludes
            .unwrap_or_default()
            .iter()
            .filter(|e| !e.trim().is_empty())
        {
            opts.excludes.add_path(std::path::Path::new(ex));
        }
        let stats = Arc::new(ScanStats::default());
        let pending: Arc<Mutex<Vec<Candidate>>> = Arc::default();
        let finished = Arc::new(AtomicBool::new(false));

        // Flusher thread: drains the pending buffer on a fixed cadence.
        let flusher = {
            let (pending, stats, finished, ch, state) = (
                Arc::clone(&pending),
                Arc::clone(&stats),
                Arc::clone(&finished),
                on_event.clone(),
                Arc::clone(&state),
            );
            let cancel = Arc::clone(&cancel);
            std::thread::spawn(move || loop {
                let done = finished.load(Ordering::Acquire);
                let is_superseded = state.scan_id.load(Ordering::Relaxed) != current_scan_id;
                if is_superseded {
                    break;
                }
                let is_cancelled = cancel.load(Ordering::Relaxed);
                let items = std::mem::take(&mut *pending.lock().unwrap());
                if !items.is_empty() {
                    let mut map = state.candidates.lock().unwrap();
                    if state.scan_id.load(Ordering::Relaxed) == current_scan_id {
                        for c in &items {
                            map.insert(c.id, c.clone());
                        }
                    }
                    drop(map);
                    let _ = ch.send(ScanEvent::Batch { items });
                }
                if is_cancelled {
                    break;
                }
                let _ = ch.send(ScanEvent::Progress {
                    dirs: stats.dirs.load(Ordering::Relaxed),
                    found: stats.found.load(Ordering::Relaxed),
                    bytes: stats.bytes.load(Ordering::Relaxed),
                    errors: stats.errors.load(Ordering::Relaxed),
                    queued: stats.queued.load(Ordering::Relaxed),
                    sizing: stats.sizing.load(Ordering::Relaxed),
                    current: stats.current(),
                });
                if done {
                    break;
                }
                std::thread::sleep(FLUSH);
            })
        };

        devclean_core::scan(&rules, &opts, &stats, &|c| pending.lock().unwrap().push(c));
        finished.store(true, Ordering::Release);
        let _ = flusher.join();
        let _ = on_event.send(ScanEvent::Done {
            dirs: stats.dirs.load(Ordering::Relaxed),
            errors: stats.errors.load(Ordering::Relaxed),
            ms: t0.elapsed().as_millis() as u64,
            cancelled: cancel.load(Ordering::Relaxed),
        });
    });
}

#[tauri::command]
fn cancel_scan(state: State<'_, Arc<AppState>>) {
    state.cancel.lock().unwrap().store(true, Ordering::Relaxed);
}

#[tauri::command]
fn delete_items(ids: Vec<u64>, on_event: Channel<DeleteEvent>, state: State<'_, Arc<AppState>>) {
    let targets: Vec<(u64, PathBuf)> = {
        let map = state.candidates.lock().unwrap();
        ids.iter()
            .filter_map(|id| {
                map.get(id).map(|c| {
                    let p = if c.real_path.as_os_str().is_empty() {
                        PathBuf::from(&c.path)
                    } else {
                        c.real_path.clone()
                    };
                    (*id, p)
                })
            })
            .collect()
    };
    let state = state.inner().clone();
    std::thread::spawn(move || {
        fsutil::set_background_priority();
        let t0 = Instant::now();
        // Phase 1: stage (rename) everything — milliseconds, then the UI can drop rows.
        let mut jobs = Vec::new();
        let (mut ok, mut failed) = (Vec::new(), Vec::new());
        let mut errors = Vec::new();
        for (id, path) in targets {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let staged = match fsutil::stage(&path) {
                Ok(p) => p,
                Err(e) => {
                    failed.push(id);
                    errors.push(format!(
                        "{}: cannot stage (locked or in-use): {e}",
                        path.display()
                    ));
                    continue;
                }
            };
            ok.push(id);
            jobs.push(Job {
                id,
                name,
                staged,
                live: fsutil::Live::default(),
                state: AtomicU8::new(0),
            });
        }
        {
            let mut map = state.candidates.lock().unwrap();
            for id in &ok {
                map.remove(id);
            }
        }
        let _ = on_event.send(DeleteEvent::Staged { ids: ok, failed });

        // Phase 2: purge in parallel while a ticker samples the live counters.
        // Scoped threads let the ticker borrow `jobs` without Arc-wrapping each one.
        let total = jobs.len();
        let done = AtomicUsize::new(0);
        let finished = AtomicBool::new(false);
        let errs = Mutex::new(errors);
        let totals = |jobs: &[Job]| {
            jobs.iter().fold((0, 0), |(b, f), j| {
                (
                    b + j.live.freed.load(Ordering::Relaxed),
                    f + j.live.files.load(Ordering::Relaxed),
                )
            })
        };
        std::thread::scope(|sc| {
            sc.spawn(|| {
                while !finished.load(Ordering::Acquire) {
                    let (freed, files) = totals(&jobs);
                    let active = jobs
                        .iter()
                        .filter(|j| j.state.load(Ordering::Acquire) == 1)
                        .map(|j| Active {
                            id: j.id,
                            freed: j.live.freed.load(Ordering::Relaxed),
                            files: j.live.files.load(Ordering::Relaxed),
                            current: current_rel(j),
                        })
                        .collect();
                    let _ = on_event.send(DeleteEvent::Progress {
                        done: done.load(Ordering::Relaxed),
                        total,
                        freed,
                        files,
                        ms: t0.elapsed().as_millis() as u64,
                        active,
                    });
                    std::thread::sleep(TICK);
                }
            });
            jobs.par_iter().for_each(|j| {
                j.state.store(1, Ordering::Release);
                let e = fsutil::purge_live(&j.staged, &j.live);
                j.state.store(2, Ordering::Release);
                done.fetch_add(1, Ordering::Relaxed);
                let _ = on_event.send(DeleteEvent::Item {
                    id: j.id,
                    freed: j.live.freed.load(Ordering::Relaxed),
                    files: j.live.files.load(Ordering::Relaxed),
                    errors: e.len(),
                });
                errs.lock().unwrap().extend(e);
            });
            finished.store(true, Ordering::Release);
        });
        let (freed, files) = totals(&jobs);
        let _ = on_event.send(DeleteEvent::Done {
            freed,
            files,
            ms: t0.elapsed().as_millis() as u64,
            errors: errs.into_inner().unwrap_or_default(),
        });
    });
}

/// `<trash root>` -> `node_modules`: the staging name is an implementation
/// detail; the user recognizes the original folder name.
fn current_rel(j: &Job) -> Option<String> {
    let cur = j.live.current.try_lock().ok()?.clone()?;
    let rel = cur.strip_prefix(&j.staged).ok()?;
    Some(
        PathBuf::from(&j.name)
            .join(rel)
            .to_string_lossy()
            .into_owned(),
    )
}

/// Run `work` while a ticker streams `progress` snapshots every `TICK`, plus a final
/// one when the work returns so the UI ends on exact numbers.
fn with_progress<T>(progress: &Progress, ch: &Channel<Snapshot>, work: impl FnOnce() -> T) -> T {
    let finished = AtomicBool::new(false);
    std::thread::scope(|sc| {
        sc.spawn(|| {
            while !finished.load(Ordering::Acquire) {
                let _ = ch.send(progress.snapshot());
                std::thread::sleep(TICK);
            }
        });
        let out = work();
        finished.store(true, Ordering::Release);
        let _ = ch.send(progress.snapshot());
        out
    })
}

#[tauri::command]
async fn list_caches(on_progress: Channel<Snapshot>) -> Vec<caches::CacheInfo> {
    // Sizing + `where` probes block; keep them off the async runtime's worker.
    tauri::async_runtime::spawn_blocking(move || {
        let progress = Progress::default();
        with_progress(&progress, &on_progress, || caches::detect_with(&progress))
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
async fn clean_caches(ids: Vec<String>, on_progress: Channel<Snapshot>) -> Vec<CacheResult> {
    tauri::async_runtime::spawn_blocking(move || {
        fsutil::set_background_priority();
        let progress = Progress::with_steps(ids.len() as u64);
        // Caches clean in parallel; the phase lists the ones still running.
        let active: Mutex<Vec<&'static str>> = Mutex::default();
        let show = |active: &[&str]| progress.set_phase(&active.join(", "));
        with_progress(&progress, &on_progress, || {
            ids.par_iter()
                .map(|id| {
                    let name = caches::name_of(id).unwrap_or("cache");
                    {
                        let mut a = active.lock().unwrap();
                        a.push(name);
                        show(&a);
                    }
                    let r = caches::clean(id);
                    {
                        let mut a = active.lock().unwrap();
                        a.retain(|n| *n != name);
                        show(&a);
                    }
                    progress.bytes.fetch_add(r.freed, Ordering::Relaxed);
                    progress.found.fetch_add(r.files, Ordering::Relaxed);
                    progress.finish_step();
                    CacheResult {
                        id: id.clone(),
                        freed: r.freed,
                        errors: r.errors,
                    }
                })
                .collect()
        })
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
async fn scan_cleanup(
    on_progress: Channel<Snapshot>,
    state: State<'_, Arc<AppState>>,
) -> Result<serde_json::Value, String> {
    #[cfg(windows)]
    {
        let state = Arc::clone(state.inner());
        return tauri::async_runtime::spawn_blocking(move || {
            // Scan without the lock: a long scan must not block a cleanup of the previous one.
            let progress = Progress::default();
            let scan = with_progress(&progress, &on_progress, || {
                devclean_core::cleanup::scan_with(&progress)
            });
            let mut current = state
                .cleanup
                .lock()
                .map_err(|_| "Could not access the cleanup scan.")?;
            current.0 = current.0.wrapping_add(1);
            let result = serde_json::json!({
                "scanId": current.0,
                "items": scan.items().collect::<Vec<_>>(),
                "notices": scan.notices,
            });
            current.1 = Some(scan);
            Ok(result)
        })
        .await
        .map_err(|error| error.to_string())?;
    }
    #[cfg(not(windows))]
    {
        let _ = (on_progress, state);
        Err("PC Cleanup is available on Windows.".into())
    }
}

#[tauri::command]
async fn run_cleanup(
    scan_id: u32,
    ids: Vec<usize>,
    state: State<'_, Arc<AppState>>,
) -> Result<serde_json::Value, String> {
    #[cfg(windows)]
    {
        let state = Arc::clone(state.inner());
        return tauri::async_runtime::spawn_blocking(move || {
            let mut current = state
                .cleanup
                .lock()
                .map_err(|_| "Could not access the cleanup scan.")?;
            if current.0 != scan_id {
                return Err("This cleanup scan has expired. Scan again to continue.".into());
            }
            let scan = current.1.take().ok_or("Scan again to continue.")?;
            let report = scan.clean(ids)?;
            serde_json::to_value(report).map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())?;
    }
    #[cfg(not(windows))]
    {
        let _ = (scan_id, ids, state);
        Err("PC Cleanup is available on Windows.".into())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageLevel {
    /// Absolute folder path of this level.
    path: String,
    bytes: u64,
    files: u64,
    dirs: u64,
    children: Vec<usage::Node>,
    cancelled: bool,
}

fn usage_level(root: &usage::Node, at: &[usize], cancelled: bool) -> Result<UsageLevel, String> {
    let node = usage::find(root, at).ok_or("That folder is no longer in the results.")?;
    let path = usage::full_path(root, at).ok_or("That entry cannot be opened.")?;
    Ok(UsageLevel {
        path: path.display().to_string(),
        bytes: node.bytes,
        files: node.files,
        dirs: node.dirs,
        children: node.children.clone(), // one level: grandchildren are not serialized
        cancelled,
    })
}

#[tauri::command]
async fn measure_usage(
    root: String,
    on_progress: Channel<Snapshot>,
    state: State<'_, Arc<AppState>>,
) -> Result<UsageLevel, String> {
    let state = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let path = PathBuf::from(&root);
        if !path.is_absolute() || !path.is_dir() {
            return Err(format!("{root} is not a folder."));
        }
        let cancel = fresh_cancel(&state.usage_cancel);
        let progress = Progress::default();
        progress.set_phase("Measuring folders");
        let tree = with_progress(&progress, &on_progress, || {
            usage::measure(&path, &progress, &cancel)
        });
        let level = usage_level(&tree, &[], cancel.load(Ordering::Relaxed));
        *state.usage.lock().unwrap() = Some(tree);
        level
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn usage_children(at: Vec<usize>, state: State<'_, Arc<AppState>>) -> Result<UsageLevel, String> {
    let tree = state.usage.lock().unwrap();
    usage_level(tree.as_ref().ok_or("Measure a folder first.")?, &at, false)
}

#[tauri::command]
fn cancel_usage(state: State<'_, Arc<AppState>>) {
    state
        .usage_cancel
        .lock()
        .unwrap()
        .store(true, Ordering::Relaxed);
}

#[tauri::command]
fn dupe_default_roots() -> Vec<String> {
    #[cfg(windows)]
    return devclean_core::cleanup::user_folders()
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    #[cfg(not(windows))]
    Vec::new()
}

#[tauri::command]
async fn find_duplicates(
    roots: Vec<String>,
    min_bytes: u64,
    on_progress: Channel<Snapshot>,
    state: State<'_, Arc<AppState>>,
) -> Result<serde_json::Value, String> {
    #[cfg(windows)]
    {
        let state = Arc::clone(state.inner());
        return tauri::async_runtime::spawn_blocking(move || {
            let roots: Vec<PathBuf> = roots.into_iter().map(PathBuf::from).filter(|p| p.is_absolute() && p.is_dir()).collect();
            if roots.is_empty() {
                return Err("Choose at least one folder.".to_string());
            }
            let cancel = fresh_cancel(&state.dupes_cancel);
            let progress = Progress::default();
            let scan = with_progress(&progress, &on_progress, || {
                devclean_core::dupes::find(&roots, min_bytes.max(1), &progress, &cancel)
            });
            let mut current = state.dupes.lock().unwrap();
            current.0 = current.0.wrapping_add(1);
            let out = serde_json::json!({ "scanId": current.0, "groups": scan.groups, "cancelled": cancel.load(Ordering::Relaxed) });
            current.1 = Some(scan);
            Ok(out)
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    {
        let _ = (roots, min_bytes, on_progress, state);
        Err("The duplicate finder is available on Windows.".into())
    }
}

#[tauri::command]
fn cancel_duplicates(state: State<'_, Arc<AppState>>) {
    state
        .dupes_cancel
        .lock()
        .unwrap()
        .store(true, Ordering::Relaxed);
}

#[tauri::command]
async fn recycle_duplicates(
    scan_id: u32,
    ids: Vec<usize>,
    state: State<'_, Arc<AppState>>,
) -> Result<serde_json::Value, String> {
    #[cfg(windows)]
    {
        let state = Arc::clone(state.inner());
        return tauri::async_runtime::spawn_blocking(move || {
            let mut current = state.dupes.lock().unwrap();
            if current.0 != scan_id {
                return Err("These duplicate results have expired. Search again.".to_string());
            }
            // One use per scan: files moved now would make a second pass act on stale data.
            let scan = current.1.take().ok_or("Search again to continue.")?;
            serde_json::to_value(scan.recycle(&ids)).map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    {
        let _ = (scan_id, ids, state);
        Err("The duplicate finder is available on Windows.".into())
    }
}

/// Reclaimable bytes from safe caches and PC Cleanup, for scheduled checks. Nothing is
/// stored, so an open cleanup review is not invalidated.
#[tauri::command]
async fn quick_check() -> serde_json::Value {
    tauri::async_runtime::spawn_blocking(|| {
        fsutil::set_background_priority();
        let caches: u64 = caches::detect()
            .iter()
            .filter(|c| matches!(c.tier, devclean_core::Tier::Safe))
            .map(|c| c.bytes)
            .sum();
        #[cfg(windows)]
        let cleanup: u64 = devclean_core::cleanup::scan()
            .items()
            .map(|i| i.size.bytes)
            .sum();
        #[cfg(not(windows))]
        let cleanup = 0u64;
        serde_json::json!({ "caches": caches, "cleanup": cleanup })
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
fn notify(app: AppHandle, title: String, body: String) -> Result<(), String> {
    app.notification()
        .builder()
        .title(title)
        .body(body)
        .show()
        .map_err(|e| e.to_string())
}

/// Write an exported report. Only plain-text report types, only where the save dialog
/// pointed.
#[tauri::command]
fn save_report(path: String, contents: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if !p.is_absolute() || !matches!(ext.as_deref(), Some("csv" | "md" | "txt")) {
        return Err("Reports are saved as .csv or .md files.".into());
    }
    std::fs::write(&p, contents).map_err(|e| format!("Could not save the report: {e}"))
}

#[tauri::command]
fn open_disk_cleanup() -> Result<(), String> {
    std::process::Command::new("cleanmgr.exe")
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not start Disk Cleanup: {e}"))
}

/// DISM needs administrator rights: ask Windows to elevate a console that stays open so
/// the user can watch it finish.
#[tauri::command]
fn run_component_cleanup() -> Result<(), String> {
    hidden("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            "Start-Process -FilePath cmd.exe -Verb RunAs -ArgumentList '/k dism.exe /Online /Cleanup-Image /StartComponentCleanup'",
        ])
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not start component cleanup: {e}"))
}

fn hidden(exe: &str) -> std::process::Command {
    let mut c = std::process::Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "devCleanup";
/// Started by Windows at sign-in: stay in the tray instead of opening a window.
const BACKGROUND_ARG: &str = "--background";

#[tauri::command]
fn get_autostart() -> bool {
    hidden("reg.exe")
        .args(["query", RUN_KEY, "/v", RUN_VALUE])
        .status()
        .is_ok_and(|s| s.success())
}

#[tauri::command]
fn set_autostart(enabled: bool) -> Result<(), String> {
    let status = if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let line = format!("\"{}\" {BACKGROUND_ARG}", exe.display());
        hidden("reg.exe")
            .args([
                "add", RUN_KEY, "/v", RUN_VALUE, "/t", "REG_SZ", "/d", &line, "/f",
            ])
            .status()
    } else {
        hidden("reg.exe")
            .args(["delete", RUN_KEY, "/v", RUN_VALUE, "/f"])
            .status()
    };
    match status {
        Ok(s) if s.success() || !enabled => Ok(()),
        Ok(_) => Err("Windows refused to update the startup entry.".into()),
        Err(e) => Err(e.to_string()),
    }
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    app.exit(0);
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open devCleanup", true, None::<&str>)?;
    let check = MenuItem::with_id(
        app,
        "check",
        "Check for reclaimable space",
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &check, &quit])?;
    TrayIconBuilder::with_id("main")
        .icon(
            app.default_window_icon()
                .cloned()
                .ok_or(tauri::Error::InvalidIcon(std::io::Error::other("no icon")))?,
        )
        .tooltip("devCleanup")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_main(app),
            // The window owns these flows: the check shares its settings, and quitting
            // must pass the same "cleanup still running" prompt as closing the window.
            "check" => {
                let _ = app.emit("tray-check", ());
            }
            "quit" => {
                show_main(app);
                let _ = app.emit("tray-quit", ());
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

#[tauri::command]
fn reveal(path: String) {
    let p = std::path::Path::new(&path);
    if p.is_absolute() && p.exists() {
        // `/select,` highlights the item in its parent folder.
        let _ = std::process::Command::new("explorer")
            .arg(format!("/select,{}", p.display()))
            .spawn();
    }
}

#[tauri::command]
fn open_recycle_bin() -> Result<(), String> {
    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg("shell:RecycleBinFolder")
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("Could not open the Recycle Bin: {error}"))
    }
    #[cfg(not(windows))]
    Err("The Recycle Bin is available on Windows.".into())
}

#[tauri::command]
fn list_drives() -> Vec<Drive> {
    drives()
}

#[cfg(windows)]
fn drives() -> Vec<Drive> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
    };
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let path = format!("{}:\\", (b'A' + i) as char);
            let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
            if kind != DRIVE_FIXED && kind != DRIVE_REMOVABLE {
                return None; // skip optical / network / RAM disks
            }
            let (mut free, mut total) = (0u64, 0u64);
            let ok = unsafe {
                GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, std::ptr::null_mut())
            };
            (ok != 0).then_some(Drive {
                path,
                total,
                free,
                removable: kind == DRIVE_REMOVABLE,
            })
        })
        .collect()
}

#[cfg(not(windows))]
fn drives() -> Vec<Drive> {
    vec![]
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(Arc::new(AppState::default()))
        .setup(|app| {
            build_tray(app)?;
            // The window starts hidden (tauri.conf.json) so a sign-in start never flashes.
            if !std::env::args().any(|a| a == BACKGROUND_ARG) {
                show_main(app.handle());
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_scan,
            cancel_scan,
            delete_items,
            list_caches,
            clean_caches,
            scan_cleanup,
            run_cleanup,
            open_recycle_bin,
            reveal,
            list_drives,
            measure_usage,
            usage_children,
            cancel_usage,
            dupe_default_roots,
            find_duplicates,
            cancel_duplicates,
            recycle_duplicates,
            quick_check,
            notify,
            save_report,
            open_disk_cleanup,
            run_component_cleanup,
            get_autostart,
            set_autostart,
            quit_app
        ])
        .run(tauri::generate_context!())
        .expect("failed to start devClean");
}
