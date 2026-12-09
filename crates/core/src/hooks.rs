//! The scripts in a game's file: its hooks, run around updates and as the
//! game starts, its packs' `check` scripts, and the `locate` script that
//! finds the game.
//!
//! Each runs in the game folder with the game file's `shell` (`sh -c` on
//! Linux and PowerShell on Windows, unless the file names another), with
//! stdin closed and these in its environment:
//!
//! - `LZSHADE_GAME`: the game's id
//! - `LZSHADE_GAME_NAME`: its name
//! - `LZSHADE_GAME_DIR`: the folder ReShade is in, next to the game's exe
//! - `LZSHADE_PREFIX`: the game's Wine prefix (not on Windows)
//! - `LZSHADE_HOOK`: which hook is running (hooks only)
//! - `LZSHADE_UPDATED`: for `after_update` and `on_launch`, what this run
//!   changed, comma-separated: `addon`, `pack:<name>`, `repo:<name>`,
//!   `reshade`, `d3dcompiler`, `reshade.ini`

use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::game::GameInstall;
use crate::platform;
use crate::report::Reporter;

/// How long a pack's `check` script or a `locate` script may run. They only
/// look things up, so one that takes longer is stuck; it's stopped rather
/// than left holding up an update, or lingering after every game start.
const QUERY_TIMEOUT: Duration = Duration::from_secs(60);

/// How much of a `check` or `locate` script's output is kept, per stream.
const QUERY_OUTPUT_LIMIT: usize = 1024 * 1024;

/// When a hook runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hook {
    BeforeUpdate,
    AfterUpdate,
    OnLaunch,
    AfterUninstall,
}

impl Hook {
    /// Its key in a game's file.
    pub fn name(self) -> &'static str {
        match self {
            Hook::BeforeUpdate => "before_update",
            Hook::AfterUpdate => "after_update",
            Hook::OnLaunch => "on_launch",
            Hook::AfterUninstall => "after_uninstall",
        }
    }

    fn script(self, install: &GameInstall) -> Option<&str> {
        let hooks = &install.hooks;
        match self {
            Hook::BeforeUpdate => hooks.before_update.as_deref(),
            Hook::AfterUpdate => hooks.after_update.as_deref(),
            Hook::OnLaunch => hooks.on_launch.as_deref(),
            Hook::AfterUninstall => hooks.after_uninstall.as_deref(),
        }
    }
}

/// Whether the game's file has `hook`.
pub fn has(install: &GameInstall, hook: Hook) -> bool {
    hook.script(install).is_some()
}

/// Runs `hook` if the game's file has it, passing each line it prints (to
/// stdout or stderr) to `reporter`. `updated` names what this run changed.
pub fn run(
    install: &GameInstall,
    hook: Hook,
    updated: &[String],
    reporter: &dyn Reporter,
) -> Result<()> {
    let Some(script) = hook.script(install) else {
        return Ok(());
    };
    reporter.step(&format!("Running the {} hook", hook.name()));
    let mut command = game_command(install, &install.shell, script, hook.name())?;
    command
        .env("LZSHADE_HOOK", hook.name())
        .env("LZSHADE_UPDATED", updated.join(","));
    let status = run_reporting(command, reporter)
        .with_context(|| format!("running the {} hook", hook.name()))?;
    if !status.success() {
        bail!(
            "the {} hook in {} failed ({status})",
            hook.name(),
            install.config_file.display()
        );
    }
    Ok(())
}

/// Runs `command`, passing each line it prints to stdout or stderr to
/// `reporter` as it comes, and returns how it exited.
///
/// Each pipe is read on a thread of its own, so a script that fills one
/// can't stall, and lines reach `reporter` on this thread (it needn't be
/// `Send`). Once the script exits, whatever is left is passed on and lzshade
/// moves on, even if something the script started in the background still
/// holds the pipes.
fn run_reporting(mut command: Command, reporter: &dyn Reporter) -> io::Result<ExitStatus> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let (sender, lines) = mpsc::channel::<String>();
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        child
            .stdout
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    ];
    for pipe in pipes.into_iter().flatten() {
        let sender = sender.clone();
        thread::spawn(move || {
            for line in BufReader::new(pipe).split(b'\n') {
                let Ok(line) = line else {
                    break;
                };
                let line = String::from_utf8_lossy(&line);
                if sender.send(line.trim_end_matches('\r').to_owned()).is_err() {
                    break;
                }
            }
        });
    }
    drop(sender);
    loop {
        match lines.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => reporter.output(&line),
            Err(mpsc::RecvTimeoutError::Disconnected) => return child.wait(),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(status) = child.try_wait()? {
                    // Give the readers a moment to pass on the last lines.
                    while let Ok(line) = lines.recv_timeout(Duration::from_millis(100)) {
                        reporter.output(&line);
                    }
                    return Ok(status);
                }
            }
        }
    }
}

/// Runs a pack's `check` script and returns its output, failing with what
/// it printed to stderr if it fails.
/// It runs with the pack's own `shell`, not the game's: the pack's file was
/// written for it. `origin` names the pack's file in messages.
pub fn run_check(
    install: &GameInstall,
    pack: &str,
    script: &str,
    shell_command: &[String],
    origin: &str,
) -> Result<Output> {
    let command = game_command(install, shell_command, script, &format!("check-{pack}"))?;
    let output = output_within(command, QUERY_TIMEOUT)
        .with_context(|| format!("running {pack}'s check script"))?
        .with_context(|| {
            format!(
                "{pack}'s check script in {origin} took over {} seconds, so it was stopped",
                QUERY_TIMEOUT.as_secs()
            )
        })?;
    if !output.status.success() {
        bail!(
            "{pack}'s check script in {origin} failed ({}){}",
            output.status,
            stderr_note(&output)
        );
    }
    Ok(output)
}

/// A script run for the game: in its folder, with stdin closed and the
/// game's details in the environment.
fn game_command(
    install: &GameInstall,
    shell_command: &[String],
    script: &str,
    name: &str,
) -> Result<Command> {
    let mut command = shell(shell_command, script, name)?;
    command
        .env("LZSHADE_GAME", &install.id)
        .env("LZSHADE_GAME_NAME", &install.name)
        .env("LZSHADE_GAME_DIR", &install.game_dir)
        .stdin(Stdio::null());
    if let Some(prefix) = &install.prefix {
        command.env("LZSHADE_PREFIX", prefix);
    }
    if install.game_dir.is_dir() {
        command.current_dir(&install.game_dir);
    }
    Ok(command)
}

/// `: <what the script printed to stderr>`, if anything.
fn stderr_note(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let why = stderr.trim();
    if why.is_empty() {
        String::new()
    } else {
        format!(": {why}")
    }
}

/// Runs a `locate` script and returns its output, failing with what it
/// printed to stderr if it fails. When `single` is false (one entry in a
/// multi-step `locate:` list), a plain `exit 1` with a message on stderr
/// surfaces just that message so the combined list stays readable.
pub fn run_locate(
    script: &str,
    shell_command: &[String],
    file: &Path,
    single: bool,
) -> Result<Output> {
    let mut command = shell(shell_command, script, "locate")?;
    command.stdin(Stdio::null());
    let output = output_within(command, QUERY_TIMEOUT)
        .context("running the locate script")?
        .with_context(|| {
            format!(
                "the locate script in {} took over {} seconds, so it was stopped",
                file.display(),
                QUERY_TIMEOUT.as_secs()
            )
        })?;
    if !output.status.success() {
        if single {
            bail!(
                "the locate script in {} failed ({}){}",
                file.display(),
                output.status,
                stderr_note(&output)
            );
        }
        let why = String::from_utf8_lossy(&output.stderr);
        let why = why.trim();
        if output.status.code() == Some(1) && !why.is_empty() {
            bail!("{why}");
        }
        bail!(
            "locate script failed ({}){}",
            output.status,
            stderr_note(&output)
        );
    }
    Ok(output)
}

/// Runs `command` and collects what it prints, like [`Command::output`], but
/// gives up after `limit`: the script and whatever it started are killed
/// and `None` returned. Once the script exits, lzshade keeps what it printed
/// without waiting for anything it left running in the background that
/// still holds its output, and only the first [`QUERY_OUTPUT_LIMIT`] bytes
/// of each stream are kept.
fn output_within(mut command: Command, limit: Duration) -> io::Result<Option<Output>> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let (mut child, tree) = platform::ScriptTree::spawn(&mut command)?;
    let stdout = Collected::start(
        child
            .stdout
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    );
    let stderr = Collected::start(
        child
            .stderr
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    );

    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            tree.kill(&mut child);
            let _ = child.wait();
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(10));
    };
    Ok(Some(Output {
        status,
        stdout: stdout.finish(),
        stderr: stderr.finish(),
    }))
}

/// What a pipe has delivered so far, read on a thread of its own.
struct Collected {
    bytes: Arc<Mutex<Vec<u8>>>,
    /// Closes when the pipe reaches its end.
    done: mpsc::Receiver<()>,
}

impl Collected {
    fn start(pipe: Option<Box<dyn Read + Send>>) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let (finished, done) = mpsc::channel();
        if let Some(mut pipe) = pipe {
            let bytes = Arc::clone(&bytes);
            thread::spawn(move || {
                let mut chunk = [0; 8192];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            let mut bytes = bytes.lock().unwrap_or_else(PoisonError::into_inner);
                            let room = QUERY_OUTPUT_LIMIT.saturating_sub(bytes.len());
                            // Past the limit it keeps reading, so the script
                            // never blocks on a full pipe.
                            bytes.extend_from_slice(&chunk[..n.min(room)]);
                        }
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                drop(finished);
            });
        }
        Self { bytes, done }
    }

    /// Everything read, after giving the pipe a moment to finish.
    fn finish(self) -> Vec<u8> {
        let _ = self.done.recv_timeout(Duration::from_secs(1));
        std::mem::take(&mut *self.bytes.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// `script` run by `shell_command`, as the last argument. With the usual
/// `sh -c`, `$0` names the script in the shell's own error messages.
fn shell(shell_command: &[String], script: &str, name: &str) -> Result<Command> {
    let Some((program, args)) = shell_command.split_first() else {
        bail!("no shell to run the {name} script with");
    };
    let mut command = Command::new(program);
    command.args(args).arg(script);
    if shell_command == ["sh", "-c"] {
        command.arg(format!("lzshade-{name}"));
    }
    Ok(command)
}

// The test scripts are shell.
#[cfg(all(test, unix))]
mod tests {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::time::Instant;

    use super::*;
    use crate::game::Source;
    use crate::games::Hooks;
    use crate::platform;

    #[derive(Default)]
    struct Collect(RefCell<Vec<String>>);

    impl Reporter for Collect {
        fn step(&self, _message: &str) {}
        fn output(&self, line: &str) {
            self.0.borrow_mut().push(line.to_owned());
        }
    }

    fn install(after_update: &str) -> GameInstall {
        GameInstall {
            id: "test".into(),
            name: "Test".into(),
            source: Source::Manual,
            game_dir: PathBuf::from("/nonexistent"),
            exe_name: "test.exe".into(),
            api: None,
            bits: None,
            prefix: None,
            config_file: PathBuf::from("test.yaml"),
            d3dcompiler: false,
            packs: Vec::new(),
            pack_errors: Vec::new(),
            repos: Vec::new(),
            reshade_ini: Vec::new(),
            hooks: Hooks {
                after_update: Some(after_update.into()),
                ..Hooks::default()
            },
            shell: platform::SHELL
                .iter()
                .map(|arg| (*arg).to_owned())
                .collect(),
        }
    }

    #[test]
    fn passes_on_both_streams_and_doesnt_wait_for_background_work() {
        let collect = Collect::default();
        let started = Instant::now();
        run(
            &install("echo out; echo err >&2; echo \"$LZSHADE_UPDATED\"; sleep 30 &"),
            Hook::AfterUpdate,
            &["pack:p".into()],
            &collect,
        )
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "waited for the background sleep"
        );
        let mut lines = collect.0.into_inner();
        lines.sort();
        assert_eq!(lines, ["err", "out", "pack:p"]);

        let err = run(
            &install("exit 3"),
            Hook::AfterUpdate,
            &[],
            &Collect::default(),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("after_update"), "{err:#}");
    }

    #[test]
    fn stops_a_stuck_script() {
        let mut command = Command::new("sh");
        command.args(["-c", "echo started; sleep 30"]);
        let started = Instant::now();
        let output = output_within(command, Duration::from_millis(300)).unwrap();
        assert!(output.is_none());
        assert!(started.elapsed() < Duration::from_secs(10));

        let mut command = Command::new("sh");
        command.args(["-c", "echo out; echo err >&2; exit 2"]);
        let output = output_within(command, Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert_eq!(output.stdout, b"out\n");
        assert_eq!(output.stderr, b"err\n");
        assert_eq!(output.status.code(), Some(2));
    }

    #[test]
    fn keeps_output_when_something_in_the_background_holds_the_pipe() {
        let mut command = Command::new("sh");
        command.args(["-c", "echo version=1; sleep 5 &"]);
        let started = Instant::now();
        let output = output_within(command, Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert_eq!(output.stdout, b"version=1\n");
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn a_stopped_script_takes_what_it_started_with_it() {
        let marker =
            std::env::temp_dir().join(format!("lzshade-test-orphan-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let mut command = Command::new("sh");
        command.args([
            "-c",
            &format!("(sleep 1; touch '{}') & sleep 30", marker.display()),
        ]);
        assert!(
            output_within(command, Duration::from_millis(300))
                .unwrap()
                .is_none()
        );
        thread::sleep(Duration::from_millis(1500));
        assert!(!marker.exists(), "the background job outlived the timeout");
    }
}
