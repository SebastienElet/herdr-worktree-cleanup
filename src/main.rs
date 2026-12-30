mod diagnostics;
mod docker;
mod event;
mod json;
mod notify;
mod sweep;

use std::{
    env,
    ffi::OsString,
    path::Path,
    process::{Command, ExitCode, Stdio},
};

const HELP_TEXT: &str = "\
herdr-worktree-cleanup — linked-worktree cleanup for Herdr

Usage:
  herdr-worktree-cleanup [EVENT OPTIONS]
      Handle a Herdr workspace.closed event from HERDR_PLUGIN_EVENT_JSON.

  herdr-worktree-cleanup sweep [SWEEP OPTIONS]
      Preview (default dry-run) or remove already-closed linked worktrees.

Event options:
  --docker-cleanup=off|stop

Sweep options:
  --apply                                        Remove closed linked worktrees (default: dry-run)
  --dry-run                                      Simulate without removing (default)
  --repo <PATH>                                  Inspect linked worktrees of this repository (repeatable)
  --worktrees-dir <PATH>                         Scan worktrees directory (default: ~/.herdr/worktrees)
  --herdr-bin <PATH>                             Override Herdr binary used for workspace list
  --docker-cleanup=off|stop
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

pub(crate) fn remove_worktree_and_branch(
    repo_root: &str,
    checkout_path: &str,
    stop_docker: bool,
) -> Result<(), String> {
    let branch = checked_out_branch(checkout_path)?;
    if stop_docker {
        docker::cleanup(checkout_path);
    }
    let removal = git(
        repo_root,
        &["worktree", "remove", "--force", "--", checkout_path],
    )
    .map_err(|error| error.to_string())?;
    if !removal.status.success() {
        return Err(git_error(&removal));
    }
    if let Some(branch) = branch
        && !is_default_branch(repo_root, &branch)?
        && branch_exists(repo_root, &branch)?
    {
        let deletion =
            git(repo_root, &["branch", "-D", "--", &branch]).map_err(|error| error.to_string())?;
        if !deletion.status.success() {
            return Err(git_error(&deletion));
        }
    }
    Ok(())
}

fn checked_out_branch(checkout_path: &str) -> Result<Option<String>, String> {
    let output = git(checkout_path, &["symbolic-ref", "--quiet", "HEAD"])
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Ok(None);
    }
    let reference = String::from_utf8_lossy(&output.stdout);
    let reference = json::trim(&reference);
    Ok(reference.strip_prefix("refs/heads/").map(str::to_owned))
}

fn is_default_branch(repo_root: &str, branch: &str) -> Result<bool, String> {
    let head = git(repo_root, &["symbolic-ref", "--quiet", "HEAD"])
        .map_err(|error| format!("cannot inspect repository HEAD: {error}"))?;
    if head.status.success() {
        let reference = String::from_utf8_lossy(&head.stdout);
        let reference = json::trim(&reference);
        if reference.strip_prefix("refs/heads/") == Some(branch) {
            return Ok(true);
        }
    } else if head.status.code() != Some(1) {
        return Err(format!(
            "cannot inspect repository HEAD: {}",
            git_error(&head)
        ));
    }

    let remote_heads = git(
        repo_root,
        &[
            "for-each-ref",
            "--format=%(refname)\t%(symref)",
            "refs/remotes/*/HEAD",
        ],
    )
    .map_err(|error| format!("cannot inspect remote default branch: {error}"))?;
    if !remote_heads.status.success() {
        return Err(format!(
            "cannot inspect remote default branch: {}",
            git_error(&remote_heads)
        ));
    }
    let mut found_remote_default = false;
    for line in String::from_utf8_lossy(&remote_heads.stdout).lines() {
        let Some((refname, symref)) = line.split_once('\t') else {
            continue;
        };
        if let Some(prefix) = refname.strip_suffix("HEAD")
            && let Some(remote_default) = symref.strip_prefix(prefix)
            && !remote_default.is_empty()
        {
            found_remote_default = true;
            if remote_default == branch {
                return Ok(true);
            }
        }
    }

    let configured = git(repo_root, &["config", "--get", "init.defaultBranch"])
        .map_err(|error| format!("cannot inspect init.defaultBranch: {error}"))?;
    if configured.status.success() {
        let default_name = String::from_utf8_lossy(&configured.stdout);
        let default_name = json::trim(&default_name);
        if !default_name.is_empty() && default_name == branch {
            return Ok(true);
        }
    } else if configured.status.code() != Some(1) {
        return Err(format!(
            "cannot inspect init.defaultBranch: {}",
            git_error(&configured)
        ));
    }

    if !found_remote_default && matches!(branch, "main" | "master") {
        return Ok(true);
    }
    Ok(false)
}

fn branch_exists(repo_root: &str, branch: &str) -> Result<bool, String> {
    let reference = format!("refs/heads/{branch}");
    let output = git(repo_root, &["show-ref", "--verify", "--quiet", &reference])
        .map_err(|error| format!("cannot verify local branch {branch}: {error}"))?;
    if output.status.success() {
        Ok(true)
    } else if output.status.code() == Some(1) {
        Ok(false)
    } else {
        Err(format!(
            "cannot verify local branch {branch}: {}",
            git_error(&output)
        ))
    }
}

fn git_error(output: &std::process::Output) -> String {
    let detail = json::trim(&String::from_utf8_lossy(&output.stderr)).to_owned();
    if detail.is_empty() {
        output.status.to_string()
    } else {
        detail
    }
}

fn remove(input: &str, stop_docker: bool) -> Result<String, (Option<String>, String)> {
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
    remove_worktree_and_branch(&worktree.repo_root, &worktree.checkout_path, stop_docker)
        .map_err(|reason| (checkout_hint, reason))?;
    Ok(format!("removed {}", worktree.checkout_path))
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
            _ => {}
        }
    }

    let stop_docker = args.iter().any(|arg| arg == "--docker-cleanup=stop");
    let input = env::var("HERDR_PLUGIN_EVENT_JSON").unwrap_or_default();
    match remove(&input, stop_docker) {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err((checkout_hint, reason)) => {
            notify::on_failure(checkout_hint.as_deref(), &reason);
            println!("failed: {reason}");
            ExitCode::FAILURE
        }
    }
}
