//! Child-process reconnect dialog. The SDL/Vulkan client never shows it
//! itself; the platform helper (`lgx-reconnect-qt` on Linux, an AppKit helper
//! on macOS, a Win32 helper on Windows) shows the window and exits with 2
//! when the user cancels.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

pub struct Dialog {
    child: Child,
    stdin: Option<ChildStdin>,
}

fn helper_name() -> &'static str {
    #[cfg(target_os = "linux")]
    {
        "lgx-reconnect-qt"
    }
    #[cfg(target_os = "macos")]
    {
        "lgx-reconnect-macos"
    }
    #[cfg(windows)]
    {
        "lgx-reconnect.exe"
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        "lgx-reconnect"
    }
}

fn helper_path() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        let sibling = exe.with_file_name(helper_name());
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(helper_name());
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

impl Dialog {
    pub fn spawn(name: &str, attempt: u32) -> Option<Self> {
        let helper = match helper_path() {
            Some(p) => p,
            None => {
                eprintln!(
                    "lgx-client: reconnect dialog not found ({})",
                    helper_name()
                );
                return None;
            }
        };
        let mut cmd = Command::new(&helper);
        cmd.arg("--name")
            .arg(name)
            .arg("--attempt")
            .arg(attempt.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::platform::hide_console(&mut cmd);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                eprintln!(
                    "lgx-client: cannot start reconnect dialog {}: {e}",
                    helper.display()
                );
                return None;
            }
        };
        let stdin = child.stdin.take();
        Some(Self { child, stdin })
    }

    /// Update the attempt number in the already visible window.
    pub fn update(&mut self, attempt: u32) {
        if let Some(stdin) = self.stdin.as_mut() {
            let _ = writeln!(stdin, "attempt {attempt}");
            let _ = stdin.flush();
        }
    }

    fn set_remaining(&mut self, seconds: u32) {
        if let Some(stdin) = self.stdin.as_mut() {
            let _ = writeln!(stdin, "remaining {seconds}");
            let _ = stdin.flush();
        }
    }

    /// Waits for the backoff delay and keeps the dialog's countdown in sync.
    /// Returns true if the user cancelled or the helper exited unexpectedly.
    pub fn wait_or_cancel(&mut self, delay: Duration) -> bool {
        let deadline = Instant::now() + delay;
        let mut last_seconds = u32::MAX;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return true,
                Ok(None) => {}
                Err(_) => return true,
            }
            let now = Instant::now();
            let left = deadline.saturating_duration_since(now);
            let seconds = (left.as_secs() + u64::from(left.subsec_nanos() > 0)) as u32;
            if seconds != last_seconds {
                self.set_remaining(seconds);
                last_seconds = seconds;
            }
            if now >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn close(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Dialog {
    fn drop(&mut self) {
        let _ = self.child.try_wait();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
