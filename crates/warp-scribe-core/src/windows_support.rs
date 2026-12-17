//! Small, headless Win32 helpers shared by the Windows platform ports.
//!
//! This module is compiled only on Windows. It owns the two pieces of
//! platform security that every private Warp Scribe file relies on:
//!
//! * an owner-only, protected DACL for the private data folder, the API key,
//!   recordings and the IPC/lock files; and
//! * DPAPI (current-user) protection for the API key at rest.
//!
//! No function here logs a secret or returns one in an error message.

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;

/// The prefix stored before a DPAPI-protected API key. It lets a corrupt or
/// plaintext foreign file fail closed instead of being treated as a valid key.
pub const SECRET_MAGIC: &[u8] = b"WARP-SCRIBE-DPAPI-1\n";
/// Additional application entropy mixed into DPAPI. This is not a secret; it
/// binds the blob to Warp Scribe's key-storage purpose.
const SECRET_ENTROPY: &[u8] = b"warp-scribe/api-key/v1";

fn wide(path: &Path) -> Vec<u16> {
    let mut units: Vec<u16> = path.as_os_str().encode_wide().collect();
    units.push(0);
    units
}

fn windows_error(context: &str, error: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("{context}: {error}"))
}

/// Replace a path's DACL with the protected DACL described by `sddl`.
fn set_dacl_sddl(path: &Path, sddl_text: &str) -> io::Result<()> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
    };
    use windows::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, OBJECT_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    };
    use windows::core::PCWSTR;

    let sddl: Vec<u16> = sddl_text.encode_utf16().chain(std::iter::once(0)).collect();
    let path = wide(path);

    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            1,
            &mut descriptor,
            None,
        )
        .map_err(|error| windows_error("cannot build the private security descriptor", error))?;
        if descriptor.0.is_null() {
            return Err(io::Error::other("the private security descriptor is empty"));
        }

        let result = (|| -> io::Result<()> {
            let mut present = windows::core::BOOL::default();
            let mut dacl: *mut ACL = std::ptr::null_mut();
            let mut defaulted = windows::core::BOOL::default();
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
                .map_err(|error| windows_error("cannot read the private DACL", error))?;
            if !present.as_bool() || dacl.is_null() {
                return Err(io::Error::other(
                    "the private security descriptor has no DACL",
                ));
            }
            let info: OBJECT_SECURITY_INFORMATION =
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
            // `SetNamedSecurityInfoW` takes owner, group, DACL, SACL in that
            // order. Passing the DACL in the SACL slot sets a NULL DACL, which
            // would grant Everyone full access; keep the DACL third.
            let status = SetNamedSecurityInfoW(
                PCWSTR(path.as_ptr()),
                SE_FILE_OBJECT,
                info,
                None,
                None,
                Some(dacl as *const ACL),
                None,
            );
            if status.is_ok() {
                Ok(())
            } else {
                Err(windows_error(
                    "cannot set the owner-only DACL",
                    windows::core::Error::from(status),
                ))
            }
        })();
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        result
    }
}

/// Apply an owner-only protected DACL. Directories inherit the ACE to new
/// children; files receive a single full-control ACE for Owner Rights. The
/// explicit protected flag stops permissive parent ACEs from being inherited.
pub fn apply_owner_only_acl(path: &Path, directory: bool) -> io::Result<()> {
    let sddl = if directory {
        "D:P(A;OICI;FA;;;OW)"
    } else {
        "D:P(A;;FA;;;OW)"
    };
    set_dacl_sddl(path, sddl)
}

/// Test-only hook for writing a non-private DACL to a scratch file so the
/// privacy warnings can be exercised without touching any real user data.
#[cfg(test)]
pub(crate) fn set_acl_sddl_for_test(path: &Path, sddl: &str) -> io::Result<()> {
    set_dacl_sddl(path, sddl)
}

/// Read a path's DACL as SDDL for diagnostics/tests. The returned string is a
/// descriptor, never file contents, so callers may log it safely.
pub fn acl_sddl(path: &Path) -> io::Result<String> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
    use windows::core::PCWSTR;

    let path = wide(path);
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        let status = GetNamedSecurityInfoW(
            PCWSTR(path.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            &mut descriptor,
        );
        if !status.is_ok() {
            return Err(windows_error(
                "cannot read the DACL",
                windows::core::Error::from(status),
            ));
        }
        let result = (|| -> io::Result<String> {
            let mut raw = windows::core::PWSTR::null();
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                1,
                DACL_SECURITY_INFORMATION,
                &mut raw,
                None,
            )
            .map_err(|error| windows_error("cannot format the DACL", error))?;
            if raw.0.is_null() {
                return Err(io::Error::other("the formatted DACL is empty"));
            }
            let text = raw.to_string().map_err(|error| {
                let _ = LocalFree(Some(HLOCAL(raw.0 as *mut c_void)));
                windows_error("the DACL is not valid UTF-16", error)
            });
            let _ = LocalFree(Some(HLOCAL(raw.0 as *mut c_void)));
            text
        })();
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        result
    }
}

/// True when `path` carries the owner-only protected DACL written by
/// [`apply_owner_only_acl`]. Missing/unreadable paths return false.
pub fn has_owner_only_acl(path: &Path, directory: bool) -> bool {
    let Ok(actual) = acl_sddl(path) else {
        return false;
    };
    is_owner_only_sddl(&actual, directory)
}

/// Parse the DACL SDDL Windows reports after [`apply_owner_only_acl`].
///
/// Windows may add the `AI` control flag (`D:PAI`) even when the DACL is
/// protected, and orders ACE flags as two-letter pairs (`OICI`). Accept only a
/// protected DACL with exactly one full-control allow ACE for Owner Rights
/// (`OW`), with directory inheritance for directories and none for files.
fn is_owner_only_sddl(actual: &str, directory: bool) -> bool {
    let Some(rest) = actual.strip_prefix("D:") else {
        return false;
    };
    let Some(open) = rest.find('(') else {
        return false;
    };
    let controls = &rest[..open];
    if controls.is_empty()
        || !controls.chars().all(|flag| matches!(flag, 'P' | 'A' | 'I'))
        || !controls.contains('P')
    {
        return false;
    }
    let aces = &rest[open..];
    let mut count = 0usize;
    let mut remaining = aces;
    while !remaining.is_empty() {
        let Some(body) = remaining.strip_prefix('(') else {
            return false;
        };
        let Some(end) = body.find(')') else {
            return false;
        };
        let ace = &body[..end];
        let fields: Vec<&str> = ace.split(';').collect();
        if fields.len() != 6 {
            return false;
        }
        // type; flags; rights; object GUID; inherit GUID; trustee
        if fields[0] != "A"
            || fields[2] != "FA"
            || fields[5] != "OW"
            || !fields[3].is_empty()
            || !fields[4].is_empty()
        {
            return false;
        }
        let flags = fields[1];
        if !flags.len().is_multiple_of(2) {
            return false;
        }
        let mut has_object_inherit = false;
        let mut has_container_inherit = false;
        for pair in flags.as_bytes().as_chunks::<2>().0 {
            match pair {
                b"OI" => has_object_inherit = true,
                b"CI" => has_container_inherit = true,
                _ => return false,
            }
        }
        if directory {
            if !(has_object_inherit && has_container_inherit) {
                return false;
            }
        } else if has_object_inherit || has_container_inherit {
            return false;
        }
        count += 1;
        remaining = &body[end + 1..];
    }
    count == 1
}

/// Protect a small secret for the current Windows user with DPAPI. The result
/// carries [`SECRET_MAGIC`] followed by the DPAPI blob.
pub fn protect_secret(plaintext: &[u8]) -> io::Result<Vec<u8>> {
    let blob = dpapi(true, plaintext, SECRET_ENTROPY)?;
    let mut out = Vec::with_capacity(SECRET_MAGIC.len() + blob.len());
    out.extend_from_slice(SECRET_MAGIC);
    out.extend_from_slice(&blob);
    Ok(out)
}

/// Decrypt a blob produced by [`protect_secret`]. Invalid, truncated or
/// foreign blobs fail closed; errors never include decrypted bytes.
pub fn unprotect_secret(protected: &[u8]) -> io::Result<Vec<u8>> {
    let Some(blob) = protected.strip_prefix(SECRET_MAGIC) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the API key file is not a protected Warp Scribe key",
        ));
    };
    dpapi(false, blob, SECRET_ENTROPY)
}

fn dpapi(protect: bool, input: &[u8], entropy_bytes: &[u8]) -> io::Result<Vec<u8>> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    let data = CRYPT_INTEGER_BLOB {
        cbData: input.len().try_into().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the secret is too large to protect",
            )
        })?,
        pbData: input.as_ptr() as *mut u8,
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: entropy_bytes
            .len()
            .try_into()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the entropy is too large"))?,
        pbData: entropy_bytes.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let result = if protect {
            CryptProtectData(
                &data,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &data,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if let Err(error) = result {
            return Err(windows_error(
                if protect {
                    "DPAPI could not protect the API key"
                } else {
                    "DPAPI could not decrypt the API key for this user"
                },
                error,
            ));
        }
        let bytes = if output.pbData.is_null() || output.cbData == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
        };
        let _ = LocalFree(Some(HLOCAL(output.pbData as *mut c_void)));
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_only_acl_is_protected_and_blocks_inheriting_other_principals() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("private");
        std::fs::create_dir(&folder).unwrap();
        assert!(
            !has_owner_only_acl(&folder, true),
            "a fresh directory must not look private: {:?}",
            acl_sddl(&folder)
        );
        apply_owner_only_acl(&folder, true).unwrap();
        assert!(
            has_owner_only_acl(&folder, true),
            "directory ACL: {:?}",
            acl_sddl(&folder)
        );
        let directory_sddl = acl_sddl(&folder).unwrap();
        assert!(directory_sddl.starts_with("D:P"), "{directory_sddl}");
        assert!(
            directory_sddl.contains("(A;OICI;FA;;;OW)"),
            "{directory_sddl}"
        );
        for permissive in [";WD)", ";BU)", ";AU)", ";S-1-1-0)", ";BA)", ";SY)"] {
            assert!(
                !directory_sddl.contains(permissive),
                "private directory ACE leaked {permissive}: {directory_sddl}"
            );
        }

        // New children inherit only the owner-rights ACE, and tightening the
        // child makes that DACL explicitly protected.
        let inherited = folder.join("inherited.txt");
        std::fs::write(&inherited, b"sample").unwrap();
        let inherited_sddl = acl_sddl(&inherited).unwrap();
        assert!(
            inherited_sddl.contains("(A;ID;FA;;;OW)"),
            "{inherited_sddl}"
        );
        for permissive in [";WD)", ";BU)", ";AU)", ";S-1-1-0)", ";BA)", ";SY)"] {
            assert!(
                !inherited_sddl.contains(permissive),
                "inherited child ACE leaked {permissive}: {inherited_sddl}"
            );
        }
        apply_owner_only_acl(&inherited, false).unwrap();
        assert!(
            has_owner_only_acl(&inherited, false),
            "inherited file ACL: {:?}",
            acl_sddl(&inherited)
        );

        let file = folder.join("secret.txt");
        std::fs::write(&file, b"sample").unwrap();
        apply_owner_only_acl(&file, false).unwrap();
        assert!(
            has_owner_only_acl(&file, false),
            "file ACL: {:?}",
            acl_sddl(&file)
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"sample");
        assert!(!has_owner_only_acl(&folder, false));
        assert!(!has_owner_only_acl(&file, true));
        assert!(!has_owner_only_acl(&folder.join("missing"), true));
    }

    #[test]
    fn owner_only_sddl_parser_rejects_permissive_or_unprotected_descriptors() {
        assert!(is_owner_only_sddl("D:PAI(A;OICI;FA;;;OW)", true));
        assert!(is_owner_only_sddl("D:P(A;OICI;FA;;;OW)", true));
        assert!(is_owner_only_sddl("D:PAI(A;;FA;;;OW)", false));
        assert!(!is_owner_only_sddl("D:P(A;ID;FA;;;OW)", false));

        // Unprotected (AI only), permissive trustees, extra ACEs, partial
        // rights and wrong inheritance are all refused.
        assert!(!is_owner_only_sddl("D:AI(A;ID;FA;;;OW)", false));
        assert!(!is_owner_only_sddl("D:PAI(A;OICI;FA;;;OW)", false));
        assert!(!is_owner_only_sddl("D:PAI(A;;FA;;;OW)", true));
        assert!(!is_owner_only_sddl("D:PAI(A;;FA;;;WD)", false));
        assert!(!is_owner_only_sddl("D:PAI(A;;FR;;;OW)", false));
        assert!(
            !is_owner_only_sddl("D:PAI(A;;FA;;;OW)(A;;FA;;;WD)", false),
            "an extra permissive ACE must be refused"
        );
        assert!(!is_owner_only_sddl("D:PAINO_ACCESS_CONTROL", false));
        assert!(!is_owner_only_sddl("D:PAI(A;;FA;;;S-1-3-4)", false));
        assert!(!is_owner_only_sddl("", false));
    }

    #[test]
    fn dpapi_round_trip_never_stores_the_plaintext() {
        let plaintext = b"fake-key-for-unit-test";
        let protected = protect_secret(plaintext).unwrap();
        assert!(protected.starts_with(SECRET_MAGIC));
        assert!(
            !protected
                .windows(plaintext.len())
                .any(|window| window == plaintext)
        );
        assert_eq!(unprotect_secret(&protected).unwrap(), plaintext);
        assert!(unprotect_secret(b"foreign plaintext").is_err());
        assert!(unprotect_secret(&protected[..protected.len() - 3]).is_err());
        assert!(unprotect_secret(SECRET_MAGIC).is_err());
    }

    #[test]
    fn dpapi_refuses_tampered_and_other_purpose_blobs_without_echoing_plaintext() {
        let plaintext = b"fake-key-for-unit-test";
        let protected = protect_secret(plaintext).unwrap();
        let mut tampered = protected.clone();
        let midpoint = SECRET_MAGIC.len() + (tampered.len() - SECRET_MAGIC.len()) / 2;
        tampered[midpoint] ^= 0x40;
        let error = unprotect_secret(&tampered).unwrap_err();
        assert!(!error.to_string().contains("fake-key-for-unit-test"));

        // A blob protected for another purpose/entropy (the analogue of a
        // blob a different user or application would produce) fails closed
        // even when the Warp Scribe magic prefix is present.
        let foreign = dpapi(true, plaintext, b"another-purpose").unwrap();
        let mut foreign_with_magic = SECRET_MAGIC.to_vec();
        foreign_with_magic.extend_from_slice(&foreign);
        let error = unprotect_secret(&foreign_with_magic).unwrap_err();
        assert!(!error.to_string().contains("fake-key-for-unit-test"));
        assert!(!format!("{error:?}").contains("fake-key-for-unit-test"));
        assert!(
            !foreign
                .windows(plaintext.len())
                .any(|window| window == plaintext)
        );
    }

    #[cfg(test)]
    #[test]
    fn test_only_acl_hook_can_loosen_a_scratch_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("scratch.txt");
        std::fs::write(&file, b"scratch").unwrap();
        apply_owner_only_acl(&file, false).unwrap();
        assert!(has_owner_only_acl(&file, false));
        set_acl_sddl_for_test(&file, "D:P(A;;FA;;;WD)").unwrap();
        assert!(!has_owner_only_acl(&file, false));
    }
}
