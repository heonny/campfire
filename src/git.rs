//! `git pull` in a server's working directory, run off the UI thread and
//! reported back as a one-line summary for the notification banner.

use crate::model::ServerConfig;
use crate::process::command::shell_invocation;
use crate::process::kill_tree::{self, Signal};
use command_group::CommandGroup;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

/// How long a pull may run before its process group is killed. Bounds the
/// waits nothing else stops: a stalled network, or an ssh passphrase/host-key
/// prompt on the terminal `cargo run` was started from (ssh reads `/dev/tty`,
/// which neither the null stdin nor `GIT_TERMINAL_PROMPT` reaches).
const PULL_TIMEOUT: Duration = Duration::from_secs(60);

/// What a finished pull reports: a summary line, or why it failed.
pub struct PullResult {
    pub server_id: String,
    pub outcome: Result<String, String>,
}

/// Run `git pull --ff-only` in `server.cwd` on a background thread, send the
/// result on `tx`, then call `wake` so the UI repaints to show it.
///
/// Runs through the server's shell (`shell_invocation`), so `git` resolves on
/// the same PATH as the server's own command. `--ff-only` fails instead of
/// creating a merge commit or leaving conflicts in the tree.
/// `GIT_TERMINAL_PROMPT=0` makes git fail at once rather than wait on a
/// username/password prompt no one can see; credential helpers still run.
/// `LC_ALL=C` keeps git's messages in English, which `summarize` matches on.
pub fn spawn_pull<W>(server: &ServerConfig, tx: Sender<PullResult>, wake: W)
where
    W: Fn() + Send + 'static,
{
    let (program, args) = shell_invocation("git pull --ff-only", server.shell.as_deref());
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(&server.cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let server_id = server.id.clone();
    let cwd_exists = server.cwd.is_dir();
    thread::spawn(move || {
        let outcome = if cwd_exists {
            run_with_timeout(cmd, PULL_TIMEOUT)
        } else {
            Err("Working directory not found.".to_string())
        };
        let _ = tx.send(PullResult { server_id, outcome });
        wake();
    });
}

/// Spawn `cmd` as a process group and summarize its output, killing the whole
/// group (shell, git, ssh) if it outlives `timeout`.
fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Result<String, String> {
    let child = cmd
        .group_spawn()
        .map_err(|err| format!("Could not run git: {err}"))?;
    let pid = child.id();
    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = done_tx.send(child.wait_with_output());
    });
    match done_rx.recv_timeout(timeout) {
        Ok(Ok(out)) => summarize(
            out.status.success(),
            &String::from_utf8_lossy(&out.stdout),
            &String::from_utf8_lossy(&out.stderr),
        ),
        Ok(Err(err)) => Err(format!("Could not run git: {err}")),
        Err(_) => {
            kill_tree::tree_kill(pid, Signal::Kill);
            Err(format!(
                "Timed out after {}s and was stopped.",
                timeout.as_secs()
            ))
        }
    }
}

/// stderr fragments git and ssh print when a pull needs credentials it was
/// not given (no helper, no key, or the terminal prompt disabled above).
const AUTH_MARKERS: &[&str] = &[
    "terminal prompts disabled",
    "could not read username",
    "could not read password",
    "authentication failed",
    "invalid username or password",
    "permission denied (publickey",
];

const AUTH_HINT: &str = "Authentication required. Set up a credential helper or an SSH key for this repository, then try again.";

/// Reduce git's output to one line. On success: "Already up to date." or the
/// diffstat total (`N files changed, …`), which `create mode` lines can
/// follow. On failure: an auth hint, git's `fatal:` / `error:` message, or —
/// for the few failures without that prefix — its non-hint lines joined.
fn summarize(success: bool, stdout: &str, stderr: &str) -> Result<String, String> {
    if success {
        let summary = stdout
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| l.starts_with("Already up to date") || is_diffstat_total(l))
            .unwrap_or("Done.");
        return Ok(summary.to_string());
    }
    let lower = stderr.to_lowercase();
    if AUTH_MARKERS.iter().any(|m| lower.contains(m)) {
        return Err(AUTH_HINT.to_string());
    }
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if let Some(reason) = lines
        .iter()
        .find_map(|l| l.strip_prefix("fatal: ").or(l.strip_prefix("error: ")))
    {
        return Err(reason.to_string());
    }
    let reason: Vec<&str> = lines
        .into_iter()
        .filter(|l| !l.starts_with("hint:"))
        .collect();
    if reason.is_empty() {
        return Err("git pull failed.".to_string());
    }
    Err(reason.join(" "))
}

/// `1 file changed, …` / `3 files changed, …`: the diffstat's total line.
/// Matched from its start, so a `create mode … changed.md` line never is.
fn is_diffstat_total(line: &str) -> bool {
    line.split_once(' ').is_some_and(|(count, rest)| {
        count.parse::<u32>().is_ok()
            && (rest.starts_with("file changed") || rest.starts_with("files changed"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn success_reports_diffstat_total() {
        let out = "Updating 1a2b..3c4d\nFast-forward\n notes changed.md | 1 +\n 1 file changed, 1 insertion(+)\n create mode 100644 notes changed.md\n";
        assert_eq!(
            summarize(true, out, ""),
            Ok("1 file changed, 1 insertion(+)".to_string())
        );
        assert_eq!(
            summarize(true, "Already up to date.\n", ""),
            Ok("Already up to date.".to_string())
        );
    }

    #[test]
    fn missing_credentials_map_to_auth_hint() {
        let https =
            "fatal: could not read Username for 'https://example.com': terminal prompts disabled\n";
        let ssh = "git@example.com: Permission denied (publickey).\nfatal: Could not read from remote repository.\n";
        assert_eq!(summarize(false, "", https), Err(AUTH_HINT.to_string()));
        assert_eq!(summarize(false, "", ssh), Err(AUTH_HINT.to_string()));
    }

    #[test]
    fn other_failures_report_git_message() {
        let diverged = "hint: Diverging branches can't be fast-forwarded.\nfatal: Not possible to fast-forward, aborting.\n";
        assert_eq!(
            summarize(false, "", diverged),
            Err("Not possible to fast-forward, aborting.".to_string())
        );
        let no_ref = "Your configuration specifies to merge with the ref 'refs/heads/main'\nfrom the remote, but no such ref was fetched.\n";
        assert_eq!(
            summarize(false, "", no_ref),
            Err("Your configuration specifies to merge with the ref 'refs/heads/main' from the remote, but no such ref was fetched.".to_string())
        );
    }

    #[cfg(unix)]
    #[test]
    fn hung_run_is_killed_at_timeout() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let started = std::time::Instant::now();
        let outcome = run_with_timeout(cmd, Duration::from_millis(200));
        assert!(outcome.is_err_and(|e| e.starts_with("Timed out")));
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
