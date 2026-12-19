//! Small platform helpers shared by the client modules.
//!
//! The client runs on Linux, macOS and Windows. Paths, process exit and the
//! runtime directory differ between them; everything else lives next to the
//! feature that needs it.

use std::path::PathBuf;

/// Hide the console window of a helper started from a GUI client on Windows.
/// On other platforms this is a no-op.
pub fn hide_console(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

/// Directory holding `client.conf`.
pub fn config_dir() -> PathBuf {
    // Honour XDG_CONFIG_HOME on every platform; tests and users can override
    // the config location explicitly. The Windows default is %APPDATA%.
    if let Some(base) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(base).join("lgx");
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .map(|h| PathBuf::from(h).join("AppData/Roaming"))
            })
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("lgx")
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("lgx")
    }
}

/// Directory for caches (screenshots, clipboard temp files).
#[allow(dead_code)]
pub fn cache_dir() -> PathBuf {
    if let Some(base) = std::env::var_os("XDG_CACHE_HOME") {
        return PathBuf::from(base).join("lgx");
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("AppData/Local"))
            })
            .unwrap_or_else(std::env::temp_dir);
        base.join("lgx")
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
            .unwrap_or_else(std::env::temp_dir);
        base.join("lgx")
    }
}

/// Per-user runtime directory for lock files. Linux prefers the XDG runtime
/// directory; macOS and Windows use the OS temp directory.
pub fn runtime_dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::env::temp_dir()
    }
}

/// Exit immediately without running destructors. Used by the UI watchdog:
/// a stuck main loop must not hang while tearing down the GPU and audio
/// stacks.
pub fn exit_now(code: i32) -> ! {
    #[cfg(unix)]
    unsafe {
        libc::_exit(code)
    }
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::System::Threading::ExitProcess(code as u32)
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::process::exit(code)
    }
}
