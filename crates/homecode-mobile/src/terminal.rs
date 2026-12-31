use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use nix::pty::{Winsize, openpty};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use rustix::termios::tcsetwinsize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex as AsyncMutex, broadcast, watch};

use crate::dto::TerminalDto;

pub const TERMINAL_RING_BYTES: usize = 512 * 1024;
const OUTPUT_CHANNEL_CAPACITY: usize = 1024;
const READ_CHUNK_BYTES: usize = 8192;

#[derive(Debug, Clone)]
pub struct OutputChunk {
    pub offset: u64,
    pub bytes: Arc<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalLifecycle {
    pub terminal_id: String,
    pub session_id: String,
    pub status: String,
    pub exit_code: Option<i32>,
    pub offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalStatus {
    pub status: String,
    pub exit_code: Option<i32>,
}

struct OutputBuffer {
    bytes: VecDeque<u8>,
    start_offset: u64,
    total_offset: u64,
}

impl OutputBuffer {
    fn new() -> Self {
        Self {
            bytes: VecDeque::new(),
            start_offset: 0,
            total_offset: 0,
        }
    }

    fn append(&mut self, data: &[u8]) -> u64 {
        let offset = self.total_offset;
        self.bytes.extend(data.iter().copied());
        self.total_offset += data.len() as u64;
        while self.bytes.len() > TERMINAL_RING_BYTES {
            self.bytes.pop_front();
            self.start_offset += 1;
        }
        offset
    }

    fn bytes_from(&self, offset: u64) -> (u64, Vec<u8>) {
        let start = offset.max(self.start_offset).min(self.total_offset);
        let skip = (start - self.start_offset) as usize;
        let out: Vec<u8> = self.bytes.iter().skip(skip).copied().collect();
        (start, out)
    }

    fn snapshot(&self) -> Vec<u8> {
        self.bytes.iter().copied().collect()
    }
}

pub struct TerminalHandle {
    id: String,
    session_id: String,
    title: String,
    cwd: PathBuf,
    shell: String,
    cols: AtomicU16,
    rows: AtomicU16,
    pid: u32,
    status: watch::Sender<TerminalStatus>,
    output: StdMutex<OutputBuffer>,
    output_tx: broadcast::Sender<OutputChunk>,
    input: AsyncMutex<tokio::fs::File>,
    resize_fd: File,
}

impl TerminalHandle {
    pub fn dto(&self) -> TerminalDto {
        let output = self
            .output
            .lock()
            .map(|o| (o.total_offset, o.snapshot()))
            .unwrap_or_else(|_| (0, Vec::new()));
        let status = self.status.borrow().clone();
        TerminalDto {
            id: self.id.clone(),
            session_id: self.session_id.clone(),
            title: self.title.clone(),
            cwd: self.cwd.display().to_string(),
            shell: self.shell.clone(),
            cols: self.cols.load(Ordering::Relaxed),
            rows: self.rows.load(Ordering::Relaxed),
            pid: Some(self.pid),
            status: status.status,
            exit_code: status.exit_code,
            last_offset: output.0,
            buffered_output: String::from_utf8_lossy(&output.1).into_owned(),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn status_receiver(&self) -> watch::Receiver<TerminalStatus> {
        self.status.subscribe()
    }

    pub fn status_pair(&self) -> (String, Option<i32>, u64) {
        let status = self.status.borrow().clone();
        let offset = self
            .output
            .lock()
            .map(|o| o.total_offset)
            .unwrap_or_default();
        (status.status, status.exit_code, offset)
    }

    pub fn subscribe_output(&self) -> broadcast::Receiver<OutputChunk> {
        self.output_tx.subscribe()
    }

    pub fn read_from(&self, offset: u64) -> (u64, Vec<u8>) {
        self.output
            .lock()
            .map(|o| o.bytes_from(offset))
            .unwrap_or_else(|_| (offset, Vec::new()))
    }

    pub fn attach(&self, last_offset: u64) -> (u64, Vec<u8>, broadcast::Receiver<OutputChunk>) {
        let rx = self.subscribe_output();
        let (start, bytes) = self.read_from(last_offset);
        (start, bytes, rx)
    }

    pub async fn write_input(&self, bytes: &[u8]) -> Result<(), String> {
        let mut guard = self.input.lock().await;
        guard
            .write_all(bytes)
            .await
            .map_err(|e| format!("write terminal input: {e}"))?;
        guard
            .flush()
            .await
            .map_err(|e| format!("flush terminal input: {e}"))
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        let cols = cols.clamp(20, 400);
        let rows = rows.clamp(5, 200);
        let ws = rustix::termios::Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // `File` implements AsFd; rustix rejects invalid fds without unsafe code.
        use std::os::fd::AsFd;
        tcsetwinsize(self.resize_fd.as_fd(), ws).map_err(|e| format!("resize terminal: {e}"))?;
        self.cols.store(cols, Ordering::Relaxed);
        self.rows.store(rows, Ordering::Relaxed);
        Ok(())
    }

    pub fn signal(&self, name: &str) -> Result<(), String> {
        let signal = match name.trim().to_ascii_uppercase().as_str() {
            "SIGINT" | "INT" | "INTERRUPT" => Signal::SIGINT,
            "SIGTERM" | "TERM" => Signal::SIGTERM,
            "SIGKILL" | "KILL" => Signal::SIGKILL,
            "SIGHUP" | "HUP" => Signal::SIGHUP,
            "SIGQUIT" | "QUIT" => Signal::SIGQUIT,
            "SIGTSTP" | "TSTP" => Signal::SIGTSTP,
            "SIGCONT" | "CONT" => Signal::SIGCONT,
            other => return Err(format!("unsupported terminal signal '{other}'")),
        };
        let pid = Pid::from_raw(self.pid as i32);
        match killpg(pid, signal) {
            Ok(()) => Ok(()),
            Err(pg_err) => nix::sys::signal::kill(pid, signal)
                .map_err(|e| format!("signal terminal: {pg_err}; {e}")),
        }
    }

    pub fn terminate(&self) {
        let running = self.status.borrow().status == "RUNNING";
        if running {
            let pid = Pid::from_raw(self.pid as i32);
            let _ = killpg(pid, Signal::SIGTERM);
            let _ = nix::sys::signal::kill(pid, Signal::SIGTERM);
            let _ = killpg(pid, Signal::SIGHUP);
            let _ = nix::sys::signal::kill(pid, Signal::SIGHUP);
            let raw_pid = self.pid;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1200)).await;
                let pid = Pid::from_raw(raw_pid as i32);
                let _ = killpg(pid, Signal::SIGKILL);
                let _ = nix::sys::signal::kill(pid, Signal::SIGKILL);
            });
        }
    }
}

#[derive(Clone)]
pub struct TerminalManager {
    terminals: Arc<StdMutex<HashMap<String, Arc<TerminalHandle>>>>,
    allowed_root: PathBuf,
    lifecycle_tx: broadcast::Sender<TerminalLifecycle>,
}

impl TerminalManager {
    pub fn new(allowed_root: PathBuf) -> Self {
        let (lifecycle_tx, _) = broadcast::channel(256);
        Self {
            terminals: Arc::new(StdMutex::new(HashMap::new())),
            allowed_root: std::fs::canonicalize(&allowed_root).unwrap_or(allowed_root),
            lifecycle_tx,
        }
    }

    pub fn subscribe_lifecycle(&self) -> broadcast::Receiver<TerminalLifecycle> {
        self.lifecycle_tx.subscribe()
    }

    pub fn get(&self, id: &str) -> Option<Arc<TerminalHandle>> {
        self.terminals.lock().ok().and_then(|m| m.get(id).cloned())
    }

    pub fn list_for_session(&self, session_id: &str) -> Vec<TerminalDto> {
        let mut out: Vec<TerminalDto> = self
            .terminals
            .lock()
            .map(|m| {
                m.values()
                    .filter(|t| t.session_id == session_id)
                    .map(|t| t.dto())
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn count_active_for_session(&self, session_id: &str) -> u32 {
        self.terminals
            .lock()
            .map(|m| {
                m.values()
                    .filter(|t| t.session_id == session_id && t.status.borrow().status == "RUNNING")
                    .count() as u32
            })
            .unwrap_or(0)
    }

    pub fn spawn(
        &self,
        session_id: &str,
        title: Option<String>,
        cwd: Option<&str>,
        shell: Option<&str>,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> Result<Arc<TerminalHandle>, String> {
        let cwd = match cwd {
            Some(raw) => {
                let p = PathBuf::from(raw);
                let candidate = if p.is_absolute() {
                    p
                } else {
                    self.allowed_root.join(p)
                };
                std::fs::canonicalize(&candidate)
                    .map_err(|e| format!("invalid terminal cwd: {e}"))?
            }
            None => self.allowed_root.clone(),
        };
        if !cwd.starts_with(&self.allowed_root) {
            return Err("terminal cwd must stay inside the project worktree".to_string());
        }
        let shell = shell
            .map(str::to_string)
            .or_else(|| std::env::var("SHELL").ok())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/bash".to_string());
        if !Path::new(&shell).is_absolute() || !Path::new(&shell).is_file() {
            return Err(format!("terminal shell not found: {shell}"));
        }
        let cols = cols.unwrap_or(80).clamp(20, 400);
        let rows = rows.unwrap_or(24).clamp(5, 200);
        let winsize = Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = openpty(Some(&winsize), None).map_err(|e| format!("open pty: {e}"))?;
        let master_file = File::from(pty.master);
        let slave_file = File::from(pty.slave);
        let resize_fd = master_file
            .try_clone()
            .map_err(|e| format!("clone pty master: {e}"))?;
        let write_std = master_file
            .try_clone()
            .map_err(|e| format!("clone pty master: {e}"))?;
        let mut reader = tokio::fs::File::from_std(master_file);
        let writer = tokio::fs::File::from_std(write_std);

        let shell_stdin = slave_file
            .try_clone()
            .map_err(|e| format!("clone pty slave: {e}"))?;
        let shell_stdout = slave_file
            .try_clone()
            .map_err(|e| format!("clone pty slave: {e}"))?;
        let shell_stderr = slave_file;

        let setsid_bin = ["/usr/bin/setsid", "/bin/setsid"]
            .into_iter()
            .find(|p| Path::new(p).is_file());
        let mut cmd = if let Some(setsid) = setsid_bin {
            let mut c = tokio::process::Command::new(setsid);
            c.arg("-c").arg(&shell).arg("-i");
            c
        } else {
            let mut c = tokio::process::Command::new(&shell);
            c.arg("-i");
            c
        };
        cmd.current_dir(&cwd)
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("TERM", "xterm-256color")
            .env(
                "LANG",
                std::env::var("LANG").unwrap_or_else(|_| "C.UTF-8".to_string()),
            )
            .env(
                "HOME",
                std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string()),
            )
            .stdin(Stdio::from(shell_stdin))
            .stdout(Stdio::from(shell_stdout))
            .stderr(Stdio::from(shell_stderr))
            .kill_on_drop(false);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawn terminal shell: {e}"))?;
        let pid = child.id().unwrap_or_default();
        let terminal_id = homecode_core::id::ascending(homecode_core::id::Prefix::Pty);
        let (output_tx, _) = broadcast::channel(OUTPUT_CHANNEL_CAPACITY);
        let (status_tx, _) = watch::channel(TerminalStatus {
            status: "RUNNING".to_string(),
            exit_code: None,
        });
        let handle = Arc::new(TerminalHandle {
            id: terminal_id.clone(),
            session_id: session_id.to_string(),
            title: title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| format!("Terminal {pid}")),
            cwd,
            shell,
            cols: AtomicU16::new(cols),
            rows: AtomicU16::new(rows),
            pid,
            status: status_tx,
            output: StdMutex::new(OutputBuffer::new()),
            output_tx,
            input: AsyncMutex::new(writer),
            resize_fd,
        });

        if let Ok(mut map) = self.terminals.lock() {
            map.insert(terminal_id.clone(), Arc::clone(&handle));
        }

        let read_handle = Arc::clone(&handle);
        tokio::spawn(async move {
            let mut buf = vec![0u8; READ_CHUNK_BYTES];
            loop {
                match reader.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        let offset = read_handle
                            .output
                            .lock()
                            .map(|mut o| o.append(&buf[..n]))
                            .unwrap_or(0);
                        let _ = read_handle.output_tx.send(OutputChunk {
                            offset,
                            bytes: Arc::new(buf[..n].to_vec()),
                        });
                    }
                    Err(_) => break,
                }
            }
            let exit_code = read_handle.status.borrow().exit_code;
            let _ = read_handle.status.send_replace(TerminalStatus {
                status: "DISCONNECTED".to_string(),
                exit_code,
            });
        });

        let status_handle = Arc::clone(&handle);
        let lifecycle_tx = self.lifecycle_tx.clone();
        tokio::spawn(async move {
            let exit = child.wait().await.ok().and_then(|s| s.code());
            let status = TerminalStatus {
                status: "EXITED".to_string(),
                exit_code: exit,
            };
            let _ = status_handle.status.send_replace(status);
            let offset = status_handle
                .output
                .lock()
                .map(|o| o.total_offset)
                .unwrap_or_default();
            let _ = lifecycle_tx.send(TerminalLifecycle {
                terminal_id: status_handle.id.clone(),
                session_id: status_handle.session_id.clone(),
                status: "EXITED".to_string(),
                exit_code: exit,
                offset,
            });
        });

        Ok(handle)
    }

    pub fn terminate(&self, session_id: &str, terminal_id: &str) -> bool {
        let Some(handle) = self.get(terminal_id) else {
            return false;
        };
        if handle.session_id != session_id {
            return false;
        }
        handle.terminate();
        true
    }

    pub fn to_event_payload(handle: &TerminalHandle, resolved_by: Option<&str>) -> Value {
        let dto = handle.dto();
        json!({
            "terminalId": dto.id,
            "sessionId": dto.session_id,
            "status": dto.status,
            "exitCode": dto.exit_code,
            "lastOffset": dto.last_offset,
            "resolvedBy": resolved_by,
        })
    }
}
