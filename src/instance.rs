//! Single-instance guard through a named mutex.

use std::io;
use std::os::windows::ffi::OsStrExt;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::PCWSTR;

pub const MUTEX_NAME: &str = "Local\\Dialed-single-instance";

/// Holds the mutex handle for the lifetime of the process.
pub struct InstanceGuard(HANDLE);

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateMutexW and is closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// `Some(guard)` when we are the first instance, `None` when another one owns the name.
pub fn acquire(name: &str) -> io::Result<Option<InstanceGuard>> {
    let w: Vec<u16> = std::ffi::OsStr::new(name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `w` is NUL-terminated and outlives the call.
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(w.as_ptr())) }
        .map_err(|e| io::Error::other(e.to_string()))?;
    // SAFETY: read immediately after CreateMutexW on the same thread.
    let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let guard = InstanceGuard(handle);
    if exists {
        drop(guard); // closes our extra handle; the other instance keeps the mutex
        Ok(None)
    } else {
        Ok(Some(guard))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_acquire_fails_until_dropped() {
        let name = format!("Local\\Dialed-test-{}", std::process::id());
        let first = acquire(&name).unwrap();
        assert!(first.is_some());
        assert!(acquire(&name).unwrap().is_none());
        drop(first);
        assert!(acquire(&name).unwrap().is_some());
    }
}
