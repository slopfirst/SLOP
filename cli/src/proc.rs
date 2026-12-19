//! Child processes of the long pipeline steps: quint, idf.py and the C compiler
//! of `slop replay host`.
//!
//! The command line runs them as plain children, so Ctrl-C reaches them.
//! `slop mcp` calls [`manage`] first. From then on each child gets its own
//! process group, so [`cancel`] can kill it with every grandchild (the node
//! wrapper of quint, ninja under idf.py) when a tool times out, the client
//! cancels it, the client leaves, or the server gets SIGTERM or SIGINT.

use std::env;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};

static MANAGED: AtomicBool = AtomicBool::new(false);
static CANCELLED: AtomicBool = AtomicBool::new(false);
/// Process group ids of the running children. The lock also orders a spawn
/// against [`cancel`], so no child starts after a cancel.
static CHILDREN: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// Held by [`terminate`] from its first signal to its last.
static SETTLING: Mutex<()> = Mutex::new(());

/// Tests that cancel children or start some hold this, because the cancel flag is global.
#[cfg(test)]
pub(crate) static CANCEL_TEST_LOCK: Mutex<()> = Mutex::new(());

const CANCELLED_MESSAGE: &str = "the step was cancelled";

/// Puts later children in their own process group, so [`cancel`] can kill them.
pub fn manage() {
    MANAGED.store(true, Ordering::SeqCst);
}

/// Starts a new step: children may run again.
pub fn begin() {
    let _children = lock();
    CANCELLED.store(false, Ordering::SeqCst);
}

/// Kills every running child with its process group, and refuses new children
/// until the next [`begin`].
pub fn cancel() {
    let children = lock();
    CANCELLED.store(true, Ordering::SeqCst);
    for &pid in children.iter() {
        kill_group(pid);
    }
}

/// Like [`cancel`], but asks first: sends SIGTERM to every process group, waits
/// up to `grace` for the groups to end, then sends SIGKILL to those still there.
/// A [`status`] or [`output`] call that it stops returns only after the SIGKILL
/// step, so the caller never exits while a grandchild still runs.
pub fn terminate(grace: Duration) {
    let _settling = settling();
    let groups: Vec<u32> = {
        let children = lock();
        CANCELLED.store(true, Ordering::SeqCst);
        children.clone()
    };
    for &pid in &groups {
        signal_group(pid, Sig::Term);
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline && groups.iter().any(|&pid| group_alive(pid)) {
        std::thread::sleep(Duration::from_millis(50));
    }
    // A group id stays taken while any process of the group lives, so a group
    // that is still there is ours.
    for &pid in &groups {
        if group_alive(pid) {
            signal_group(pid, Sig::Kill);
        }
    }
}

/// Runs `command` to the end, like [`Command::status`].
pub fn status(command: &mut Command) -> io::Result<ExitStatus> {
    if !MANAGED.load(Ordering::SeqCst) {
        return command.status();
    }
    let mut child = spawn(command)?;
    finish(&mut child)
}

/// Runs `command` to the end and collects its stdout and stderr, like
/// [`Command::output`].
pub fn output(command: &mut Command) -> io::Result<Output> {
    if !MANAGED.load(Ordering::SeqCst) {
        return command.output();
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn(command)?;
    // Read both pipes on other threads, so a full pipe cannot stall the child.
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let status = finish(&mut child)?;
    Ok(Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// Finds the program `bin`. The order is: the value of the variable `var`
/// (`value`), a file `bin` in one of `dirs`, a file `bin` on `path_var`.
pub fn locate(
    bin: &str,
    var: &str,
    value: Option<OsString>,
    dirs: impl IntoIterator<Item = PathBuf>,
    path_var: Option<OsString>,
    hint: &str,
) -> Result<PathBuf> {
    if let Some(value) = value.filter(|v| !v.is_empty()) {
        let program = PathBuf::from(&value);
        if program.components().count() == 1 {
            return Ok(program);
        }
        // A relative path must not depend on the working directory of the child process.
        return program.canonicalize().with_context(|| {
            format!(
                "{var} is set to {}, which does not exist",
                program.display()
            )
        });
    }
    let on_path = || {
        // An empty entry means the working directory, which is not where children run.
        env::split_paths(&path_var?)
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| dir.join(bin))
            .find(|path| path.is_file())
    };
    dirs.into_iter()
        .map(|dir| dir.join(bin))
        .find(|path| path.is_file())
        .or_else(on_path)
        .ok_or_else(|| anyhow!("{bin} not found. {hint}"))
}

/// The error of a [`status`] or [`output`] call that a cancel stopped.
pub fn is_cancelled(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Interrupted && error.to_string() == CANCELLED_MESSAGE
}

/// Describes why `program` did not run to the end. `hint` helps only when the
/// program could not start, not when a cancel killed it.
pub fn run_error(error: &io::Error, program: &Path, hint: &str) -> anyhow::Error {
    if is_cancelled(error) {
        anyhow!(
            "{} was stopped: the step timed out or was cancelled",
            program.display()
        )
    } else {
        anyhow!("cannot run {}: {error}. {hint}", program.display())
    }
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    })
}

fn spawn(command: &mut Command) -> io::Result<Child> {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    let mut children = lock();
    if CANCELLED.load(Ordering::SeqCst) {
        return Err(cancelled());
    }
    let child = command.spawn()?;
    children.push(child.id());
    Ok(child)
}

/// Waits for `child`, then forgets it. The pid leaves the list before the
/// child is reaped: until then its pid, and so its process group id, cannot
/// belong to another process, and [`cancel`] cannot hit a stranger.
fn finish(child: &mut Child) -> io::Result<ExitStatus> {
    wait_unreaped(child);
    lock().retain(|&pid| pid != child.id());
    let status = child.wait();
    // A child that succeeded before the cancel came keeps its success.
    if CANCELLED.load(Ordering::SeqCst) && !status.as_ref().is_ok_and(ExitStatus::success) {
        // Wait until a running [`terminate`] has sent its SIGKILL.
        drop(settling());
        return Err(cancelled());
    }
    status
}

/// Blocks until `child` exits, but leaves it a zombie.
#[cfg(unix)]
fn wait_unreaped(child: &Child) {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) else {
        return;
    };
    loop {
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        ) {
            Err(rustix::io::Errno::INTR) => {}
            // Exited, or the wait failed: child.wait() reports the error.
            _ => return,
        }
    }
}

#[cfg(not(unix))]
fn wait_unreaped(_child: &Child) {}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, CANCELLED_MESSAGE)
}

fn lock() -> std::sync::MutexGuard<'static, Vec<u32>> {
    CHILDREN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Held while [`terminate`] runs.
fn settling() -> std::sync::MutexGuard<'static, ()> {
    SETTLING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn kill_group(pid: u32) {
    signal_group(pid, Sig::Kill);
}

#[derive(Clone, Copy)]
enum Sig {
    Term,
    Kill,
}

#[cfg(unix)]
fn signal_group(pid: u32, sig: Sig) {
    use rustix::process::{Pid, Signal, kill_process_group};
    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return;
    };
    let signal = match sig {
        Sig::Term => Signal::TERM,
        Sig::Kill => Signal::KILL,
    };
    // The group may be gone already. Nothing else to do then.
    let _ = kill_process_group(pid, signal);
}

#[cfg(not(unix))]
fn signal_group(_pid: u32, _sig: Sig) {}

#[cfg(unix)]
fn group_alive(pid: u32) -> bool {
    use rustix::process::{Pid, test_kill_process_group};
    i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .is_some_and(|pid| test_kill_process_group(pid).is_ok())
}

#[cfg(not(unix))]
fn group_alive(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn locates_binary_in_override_dir_then_path() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("local");
        let path_dir = dir.path().join("path");
        fs::create_dir_all(&local).unwrap();
        fs::create_dir_all(&path_dir).unwrap();
        fs::write(local.join("tool"), "").unwrap();
        fs::write(path_dir.join("tool"), "").unwrap();

        let bare = locate("tool", "TOOL", Some("my-tool".into()), [], None, "hint").unwrap();
        assert_eq!(bare, PathBuf::from("my-tool"));

        let missing = locate(
            "tool",
            "TOOL",
            Some(dir.path().join("nope").into_os_string()),
            [],
            None,
            "hint",
        )
        .unwrap_err();
        assert!(format!("{missing:#}").contains("TOOL is set to"));

        let from_local = locate(
            "tool",
            "TOOL",
            None,
            [local.clone()],
            Some(path_dir.clone().into_os_string()),
            "hint",
        )
        .unwrap();
        assert_eq!(from_local, local.join("tool"));

        let from_path = locate(
            "tool",
            "TOOL",
            None,
            [],
            Some(path_dir.clone().into_os_string()),
            "hint",
        )
        .unwrap();
        assert_eq!(from_path, path_dir.join("tool"));

        let absent = locate("tool", "TOOL", None, [], None, "install it").unwrap_err();
        assert!(format!("{absent:#}").contains("tool not found. install it"));
    }

    #[test]
    fn distinguishes_cancelled_errors() {
        let cancel_err = cancelled();
        assert!(is_cancelled(&cancel_err));
        let msg = run_error(&cancel_err, Path::new("quint"), "install quint").to_string();
        assert!(msg.contains("timed out or was cancelled"), "{msg}");
        assert!(!msg.contains("install quint"), "{msg}");

        let not_found = io::Error::new(io::ErrorKind::NotFound, "missing");
        assert!(!is_cancelled(&not_found));
        let msg = run_error(&not_found, Path::new("quint"), "install quint").to_string();
        assert!(msg.contains("install quint"), "{msg}");
    }
}
