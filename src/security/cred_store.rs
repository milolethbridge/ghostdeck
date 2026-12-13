//! Native Windows Credential Manager (DPAPI-backed) secret storage.
//!
//! Stores host/group passwords and key passphrases strictly inside the current
//! Windows user's Credential Vault (`CRED_TYPE_GENERIC`), never in plaintext files.

use anyhow::{Context, Result};

#[cfg(windows)]
mod win_impl {
    use std::ptr;

    use anyhow::{Result, bail};
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    };

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn save_secret(target: &str, username: &str, secret: &str) -> Result<()> {
        let mut target_w = to_wide(target);
        let mut user_w = to_wide(username);
        let mut blob = secret.as_bytes().to_vec();

        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: target_w.as_mut_ptr(),
            Comment: ptr::null_mut(),
            LastWritten: unsafe { std::mem::zeroed() },
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: ptr::null_mut(),
            TargetAlias: ptr::null_mut(),
            UserName: user_w.as_mut_ptr(),
        };

        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            bail!("Windows CredWriteW failed for target '{target}'");
        }
        Ok(())
    }

    pub fn read_secret(target: &str) -> Result<Option<String>> {
        let target_w = to_wide(target);
        let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
        let ok = unsafe { CredReadW(target_w.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
        if ok == 0 || cred_ptr.is_null() {
            return Ok(None);
        }
        let secret = unsafe {
            let cred = &*cred_ptr;
            let bytes = if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
            };
            let s = String::from_utf8_lossy(bytes).into_owned();
            CredFree(cred_ptr as *const _);
            s
        };
        Ok(Some(secret))
    }

    pub fn delete_secret(target: &str) -> Result<()> {
        let target_w = to_wide(target);
        unsafe {
            let _ = CredDeleteW(target_w.as_ptr(), CRED_TYPE_GENERIC, 0);
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod win_impl {
    use anyhow::Result;

    pub fn save_secret(_target: &str, _username: &str, _secret: &str) -> Result<()> {
        Ok(())
    }

    pub fn read_secret(_target: &str) -> Result<Option<String>> {
        Ok(None)
    }

    pub fn delete_secret(_target: &str) -> Result<()> {
        Ok(())
    }
}

pub fn save_password(credential_key: &str, username: &str, password: &str) -> Result<()> {
    win_impl::save_secret(credential_key, username, password)
        .with_context(|| format!("storing credential {credential_key}"))
}

pub fn read_password(credential_key: &str) -> Result<Option<String>> {
    win_impl::read_secret(credential_key)
}

pub fn delete_password(credential_key: &str) -> Result<()> {
    win_impl::delete_secret(credential_key)
}

pub fn has_password(credential_key: &str) -> bool {
    matches!(read_password(credential_key), Ok(Some(s)) if !s.is_empty())
}
