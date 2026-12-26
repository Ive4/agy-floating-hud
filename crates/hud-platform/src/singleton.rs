//! Cross-platform single-instance lock:
//! - Windows: named mutex `Local\AgyFloatingHudSingleton` via `CreateMutexW`
//! - macOS & Linux: non-blocking POSIX `flock` on `plugin_data/agy-floating-hud/hud.lock`

use std::io;
use std::path::Path;

#[cfg(unix)]
use std::fs::{self, File, OpenOptions};
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::io::AsRawFd;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::CreateMutexW;

#[cfg(windows)]
pub const WINDOWS_MUTEX_NAME: &str = "Local\\AgyFloatingHudSingleton";

/// Process-lifetime single-instance guard. Releasing or dropping the guard releases the lock.
pub struct SingletonGuard {
    #[cfg(unix)]
    _lock_file: File,
    #[cfg(windows)]
    mutex_handle: HANDLE,
}

impl SingletonGuard {
    /// Attempts to acquire the global HUD single-instance lock.
    ///
    /// Returns:
    /// - `Ok(Some(guard))` if this process is the sole running instance
    /// - `Ok(None)` if another HUD instance is already running
    /// - `Err(err)` on an unexpected OS I/O error
    pub fn acquire(lock_path: &Path) -> io::Result<Option<Self>> {
        #[cfg(unix)]
        {
            Self::acquire_unix(lock_path)
        }
        #[cfg(windows)]
        {
            let _ = lock_path;
            Self::acquire_windows(WINDOWS_MUTEX_NAME)
        }
    }

    #[cfg(unix)]
    fn acquire_unix(lock_path: &Path) -> io::Result<Option<Self>> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;

        // SAFETY: `file.as_raw_fd()` is a valid open file descriptor owned by `file`.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock
                || err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN)
            {
                return Ok(None);
            }
            return Err(err);
        }

        let _ = file.set_len(0);
        let _ = writeln!(file, "{}", std::process::id());
        let _ = file.flush();

        Ok(Some(Self { _lock_file: file }))
    }

    #[cfg(windows)]
    pub fn acquire_windows(mutex_name: &str) -> io::Result<Option<Self>> {
        let wide: Vec<u16> = mutex_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is null-terminated UTF-16 and lives across the call.
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `GetLastError` immediately after `CreateMutexW` checks whether the mutex existed.
        let last_err = unsafe { GetLastError() };
        if last_err == ERROR_ALREADY_EXISTS {
            // SAFETY: `handle` is non-null and owned by this call.
            unsafe {
                CloseHandle(handle);
            }
            return Ok(None);
        }
        Ok(Some(Self {
            mutex_handle: handle,
        }))
    }
}

#[cfg(windows)]
impl Drop for SingletonGuard {
    fn drop(&mut self) {
        if !self.mutex_handle.is_null() {
            // SAFETY: `mutex_handle` was returned by `CreateMutexW` and is closed once on drop.
            unsafe {
                CloseHandle(self.mutex_handle);
            }
            self.mutex_handle = std::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn unix_flock_blocks_second_instance_and_releases_on_drop() {
        let dir = tempfile::TempDir::new().unwrap();
        let lock_path = dir.path().join("plugin_data").join("hud.lock");

        let first = SingletonGuard::acquire(&lock_path)
            .expect("first acquire")
            .expect("first instance should acquire lock");

        // Second acquire on same file must detect existing lock cleanly
        let second = SingletonGuard::acquire(&lock_path).expect("second acquire");
        assert!(second.is_none(), "second instance should be rejected");

        // Dropping first guard releases flock
        drop(first);
        let third = SingletonGuard::acquire(&lock_path).expect("third acquire");
        assert!(third.is_some(), "lock should be re-acquirable after drop");
    }

    #[cfg(windows)]
    #[test]
    fn windows_mutex_blocks_second_instance_and_releases_on_drop() {
        let name = format!("Local\\AgyFloatingHudSingletonTest_{}", std::process::id());
        let first = SingletonGuard::acquire_windows(&name)
            .expect("first acquire")
            .expect("first should succeed");
        let second = SingletonGuard::acquire_windows(&name).expect("second acquire");
        assert!(second.is_none(), "second mutex acquire should return None");
        drop(first);
        let third = SingletonGuard::acquire_windows(&name).expect("third acquire");
        assert!(third.is_some(), "mutex should be acquirable after drop");
    }
}
