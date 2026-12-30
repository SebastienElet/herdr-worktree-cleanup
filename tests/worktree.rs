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
        .env(
            "HERDR_PLUGIN_CONFIG_DIR",
            "/nonexistent-herdr-worktree-cleanup-test-config",
        )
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

    fn branch_survives(&self) {
        assert!(git(&self.repository, &["branch", "--list", "feature"]).contains("feature"));
    }
}

fn command(event: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_herdr-worktree-cleanup"));
    isolated(&mut command)
        .env("HERDR_PLUGIN_EVENT_JSON", event)
        .args(args);
    command
}

fn invoke(event: &str, args: &[&str]) -> Output {
    command(event, args).output().unwrap()
}

fn assert_result(output: &Output, status: i32, stdout: &str) {
    assert_eq!(output.status.code(), Some(status), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), stdout);
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn clean_checkout_is_removed_and_branch_is_kept() {
    for visibility in ["normal", "no"] {
        let repo = Repository::new();
        git(
            &repo.repository,
            &["config", "status.showUntrackedFiles", visibility],
        );
        assert_result(
            &repo.invoke(),
            0,
            &format!("removed {}\n", repo.checkout.display()),
        );
        assert!(!repo.checkout.exists());
        repo.branch_survives();
    }
}

#[test]
fn untracked_files_survive_even_when_hidden_by_git_configuration() {
    for visibility in ["normal", "no"] {
        let repo = Repository::new();
        git(
            &repo.repository,
            &["config", "status.showUntrackedFiles", visibility],
        );
        let notes = repo.checkout.join("notes.txt");
        fs::write(&notes, "work in progress\n").unwrap();
        let output = repo.invoke();
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stdout).starts_with("failed: "));
        assert!(output.stderr.is_empty());
        assert_eq!(fs::read_to_string(notes).unwrap(), "work in progress\n");
        repo.branch_survives();
    }
}

#[test]
fn tracked_changes_survive_staged_or_unstaged() {
    for staged in [false, true] {
        let repo = Repository::new();
        let file = repo.checkout.join("tracked.txt");
        fs::write(&file, "committed\n").unwrap();
        git(&repo.checkout, &["add", "."]);
        git(&repo.checkout, &["commit", "-qm", "tracked"]);
        fs::write(&file, "modified\n").unwrap();
        if staged {
            git(&repo.checkout, &["add", "."]);
        }
        assert_eq!(repo.invoke().status.code(), Some(1));
        assert_eq!(fs::read_to_string(file).unwrap(), "modified\n");
    }
}

#[test]
fn disposable_directories_do_not_exempt_tracked_or_non_ignored_changes() {
    let repo = Repository::new();
    let tracked = repo.checkout.join("tracked.txt");
    fs::write(&tracked, "committed\n").unwrap();
    git(&repo.checkout, &["add", "tracked.txt"]);
    git(&repo.checkout, &["commit", "-qm", "tracked"]);
    fs::write(&tracked, "modified\n").unwrap();
    let cache = repo.ignored_file("node_modules/cache.txt", "node_modules/");
    assert_failed(&repo.invoke(), "failed: ");
    assert_eq!(fs::read_to_string(tracked).unwrap(), "modified\n");
    assert_eq!(fs::read_to_string(cache).unwrap(), "fixture contents\n");

    let repo = Repository::new();
    let cache = repo.ignored_file("target/cache.txt", "target/cache.txt");
    let notes = repo.checkout.join("target/notes.txt");
    fs::write(&notes, "untracked notes\n").unwrap();
    assert_failed(&repo.invoke(), "failed: ");
    assert_eq!(fs::read_to_string(notes).unwrap(), "untracked notes\n");
    assert_eq!(fs::read_to_string(cache).unwrap(), "fixture contents\n");
}

#[test]
fn locked_checkout_and_deployed_symlink_survive() {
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
    let output = repo.invoke();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("failed: "));
    assert_eq!(fs::read_link(&deployed).unwrap(), source);
    assert_eq!(fs::read_to_string(deployed).unwrap(), "fixture skill\n");
    repo.branch_survives();
}

impl Repository {
    fn ignored_file(&self, relative: &str, pattern: &str) -> PathBuf {
        use std::io::Write;

        let mut exclude = fs::OpenOptions::new()
            .append(true)
            .open(self.repository.join(".git/info/exclude"))
            .unwrap();
        writeln!(exclude, "{pattern}").unwrap();
        let path = self.checkout.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "fixture contents\n").unwrap();
        path
    }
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
fn protected_ignored_paths_keep_their_contents() {
    for relative in [
        "ignored-notes.txt",
        "protected/notes.txt",
        "node_modules-backup/notes.txt",
        "target-backup/notes.txt",
        ".moon/notes.txt",
        "packages/app/node_modules",
        "packages/app/node_modules-backup/notes.txt",
        "packages/app/dist",
        "protected/notes \nü.txt",
        "node_modules",
        "target",
        ".moon/cache",
    ] {
        let repo = Repository::new();
        git(
            &repo.repository,
            &["config", "status.showUntrackedFiles", "no"],
        );
        let path = repo.ignored_file(relative, "*");
        assert_failed(&repo.invoke(), "failed: protected ignored path ");
        assert_eq!(fs::read_to_string(path).unwrap(), "fixture contents\n");
    }
}

#[test]
fn inherited_git_worktree_does_not_redirect_the_ignored_file_check() {
    let repo = Repository::new();
    let notes = repo.ignored_file("ignored-notes.txt", "ignored-notes.txt");
    let output = command(&repo.event().to_string(), &[])
        .env("GIT_WORK_TREE", &repo.repository)
        .output()
        .unwrap();
    assert_failed(&output, "failed: protected ignored path ");
    assert_eq!(fs::read_to_string(notes).unwrap(), "fixture contents\n");
}

#[test]
fn relative_event_path_cannot_inspect_and_remove_different_worktrees() {
    let repo = Repository::new();
    let relative = "checkout with spaces";
    let other_checkout = repo.repository.join(relative);
    git(
        &repo.repository,
        &[
            "worktree",
            "add",
            "-qb",
            "other",
            other_checkout.to_str().unwrap(),
        ],
    );
    fs::write(
        repo.repository.join(".git/info/exclude"),
        "ignored-notes.txt\n",
    )
    .unwrap();
    let notes = other_checkout.join("ignored-notes.txt");
    fs::write(&notes, "preserve this").unwrap();

    let mut event = repo.event();
    event["data"]["workspace"]["worktree"]["checkout_path"] = json!(relative);
    let output = command(&event.to_string(), &[])
        .current_dir(repo.checkout.parent().unwrap())
        .output()
        .unwrap();
    assert_failed(&output, "failed: checkout path must be absolute");
    assert_eq!(fs::read_to_string(notes).unwrap(), "preserve this");
    assert!(repo.checkout.exists());
}

#[test]
fn default_disposable_directories_are_removed_and_the_branch_is_kept() {
    for directory in ["node_modules", "target", ".moon/cache"] {
        let repo = Repository::new();
        repo.ignored_file(&format!("{directory}/cache.txt"), &format!("{directory}/"));
        assert_result(
            &repo.invoke(),
            0,
            &format!("removed {}\n", repo.checkout.display()),
        );
        assert!(!repo.checkout.exists());
        repo.branch_survives();
    }
}

#[test]
fn protected_data_preserves_disposable_caches_and_prevents_docker_cleanup() {
    let repo = Repository::new();
    let cache = repo.ignored_file("node_modules/cache.txt", "node_modules/");
    let notes = repo.ignored_file("protected/notes.txt", "protected/");
    let (output, log) = docker(&repo, "--docker-cleanup=stop", "aaaaaaaaaaaa", "0", "0", "");
    assert_failed(&output, "failed: protected ignored path ");
    assert!(log.is_empty(), "{log:?}");
    for path in [cache, notes] {
        assert_eq!(fs::read_to_string(path).unwrap(), "fixture contents\n");
    }
}

#[test]
fn a_symlink_named_like_a_disposable_directory_is_protected() {
    let repo = Repository::new();
    let link = repo.ignored_file("node_modules", "node_modules");
    fs::remove_file(&link).unwrap();
    let target = repo.repository.join("external.txt");
    fs::write(&target, "external contents").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_failed(&repo.invoke(), "failed: protected ignored path ");
    assert_eq!(fs::read_link(link).unwrap(), target);
    assert_eq!(fs::read_to_string(target).unwrap(), "external contents");
}

#[test]
fn repository_and_global_ignore_rules_protect_files() {
    for global in [false, true] {
        let repo = Repository::new();
        if global {
            let rules = repo.repository.join("global-ignore");
            fs::write(&rules, "protected/\n").unwrap();
            git(
                &repo.repository,
                &["config", "core.excludesFile", rules.to_str().unwrap()],
            );
        } else {
            fs::write(repo.checkout.join(".gitignore"), "protected/\n").unwrap();
            git(&repo.checkout, &["add", ".gitignore"]);
            git(&repo.checkout, &["commit", "-qm", "ignore fixture data"]);
        }
        let folder = repo.checkout.join("protected");
        fs::create_dir(&folder).unwrap();
        let notes = folder.join("notes.txt");
        fs::write(&notes, "protected contents").unwrap();
        git(&repo.checkout, &["check-ignore", "protected/notes.txt"]);
        assert_failed(&repo.invoke(), "failed: protected ignored path ");
        assert_eq!(fs::read_to_string(notes).unwrap(), "protected contents");
    }
}

#[test]
fn unreadable_ignore_rules_or_directory_fail_closed() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repository::new();
    let notes = repo.ignored_file("notes.txt", "notes.txt");
    git(
        &repo.repository,
        &[
            "config",
            "core.excludesFile",
            repo.repository.to_str().unwrap(),
        ],
    );
    assert_failed(&repo.invoke(), "failed: cannot inspect ignored files");
    assert_eq!(fs::read_to_string(notes).unwrap(), "fixture contents\n");

    let repo = Repository::new();
    let notes = repo.ignored_file("protected/notes.txt", "protected/");
    let folder = notes.parent().unwrap();
    let permissions = fs::metadata(folder).unwrap().permissions();
    fs::set_permissions(folder, fs::Permissions::from_mode(0o000)).unwrap();
    let result = command(&repo.event().to_string(), &[]).output();
    fs::set_permissions(folder, permissions).unwrap();
    assert_failed(&result.unwrap(), "failed: cannot inspect ignored files");
    assert_eq!(fs::read_to_string(notes).unwrap(), "fixture contents\n");
}

#[test]
fn incomplete_or_failed_git_inspection_preserves_the_checkout() {
    use std::os::unix::fs::PermissionsExt;

    for (reply, diagnostic) in [
        ("printf 'protected.txt'", "incomplete Git output"),
        ("exit 42", "exit status: 42"),
    ] {
        let repo = Repository::new();
        let notes = repo.ignored_file("protected.txt", "protected.txt");
        let bin = repo._root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let git = bin.join("git");
        fs::write(&git, format!("#!/bin/sh\nif [ \"$5\" = ls-files ]; then\n{reply}\nexit 0\nfi\nexec /usr/bin/git \"$@\"\n")).unwrap();
        fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
        let output = command(&repo.event().to_string(), &[])
            .env("PATH", bin)
            .output()
            .unwrap();
        assert_failed(&output, "failed: cannot inspect ignored files");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(diagnostic),
            "{output:?}"
        );
        assert_eq!(fs::read_to_string(notes).unwrap(), "fixture contents\n");
    }
}

#[test]
fn custom_disposable_directories_are_literal_and_replace_defaults() {
    for directory in ["build/cache", "cache with spaces"] {
        let repo = Repository::new();
        repo.ignored_file(
            &format!("{directory}/artifact.txt"),
            &format!("{directory}/"),
        );
        let option = format!("--disposable-ignored-directories={}", json!([directory]));
        assert_result(
            &invoke(&repo.event().to_string(), &[&option]),
            0,
            &format!("removed {}\n", repo.checkout.display()),
        );
        assert!(!repo.checkout.exists());
    }
    for (directories, relative) in [
        (r#"["*"]"#, "protected/notes.txt"),
        (r#"[":(glob)**"]"#, "protected/notes.txt"),
        ("[]", "node_modules/cache.txt"),
        (r#"["build/cache"]"#, "node_modules/cache.txt"),
    ] {
        let repo = Repository::new();
        let file = repo.ignored_file(relative, "*");
        let option = format!("--disposable-ignored-directories={directories}");
        assert_failed(
            &invoke(&repo.event().to_string(), &[&option]),
            "failed: protected ignored path ",
        );
        assert_eq!(fs::read_to_string(file).unwrap(), "fixture contents\n");
    }
}

#[test]
fn invalid_disposable_directory_configuration_refuses_removal() {
    let repo = Repository::new();
    let event = repo.event().to_string();
    for value in [
        "invalid-json",
        "null",
        r#"["."]"#,
        r#"["../protected"]"#,
        r#"["/tmp/cache"]"#,
        r#"["cache//nested"]"#,
        r#"["cache/../protected"]"#,
        r#"["cache\\nested"]"#,
        r#"["cache\u0000nested"]"#,
        r#"[""]"#,
        r#"[1]"#,
        r#"["cache/"]"#,
    ] {
        let option = format!("--disposable-ignored-directories={value}");
        assert_failed(
            &invoke(&event, &[&option]),
            "failed: invalid disposable ignored directories",
        );
        assert!(repo.checkout.exists());
    }
    for args in [
        &["--disposable-ignored-directories"][..],
        &[
            "--disposable-ignored-directories=[]",
            "--disposable-ignored-directories=[\"target\"]",
        ][..],
    ] {
        assert_failed(
            &invoke(&event, args),
            "failed: invalid disposable ignored directories",
        );
        assert!(repo.checkout.exists());
    }
}

#[test]
fn primary_checkout_is_skipped() {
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
    assert!(repo.checkout.exists());
}

#[test]
fn detached_head_and_its_unreferenced_commits_survive() {
    let repo = Repository::new();
    git(&repo.checkout, &["checkout", "-q", "--detach"]);
    git(
        &repo.checkout,
        &["commit", "-q", "--allow-empty", "-m", "unreferenced"],
    );
    let commit = git(&repo.checkout, &["rev-parse", "HEAD"]);
    assert_result(
        &repo.invoke(),
        0,
        "skipped: checkout HEAD is detached and its commits would be lost\n",
    );
    assert_eq!(git(&repo.checkout, &["rev-parse", "HEAD"]), commit);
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
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("failed: "));
    assert!(repo.checkout.exists());
    repo.branch_survives();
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
fn docker_runs_after_head_check_and_before_git_refuses_dirty_or_locked_checkouts() {
    for state in ["dirty", "locked", "detached"] {
        let repo = Repository::new();
        match state {
            "dirty" => fs::write(repo.checkout.join("notes.txt"), "keep").unwrap(),
            "locked" => {
                git(
                    &repo.repository,
                    &["worktree", "lock", repo.checkout.to_str().unwrap()],
                );
            }
            _ => {
                git(&repo.checkout, &["checkout", "-q", "--detach"]);
            }
        }
        let (output, log) = docker(&repo, "--docker-cleanup=stop", "aaaaaaaaaaaa", "0", "0", "");
        assert_eq!(
            output.status.code(),
            Some(if state == "detached" { 0 } else { 1 })
        );
        if state == "detached" {
            assert!(log.is_empty(), "{log:?}");
        } else {
            assert_eq!(
                log,
                format!(
                    "{}[stop]\n[--timeout]\n[10]\n[aaaaaaaaaaaa]\n\n",
                    listed(&repo)
                )
            );
        }
        assert!(repo.checkout.exists());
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
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stdout).starts_with("failed: "));
        assert!(output.stderr.is_empty());
        assert!(repo.checkout.exists());
        repo.branch_survives();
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

fn bin_command(args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_herdr-worktree-cleanup"));
    isolated(&mut cmd).args(args);
    cmd
}

#[test]
fn root_and_nested_default_caches_and_build_artifacts_are_removed() {
    for relative in [
        ".bun-install-cache/demo-package/cache-entry",
        ".turbo/cache-entry",
        "packages/app/.turbo/cache-entry",
        "packages/app/node_modules/demo-package/index.js",
        "packages/app/dist/index.js",
        "dist/bundle.js",
        "packages/app/build/output.js",
        "packages/app/.next/cache/chunk.js",
        "packages/app/.moon/cache/hash.json",
        "packages/app/target/debug/app",
        "services/api/__pycache__/mod.cpython-312.pyc",
        "services/api/.pytest_cache/v/cache/lastfailed",
    ] {
        let repo = Repository::new();
        repo.ignored_file(relative, "*");
        assert_result(
            &repo.invoke(),
            0,
            &format!("removed {}\n", repo.checkout.display()),
        );
        assert!(!repo.checkout.exists(), "expected removal for {relative}");
        repo.branch_survives();
    }
}

#[test]
fn nested_symlink_named_like_disposable_directory_is_protected() {
    let repo = Repository::new();
    let link = repo.ignored_file("packages/app/dist", "dist");
    fs::remove_file(&link).unwrap();
    let external = repo.repository.join("external-dir");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("keep.txt"), "external data").unwrap();
    std::os::unix::fs::symlink(&external, &link).unwrap();

    assert_failed(&repo.invoke(), "failed: protected ignored path ");
    assert_eq!(fs::read_link(&link).unwrap(), external);
    assert_eq!(
        fs::read_to_string(external.join("keep.txt")).unwrap(),
        "external data"
    );
}

#[test]
fn persistent_global_and_per_repo_config_extends_defaults_without_replacing_them() {
    let repo = Repository::new();
    let other_repo = Repository::new();
    let config_dir = repo._root.path().join("plugin-config");
    fs::create_dir(&config_dir).unwrap();
    let real_config = repo._root.path().join("dotfiles-config.json");
    fs::write(
        &real_config,
        json!({
            "extra_disposable_directories": [".local-tool-cache"],
            "repos": {
                repo.repository.to_str().unwrap(): {
                    "extra_disposable_directories": [".monorepo-cache"],
                    "disposable_files": ["certs/dev.pem"]
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    std::os::unix::fs::symlink(&real_config, config_dir.join("config.json")).unwrap();

    repo.ignored_file("node_modules/pkg/index.js", "node_modules/");
    repo.ignored_file(".local-tool-cache/entry", ".local-tool-cache/");
    repo.ignored_file("packages/app/.local-tool-cache/entry", ".local-tool-cache/");
    repo.ignored_file("packages/app/.monorepo-cache/entry", ".monorepo-cache/");
    repo.ignored_file("certs/dev.pem", "certs/");

    let output = command(&repo.event().to_string(), &[])
        .env("HERDR_PLUGIN_CONFIG_DIR", &config_dir)
        .output()
        .unwrap();
    assert_result(
        &output,
        0,
        &format!("removed {}\n", repo.checkout.display()),
    );
    assert!(!repo.checkout.exists());

    let protected_cert = other_repo.ignored_file("certs/dev.pem", "certs/");
    let output = command(&other_repo.event().to_string(), &[])
        .env("HERDR_PLUGIN_CONFIG_DIR", &config_dir)
        .output()
        .unwrap();
    assert_failed(&output, "failed: protected ignored path ");
    assert!(protected_cert.exists());
}

#[test]
fn repository_local_config_file_extends_defaults_and_rejects_symlinks() {
    let repo = Repository::new();
    fs::write(
        repo.repository.join(".herdr-worktree-cleanup.json"),
        json!({
            "extra_disposable_directories": [".custom-cache"],
            "disposable_files": [".env.local"]
        })
        .to_string(),
    )
    .unwrap();
    repo.ignored_file("packages/web/.custom-cache/item", ".custom-cache/");
    repo.ignored_file(".env.local", ".env.local");
    assert_result(
        &repo.invoke(),
        0,
        &format!("removed {}\n", repo.checkout.display()),
    );
    assert!(!repo.checkout.exists());

    let repo = Repository::new();
    let external = repo._root.path().join("external-config.json");
    fs::write(&external, r#"{"extra_disposable_directories":[".custom"]}"#).unwrap();
    std::os::unix::fs::symlink(
        &external,
        repo.repository.join(".herdr-worktree-cleanup.json"),
    )
    .unwrap();
    let cache = repo.ignored_file(".custom/item", ".custom/");
    assert_failed(&repo.invoke(), "failed: invalid repository config");
    assert!(cache.exists());
}

#[test]
fn invalid_persistent_config_fails_closed() {
    for body in [
        "not-json",
        r#"{"unknown_field":[]}"#,
        r#"{"extra_disposable_directories":["../escape"]}"#,
        r#"{"repos":{"relative/path":{}}}"#,
    ] {
        let repo = Repository::new();
        let config_dir = repo._root.path().join("bad-config");
        fs::create_dir_all(&config_dir).unwrap();
        fs::write(config_dir.join("config.json"), body).unwrap();
        let output = command(&repo.event().to_string(), &[])
            .env("HERDR_PLUGIN_CONFIG_DIR", &config_dir)
            .output()
            .unwrap();
        assert_failed(&output, "failed: invalid config");
        assert!(repo.checkout.exists());
    }
}

#[test]
fn empty_disposable_directories_flag_still_protects_all_ignored_files() {
    let repo = Repository::new();
    let config_dir = repo._root.path().join("strict-config");
    fs::create_dir(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.json"),
        r#"{"extra_disposable_directories":[".local"],"disposable_files":[".env"]}"#,
    )
    .unwrap();
    fs::write(repo.repository.join(".env"), "SECRET=same\n").unwrap();
    let env_file = repo.ignored_file(".env", ".env");
    fs::write(&env_file, "SECRET=same\n").unwrap();

    let record = bin_command(&[
        "record-generated",
        "--worktree",
        repo.checkout.to_str().unwrap(),
        ".env",
    ])
    .output()
    .unwrap();
    assert!(record.status.success(), "{record:?}");

    let output = command(
        &repo.event().to_string(),
        &["--disposable-ignored-directories=[]"],
    )
    .env("HERDR_PLUGIN_CONFIG_DIR", &config_dir)
    .output()
    .unwrap();
    assert_failed(&output, "failed: protected ignored path ");
    assert_eq!(fs::read_to_string(env_file).unwrap(), "SECRET=same\n");
}

#[test]
fn env_file_identical_to_primary_checkout_is_disposable_while_unique_or_modified_is_protected() {
    let repo = Repository::new();
    fs::write(repo.repository.join(".env"), "DEMO=1\nTOKEN=abc\n").unwrap();
    fs::create_dir_all(repo.repository.join("packages/app")).unwrap();
    fs::write(repo.repository.join("packages/app/.env"), "APP=1\n").unwrap();

    let root_env = repo.ignored_file(".env", ".env");
    fs::write(&root_env, "DEMO=1\nTOKEN=abc\n").unwrap();
    let nested_env = repo.ignored_file("packages/app/.env", "packages/app/.env");
    fs::write(&nested_env, "APP=1\n").unwrap();

    assert_result(
        &repo.invoke(),
        0,
        &format!("removed {}\n", repo.checkout.display()),
    );
    assert!(!repo.checkout.exists());

    let repo = Repository::new();
    let unique_env = repo.ignored_file(".env", ".env");
    fs::write(&unique_env, "SUPER_SECRET_VALUE=do-not-leak\n").unwrap();
    let output = repo.invoke();
    assert_failed(&output, "failed: protected ignored path \".env\"");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("SUPER_SECRET_VALUE"), "{stdout}");
    assert!(!stdout.contains("do-not-leak"), "{stdout}");
    assert_eq!(
        fs::read_to_string(unique_env).unwrap(),
        "SUPER_SECRET_VALUE=do-not-leak\n"
    );

    let repo = Repository::new();
    fs::write(repo.repository.join(".env"), "DEMO=1\n").unwrap();
    let modified_env = repo.ignored_file(".env", ".env");
    fs::write(&modified_env, "DEMO=1\nWORKTREE_SECRET=xyz\n").unwrap();
    let output = repo.invoke();
    assert_failed(&output, "failed: protected ignored path \".env\"");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("WORKTREE_SECRET"));
    assert!(modified_env.exists());
}

#[test]
fn env_symlink_in_worktree_or_primary_is_never_followed() {
    let repo = Repository::new();
    let primary_env = repo.repository.join(".env");
    fs::write(&primary_env, "DEMO=1\n").unwrap();
    let link = repo.ignored_file(".env", ".env");
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&primary_env, &link).unwrap();
    assert_failed(&repo.invoke(), "failed: protected ignored path \".env\"");
    assert_eq!(fs::read_link(&link).unwrap(), primary_env);

    let repo = Repository::new();
    let external = repo._root.path().join("external.env");
    fs::write(&external, "DEMO=1\n").unwrap();
    std::os::unix::fs::symlink(&external, repo.repository.join(".env")).unwrap();
    let worktree_env = repo.ignored_file(".env", ".env");
    fs::write(&worktree_env, "DEMO=1\n").unwrap();
    assert_failed(&repo.invoke(), "failed: protected ignored path \".env\"");
    assert!(worktree_env.exists());
}

#[test]
fn recorded_generated_files_are_disposable_until_modified() {
    let repo = Repository::new();
    let env_file = repo.ignored_file(".env", ".env");
    fs::write(&env_file, "PORT=4123\nCOMPOSE_PROJECT_NAME=wt-1\n").unwrap();
    let cert_file = repo.ignored_file("certs/dev.pem", "certs/");
    fs::write(&cert_file, "GENERATED-CERT\n").unwrap();

    let record = bin_command(&[
        "record-generated",
        "--worktree",
        repo.checkout.to_str().unwrap(),
        ".env",
        "certs/dev.pem",
    ])
    .output()
    .unwrap();
    assert_result(
        &record,
        0,
        &format!(
            "recorded 2 generated files for {}\n",
            repo.checkout.display()
        ),
    );
    assert_result(
        &repo.invoke(),
        0,
        &format!("removed {}\n", repo.checkout.display()),
    );
    assert!(!repo.checkout.exists());

    let repo = Repository::new();
    let env_file = repo.ignored_file(".env", ".env");
    fs::write(&env_file, "PORT=4123\n").unwrap();
    let record = bin_command(&[
        "record-generated",
        "--worktree",
        repo.checkout.to_str().unwrap(),
        ".env",
    ])
    .output()
    .unwrap();
    assert!(record.status.success(), "{record:?}");

    fs::write(&env_file, "PORT=4123\nUSER_ADDED_SECRET=keep-me\n").unwrap();
    let output = repo.invoke();
    assert_failed(&output, "failed: protected ignored path \".env\"");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("USER_ADDED_SECRET"));
    assert!(!stdout.contains("keep-me"));
    assert!(env_file.exists());
}

#[test]
fn record_generated_rejects_symlinks_primary_checkout_and_corrupt_manifest_fails_closed() {
    let repo = Repository::new();
    let external = repo._root.path().join("outside.env");
    fs::write(&external, "OUTSIDE=1\n").unwrap();
    std::os::unix::fs::symlink(&external, repo.checkout.join(".env")).unwrap();
    let output = bin_command(&[
        "record-generated",
        "--worktree",
        repo.checkout.to_str().unwrap(),
        ".env",
    ])
    .output()
    .unwrap();
    assert_failed(&output, "failed: cannot record generated file");

    fs::write(repo.repository.join(".env"), "PRIMARY=1\n").unwrap();
    let primary_output = bin_command(&[
        "record-generated",
        "--worktree",
        repo.repository.to_str().unwrap(),
        ".env",
    ])
    .output()
    .unwrap();
    assert_failed(&primary_output, "failed: path is not a linked Git worktree");

    let repo = Repository::new();
    let env_file = repo.ignored_file(".env", ".env");
    fs::write(&env_file, "PORT=1\n").unwrap();
    let git_dir = PathBuf::from(git(&repo.checkout, &["rev-parse", "--git-dir"]));
    let git_dir = if git_dir.is_absolute() {
        git_dir
    } else {
        repo.checkout.join(git_dir)
    };
    fs::write(
        git_dir.join("herdr-worktree-cleanup-generated.json"),
        "{corrupt json",
    )
    .unwrap();
    assert_failed(&repo.invoke(), "failed: invalid generated file manifest");
    assert!(env_file.exists());
}

#[test]
fn explicit_disposable_files_option_removes_regular_file_and_protects_symlink() {
    let repo = Repository::new();
    let env_file = repo.ignored_file(".env", ".env");
    fs::write(&env_file, "CUSTOM_ONLY=1\n").unwrap();
    let output = invoke(
        &repo.event().to_string(),
        &["--disposable-ignored-files=[\".env\"]"],
    );
    assert_result(
        &output,
        0,
        &format!("removed {}\n", repo.checkout.display()),
    );
    assert!(!repo.checkout.exists());

    let repo = Repository::new();
    let external = repo._root.path().join("target.env");
    fs::write(&external, "TARGET=1\n").unwrap();
    let link = repo.ignored_file(".env", ".env");
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&external, &link).unwrap();
    let output = invoke(
        &repo.event().to_string(),
        &["--disposable-ignored-files=[\".env\"]"],
    );
    assert_failed(&output, "failed: protected ignored path \".env\"");
    assert_eq!(fs::read_link(&link).unwrap(), external);
}

#[test]
fn multiple_protected_paths_are_grouped_by_directory_and_trigger_herdr_notification() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repository::new();
    fs::create_dir_all(repo.checkout.join("packages/app")).unwrap();
    fs::write(repo.checkout.join("packages/app/index.ts"), "export {};\n").unwrap();
    fs::write(
        repo.checkout.join(".gitignore"),
        ".env\n.local-tool-cache/\ncerts/\ncustom-cache/\n",
    )
    .unwrap();
    git(
        &repo.checkout,
        &["add", ".gitignore", "packages/app/index.ts"],
    );
    git(&repo.checkout, &["commit", "-qm", "monorepo layout"]);

    let env_path = repo.checkout.join(".env");
    fs::write(&env_path, "API_SECRET=top-secret-value\n").unwrap();
    for relative in [
        ".local-tool-cache/a/1",
        ".local-tool-cache/b/2",
        "certs/dev.crt",
        "certs/dev.key",
        "packages/app/custom-cache/sub/x",
    ] {
        let full = repo.checkout.join(relative);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(&full, "data\n").unwrap();
    }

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
    assert_failed(&output, "failed: protected ignored paths: ");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("\".env\""), "{stdout}");
    assert!(
        stdout.contains("\".local-tool-cache/\" (2 files)"),
        "{stdout}"
    );
    assert!(stdout.contains("\"certs/\" (2 files)"), "{stdout}");
    assert!(
        stdout.contains("\"packages/app/custom-cache/\" (1 file)"),
        "{stdout}"
    );
    assert!(!stdout.contains("API_SECRET"), "{stdout}");
    assert!(!stdout.contains("top-secret-value"), "{stdout}");

    let logged = fs::read_to_string(&notify_log).unwrap();
    assert!(logged.contains("[notification]\n[show]\n"), "{logged}");
    assert!(
        logged.contains("Worktree kept: checkout with spaces"),
        "{logged}"
    );
    assert!(logged.contains(".local-tool-cache/"), "{logged}");
    assert!(!logged.contains("API_SECRET"), "{logged}");
    assert!(!logged.contains("top-secret-value"), "{logged}");
    assert!(repo.checkout.exists());
}

#[test]
fn clean_removal_does_not_send_herdr_notification() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repository::new();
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
    assert!(!notify_log.exists());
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
fn sweep_dry_run_and_apply_preserve_open_locked_detached_dirty_and_protected_worktrees() {
    let root = Builder::new().prefix("herdr-sweep-").tempdir().unwrap();
    let repo_dir = root.path().join("repo");
    fs::create_dir(&repo_dir).unwrap();
    git(&repo_dir, &["init", "-q", "-b", "main"]);
    fs::write(
        repo_dir.join(".gitignore"),
        ".bun-install-cache/\nnode_modules/\n.env\nsecret.txt\n",
    )
    .unwrap();
    git(&repo_dir, &["add", ".gitignore"]);
    git(&repo_dir, &["commit", "-qm", "initial"]);
    fs::write(repo_dir.join(".env"), "SAME=1\n").unwrap();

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

    let wt_clean_cache = add_wt("wt-clean-cache");
    fs::create_dir_all(wt_clean_cache.join(".bun-install-cache/a")).unwrap();
    fs::write(wt_clean_cache.join(".bun-install-cache/a/entry"), "cache").unwrap();
    fs::write(wt_clean_cache.join(".env"), "SAME=1\n").unwrap();

    let wt_open = add_wt("wt-open");
    let wt_locked = add_wt("wt-locked");
    git(
        &repo_dir,
        &["worktree", "lock", wt_locked.to_str().unwrap()],
    );

    let wt_detached = add_wt("wt-detached");
    git(&wt_detached, &["checkout", "-q", "--detach"]);

    let wt_dirty = add_wt("wt-dirty");
    fs::write(wt_dirty.join("wip.txt"), "unsaved\n").unwrap();

    let wt_protected = add_wt("wt-protected");
    fs::write(wt_protected.join("secret.txt"), "keep\n").unwrap();

    let canon = |path: &Path| fs::canonicalize(path).unwrap();
    let wt_clean_canon = canon(&wt_clean_cache);
    let wt_open_canon = canon(&wt_open);
    let wt_locked_canon = canon(&wt_locked);
    let wt_detached_canon = canon(&wt_detached);
    let wt_dirty_canon = canon(&wt_dirty);
    let wt_protected_canon = canon(&wt_protected);

    let symlink_repo = worktrees_dir.join("symlink-repo");
    std::os::unix::fs::symlink(&repo_wt_root, &symlink_repo).unwrap();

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
        dry_out.contains(&format!("would remove {}", wt_clean_canon.display())),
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
        dry_out.contains(&format!(
            "skipped {}: checkout HEAD is detached",
            wt_detached_canon.display()
        )),
        "{dry_out}"
    );
    assert!(
        dry_out.contains(&format!(
            "kept {}: worktree has modified or untracked files",
            wt_dirty_canon.display()
        )),
        "{dry_out}"
    );
    assert!(
        dry_out.contains(&format!(
            "kept {}: protected ignored path \"secret.txt\"",
            wt_protected_canon.display()
        )),
        "{dry_out}"
    );
    assert!(
        dry_out.contains("summary (dry-run): 1 would remove, 3 kept, 2 skipped"),
        "{dry_out}"
    );
    assert!(wt_clean_cache.exists());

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
        apply_out.contains(&format!("removed {}", wt_clean_canon.display())),
        "{apply_out}"
    );
    assert!(
        apply_out.contains("summary (apply): 1 removed, 3 kept, 2 skipped, 0 failed"),
        "{apply_out}"
    );

    assert!(!wt_clean_cache.exists());
    assert!(git(&repo_dir, &["branch", "--list", "wt-clean-cache"]).contains("wt-clean-cache"));
    assert!(wt_open.exists());
    assert!(wt_locked.exists());
    assert!(wt_detached.exists());
    assert!(wt_dirty.exists());
    assert!(wt_protected.exists());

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
            .contains("summary (dry-run): 0 would remove, 3 kept, 2 skipped")
    );

    let unknown_flag = bin_command(&["sweep", "--aply"]).output().unwrap();
    assert_failed(&unknown_flag, "failed: unknown sweep option: --aply");
}

#[test]
fn extra_disposable_directories_cli_option_is_additive_and_validates_input() {
    let repo = Repository::new();
    repo.ignored_file("packages/app/node_modules/a.js", "node_modules/");
    repo.ignored_file("packages/app/.local-tool-cache/entry", ".local-tool-cache/");
    let output = invoke(
        &repo.event().to_string(),
        &["--extra-disposable-directories=[\".local-tool-cache\"]"],
    );
    assert_result(
        &output,
        0,
        &format!("removed {}\n", repo.checkout.display()),
    );
    assert!(!repo.checkout.exists());

    let repo = Repository::new();
    let output = invoke(
        &repo.event().to_string(),
        &["--extra-disposable-directories=[\"../escape\"]"],
    );
    assert_failed(&output, "failed: invalid extra disposable directories");
    assert!(repo.checkout.exists());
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
}

#[test]
fn help_and_version_flags_succeed() {
    let help = bin_command(&["--help"]).output().unwrap();
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("herdr-worktree-cleanup sweep"));

    let version = bin_command(&["--version"]).output().unwrap();
    assert_eq!(version.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&version.stdout).starts_with(&format!(
            "herdr-worktree-cleanup {}",
            env!("CARGO_PKG_VERSION")
        ))
    );
}
