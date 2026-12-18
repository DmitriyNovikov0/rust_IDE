use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver};

use portable_pty::{CommandBuilder, PtySize};

use crate::Waker;

/// A shell (or any program) attached to a pseudo-terminal.
///
/// The reader thread owns the read half. This struct owns the write half
/// and the child process. Dropping it kills the child and closes the fd.
pub struct PtySession {
    master: Option<Box<dyn portable_pty::MasterPty + Send>>,
    writer: Option<Box<dyn Write + Send>>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    rx: Receiver<Vec<u8>>,
}

impl PtySession {
    /// Starts an interactive shell in `cwd`.
    ///
    /// `cfg` chooses the program when this file is compiled. Windows reads
    /// `COMSPEC` (usually `cmd.exe`); other systems read `SHELL` or use
    /// `/bin/bash -i`. A `Path` from `canonicalize` on Windows starts with
    /// `\\?\`, and `CreateProcessW` rejects that prefix, so the cwd is a
    /// normal path before the process starts.
    ///
    /// `wake` runs on the reader thread after each chunk of output and once
    /// when the shell exits, so the window repaints only when there is news.
    pub fn spawn_shell(cwd: &Path, wake: Waker) -> Result<Self, String> {
        #[cfg(windows)]
        {
            let shell = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string());
            Self::spawn(&shell, &[], cwd, wake)
        }
        #[cfg(not(windows))]
        {
            let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());
            Self::spawn(&shell, &["-i"], cwd, wake)
        }
    }

    /// Spawns `program` on a new PTY. `Err` means the PTY or the process could not start.
    pub fn spawn(program: &str, args: &[&str], cwd: &Path, wake: Waker) -> Result<Self, String> {
        let system = portable_pty::native_pty_system();
        let pair = system
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| err.to_string())?;

        let mut command = CommandBuilder::new(program);
        for arg in args {
            command.arg(*arg);
        }
        command.cwd(shell_cwd(cwd));
        command.env("TERM", "xterm-256color");

        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|err| err.to_string())?;
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|err| err.to_string())?;
        let writer = pair.master.take_writer().map_err(|err| err.to_string())?;

        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("pty-reader".into())
            .spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if tx.send(buf[..n].to_vec()).is_err() {
                                break;
                            }
                            wake();
                        }
                        Err(_) => break,
                    }
                }
                // EOF: the shell exited. One more repaint shows "shell exited".
                wake();
            })
            .map_err(|err| err.to_string())?;

        Ok(Self {
            master: Some(pair.master),
            writer: Some(writer),
            child,
            rx,
        })
    }

    /// Writes bytes to the shell. The slice is borrowed; the PTY owns what it copies.
    pub fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| "pty closed".to_string())?;
        writer.write_all(bytes).map_err(|err| err.to_string())?;
        writer.flush().map_err(|err| err.to_string())
    }

    /// Tells the PTY its new size, in character cells.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        let master = self
            .master
            .as_ref()
            .ok_or_else(|| "pty closed".to_string())?;
        master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| err.to_string())
    }

    /// Bytes the reader thread has received since the last drain.
    pub fn drain(&self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Ok(chunk) = self.rx.try_recv() {
            out.extend_from_slice(&chunk);
        }
        out
    }

    /// `true` once the child has exited. `try_wait` reaps it; `Ok(None)` means it is still running.
    pub fn has_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }
}

/// `canonicalize` on Windows returns `\\?\D:\...`. `CreateProcessW` wants `D:\...`.
fn shell_cwd(cwd: &Path) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let text = cwd.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return std::path::PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return std::path::PathBuf::from(rest.to_string());
        }
    }
    cwd.to_path_buf()
}

impl Drop for PtySession {
    fn drop(&mut self) {
        // The master owns the PTY file descriptor. Dropping it unblocks the reader.
        // We do not join that thread: joining here could stall the UI inside `Drop`.
        let _ = self.child.kill();
        self.writer.take();
        self.master.take();
    }
}

#[cfg(test)]
mod tests {
    use super::PtySession;
    use std::time::{Duration, Instant};

    #[test]
    fn echo_runs_in_the_pty() {
        let (program, args): (&str, &[&str]) = if cfg!(windows) {
            ("cmd.exe", &["/C", "echo hello-rust-ide"])
        } else {
            ("/bin/echo", &["hello-rust-ide"])
        };
        let mut session = PtySession::spawn(
            program,
            args,
            std::env::temp_dir().as_path(),
            std::sync::Arc::new(|| {}),
        )
        .expect("pty");
        let start = Instant::now();
        let mut got = Vec::new();
        while start.elapsed() < Duration::from_secs(3) {
            got.extend(session.drain());
            if session.has_exited() {
                std::thread::sleep(Duration::from_millis(30));
                got.extend(session.drain());
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let text = String::from_utf8_lossy(&got);
        assert!(text.contains("hello-rust-ide"), "pty output was {text:?}");
    }
}
