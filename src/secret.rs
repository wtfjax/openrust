//! Secrets at rest, encrypted for the signed-in Windows user (DPAPI), as
//! OpenBot encrypts them with Electron's safeStorage.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

#[cfg(windows)]
mod dpapi {
    #[repr(C)]
    pub struct Blob {
        pub len: u32,
        pub data: *mut u8,
    }
    #[link(name = "crypt32")]
    unsafe extern "system" {
        pub fn CryptProtectData(
            input: *const Blob,
            description: *const u16,
            entropy: *const Blob,
            reserved: *const core::ffi::c_void,
            prompt: *const core::ffi::c_void,
            flags: u32,
            output: *mut Blob,
        ) -> i32;
        pub fn CryptUnprotectData(
            input: *const Blob,
            description: *mut *mut u16,
            entropy: *const Blob,
            reserved: *const core::ffi::c_void,
            prompt: *const core::ffi::c_void,
            flags: u32,
            output: *mut Blob,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn LocalFree(memory: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }
    pub const UI_FORBIDDEN: u32 = 1;

    pub fn run(bytes: &[u8], protect: bool) -> Option<Vec<u8>> {
        let input = Blob {
            len: bytes.len() as u32,
            data: bytes.as_ptr() as *mut u8,
        };
        let mut output = Blob {
            len: 0,
            data: std::ptr::null_mut(),
        };
        let (none, no_blob) = (std::ptr::null(), std::ptr::null::<Blob>());
        // SAFETY: the input blob points at `bytes`, alive for the call; on success
        // Windows allocates `output`, which is copied and then freed with LocalFree.
        unsafe {
            let ok = if protect {
                CryptProtectData(
                    &input,
                    std::ptr::null(),
                    no_blob,
                    none,
                    none,
                    UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    no_blob,
                    none,
                    none,
                    UI_FORBIDDEN,
                    &mut output,
                )
            };
            if ok == 0 || output.data.is_null() {
                return None;
            }
            let out = std::slice::from_raw_parts(output.data, output.len as usize).to_vec();
            LocalFree(output.data.cast());
            Some(out)
        }
    }
}

/// Encrypts a secret; base64 text to store.
pub fn protect(secret: &str) -> Option<String> {
    #[cfg(windows)]
    return dpapi::run(secret.as_bytes(), true).map(|b| STANDARD.encode(b));
    #[cfg(not(windows))]
    return Some(STANDARD.encode(secret.as_bytes()));
}

pub fn unprotect(stored: &str) -> Option<String> {
    let bytes = STANDARD.decode(stored).ok()?;
    #[cfg(windows)]
    return dpapi::run(&bytes, false).and_then(|b| String::from_utf8(b).ok());
    #[cfg(not(windows))]
    return String::from_utf8(bytes).ok();
}

#[cfg(test)]
mod tests {
    #[test]
    fn round_trip() {
        let stored = super::protect("token-123").unwrap();
        assert_ne!(stored, "token-123");
        assert_eq!(super::unprotect(&stored).as_deref(), Some("token-123"));
    }
}
