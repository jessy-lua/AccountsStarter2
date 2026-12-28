//! Port of the cs2ch utility (mirrors the C# `HandlesCloser` class).
//!
//! cs2ch removes the "csgo_singleton_mutex" handle from running
//! cs2.exe processes, so multiple CS2 instances can run at the same time.

#![allow(non_snake_case)]

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;

// ntdll functions
#[link(name = "ntdll")]
extern "system" {
    fn NtQuerySystemInformation(
        SystemInformationClass: i32,
        SystemInformation: *mut c_void,
        SystemInformationLength: u32,
        ReturnLength: *mut u32,
    ) -> i32;
    fn NtQueryObject(
        hObject: *mut c_void,
        ObjectInformationClass: i32,
        ObjectInformation: *mut c_void,
        ObjectInformationLength: u32,
        ReturnLength: *mut u32,
    ) -> i32;
}

// kernel32 functions
#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> *mut c_void;
    fn DuplicateHandle(
        hSourceProcessHandle: *mut c_void,
        hSourceHandle: *mut c_void,
        hTargetProcessHandle: *mut c_void,
        lpTargetHandle: *mut *mut c_void,
        dwDesiredAccess: u32,
        bInheritHandle: i32,
        dwOptions: u32,
    ) -> i32;
    fn CloseHandle(hObject: *mut c_void) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
}

const SYSTEM_EXTENDED_HANDLE_INFORMATION_CLASS: i32 = 64;
const OBJECT_INFORMATION_CLASS_OBJECT_NAME: i32 = 1;
const STATUS_SUCCESS: i32 = 0;
/// `0xC0000004` — "the buffer is too small", returned by
/// `NtQuerySystemInformation` / `NtQueryObject` when the caller has to
/// retry with a bigger buffer.
const STATUS_INFO_LENGTH_MISMATCH: i32 = -1073741820;
/// `0xC0000023` — `STATUS_BUFFER_TOO_SMALL`.
const STATUS_BUFFER_TOO_SMALL: i32 = -1073741797;

const PROCESS_DUP_HANDLE: u32 = 0x0000_0040;
const DUPLICATE_SAME_ACCESS: u32 = 0x0000_0002;
const DUPLICATE_CLOSE_SOURCE: u32 = 0x0000_0001;

/// SYSTEM_HANDLE_TABLE_ENTRY_INFO_EX — 64-bit layout (40 bytes).
///
/// Note: `UniqueProcessId` and `HandleValue` are full pointer-sized values
/// here, unlike the legacy 32-bit `SYSTEM_HANDLE_TABLE_ENTRY_INFO`.
#[repr(C)]
struct SystemHandleTableEntryInfoEx {
    Object: *mut c_void,
    UniqueProcessId: usize,
    HandleValue: usize,
    GrantedAccess: u32,
    CreatorBackTraceIndex: u16,
    ObjectTypeIndex: u16,
    HandleAttributes: u32,
    Reserved: u32,
}

/// Header of SYSTEM_HANDLE_INFORMATION_EX (16 bytes on x64).
#[repr(C)]
struct SystemHandleInformationEx {
    NumberOfHandles: usize,
    Reserved: usize,
}

/// PROCESSENTRY32 — full structure, `szExeFile` must sit at the right offset.
///
/// Note: on 64-bit Windows `th32DefaultHeapID` is a pointer sized field, so
/// the structure is *not* the same size as on 32-bit Windows. The `windows`
/// crate has the correct definition, so it is used instead of a hand written
/// one.
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
fn wide_to_string(chars: &[u16]) -> String {
    // The strings in the process/handle structures are NUL terminated, so
    // everything after the first NUL has to be cut off — otherwise the
    // comparison with e.g. "cs2.exe" never matches.
    let end = chars.iter().position(|c| *c == 0).unwrap_or(chars.len());
    String::from_utf16_lossy(&chars[..end])
}

fn equals_ignore_case(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Reads the system-wide handle table (NtQuerySystemInformation,
/// SystemExtendedHandleInformation).
fn get_all_handles() -> Option<Vec<SystemHandleTableEntryInfoEx>> {
    const ENTRY_SIZE: usize = std::mem::size_of::<SystemHandleTableEntryInfoEx>();
    const HEADER_SIZE: usize = std::mem::size_of::<SystemHandleInformationEx>();

    let mut buffer_size: u32 = 0x10000;
    loop {
        let mut buffer = vec![0u8; buffer_size as usize];
        let mut return_length: u32 = 0;
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_EXTENDED_HANDLE_INFORMATION_CLASS,
                buffer.as_mut_ptr() as *mut c_void,
                buffer_size,
                &mut return_length,
            )
        };

        if status == STATUS_SUCCESS {
            if buffer.len() < HEADER_SIZE {
                return None;
            }
            let count = usize::from_ne_bytes(buffer[0..8].try_into().unwrap());
            let mut out = Vec::with_capacity(count.min(0x10000));
            let mut off = HEADER_SIZE;
            for _ in 0..count {
                if off + ENTRY_SIZE > buffer.len() {
                    break;
                }
                let mut raw = [0u8; ENTRY_SIZE];
                raw.copy_from_slice(&buffer[off..off + ENTRY_SIZE]);
                out.push(unsafe {
                    std::ptr::read_unaligned(raw.as_ptr() as *const SystemHandleTableEntryInfoEx)
                });
                off += ENTRY_SIZE;
            }
            return Some(out);
        }

        if status == STATUS_INFO_LENGTH_MISMATCH || status == STATUS_BUFFER_TOO_SMALL {
            buffer_size = return_length + 0x1000;
            continue;
        }

        // Any other status — bail out instead of looping forever.
        return None;
    }
}

/// Enumerates processes whose executable name matches `name`.
fn enum_processes_by_name(name: &str) -> Vec<u32> {
    let mut pids = Vec::new();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        crate::logging::debug(format!(
            "CreateToolhelp32Snapshot failed, error {}",
            crate::logging::last_error()
        ));
        return pids;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    unsafe {
        if Process32FirstW(snap, &mut entry).is_err() {
            crate::logging::debug(format!(
                "Process32First failed, error {}",
                crate::logging::last_error()
            ));
            let _ = windows::Win32::Foundation::CloseHandle(snap);
            return pids;
        }
        loop {
            let exe: String = wide_to_string(&entry.szExeFile);
            if equals_ignore_case(&exe, name) {
                pids.push(entry.th32ProcessID);
            }
            if Process32NextW(snap, &mut entry).is_err() {
                break;
            }
        }
    }
    let _ = unsafe { windows::Win32::Foundation::CloseHandle(snap) };
    pids
}

/// Gets the object name for a handle (NtQueryObject, ObjectNameInformation).
fn get_object_name(hObject: *mut c_void) -> Option<String> {
    let mut return_length: u32 = 0;
    let status = unsafe {
        NtQueryObject(
            hObject,
            OBJECT_INFORMATION_CLASS_OBJECT_NAME,
            std::ptr::null_mut(),
            0,
            &mut return_length,
        )
    };
    if status != STATUS_INFO_LENGTH_MISMATCH && status != STATUS_BUFFER_TOO_SMALL
        || return_length < 16
    {
        return None;
    }
    let mut buffer = vec![0u8; return_length as usize];
    let status = unsafe {
        NtQueryObject(
            hObject,
            OBJECT_INFORMATION_CLASS_OBJECT_NAME,
            buffer.as_mut_ptr() as *mut c_void,
            return_length,
            &mut return_length,
        )
    };
    if status != STATUS_SUCCESS || buffer.len() < 16 {
        return None;
    }

    // OBJECT_NAME_INFORMATION starts with a UNICODE_STRING:
    //   USHORT Length;      // offset 0, in BYTES
    //   USHORT MaximumLength;// offset 2
    //   padding;            // offset 4..8 (pointer alignment on x64)
    //   PWSTR Buffer;       // offset 8
    let length_bytes = u16::from_ne_bytes(buffer[0..2].try_into().unwrap()) as usize;
    let char_count = length_bytes / 2;
    if char_count == 0 {
        return None;
    }
    let ptr_bytes: [u8; 8] = buffer[8..16].try_into().unwrap();
    let buf_ptr = unsafe { std::ptr::read_unaligned(ptr_bytes.as_ptr() as *const *mut u16) };
    if buf_ptr.is_null() {
        return None;
    }

    // The string data lives inside the same buffer we just received.
    let data_start = buffer.as_ptr() as usize;
    let target = buf_ptr as usize;
    if target < data_start || target + char_count * 2 > data_start + buffer.len() {
        // Pointer does not point into our buffer — refuse to read it.
        return None;
    }

    let mut chars = Vec::with_capacity(char_count);
    for i in 0..char_count {
        let c = unsafe { *buf_ptr.add(i) };
        chars.push(c);
    }
    Some(wide_to_string(&chars))
}

/// Duplicates a handle from `hProcess` into the current process and
/// checks the object name. Returns true if the handle is the
/// "csgo_singleton_mutex".
fn handle_is_csgo_singleton(hProcess: *mut c_void, handle: &SystemHandleTableEntryInfoEx) -> bool {
    let handle_value = handle.HandleValue as *mut c_void;
    let mut dup: *mut c_void = std::ptr::null_mut();
    if unsafe {
        DuplicateHandle(
            hProcess,
            handle_value,
            GetCurrentProcess(),
            &mut dup,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    } == 0
    {
        return false;
    }
    let name = match get_object_name(dup) {
        Some(n) => n,
        None => {
            unsafe { CloseHandle(dup) };
            return false;
        }
    };
    unsafe { CloseHandle(dup) };
    name.to_lowercase().contains("csgo_singleton_mutex")
}

/// Closes the "csgo_singleton_mutex" handle of a process.
///
/// Returns `Some(handle_value)` when a mutex handle was found and closed.
fn close_mutex_for_process(pid: u32, handles: &[SystemHandleTableEntryInfoEx]) -> Option<usize> {
    let h_process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, pid) };
    if h_process.is_null() {
        crate::logging::warn(format!(
            "cs2ch: OpenProcess(PROCESS_DUP_HANDLE) for pid {pid} failed, error {}",
            crate::logging::last_error()
        ));
        return None;
    }
    let mut closed = None;
    let mut handle_count = 0usize;
    for handle in handles {
        if handle.UniqueProcessId != pid as usize {
            continue;
        }
        handle_count += 1;
        if handle_is_csgo_singleton(h_process, handle) {
            // steal the handle (DuplicateHandle with DUPLICATE_CLOSE_SOURCE)
            // so it gets closed in the target process
            let handle_value = handle.HandleValue as *mut c_void;
            let mut steal: *mut c_void = std::ptr::null_mut();
            if unsafe {
                DuplicateHandle(
                    h_process,
                    handle_value,
                    GetCurrentProcess(),
                    &mut steal,
                    0,
                    0,
                    DUPLICATE_CLOSE_SOURCE,
                )
            } != 0
            {
                unsafe { CloseHandle(steal) };
                closed = Some(handle.HandleValue);
            }
            break;
        }
    }
    unsafe { CloseHandle(h_process) };
    let _ = handle_count;
    closed
}

/// Lists the names of all processes.
///
/// Only the process-enumeration regression test uses this (the product finds
/// its processes through `processes` / `cs2_pids`), so it is kept for the test.
#[allow(dead_code)]
pub fn process_names() -> Vec<String> {
    let mut names = Vec::new();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return names;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    unsafe {
        if Process32FirstW(snap, &mut entry).is_err() {
            let _ = windows::Win32::Foundation::CloseHandle(snap);
            return names;
        }
        loop {
            names.push(format!(
                "{} ({})",
                wide_to_string(&entry.szExeFile),
                entry.th32ProcessID
            ));
            if Process32NextW(snap, &mut entry).is_err() {
                break;
            }
        }
    }
    let _ = unsafe { windows::Win32::Foundation::CloseHandle(snap) };
    names
}

/// The PIDs of all running cs2.exe processes.
pub fn cs2_pids() -> Vec<u32> {
    enum_processes_by_name("cs2.exe")
}

/// The PIDs of all running steam.exe processes.
///
/// Used to find out whether the Steam instance that was started for a launch
/// is still running (the user may close it while we wait for CS2).
pub fn steam_pids() -> Vec<u32> {
    enum_processes_by_name("steam.exe")
}

/// All running processes with their parent PID and executable name.
pub fn processes() -> Vec<(u32, u32, String)> {
    let mut list = Vec::new();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return list;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    unsafe {
        if Process32FirstW(snap, &mut entry).is_err() {
            let _ = windows::Win32::Foundation::CloseHandle(snap);
            return list;
        }
        loop {
            list.push((
                entry.th32ProcessID,
                entry.th32ParentProcessID,
                wide_to_string(&entry.szExeFile),
            ));
            if Process32NextW(snap, &mut entry).is_err() {
                break;
            }
        }
    }
    let _ = unsafe { windows::Win32::Foundation::CloseHandle(snap) };
    list
}

/// Computes the process tree of `root_pid`.
///
/// `parents` maps a PID to the PID of its parent. The result contains the
/// root and every process that descends from it.
pub fn process_tree(root_pid: u32, parents: &HashMap<u32, u32>) -> HashSet<u32> {
    let mut tree: HashSet<u32> = HashSet::new();
    tree.insert(root_pid);
    let mut changed = true;
    while changed {
        changed = false;
        for (pid, parent) in parents {
            if tree.contains(parent) && !tree.contains(pid) {
                tree.insert(*pid);
                changed = true;
            }
        }
    }
    tree
}

/// Watches the Steam instance that was started as `root_pid`.
///
/// Steam is started as `Steam.exe`, and it may restart itself (the classic
/// "Steam relaunches itself with the same arguments" behaviour). The new
/// process keeps the old one as its parent PID, so the instance can be
/// followed with the parent column of the process list.
///
/// The parent relations are remembered between the polls, because a process
/// that dies in between would otherwise break the chain to its children.
///
/// The watcher is used to find out whether the Steam instance of a launch is
/// still alive — if the user closes that Steam window (or Steam crashes),
/// the instance is gone and there is no point in waiting for CS2 any longer.
pub struct SteamInstance {
    /// The PID of the Steam.exe process that was started.
    root: u32,
    /// The parent PID of every process that was seen so far.
    parents: HashMap<u32, u32>,
    /// The name of the client executable ("steam.exe").
    exe_name: String,
}

impl SteamInstance {
    /// Starts watching the process tree of `root_pid`.
    pub fn new(root_pid: u32) -> Self {
        Self::with_exe_name(root_pid, "steam.exe")
    }

    /// Same as [`SteamInstance::new`], but with a different client
    /// executable — used by the tests.
    pub fn with_exe_name(root_pid: u32, exe_name: &str) -> Self {
        Self {
            root: root_pid,
            parents: HashMap::new(),
            exe_name: exe_name.to_string(),
        }
    }

    /// Reads the current process list and remembers the new parent relations.
    pub fn refresh(&mut self) {
        for (pid, parent, _) in processes() {
            self.parents.insert(pid, parent);
        }
    }

    /// The PIDs of the client processes that belong to this instance and are
    /// currently running.
    pub fn steam_pids(&self) -> Vec<u32> {
        let tree = self.tree();
        processes()
            .into_iter()
            .filter(|(pid, _, exe)| tree.contains(pid) && equals_ignore_case(exe, &self.exe_name))
            .map(|(pid, _, _)| pid)
            .collect()
    }

    /// Is the Steam instance still running?
    ///
    /// Only the client processes of *this* instance are counted — the
    /// helpers (`steamwebhelper.exe` and friends) may outlive the client for
    /// a moment, but the client itself is what the user closes.
    ///
    /// The instance is the process tree of the Steam.exe that was started.
    /// Windows keeps the creator PID in the process entry even after the
    /// creator has died, so a Steam that restarts itself (the new process is
    /// a child of the old one) stays part of the tree.
    ///
    /// The steam.exe processes of the *other* accounts are never counted —
    /// they are not in the tree of this launch.
    pub fn is_alive(&self) -> bool {
        !self.steam_pids().is_empty()
    }

    /// All PIDs of the process tree (the root plus everything below it).
    fn tree(&self) -> HashSet<u32> {
        process_tree(self.root, &self.parents)
    }
}

/// Closes the `csgo_singleton_mutex` in the given processes.
///
/// Returns the PIDs in which a mutex was actually closed.
pub fn close_mutexes_in(pids: &[u32]) -> Vec<u32> {
    let mut closed = Vec::new();
    if pids.is_empty() {
        return closed;
    }
    let handles = match get_all_handles() {
        Some(h) => h,
        None => {
            crate::logging::error(
                "cs2ch: NtQuerySystemInformation(SystemExtendedHandleInformation) failed",
            );
            return closed;
        }
    };
    for pid in pids {
        if let Some(handle) = close_mutex_for_process(*pid, &handles) {
            crate::logging::info(format!(
                "cs2ch: patched csgo_singleton_mutex in cs2.exe pid {pid} (handle 0x{handle:x})"
            ));
            closed.push(*pid);
        }
    }
    closed
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "system" {
        fn CreateMutexW(
            lpMutexAttributes: *mut c_void,
            bInitialOwner: i32,
            lpName: *const u16,
        ) -> *mut c_void;
    }

    /// The whole point of the cs2ch port is finding a named mutex in another
    /// process and closing it. This test creates such a mutex in *this*
    /// process and verifies that the detection finds it — if the handle table
    /// parsing or the object-name lookup is broken, the real patch would
    /// silently do nothing.
    #[test]
    fn finds_named_mutex_in_own_process() {
        let name: Vec<u16> = "csgo_singleton_mutex_selftest\0".encode_utf16().collect();
        let mutex = unsafe { CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) };
        assert!(!mutex.is_null(), "CreateMutexW failed");

        let pid = std::process::id();
        let handles = get_all_handles().expect("NtQuerySystemInformation failed");

        let mut found = false;
        let h_process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, pid) };
        assert!(!h_process.is_null(), "OpenProcess failed");

        let mut seen = 0usize;
        for handle in handles.iter().filter(|h| h.UniqueProcessId == pid as usize) {
            seen += 1;
            if handle_is_csgo_singleton(h_process, handle) {
                found = true;
                break;
            }
        }
        unsafe { CloseHandle(h_process) };

        println!("own handles in the system table: {seen}");
        assert!(found, "the named mutex was not found in the handle table");
    }

    /// The object name of a named mutex must be readable.
    #[test]
    fn reads_object_name_of_named_mutex() {
        let name: Vec<u16> = "csgo_singleton_mutex_nametest\0".encode_utf16().collect();
        let mutex = unsafe { CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) };
        assert!(!mutex.is_null(), "CreateMutexW failed");

        let object_name = get_object_name(mutex).expect("no object name");
        println!("object name: {object_name}");
        assert!(
            object_name.to_lowercase().contains("csgo_singleton_mutex"),
            "unexpected object name: {object_name}"
        );
    }

    /// The process enumeration must return the *names* of the processes.
    ///
    /// Two mistakes are caught here: the ANSI/W suffix of the toolhelp
    /// functions and the different structure layout on 64-bit Windows — both
    /// of them silently produced empty process names, so `cs2.exe` was never
    /// found and the mutex was never closed.
    #[test]
    fn process_enumeration_returns_names() {
        let names = process_names();
        assert!(!names.is_empty(), "no processes found at all");

        let own_pid = std::process::id();
        let own = names
            .iter()
            .find(|n| n.ends_with(&format!("({own_pid})")))
            .unwrap_or_else(|| panic!("this process is missing from the process list"));
        println!("this process: {own}");

        // The name must not be empty (that was the bug).
        let exe = own.trim_end_matches(&format!("({own_pid})")).trim();
        assert!(!exe.is_empty(), "the process name must not be empty");
    }

    /// The process tree must contain the root and everything below it — and
    /// nothing else.
    ///
    /// This is how the Steam instance of a launch is identified: Steam may
    /// restart itself, and the new process keeps the old one as its parent
    /// PID, so the whole tree belongs to the instance.
    #[test]
    fn process_tree_contains_the_root_and_its_children() {
        let mut parents: HashMap<u32, u32> = HashMap::new();
        parents.insert(10, 1); // 10 is a child of 1
        parents.insert(11, 10); // 11 is a child of 10
        parents.insert(12, 11); // 12 is a child of 11
        parents.insert(20, 99); // 20 belongs to a different tree

        let tree = process_tree(10, &parents);
        assert!(tree.contains(&10), "the root must be in the tree");
        assert!(tree.contains(&11), "the child must be in the tree");
        assert!(tree.contains(&12), "the grandchild must be in the tree");
        assert!(
            !tree.contains(&20),
            "a foreign process must not be in the tree"
        );
    }

    /// A process that dies leaves its children with a parent PID that no
    /// longer exists. The tree must still work, because the parent relation
    /// was remembered when the process was alive.
    #[test]
    fn process_tree_survives_a_dead_parent() {
        let mut parents: HashMap<u32, u32> = HashMap::new();
        parents.insert(10, 1); // 10 was started by 1
        parents.insert(11, 10); // 11 was started by 10 (which is dead now)

        // 10 is gone from the process list, but the relation is remembered.
        let tree = process_tree(10, &parents);
        assert!(tree.contains(&11), "the child must still be in the tree");
    }

    /// The Steam instance of a launch must be recognised while it runs and
    /// must be gone once it is closed.
    ///
    /// A copy of a harmless executable is started as a stand-in for
    /// `steam.exe` (the name is what the watcher looks for), so the test
    /// covers the real behaviour: a running process is found, a closed one
    /// is not.
    #[test]
    fn steam_instance_is_detected_while_running_and_gone_afterwards() {
        // A stand-in for steam.exe: a copy of `cmd.exe` in the temp folder.
        let dir = std::env::temp_dir().join("accounts_starter_cs2ch_test");
        let _ = std::fs::create_dir_all(&dir);
        let exe = dir.join("steam.exe");
        let system32 = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
        let source = std::path::PathBuf::from(system32)
            .join("System32")
            .join("cmd.exe");
        if std::fs::copy(&source, &exe).is_err() {
            println!("could not copy cmd.exe — skipping the test");
            return;
        }

        // Start the stand-in and let it run for a moment.
        let mut child = std::process::Command::new(&exe)
            .args(["/c", "timeout", "/t", "30"])
            .spawn()
            .expect("the stand-in process must start");
        let child_pid = child.id();

        // While it runs, the instance must be alive.
        let mut instance = SteamInstance::new(child_pid);
        instance.refresh();
        assert!(
            instance.is_alive(),
            "the running stand-in must be found (pids: {:?})",
            instance.steam_pids()
        );

        // Now close it — the instance must be gone.
        let _ = child.kill();
        let _ = child.wait();
        std::thread::sleep(std::time::Duration::from_millis(500));

        instance.refresh();
        assert!(
            !instance.is_alive(),
            "a closed stand-in must not be found (pids: {:?})",
            instance.steam_pids()
        );

        let _ = std::fs::remove_file(&exe);
    }
}
