//! Process-tree runner used by managed Python tooling, euddraft and the game clients.
//!
//! Windows children are created suspended, assigned to a non-breakaway Job Object
//! configured with kill-on-close, and resumed only after stdout/stderr drainers are
//! active. This closes the spawn/assignment race and guarantees timeout/cancellation
//! terminates descendants as one unit. Unix children lead a new process group that
//! is signalled as one unit on timeout, cancellation, and root exit.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// How long the output pipes may stay open once the process tree is gone.
/// Every descendant was killed with the tree, so a pipe still open after this
/// is held by an unrelated process that duplicated its write end (2026-12-10:
/// a StarCraft multi-instance launcher scanning every process's handles held
/// euddraft's pipes, and `build_run` waited forever). The output read so far
/// is kept; the read is abandoned.
const DRAIN_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default)]
pub struct ProcessCancellation(Arc<AtomicBool>);

impl ProcessCancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessEnd {
    Exited(u32),
    TimedOut,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutput {
    pub end: ProcessEnd,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl ProcessOutput {
    pub fn success(&self) -> bool {
        self.end == ProcessEnd::Exited(0)
    }

    pub fn exit_code(&self) -> Option<u32> {
        match self.end {
            ProcessEnd::Exited(code) => Some(code),
            ProcessEnd::TimedOut | ProcessEnd::Cancelled => None,
        }
    }

    pub fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Run a command with bounded lifetime and concurrent output capture.
///
/// On Windows the child and every descendant are held by one kill-on-close Job
/// Object. A cancellation already set before the call prevents spawning.
pub fn run_process_tree(
    mut command: Command,
    timeout: Duration,
    cancellation: Option<&ProcessCancellation>,
) -> Result<ProcessOutput, String> {
    if cancellation.is_some_and(ProcessCancellation::is_cancelled) {
        return Ok(ProcessOutput {
            end: ProcessEnd::Cancelled,
            stdout: Vec::new(),
            stderr: Vec::new(),
        });
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    platform::configure_suspended(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| crate::tr!("project.process_start_failed", error = error))?;

    let guard = match platform::ProcessTreeGuard::attach(&child) {
        Ok(guard) => guard,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    };

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| crate::tr!("project.process_stdout_pipe"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| crate::tr!("project.process_stderr_pipe"))?;
    let stdout_drain = Drain::spawn(platform::pipe_file(stdout));
    let stderr_drain = Drain::spawn(platform::pipe_file(stderr));

    if let Err(error) = guard.resume() {
        guard.terminate(1);
        let _ = child.wait();
        let deadline = Instant::now() + DRAIN_GRACE;
        let _ = stdout_drain.finish(deadline);
        let _ = stderr_drain.finish(deadline);
        return Err(error);
    }

    let started = Instant::now();
    let end = loop {
        if cancellation.is_some_and(ProcessCancellation::is_cancelled) {
            guard.terminate(1);
            let _ = child.wait();
            break ProcessEnd::Cancelled;
        }
        if started.elapsed() >= timeout {
            guard.terminate(1);
            let _ = child.wait();
            break ProcessEnd::TimedOut;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let raw = platform::raw_exit_code(&child, status)?;
                break ProcessEnd::Exited(raw);
            }
            Ok(None) => thread::sleep(PROCESS_POLL_INTERVAL),
            Err(error) => {
                guard.terminate(1);
                let _ = child.wait();
                return Err(crate::tr!("project.process_status_failed", error = error));
            }
        }
    };

    if matches!(end, ProcessEnd::Exited(_)) {
        guard.terminate(1);
    }
    drop(guard);
    let deadline = Instant::now() + DRAIN_GRACE;
    let (stdout, stdout_held) = stdout_drain.finish(deadline)?;
    let (stderr, stderr_held) = stderr_drain.finish(deadline)?;
    let mut stderr = stderr;
    if stdout_held || stderr_held {
        if !stderr.is_empty() && !stderr.ends_with(b"\n") {
            stderr.push(b'\n');
        }
        stderr.extend_from_slice(crate::tr!("project.process_pipe_held_open").as_bytes());
        stderr.push(b'\n');
    }
    Ok(ProcessOutput {
        end,
        stdout,
        stderr,
    })
}

/// A running process tree started by [`spawn_process_tree`]. Dropping it ends the tree.
pub struct ProcessTree {
    guard: platform::ProcessTreeGuard,
    exit: tokio::sync::watch::Receiver<Option<u32>>,
}

impl ProcessTree {
    /// The exit code of the root process, or `None` while it runs.
    pub fn exit_code(&self) -> Option<u32> {
        *self.exit.borrow()
    }

    /// Waits for the root process to end and returns its exit code.
    pub async fn wait(&self) -> u32 {
        let mut exit = self.exit.clone();
        let code = exit.wait_for(Option::is_some).await;
        code.ok().and_then(|code| *code).unwrap_or(1)
    }

    /// Ends every process of the tree.
    pub fn kill(&self) {
        self.guard.terminate(1);
    }
}

/// Starts a command that keeps running and passes each line of its stdout and stderr to
/// `on_line`, called from two threads. The output is read until the pipes close.
///
/// On Windows the child and every descendant are held by one kill-on-close Job
/// Object.
pub fn spawn_process_tree(
    mut command: Command,
    on_line: impl Fn(&str) + Send + Sync + 'static,
) -> Result<ProcessTree, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    platform::configure_suspended(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| crate::tr!("project.process_start_failed", error = error))?;
    let guard = platform::ProcessTreeGuard::attach(&child).inspect_err(|_| {
        let _ = child.kill();
        let _ = child.wait();
    })?;
    let on_line: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(on_line);
    if let Some(stdout) = child.stdout.take() {
        read_lines(platform::pipe_file(stdout), Arc::clone(&on_line));
    }
    if let Some(stderr) = child.stderr.take() {
        read_lines(platform::pipe_file(stderr), on_line);
    }
    if let Err(error) = guard.resume() {
        guard.terminate(1);
        let _ = child.wait();
        return Err(error);
    }
    let (sender, exit) = tokio::sync::watch::channel(None);
    thread::spawn(move || {
        let code = child
            .wait()
            .map_err(|error| error.to_string())
            .and_then(|status| platform::raw_exit_code(&child, status))
            .unwrap_or(1);
        let _ = sender.send(Some(code));
    });
    Ok(ProcessTree { guard, exit })
}

fn read_lines(pipe: File, on_line: Arc<dyn Fn(&str) + Send + Sync>) {
    thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut line = Vec::new();
        while matches!(reader.read_until(b'\n', &mut line), Ok(read) if read > 0) {
            on_line(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']));
            line.clear();
        }
    });
}

/// One output pipe read on its own thread into a shared buffer, so the bytes
/// read so far survive a read that never ends.
struct Drain {
    pipe: Arc<File>,
    bytes: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<Result<(), String>>,
    thread: thread::JoinHandle<()>,
}

impl Drain {
    fn spawn(pipe: File) -> Self {
        let pipe = Arc::new(pipe);
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let (sender, done) = mpsc::channel();
        let reader = Arc::clone(&pipe);
        let sink = Arc::clone(&bytes);
        let thread = thread::spawn(move || {
            let mut chunk = vec![0_u8; 64 * 1024];
            let result = loop {
                match (&*reader).read(&mut chunk) {
                    Ok(0) => break Ok(()),
                    Ok(read) => sink
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .extend_from_slice(&chunk[..read]),
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    // Windows reports the write end closing as a broken pipe.
                    Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => break Ok(()),
                    Err(error) => {
                        break Err(crate::tr!("project.process_pipe_read", error = error))
                    }
                }
            };
            let _ = sender.send(result);
        });
        Self {
            pipe,
            bytes,
            done,
            thread,
        }
    }

    /// The output and whether the pipe was still open at `deadline`. An open
    /// pipe has its pending read cancelled (Windows) and is abandoned; its
    /// thread ends with the cancelled read, or on Unix when the holder closes.
    fn finish(self, deadline: Instant) -> Result<(Vec<u8>, bool), String> {
        let wait = deadline.saturating_duration_since(Instant::now());
        let held = match self.done.recv_timeout(wait) {
            Ok(result) => {
                result?;
                false
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                platform::cancel_pending_read(&self.pipe);
                true
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(crate::tr!("project.process_pipe_thread"));
            }
        };
        if !held {
            let _ = self.thread.join();
        }
        let bytes = std::mem::take(
            &mut *self
                .bytes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        Ok((bytes, held))
    }
}

#[cfg(windows)]
mod platform {
    use std::fs::File;
    use std::mem::size_of;
    use std::os::windows::io::{AsRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, ExitStatus};

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::IO::CancelIoEx;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenThread, ResumeThread, CREATE_NO_WINDOW, CREATE_SUSPENDED,
        THREAD_SUSPEND_RESUME,
    };

    pub(super) fn configure_suspended(command: &mut Command) {
        command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    }

    pub(super) fn pipe_file(pipe: impl Into<OwnedHandle>) -> File {
        File::from(pipe.into())
    }

    /// Ends a read still waiting on `pipe`, whichever thread issued it.
    pub(super) fn cancel_pending_read(pipe: &File) {
        unsafe {
            CancelIoEx(pipe.as_raw_handle() as HANDLE, std::ptr::null());
        }
    }

    pub(super) struct ProcessTreeGuard {
        job: HANDLE,
        primary_thread: HANDLE,
    }

    // SAFETY: both handles belong to the process, not to a thread, and the calls made with them
    // may come from any thread.
    unsafe impl Send for ProcessTreeGuard {}
    unsafe impl Sync for ProcessTreeGuard {}

    impl ProcessTreeGuard {
        pub(super) fn attach(child: &Child) -> Result<Self, String> {
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if job.is_null() {
                return Err(last_error("Windows Job Object를 만들지 못했습니다"));
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = unsafe {
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    std::ptr::addr_of!(info).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if configured == 0 {
                unsafe { CloseHandle(job) };
                return Err(last_error("Windows Job Object 제한을 설정하지 못했습니다"));
            }
            let assigned =
                unsafe { AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) };
            if assigned == 0 {
                unsafe { CloseHandle(job) };
                return Err(last_error(
                    "프로세스를 Windows Job Object에 넣지 못했습니다",
                ));
            }
            let primary_thread = match suspended_thread(child.id()) {
                Ok(thread) => thread,
                Err(error) => {
                    unsafe {
                        TerminateJobObject(job, 1);
                        CloseHandle(job);
                    }
                    return Err(error);
                }
            };
            Ok(Self {
                job,
                primary_thread,
            })
        }

        pub(super) fn resume(&self) -> Result<(), String> {
            let previous = unsafe { ResumeThread(self.primary_thread) };
            if previous == u32::MAX {
                return Err(last_error("일시 중단된 프로세스를 재개하지 못했습니다"));
            }
            Ok(())
        }

        pub(super) fn terminate(&self, code: u32) {
            unsafe {
                TerminateJobObject(self.job, code);
            }
        }
    }

    impl Drop for ProcessTreeGuard {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.primary_thread);
                CloseHandle(self.job);
            }
        }
    }

    pub(super) fn raw_exit_code(child: &Child, _status: ExitStatus) -> Result<u32, String> {
        let mut code = 0_u32;
        let ok = unsafe { GetExitCodeProcess(child.as_raw_handle() as HANDLE, &mut code) };
        if ok == 0 {
            return Err(last_error("프로세스 종료 코드를 읽지 못했습니다"));
        }
        Ok(code)
    }

    fn suspended_thread(process_id: u32) -> Result<HANDLE, String> {
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(last_error("프로세스 스레드 목록을 열지 못했습니다"));
        }
        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut found = None;
        let mut has_entry = unsafe { Thread32First(snapshot, &mut entry) } != 0;
        while has_entry {
            if entry.th32OwnerProcessID == process_id {
                let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                if !thread.is_null() {
                    found = Some(thread);
                    break;
                }
            }
            has_entry = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
        }
        unsafe { CloseHandle(snapshot) };
        found.ok_or_else(|| crate::tr!("project.process_primary_thread"))
    }

    fn last_error(action: &str) -> String {
        format!("{action}: {}", std::io::Error::last_os_error())
    }
}

#[cfg(unix)]
mod platform {
    use std::fs::File;
    use std::os::fd::OwnedFd;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Child, Command, ExitStatus};

    /// Unix has no Job Object; the child leads a fresh process group instead so
    /// timeout, cancellation, and root exit can signal every descendant that did
    /// not deliberately leave the group (`setsid`/`setpgid`).
    pub(super) fn configure_suspended(command: &mut Command) {
        command.process_group(0);
    }

    pub(super) fn pipe_file(pipe: impl Into<OwnedFd>) -> File {
        File::from(pipe.into())
    }

    /// A blocked `read(2)` cannot be interrupted from another thread; the
    /// abandoned reader ends when the holder closes its end.
    pub(super) fn cancel_pending_read(_pipe: &File) {}

    pub(super) struct ProcessTreeGuard {
        group: libc::pid_t,
    }

    impl ProcessTreeGuard {
        pub(super) fn attach(child: &Child) -> Result<Self, String> {
            let group = libc::pid_t::try_from(child.id())
                .map_err(|_| crate::tr!("project.process_group_id"))?;
            Ok(Self { group })
        }

        pub(super) fn resume(&self) -> Result<(), String> {
            Ok(())
        }

        pub(super) fn terminate(&self, _code: u32) {
            // ESRCH (group already empty) is the expected success case after exit.
            unsafe { libc::killpg(self.group, libc::SIGKILL) };
        }
    }

    /// Mirror the Job Object's kill-on-close: an early return never leaks the group.
    impl Drop for ProcessTreeGuard {
        fn drop(&mut self) {
            self.terminate(1);
        }
    }

    /// Signal deaths map to the shell convention `128 + signal`.
    pub(super) fn raw_exit_code(_child: &Child, status: ExitStatus) -> Result<u32, String> {
        status
            .code()
            .map(|code| code as u32)
            .or_else(|| status.signal().map(|signal| 128 + signal as u32))
            .ok_or_else(|| crate::tr!("project.process_exit_code"))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn command(script: &str) -> Command {
        let mut command = Command::new("cmd.exe");
        command.args(["/D", "/S", "/C", script]);
        command
    }

    #[test]
    fn a_running_tree_reports_its_lines_and_its_exit() {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        let tree = spawn_process_tree(command("echo one& echo two 1>&2& exit /B 7"), move |line| {
            sink.lock().unwrap().push(line.trim_end().to_string());
        })
        .unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        assert_eq!(runtime.block_on(tree.wait()), 7);
        let deadline = Instant::now() + Duration::from_secs(5);
        while lines.lock().unwrap().len() < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let mut lines = lines.lock().unwrap().clone();
        lines.sort();
        assert_eq!(lines, ["one", "two"]);
    }

    #[test]
    fn a_running_tree_ends_when_it_is_dropped() {
        let tree = spawn_process_tree(command("ping -n 30 127.0.0.1 >nul"), |_| {}).unwrap();
        assert_eq!(tree.exit_code(), None);
        let mut exit = tree.exit.clone();
        drop(tree);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), exit.wait_for(Option::is_some))
                .await
                .expect("the tree ends")
                .unwrap();
        });
    }

    #[test]
    fn drains_large_stdout_and_stderr_without_deadlock() {
        let output = run_process_tree(
            command("for /L %i in (1,1,12000) do @echo stdout-%i & @echo stderr-%i 1>&2"),
            Duration::from_secs(20),
            None,
        )
        .unwrap();
        assert_eq!(output.end, ProcessEnd::Exited(0));
        assert!(output.stdout.len() > 64 * 1024);
        assert!(output.stderr.len() > 64 * 1024);
    }

    #[test]
    fn preserves_unsigned_ntstatus_exit_code() {
        let output =
            run_process_tree(command("exit /B -1073741819"), Duration::from_secs(5), None).unwrap();
        assert_eq!(output.end, ProcessEnd::Exited(0xC000_0005));
    }

    #[test]
    fn timeout_kills_grandchild_before_it_can_write() {
        let marker = std::env::temp_dir().join(format!(
            "eud-agent-process-tree-{}.txt",
            uuid::Uuid::new_v4().simple()
        ));
        let marker_text = marker.to_string_lossy().replace('"', "");
        let script = format!(
            "start \"\" /B cmd.exe /D /S /C \"ping -n 4 127.0.0.1 >nul & echo leaked>\\\"{marker_text}\\\"\" & ping -n 30 127.0.0.1 >nul"
        );
        let output = run_process_tree(command(&script), Duration::from_millis(250), None).unwrap();
        assert_eq!(output.end, ProcessEnd::TimedOut);
        thread::sleep(Duration::from_secs(4));
        assert!(!PathBuf::from(&marker).exists());
        fs::remove_file(marker).ok();
    }

    #[test]
    fn root_exit_terminates_pipe_inheriting_grandchild() {
        let marker = std::env::temp_dir().join(format!(
            "eud-agent-process-tree-root-exit-{}.txt",
            uuid::Uuid::new_v4().simple()
        ));
        let grandchild = marker.with_extension("ps1");
        fs::write(
            &grandchild,
            format!(
                "Start-Sleep -Seconds 4\nSet-Content -LiteralPath '{}' -Value leaked\n",
                marker.to_string_lossy().replace('\'', "''")
            ),
        )
        .unwrap();
        let script = format!(
            "Start-Process powershell.exe -ArgumentList '-NoProfile','-File','{}' -NoNewWindow",
            grandchild.to_string_lossy().replace('\'', "''")
        );
        let mut root = Command::new("powershell.exe");
        root.args(["-NoProfile", "-Command", &script]);
        let started = Instant::now();
        let output = run_process_tree(root, Duration::from_secs(10), None).unwrap();
        assert_eq!(output.end, ProcessEnd::Exited(0));
        assert!(started.elapsed() < Duration::from_secs(3));
        thread::sleep(Duration::from_secs(5));
        assert!(!marker.exists());
        fs::remove_file(marker).ok();
        fs::remove_file(grandchild).ok();
    }

    #[test]
    fn cancellation_terminates_process_tree() {
        let cancellation = ProcessCancellation::default();
        let trigger = cancellation.clone();
        let cancel_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            trigger.cancel();
        });
        let output = run_process_tree(
            command("ping -n 30 127.0.0.1 >nul"),
            Duration::from_secs(10),
            Some(&cancellation),
        )
        .unwrap();
        cancel_thread.join().unwrap();
        assert_eq!(output.end, ProcessEnd::Cancelled);
    }

    #[test]
    fn pipe_held_open_by_another_process_ends_the_drain_with_its_output() {
        // The holder stands in for an unrelated process that duplicated the
        // write end of the pipe: it wrote some output and keeps it open.
        let mut holder = Command::new("powershell.exe");
        holder
            .args([
                "-NoProfile",
                "-Command",
                "[Console]::Out.Write('early-output'); [Console]::Out.Flush(); Start-Sleep -Seconds 30",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = holder.spawn().unwrap();
        let drain = Drain::spawn(platform::pipe_file(child.stdout.take().unwrap()));
        let waiting = Instant::now();
        while drain.bytes.lock().unwrap().is_empty() && waiting.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(50));
        }

        let started = Instant::now();
        let (bytes, held) = drain
            .finish(Instant::now() + Duration::from_millis(300))
            .unwrap();
        let elapsed = started.elapsed();
        let _ = child.kill();
        let _ = child.wait();

        assert!(held);
        assert!(elapsed < Duration::from_secs(2), "finish waited {elapsed:?}");
        assert_eq!(bytes, b"early-output");
    }
}

#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;
    use std::fs;

    fn sh(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    fn marker(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "eud-agent-process-tree-{tag}-{}.txt",
            uuid::Uuid::new_v4().simple()
        ))
    }

    #[test]
    fn drains_large_stdout_and_stderr_without_deadlock() {
        let output = run_process_tree(
            sh("i=0; while [ $i -lt 12000 ]; do echo stdout-$i; echo stderr-$i 1>&2; i=$((i+1)); done"),
            Duration::from_secs(20),
            None,
        )
        .unwrap();
        assert_eq!(output.end, ProcessEnd::Exited(0));
        assert!(output.stdout.len() > 64 * 1024);
        assert!(output.stderr.len() > 64 * 1024);
    }

    #[test]
    fn signal_death_reports_shell_style_exit_code() {
        let output = run_process_tree(sh("kill -9 $$"), Duration::from_secs(5), None).unwrap();
        assert_eq!(output.end, ProcessEnd::Exited(128 + 9));
    }

    #[test]
    fn timeout_kills_grandchild_before_it_can_write() {
        let marker = marker("timeout");
        let script = format!("(sleep 2; echo leaked > '{}') & sleep 30", marker.display());
        let output = run_process_tree(sh(&script), Duration::from_millis(250), None).unwrap();
        assert_eq!(output.end, ProcessEnd::TimedOut);
        thread::sleep(Duration::from_secs(3));
        assert!(!marker.exists());
        fs::remove_file(marker).ok();
    }

    #[test]
    fn root_exit_terminates_pipe_inheriting_grandchild() {
        let marker = marker("root-exit");
        let script = format!("(sleep 2; echo leaked > '{}') &", marker.display());
        let started = Instant::now();
        let output = run_process_tree(sh(&script), Duration::from_secs(10), None).unwrap();
        assert_eq!(output.end, ProcessEnd::Exited(0));
        assert!(started.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_secs(3));
        assert!(!marker.exists());
        fs::remove_file(marker).ok();
    }

    #[test]
    fn cancellation_terminates_process_tree() {
        let cancellation = ProcessCancellation::default();
        let trigger = cancellation.clone();
        let cancel_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            trigger.cancel();
        });
        let output =
            run_process_tree(sh("sleep 30"), Duration::from_secs(10), Some(&cancellation)).unwrap();
        cancel_thread.join().unwrap();
        assert_eq!(output.end, ProcessEnd::Cancelled);
    }

    #[test]
    fn pipe_held_open_by_another_process_ends_the_drain_with_its_output() {
        let mut holder = sh("printf early-output; sleep 30");
        holder
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = holder.spawn().unwrap();
        let drain = Drain::spawn(platform::pipe_file(child.stdout.take().unwrap()));
        let waiting = Instant::now();
        while drain.bytes.lock().unwrap().is_empty() && waiting.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(50));
        }

        let started = Instant::now();
        let (bytes, held) = drain
            .finish(Instant::now() + Duration::from_millis(300))
            .unwrap();
        let elapsed = started.elapsed();
        let _ = child.kill();
        let _ = child.wait();

        assert!(held);
        assert!(elapsed < Duration::from_secs(2), "finish waited {elapsed:?}");
        assert_eq!(bytes, b"early-output");
    }
}
