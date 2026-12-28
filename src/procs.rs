//! Finding the processes of the accounts and stopping them.
//!
//! Every account runs as its own Windows user (`b_<login>`), so the processes
//! of an account can be found by looking at the *owner* of a process: the
//! owner of a `steam.exe` / `cs2.exe` process is the account it belongs to.
//!
//! The owner is read from the process token (`OpenProcess` +
//! `OpenProcessToken` + `GetTokenInformation(TokenUser)`), and the SID is
//! translated into an account name with `LookupAccountSidW`.
//!
//! Stopping an account means killing its `cs2.exe` processes first and its
//! `steam.exe` processes afterwards — the game has to go down before the
//! client, otherwise Steam restarts it.

use std::collections::HashMap;
use std::ffi::c_void;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, LookupAccountSidW, TokenUser, SID_NAME_USE, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE,
};

#[link(name = "ntdll")]
extern "system" {
    /// `ntdll!NtQueryInformationProcess` — not exposed by the `windows`
    /// crate. With `ProcessCommandLineInformation` (60) it returns the
    /// command line of a process.
    fn NtQueryInformationProcess(
        process: HANDLE,
        class: u32,
        information: *mut c_void,
        length: u32,
        return_length: *mut u32,
    ) -> i32;
}

/// The command line of a process.
///
/// Steam instances started by this tool carry
/// `-master_ipc_name_override t<login>`, which tells which account an
/// instance belongs to. Accounts are additionally identified by the
/// *owner* (`b_<login>`), see [`running_instances`].
pub fn process_command_line(pid: u32) -> Option<String> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buffer = vec![0u8; 1024];
    let mut needed: u32 = 0;
    let status = unsafe {
        NtQueryInformationProcess(
            process,
            60,
            buffer.as_mut_ptr() as *mut c_void,
            buffer.len() as u32,
            &mut needed,
        )
    };
    let _ = unsafe { CloseHandle(process) };
    if status != 0 {
        return None;
    }

    // The buffer starts with a UNICODE_STRING (length, maximum length, the
    // pointer to the text).
    if needed < 16 {
        return None;
    }
    let length = u16::from_le_bytes([buffer[0], buffer[1]]) as usize;
    let pointer = u64::from_le_bytes([
        buffer[8], buffer[9], buffer[10], buffer[11], buffer[12], buffer[13], buffer[14],
        buffer[15],
    ]) as usize;
    if pointer == 0 || length == 0 {
        return None;
    }
    let text = unsafe { std::slice::from_raw_parts(pointer as *const u16, length / 2) };
    Some(String::from_utf16_lossy(text))
}

/// The account a Steam/CS2 process belongs to — from its command line
/// (`-master_ipc_name_override t<login>`, present on every launch this
/// tool makes).
pub fn process_login(pid: u32) -> Option<String> {
    let command_line = process_command_line(pid)?;
    login_from_command_line(&command_line)
}

/// The login of a Steam command line (`-master_ipc_name_override t<login>`).
pub fn login_from_command_line(command_line: &str) -> Option<String> {
    let mut parts = command_line.split_whitespace();
    while let Some(part) = parts.next() {
        if part.eq_ignore_ascii_case("-master_ipc_name_override") {
            let value = parts.next()?;
            return Some(value.trim_start_matches(['t', 'T']).to_string());
        }
    }
    None
}

/// A Steam/CS2 instance of one account that is currently running.
#[derive(Debug, Clone)]
pub struct RunningInstance {
    /// The Windows user the processes run as (`b_<login>`).
    pub user_name: String,
    /// The Steam login of that user (the `b_` prefix removed).
    pub login: String,
    /// The PIDs of the running `cs2.exe` processes.
    pub cs2_pids: Vec<u32>,
    /// The PIDs of the running `steam.exe` processes.
    pub steam_pids: Vec<u32>,
}

impl RunningInstance {
    /// Is the game running for this account?
    pub fn game_running(&self) -> bool {
        !self.cs2_pids.is_empty()
    }
}

/// The Windows user a process belongs to.
///
/// Returns `None` if the process cannot be opened (it may have exited in the
/// meantime) or if the owner cannot be looked up.
pub fn process_owner(pid: u32) -> Option<String> {
    process_owner_detailed(pid).0
}

/// The Windows user a process belongs to — with the reason for a failure.
///
/// The reason is needed for the diagnostics: a process of another user can
/// only be opened with the right privileges.
pub fn process_owner_detailed(pid: u32) -> (Option<String>, Option<String>) {
    let process = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(handle) => handle,
        Err(e) => return (None, Some(format!("OpenProcess failed: {}", e.code().0))),
    };

    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.is_err() {
        let _ = unsafe { CloseHandle(process) };
        return (
            None,
            Some(format!(
                "OpenProcessToken failed: error {}",
                crate::logging::last_error()
            )),
        );
    }

    // The size of the TOKEN_USER block (the SID is stored inside it).
    let mut needed: u32 = 0;
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    if needed == 0 {
        let _ = unsafe { CloseHandle(token) };
        let _ = unsafe { CloseHandle(process) };
        return (
            None,
            Some("GetTokenInformation returned no size".to_string()),
        );
    }

    // The buffer must be aligned for the TOKEN_USER structure (it holds a
    // pointer to the SID).
    let mut buffer = vec![0u64; needed as usize / 8 + 2];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr() as *mut c_void),
            (buffer.len() * 8) as u32,
            &mut needed,
        )
    }
    .is_ok();
    let _ = unsafe { CloseHandle(token) };
    let _ = unsafe { CloseHandle(process) };
    if !ok {
        return (
            None,
            Some(format!(
                "GetTokenInformation failed: error {}",
                crate::logging::last_error()
            )),
        );
    }

    // The TOKEN_USER structure is at the start of the buffer; its SID points
    // into the same buffer.
    let token_user = unsafe { std::ptr::read_unaligned(buffer.as_ptr() as *const TOKEN_USER) };
    let sid = token_user.User.Sid;
    if sid.0.is_null() {
        return (None, Some("the token has no user SID".to_string()));
    }

    // The account name of the SID.
    //
    // Note: on this Windows build the API dereferences the name and the
    // domain buffer, so real buffers are always passed.
    let mut name = vec![0u16; 256];
    let mut name_len: u32 = name.len() as u32;
    let mut domain = vec![0u16; 256];
    let mut domain_len: u32 = domain.len() as u32;
    let mut use_type = SID_NAME_USE(0);
    let ok = unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            sid,
            Some(PWSTR(name.as_mut_ptr())),
            &mut name_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_len,
            &mut use_type,
        )
    }
    .is_ok();
    if !ok {
        return (
            None,
            Some(format!(
                "LookupAccountSidW failed: error {}",
                crate::logging::last_error()
            )),
        );
    }

    let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
    let owner = String::from_utf16_lossy(&name[..end]);
    if owner.is_empty() {
        return (None, Some("the account name is empty".to_string()));
    }
    (Some(owner), None)
}

/// All Steam/CS2 instances that are currently running, grouped by account.
///
/// Two ways to tell which account an instance belongs to:
///
/// * the **owner** of the process — every account that runs as its own
///   Windows user (`b_<login>`) is found that way,
/// * the **command line** of the process — it contains
///   `-master_ipc_name_override t<login>`. That is how the accounts are found
///   when they all run as the same Windows user.
pub fn running_instances() -> Vec<RunningInstance> {
    let mut grouped: HashMap<String, RunningInstance> = HashMap::new();

    for (pid, _parent, exe) in crate::cs2ch::processes() {
        let lower = exe.to_lowercase();
        let is_steam = lower == "steam.exe";
        let is_cs2 = lower == "cs2.exe";
        if !is_steam && !is_cs2 {
            continue;
        }

        // The owner of the process (the account user).
        let owner = process_owner(pid);

        // The account the instance belongs to.
        let (login, user_name) = match owner.as_deref() {
            Some(owner) if owner.to_lowercase().starts_with("b_") => {
                (owner[2..].to_string(), owner.to_string())
            }
            _ => {
                // Not an account user — the account is in the command line.
                let Some(login) = process_login(pid) else {
                    continue;
                };
                (login, owner.unwrap_or_default())
            }
        };

        let entry = grouped
            .entry(login.to_lowercase())
            .or_insert_with(|| RunningInstance {
                user_name,
                login,
                cs2_pids: Vec::new(),
                steam_pids: Vec::new(),
            });
        if is_steam {
            entry.steam_pids.push(pid);
        } else {
            entry.cs2_pids.push(pid);
        }
    }

    let mut list: Vec<RunningInstance> = grouped.into_values().collect();
    // A stable order (by login) makes the list jump around less.
    list.sort_by_key(|instance| instance.login.to_lowercase());
    list
}

/// The PIDs of the `steam.exe` processes of an account.
///
/// The Steam instance of an account is found by its command line
/// (`-master_ipc_name_override t<login>`) or — when the account runs as its
/// own Windows user — by its owner.
pub fn steam_pids_of_user(user_name: &str) -> Vec<u32> {
    let wanted = user_name.to_lowercase();
    let login = wanted.strip_prefix("b_").map(|login| login.to_string());
    let mut pids = Vec::new();
    for (pid, _parent, exe) in crate::cs2ch::processes() {
        if !exe.eq_ignore_ascii_case("steam.exe") {
            continue;
        }
        // The account user of the process.
        if let Some(owner) = process_owner(pid) {
            if owner.to_lowercase() == wanted {
                pids.push(pid);
                continue;
            }
        }
        // The command line of the process.
        if let (Some(login), Some(command_line)) = (login.as_deref(), process_command_line(pid)) {
            if login_from_command_line(&command_line)
                .map(|found| found.eq_ignore_ascii_case(login))
                .unwrap_or(false)
            {
                pids.push(pid);
            }
        }
    }
    pids
}

/// The PIDs (with executable names) of the processes owned by a Windows
/// user whose executable name is one of `exe_names`.
///
/// Used before a launch to terminate the target user's own Steam
/// (`steam.exe` / `steamwebhelper.exe` of `b_<login>`) — Steam rewrites
/// `local.vdf` / `loginusers.vdf` / `config.vdf` on exit, so no config or
/// token file may be written while that user's Steam is still running.
pub fn pids_of_user_exes(user_name: &str, exe_names: &[&str]) -> Vec<(u32, String)> {
    let wanted = user_name.to_lowercase();
    let mut pids = Vec::new();
    for (pid, _parent, exe) in crate::cs2ch::processes() {
        if !exe_names.iter().any(|name| exe.eq_ignore_ascii_case(name)) {
            continue;
        }
        if let Some(owner) = process_owner(pid) {
            if owner.to_lowercase() == wanted {
                pids.push((pid, exe));
            }
        }
    }
    pids
}

/// Is a process with this PID currently running?
///
/// Used to decide whether a stale `ActiveProcess` marker in a user's hive
/// (which records the PID of a Steam that is long gone) can be cleared.
pub fn pid_is_alive(pid: u32) -> bool {
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(handle) => {
            let _ = unsafe { CloseHandle(handle) };
            true
        }
        Err(_) => false,
    }
}

/// Forcefully kills the given processes.
///
/// Returns the number of processes that were killed.
pub fn kill_processes(pids: &[u32]) -> usize {
    let mut killed = 0;
    for pid in pids {
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_TERMINATE, false, *pid) }) else {
            crate::logging::warn(format!(
                "could not open pid {pid} for termination, error {}",
                crate::logging::last_error()
            ));
            continue;
        };
        let ok = unsafe { TerminateProcess(handle, 1) }.is_ok();
        let _ = unsafe { CloseHandle(handle) };
        if ok {
            crate::logging::info(format!("killed pid {pid}"));
            killed += 1;
        } else {
            crate::logging::warn(format!(
                "could not kill pid {pid}, error {}",
                crate::logging::last_error()
            ));
        }
    }
    killed
}

/// Stops a running account: the game processes are killed first, then the
/// Steam client.
///
/// Returns the number of killed processes.
pub fn stop_instance(instance: &RunningInstance) -> usize {
    crate::logging::info(format!(
        "stopping '{}': killing cs2.exe {:?} and steam.exe {:?}",
        instance.login, instance.cs2_pids, instance.steam_pids
    ));
    let mut killed = kill_processes(&instance.cs2_pids);
    killed += kill_processes(&instance.steam_pids);
    killed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The owner of a process must be readable — the account of a running
    /// Steam is found that way.
    ///
    /// The own process is used: it runs as the user of this program, so the
    /// lookup has to return a name.
    #[test]
    fn finds_the_owner_of_a_process() {
        let own_pid = std::process::id();
        let owner = process_owner(own_pid).expect("the own process must have an owner");
        println!("this process runs as {owner}");
        assert!(!owner.is_empty(), "the owner name must not be empty");
    }

    /// A PID that cannot exist has no owner.
    #[test]
    fn a_fake_pid_has_no_owner() {
        assert!(process_owner(0xFFFF_FFFE).is_none());
    }

    /// The login of a running instance must not be empty — the account is
    /// found by the owner of the process or by its command line.
    #[test]
    fn running_instances_have_a_login() {
        for instance in running_instances() {
            assert!(
                !instance.login.is_empty(),
                "the login must not be empty: {}",
                instance.user_name
            );
        }
    }

    /// The login is read from the command line of a Steam instance.
    #[test]
    fn the_login_is_read_from_the_command_line() {
        let command_line = "\"c:\\program files (x86)\\steam\\Steam.exe\" \
             -master_ipc_name_override thues04j3m8f --single-process";
        assert_eq!(
            login_from_command_line(command_line).as_deref(),
            Some("hues04j3m8f")
        );
        assert_eq!(login_from_command_line("steam.exe"), None);
    }
}
