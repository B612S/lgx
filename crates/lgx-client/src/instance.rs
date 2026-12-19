//! One client instance per server host.
//!
//! The first process takes an exclusive lock on a lock file in the runtime
//! directory. A second launch for the same host finds the lock held and exits
//! before connecting or creating a window. Different hosts get different lock
//! files. Unix uses `flock`; Windows uses `LockFileEx` on the same region.

use std::fs::{File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io;

pub struct InstanceLock {
    _file: File,
}

fn key(host: &str) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    host.to_ascii_lowercase().hash(&mut h);
    format!("{:016x}", h.finish())
}

#[cfg(unix)]
pub fn acquire(host: &str) -> io::Result<Option<InstanceLock>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    let base = crate::platform::runtime_dir();
    let uid = unsafe { libc::geteuid() };
    let path = base.join(format!("lgx-client-{uid}-{}.lock", key(host)));
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(Some(InstanceLock { _file: file }));
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(None)
    } else {
        Err(err)
    }
}

#[cfg(windows)]
pub fn acquire(host: &str) -> io::Result<Option<InstanceLock>> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    let path = crate::platform::runtime_dir().join(format!(
        "lgx-client-{}.lock",
        key(host)
    ));
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)?;
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        LockFileEx(
            file.as_raw_handle() as _,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if rc != 0 {
        return Ok(Some(InstanceLock { _file: file }));
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error()
        == Some(windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION as i32)
    {
        Ok(None)
    } else {
        Err(err)
    }
}
