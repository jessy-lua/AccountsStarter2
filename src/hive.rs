//! Per-account Windows user registry handling — implemented entirely with
//! Win32 API calls from this process.
//!
//! No helper processes are spawned: no `reg.exe`, no `cmd.exe`, no batch
//! files. Everything (privilege enabling, SID lookup, profile creation,
//! hive load / write / unload) happens in-process.
//!
//! The goal is to place `AutoLoginUser` into the *own* HKCU hive of the
//! per-account OS user (`b_<login>`), so Steam pre-fills that account when it
//! starts under that user.

use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_NOT_ALL_ASSIGNED, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupAccountNameW, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, PSID,
    SE_PRIVILEGE_ENABLED, SID_NAME_USE, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegLoadKeyW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, RegUnLoadKeyW, HKEY, HKEY_USERS, KEY_READ, KEY_WRITE, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

// `userenv.dll!CreateProfile` — creates the profile directory and the
// `NTUSER.DAT` hive for a user.
//
// This is an in-process API call (no helper process is spawned). It is the
// same call the original C# tool made.
//
//     int CreateProfile(
//         LPCWSTR pszUserSid,
//         LPCWSTR pszUserName,
//         LPWSTR  pszProfilePath,
//         DWORD   cchProfilePath);
//
// Returns 0 on success.
#[link(name = "userenv")]
extern "system" {
    fn CreateProfile(
        pszUserSid: PCWSTR,
        pszUserName: PCWSTR,
        pszProfilePath: PWSTR,
        cchProfilePath: u32,
    ) -> i32;
}

/// Registry path of the Steam key inside a user's HKCU.
const STEAM_KEY_PATH: &str = "Software\\Valve\\Steam";
/// Registry value that tells Steam which account to pre-fill.
const AUTO_LOGIN_VALUE: &str = "AutoLoginUser";
/// Registry value that tells Steam to remember the account (and its
/// password) — it is a `REG_DWORD` with the value `1`.
const REMEMBER_PASSWORD_VALUE: &str = "RememberPassword";

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ----------------------------------------------------------------------------
// Privileges
// ----------------------------------------------------------------------------

/// Enables a single privilege (e.g. `SeRestorePrivilege`) on our own process
/// token.
///
/// `AdjustTokenPrivileges` reports success even when the privilege could not
/// be assigned (it sets `ERROR_NOT_ALL_ASSIGNED` instead), so we check the
/// last error explicitly.
///
/// Returns `Ok(())` on success, or the reason it failed.
pub fn enable_privilege(name: &str) -> Result<(), String> {
    let mut token = windows::Win32::Foundation::HANDLE(std::ptr::null_mut());
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
    }
    .is_err()
    {
        return Err(format!(
            "OpenProcessToken failed: error {}",
            unsafe { GetLastError() }.0
        ));
    }

    // The privilege name is looked up directly — a hard coded list of names
    // would only be one more place where a typo could sneak in.
    let name_wide = to_wide(name);
    let mut luid = LUID::default();
    if unsafe {
        LookupPrivilegeValueW(
            PCWSTR::null(),
            PCWSTR::from_raw(name_wide.as_ptr()),
            &mut luid,
        )
    }
    .is_err()
    {
        let _ = unsafe { CloseHandle(token) };
        return Err(format!("{name} is not known to this system"));
    }

    let tp = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    let result = unsafe {
        AdjustTokenPrivileges(
            token,
            false,
            Some(&tp),
            std::mem::size_of::<TOKEN_PRIVILEGES>() as u32,
            None,
            None,
        )
    };
    // The call succeeds even if the privilege is not held — the error code
    // tells the real story.
    let last_error = unsafe { GetLastError() };
    let _ = unsafe { CloseHandle(token) };

    if result.is_err() {
        return Err(format!(
            "AdjustTokenPrivileges({name}) failed: error {}",
            last_error.0
        ));
    }
    if last_error == ERROR_NOT_ALL_ASSIGNED {
        return Err(format!(
            "{name} is not assigned to this token (run the app as administrator)"
        ));
    }
    Ok(())
}

/// Enables the privileges needed to work with another user's registry hive.
///
/// `SeRestorePrivilege` and `SeBackupPrivilege` are what
/// `RegLoadKeyW`/`RegUnLoadKeyW` and `CreateProfile` need — they are held
/// by an administrator token.
///
/// `SeIncreaseQuotaPrivilege` is only needed to grow an existing profile
/// directory, so it is not fatal if it is missing.
///
/// `SeCreateTokenPrivilege` is **not** used: it is held by LocalSystem only
/// (not by an administrator token) and neither `CreateProfile` nor
/// `RegLoadKeyW` needs it. Asking for it would abort the whole offline
/// path with `ERROR_NOT_ALL_ASSIGNED`.
fn enable_hive_privileges() -> Result<(), String> {
    enable_privilege("SeRestorePrivilege")?;
    enable_privilege("SeBackupPrivilege")?;
    // Not strictly required — a missing privilege must not abort the
    // offline path.
    if let Err(e) = enable_privilege("SeIncreaseQuotaPrivilege") {
        crate::logging::debug(format!("{e} (ignored)"));
    }
    Ok(())
}

/// Enables `SeDebugPrivilege`.
///
/// This is needed to open the CS2 processes of the *other* accounts: their
/// handles may only be duplicated with `PROCESS_DUP_HANDLE` if we have the
/// debug privilege (the processes belong to a different user).
///
/// The privilege is only available in an elevated (administrator) token, so
/// the failure is reported but not fatal.
pub fn enable_debug_privilege() -> Result<(), String> {
    enable_privilege("SeDebugPrivilege")
}

// ----------------------------------------------------------------------------
// SID helpers
// ----------------------------------------------------------------------------

/// Looks up the binary SID of a local account.
///
/// Note: on this Windows build `LookupAccountNameW` dereferences the
/// "referenced domain name" buffer and the `peUse` out-parameter even when
/// the caller only wants the SID — passing NULL for them crashes. We
/// therefore always pass real buffers.
fn lookup_account_sid(account: &str) -> Option<Vec<u8>> {
    let name = to_wide(account);

    // First call: ask for the required buffer size.
    let mut needed: u32 = 0;
    let mut domain = vec![0u16; 256];
    let mut domain_len: u32 = 256;
    let mut use_type: SID_NAME_USE = SID_NAME_USE(0);
    let _ = unsafe {
        LookupAccountNameW(
            PCWSTR::null(),
            PCWSTR::from_raw(name.as_ptr()),
            None,
            &mut needed,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_len,
            &mut use_type,
        )
    };
    if needed == 0 {
        return None;
    }

    // Second call: fetch the SID itself.
    let mut buffer = vec![0u64; 16]; // 128 bytes, 8-byte aligned
    let mut buffer_len: u32 = (buffer.len() * 8) as u32;
    let mut domain = vec![0u16; 256];
    let mut domain_len: u32 = 256;
    let mut use_type: SID_NAME_USE = SID_NAME_USE(0);
    let ok = unsafe {
        LookupAccountNameW(
            PCWSTR::null(),
            PCWSTR::from_raw(name.as_ptr()),
            Some(PSID(buffer.as_mut_ptr() as *mut c_void)),
            &mut buffer_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_len,
            &mut use_type,
        )
    };
    if ok.is_err() {
        return None;
    }

    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(buffer.as_ptr() as *const u8, buffer_len as usize) };
    Some(bytes.to_vec())
}

/// Formats a binary SID as the usual `S-1-5-21-...` string.
fn format_sid(sid: &[u8]) -> Option<String> {
    if sid.len() < 8 {
        return None;
    }
    let revision = sid[0];
    let sub_count = sid[1] as usize;

    // IdentifierAuthority is 6 bytes, big endian. The common case is a 32 bit
    // value in the last 4 bytes.
    let authority: u64 = if sid[2] == 0 && sid[3] == 0 {
        u32::from_be_bytes([sid[4], sid[5], sid[6], sid[7]]) as u64
    } else {
        let mut v: u64 = 0;
        for b in &sid[2..8] {
            v = (v << 8) | *b as u64;
        }
        v
    };

    let mut out = format!("S-{revision}-{authority}");
    let mut offset = 8;
    for _ in 0..sub_count {
        if offset + 4 > sid.len() {
            return None;
        }
        let value = u32::from_le_bytes([
            sid[offset],
            sid[offset + 1],
            sid[offset + 2],
            sid[offset + 3],
        ]);
        out.push('-');
        out.push_str(&value.to_string());
        offset += 4;
    }
    Some(out)
}

/// Returns the textual SID of a local account, if it exists.
pub fn account_sid(account: &str) -> Option<String> {
    format_sid(&lookup_account_sid(account)?)
}

// ----------------------------------------------------------------------------
// Registry helpers
// ----------------------------------------------------------------------------

/// Opens (or creates) `subkey` below `root`, walking/creating every missing
/// path component. Returns the handle of the deepest key.
fn open_or_create_key(root: HKEY, subkey: &str) -> Result<HKEY, u32> {
    let mut current = root;
    let mut owned = false;

    for component in subkey.split('\\').filter(|c| !c.is_empty()) {
        let name = to_wide(component);
        let mut next = HKEY(std::ptr::null_mut());

        let open_result = unsafe {
            RegOpenKeyExW(
                current,
                PCWSTR::from_raw(name.as_ptr()),
                None,
                KEY_WRITE,
                &mut next,
            )
        };
        if open_result.0 != 0 {
            let create_result = unsafe {
                RegCreateKeyExW(
                    current,
                    PCWSTR::from_raw(name.as_ptr()),
                    None,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_WRITE,
                    None,
                    &mut next,
                    None,
                )
            };
            if create_result.0 != 0 {
                if owned {
                    let _ = unsafe { RegCloseKey(current) };
                }
                return Err(create_result.0);
            }
        }

        if owned {
            let _ = unsafe { RegCloseKey(current) };
        }
        current = next;
        owned = true;
    }

    Ok(current)
}

/// Reads a `REG_SZ` value from an open key.
fn read_string_value(key: HKEY, value_name: &str) -> Option<String> {
    let name = to_wide(value_name);

    // First ask for the size of the value.
    let mut size: u32 = 0;
    let mut type_id = REG_VALUE_TYPE(0);
    let size_result = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR::from_raw(name.as_ptr()),
            None,
            Some(&mut type_id),
            None,
            Some(&mut size),
        )
    };
    if size_result.0 != 0 || size == 0 {
        return None;
    }

    // A REG_SZ is a UTF-16 string.
    let mut buffer = vec![0u8; size as usize];
    let mut read_size = size;
    let read_result = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR::from_raw(name.as_ptr()),
            None,
            Some(&mut type_id),
            Some(buffer.as_mut_ptr()),
            Some(&mut read_size),
        )
    };
    if read_result.0 != 0 {
        return None;
    }

    // The value is a UTF-16 string (little endian).
    let bytes = &buffer[..read_size as usize];
    let mut chars: Vec<u16> = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        chars.push(u16::from_le_bytes([pair[0], pair[1]]));
    }
    let end = chars.iter().position(|c| *c == 0).unwrap_or(chars.len());
    Some(String::from_utf16_lossy(&chars[..end]))
}

/// Reads a `REG_DWORD` value from an open key.
fn read_dword_value(key: HKEY, value_name: &str) -> Option<u32> {
    let name = to_wide(value_name);
    let mut value: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let mut type_id = REG_VALUE_TYPE(0);
    let read_result = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR::from_raw(name.as_ptr()),
            None,
            Some(&mut type_id),
            Some(&mut value as *mut u32 as *mut u8),
            Some(&mut size),
        )
    };
    if read_result.0 != 0 {
        return None;
    }
    Some(value)
}

/// Writes a `REG_SZ` value into `root\subkey`.
fn write_string_value(root: HKEY, subkey: &str, value_name: &str, data: &str) -> Result<(), u32> {
    let key = open_or_create_key(root, subkey)?;
    let name = to_wide(value_name);
    let payload: Vec<u16> = data.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(payload.as_ptr() as *const u8, payload.len() * 2) };

    let result = unsafe {
        RegSetValueExW(
            key,
            PCWSTR::from_raw(name.as_ptr()),
            None,
            REG_SZ,
            Some(bytes),
        )
    };
    let _ = unsafe { RegCloseKey(key) };

    if result.0 != 0 {
        Err(result.0)
    } else {
        Ok(())
    }
}

/// Writes a `REG_DWORD` value into `root\subkey`.
fn write_dword_value(root: HKEY, subkey: &str, value_name: &str, data: u32) -> Result<(), u32> {
    let key = open_or_create_key(root, subkey)?;
    let name = to_wide(value_name);
    let bytes = data.to_le_bytes();

    let result = unsafe {
        RegSetValueExW(
            key,
            PCWSTR::from_raw(name.as_ptr()),
            None,
            REG_DWORD,
            Some(&bytes),
        )
    };
    let _ = unsafe { RegCloseKey(key) };

    if result.0 != 0 {
        Err(result.0)
    } else {
        Ok(())
    }
}

/// The PID recorded in `Software\Valve\Steam\ActiveProcess` below an open
/// hive root, if any (Steam stores it as `REG_SZ`; a `REG_DWORD` is accepted
/// as well).
fn active_process_pid(root: HKEY) -> Option<u32> {
    let mut key = HKEY(std::ptr::null_mut());
    let path = to_wide("Software\\Valve\\Steam\\ActiveProcess");
    let open_result = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR::from_raw(path.as_ptr()),
            None,
            KEY_READ,
            &mut key,
        )
    };
    if open_result.0 != 0 {
        return None;
    }
    let pid = read_string_value(key, "pid")
        .and_then(|text| text.trim().parse::<u32>().ok())
        .or_else(|| read_dword_value(key, "pid"));
    let _ = unsafe { RegCloseKey(key) };
    pid
}

/// Deletes one value below `root\subkey` (missing values are ignored).
fn delete_value_in(root: HKEY, subkey: &str, value_name: &str) {
    let mut key = HKEY(std::ptr::null_mut());
    let path = to_wide(subkey);
    let open_result = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR::from_raw(path.as_ptr()),
            None,
            KEY_WRITE,
            &mut key,
        )
    };
    if open_result.0 != 0 {
        return;
    }
    let name = to_wide(value_name);
    let _ = unsafe { RegDeleteValueW(key, PCWSTR::from_raw(name.as_ptr())) };
    let _ = unsafe { RegCloseKey(key) };
}

/// Clears a stale `ActiveProcess` marker below an open hive root: when the
/// PID Steam recorded there is dead, `pid`, `ActiveUser` and the parent
/// `RunningAppID` are removed — a leftover marker can make the next client
/// believe a Steam is already running for this user.
fn clear_stale_active_process_in(root: HKEY, user_name: &str) {
    let Some(pid) = active_process_pid(root) else {
        return;
    };
    if crate::procs::pid_is_alive(pid) {
        crate::logging::info(format!(
            "ActiveProcess of '{user_name}' records pid {pid}, which is still running — kept"
        ));
        return;
    }
    crate::logging::info(format!(
        "ActiveProcess of '{user_name}' records dead pid {pid} — clearing the stale marker"
    ));
    delete_value_in(root, "Software\\Valve\\Steam\\ActiveProcess", "pid");
    delete_value_in(root, "Software\\Valve\\Steam\\ActiveProcess", "ActiveUser");
    delete_value_in(root, STEAM_KEY_PATH, "RunningAppID");
}

/// Clears a stale `ActiveProcess` marker in the hive of `user_name`
/// (`b_<login>`), when the PID recorded there is no longer running.
///
/// Works on the mounted hive (`HKEY_USERS\<sid>`) and — when the account is
/// logged off — on the hive mounted temporarily from `NTUSER.DAT`. Called
/// before a launch, after the target user's Steam was terminated.
pub fn clear_stale_active_process_for_user(user_name: &str) -> Result<(), String> {
    let sid = account_sid(user_name)
        .ok_or_else(|| format!("could not resolve SID for account '{user_name}'"))?;

    // 1) The hive is mounted (the account is logged on).
    let mut key = HKEY(std::ptr::null_mut());
    let sid_wide = to_wide(&sid);
    let open_result = unsafe {
        RegOpenKeyExW(
            HKEY_USERS,
            PCWSTR::from_raw(sid_wide.as_ptr()),
            None,
            KEY_WRITE,
            &mut key,
        )
    };
    if open_result.0 == 0 {
        clear_stale_active_process_in(key, user_name);
        let _ = unsafe { RegCloseKey(key) };
        return Ok(());
    }

    // 2) Offline: mount NTUSER.DAT temporarily.
    enable_hive_privileges()?;
    let profile_dir = profile_dir_from_registry(&sid)
        .ok_or_else(|| format!("no user profile for '{user_name}'"))?;
    let ntuser = profile_dir.join("NTUSER.DAT");
    if !ntuser.exists() {
        return Ok(());
    }
    let mount_name = format!("{user_name}_as_starter_active");
    let mount_wide = to_wide(&mount_name);
    let file_wide = to_wide(&ntuser.to_string_lossy());
    let _ = unsafe { RegUnLoadKeyW(HKEY_USERS, PCWSTR::from_raw(mount_wide.as_ptr())) };
    let load_result = unsafe {
        RegLoadKeyW(
            HKEY_USERS,
            PCWSTR::from_raw(mount_wide.as_ptr()),
            PCWSTR::from_raw(file_wide.as_ptr()),
        )
    };
    if load_result.0 != 0 {
        return Err(format!(
            "RegLoadKeyW failed for {}: error {}",
            ntuser.display(),
            load_result.0
        ));
    }
    let mut mounted = HKEY(std::ptr::null_mut());
    let mount_open = unsafe {
        RegOpenKeyExW(
            HKEY_USERS,
            PCWSTR::from_raw(mount_wide.as_ptr()),
            None,
            KEY_WRITE,
            &mut mounted,
        )
    };
    if mount_open.0 == 0 {
        clear_stale_active_process_in(mounted, user_name);
        let _ = unsafe { RegCloseKey(mounted) };
    }
    let _ = unsafe { RegUnLoadKeyW(HKEY_USERS, PCWSTR::from_raw(mount_wide.as_ptr())) };
    Ok(())
}

/// Writes the Steam values of an account into `root\subkey`:
///
/// * `AutoLoginUser` (`REG_SZ`) — the login Steam pre-fills,
/// * `RememberPassword` (`REG_DWORD`, `1`) — Steam remembers the account.
///
/// The **whole path** is created if it does not exist yet, so a brand new
/// account (whose `Software\Valve\Steam` key does not exist) gets it too.
fn write_steam_values(root: HKEY, subkey: &str, login: &str) -> Result<(), u32> {
    // SAM model: `AutoLoginUser` is the lower-case login, `RememberPassword`
    // is always the DWORD 1 (set on every reapply).
    write_string_value(root, subkey, AUTO_LOGIN_VALUE, &login.to_lowercase())?;
    write_dword_value(root, subkey, REMEMBER_PASSWORD_VALUE, 1)
}

/// Writes the Steam values into an *already mounted* user hive
/// (`HKEY_USERS\<sid>`). This is the normal case while the account is
/// logged in.
fn write_steam_values_to_mounted_hive(sid: &str, login: &str) -> bool {
    let mut key = HKEY(std::ptr::null_mut());
    let sid_wide = to_wide(sid);
    let open_result = unsafe {
        RegOpenKeyExW(
            HKEY_USERS,
            PCWSTR::from_raw(sid_wide.as_ptr()),
            None,
            KEY_WRITE,
            &mut key,
        )
    };
    if open_result.0 != 0 {
        return false;
    }

    let result = write_steam_values(key, STEAM_KEY_PATH, login);
    let _ = unsafe { RegCloseKey(key) };
    result.is_ok()
}

// ----------------------------------------------------------------------------
// Public API
// ----------------------------------------------------------------------------

/// Sets the Steam values of an account for the per-account OS user
/// (`b_<login>`) *before* Steam is launched for that account:
///
/// * `HKCU\Software\Valve\Steam\AutoLoginUser` = `<login>` (`REG_SZ`),
/// * `HKCU\Software\Valve\Steam\RememberPassword` = `1` (`REG_DWORD`).
///
/// The whole path is created if it does not exist yet, so a brand new
/// account gets it as well.
///
/// Three strategies are tried, in order:
/// 1. the user's hive is already mounted (account logged in) — write into it,
/// 2. the account has no profile yet — create it with `userenv!CreateProfile`,
///    mount the new `NTUSER.DAT`, write, unmount,
/// 3. the hive exists on disk but is not mounted — mount it with
///    `RegLoadKeyW`, write, unmount.
///
/// Errors are non-fatal: Steam still launches, the user only has to type the
/// account name manually.
pub fn set_auto_login_user(login: &str) -> Result<(), String> {
    let user_name = crate::model::account_user_name(login);

    let sid = account_sid(&user_name)
        .ok_or_else(|| format!("could not resolve SID for account '{user_name}'"))?;

    // 1) The account is logged in — its hive is mounted.
    if write_steam_values_to_mounted_hive(&sid, login) {
        return Ok(());
    }

    // We need admin privileges for the remaining strategies.
    enable_hive_privileges()?;

    // 2) No profile yet — create it. Loading the profile mounts the hive, so
    //    we can write into it directly and unload it again afterwards.
    if profile_dir_from_registry(&sid).is_none() {
        match create_user_profile_and_write(&user_name, &sid, login) {
            Ok(()) => return Ok(()),
            Err(e) => {
                // Fall through to the offline path below — it may still work.
                eprintln!("warning: {e}");
            }
        }
    }

    // 3) The hive exists on disk but is not mounted — edit it offline.
    let profile_dir = profile_dir_from_registry(&sid)
        .ok_or_else(|| format!("no user profile for '{user_name}'"))?;
    let ntuser = profile_dir.join("NTUSER.DAT");
    if !ntuser.exists() {
        return Err(format!("{} does not exist", ntuser.display()));
    }

    // The profile creation above may have mounted the hive already.
    if write_steam_values_to_mounted_hive(&sid, login) {
        return Ok(());
    }

    let mount_name = format!("{user_name}_as_starter");
    let mount_wide = to_wide(&mount_name);
    let file_wide = to_wide(&ntuser.to_string_lossy());

    // A mount of a previous run may still be there (the program was killed
    // before the unmount) — it has to be removed first, otherwise the load
    // fails with ERROR_ALREADY_EXISTS.
    let _ = unsafe { RegUnLoadKeyW(HKEY_USERS, PCWSTR::from_raw(mount_wide.as_ptr())) };

    let load_result = unsafe {
        RegLoadKeyW(
            HKEY_USERS,
            PCWSTR::from_raw(mount_wide.as_ptr()),
            PCWSTR::from_raw(file_wide.as_ptr()),
        )
    };
    if load_result.0 != 0 {
        // The hive is probably locked because the account is logged on — in
        // that case it is already mounted under HKEY_USERS\<SID>.
        if write_steam_values_to_mounted_hive(&sid, login) {
            return Ok(());
        }
        return Err(format!(
            "RegLoadKeyW failed for {}: error {}",
            ntuser.display(),
            load_result.0
        ));
    }

    let write_result = write_steam_values(
        HKEY_USERS,
        &format!("{mount_name}\\{STEAM_KEY_PATH}"),
        login,
    );

    // Always unmount, even when the write failed.
    let unload_result = unsafe { RegUnLoadKeyW(HKEY_USERS, PCWSTR::from_raw(mount_wide.as_ptr())) };
    if unload_result.0 != 0 {
        eprintln!(
            "warning: RegUnLoadKeyW for {mount_name} failed: error {}",
            unload_result.0
        );
    }

    write_result
        .map_err(|code| format!("failed to write AutoLoginUser / RememberPassword: error {code}"))
}

/// Waits (up to `timeout`) for the per-account user's hive to become mounted
/// (it is created by the OS when the account logs in) and writes the Steam
/// values into it.
///
/// This is the fallback for accounts whose profile did not exist yet at
/// launch time: as soon as the logon created the hive, the values can be
/// written into the live hive.
pub fn wait_and_write_autologin(login: &str, timeout: Duration) -> bool {
    let user_name = crate::model::account_user_name(login);
    let sid = match account_sid(&user_name) {
        Some(sid) => sid,
        None => return false,
    };

    let deadline = Instant::now() + timeout;
    loop {
        if write_steam_values_to_mounted_hive(&sid, login) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

// ----------------------------------------------------------------------------
// Profile handling
// ----------------------------------------------------------------------------

/// Reads `ProfileImagePath` for the given SID from the machine's ProfileList.
///
/// The value is a `REG_EXPAND_SZ`, so it can contain environment variables
/// (`%SystemDrive%\Users\...`) — they are expanded here, otherwise the path
/// would not exist.
/// The profile directory of a local account (`C:\Users\<name>`).
pub fn profile_dir(user_name: &str) -> Option<PathBuf> {
    let sid = account_sid(user_name)?;
    profile_dir_from_registry(&sid)
}

fn profile_dir_from_registry(sid: &str) -> Option<PathBuf> {
    let key = windows_registry::LOCAL_MACHINE
        .open(format!(
            "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList\\{sid}"
        ))
        .ok()?;
    let path = key.get_string("ProfileImagePath").ok()?;
    Some(PathBuf::from(expand_environment_strings(&path)))
}

/// Expands the environment variables of a string (`%SystemDrive%` and so on).
///
/// If the string cannot be expanded, it is returned unchanged.
fn expand_environment_strings(text: &str) -> String {
    if !text.contains('%') {
        return text.to_string();
    }

    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;

    let text_wide = to_wide(text);

    // First ask for the size of the expanded string.
    let needed = unsafe { ExpandEnvironmentStringsW(PCWSTR::from_raw(text_wide.as_ptr()), None) };
    if needed == 0 {
        return text.to_string();
    }

    // Then expand it into a buffer of that size.
    let mut buffer = vec![0u16; needed as usize + 1];
    let written = unsafe {
        ExpandEnvironmentStringsW(PCWSTR::from_raw(text_wide.as_ptr()), Some(&mut buffer[..]))
    };
    if written == 0 {
        return text.to_string();
    }

    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

/// Creates the profile of a local account via `userenv!CreateProfile` and
/// writes `AutoLoginUser` into the freshly created hive.
///
/// `CreateProfile` creates the profile directory plus its `NTUSER.DAT` hive
/// (the OS does not create it until the account logs in for the first time).
/// We then mount that hive with `RegLoadKeyW`, write the value and unmount it
/// again, so Steam finds it when the account starts.
///
/// The return code of `CreateProfile` is treated as unreliable (it is 0 on
/// success on some Windows versions and an HRESULT on others) — the result is
/// verified by looking at the profile directory on disk instead.
fn create_user_profile_and_write(user_name: &str, sid: &str, login: &str) -> Result<(), String> {
    let mut path_buffer = vec![0u16; 260];
    let user = to_wide(user_name);
    let sid_wide = to_wide(sid);

    let result = unsafe {
        CreateProfile(
            PCWSTR::from_raw(sid_wide.as_ptr()),
            PCWSTR::from_raw(user.as_ptr()),
            PWSTR(path_buffer.as_mut_ptr()),
            path_buffer.len() as u32,
        )
    };
    if result != 0 {
        eprintln!("warning: CreateProfile for {user_name} returned {result:#x}; verifying on disk");
    }

    // Verify via the ProfileList registry entry (the authoritative place).
    let profile_path = match profile_dir_from_registry(sid) {
        Some(path) => path,
        None => {
            // Fall back to the path the API handed us.
            let end = path_buffer
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(path_buffer.len());
            let path = PathBuf::from(String::from_utf16_lossy(&path_buffer[..end]));
            if path.as_os_str().is_empty() {
                return Err(format!(
                    "CreateProfile for {user_name} did not create a profile (code {result:#x})"
                ));
            }
            path
        }
    };

    // Mount the freshly created hive and write the value into it.
    let ntuser = profile_path.join("NTUSER.DAT");
    if !ntuser.exists() {
        return Err(format!("{} does not exist", ntuser.display()));
    }

    let mount_name = format!("{user_name}_as_starter");
    let mount_wide = to_wide(&mount_name);
    let file_wide = to_wide(&ntuser.to_string_lossy());

    // A mount of a previous run may still be there — it has to be removed
    // first, otherwise the load fails with ERROR_ALREADY_EXISTS.
    let _ = unsafe { RegUnLoadKeyW(HKEY_USERS, PCWSTR::from_raw(mount_wide.as_ptr())) };

    let load_result = unsafe {
        RegLoadKeyW(
            HKEY_USERS,
            PCWSTR::from_raw(mount_wide.as_ptr()),
            PCWSTR::from_raw(file_wide.as_ptr()),
        )
    };
    if load_result.0 != 0 {
        // The hive may be locked because the account is already logged on —
        // in that case it is mounted under HKEY_USERS\<SID> and we can write
        // into it directly.
        if write_steam_values_to_mounted_hive(sid, login) {
            return Ok(());
        }
        return Err(format!(
            "RegLoadKeyW failed for {}: error {}",
            ntuser.display(),
            load_result.0
        ));
    }

    // The whole path is created here — a brand new account does not have
    // `Software\Valve\Steam` yet.
    let write_result = write_steam_values(
        HKEY_USERS,
        &format!("{mount_name}\\{STEAM_KEY_PATH}"),
        login,
    );

    let unload_result = unsafe { RegUnLoadKeyW(HKEY_USERS, PCWSTR::from_raw(mount_wide.as_ptr())) };
    if unload_result.0 != 0 {
        eprintln!(
            "warning: RegUnLoadKeyW for {mount_name} failed: error {}",
            unload_result.0
        );
    }

    write_result
        .map_err(|code| format!("failed to write AutoLoginUser / RememberPassword: error {code}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a SID binary from a textual `S-1-5-...` representation the way
    /// Windows stores it.
    fn build_sid(authority: u32, sub_authorities: &[u32]) -> Vec<u8> {
        let mut out = vec![1u8, sub_authorities.len() as u8, 0, 0];
        out.extend_from_slice(&authority.to_be_bytes());
        for sa in sub_authorities {
            out.extend_from_slice(&sa.to_le_bytes());
        }
        out
    }

    #[test]
    fn formats_a_machine_sid() {
        let sid = build_sid(5, &[21, 1000, 2000]);
        assert_eq!(format_sid(&sid).as_deref(), Some("S-1-5-21-1000-2000"));
    }

    #[test]
    fn formats_a_sid_without_sub_authorities() {
        let sid = build_sid(18, &[]);
        assert_eq!(format_sid(&sid).as_deref(), Some("S-1-18"));
    }

    #[test]
    fn rejects_truncated_sids() {
        assert_eq!(format_sid(&[1, 1, 0, 0]), None);
        assert_eq!(format_sid(&[]), None);
    }

    #[test]
    fn rejects_a_sid_with_missing_sub_authorities() {
        let mut sid = build_sid(5, &[21]);
        sid.truncate(8);
        assert_eq!(format_sid(&sid), None);
    }

    /// The environment variables of a string must be expanded.
    ///
    /// `ProfileImagePath` is a `REG_EXPAND_SZ`, so it can contain
    /// `%SystemDrive%` — without the expansion the profile directory would
    /// not be found.
    #[test]
    fn expands_environment_variables() {
        // A string without variables stays as it is.
        assert_eq!(
            expand_environment_strings(r"C:\Users\someone"),
            r"C:\Users\someone"
        );

        // `%SystemDrive%` is always there.
        let expanded = expand_environment_strings(r"%SystemDrive%\Users\someone");
        assert!(
            expanded.ends_with(r"\Users\someone"),
            "the path must be expanded: {expanded}"
        );
        assert!(
            !expanded.contains('%'),
            "no variable must be left: {expanded}"
        );
    }

    /// Every privilege that is used must be known to the system, and the
    /// lookup must not depend on a hard coded list of names.
    ///
    /// `SeCreateTokenPrivilege` is deliberately **not** used: it is held by
    /// LocalSystem only, and an administrator token does not have it —
    /// asking for it would abort the whole offline path.
    #[test]
    fn the_used_privileges_are_known() {
        for name in [
            "SeRestorePrivilege",
            "SeBackupPrivilege",
            "SeIncreaseQuotaPrivilege",
            "SeDebugPrivilege",
        ] {
            // The lookup itself is what matters — a name that is not known
            // would fail here.
            let name_wide = to_wide(name);
            let mut luid = LUID::default();
            assert!(
                unsafe {
                    LookupPrivilegeValueW(
                        PCWSTR::null(),
                        PCWSTR::from_raw(name_wide.as_ptr()),
                        &mut luid,
                    )
                }
                .is_ok(),
                "{name} must be a known privilege"
            );
        }
    }

    /// The Steam values must be written with the right type, and the **whole
    /// path** must be created — a brand new account does not have
    /// `Software\Valve\Steam` yet.
    ///
    /// The test writes into a throw-away key of the *own* HKCU (the values
    /// are the same as the ones written into the account's hive), so it can
    /// run without administrator rights.
    #[test]
    fn writes_the_steam_values_with_the_full_path() {
        let test_path = "Software\\AccountsStarterRegistryTest\\Valve\\Steam";

        // The key must not exist yet — the path is created by the write.
        let _ = windows_registry::CURRENT_USER
            .open("Software")
            .map(|k| k.remove_tree("AccountsStarterRegistryTest"))
            .ok();

        // Write the values (this creates the whole path).
        write_steam_values(
            HKEY(windows_registry::CURRENT_USER.as_raw()),
            test_path,
            "testaccount",
        )
        .expect("the Steam values must be written");

        // Read them back.
        let key = windows_registry::CURRENT_USER
            .open(test_path)
            .expect("the whole path must have been created");

        let auto_login = key.get_string(AUTO_LOGIN_VALUE).expect("AutoLoginUser");
        assert_eq!(auto_login, "testaccount");

        // RememberPassword must be a DWORD with the value 1.
        assert_eq!(
            key.get_type(REMEMBER_PASSWORD_VALUE)
                .expect("RememberPassword"),
            windows_registry::Type::U32,
            "RememberPassword must be a REG_DWORD"
        );
        assert_eq!(
            key.get_u32(REMEMBER_PASSWORD_VALUE)
                .expect("RememberPassword"),
            1
        );

        // Clean up.
        let _ = windows_registry::CURRENT_USER
            .open("Software")
            .map(|k| k.remove_tree("AccountsStarterRegistryTest"))
            .ok();
    }

    /// The values that were written must be readable again with the *own*
    /// reader (the one the diagnostic mode uses).
    ///
    /// This catches a broken reader — a `REG_DWORD` that is written
    /// correctly but read back as "not found" would be silently useless.
    #[test]
    fn reads_back_the_steam_values() {
        let test_path = "Software\\AccountsStarterRegistryTestRead\\Valve\\Steam";

        let _ = windows_registry::CURRENT_USER
            .open("Software")
            .map(|k| k.remove_tree("AccountsStarterRegistryTestRead"))
            .ok();

        write_steam_values(
            HKEY(windows_registry::CURRENT_USER.as_raw()),
            test_path,
            "testaccount",
        )
        .expect("the Steam values must be written");

        // Read them back with the own reader (the key is already open).
        let mut key = HKEY(std::ptr::null_mut());
        let path_wide = to_wide(test_path);
        let open_result = unsafe {
            RegOpenKeyExW(
                HKEY(windows_registry::CURRENT_USER.as_raw()),
                PCWSTR::from_raw(path_wide.as_ptr()),
                None,
                KEY_READ,
                &mut key,
            )
        };
        assert_eq!(open_result.0, 0, "the key must exist");

        let login = read_string_value(key, AUTO_LOGIN_VALUE);
        let remember = read_dword_value(key, REMEMBER_PASSWORD_VALUE);
        let _ = unsafe { RegCloseKey(key) };

        assert_eq!(
            login.as_deref(),
            Some("testaccount"),
            "AutoLoginUser must be read back"
        );
        assert_eq!(
            remember,
            Some(1),
            "RememberPassword must be read back as the DWORD 1"
        );

        let _ = windows_registry::CURRENT_USER
            .open("Software")
            .map(|k| k.remove_tree("AccountsStarterRegistryTestRead"))
            .ok();
    }
}
