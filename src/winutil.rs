//! Shared Win32 helpers: UTF-16 conversion, hardened system DLL loading, current-user
//! security descriptors, PID user SID comparison, and typed registry reads.

use std::ffi::OsString;
use std::os::raw::c_void;
use std::os::windows::ffi::OsStringExt;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, HMODULE};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Registry::{
    RegQueryValueExW, HKEY, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// Encodes a Rust string as a null-terminated UTF-16 buffer for Win32 APIs.
pub fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Decodes a null-terminated (or bounded) UTF-16 slice.
pub fn utf16_z(slice: &[u16]) -> String {
    let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    OsString::from_wide(&slice[..len])
        .to_string_lossy()
        .into_owned()
}

/// Decodes a raw null-terminated UTF-16 pointer, stopping at `max_chars` to avoid runaway reads.
pub unsafe fn utf16_ptr_bounded(ptr: *const u16, max_chars: usize) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while len < max_chars && *ptr.add(len) != 0 {
        len += 1;
    }
    utf16_z(std::slice::from_raw_parts(ptr, len))
}

/// Loads a Windows system or driver DLL strictly from `System32`, never the app directory.
pub fn load_system_dll(name: &str) -> Option<HMODULE> {
    let dll = wide_z(name);
    unsafe { LoadLibraryExW(PCWSTR(dll.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok() }
}

/// Owned Win32 handle closed automatically on drop.
pub struct OwnedHandle(pub HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// Owned Win32 security descriptor returned by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
pub struct OwnedSd {
    sd: PSECURITY_DESCRIPTOR,
}

impl OwnedSd {
    pub fn as_security_attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.sd.0,
            bInheritHandle: false.into(),
        }
    }
}

impl Drop for OwnedSd {
    fn drop(&mut self) {
        if !self.sd.0.is_null() {
            let _ = unsafe { LocalFree(HLOCAL(self.sd.0)) };
        }
    }
}

/// Reads the SID string (e.g. `S-1-5-21-...`) of the user owning process `pid`.
pub fn process_user_sid_string(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let proc = OwnedHandle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let mut token_raw = HANDLE::default();
        if OpenProcessToken(proc.0, TOKEN_QUERY, &mut token_raw).is_err() {
            return None;
        }
        let token = OwnedHandle(token_raw);
        let mut needed = 0u32;
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u64; (needed as usize).div_ceil(std::mem::size_of::<u64>())];
        if GetTokenInformation(
            token.0,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut c_void),
            needed,
            &mut needed,
        )
        .is_err()
        {
            return None;
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid_ptr = PWSTR::null();
        if ConvertSidToStringSidW(user.User.Sid, &mut sid_ptr).is_err() || sid_ptr.0.is_null() {
            return None;
        }
        let s = utf16_ptr_bounded(sid_ptr.0, 256);
        let _ = LocalFree(HLOCAL(sid_ptr.0 as *mut c_void));
        (!s.is_empty()).then_some(s)
    }
}

/// Overwrites sensitive bytes in place so they are not left on the heap after drop.
pub fn zero_bytes(bytes: &mut [u8]) {
    for b in bytes {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Overwrites a `String`'s entire backing buffer (including spare capacity) before clearing it.
pub fn zero_string(s: &mut String) {
    // SAFETY: writing zero bytes preserves valid UTF-8 (`\0`) on initialized bytes,
    // and zeroing spare capacity only touches allocated memory owned by `s`.
    unsafe {
        let len = s.capacity();
        let ptr = s.as_mut_vec().as_mut_ptr();
        for i in 0..len {
            std::ptr::write_volatile(ptr.add(i), 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    s.clear();
}

/// Escapes ASCII control characters and BiDi override characters for safe logging/display.
pub fn escape_control_chars(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control()
                || matches!(
                    c,
                    '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}'
                ) =>
            {
                out.push_str(&format!("\\u{{{:04X}}}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

/// Returns `true` when `pid` runs under the same Windows user SID as this process.
pub fn same_user_as_current(pid: u32) -> bool {
    let Some(me) = process_user_sid_string(unsafe { GetCurrentProcessId() }) else {
        return false;
    };
    process_user_sid_string(pid).as_deref() == Some(me.as_str())
}

/// Builds a protected DACL granting full access only to the current user, `SYSTEM`, and `Administrators`.
pub fn current_user_sd() -> Option<OwnedSd> {
    let sid = process_user_sid_string(unsafe { GetCurrentProcessId() })?;
    let sddl = format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)(A;;GA;;;BA)");
    let sddl_w = wide_z(&sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_w.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .ok()?;
    }
    if sd.0.is_null() {
        return None;
    }
    Some(OwnedSd { sd })
}

/// Reads a `REG_SZ` or `REG_EXPAND_SZ` registry string value, rejecting unexpected value types.
pub fn reg_read_string(hkey: HKEY, name: &str) -> Option<String> {
    let name_w = wide_z(name);
    unsafe {
        let mut kind = REG_VALUE_TYPE(0);
        let mut len = 0u32;
        if RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut len),
        )
        .is_err()
        {
            return None;
        }
        if (kind != REG_SZ && kind != REG_EXPAND_SZ) || len < 2 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        if RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut len),
        )
        .is_err()
        {
            return None;
        }
        if kind != REG_SZ && kind != REG_EXPAND_SZ {
            return None;
        }
        Some(utf16_z(&buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_user_sid_and_sd_work() {
        let pid = unsafe { GetCurrentProcessId() };
        let sid = process_user_sid_string(pid).expect("current user SID must resolve");
        assert!(sid.starts_with("S-1-"), "unexpected SID: {sid}");
        assert!(same_user_as_current(pid));
        assert!(!same_user_as_current(0));
        assert!(current_user_sd().is_some());
    }

    #[test]
    fn wide_z_and_utf16_bounds() {
        let w = wide_z("Colorway");
        assert_eq!(*w.last().unwrap(), 0);
        assert_eq!(utf16_z(&w), "Colorway");
        assert_eq!(unsafe { utf16_ptr_bounded(std::ptr::null(), 10) }, "");
        assert_eq!(unsafe { utf16_ptr_bounded(w.as_ptr(), 5) }, "Color");
    }
}
