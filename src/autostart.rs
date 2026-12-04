//! Autostart through the per-user Run key (HKCU), value name "Dialed".

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::core::PCWSTR;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "Dialed";

/// The command stored in the Run value: the quoted exe path.
pub fn command_line(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// True when the Run value exists.
pub fn is_enabled() -> bool {
    matches!(read_value(RUN_KEY, VALUE_NAME), Ok(Some(_)))
}

/// Turns autostart on (writes the current exe) or off (removes the value; missing is ok).
pub fn set_enabled(on: bool) -> io::Result<()> {
    if on {
        let exe = std::env::current_exe()?;
        write_value(RUN_KEY, VALUE_NAME, &command_line(&exe))
    } else {
        delete_value(RUN_KEY, VALUE_NAME)
    }
}

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn check(err: WIN32_ERROR) -> io::Result<()> {
    if err == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(err.0 as i32))
    }
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by us and is closed exactly once.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn open(subkey: &str, access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> io::Result<Key> {
    let sub = wide(subkey);
    let mut h = HKEY::default();
    // SAFETY: `sub` is NUL-terminated and outlives the call; `h` is a valid out pointer.
    check(unsafe {
        RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr()), None, access, &mut h)
    })?;
    Ok(Key(h))
}

/// Reads a REG_SZ value; `Ok(None)` when the key or value does not exist.
pub(crate) fn read_value(subkey: &str, name: &str) -> io::Result<Option<String>> {
    let key = match open(subkey, KEY_READ) {
        Ok(k) => k,
        Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => return Ok(None),
        Err(e) => return Err(e),
    };
    let n = wide(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut size: u32 = 0;
    // SAFETY: size query with a null data pointer; all pointers are valid for the call.
    let err = unsafe {
        RegQueryValueExW(key.0, PCWSTR(n.as_ptr()), None, Some(&mut ty), None, Some(&mut size))
    };
    if err == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check(err)?;
    if ty != REG_SZ {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "value is not REG_SZ"));
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2) + 1];
    let mut size2 = (buf.len() * 2) as u32;
    // SAFETY: buf holds `size2` writable bytes.
    check(unsafe {
        RegQueryValueExW(
            key.0,
            PCWSTR(n.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&mut size2),
        )
    })?;
    let len = (size2 as usize / 2).min(buf.len());
    let end = buf[..len].iter().position(|&c| c == 0).unwrap_or(len);
    Ok(Some(String::from_utf16_lossy(&buf[..end])))
}

/// Writes a REG_SZ value, creating the key if needed.
pub(crate) fn write_value(subkey: &str, name: &str, data: &str) -> io::Result<()> {
    let d = wide(data);
    // SAFETY: `d` is a valid UTF-16 buffer; the byte view covers exactly its length.
    let bytes = unsafe { std::slice::from_raw_parts(d.as_ptr().cast::<u8>(), d.len() * 2) };
    write_raw(subkey, name, REG_SZ, bytes)
}

/// Writes a REG_DWORD value, creating the key if needed.
pub(crate) fn write_dword(subkey: &str, name: &str, data: u32) -> io::Result<()> {
    write_raw(subkey, name, REG_DWORD, &data.to_le_bytes())
}

fn write_raw(subkey: &str, name: &str, ty: REG_VALUE_TYPE, bytes: &[u8]) -> io::Result<()> {
    let sub = wide(subkey);
    let n = wide(name);
    let mut h = HKEY::default();
    // SAFETY: all strings are NUL-terminated and outlive the calls.
    check(unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut h,
            None,
        )
    })?;
    let key = Key(h);
    // SAFETY: `bytes` is a valid buffer for the call.
    check(unsafe { RegSetValueExW(key.0, PCWSTR(n.as_ptr()), None, ty, Some(bytes)) })
}

/// Reads a REG_DWORD value; `Ok(None)` when the key or value does not exist.
#[cfg(test)]
pub(crate) fn read_dword(subkey: &str, name: &str) -> io::Result<Option<u32>> {
    let key = match open(subkey, KEY_READ) {
        Ok(k) => k,
        Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => return Ok(None),
        Err(e) => return Err(e),
    };
    let n = wide(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut buf = [0u8; 4];
    let mut size = 4u32;
    // SAFETY: `buf` holds `size` writable bytes.
    let err = unsafe {
        RegQueryValueExW(key.0, PCWSTR(n.as_ptr()), None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut size))
    };
    if err == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check(err)?;
    if ty != REG_DWORD {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "value is not REG_DWORD"));
    }
    Ok(Some(u32::from_le_bytes(buf)))
}

/// Deletes a value; a missing key or value counts as success.
pub(crate) fn delete_value(subkey: &str, name: &str) -> io::Result<()> {
    let key = match open(subkey, KEY_WRITE) {
        Ok(k) => k,
        Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => return Ok(()),
        Err(e) => return Err(e),
    };
    let n = wide(name);
    // SAFETY: `n` is NUL-terminated.
    let err = unsafe { RegDeleteValueW(key.0, PCWSTR(n.as_ptr())) };
    if err == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    check(err)
}

/// Deletes a key that has no subkeys; a missing key counts as success.
pub(crate) fn delete_key(subkey: &str) -> io::Result<()> {
    use windows::Win32::System::Registry::RegDeleteKeyW;
    let sub = wide(subkey);
    // SAFETY: `sub` is NUL-terminated.
    let err = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr())) };
    if err == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    check(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_is_quoted() {
        assert_eq!(command_line(Path::new(r"C:\a b\dialed.exe")), r#""C:\a b\dialed.exe""#);
    }

    #[test]
    fn registry_roundtrip_in_test_key() {
        let sub = format!("Software\\Dialed-test-{}", std::process::id());
        assert_eq!(read_value(&sub, "Dialed").unwrap(), None);
        write_value(&sub, "Dialed", r#""C:\x\dialed.exe""#).unwrap();
        assert_eq!(read_value(&sub, "Dialed").unwrap().as_deref(), Some(r#""C:\x\dialed.exe""#));
        write_value(&sub, "Dialed", "other").unwrap();
        assert_eq!(read_value(&sub, "Dialed").unwrap().as_deref(), Some("other"));
        delete_value(&sub, "Dialed").unwrap();
        assert_eq!(read_value(&sub, "Dialed").unwrap(), None);
        delete_value(&sub, "Dialed").unwrap(); // missing is ok
        delete_key(&sub).unwrap();
        assert_eq!(read_value(&sub, "Dialed").unwrap(), None);
        delete_value(&sub, "Dialed").unwrap(); // missing key is ok
    }
}
