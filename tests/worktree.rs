use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::{Builder, TempDir};

fn isolated(command: &mut Command) -> &mut Command {
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_CONFIG_COUNT",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "HERDR_BIN_PATH",
        "XDG_CONFIG_HOME",
    ] {
        command.env_remove(key);
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
}

fn git(directory: &Path, args: &[&str]) -> String {
    let output = isolated(
        Command::new("git")
            .args([
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=Test",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-C",
            ])
            .arg(directory)
            .args(args),
    )
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

struct Repository {
    _root: TempDir,
    repository: PathBuf,
    checkout: PathBuf,
}

impl Repository {
    fn new() -> Self {
        let root = Builder::new().prefix("herdr cleanup ").tempdir().unwrap();
        let repository = root.path().join("repository");
        let checkout = root.path().join("checkout with spaces");
        fs::create_dir(&repository).unwrap();
        git(&repository, &["init", "-q", "-b", "main"]);
        git(
            &repository,
            &["commit", "-q", "--allow-empty", "-m", "initial"],
        );
        git(
            &repository,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                checkout.to_str().unwrap(),
            ],
        );
        Self {
            _root: root,
            repository,
            checkout,
        }
    }

    fn event(&self) -> Value {
        json!({"event":"workspace_closed", "data":{"type":"workspace_closed", "workspace_id":"w1", "workspace":{"workspace_id":"w1", "label":"feature", "worktree":{"checkout_path":self.checkout, "is_linked_worktree":true, "repo_key":self.repository.join(".git"), "repo_name":"repository", "repo_root":self.repository}}}})
    }

    fn invoke(&self) -> Output {
        invoke(&self.event().to_string(), &[])
    }

    fn branch_exists(&self, branch: &str) -> bool {
        !git(&self.repository, &["branch", "--list", branch]).is_empty()
    }
}

fn command(event: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_herdr-worktree-cleanup"));
    isolated(&mut command)
        .env("HERDR_PLUGIN_EVENT_JSON", event)
        .args(args);
    command
}

fn bin_command(args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_herdr-worktree-cleanup"));
    isolated(&mut cmd).args(args);
    cmd
}

fn invoke(event: &str, args: &[&str]) -> Output {
    command(event, args).output().unwrap()
}

fn assert_result(output: &Output, status: i32, stdout: &str) {
    assert_eq!(output.status.code(), Some(status), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), stdout);
    assert!(output.stderr.is_empty(), "{output:?}");
}

fn assert_failed(output: &Output, prefix: &str) {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).starts_with(prefix),
        "{output:?}"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn clean_checkout_is_removed_and_local_branch_is_deleted() {
    let repo = Repository::new();
    assert_result(
        &repo.invoke(),
        0,
        &format!("removed {}\n", repo.checkout.display()),
    );
    assert!(!repo.checkout.exists());
    assert!(!repo.branch_exists("feature"));
    assert!(repo.repository.join(".git").exists());
    assert!(repo.branch_exists("main"));
}

#[test]
fn closure_force_removes_dirty_untracked_ignored_worktree_and_deletes_unmerged_branch() {
    let repo = Repository::new();
    let tracked = repo.checkout.join("tracked.txt");
    fs::write(&tracked, "committed\n").unwrap();
    fs::write(repo.checkout.join(".gitignore"), "target.noindex/\n.env\n").unwrap();
    git(&repo.checkout, &["add", "tracked.txt", ".gitignore"]);
    git(&repo.checkout, &["commit", "-qm", "unmerged work"]);

    fs::write(&tracked, "modified unstaged\n").unwrap();
    let staged = repo.checkout.join("staged.txt");
    fs::write(&staged, "staged\n").unwrap();
    git(&repo.checkout, &["add", "staged.txt"]);
    fs::write(repo.checkout.join("untracked.txt"), "wip\n").unwrap();
    fs::create_dir_all(repo.checkout.join("target.noindex/debug")).unwrap();
    fs::write(repo.checkout.join("target.noindex/debug/app"), "bin\n").unwrap();
    fs::write(repo.checkout.join(".env"), "UNIQUE_SECRET=1\n").unwrap();

    assert_result(
        &repo.invoke(),
        0,
        &format!("removed {}\n", repo.checkout.display()),
    );
    assert!(!repo.checkout.exists());
    assert!(!repo.branch_exists("feature"));
    assert!(repo.repository.join(".git").exists());
    assert!(repo.branch_exists("main"));
}

#[test]
fn closure_force_removes_detached_head_worktree() {
    let repo = Repository::new();
    git(&repo.checkout, &["checkout", "-q", "--detach"]);
    git(
        &repo.checkout,
        &["commit", "-q", "--allow-empty", "-m", "unreferenced"],
    );
    fs::write(repo.checkout.join("untracked.txt"), "wip\n").unwrap();
    fs::create_dir_all(repo.checkout.join("target.noindex")).unwrap();
    fs::write(repo.checkout.join("target.noindex/artifact"), "bin\n").unwrap();

    assert_result(
        &repo.invoke(),
        0,
        &format!("removed {}\n", repo.checkout.display()),
    );
    assert!(!repo.checkout.exists());
    assert!(repo.branch_exists("main"));
}

#[test]
fn closure_does_not_delete_remote_branch() {
    let repo = Repository::new();
    let origin = repo._root.path().join("origin.git");
    fs::create_dir(&origin).unwrap();
    git(&origin, &["init", "-q", "--bare", "-b", "main"]);
    git(
        &repo.repository,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&repo.repository, &["push", "-q", "origin", "main"]);
    git(&repo.checkout, &["push", "-q", "origin", "feature"]);

    assert_result(
        &repo.invoke(),
        0,
        &format!("removed {}\n", repo.checkout.display()),
    );
    assert!(!repo.checkout.exists());
    assert!(!repo.branch_exists("feature"));
    assert!(git(&origin, &["branch", "--list", "feature"]).contains("feature"));
}

#[test]
fn closure_removes_worktree_without_deleting_default_branch() {
    let root = Builder::new()
        .prefix("herdr-default-branch-")
        .tempdir()
        .unwrap();
    let origin = root.path().join("origin.git");
    fs::create_dir(&origin).unwrap();
    git(&origin, &["init", "-q", "--bare", "-b", "trunk"]);

    let repo_dir = root.path().join("repo");
    fs::create_dir(&repo_dir).unwrap();
    git(&repo_dir, &["init", "-q", "-b", "trunk"]);
    git(
        &repo_dir,
        &["commit", "-q", "--allow-empty", "-m", "initial"],
    );
    git(
        &repo_dir,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&repo_dir, &["push", "-q", "-u", "origin", "trunk"]);
    git(&repo_dir, &["remote", "set-head", "origin", "trunk"]);
    git(&repo_dir, &["checkout", "-q", "--detach"]);

    let linked = root.path().join("linked-trunk");
    git(
        &repo_dir,
        &["worktree", "add", "-q", linked.to_str().unwrap(), "trunk"],
    );

    let event = json!({
        "event": "workspace_closed",
        "data": {
            "type": "workspace_closed",
            "workspace_id": "w1",
            "workspace": {
                "workspace_id": "w1",
                "label": "trunk",
                "worktree": {
                    "checkout_path": linked,
                    "is_linked_worktree": true,
                    "repo_key": repo_dir.join(".git"),
                    "repo_name": "repo",
                    "repo_root": repo_dir
                }
            }
        }
    });
    assert_result(
        &invoke(&event.to_string(), &[]),
        0,
        &format!("removed {}\n", linked.display()),
    );
    assert!(!linked.exists());
    assert!(
        git(&repo_dir, &["branch", "--list", "trunk"]).contains("trunk"),
        "remote-configured default branch must not be deleted"
    );

    let local_root = Builder::new()
        .prefix("herdr-local-default-")
        .tempdir()
        .unwrap();
    let local_repo = local_root.path().join("repo");
    fs::create_dir(&local_repo).unwrap();
    git(&local_repo, &["init", "-q", "-b", "main"]);
    git(
        &local_repo,
        &["commit", "-q", "--allow-empty", "-m", "initial"],
    );
    git(&local_repo, &["checkout", "-q", "--detach"]);
    let local_linked = local_root.path().join("linked-main");
    git(
        &local_repo,
        &[
            "worktree",
            "add",
            "-q",
            local_linked.to_str().unwrap(),
            "main",
        ],
    );
    let local_event = json!({
        "event": "workspace_closed",
        "data": {
            "type": "workspace_closed",
            "workspace_id": "w2",
            "workspace": {
                "workspace_id": "w2",
                "label": "main",
                "worktree": {
                    "checkout_path": local_linked,
                    "is_linked_worktree": true,
                    "repo_key": local_repo.join(".git"),
                    "repo_name": "repo",
                    "repo_root": local_repo
                }
            }
        }
    });
    assert_result(
        &invoke(&local_event.to_string(), &[]),
        0,
        &format!("removed {}\n", local_linked.display()),
    );
    assert!(!local_linked.exists());
    assert!(
        git(&local_repo, &["branch", "--list", "main"]).contains("main"),
        "local default branch main must not be deleted"
    );
}

#[test]
fn closure_removes_orphan_branch_worktree_cleanly() {
    let repo = Repository::new();
    let orphan = repo._root.path().join("orphan-wt");
    git(
        &repo.repository,
        &[
            "worktree",
            "add",
            "-q",
            "--orphan",
            "-b",
            "orphan-branch",
            orphan.to_str().unwrap(),
        ],
    );
    let mut event = repo.event();
    event["data"]["workspace"]["worktree"]["checkout_path"] = json!(orphan);
    assert_result(
        &invoke(&event.to_string(), &[]),
        0,
        &format!("removed {}\n", orphan.display()),
    );
    assert!(!orphan.exists());
}

#[test]
fn inherited_git_worktree_does_not_redirect_removal() {
    let repo = Repository::new();
    let output = command(&repo.event().to_string(), &[])
        .env("GIT_WORK_TREE", &repo.repository)
        .env("GIT_DIR", repo.repository.join(".git"))
        .output()
        .unwrap();
    assert_result(
        &output,
        0,
        &format!("removed {}\n", repo.checkout.display()),
    );
    assert!(!repo.checkout.exists());
    assert!(!repo.branch_exists("feature"));
    assert!(repo.repository.join(".git").exists());
    assert!(repo.branch_exists("main"));
}

#[test]
fn locked_checkout_fails_and_triggers_herdr_notification() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repository::new();
    let source = repo.checkout.join("skill.md");
    let deployed = repo.repository.join("deployed-skill.md");
    fs::write(&source, "fixture skill\n").unwrap();
    git(&repo.checkout, &["add", "skill.md"]);
    git(&repo.checkout, &["commit", "-qm", "fixture skill"]);
    std::os::unix::fs::symlink(&source, &deployed).unwrap();
    git(
        &repo.repository,
        &[
            "worktree",
            "lock",
            "--reason",
            "deployment source",
            repo.checkout.to_str().unwrap(),
        ],
    );

    let notify_log = repo._root.path().join("herdr-notify.log");
    let fake_herdr = repo._root.path().join("fake-herdr");
    fs::write(
        &fake_herdr,
        "#!/bin/sh\nprintf '[%s]\\n' \"$@\" >> \"$NOTIFY_LOG\"\n",
    )
    .unwrap();
    fs::set_permissions(&fake_herdr, fs::Permissions::from_mode(0o755)).unwrap();

    let output = command(&repo.event().to_string(), &[])
        .env("HERDR_BIN_PATH", &fake_herdr)
        .env("NOTIFY_LOG", &notify_log)
        .output()
        .unwrap();
    assert_failed(&output, "failed: ");
    assert_eq!(fs::read_link(&deployed).unwrap(), source);
    assert_eq!(fs::read_to_string(deployed).unwrap(), "fixture skill\n");
    assert!(repo.branch_exists("feature"));

    let logged = fs::read_to_string(&notify_log).unwrap();
    assert!(logged.contains("[notification]\n[show]\n"), "{logged}");
    assert!(
        logged.contains("Worktree cleanup failed: checkout with spaces"),
        "{logged}"
    );
}

#[test]
fn successful_removal_does_not_send_herdr_notification() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repository::new();
    fs::create_dir_all(repo.checkout.join("target.noindex")).unwrap();
    fs::write(repo.checkout.join("target.noindex/bin"), "x").unwrap();
    fs::write(repo.checkout.join(".env"), "SECRET=1\n").unwrap();
    fs::write(repo.checkout.join("wip.txt"), "dirty\n").unwrap();

    let notify_log = repo._root.path().join("herdr-notify.log");
    let fake_herdr = repo._root.path().join("fake-herdr");
    fs::write(
        &fake_herdr,
        "#!/bin/sh\nprintf '[%s]\\n' \"$@\" >> \"$NOTIFY_LOG\"\n",
    )
    .unwrap();
    fs::set_permissions(&fake_herdr, fs::Permissions::from_mode(0o755)).unwrap();

    let output = command(&repo.event().to_string(), &[])
        .env("HERDR_BIN_PATH", &fake_herdr)
        .env("NOTIFY_LOG", &notify_log)
        .output()
        .unwrap();
    assert_result(
        &output,
        0,
        &format!("removed {}\n", repo.checkout.display()),
    );
    assert!(!repo.checkout.exists());
    assert!(!repo.branch_exists("feature"));
    assert!(!notify_log.exists());
}

#[test]
fn relative_event_path_is_rejected() {
    let repo = Repository::new();
    let mut event = repo.event();
    event["data"]["workspace"]["worktree"]["checkout_path"] = json!("checkout with spaces");
    let output = command(&event.to_string(), &[])
        .current_dir(repo.checkout.parent().unwrap())
        .output()
        .unwrap();
    assert_failed(&output, "failed: checkout path must be absolute");
    assert!(repo.checkout.exists());
    assert!(repo.branch_exists("feature"));
}

#[test]
fn primary_checkout_is_never_touched() {
    let repo = Repository::new();
    let mut event = repo.event();
    event["data"]["workspace"]["worktree"]["checkout_path"] = json!(repo.repository);
    event["data"]["workspace"]["worktree"]["is_linked_worktree"] = json!(false);
    assert_result(
        &invoke(&event.to_string(), &[]),
        0,
        "skipped: workspace is not a linked worktree\n",
    );
    assert!(repo.repository.join(".git").exists());
    assert!(repo.branch_exists("main"));
    assert!(repo.checkout.exists());

    event["data"]["workspace"]["worktree"]["is_linked_worktree"] = json!(true);
    assert_failed(&invoke(&event.to_string(), &[]), "failed: ");
    assert!(repo.repository.join(".git").exists());
    assert!(repo.branch_exists("main"));
}

#[test]
fn already_removed_checkout_is_skipped() {
    let repo = Repository::new();
    fs::remove_dir_all(&repo.checkout).unwrap();
    assert_result(&repo.invoke(), 0, "skipped: checkout no longer exists\n");
}

#[test]
fn foreign_checkout_is_refused_by_git_and_preserved() {
    let repo = Repository::new();
    let foreign = Repository::new();
    let mut event = repo.event();
    event["data"]["workspace"]["worktree"]["repo_root"] = json!(foreign.repository);
    let output = invoke(&event.to_string(), &[]);
    assert_failed(&output, "failed: ");
    assert!(repo.checkout.exists());
    assert!(repo.branch_exists("feature"));
    assert!(foreign.branch_exists("feature"));
}

#[test]
fn event_diagnostics_match_the_typescript_reference() {
    let fixtures: Value = serde_json::from_str(include_str!("fixtures/events.json")).unwrap();
    for case in fixtures.as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        let output = invoke(input, &[]);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            case["stdout"].as_str().unwrap(),
            "input: {input:?}"
        );
        assert_eq!(
            output.status.code().map(i64::from),
            case["status"].as_i64(),
            "input: {input:?}"
        );
        assert!(output.stderr.is_empty(), "{output:?}");
    }
    let output = Command::new(env!("CARGO_BIN_EXE_herdr-worktree-cleanup"))
        .env_remove("HERDR_PLUGIN_EVENT_JSON")
        .output()
        .unwrap();
    assert_result(&output, 1, "failed: JSON Parse error: Unexpected EOF\n");
}

fn docker(
    repo: &Repository,
    mode: &str,
    ids: &str,
    ps_status: &str,
    stop_status: &str,
    delay: &str,
) -> (Output, String) {
    use std::os::unix::fs::PermissionsExt;
    let bin = repo._root.path().join("substituted-bin");
    fs::create_dir(&bin).unwrap();
    std::os::unix::fs::symlink("/usr/bin/git", bin.join("git")).unwrap();
    if ps_status != "missing" {
        let script = bin.join("docker");
        fs::write(&script, "#!/bin/sh\nprintf '[%s]\\n' \"$@\" >> \"$DOCKER_LOG\"\nprintf '\\n' >> \"$DOCKER_LOG\"\nif [ \"$DOCKER_DELAY\" = \"$1\" ]; then\n  printf '%s' \"$$\" > \"$DOCKER_PID\"\n  exec /bin/sleep 60\nfi\nif [ \"$1\" = ps ]; then\n  printf '%s' \"$DOCKER_IDS\"\n  exit \"$DOCKER_PS_STATUS\"\nfi\nexit \"$DOCKER_STOP_STATUS\"\n").unwrap();
        fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let log = repo._root.path().join("docker.log");
    let pid = repo._root.path().join("docker.pid");
    let args: Vec<&str> = mode.split(' ').collect();
    let output = command(&repo.event().to_string(), &args)
        .env("PATH", bin)
        .env("DOCKER_LOG", &log)
        .env("DOCKER_PID", &pid)
        .env("DOCKER_IDS", ids)
        .env("DOCKER_PS_STATUS", ps_status)
        .env("DOCKER_STOP_STATUS", stop_status)
        .env("DOCKER_DELAY", delay)
        .output()
        .unwrap();
    if pid.exists() {
        let id = fs::read_to_string(pid).unwrap();
        assert!(
            !Command::new("/bin/kill")
                .args(["-0", &id])
                .output()
                .unwrap()
                .status
                .success(),
            "timed-out Docker child survived"
        );
    }
    (output, fs::read_to_string(log).unwrap_or_default())
}

fn listed(repo: &Repository) -> String {
    format!(
        "[ps]\n[-q]\n[--filter]\n[label=com.docker.compose.project.working_dir={}]\n\n",
        repo.checkout.display()
    )
}

#[test]
fn stop_uses_only_ids_from_the_exact_compose_path_filter() {
    let repo = Repository::new();
    let (output, log) = docker(
        &repo,
        "--docker-cleanup=stop",
        "  aaaaaaaaaaaa\nbbbbbbbbbbbb\n",
        "0",
        "0",
        "",
    );
    assert_result(
        &output,
        0,
        &format!("removed {}\n", repo.checkout.display()),
    );
    assert_eq!(
        log,
        format!(
            "{}[stop]\n[--timeout]\n[10]\n[aaaaaaaaaaaa]\n[bbbbbbbbbbbb]\n\n",
            listed(&repo)
        )
    );
}

#[test]
fn default_off_unknown_flags_and_split_stop_never_invoke_docker() {
    for mode in [
        "",
        "--docker-cleanup=off",
        "--docker-cleanup=invalid",
        "--docker-cleanup stop",
        "--unknown",
    ] {
        let repo = Repository::new();
        let (output, log) = docker(&repo, mode, "aaaaaaaaaaaa", "0", "0", "");
        assert_result(
            &output,
            0,
            &format!("removed {}\n", repo.checkout.display()),
        );
        assert!(log.is_empty());
    }
}

#[test]
fn exact_stop_flag_wins_even_when_off_is_also_present() {
    let repo = Repository::new();
    let (output, log) = docker(
        &repo,
        "--docker-cleanup=stop --docker-cleanup=off",
        "",
        "0",
        "0",
        "",
    );
    assert!(output.status.success());
    assert_eq!(log, listed(&repo));
}

#[test]
fn empty_or_invalid_ids_never_reach_stop() {
    for ids in [
        "",
        " \n",
        "invalid ID",
        "AAAAAAAAAAAA",
        "aaaaaaaaaaa",
        "aaaaaaaaaaaa\n\nbbbbbbbbbbbb",
        "aaaaaaaaaaaa\r\nbbbbbbbbbbbb",
        "aaaaaaaaaaaa\n--help",
        "aaaaaaaaaaaa\nbad",
        &"a".repeat(65),
    ] {
        let repo = Repository::new();
        let (output, log) = docker(&repo, "--docker-cleanup=stop", ids, "0", "0", "");
        assert_result(
            &output,
            0,
            &format!("removed {}\n", repo.checkout.display()),
        );
        assert_eq!(log, listed(&repo), "ids: {ids:?}");
    }
}

#[test]
fn full_length_ids_are_accepted() {
    let repo = Repository::new();
    let id = "a".repeat(64);
    let (output, log) = docker(&repo, "--docker-cleanup=stop", &id, "0", "0", "");
    assert!(output.status.success());
    assert_eq!(
        log,
        format!("{}[stop]\n[--timeout]\n[10]\n[{id}]\n\n", listed(&repo))
    );
}

#[test]
fn missing_unavailable_or_failed_docker_cannot_prevent_removal() {
    for (ps, stop) in [("missing", "0"), ("1", "0"), ("0", "1")] {
        let repo = Repository::new();
        let (output, log) = docker(&repo, "--docker-cleanup=stop", "aaaaaaaaaaaa", ps, stop, "");
        assert_result(
            &output,
            0,
            &format!("removed {}\n", repo.checkout.display()),
        );
        let expected = match ps {
            "missing" => String::new(),
            "1" => listed(&repo),
            _ => format!(
                "{}[stop]\n[--timeout]\n[10]\n[aaaaaaaaaaaa]\n\n",
                listed(&repo)
            ),
        };
        assert_eq!(log, expected);
    }
}

#[test]
fn docker_timeout_kills_and_reaps_the_command_then_removes_checkout() {
    for delay in ["ps", "stop"] {
        let repo = Repository::new();
        let started = std::time::Instant::now();
        let (output, log) = docker(
            &repo,
            "--docker-cleanup=stop",
            "aaaaaaaaaaaa",
            "0",
            "0",
            delay,
        );
        assert_result(
            &output,
            0,
            &format!("removed {}\n", repo.checkout.display()),
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(25));
        let expected = if delay == "ps" {
            listed(&repo)
        } else {
            format!(
                "{}[stop]\n[--timeout]\n[10]\n[aaaaaaaaaaaa]\n\n",
                listed(&repo)
            )
        };
        assert_eq!(log, expected);
    }
}

#[test]
fn docker_runs_before_git_removal_on_dirty_detached_and_locked_checkouts() {
    for state in ["dirty", "detached", "locked"] {
        let repo = Repository::new();
        match state {
            "dirty" => fs::write(repo.checkout.join("notes.txt"), "remove").unwrap(),
            "detached" => {
                git(&repo.checkout, &["checkout", "-q", "--detach"]);
            }
            _ => {
                git(
                    &repo.repository,
                    &["worktree", "lock", repo.checkout.to_str().unwrap()],
                );
            }
        }
        let (output, log) = docker(&repo, "--docker-cleanup=stop", "aaaaaaaaaaaa", "0", "0", "");
        assert_eq!(
            output.status.code(),
            Some(if state == "locked" { 1 } else { 0 }),
            "state={state} output={output:?}"
        );
        assert_eq!(
            log,
            format!(
                "{}[stop]\n[--timeout]\n[10]\n[aaaaaaaaaaaa]\n\n",
                listed(&repo)
            )
        );
        assert_eq!(repo.checkout.exists(), state == "locked");
    }
}

#[test]
fn git_launch_failures_refuse_removal_and_preserve_checkout() {
    use std::os::unix::fs::PermissionsExt;
    for disappears in [false, true] {
        let repo = Repository::new();
        let bin = repo._root.path().join("missing-git-bin");
        fs::create_dir(&bin).unwrap();
        if disappears {
            let executable = bin.join("git");
            fs::write(&executable, "#!/bin/sh\n/bin/rm \"$0\"\nexit 0\n").unwrap();
            fs::set_permissions(executable, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let output = command(&repo.event().to_string(), &[])
            .env("PATH", bin)
            .output()
            .unwrap();
        assert_failed(&output, "failed: ");
        assert!(repo.checkout.exists());
        assert!(repo.branch_exists("feature"));
    }
}

#[test]
fn excessive_array_coercion_returns_a_structured_failure() {
    for depth in [5000, 30000] {
        let input = format!(
            "{{\"data\":{{\"workspace\":{{\"worktree\":{{\"checkout_path\":{{\"length\":{}0{}}},\"repo_root\":\"/none\",\"is_linked_worktree\":false}}}}}}}}",
            "[".repeat(depth),
            "]".repeat(depth)
        );
        assert_result(
            &invoke(&input, &[]),
            1,
            "failed: Maximum call stack size exceeded.\n",
        );
    }
}

#[test]
fn array_length_coercion_has_a_deterministic_boundary() {
    let unrelated = format!(
        "{{\"data\":{{}},\"extra\":{}0{}}}",
        "[".repeat(5000),
        "]".repeat(5000)
    );
    assert_result(
        &invoke(&unrelated, &[]),
        0,
        "skipped: event carries no worktree snapshot\n",
    );

    for depth in [4096, 4097] {
        let input = format!(
            "{{\"data\":{{\"workspace\":{{\"worktree\":{{\"checkout_path\":{{\"length\":{}0{}}},\"repo_root\":\"/none\",\"is_linked_worktree\":false}}}}}}}}",
            "[".repeat(depth),
            "]".repeat(depth)
        );
        let output = invoke(&input, &[]);
        if depth == 4097 {
            assert_result(&output, 1, "failed: Maximum call stack size exceeded.\n");
        } else {
            assert_eq!(output.status.code(), Some(1));
            assert!(
                String::from_utf8_lossy(&output.stdout)
                    .contains("Invalid input: expected string, received object")
            );
            assert!(!String::from_utf8_lossy(&output.stdout).contains("Maximum call stack"));
            assert!(output.stderr.is_empty());
        }
    }
}

fn write_fake_herdr_workspace_list(dir: &Path, open_checkouts: &[&Path]) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let workspaces: Vec<Value> = open_checkouts
        .iter()
        .enumerate()
        .map(|(index, checkout)| {
            json!({
                "workspace_id": format!("w{index}"),
                "worktree": {
                    "checkout_path": checkout,
                    "is_linked_worktree": true
                }
            })
        })
        .collect();
    let payload = json!({
        "id": "cli:workspace:list",
        "result": {
            "type": "workspace_list",
            "workspaces": workspaces
        }
    })
    .to_string();
    let payload_file = dir.join("workspaces.json");
    fs::write(&payload_file, payload).unwrap();
    let script = dir.join("fake-herdr-sweep");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ \"$1\" = workspace ] && [ \"$2\" = list ]; then\n  cat '{}'\n  exit 0\nfi\nexit 1\n",
            payload_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[test]
fn sweep_dry_run_and_apply_remove_closed_worktrees_and_branches_while_preserving_open_locked_primary_and_default()
 {
    let root = Builder::new()
        .prefix("herdr-sweep-force-")
        .tempdir()
        .unwrap();
    let repo_dir = root.path().join("repo");
    fs::create_dir(&repo_dir).unwrap();
    git(&repo_dir, &["init", "-q", "-b", "main"]);
    fs::write(repo_dir.join(".gitignore"), "target.noindex/\n.env\n").unwrap();
    fs::write(repo_dir.join("tracked.txt"), "base\n").unwrap();
    git(&repo_dir, &["add", ".gitignore", "tracked.txt"]);
    git(&repo_dir, &["commit", "-qm", "initial"]);

    let worktrees_dir = root.path().join("worktrees");
    let repo_wt_root = worktrees_dir.join("repo");
    fs::create_dir_all(&repo_wt_root).unwrap();

    let add_wt = |name: &str| {
        let path = repo_wt_root.join(name);
        git(
            &repo_dir,
            &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
        );
        path
    };

    let wt_dirty = add_wt("wt-dirty");
    fs::create_dir_all(wt_dirty.join("target.noindex/debug")).unwrap();
    fs::write(wt_dirty.join("target.noindex/debug/app"), "bin\n").unwrap();
    fs::write(wt_dirty.join(".env"), "UNIQUE=1\n").unwrap();
    fs::write(wt_dirty.join("tracked.txt"), "modified\n").unwrap();
    fs::write(wt_dirty.join("untracked.txt"), "wip\n").unwrap();
    git(&wt_dirty, &["add", "tracked.txt"]);
    git(&wt_dirty, &["commit", "-qm", "unmerged commit"]);
    fs::write(wt_dirty.join("tracked.txt"), "modified again\n").unwrap();

    let wt_detached = repo_wt_root.join("wt-detached");
    git(
        &repo_dir,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            wt_detached.to_str().unwrap(),
        ],
    );
    fs::write(wt_detached.join("untracked.txt"), "detached wip\n").unwrap();

    let wt_open = add_wt("wt-open");
    fs::write(wt_open.join("untracked.txt"), "active\n").unwrap();

    let wt_locked = add_wt("wt-locked");
    git(
        &repo_dir,
        &["worktree", "lock", wt_locked.to_str().unwrap()],
    );

    git(&repo_dir, &["checkout", "-q", "--detach"]);
    let wt_default = repo_wt_root.join("wt-default");
    git(
        &repo_dir,
        &[
            "worktree",
            "add",
            "-q",
            wt_default.to_str().unwrap(),
            "main",
        ],
    );

    let symlink_repo = worktrees_dir.join("symlink-repo");
    std::os::unix::fs::symlink(&repo_wt_root, &symlink_repo).unwrap();

    let canon = |path: &Path| fs::canonicalize(path).unwrap();
    let wt_dirty_canon = canon(&wt_dirty);
    let wt_detached_canon = canon(&wt_detached);
    let wt_default_canon = canon(&wt_default);
    let wt_open_canon = canon(&wt_open);
    let wt_locked_canon = canon(&wt_locked);

    let fake_herdr = write_fake_herdr_workspace_list(root.path(), &[wt_open.as_path()]);

    let dry_run = bin_command(&[
        "sweep",
        "--worktrees-dir",
        worktrees_dir.to_str().unwrap(),
        "--herdr-bin",
        fake_herdr.to_str().unwrap(),
    ])
    .output()
    .unwrap();
    assert_eq!(dry_run.status.code(), Some(0), "{dry_run:?}");
    let dry_out = String::from_utf8_lossy(&dry_run.stdout);
    assert!(
        dry_out.contains(&format!("would remove {}", wt_dirty_canon.display())),
        "{dry_out}"
    );
    assert!(
        dry_out.contains(&format!("would remove {}", wt_detached_canon.display())),
        "{dry_out}"
    );
    assert!(
        dry_out.contains(&format!("would remove {}", wt_default_canon.display())),
        "{dry_out}"
    );
    assert!(
        dry_out.contains(&format!(
            "skipped {}: workspace is open in Herdr",
            wt_open_canon.display()
        )),
        "{dry_out}"
    );
    assert!(
        dry_out.contains(&format!(
            "kept {}: worktree is locked",
            wt_locked_canon.display()
        )),
        "{dry_out}"
    );
    assert!(
        dry_out.contains("summary (dry-run): 3 would remove, 1 kept, 1 skipped"),
        "{dry_out}"
    );
    assert!(wt_dirty.exists());
    assert!(wt_detached.exists());
    assert!(wt_default.exists());
    assert!(git(&repo_dir, &["branch", "--list", "wt-dirty"]).contains("wt-dirty"));

    let applied = bin_command(&[
        "sweep",
        "--apply",
        "--worktrees-dir",
        worktrees_dir.to_str().unwrap(),
        "--herdr-bin",
        fake_herdr.to_str().unwrap(),
    ])
    .output()
    .unwrap();
    assert_eq!(applied.status.code(), Some(0), "{applied:?}");
    let apply_out = String::from_utf8_lossy(&applied.stdout);
    assert!(
        apply_out.contains(&format!("removed {}", wt_dirty_canon.display())),
        "{apply_out}"
    );
    assert!(
        apply_out.contains(&format!("removed {}", wt_detached_canon.display())),
        "{apply_out}"
    );
    assert!(
        apply_out.contains(&format!("removed {}", wt_default_canon.display())),
        "{apply_out}"
    );
    assert!(
        apply_out.contains("summary (apply): 3 removed, 1 kept, 1 skipped, 0 failed"),
        "{apply_out}"
    );

    assert!(!wt_dirty.exists());
    assert!(!wt_detached.exists());
    assert!(!wt_default.exists());
    assert!(git(&repo_dir, &["branch", "--list", "wt-dirty"]).is_empty());
    assert!(git(&repo_dir, &["branch", "--list", "main"]).contains("main"));
    assert!(wt_open.exists());
    assert!(git(&repo_dir, &["branch", "--list", "wt-open"]).contains("wt-open"));
    assert!(wt_locked.exists());
    assert!(git(&repo_dir, &["branch", "--list", "wt-locked"]).contains("wt-locked"));
    assert!(repo_dir.join(".git").exists());

    let repo_sweep = bin_command(&[
        "sweep",
        "--repo",
        repo_dir.to_str().unwrap(),
        "--herdr-bin",
        fake_herdr.to_str().unwrap(),
    ])
    .output()
    .unwrap();
    assert_eq!(repo_sweep.status.code(), Some(0), "{repo_sweep:?}");
    assert!(
        String::from_utf8_lossy(&repo_sweep.stdout)
            .contains("summary (dry-run): 0 would remove, 1 kept, 1 skipped")
    );

    for removed_flag in [
        "--aply",
        "--config=/tmp/c.json",
        "--disposable-ignored-directories=[]",
        "--extra-disposable-directories=[]",
        "--disposable-ignored-files=[]",
    ] {
        let unknown = bin_command(&["sweep", removed_flag]).output().unwrap();
        assert_failed(
            &unknown,
            &format!("failed: unknown sweep option: {removed_flag}"),
        );
    }
}

#[test]
fn sweep_fails_closed_when_herdr_workspace_list_is_unavailable() {
    let repo = Repository::new();
    let output = bin_command(&[
        "sweep",
        "--apply",
        "--repo",
        repo.repository.to_str().unwrap(),
        "--herdr-bin",
        "/nonexistent/herdr-binary",
    ])
    .output()
    .unwrap();
    assert_failed(&output, "failed: cannot query open Herdr workspaces");
    assert!(repo.checkout.exists());
    assert!(repo.branch_exists("feature"));
}

#[test]
fn help_and_version_flags_succeed_and_omit_removed_options() {
    let help = bin_command(&["--help"]).output().unwrap();
    assert_eq!(help.status.code(), Some(0));
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("herdr-worktree-cleanup sweep"));
    assert!(!help_text.contains("record-generated"));
    assert!(!help_text.contains("--disposable-"));
    assert!(!help_text.contains("--extra-disposable-"));
    assert!(!help_text.contains("--config"));

    let version = bin_command(&["--version"]).output().unwrap();
    assert_eq!(version.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&version.stdout).starts_with(&format!(
            "herdr-worktree-cleanup {}",
            env!("CARGO_PKG_VERSION")
        ))
    );
}
