use std::{
    env,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_TITLE_CHARS: usize = 120;
const MAX_BODY_CHARS: usize = 400;

pub fn on_failure(checkout_path: Option<&str>, reason: &str) {
    let Some(herdr_bin) = env::var_os("HERDR_BIN_PATH").filter(|value| !value.is_empty()) else {
        return;
    };
    let title = match checkout_path {
        Some(path) => match Path::new(path).file_name().and_then(|name| name.to_str()) {
            Some(name) if !name.is_empty() => {
                truncate(&format!("Worktree cleanup failed: {name}"), MAX_TITLE_CHARS)
            }
            _ => "Worktree cleanup failed".to_owned(),
        },
        None => "Worktree cleanup failed".to_owned(),
    };
    let raw_body = match checkout_path {
        Some(path) => format!("{path}: {reason}"),
        None => reason.to_owned(),
    };
    let body = truncate(&sanitize(&raw_body), MAX_BODY_CHARS);

    let Ok(mut child) = Command::new(herdr_bin)
        .args(["notification", "show", &title, "--body", &body])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

fn sanitize(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut previous_space = false;
    for character in text.chars() {
        let normalized = if character.is_control() {
            ' '
        } else {
            character
        };
        if normalized == ' ' {
            if !previous_space {
                output.push(' ');
                previous_space = true;
            }
        } else {
            output.push(normalized);
            previous_space = false;
        }
    }
    output.trim().to_owned()
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{prefix}...")
}
