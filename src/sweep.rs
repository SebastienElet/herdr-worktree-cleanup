use crate::{config::Policy, docker, git, ignored, json};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const HERDR_QUERY_TIMEOUT: Duration = Duration::from_secs(10);

struct Options {
    apply: bool,
    stop_docker: bool,
    repos: Vec<PathBuf>,
    worktrees_dir: Option<PathBuf>,
    herdr_bin: Option<OsString>,
    config_path: Option<PathBuf>,
    replace_directories: Option<String>,
    extra_directories: Option<String>,
    disposable_files: Option<String>,
}

struct WorktreeEntry {
    checkout_path: PathBuf,
    repo_root: PathBuf,
    locked: bool,
    prunable: bool,
}

enum DiscoveryEntry {
    Worktree(WorktreeEntry),
    Unreadable {
        checkout_path: PathBuf,
        reason: String,
    },
}

pub fn run(args: &[OsString]) -> Result<String, String> {
    let options = parse_args(args)?;
    let replace = ignored::disposable_directories(options.replace_directories.as_deref())
        .map_err(|reason| format!("invalid disposable ignored directories: {reason}"))?;
    let extra = ignored::extra_disposable_directories(options.extra_directories.as_deref())
        .map_err(|reason| format!("invalid extra disposable directories: {reason}"))?;
    let files = ignored::disposable_files(options.disposable_files.as_deref())
        .map_err(|reason| format!("invalid disposable ignored files: {reason}"))?;

    let herdr_bin = options
        .herdr_bin
        .clone()
        .or_else(|| env::var_os("HERDR_BIN_PATH").filter(|value| !value.is_empty()))
        .unwrap_or_else(|| OsString::from("herdr"));
    let open_workspaces = query_open_workspaces(&herdr_bin)?;

    let candidates = discover_candidates(&options)?;
    let mut lines = Vec::new();
    let mut eligible_or_removed = 0usize;
    let mut kept = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;

    for entry in candidates {
        match entry {
            DiscoveryEntry::Unreadable {
                checkout_path,
                reason,
            } => {
                lines.push(format!("kept {}: {reason}", checkout_path.display()));
                kept += 1;
            }
            DiscoveryEntry::Worktree(worktree) => {
                if is_open_workspace(&worktree.checkout_path, &open_workspaces) {
                    lines.push(format!(
                        "skipped {}: workspace is open in Herdr",
                        worktree.checkout_path.display()
                    ));
                    skipped += 1;
                    continue;
                }
                if worktree.prunable || !worktree.checkout_path.exists() {
                    lines.push(format!(
                        "skipped {}: checkout no longer exists",
                        worktree.checkout_path.display()
                    ));
                    skipped += 1;
                    continue;
                }
                if worktree.locked {
                    lines.push(format!(
                        "kept {}: worktree is locked",
                        worktree.checkout_path.display()
                    ));
                    kept += 1;
                    continue;
                }
                let Some(checkout_str) = worktree.checkout_path.to_str() else {
                    lines.push(format!(
                        "kept {}: checkout path must be valid UTF-8",
                        worktree.checkout_path.display()
                    ));
                    kept += 1;
                    continue;
                };
                let Some(repo_root_str) = worktree.repo_root.to_str() else {
                    lines.push(format!(
                        "kept {}: repository root must be valid UTF-8",
                        worktree.checkout_path.display()
                    ));
                    kept += 1;
                    continue;
                };

                match git(checkout_str, &["symbolic-ref", "--quiet", "HEAD"]) {
                    Ok(output) if output.status.success() => {}
                    Ok(_) => {
                        lines.push(format!(
                            "skipped {}: checkout HEAD is detached and its commits would be lost",
                            worktree.checkout_path.display()
                        ));
                        skipped += 1;
                        continue;
                    }
                    Err(error) => {
                        lines.push(format!(
                            "kept {}: cannot inspect HEAD: {error}",
                            worktree.checkout_path.display()
                        ));
                        kept += 1;
                        continue;
                    }
                }

                if let Err(reason) = check_clean_status(checkout_str) {
                    lines.push(format!(
                        "kept {}: {reason}",
                        worktree.checkout_path.display()
                    ));
                    kept += 1;
                    continue;
                }

                let policy = Policy::resolve(
                    replace.clone(),
                    extra.clone(),
                    files.clone(),
                    options.config_path.as_deref(),
                    repo_root_str,
                )?;

                if let Err(reason) = ignored::protect(checkout_str, repo_root_str, &policy) {
                    lines.push(format!(
                        "kept {}: {reason}",
                        worktree.checkout_path.display()
                    ));
                    kept += 1;
                    continue;
                }

                if !options.apply {
                    lines.push(format!("would remove {}", worktree.checkout_path.display()));
                    eligible_or_removed += 1;
                    continue;
                }

                if options.stop_docker {
                    docker::cleanup(checkout_str);
                }
                match git(
                    repo_root_str,
                    &[
                        "-c",
                        "status.showUntrackedFiles=all",
                        "worktree",
                        "remove",
                        "--",
                        checkout_str,
                    ],
                ) {
                    Ok(output) if output.status.success() => {
                        lines.push(format!("removed {}", worktree.checkout_path.display()));
                        eligible_or_removed += 1;
                    }
                    Ok(output) => {
                        let detail =
                            json::trim(&String::from_utf8_lossy(&output.stderr)).to_owned();
                        let reason = if detail.is_empty() {
                            output.status.to_string()
                        } else {
                            detail
                        };
                        lines.push(format!(
                            "failed {}: {reason}",
                            worktree.checkout_path.display()
                        ));
                        failed += 1;
                    }
                    Err(error) => {
                        lines.push(format!(
                            "failed {}: {error}",
                            worktree.checkout_path.display()
                        ));
                        failed += 1;
                    }
                }
            }
        }
    }

    if options.apply {
        lines.push(format!(
            "summary (apply): {eligible_or_removed} removed, {kept} kept, {skipped} skipped, {failed} failed"
        ));
    } else {
        lines.push(format!(
            "summary (dry-run): {eligible_or_removed} would remove, {kept} kept, {skipped} skipped"
        ));
    }

    let output = lines.join("\n");
    if failed > 0 { Err(output) } else { Ok(output) }
}

fn parse_args(args: &[OsString]) -> Result<Options, String> {
    let mut options = Options {
        apply: false,
        stop_docker: false,
        repos: Vec::new(),
        worktrees_dir: None,
        herdr_bin: None,
        config_path: None,
        replace_directories: None,
        extra_directories: None,
        disposable_files: None,
    };

    let mut index = 0;
    while index < args.len() {
        let raw = &args[index];
        let Some(argument) = raw.to_str() else {
            return Err("invalid sweep argument: expected UTF-8".to_owned());
        };
        match argument {
            "--apply" => options.apply = true,
            "--dry-run" => options.apply = false,
            "--docker-cleanup=stop" => options.stop_docker = true,
            "--docker-cleanup=off" => options.stop_docker = false,
            "--repo" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for --repo".to_owned())?;
                options.repos.push(resolve_path(Path::new(value))?);
            }
            "--worktrees-dir" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for --worktrees-dir".to_owned())?;
                if options.worktrees_dir.is_some() {
                    return Err("duplicate --worktrees-dir option".to_owned());
                }
                options.worktrees_dir = Some(resolve_path(Path::new(value))?);
            }
            "--herdr-bin" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for --herdr-bin".to_owned())?;
                if options.herdr_bin.is_some() {
                    return Err("duplicate --herdr-bin option".to_owned());
                }
                options.herdr_bin = Some(value.clone());
            }
            "--config" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "missing value for --config".to_owned())?;
                if options.config_path.is_some() {
                    return Err("duplicate --config option".to_owned());
                }
                options.config_path = Some(resolve_path(Path::new(value))?);
            }
            _ if argument.starts_with("--repo=") => {
                let value = &argument["--repo=".len()..];
                if value.is_empty() {
                    return Err("missing value for --repo".to_owned());
                }
                options.repos.push(resolve_path(Path::new(value))?);
            }
            _ if argument.starts_with("--worktrees-dir=") => {
                let value = &argument["--worktrees-dir=".len()..];
                if value.is_empty() || options.worktrees_dir.is_some() {
                    return Err("invalid or duplicate --worktrees-dir option".to_owned());
                }
                options.worktrees_dir = Some(resolve_path(Path::new(value))?);
            }
            _ if argument.starts_with("--herdr-bin=") => {
                let value = &argument["--herdr-bin=".len()..];
                if value.is_empty() || options.herdr_bin.is_some() {
                    return Err("invalid or duplicate --herdr-bin option".to_owned());
                }
                options.herdr_bin = Some(OsString::from(value));
            }
            _ if argument.starts_with("--config=") => {
                let value = &argument["--config=".len()..];
                if value.is_empty() || options.config_path.is_some() {
                    return Err("invalid or duplicate --config option".to_owned());
                }
                options.config_path = Some(resolve_path(Path::new(value))?);
            }
            _ if argument.starts_with(ignored::OPTION) => {
                let value = argument
                    .strip_prefix(ignored::OPTION)
                    .and_then(|value| value.strip_prefix('='));
                if options.replace_directories.is_some() || value.is_none() {
                    return Err(
                        "invalid disposable ignored directories: use one JSON array option"
                            .to_owned(),
                    );
                }
                options.replace_directories = value.map(str::to_owned);
            }
            _ if argument.starts_with(ignored::EXTRA_DIRECTORIES_OPTION) => {
                let value = argument
                    .strip_prefix(ignored::EXTRA_DIRECTORIES_OPTION)
                    .and_then(|value| value.strip_prefix('='));
                if options.extra_directories.is_some() || value.is_none() {
                    return Err(
                        "invalid extra disposable directories: use one JSON array option"
                            .to_owned(),
                    );
                }
                options.extra_directories = value.map(str::to_owned);
            }
            _ if argument.starts_with(ignored::DISPOSABLE_FILES_OPTION) => {
                let value = argument
                    .strip_prefix(ignored::DISPOSABLE_FILES_OPTION)
                    .and_then(|value| value.strip_prefix('='));
                if options.disposable_files.is_some() || value.is_none() {
                    return Err(
                        "invalid disposable ignored files: use one JSON array option".to_owned(),
                    );
                }
                options.disposable_files = value.map(str::to_owned);
            }
            other => {
                return Err(format!("unknown sweep option: {other}"));
            }
        }
        index += 1;
    }

    Ok(options)
}

fn resolve_path(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(path))
            .map_err(|error| format!("cannot resolve path {}: {error}", path.display()))
    }
}

fn query_open_workspaces(herdr_bin: &OsString) -> Result<BTreeSet<PathBuf>, String> {
    let stdout = run_with_timeout(herdr_bin, &["workspace", "list"], HERDR_QUERY_TIMEOUT)
        .map_err(|reason| format!("cannot query open Herdr workspaces: {reason}"))?;
    let payload: Value = serde_json::from_str(&stdout)
        .map_err(|error| format!("cannot parse Herdr workspace list: {error}"))?;
    let workspaces = payload
        .get("result")
        .and_then(|result| result.get("workspaces"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            "cannot parse Herdr workspace list: missing result.workspaces array".to_owned()
        })?;
    let mut open = BTreeSet::new();
    for workspace in workspaces {
        if let Some(path) = workspace
            .get("worktree")
            .and_then(|worktree| worktree.get("checkout_path"))
            .and_then(Value::as_str)
        {
            let path_buf = PathBuf::from(path);
            if let Ok(canonical) = fs::canonicalize(&path_buf) {
                open.insert(canonical);
            }
            open.insert(path_buf);
        }
    }
    Ok(open)
}

fn run_with_timeout(
    executable: &OsString,
    args: &[&str],
    timeout: Duration,
) -> Result<String, String> {
    let mut output: File =
        tempfile::tempfile().map_err(|error| format!("cannot create temporary buffer: {error}"))?;
    let mut stderr_file: File =
        tempfile::tempfile().map_err(|error| format!("cannot create temporary buffer: {error}"))?;
    let mut child = Command::new(executable)
        .args(args)
        .stdin(Stdio::null())
        .stdout(
            output
                .try_clone()
                .map_err(|error| format!("cannot clone stdout buffer: {error}"))?,
        )
        .stderr(
            stderr_file
                .try_clone()
                .map_err(|error| format!("cannot clone stderr buffer: {error}"))?,
        )
        .spawn()
        .map_err(|error| error.to_string())?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let _ = stderr_file.seek(SeekFrom::Start(0));
                    let mut err_bytes = Vec::new();
                    let _ = stderr_file.read_to_end(&mut err_bytes);
                    let detail = json::trim(&String::from_utf8_lossy(&err_bytes)).to_owned();
                    return Err(if detail.is_empty() {
                        status.to_string()
                    } else {
                        detail
                    });
                }
                output
                    .seek(SeekFrom::Start(0))
                    .map_err(|error| error.to_string())?;
                let mut bytes = Vec::new();
                output
                    .read_to_end(&mut bytes)
                    .map_err(|error| error.to_string())?;
                return String::from_utf8(bytes)
                    .map_err(|_| "output is not valid UTF-8".to_owned());
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("timed out after {}s", timeout.as_secs()));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.to_string());
            }
        }
    }
}

fn is_open_workspace(checkout_path: &Path, open_workspaces: &BTreeSet<PathBuf>) -> bool {
    if open_workspaces.contains(checkout_path) {
        return true;
    }
    fs::canonicalize(checkout_path)
        .ok()
        .is_some_and(|canonical| open_workspaces.contains(&canonical))
}

fn discover_candidates(options: &Options) -> Result<Vec<DiscoveryEntry>, String> {
    let mut seen: BTreeMap<PathBuf, DiscoveryEntry> = BTreeMap::new();

    for repo in &options.repos {
        for worktree in list_linked_worktrees(repo)? {
            let key = fs::canonicalize(&worktree.checkout_path)
                .unwrap_or_else(|_| worktree.checkout_path.clone());
            seen.entry(key)
                .or_insert(DiscoveryEntry::Worktree(worktree));
        }
    }

    let scan_dir = if let Some(dir) = &options.worktrees_dir {
        Some((dir.clone(), true))
    } else if options.repos.is_empty() {
        default_worktrees_dir().map(|dir| (dir, false))
    } else {
        None
    };

    if let Some((root_dir, required)) = scan_dir {
        scan_worktrees_directory(&root_dir, required, &mut seen)?;
    }

    Ok(seen.into_values().collect())
}

fn default_worktrees_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join(".herdr").join("worktrees"))
}

fn scan_worktrees_directory(
    root_dir: &Path,
    required: bool,
    seen: &mut BTreeMap<PathBuf, DiscoveryEntry>,
) -> Result<(), String> {
    let metadata = match fs::symlink_metadata(root_dir) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !required => return Ok(()),
        Err(error) => {
            return Err(format!(
                "cannot read worktrees directory {}: {error}",
                root_dir.display()
            ));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
        return Err(format!(
            "worktrees directory {} must be a real directory",
            root_dir.display()
        ));
    }

    let repo_entries = fs::read_dir(root_dir).map_err(|error| {
        format!(
            "cannot list worktrees directory {}: {error}",
            root_dir.display()
        )
    })?;
    for repo_entry in repo_entries {
        let repo_entry = repo_entry
            .map_err(|error| format!("cannot read entry in {}: {error}", root_dir.display()))?;
        let repo_path = repo_entry.path();
        let Ok(repo_meta) = fs::symlink_metadata(&repo_path) else {
            continue;
        };
        if repo_meta.file_type().is_symlink() || !repo_meta.file_type().is_dir() {
            continue;
        }
        let Ok(worktree_entries) = fs::read_dir(&repo_path) else {
            continue;
        };
        for wt_entry in worktree_entries {
            let Ok(wt_entry) = wt_entry else {
                continue;
            };
            let wt_path = wt_entry.path();
            let Ok(wt_meta) = fs::symlink_metadata(&wt_path) else {
                continue;
            };
            if wt_meta.file_type().is_symlink() || !wt_meta.file_type().is_dir() {
                continue;
            }
            let dot_git = wt_path.join(".git");
            let Ok(dot_git_meta) = fs::symlink_metadata(&dot_git) else {
                continue;
            };
            if dot_git_meta.file_type().is_symlink() || !dot_git_meta.file_type().is_file() {
                continue;
            }
            let canonical_wt = fs::canonicalize(&wt_path).unwrap_or_else(|_| wt_path.clone());
            if seen.contains_key(&canonical_wt) {
                continue;
            }
            match inspect_linked_worktree(&wt_path, &canonical_wt) {
                Ok(entry) => {
                    seen.insert(canonical_wt, DiscoveryEntry::Worktree(entry));
                }
                Err(reason) => {
                    seen.insert(
                        canonical_wt,
                        DiscoveryEntry::Unreadable {
                            checkout_path: wt_path,
                            reason,
                        },
                    );
                }
            }
        }
    }
    Ok(())
}

fn inspect_linked_worktree(wt_path: &Path, canonical_wt: &Path) -> Result<WorktreeEntry, String> {
    let entries = list_linked_worktrees(wt_path)?;
    for entry in entries {
        let entry_canonical =
            fs::canonicalize(&entry.checkout_path).unwrap_or_else(|_| entry.checkout_path.clone());
        if entry_canonical == canonical_wt {
            return Ok(entry);
        }
    }
    Err("checkout is not registered as a linked worktree of its repository".to_owned())
}

fn list_linked_worktrees(directory: &Path) -> Result<Vec<WorktreeEntry>, String> {
    let dir_str = directory.to_str().ok_or_else(|| {
        format!(
            "repository path must be valid UTF-8: {}",
            directory.display()
        )
    })?;
    let output = git(dir_str, &["worktree", "list", "--porcelain", "-z"])
        .map_err(|error| format!("cannot list worktrees for {}: {error}", directory.display()))?;
    if !output.status.success() {
        let detail = json::trim(&String::from_utf8_lossy(&output.stderr)).to_owned();
        return Err(format!(
            "cannot list worktrees for {}: {}",
            directory.display(),
            if detail.is_empty() {
                output.status.to_string()
            } else {
                detail
            }
        ));
    }
    parse_porcelain_worktrees(&output.stdout)
}

fn parse_porcelain_worktrees(bytes: &[u8]) -> Result<Vec<WorktreeEntry>, String> {
    let mut records: Vec<(PathBuf, bool, bool, bool)> = Vec::new();
    let mut current_path: Option<PathBuf> = None;
    let mut bare = false;
    let mut locked = false;
    let mut prunable = false;

    for token in bytes.split(|byte| *byte == 0) {
        if token.is_empty() {
            if let Some(path) = current_path.take() {
                records.push((path, bare, locked, prunable));
            }
            bare = false;
            locked = false;
            prunable = false;
            continue;
        }
        let line = std::str::from_utf8(token)
            .map_err(|_| "cannot parse worktree list: non-UTF-8 output".to_owned())?;
        if let Some(path) = line.strip_prefix("worktree ") {
            current_path = Some(PathBuf::from(path));
        } else if line == "bare" {
            bare = true;
        } else if line == "locked" || line.starts_with("locked ") {
            locked = true;
        } else if line == "prunable" || line.starts_with("prunable ") {
            prunable = true;
        }
    }
    if let Some(path) = current_path.take() {
        records.push((path, bare, locked, prunable));
    }

    let Some((primary_path, _, _, _)) = records.first() else {
        return Ok(Vec::new());
    };
    let repo_root = primary_path.clone();
    let mut linked = Vec::new();
    for (checkout_path, is_bare, is_locked, is_prunable) in records.into_iter().skip(1) {
        if is_bare {
            continue;
        }
        linked.push(WorktreeEntry {
            checkout_path,
            repo_root: repo_root.clone(),
            locked: is_locked,
            prunable: is_prunable,
        });
    }
    Ok(linked)
}

fn check_clean_status(checkout: &str) -> Result<(), String> {
    let output = git(
        checkout,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )
    .map_err(|error| format!("cannot inspect worktree status: {error}"))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let warning = json::trim(&stderr);
    if !warning.is_empty() {
        return Err(format!("cannot inspect worktree status: {warning}"));
    }
    if !output.status.success() {
        return Err(format!("cannot inspect worktree status: {}", output.status));
    }
    if !output.stdout.is_empty() {
        return Err("worktree has modified or untracked files".to_owned());
    }
    Ok(())
}
