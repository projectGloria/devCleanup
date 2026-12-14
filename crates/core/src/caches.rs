//! Global package-manager / toolchain caches. Everything here is re-downloaded on demand.
//!
//! Strategy: when the owning tool is on PATH, let it clean its own store (it knows
//! about index files, locks and hardlinks). Otherwise fall back to deleting the
//! known directory contents. Freed space is measured as before - after.

use crate::fsutil::{dir_size, purge, retry_readonly, DeleteReport, Size};
use crate::progress::Progress;
use crate::rules::Tier;
use rayon::prelude::*;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// `where` answers instantly; anything slower is a broken PATH entry.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// A cache command that has not finished in this long is treated as failed and the
/// directory fallback is skipped, so a hung tool cannot freeze cleanup forever.
const CLEAN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Serialize)]
pub struct CacheInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub tier: Tier,
    pub paths: Vec<String>,
    pub bytes: u64,
    pub files: u64,
    /// Human-readable cleaning method shown in the UI.
    pub method: String,
    pub note: &'static str,
}

struct Def {
    id: &'static str,
    name: &'static str,
    tier: Tier,
    paths: Vec<PathBuf>,
    cmd: Option<&'static str>,
    note: &'static str,
    /// Paths are whole folders to remove (e.g. stale extension versions), not stores
    /// whose contents are emptied.
    whole: bool,
    /// Only the tool may clean this store; never fall back to deleting files.
    cmd_only: bool,
}

fn defs() -> Vec<Def> {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let home = env("USERPROFILE").unwrap_or_default();
    let local = env("LOCALAPPDATA").unwrap_or_else(|| home.join("AppData").join("Local"));
    let roaming = env("APPDATA").unwrap_or_else(|| home.join("AppData").join("Roaming"));
    let cargo = env("CARGO_HOME").unwrap_or_else(|| home.join(".cargo"));
    let gradle = env("GRADLE_USER_HOME").unwrap_or_else(|| home.join(".gradle"));
    let gopath = env("GOPATH").unwrap_or_else(|| home.join("go"));
    let gomod = env("GOMODCACHE").unwrap_or_else(|| gopath.join("pkg").join("mod"));
    let gobuild = env("GOCACHE").unwrap_or_else(|| local.join("go-build"));
    let nuget = env("NUGET_PACKAGES").unwrap_or_else(|| home.join(".nuget").join("packages"));

    let d = |id, name, tier, paths: Vec<PathBuf>, cmd, note| Def {
        id,
        name,
        tier,
        paths,
        cmd,
        note,
        whole: false,
        cmd_only: false,
    };
    use Tier::*;
    let conda_pkgs = ["miniconda3", "anaconda3", "miniforge3", ".conda"]
        .iter()
        .map(|c| home.join(c).join("pkgs"))
        .collect();
    let vs_cache = versions(
        &local.join("Microsoft").join("VisualStudio"),
        "ComponentModelCache",
    );
    vec![
        d(
            "npm",
            "npm cache",
            Safe,
            vec![local.join("npm-cache").join("_cacache")],
            Some("npm cache clean --force"),
            "",
        ),
        d(
            "pnpm",
            "pnpm store",
            Safe,
            vec![local.join("pnpm").join("store")],
            Some("pnpm store prune"),
            "prune removes packages no project references; delete projects first for max gain",
        ),
        d(
            "yarn",
            "Yarn cache",
            Safe,
            vec![local.join("Yarn").join("Cache")],
            Some("yarn cache clean"),
            "",
        ),
        d(
            "bun",
            "Bun cache",
            Safe,
            vec![home.join(".bun").join("install").join("cache")],
            None,
            "",
        ),
        d(
            "node-gyp",
            "node-gyp headers",
            Safe,
            vec![local.join("node-gyp").join("Cache")],
            None,
            "",
        ),
        d(
            "electron",
            "Electron downloads",
            Safe,
            vec![
                local.join("electron").join("Cache"),
                local.join("electron-builder").join("Cache"),
            ],
            None,
            "",
        ),
        d(
            "playwright",
            "Playwright browsers",
            Rebuild,
            vec![local.join("ms-playwright")],
            None,
            "restore with: npx playwright install",
        ),
        d(
            "puppeteer",
            "Puppeteer browsers",
            Rebuild,
            vec![home.join(".cache").join("puppeteer")],
            None,
            "",
        ),
        d(
            "typescript",
            "TypeScript typings cache",
            Safe,
            vec![local.join("Microsoft").join("TypeScript")],
            None,
            "",
        ),
        d(
            "deno",
            "Deno cache",
            Safe,
            vec![local.join("deno")],
            None,
            "",
        ),
        d(
            "cargo",
            "Cargo registry & git",
            Safe,
            vec![
                cargo.join("registry").join("cache"),
                cargo.join("registry").join("src"),
                cargo.join("git").join("checkouts"),
                cargo.join("git").join("db"),
            ],
            None,
            "installed binaries in ~/.cargo/bin are untouched",
        ),
        d(
            "pip",
            "pip cache",
            Safe,
            vec![local.join("pip").join("cache")],
            Some("pip cache purge"),
            "",
        ),
        d(
            "uv",
            "uv cache",
            Safe,
            vec![local.join("uv").join("cache")],
            Some("uv cache clean"),
            "uv-managed Pythons and tools are untouched",
        ),
        d(
            "poetry",
            "Poetry cache",
            Safe,
            vec![
                local.join("pypoetry").join("Cache").join("cache"),
                local.join("pypoetry").join("Cache").join("artifacts"),
            ],
            None,
            "",
        ),
        d(
            "nuget",
            "NuGet packages",
            Safe,
            vec![
                nuget,
                local.join("NuGet").join("v3-cache"),
                local.join("NuGet").join("plugins-cache"),
                local.join("Temp").join("NuGetScratch"),
            ],
            Some("dotnet nuget locals all --clear"),
            "",
        ),
        d(
            "gradle",
            "Gradle caches",
            Safe,
            vec![gradle.join("caches"), gradle.join("wrapper").join("dists")],
            None,
            "stop Gradle daemons first (gradle --stop) or locked files are skipped",
        ),
        d(
            "maven",
            "Maven repository",
            Heavy,
            vec![home.join(".m2").join("repository")],
            None,
            "artifacts you `mvn install`ed locally are NOT re-downloadable",
        ),
        d(
            "go-mod",
            "Go module cache",
            Safe,
            vec![gomod],
            Some("go clean -modcache"),
            "",
        ),
        d(
            "go-build",
            "Go build cache",
            Safe,
            vec![gobuild],
            Some("go clean -cache"),
            "",
        ),
        d(
            "composer",
            "Composer cache",
            Safe,
            vec![local.join("Composer")],
            Some("composer clear-cache"),
            "",
        ),
        d(
            "gem",
            "RubyGems cache",
            Safe,
            vec![home.join(".gem").join("specs")],
            None,
            "",
        ),
        d(
            "vcpkg",
            "vcpkg binary cache",
            Safe,
            vec![local.join("vcpkg").join("archives")],
            None,
            "",
        ),
        d(
            "huggingface",
            "Hugging Face hub",
            Heavy,
            vec![home.join(".cache").join("huggingface").join("hub")],
            None,
            "models re-download on next use (can be many GB)",
        ),
        d(
            "jetbrains-caches",
            "JetBrains IDE caches",
            Rebuild,
            jetbrains_caches(&local),
            None,
            "IDE re-indexes on next start; settings untouched",
        ),
        d(
            "vscode-cache",
            "VS Code caches",
            Safe,
            [
                "Cache",
                "CachedData",
                "CachedExtensionVSIXs",
                "Code Cache",
                "GPUCache",
                "logs",
            ]
            .iter()
            .map(|c| roaming.join("Code").join(c))
            .collect(),
            None,
            "close VS Code first",
        ),
        Def {
            whole: true,
            ..d(
                "vscode-obsolete",
                "Old VS Code extension versions",
                Safe,
                obsolete_extensions(&home.join(".vscode").join("extensions")),
                None,
                "versions VS Code already marked as replaced; the current ones are untouched",
            )
        },
        d(
            "jetbrains-logs",
            "JetBrains IDE logs",
            Safe,
            versions(&local.join("JetBrains"), "log"),
            None,
            "",
        ),
        d(
            "visualstudio",
            "Visual Studio component cache",
            Rebuild,
            vs_cache,
            None,
            "Visual Studio rebuilds it on next start; close Visual Studio first",
        ),
        Def {
            cmd_only: true,
            ..d(
                "conda",
                "Conda package cache",
                Safe,
                conda_pkgs,
                Some("conda clean --all --yes"),
                "removes tarballs and packages no environment uses; environments are untouched",
            )
        },
        d(
            "android",
            "Android SDK caches",
            Safe,
            vec![
                home.join(".android").join("cache"),
                home.join(".android").join("build-cache"),
            ],
            None,
            "emulators (AVDs) and SDK packages are untouched",
        ),
        d(
            "ollama",
            "Ollama models",
            Heavy,
            vec![home.join(".ollama").join("models")],
            None,
            "quit Ollama first; restore with: ollama pull <model> (can be many GB)",
        ),
    ]
}

/// `<root>\<product or version>\<leaf>` for every product/version folder under `root`.
fn versions(root: &Path, leaf: &str) -> Vec<PathBuf> {
    std::fs::read_dir(root)
        .map(|rd| rd.flatten().map(|e| e.path().join(leaf)).collect())
        .unwrap_or_default()
}

/// Extension folders listed in VS Code's `.obsolete` file: versions it already replaced
/// and deletes lazily on a later start. Names with path syntax are ignored.
fn obsolete_extensions(dir: &Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(dir.join(".obsolete")) else {
        return Vec::new();
    };
    parse_obsolete(&text)
        .into_iter()
        .map(|name| dir.join(name))
        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
        .collect()
}

/// `{"publisher.name-1.2.3":true,...}` -> names marked `true`.
fn parse_obsolete(text: &str) -> Vec<String> {
    let body = text.trim().trim_start_matches('{').trim_end_matches('}');
    body.split(',')
        .filter_map(|pair| {
            let (key, value) = pair.split_once(':')?;
            let key = key.trim().strip_prefix('"')?.strip_suffix('"')?;
            let safe =
                !key.is_empty() && key != "." && key != ".." && !key.contains(['\\', '/', ':']);
            (value.trim() == "true" && safe).then(|| key.to_string())
        })
        .collect()
}

/// `%LOCALAPPDATA%\JetBrains\<Product><Version>\caches` for every installed product.
fn jetbrains_caches(local: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(local.join("JetBrains"))
        .map(|rd| rd.flatten().map(|e| e.path().join("caches")).collect())
        .unwrap_or_default()
}

/// Detect present caches and size them, all in parallel.
pub fn detect() -> Vec<CacheInfo> {
    detect_with(&Progress::default())
}

/// [`detect`] that reports each cache as it is measured: `step`/`steps` count caches,
/// `found`/`bytes` sum the ones present, `current` is the folder being sized.
pub fn detect_with(progress: &Progress) -> Vec<CacheInfo> {
    let defs = defs();
    progress.steps.store(defs.len() as u64, Ordering::Relaxed);
    progress.steps.fetch_add(1, Ordering::Relaxed); // Docker
    let (mut out, docker): (Vec<CacheInfo>, Option<CacheInfo>) = rayon::join(
        || {
            defs.into_par_iter()
                .filter_map(|d| {
                    let info = detect_one(&d, progress);
                    progress.finish_step();
                    info
                })
                .collect()
        },
        || {
            let info = docker::detect(progress);
            progress.finish_step();
            info
        },
    );
    out.extend(docker);
    out.sort_by_key(|c| std::cmp::Reverse(c.bytes));
    out
}

fn detect_one(d: &Def, progress: &Progress) -> Option<CacheInfo> {
    let present: Vec<&PathBuf> = d.paths.iter().filter(|p| p.is_dir()).collect();
    if present.is_empty() {
        return None;
    }
    progress.set_phase(d.name);
    let size = present
        .par_iter()
        .map(|p| {
            progress.set_current(p);
            let s = dir_size(p);
            progress.dirs.fetch_add(1, Ordering::Relaxed);
            s
        })
        .reduce(Size::default, |a, b| a + b);
    if size.bytes == 0 {
        return None;
    }
    progress.found.fetch_add(1, Ordering::Relaxed);
    progress.bytes.fetch_add(size.bytes, Ordering::Relaxed);
    let method = match d.cmd {
        Some(c) if tool_available(c) => format!("runs `{c}`"),
        _ if d.cmd_only => return None, // nothing may clean it without its tool
        _ if d.whole => "deletes the listed folders".to_string(),
        _ => "deletes cache directories".to_string(),
    };
    Some(CacheInfo {
        id: d.id,
        name: d.name,
        tier: d.tier,
        paths: present.iter().map(|p| p.display().to_string()).collect(),
        bytes: size.bytes,
        files: size.files,
        method,
        note: d.note,
    })
}

/// Display name for a cache id, for progress labels.
pub fn name_of(id: &str) -> Option<&'static str> {
    if id == docker::ID {
        return Some(docker::NAME);
    }
    defs().into_iter().find(|d| d.id == id).map(|d| d.name)
}

pub fn clean(id: &str) -> DeleteReport {
    if id == docker::ID {
        return docker::clean();
    }
    let Some(d) = defs().into_iter().find(|d| d.id == id) else {
        return DeleteReport {
            errors: vec![format!("unknown cache id: {id}")],
            ..Default::default()
        };
    };
    let measure = || {
        d.paths
            .par_iter()
            .filter(|p| p.is_dir())
            .map(|p| dir_size(p))
            .reduce(Default::default, |a, b| a + b)
    };
    let before = measure();

    let mut report = DeleteReport::default();
    let ran_tool = match d.cmd.filter(|c| tool_available(c)) {
        Some(c) => match run(c, CLEAN_TIMEOUT) {
            Outcome::Success => true,
            Outcome::Failed => false,
            Outcome::TimedOut => {
                report.errors.push(format!(
                    "`{c}` did not finish within {} minutes",
                    CLEAN_TIMEOUT.as_secs() / 60
                ));
                true // the tool may still hold its store; don't delete underneath it
            }
        },
        None => false,
    };
    if !ran_tool && d.cmd_only {
        report.errors.push(format!(
            "{} can only be cleaned by its own tool, which did not succeed",
            d.name
        ));
    } else if !ran_tool {
        for p in d.paths.iter().filter(|p| p.is_dir()) {
            report.merge(if d.whole { purge(p) } else { purge_contents(p) });
        }
    }
    let after = measure();
    report.freed = before.bytes.saturating_sub(after.bytes);
    report.files = before.files.saturating_sub(after.files);
    report
}

/// Delete everything inside `dir` but keep `dir` itself (tools expect it to exist).
fn purge_contents(dir: &Path) -> DeleteReport {
    let entries: Vec<_> = match std::fs::read_dir(dir) {
        Ok(rd) => rd.flatten().collect(),
        Err(e) => {
            return DeleteReport {
                errors: vec![format!("{}: {e}", dir.display())],
                ..Default::default()
            }
        }
    };
    entries
        .par_iter()
        .map(|e| {
            let p = e.path();
            match e.file_type() {
                Ok(ft) if ft.is_dir() => purge(&p),
                Ok(_) => match retry_readonly(&p, || std::fs::remove_file(&p)) {
                    Ok(()) => DeleteReport {
                        files: 1,
                        ..Default::default()
                    },
                    Err(err) => DeleteReport {
                        errors: vec![format!("{}: {err}", p.display())],
                        ..Default::default()
                    },
                },
                Err(err) => DeleteReport {
                    errors: vec![format!("{}: {err}", p.display())],
                    ..Default::default()
                },
            }
        })
        .reduce(DeleteReport::default, |mut a, b| {
            a.merge(b);
            a
        })
}

/// `npm`, `pnpm`, `yarn` are `.cmd` shims on Windows, which `Command::new` cannot
/// resolve directly, so everything goes through `cmd /C`. CREATE_NO_WINDOW keeps the
/// GUI from flashing console windows.
fn shell(line: &str) -> Command {
    let mut c = Command::new("cmd");
    let sys_root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    c.current_dir(sys_root)
        .args(["/D", "/C", line])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c
}

fn tool_available(cmd: &str) -> bool {
    let exe = cmd.split_whitespace().next().unwrap_or_default();
    run(&format!("where {exe}"), PROBE_TIMEOUT) == Outcome::Success
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Success,
    Failed,
    TimedOut,
}

/// Run a shell line, killing it if it outlives `timeout`.
fn run(cmd: &str, timeout: Duration) -> Outcome {
    let Ok(mut child) = shell(cmd).spawn() else {
        return Outcome::Failed;
    };
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Outcome::Success
                } else {
                    Outcome::Failed
                }
            }
            Ok(None) if t0.elapsed() >= timeout => {
                kill_tree(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return Outcome::TimedOut;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return Outcome::Failed,
        }
    }
}

/// `cmd /C npm …` spawns node underneath; killing only cmd.exe would orphan it.
fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .status();
    }
    #[cfg(not(windows))]
    let _ = pid;
}

/// Run a shell line and return its stdout if it succeeds within `timeout`.
fn run_capture(cmd: &str, timeout: Duration) -> Option<String> {
    let child = shell(cmd).stdout(Stdio::piped()).spawn().ok()?;
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(timeout) {
        Ok(Ok(out)) if out.status.success() => {
            Some(String::from_utf8_lossy(&out.stdout).into_owned())
        }
        Ok(_) => None,
        Err(_) => {
            kill_tree(pid);
            None
        }
    }
}

/// Docker's build cache lives inside its disk image, so it is measured and pruned
/// through the Docker CLI. Images, containers and volumes are never touched.
mod docker {
    use super::*;

    pub const ID: &str = "docker";
    pub const NAME: &str = "Docker build cache";
    const PRUNE: &str = "docker builder prune --force";
    const NOTE: &str = "Docker must be running. Images, containers and volumes are untouched. \
        The Docker disk image does not shrink on its own; compact it from Docker Desktop afterwards.";

    /// Reclaimable build-cache bytes, or `None` when Docker is missing or not running.
    fn reclaimable() -> Option<u64> {
        let out = run_capture(
            "docker system df --format \"{{.Type}}|{{.Reclaimable}}\"",
            PROBE_TIMEOUT,
        )?;
        out.lines().find_map(|line| {
            let (kind, size) = line.split_once('|')?;
            (kind.trim() == "Build Cache")
                .then(|| parse_size(size))
                .flatten()
        })
    }

    pub fn detect(progress: &Progress) -> Option<CacheInfo> {
        if !tool_available("docker") {
            return None;
        }
        progress.set_phase(NAME);
        let bytes = reclaimable().filter(|&b| b > 0)?;
        progress.found.fetch_add(1, Ordering::Relaxed);
        progress.bytes.fetch_add(bytes, Ordering::Relaxed);
        Some(CacheInfo {
            id: ID,
            name: NAME,
            tier: Tier::Rebuild,
            paths: Vec::new(),
            bytes,
            files: 0,
            method: format!("runs `{PRUNE}`"),
            note: NOTE,
        })
    }

    pub fn clean() -> DeleteReport {
        let mut report = DeleteReport::default();
        let Some(before) = reclaimable() else {
            report.errors.push("Docker is not running".into());
            return report;
        };
        match run(PRUNE, CLEAN_TIMEOUT) {
            Outcome::Success => {}
            Outcome::Failed => report.errors.push(format!("`{PRUNE}` failed")),
            Outcome::TimedOut => report
                .errors
                .push(format!("`{PRUNE}` did not finish in time")),
        }
        report.freed = before.saturating_sub(reclaimable().unwrap_or(before));
        report
    }

    /// `"1.234GB (45%)"` -> bytes. Docker prints decimal units.
    pub(super) fn parse_size(text: &str) -> Option<u64> {
        let text = text.split_whitespace().next()?;
        let split = text.find(|c: char| c.is_ascii_alphabetic())?;
        let (num, unit) = text.split_at(split);
        let n: f64 = num.parse().ok()?;
        let mult = match unit.to_ascii_lowercase().as_str() {
            "b" => 1.0,
            "kb" => 1e3,
            "mb" => 1e6,
            "gb" => 1e9,
            "tb" => 1e12,
            _ => return None,
        };
        Some((n * mult) as u64)
    }
}

#[cfg(test)]
mod parse_tests {
    use super::*;

    #[test]
    fn docker_sizes_parse() {
        assert_eq!(docker::parse_size("1.5GB (45%)"), Some(1_500_000_000));
        assert_eq!(docker::parse_size("0B"), Some(0));
        assert_eq!(docker::parse_size("512kB"), Some(512_000));
        assert_eq!(docker::parse_size("n/a"), None);
    }

    #[test]
    fn obsolete_list_keeps_only_plain_true_names() {
        let names = parse_obsolete(
            r#"{"ms-python.python-2024.1.0":true,"a.b-1":false,"..":true,"x\\..\\y":true,"c/d":true}"#,
        );
        assert_eq!(names, vec!["ms-python.python-2024.1.0".to_string()]);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn run_reports_success_failure_and_timeout() {
        assert_eq!(run("exit 0", PROBE_TIMEOUT), Outcome::Success);
        assert_eq!(run("exit 3", PROBE_TIMEOUT), Outcome::Failed);
        assert_eq!(
            run("ping -n 5 127.0.0.1", Duration::from_millis(200)),
            Outcome::TimedOut
        );
    }
}
