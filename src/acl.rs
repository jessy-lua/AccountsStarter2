//! Makes sure the shared Steam configuration files are accessible for every
//! Windows user.
//!
//! The accounts run as their own Windows user (`b_<login>`). That user has to
//! be able to **read** `config\loginusers.vdf` and `config\config.vdf` — if
//! one of these files carries a restrictive ACL (for example only the admin
//! who created it), Steam running as `b_<login>` cannot read the account list
//! and drops to the login window instead of logging the account in
//! automatically. (That was exactly the blocker behind the "login window
//! forever" bug — see HANDOFF.md §12.)
//!
//! Before a launch this module checks the ACL of the file and, when "Everyone"
//! does not have access, adds an *"Everyone: full control"* entry. It uses the
//! native Windows ACL APIs only — **no helper process is started**:
//!
//! * `GetNamedSecurityInfoW` reads the current DACL,
//! * `SetEntriesInAclW` merges the new entry into it (the other principals
//!   keep their entries),
//! * `SetNamedSecurityInfoW` applies the result.
//!
//! The process must be allowed to change the DACL — it runs elevated, which is
//! the case for this program.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW, EXPLICIT_ACCESS_W,
    NO_MULTIPLE_TRUSTEE, SET_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP,
    TRUSTEE_W,
};
use windows::Win32::Security::{
    CreateWellKnownSid, EqualSid, WinWorldSid, ACL, DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SUB_CONTAINERS_AND_OBJECTS_INHERIT,
};

/// What happened for one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AclState {
    /// "Everyone" already had access — nothing was changed.
    Ok,
    /// "Everyone" had no access — the entry was added.
    Fixed,
}

/// `FILE_ALL_ACCESS` — full control (what [`ensure_everyone_access`] grants).
const FILE_ALL_ACCESS: u32 = 0x001F_01FF;

/// `FILE_GENERIC_READ | FILE_GENERIC_EXECUTE` — read and run only. Used for
/// the helper exe copy: the `b_<login>` users must be able to start it, not
/// to modify it.
pub const READ_EXECUTE_ACCESS: u32 = 0x1200A9;

/// Makes sure `path` can be accessed by "Everyone" (and therefore by the
/// `b_<login>` account users) with full control.
///
/// Returns [`AclState::Ok`] when nothing had to be changed, [`AclState::Fixed`]
/// when the DACL was extended, or an error when the check/fix failed (the
/// caller decides how loud to be about it).
pub fn ensure_everyone_access(path: &Path) -> Result<AclState, String> {
    ensure_everyone_rights(path, FILE_ALL_ACCESS)
}

/// The same as [`ensure_everyone_access`], but with a specific access mask
/// (`rights`, for example [`READ_EXECUTE_ACCESS`]). Entries of other
/// principals are kept; an existing "Everyone" entry is replaced by
/// `rights`. The check treats "Everyone" as already covered only when an
/// allow-entry with at least `rights` is there (and no deny-entry is).
pub fn ensure_everyone_rights(path: &Path, rights: u32) -> Result<AclState, String> {
    if !path.exists() {
        // Nothing to protect yet — a later write creates it with the default
        // (inherited) ACL of the directory.
        return Ok(AclState::Ok);
    }

    // The path as a wide, NUL-terminated string (the APIs take a PCWSTR).
    let name_wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let name = PCWSTR(name_wide.as_ptr());

    unsafe {
        // The "Everyone" SID (S-1-1-0). 68 bytes are enough for any SID.
        let mut sid_buf = [0u8; 68];
        let mut sid_len = sid_buf.len() as u32;
        let everyone = PSID(sid_buf.as_mut_ptr().cast::<c_void>());
        CreateWellKnownSid(WinWorldSid, None, Some(everyone), &mut sid_len)
            .map_err(|e| format!("CreateWellKnownSid failed: {e}"))?;

        // --- the check: read the current DACL -------------------------------
        let mut old_dacl: *mut ACL = ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let status = GetNamedSecurityInfoW(
            name,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut old_dacl),
            None,
            &mut sd,
        );
        if status.0 != 0 {
            return Err(format!("GetNamedSecurityInfoW failed (error {})", status.0));
        }

        let already_ok = dacl_allows_everyone(old_dacl, everyone, rights);
        if already_ok {
            // The descriptor owns `old_dacl`; it is not needed any more.
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            return Ok(AclState::Ok);
        }

        // --- the fix: add "Everyone: <rights>" -------------------------------
        // `SET_ACCESS` replaces an existing "Everyone" entry instead of
        // stacking duplicates; every other principal keeps its entry.
        let entry = EXPLICIT_ACCESS_W {
            grfAccessPermissions: rights,
            grfAccessMode: SET_ACCESS,
            grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: ptr::null_mut(),
                MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                ptstrName: PWSTR(everyone.0.cast::<u16>()),
            },
        };
        let mut new_dacl: *mut ACL = ptr::null_mut();
        let status = SetEntriesInAclW(
            Some(std::slice::from_ref(&entry)),
            if old_dacl.is_null() {
                None
            } else {
                Some(old_dacl)
            },
            &mut new_dacl,
        );
        // The merge is done; the old descriptor (and with it `old_dacl`)
        // is not needed any more.
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        if status.0 != 0 {
            return Err(format!("SetEntriesInAclW failed (error {})", status.0));
        }

        let status = SetNamedSecurityInfoW(
            name,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(new_dacl),
            None,
        );
        let _ = LocalFree(Some(HLOCAL(new_dacl.cast::<c_void>())));
        if status.0 != 0 {
            return Err(format!("SetNamedSecurityInfoW failed (error {})", status.0));
        }

        Ok(AclState::Fixed)
    }
}

/// Walks the DACL and reports whether the *access-allowed* entries for
/// `everyone` together grant `rights` and no *access-denied* entry for
/// `everyone` denies any of them. (ACE type 0 = allow, 1 = deny — inherited
/// entries carry the same types, the inheritance is in the flags byte.)
///
/// Layout (Win32): the ACL header holds the ACE count as a `u16` at offset 4
/// and the ACEs start at offset 8. Every ACE begins with its type (1 byte),
/// flags (1 byte) and size (u16 at offset 2); an access-allowed ACE carries
/// its mask at offset 4 and the SID at offset 8.
unsafe fn dacl_allows_everyone(dacls: *mut ACL, everyone: PSID, rights: u32) -> bool {
    if dacls.is_null() {
        return false;
    }
    let base = dacls as *const u8;
    let ace_count = *(base.add(4) as *const u16) as usize;
    let mut ace = base.add(8);
    let mut allowed = 0_u32;
    for _ in 0..ace_count {
        let ace_type = *ace;
        let ace_size = *(ace.add(2) as *const u16) as usize;
        if ace_size < 8 {
            break; // malformed — stop rather than walk out of the buffer
        }
        if ace_type == 0 || ace_type == 1 {
            let sid = PSID(ace.add(8).cast_mut().cast::<c_void>());
            if EqualSid(everyone, sid).is_ok() {
                if ace_type == 1 {
                    return false; // deny wins
                }
                allowed |= *(ace.add(4) as *const u32);
            }
        }
        ace = ace.add(ace_size);
    }
    (allowed & rights) == rights
}
