mod config;
mod diagnostics;
mod docker;
mod event;
mod generated;
mod ignored;
mod json;
mod notify;
mod safe_fs;
mod sha256;
mod sweep;

use config::Policy;
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
};

const HELP_TEXT: &str = "\
herdr-worktree-cleanup — conservative linked-worktree cleanup for Herdr

Usage:
  herdr-worktree-cleanup [EVENT OPTIONS]
      Handle a Herdr workspace.closed event from HERDR_PLUGIN_EVENT_JSON.

  herdr-worktree-cleanup sweep [SWEEP OPTIONS]
      Preview (default dry-run) or remove already-closed linked worktrees.

  herdr-worktree-cleanup record-generated [--worktree <PATH>] <RELATIVE_PATH>...
      Record SHA-256 fingerprints of generated or copied worktree files.

Event options:
  --docker-cleanup=off|stop
  --config=<PATH>
  --disposable-ignored-directories=<JSON array>
  --extra-disposable-directories=<JSON array>
  --disposable-ignored-files=<JSON array>

Sweep options:
  --apply                                        Remove eligible worktrees (default: dry-run)
  --dry-run                                      Simulate without removing (default)
  --repo <PATH>                                  Inspect linked worktrees of this repository (repeatable)
  --worktrees-dir <PATH>                         Scan worktrees directory (default: ~/.herdr/worktrees)
  --herdr-bin <PATH>                             Override Herdr binary used for workspace list
  --docker-cleanup=off|stop
  --config=<PATH>
  --disposable-ignored-directories=<JSON array>
  --extra-disposable-directories=<JSON array>
  --disposable-ignored-files=<JSON array>
";

pub(crate) fn git(directory: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
    let mut command = Command::new("git");
    for variable in [
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_OBJECT_DIRECTORY",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_GRAFT_FILE",
        "GIT_INDEX_FILE",
        "GIT_NO_REPLACE_OBJECTS",
        "GIT_REPLACE_REF_BASE",
        "GIT_PREFIX",
        "GIT_SHALLOW_FILE",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(variable);
    }
    command
        .arg("-C")
        .arg(directory)
        .args(args)
        .stdin(Stdio::null())
        .output()
}

struct EventOptions {
    stop_docker: bool,
    config_path: Option<PathBuf>,
    replace_directories: Option<Vec<String>>,
    extra_directories: Vec<String>,
    disposable_files: Vec<String>,
}

fn remove(input: &str, options: &EventOptions) -> Result<String, (Option<String>, String)> {
    let Some(worktree) = event::parse(input).map_err(|reason| (None, reason))? else {
        return Ok("skipped: event carries no worktree snapshot".to_owned());
    };
    if !worktree.is_linked_worktree {
        return Ok("skipped: workspace is not a linked worktree".to_owned());
    }
    let checkout_hint = Some(worktree.checkout_path.clone());
    let checkout = Path::new(&worktree.checkout_path);
    if !checkout.is_absolute() {
        return Err((checkout_hint, "checkout path must be absolute".to_owned()));
    }
    if !checkout.exists() {
        return Ok("skipped: checkout no longer exists".to_owned());
    }
    let head = git(
        &worktree.checkout_path,
        &["symbolic-ref", "--quiet", "HEAD"],
    )
    .map_err(|error| (checkout_hint.clone(), error.to_string()))?;
    if !head.status.success() {
        return Ok("skipped: checkout HEAD is detached and its commits would be lost".to_owned());
    }
    let policy = Policy::resolve(
        options.replace_directories.clone(),
        options.extra_directories.clone(),
        options.disposable_files.clone(),
        options.config_path.as_deref(),
        &worktree.repo_root,
    )
    .map_err(|reason| (checkout_hint.clone(), reason))?;
    ignored::protect(&worktree.checkout_path, &worktree.repo_root, &policy)
        .map_err(|reason| (checkout_hint.clone(), reason))?;
    if options.stop_docker {
        docker::cleanup(&worktree.checkout_path);
    }
    let removal = git(
        &worktree.repo_root,
        &[
            "-c",
            "status.showUntrackedFiles=all",
            "worktree",
            "remove",
            "--",
            &worktree.checkout_path,
        ],
    )
    .map_err(|error| (checkout_hint.clone(), error.to_string()))?;
    if !removal.status.success() {
        return Err((
            checkout_hint,
            json::trim(&String::from_utf8_lossy(&removal.stderr)).to_owned(),
        ));
    }
    Ok(format!("removed {}", worktree.checkout_path))
}

fn parse_event_options(args: &[OsString]) -> Result<EventOptions, String> {
    let mut stop_docker = false;
    let mut config_path = None;
    let mut replace_option = None;
    let mut extra_option = None;
    let mut files_option = None;

    for argument in args {
        let Some(text) = argument.to_str() else {
            let encoded = argument.as_encoded_bytes();
            if encoded.starts_with(ignored::OPTION.as_bytes()) {
                return Err("invalid disposable ignored directories: expected UTF-8".to_owned());
            }
            if encoded.starts_with(ignored::EXTRA_DIRECTORIES_OPTION.as_bytes()) {
                return Err("invalid extra disposable directories: expected UTF-8".to_owned());
            }
            if encoded.starts_with(ignored::DISPOSABLE_FILES_OPTION.as_bytes()) {
                return Err("invalid disposable ignored files: expected UTF-8".to_owned());
            }
            if encoded.starts_with(b"--config") {
                return Err("invalid config option: expected UTF-8".to_owned());
            }
            continue;
        };
        if text == "--docker-cleanup=stop" {
            stop_docker = true;
        }
        if text.starts_with(ignored::OPTION) {
            let value = text
                .strip_prefix(ignored::OPTION)
                .and_then(|value| value.strip_prefix('='));
            if replace_option.is_some() || value.is_none() {
                return Err(
                    "invalid disposable ignored directories: use one JSON array option".to_owned(),
                );
            }
            replace_option = value.map(str::to_owned);
        } else if text.starts_with(ignored::EXTRA_DIRECTORIES_OPTION) {
            let value = text
                .strip_prefix(ignored::EXTRA_DIRECTORIES_OPTION)
                .and_then(|value| value.strip_prefix('='));
            if extra_option.is_some() || value.is_none() {
                return Err(
                    "invalid extra disposable directories: use one JSON array option".to_owned(),
                );
            }
            extra_option = value.map(str::to_owned);
        } else if text.starts_with(ignored::DISPOSABLE_FILES_OPTION) {
            let value = text
                .strip_prefix(ignored::DISPOSABLE_FILES_OPTION)
                .and_then(|value| value.strip_prefix('='));
            if files_option.is_some() || value.is_none() {
                return Err(
                    "invalid disposable ignored files: use one JSON array option".to_owned(),
                );
            }
            files_option = value.map(str::to_owned);
        } else if text.starts_with("--config") {
            let value = text
                .strip_prefix("--config")
                .and_then(|value| value.strip_prefix('='))
                .filter(|value| !value.is_empty());
            if config_path.is_some() || value.is_none() {
                return Err("invalid config option: use --config=<path>".to_owned());
            }
            config_path = value.map(PathBuf::from);
        }
    }

    let replace_directories = ignored::disposable_directories(replace_option.as_deref())
        .map_err(|reason| format!("invalid disposable ignored directories: {reason}"))?;
    let extra_directories = ignored::extra_disposable_directories(extra_option.as_deref())
        .map_err(|reason| format!("invalid extra disposable directories: {reason}"))?;
    let disposable_files = ignored::disposable_files(files_option.as_deref())
        .map_err(|reason| format!("invalid disposable ignored files: {reason}"))?;

    Ok(EventOptions {
        stop_docker,
        config_path,
        replace_directories,
        extra_directories,
        disposable_files,
    })
}

fn run_record_generated(args: &[OsString]) -> Result<String, String> {
    let mut worktree: Option<PathBuf> = None;
    let mut paths = Vec::new();
    let mut stop_flags = false;
    let mut index = 0;

    while index < args.len() {
        let Some(text) = args[index].to_str() else {
            return Err("invalid record-generated argument: expected UTF-8".to_owned());
        };
        if !stop_flags {
            match text {
                "--" => {
                    stop_flags = true;
                    index += 1;
                    continue;
                }
                "--worktree" => {
                    index += 1;
                    let value = args
                        .get(index)
                        .and_then(|v| v.to_str())
                        .ok_or_else(|| "missing value for --worktree".to_owned())?;
                    if worktree.is_some() {
                        return Err("duplicate --worktree option".to_owned());
                    }
                    worktree = Some(PathBuf::from(value));
                    index += 1;
                    continue;
                }
                _ if text.starts_with("--worktree=") => {
                    let value = &text["--worktree=".len()..];
                    if value.is_empty() || worktree.is_some() {
                        return Err("invalid or duplicate --worktree option".to_owned());
                    }
                    worktree = Some(PathBuf::from(value));
                    index += 1;
                    continue;
                }
                _ if text.starts_with('-') => {
                    return Err(format!("unknown record-generated option: {text}"));
                }
                _ => {}
            }
        }
        paths.push(text.to_owned());
        index += 1;
    }

    let checkout = match worktree {
        Some(path) if path.is_absolute() => path,
        Some(path) => env::current_dir()
            .map(|cwd| cwd.join(path))
            .map_err(|error| format!("cannot resolve worktree path: {error}"))?,
        None => env::current_dir()
            .map_err(|error| format!("cannot determine current directory: {error}"))?,
    };
    generated::record(&checkout, &paths)
}

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    if let Some(first) = args.first().and_then(|value| value.to_str()) {
        match first {
            "--help" | "-h" => {
                print!("{HELP_TEXT}");
                return ExitCode::SUCCESS;
            }
            "--version" | "-V" => {
                println!("herdr-worktree-cleanup {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "sweep" => {
                return match sweep::run(&args[1..]) {
                    Ok(output) => {
                        println!("{output}");
                        ExitCode::SUCCESS
                    }
                    Err(reason) => {
                        if reason.contains("\nsummary (apply):") {
                            println!("{reason}");
                        } else {
                            println!("failed: {reason}");
                        }
                        ExitCode::FAILURE
                    }
                };
            }
            "record-generated" => {
                return match run_record_generated(&args[1..]) {
                    Ok(message) => {
                        println!("{message}");
                        ExitCode::SUCCESS
                    }
                    Err(reason) => {
                        println!("failed: {reason}");
                        ExitCode::FAILURE
                    }
                };
            }
            _ => {}
        }
    }

    let options = match parse_event_options(&args) {
        Ok(options) => options,
        Err(reason) => {
            notify::on_refusal(None, &reason);
            println!("failed: {reason}");
            return ExitCode::FAILURE;
        }
    };
    let input = env::var("HERDR_PLUGIN_EVENT_JSON").unwrap_or_default();
    match remove(&input, &options) {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err((checkout_hint, reason)) => {
            notify::on_refusal(checkout_hint.as_deref(), &reason);
            println!("failed: {reason}");
            ExitCode::FAILURE
        }
    }
}
