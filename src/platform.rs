//! Windows helpers: find Steam, create the per-account OS user,
//! and launch Steam (with CS2) as that user.

#![allow(clippy::upper_case_acronyms)]

use crate::model::Account;
use std::ffi::c_void;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    CreateProcessWithLogonW, CREATE_PROCESS_LOGON_FLAGS, LOGON_WITH_PROFILE,
    PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
};

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

// ----------------------------------------------------------------------------
// Launch arguments (SAM-aligned, with the CS2 autostart kept):
//   plain steam.exe, NO `-login` (the DPAPI token in the target user's
//   ConnectCache logs the account in). `-master_ipc_name_override t<login>`
//   IS set — every instance runs via CreateProcessWithLogonW in the
//   *caller's* session, so all accounts share one IPC namespace; without a
//   per-account IPC name the second Steam finds the first one's master IPC,
//   hands the launch over to it and exits (the "second account focuses the
//   first" bug). The override is also how the product and the addon tell
//   the accounts' processes apart.
//   -master_ipc_name_override t<login>
//   --single-process -single_core
//   -nocache -noasync -applaunch 730 -nochatui
//   -nofriendsui -nocache -novid -sw -w 640 -h 480 -nod3d9ex1 -nopreload
//   -no-browser -no-cef-sandbox -nodircheck -norepairfiles -skipstreamingdrivers
//   -noverifyfiles -nocrashmonitor -nocrashdialog -vrdisable -nohltv -nojoy
//   -nosound -allowmultiple +open steam://open/minigameslist +fps_max 30
//   +mat_setvideomode 250 200 1
//   -noborder -x <x> -y <y>   (window placement: no border, unique position)
// ----------------------------------------------------------------------------

/// Locate the Steam installation directory.
///
/// The registry is read (HKCU\Software\Valve\Steam -> SteamPath, which is
/// the installation directory), with fallbacks to the usual install
/// locations.
///
/// The directory is returned (not `Steam.exe`), because other parts of the
/// program need the directory itself (e.g. `config\loginusers.vdf`).
pub fn find_steam_dir() -> Option<PathBuf> {
    // 1) registry
    if let Ok(key) = windows_registry::CURRENT_USER.open("Software\\Valve\\Steam") {
        if let Ok(path) = key.get_string("SteamPath") {
            let path = path.replace('/', "\\");
            if !path.is_empty() {
                let dir = PathBuf::from(path);
                if dir.join("Steam.exe").exists() {
                    return Some(dir);
                }
            }
        }
    }

    // 2) common install locations
    let candidates = [
        std::env::var("ProgramFiles")
            .ok()
            .map(|p| PathBuf::from(p).join("Steam")),
        std::env::var("ProgramFiles(x86)")
            .ok()
            .map(|p| PathBuf::from(p).join("Steam")),
        Some(PathBuf::from(r"C:\Program Files\Steam")),
        Some(PathBuf::from(r"C:\Program Files (x86)\Steam")),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|candidate| candidate.join("Steam.exe").exists())
}

/// Opens a folder in Windows Explorer.
///
/// Done in-process with `ShellExecuteW` (the `"open"` verb of a folder) — no
/// helper program is spawned by the program itself. Returns an error when the
/// shell could not be asked to open it.
pub fn open_folder_in_explorer(folder: &Path) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let folder_wide: Vec<u16> = folder
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let verb: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();

    // ShellExecute returns a value > 32 on success.
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR::from_raw(verb.as_ptr()),
            PCWSTR::from_raw(folder_wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (result.0 as isize) > 32 {
        crate::logging::info(format!("opened {} in Explorer", folder.display()));
        Ok(())
    } else {
        Err(format!(
            "Explorer could not open {} (ShellExecute returned {})",
            folder.display(),
            result.0 as isize
        ))
    }
}

/// Sets the Steam values of the given login for the per-account OS user
/// (`b_<login>`), so Steam logs the account in on its own:
///
/// * `HKCU\Software\Valve\Steam\AutoLoginUser` = `<login>` (`REG_SZ`),
/// * `HKCU\Software\Valve\Steam\RememberPassword` = `1` (`REG_DWORD`).
///
/// The whole path is created if it does not exist yet, so a brand new
/// account gets it as well.
///
/// Implemented purely with Win32 API calls (see [`crate::hive`]) — no helper
/// processes are spawned.
///
/// Non-fatal: if we can't write to `b_<login>`'s registry hive (e.g. missing
/// `SeRestorePrivilege`), Steam still launches — the user just types their
/// login manually.
pub fn set_auto_login_user(login: &str) {
    if let Err(e) = crate::hive::set_auto_login_user(login) {
        eprintln!("warning: {e} (AutoLoginUser / RememberPassword not set)");
    }
}

/// Injects the login token of an account for its own Windows user —
/// the SAM order, *before* Steam starts:
///
/// 1. harvest the newest plain token (`login::newest_token_for_user`,
///    including the plain-token `.bin` the addon/rotation capture keeps),
/// 2. overwrite the target profile's plain-token `.bin` with that
///    iat-newest copy (the addon stays a harmless fallback / capture),
/// 3. run the `--protect` helper **as `b_<login>`**, so `CryptProtectData`
///    uses that user's DPAPI key and writes the `ConnectCache` entry into
///    `b_<login>`'s `%LOCALAPPDATA%\Steam\local.vdf` (started from the copy
///    in `ProgramData` — see [`helper_image_path`]).
pub fn seed_login_token(login: &str, user_name: &str) -> Result<(), String> {
    let profile_dir = crate::hive::profile_dir(user_name)
        .ok_or_else(|| format!("no user profile for '{user_name}'"))?;
    let path = crate::login::local_vdf_path(&profile_dir);
    let key = crate::login::connect_cache_key(login);

    // The newest copy of the token — an older one was already rotated by
    // Steam and would be refused.
    let (owner, plain) = crate::login::newest_token_for_user(login, user_name)
        .ok_or_else(|| format!("no login token of '{login}' found on this machine"))?;
    let wanted = crate::login::token_field(&plain, "iat").unwrap_or_default();
    crate::logging::info(format!(
        "newest login token of '{login}' harvested from '{owner}' (iat={wanted})"
    ));

    // Always overwrite the plain-token bin in the target profile with the
    // iat-newest copy — it is the source for the next launch (and for the
    // addon fallback), never merely "write if missing".
    let addon_token = crate::login::addon_token_path(user_name, login);
    if let Some(parent) = addon_token.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(&addon_token, &plain) {
        Ok(()) => crate::logging::info(format!(
            "plain login token of '{login}' (iat={wanted}) written to {}",
            addon_token.display()
        )),
        Err(e) => crate::logging::warn(format!("could not write {}: {e}", addon_token.display())),
    }

    // The token has to be protected in the account's own session: the DPAPI
    // master key of the user is only available there.
    if std::env::var("ACCOUNTS_STARTER_NO_HELPER").as_deref() == Ok("1") {
        // Diagnostic: do it in this process (the account is impersonated).
        return crate::login::seed_token(login, user_name, &profile_dir);
    }

    // The file with the token has to be readable by the account — so it goes
    // into the temp directory of the account's own profile.
    let temp_dir = profile_dir.join("AppData").join("Local").join("Temp");
    let _ = std::fs::create_dir_all(&temp_dir);
    let temp_file = temp_dir.join(format!(
        "accounts_starter_token_{login}_{}.tmp",
        std::process::id()
    ));
    std::fs::write(&temp_file, &plain)
        .map_err(|e| format!("could not write {}: {e}", temp_file.display()))?;

    let result = run_protector(login, user_name, &temp_file);
    let _ = std::fs::remove_file(&temp_file);
    let _ = std::fs::remove_file(temp_file.with_extension("status"));
    if let Err(e) = result {
        // If the target profile already holds the newest token (readable by
        // its user), the launch can still proceed without the helper.
        if crate::login::issued_at_in_profile(&profile_dir, user_name, login).as_deref()
            == Some(wanted.as_str())
        {
            crate::logging::warn(format!(
                "the token helper failed ({e}) — the profile of '{user_name}' already has the \
                 newest token of '{login}', continuing"
            ));
            return Ok(());
        }
        return Err(e);
    }

    // Did it work? The token has to be there *and* readable by the account.
    match crate::login::read_connect_cache(&path).get(&key) {
        Some(value) => match crate::login::hex_to_bytes(value) {
            Some(blob) => match crate::login::decrypt_token(user_name, &blob, login) {
                Some(read) => {
                    let written = crate::login::token_field(&read, "iat").unwrap_or_default();
                    let wanted = crate::login::token_field(&plain, "iat").unwrap_or_default();
                    if written == wanted {
                        Ok(())
                    } else {
                        Err(format!(
                            "the login token of '{login}' was not written (the old one is still there)"
                        ))
                    }
                }
                None => Err(format!(
                    "the login token of '{login}' could not be read by '{user_name}'"
                )),
            },
            None => Err(format!("the login token of '{login}' is broken")),
        },
        None => Err(format!("the login token of '{login}' was not written")),
    }
}

/// Path of the image to start for the helper modes (`--protect` /
/// `--harvest`).
///
/// A helper runs as `b_<login>` with a UAC-filtered token. If this program
/// itself sits somewhere only the admin (and Administrators) can read — for
/// example on the admin's Desktop, where `C:\Users\<admin>` grants nobody
/// else access — `CreateProcessWithLogonW` fails with *access denied*
/// (`0x80070005`) and the token is never written to the account's profile.
/// Accounts that already hold the newest token survive that through the
/// fallback in [`seed_login_token`]; a new account does not.
///
/// So the helper is started from a copy in `C:\ProgramData\AccountsStarter`
/// with *Everyone: read + execute* — independent of where the program was
/// put. Only our own folder and copy get an ACE; no folder of the user's is
/// touched. The copy's name carries the build's size and modification time,
/// so an update never collides with a helper still running from an older one.
fn helper_image_path() -> Result<PathBuf, String> {
    let source = std::env::current_exe().map_err(|e| format!("no program path: {e}"))?;
    let root = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("AccountsStarter");
    std::fs::create_dir_all(&root)
        .map_err(|e| format!("could not create {}: {e}", root.display()))?;
    crate::acl::ensure_everyone_rights(&root, crate::acl::READ_EXECUTE_ACCESS)
        .map_err(|e| format!("could not make the helper folder accessible: {e}"))?;

    // Build identity: the size and the modification time of the source exe.
    let meta = std::fs::metadata(&source).map_err(|e| format!("no metadata of {source:?}: {e}"))?;
    let len = meta.len();
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    len.hash(&mut hasher);
    modified.hash(&mut hasher);
    let hash = hasher.finish();

    let target = root.join(format!("accounts_starter_helper_{hash:016x}.exe"));
    let is_current = |p: &Path| {
        std::fs::metadata(p)
            .map(|m| m.len() == len)
            .unwrap_or(false)
    };
    if !is_current(&target) {
        let tmp = root.join(format!(
            "accounts_starter_helper_{hash:016x}_{}.tmp",
            std::process::id()
        ));
        std::fs::copy(&source, &tmp)
            .map_err(|e| format!("could not copy the helper to {}: {e}", tmp.display()))?;
        let _ = std::fs::remove_file(&target);
        match std::fs::rename(&tmp, &target) {
            Ok(()) => {}
            Err(_) if is_current(&target) => {
                // Another instance of the program placed the same copy first.
                let _ = std::fs::remove_file(&tmp);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!(
                    "could not place the helper copy at {}: {e}",
                    target.display()
                ));
            }
        }
    }
    crate::acl::ensure_everyone_rights(&target, crate::acl::READ_EXECUTE_ACCESS)
        .map_err(|e| format!("could not make the helper copy accessible: {e}"))?;

    // Best effort: copies of older builds nobody runs any more can go.
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if path != target
                && name.starts_with("accounts_starter_helper_")
                && (name.ends_with(".exe") || name.ends_with(".tmp"))
            {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    Ok(target)
}

/// Starts the program once more as the given Windows user with the given
/// arguments (without the quoted exe path) and returns the helper's status
/// text (the content of `status_file`).
fn run_as_user_helper(
    user_name: &str,
    arguments: &str,
    status_file: &Path,
    log_file: &Path,
) -> Result<String, String> {
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use windows::Win32::System::Threading::{
        CreateProcessWithLogonW, WaitForSingleObject, LOGON_WITH_PROFILE, PROCESS_CREATION_FLAGS,
        PROCESS_INFORMATION, STARTUPINFOW,
    };

    let exe = helper_image_path()?;
    let exe_path = exe.to_string_lossy().to_string();
    let args = format!("\"{}\" {}", exe_path, arguments);
    let mut args_wide = to_wide(&args);
    let username_wide = to_wide(user_name);
    let password_wide = to_wide("123");
    let domain_wide = to_wide(".");
    let exe_wide = to_wide(&exe_path);

    // The output of the helper is captured, so that a failure is visible in
    // the log of the program.
    let log_path_wide = to_wide(&log_file.to_string_lossy());

    // The handle has to be inheritable, otherwise the child does not get it.
    let attributes = windows::Win32::Security::SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<windows::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: windows::core::BOOL(1),
    };
    let handle = unsafe {
        CreateFileW(
            PCWSTR::from_raw(log_path_wide.as_ptr()),
            windows::Win32::Foundation::GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            Some(&attributes),
            windows::Win32::Storage::FileSystem::CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };
    let handle = match handle {
        Ok(handle) => handle,
        Err(e) => {
            crate::logging::warn(format!("could not create the log of the token helper: {e}"));
            windows::Win32::Foundation::HANDLE::default()
        }
    };

    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    si.hStdOutput = handle;
    si.hStdError = handle;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    let started = unsafe {
        CreateProcessWithLogonW(
            PCWSTR::from_raw(username_wide.as_ptr()),
            PCWSTR::from_raw(domain_wide.as_ptr()),
            PCWSTR::from_raw(password_wide.as_ptr()),
            LOGON_WITH_PROFILE,
            PCWSTR::from_raw(exe_wide.as_ptr()),
            Some(PWSTR::from_raw(args_wide.as_mut_ptr())),
            PROCESS_CREATION_FLAGS(0),
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
    };
    if let Err(e) = started {
        let _ = unsafe { CloseHandle(handle) };
        return Err(format!("could not start the token helper: {e}"));
    }

    // Wait for it.
    unsafe {
        let _ = WaitForSingleObject(pi.hProcess, 60_000);
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
        let _ = CloseHandle(handle);
    }

    // What did it say?
    let status = std::fs::read_to_string(status_file)
        .map_err(|_| "the helper did not report a result".to_string())?;
    let _ = std::fs::remove_file(status_file);
    let _ = std::fs::remove_file(log_file);
    Ok(status)
}

/// Starts the program once more as the given Windows user, so that it can
/// protect the login token in that user's session.
fn run_protector(login: &str, user_name: &str, token_file: &Path) -> Result<(), String> {
    let status_file = token_file.with_extension("status");
    let log_file = token_file.with_extension("log");
    let status = run_as_user_helper(
        user_name,
        &format!(
            "--protect {} \"{}\" \"{}\"",
            login,
            token_file.display(),
            status_file.display()
        ),
        &status_file,
        &log_file,
    )?;
    crate::logging::info(format!("token helper: {status}"));
    Ok(())
}

/// Harvests the rotated token after sign-in: runs the `--harvest` helper as
/// `b_<login>` (which decrypts the `ConnectCache` entry and overwrites the
/// plain-token `.bin`), with an in-process fallback via impersonation.
///
/// Returns the `iat` of the harvested token.
pub fn harvest_login_token(login: &str, user_name: &str) -> Result<String, String> {
    let profile_dir = crate::hive::profile_dir(user_name)
        .ok_or_else(|| format!("no user profile for '{user_name}'"))?;
    let temp_dir = profile_dir.join("AppData").join("Local").join("Temp");
    let _ = std::fs::create_dir_all(&temp_dir);
    let status_file = temp_dir.join(format!(
        "accounts_starter_harvest_{login}_{}.status",
        std::process::id()
    ));
    let log_file = temp_dir.join(format!(
        "accounts_starter_harvest_{login}_{}.log",
        std::process::id()
    ));
    let helper = run_as_user_helper(
        user_name,
        &format!("--harvest {} \"{}\"", login, status_file.display()),
        &status_file,
        &log_file,
    );
    match helper {
        Ok(status) if status.starts_with("OK") => {
            crate::logging::info(format!("harvest helper: {status}"));
            // Status format: "OK iat=<n> exp=<n> bytes=<n>".
            let iat = status
                .split_whitespace()
                .find_map(|part| part.strip_prefix("iat="))
                .unwrap_or_default()
                .to_string();
            Ok(iat)
        }
        Ok(status) => {
            crate::logging::warn(format!(
                "harvest helper reported '{status}' — falling back to in-process harvest"
            ));
            crate::login::harvest_rotated_token(login, user_name)
        }
        Err(e) => {
            crate::logging::warn(format!(
                "harvest helper failed ({e}) — falling back to in-process harvest"
            ));
            crate::login::harvest_rotated_token(login, user_name)
        }
    }
}

/// Terminates `steam.exe` / `steamwebhelper.exe` processes owned by the
/// target user `b_<login>` and waits (up to ~10 s) until they are gone,
/// then settles for ~800 ms.
///
/// Steam rewrites `local.vdf` / `loginusers.vdf` / `config.vdf` on exit, so
/// this runs *before* any config or token file is written for a launch.
fn terminate_steam_for_user(user_name: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let targets =
            crate::procs::pids_of_user_exes(user_name, &["steamwebhelper.exe", "steam.exe"]);
        if targets.is_empty() {
            break;
        }
        let pids: Vec<u32> = targets.iter().map(|(pid, _)| *pid).collect();
        crate::logging::info(format!(
            "terminating Steam processes of '{user_name}' before writing config/token: {targets:?}"
        ));
        let killed = crate::procs::kill_processes(&pids);
        crate::logging::info(format!(
            "killed {killed}/{} Steam process(es) of '{user_name}'",
            pids.len()
        ));
        if Instant::now() >= deadline {
            crate::logging::warn(format!(
                "Steam processes of '{user_name}' are still running after ~10 s: {targets:?}"
            ));
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    // Let a terminating Steam finish writing/flushing before the files are
    // touched surgically.
    std::thread::sleep(Duration::from_millis(800));
}

/// Create the Windows user that runs the given Steam login.
///
/// The user name is "b_" + login (lower case), password "123",
/// and the user is added to the Administrators group (as before).
pub fn ensure_account_user(login: &str) -> Result<String, String> {
    use windows_users::{User, UserManager};

    // Always the account's own Windows user — there is no single-user mode.
    let user_name = crate::model::account_user_name(login);
    let mgr = UserManager::local();

    if !mgr.user_exists(&user_name) {
        let user = User::builder()
            .name(user_name.clone())
            .password("123")
            .build();
        mgr.add_user(&user)
            .map_err(|e| format!("failed to create user: {e}"))?;
    }

    // add to the Administrators group (if not already a member)
    if let Ok(groups) = mgr.list_user_groups(&user_name) {
        if !groups
            .iter()
            .any(|g| g.eq_ignore_ascii_case("Administrators"))
        {
            mgr.add_users_to_group(&[&user_name], "Administrators")
                .map_err(|e| format!("failed to add user to Administrators: {e}"))?;
        }
    }

    Ok(user_name)
}

/// Build the Steam command line: plain steam.exe (SAM-style) with the
/// CS2 autostart arguments kept, plus -noborder and the calculated window
/// position (-x / -y).
///
/// No -login — the DPAPI token in the target user's ConnectCache logs the
/// account in.
///
/// `-master_ipc_name_override t<login>` MUST stay in (first argument, like
/// the old batch file): all Steam instances run through
/// CreateProcessWithLogonW in the *caller's* session, so they share one IPC
/// namespace. Without the per-account override the second Steam detects the
/// first one's master IPC, hands its launch over to that instance and exits
/// — the first account's window just gets focused instead of a second
/// instance starting. The override is also how `procs.rs` and the addon
/// tell the accounts' processes apart (`t<login>`).
pub fn build_steam_command_line(login: &str, x: i32, y: i32) -> String {
    let mut args: Vec<String> = vec![
        "-master_ipc_name_override".to_string(),
        format!("t{}", login.to_lowercase()),
    ];
    args.extend([
        "--single-process".to_string(),
        "-single_core".to_string(),
        //"-silent".to_string(),
        "-nocache".to_string(),
        "-noasync".to_string(),
        //"-no-browser".to_string(),
        "-applaunch".to_string(),
        "730".to_string(),
        "-nochatui".to_string(),
        "-nofriendsui".to_string(),
        "-nocache".to_string(),
        "-novid".to_string(),
        "-sw".to_string(),
        "-w".to_string(),
        "640".to_string(),
        "-h".to_string(),
        "480".to_string(),
        "-nod3d9ex1".to_string(),
        "-nopreload".to_string(),
        "-no-browser".to_string(),
        "-no-cef-sandbox".to_string(),
        "-nodircheck".to_string(),
        "-norepairfiles".to_string(),
        "-skipstreamingdrivers".to_string(),
        "-noverifyfiles".to_string(),
        "-nocrashmonitor".to_string(),
        "-nocrashdialog".to_string(),
        "-vrdisable".to_string(),
        "-nohltv".to_string(),
        "-nojoy".to_string(),
        "-nosound".to_string(),
        "-allowmultiple".to_string(),
        "+open".to_string(),
        "steam://open/minigameslist".to_string(),
        "+fps_max".to_string(),
        "30".to_string(),
        "+mat_setvideomode".to_string(),
        "250".to_string(),
        "200".to_string(),
        "1".to_string(),
        // Window placement: no border, unique position per instance
        "-noborder".to_string(),
        "-x".to_string(),
        x.to_string(),
        "-y".to_string(),
        y.to_string(),
    ]);
    args.join(" ")
}

/// Progress of a running launch, shared between the UI and the launch thread.
pub struct LaunchProgress {
    /// Is a launch currently in progress?
    pub running: bool,
    /// Which account is being launched (for the progress bar caption).
    pub account: String,
    /// How far the launch got (0.0 ..= 1.0).
    pub progress: f32,
    /// A message for the user (e.g. "Steam was closed — waiting cancelled").
    pub notice: String,
}

impl Default for LaunchProgress {
    fn default() -> Self {
        Self {
            running: false,
            account: String::new(),
            progress: 0.0,
            notice: String::new(),
        }
    }
}

/// How many polls in a row must see no Steam process of the launch before the
/// wait for CS2 is given up (the poll interval is 500 ms).
const STEAM_GONE_POLLS: u32 = 3;

/// How long to wait after the Steam start before the "Steam was closed" check
/// is done at all — Steam needs a moment to come up, and it may restart
/// itself right after the start.
const STEAM_GONE_GRACE: Duration = Duration::from_secs(5);

/// Decides when the wait for CS2 has to be given up because the Steam
/// instance of the launch was closed (or crashed).
///
/// The decision needs some patience:
/// * the instance must have been seen running at least once (otherwise this
///   is just a slow start),
/// * it must be gone for several polls in a row (Steam may restart itself),
/// * and the grace period after the start must have passed.
pub struct SteamGoneDetector {
    /// Was the Steam instance seen running at all?
    seen: bool,
    /// How many polls in a row did not see any Steam process?
    gone_polls: u32,
    /// When was the launch started?
    started_at: Instant,
}

impl SteamGoneDetector {
    /// Starts the detection at the given moment (the launch start).
    pub fn new(started_at: Instant) -> Self {
        Self {
            seen: false,
            gone_polls: 0,
            started_at,
        }
    }

    /// Reports the state of the Steam instance and answers whether the wait
    /// for CS2 has to be stopped.
    pub fn poll(&mut self, alive: bool) -> bool {
        if alive {
            self.seen = true;
            self.gone_polls = 0;
            return false;
        }
        if !self.seen {
            // The instance was never seen — Steam may still be starting up.
            return false;
        }
        self.gone_polls += 1;
        self.gone_polls >= STEAM_GONE_POLLS && self.started_at.elapsed() >= STEAM_GONE_GRACE
    }
}

/// Watches the Steam instance of a launch.
///
/// The instance is found in two ways, and it is enough that one of them finds
/// it:
/// * the **process tree** of the Steam.exe process we started — Steam
///   sometimes restarts itself, and the new process keeps the old one as its
///   parent PID, so the whole tree belongs to the instance;
/// * the **owner** of the steam.exe processes — every account runs as its own
///   Windows user (`b_<login>`), so the owner tells which account a
///   steam.exe belongs to. This catches a Steam that is not a child of the
///   process we started (the parent link is then lost).
///
/// The steam.exe processes of the *other* accounts are never counted.
pub struct SteamWatch {
    /// The process tree of the launched Steam.
    instance: crate::cs2ch::SteamInstance,
    /// The Windows user the account runs as (`b_<login>`).
    user_name: String,
    /// The decision logic.
    detector: SteamGoneDetector,
}

impl SteamWatch {
    /// Starts watching the Steam instance that was launched as `root_pid`.
    ///
    /// `user_name` is the Windows user the account runs as (`b_<login>`).
    pub fn new(root_pid: u32, user_name: &str, started_at: Instant) -> Self {
        let mut instance = crate::cs2ch::SteamInstance::new(root_pid);
        instance.refresh();
        Self {
            instance,
            user_name: user_name.to_string(),
            detector: SteamGoneDetector::new(started_at),
        }
    }

    /// Refreshes the process list and reports whether the Steam instance was
    /// closed (or crashed) and the wait for CS2 should be stopped.
    pub fn poll(&mut self) -> bool {
        self.instance.refresh();

        // The instance is alive as long as one of its steam.exe processes
        // runs — either in the process tree or as the account's user.
        let alive = self.instance.is_alive()
            || !crate::procs::steam_pids_of_user(&self.user_name).is_empty();

        self.detector.poll(alive)
    }
}

// ----------------------------------------------------------------------------
// Win32 FFI for finding the CS2 window by class name (SDL_app) and measuring
// its size after launch.
// ----------------------------------------------------------------------------

#[link(name = "user32")]
extern "system" {
    fn EnumWindows(lpEnumFunc: *mut c_void, lParam: *mut c_void) -> i32;
    fn GetClassNameW(hWnd: *mut c_void, lpClassName: *mut u16, nMaxCount: i32) -> i32;
    fn GetWindowRect(hWnd: *mut c_void, lpRect: *mut RECT) -> i32;
    fn GetWindowThreadProcessId(hWnd: *mut c_void, lpdwProcessId: *mut u32) -> u32;
    fn GetSystemMetrics(nIndex: i32) -> i32;
}

const SM_CXSCREEN: i32 = 0;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// A CS2 window: its HWND and the process ID that owns it.
#[derive(Debug, Clone, Copy)]
struct Cs2Window {
    hwnd: *mut c_void,
    pid: u32,
}

/// Enumeration callback: collects all windows whose class name is "SDL_app"
/// (the class CS2/SDL2 uses for its main window) along with their process IDs.
extern "system" fn enum_sdl_app_windows(hwnd: *mut c_void, lparam: *mut c_void) -> i32 {
    let windows = match unsafe { (lparam as *mut Vec<Cs2Window>).as_mut() } {
        Some(w) => w,
        None => return 0,
    };

    let mut class_name = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, class_name.as_mut_ptr(), class_name.len() as i32) };
    if len == 0 {
        return 1;
    }
    let class_str = String::from_utf16_lossy(&class_name[..len as usize]);
    if class_str != "SDL_app" {
        return 1;
    }

    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };

    windows.push(Cs2Window { hwnd, pid });
    1
}

/// Snapshots all currently visible CS2 windows (class "SDL_app") before launch,
/// so we can later identify which window is the new one.
fn snapshot_cs2_windows() -> Vec<Cs2Window> {
    let mut windows: Vec<Cs2Window> = Vec::new();
    unsafe {
        EnumWindows(
            enum_sdl_app_windows as *mut c_void,
            &mut windows as *mut Vec<Cs2Window> as *mut c_void,
        );
    }
    windows
}

/// Finds a CS2 window whose PID was NOT in `existing_pids` — i.e. a window that
/// appeared after launch. Returns its HWND, PID, and screen rect.
///
/// Only windows of a real `cs2.exe` process are considered: Steam's own
/// windows (`steamwebhelper`) use the same window class `SDL_app`, and
/// mistaking one of them for the game would end the wait far too early.
fn find_new_cs2_window(
    existing_pids: &[u32],
    cs2_pids: &[u32],
) -> Option<(*mut c_void, u32, RECT)> {
    let mut windows: Vec<Cs2Window> = Vec::new();
    unsafe {
        EnumWindows(
            enum_sdl_app_windows as *mut c_void,
            &mut windows as *mut Vec<Cs2Window> as *mut c_void,
        );
    }
    for window in &windows {
        if !cs2_pids.contains(&window.pid) {
            continue;
        }
        if !existing_pids.contains(&window.pid) {
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if unsafe { GetWindowRect(window.hwnd, &mut rect) } != 0 {
                return Some((window.hwnd, window.pid, rect));
            }
        }
    }
    None
}

/// Returns the measured (width, height) of a newly-appeared CS2 window,
/// excluding any windows that were already running before launch.
fn measure_new_cs2_window(existing_pids: &[u32]) -> Option<(i32, i32)> {
    let cs2_pids = crate::cs2ch::cs2_pids();
    match find_new_cs2_window(existing_pids, &cs2_pids) {
        Some((_hwnd, pid, rect)) => {
            let w = rect.right - rect.left;
            let h = rect.bottom - rect.top;
            crate::logging::debug(format!("new CS2 window belongs to pid {pid}, size {w}x{h}"));
            Some((w, h))
        }
        None => None,
    }
}

// ----------------------------------------------------------------------------
// Position tracker: stacks CS2 windows side-by-side, wrapping to the next
// row when they no longer fit the screen width.
// ----------------------------------------------------------------------------

struct PositionState {
    x: i32,
    y: i32,
    row_height: i32,
    screen_width: i32,
}

static POSITION_STATE: std::sync::OnceLock<std::sync::Mutex<PositionState>> =
    std::sync::OnceLock::new();

fn position_state() -> &'static std::sync::Mutex<PositionState> {
    POSITION_STATE.get_or_init(|| {
        let screen_width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        std::sync::Mutex::new(PositionState {
            x: 0,
            y: 0,
            row_height: 0,
            screen_width,
        })
    })
}

/// Hands out the next launch position (x, y) and advances the tracker
/// assuming a 512x512 window. The tracker is corrected after the real
/// window size is measured via [`correct_position`].
fn take_position() -> (i32, i32) {
    let mut s = position_state().lock().unwrap();
    let pos = (s.x, s.y);
    s.x += 512;
    s.row_height = s.row_height.max(512);
    if s.x + 512 > s.screen_width {
        s.x = 0;
        s.y += s.row_height;
        s.row_height = 0;
    }
    pos
}

/// Corrects the tracker after measuring the actual window size at
/// `(taken_x, taken_y)` so subsequent launches use the real dimensions.
fn correct_position(taken_x: i32, _taken_y: i32, w: i32, h: i32) {
    let mut s = position_state().lock().unwrap();
    s.x = taken_x + w;
    s.row_height = s.row_height.max(h);
    if s.x + w > s.screen_width {
        s.x = 0;
        s.y += s.row_height;
        s.row_height = 0;
    }
}

/// Launch the given account: create the per-account Windows user if needed,
/// then start Steam (with CS2) as that user at a unique position so windows
/// stack without overlap. After CS2's window appears (detected by class
/// name "SDL_app"), its actual size is measured and the position tracker
/// is corrected.
///
/// `launch_state` is shared with the UI and used to report the progress of
/// the launch.
/// Launches Steam (with CS2) as the given account.
///
/// The account runs as its own Windows user (`b_<login>`).
pub fn launch_account(
    account: &Account,
    launch_state: &Arc<Mutex<LaunchProgress>>,
    ctx: &egui::Context,
) -> Result<(), String> {
    // Sets the progress (0.0 ..= 1.0) and requests a repaint.
    let set_progress = |progress: f32| {
        if let Ok(mut s) = launch_state.lock() {
            s.progress = progress;
        }
        ctx.request_repaint();
    };

    // Shows a message to the user (e.g. "Steam was closed").
    let set_notice = |notice: String| {
        if let Ok(mut s) = launch_state.lock() {
            s.notice = notice;
        }
        ctx.request_repaint();
    };

    // When was this launch started?
    let started_at = Instant::now();

    let steam_dir = find_steam_dir().ok_or_else(|| "Steam installation not found".to_string())?;
    let steam_exe = steam_dir.join("Steam.exe");
    if !steam_exe.exists() {
        return Err(format!("Steam.exe not found at {}", steam_exe.display()));
    }

    // SAM model: the account ALWAYS runs as its own Windows user
    // (`b_<login>`). There is no single-user/current-session mode.
    let user_name = ensure_account_user(&account.login)?;
    crate::logging::info(format!(
        "launching account '{}' as its own Windows user '{}'",
        account.login, user_name
    ));

    set_progress(0.05);

    // Steam must be fully down before any config/token file is written
    // (it rewrites them on exit): terminate this user's Steam first. A
    // previous instance of the same account is thereby relaunched cleanly
    // instead of being started a second time alongside itself.
    terminate_steam_for_user(&user_name);

    // Clear a stale ActiveProcess marker in the target hive (recorded
    // pid dead) so the new client does not think a Steam is already up.
    if let Err(e) = crate::hive::clear_stale_active_process_for_user(&user_name) {
        crate::logging::warn(format!(
            "could not clear the stale ActiveProcess marker of '{user_name}': {e}"
        ));
    }

    // AutoLoginUser (lower-case login) + RememberPassword=1 in the target hive.
    set_auto_login_user(&account.login.to_lowercase());
    set_progress(0.2);

    // Mark the account in the shared configuration of the Steam installation:
    // it is the account Steam may log in automatically ("AutoLogin"), it gets
    // its Steam ID in `config.vdf` and the account chooser is switched off.
    //
    // Both files are shared by all the Steam instances, so this has to
    // happen right before the launch.
    match crate::steam_cfg::set_auto_login_account(&account.login) {
        Ok(()) => crate::logging::info(format!(
            "'{}' is marked as the account Steam logs in automatically",
            account.login
        )),
        Err(e) => crate::logging::warn(format!(
            "could not mark '{}' as the auto login account: {e}",
            account.login
        )),
    }
    if let Err(e) = crate::steam_cfg::prepare_account_entry(&account.login) {
        crate::logging::warn(format!(
            "could not prepare the account entry of '{}': {e}",
            account.login
        ));
    }

    // The `b_<login>` users read the shared configuration files. Make sure
    // "Everyone" has access to them — a restrictive ACL on one of these
    // files is what made Steam drop to the login window instead of logging
    // the account in automatically (see HANDOFF.md, section 12). The check
    // and the fix use the native Windows ACL APIs — no helper process.
    for (name, path) in [
        ("loginusers.vdf", crate::steam_cfg::loginusers_path()),
        ("config.vdf", crate::steam_cfg::config_vdf_path()),
    ] {
        let Some(path) = path else { continue };
        match crate::acl::ensure_everyone_access(&path) {
            Ok(crate::acl::AclState::Fixed) => crate::logging::warn(format!(
                "{name}: 'Everyone' had no access - the permissions were fixed"
            )),
            Ok(crate::acl::AclState::Ok) => {}
            Err(e) => crate::logging::warn(format!("{name}: could not verify/fix the access: {e}")),
        }
    }

    // Token injection BEFORE Steam starts, in the target user's context
    // (SAM order): harvest newest plain token, overwrite the target
    // profile bin, then --protect as b_<login> (see seed_login_token).
    // Steam must be down here — it was terminated above.
    let token_result = seed_login_token(&account.login, &user_name);
    match token_result {
        Ok(()) => crate::logging::info(format!("the login token of '{}' is ready", account.login)),
        Err(e) => {
            crate::logging::warn(format!(
                "the login token of '{}' could not be prepared: {e}",
                account.login
            ));
            // Without the token Steam asks for the password — tell the user
            // what to do about it.
            set_notice(format!(
                "No login token of '{}' on this machine — log the account in once \
                 with the password, after that Steam remembers it.",
                account.login
            ));
        }
    }

    // hand out a unique screen position for this instance
    let (pos_x, pos_y) = take_position();
    crate::logging::info(format!("window position: x={pos_x} y={pos_y}"));

    // Snapshot all CS2 windows already running before launch, so we can
    // identify which window is the new one after Steam starts CS2.
    let existing_windows = snapshot_cs2_windows();
    let existing_pids: Vec<u32> = existing_windows.iter().map(|w| w.pid).collect();
    crate::logging::info(format!(
        "existing CS2 windows before launch: {} (pids: {:?})",
        existing_windows.len(),
        existing_pids
    ));

    // The Steam instances that are already running (for the log).
    //
    // The Steam instance of *this* launch is found by the owner of the
    // steam.exe processes (every account runs as its own Windows user), so
    // the steam.exe of the other accounts are never mistaken for it.
    let steam_pids_before = crate::cs2ch::steam_pids();
    crate::logging::info(format!(
        "running steam.exe instances before launch: {:?}",
        steam_pids_before
    ));

    // The CS2 instances that are already running. Their
    // csgo_singleton_mutex has to be closed before the new instance starts,
    // otherwise CS2 refuses to start ("Only one instance of the game can be
    // running at one time").
    let existing_cs2_pids = crate::cs2ch::cs2_pids();
    crate::logging::info(format!(
        "running cs2.exe instances before launch: {:?}",
        existing_cs2_pids
    ));

    let command_line = build_steam_command_line(&account.login, pos_x, pos_y);
    // run as that user via CreateProcessWithLogonW.
    // This creates the process in the caller's interactive session,
    // so the Steam window appears on this desktop (not in session 0).
    let username_wide = to_wide(&user_name);
    let password_wide = to_wide("123");
    // The local computer. With `NULL` the logon only works while the account
    // is logged on; with "." it always works.
    let domain_wide = to_wide(".");
    let exe_path = steam_exe
        .to_str()
        .ok_or_else(|| format!("Steam.exe path is not valid UTF-8: {}", steam_exe.display()))?;
    let exe_wide = to_wide(exe_path);

    // The command line MUST start with the (quoted) executable path:
    // Steam parses it with the usual argv rules, so the first token
    // becomes argv[0].
    let mut args_wide = to_wide(&format!("\"{exe_path}\" {command_line}"));
    crate::logging::info(format!(
        "command line: {}",
        String::from_utf16_lossy(&args_wide[..args_wide.len() - 1])
    ));

    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    // Plain steam.exe as b_<login>, without `-login`. The command line
    // carries `-master_ipc_name_override t<login>`: all instances run in
    // the caller's session, so the per-account IPC name is what keeps the
    // second Steam from handing its launch over to the first one.
    //
    // No custom environment block is passed (lpEnvironment = NULL):
    // CreateProcessWithLogonW rejects every hand-built block with
    // ERROR_INVALID_PARAMETER (87) — every env-block combination tried
    // during development failed, env=None always worked. Building the block
    // also called LogonUserW + LoadUserProfileW in *this* process and leaked
    // the profile load (no UnloadUserProfileW), so LOGON_WITH_PROFILE raced
    // an already-loaded profile (first attempt 87, Steam then started into a
    // clean login window and never loaded its machineuser store). With NULL,
    // Windows builds the environment from the profile itself and loads the
    // profile exactly once, synchronously, inside CreateProcessWithLogonW —
    // so Steam finds its own %LOCALAPPDATA%, registry hive and DPAPI keys
    // ready. The VPROJECT/Source2Launcher extras of the old batch file were
    // therefore never delivered through this API anyway (the block was
    // always rejected).
    let started = {
        let mut start = |flags: CREATE_PROCESS_LOGON_FLAGS| unsafe {
            CreateProcessWithLogonW(
                PCWSTR::from_raw(username_wide.as_ptr()),
                PCWSTR::from_raw(domain_wide.as_ptr()),
                PCWSTR::from_raw(password_wide.as_ptr()),
                flags,
                PCWSTR::from_raw(exe_wide.as_ptr()),
                Some(PWSTR::from_raw(args_wide.as_mut_ptr())),
                PROCESS_CREATION_FLAGS(0),
                None, // environment from the loaded profile (LOGON_WITH_PROFILE)
                PCWSTR::null(),
                &si,
                &mut pi,
            )
        };

        let mut result = start(LOGON_WITH_PROFILE);
        if let Err(e) = result {
            // LOGON_WITH_PROFILE fails with 87 when the profile is already
            // loaded by a still-running logon of this user. Retry without
            // the flag — the process then still runs as b_<login> and gets
            // the profile environment of the already-loaded profile.
            crate::logging::warn(format!(
                "CreateProcessWithLogonW with LOGON_WITH_PROFILE failed ({e}) — retrying without the flag"
            ));
            result = start(CREATE_PROCESS_LOGON_FLAGS(0));
        }
        result
    };

    if let Err(e) = started {
        return Err(format!("could not start Steam: {e}"));
    }

    crate::logging::info(format!(
        "Steam started, pid={} (thread {})",
        pi.dwProcessId, pi.dwThreadId
    ));
    set_progress(0.4);

    // close handles we no longer need
    let _ = unsafe { CloseHandle(pi.hThread) };
    let _ = unsafe { CloseHandle(pi.hProcess) };

    // Watch the Steam instance of this launch (process tree of the started
    // pid, plus steam.exe processes owned by b_<login>), so a close/crash
    // while waiting for CS2 is noticed.
    let mut steam_watch = SteamWatch::new(pi.dwProcessId, &user_name, started_at);

    // The logon above mounts b_<login>'s registry hive in this session, so we
    // can write AutoLoginUser into the *live* hive as a fallback for accounts
    // whose profile did not exist yet when we edited it offline.
    {
        let login = account.login.clone();
        std::thread::spawn(move || {
            crate::hive::wait_and_write_autologin(&login, Duration::from_secs(30));
        });
    }

    // Give Steam a moment to start up and launch CS2 before we start
    // hunting for the csgo_singleton_mutex handle.
    std::thread::sleep(Duration::from_secs(2));

    // Poll for up to 60 seconds.
    //
    // On every iteration we
    //   * close the csgo_singleton_mutex in the cs2.exe instances that were
    //     already running (the cs2ch logic), and
    //   * look for the NEW CS2 window (class "SDL_app", belonging to a new
    //     cs2.exe process) so we can measure its real size.
    //
    // The mutex has to be closed *before* the new instance starts: a new
    // cs2.exe cannot create the singleton mutex while a previous one still
    // holds it, and would exit with "Only one instance of the game can be
    // running at one time". So we keep patching for the whole wait — the old
    // instance may even create its mutex a little later.
    crate::logging::info("waiting for CS2 to start and patching csgo_singleton_mutex…");
    let measure_deadline = Instant::now() + Duration::from_secs(120);
    let mut patched = false;
    let mut measured = false;
    loop {
        // Close the mutex of the already running instances on every poll.
        //
        // We keep patching until the new window showed up, so we do not
        // interfere with the new instance afterwards.
        if !measured {
            let closed = crate::cs2ch::close_mutexes_in(&existing_cs2_pids);
            if !closed.is_empty() && !patched {
                patched = true;
                crate::logging::info(format!(
                    "csgo_singleton_mutex patched in cs2.exe pids {:?}",
                    closed
                ));
                set_progress(0.9);
            }
        }

        // Wait for the new CS2 window (class "SDL_app" of a new cs2.exe
        // process) so we can measure its actual size and position the next
        // window correctly.
        if !measured {
            if let Some((w, h)) = measure_new_cs2_window(&existing_pids) {
                if w > 0 && h > 0 {
                    crate::logging::info(format!(
                        "new CS2 window detected: {w}x{h} at ({pos_x}, {pos_y})"
                    ));
                    correct_position(pos_x, pos_y, w, h);
                    measured = true;
                    set_progress(0.95);
                }
            }
        }

        // Everything done — the launch is complete.
        if measured {
            break;
        }

        // Is the Steam instance of this launch still there?
        //
        // If the user closed that Steam window (or Steam crashed), CS2 will
        // never start, so there is no point in waiting any longer.
        if steam_watch.poll() {
            crate::logging::warn(format!(
                "the Steam instance of '{}' was closed (or crashed) — stopping the wait for CS2",
                account.login
            ));
            set_notice("Steam closed — CS2 wait stopped".to_string());
            break;
        }

        if Instant::now() >= measure_deadline {
            crate::logging::warn(format!(
                "timeout waiting for CS2 (patched={patched}, window measured={measured})"
            ));
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    // After sign-in / CS2 window detection: harvest the rotated token.
    // Steam wrote a new DPAPI blob into b_<login>'s ConnectCache on
    // sign-in; decrypt it (helper as b_<login>) and keep the plain token
    // as the source for the next launch.
    match harvest_login_token(&account.login, &user_name) {
        Ok(iat) => crate::logging::info(format!(
            "rotated login token of '{}' harvested (iat={iat})",
            account.login
        )),
        Err(e) => crate::logging::warn(format!(
            "could not harvest the rotated token of '{}': {e}",
            account.login
        )),
    }

    crate::logging::info(format!(
        "launch finished for '{}' after {}",
        account.login,
        crate::logging::format_duration(crate::logging::elapsed_ms())
    ));

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The helper image is placed in `ProgramData\AccountsStarter` (never
    /// next to the GUI exe, which may sit on a Desktop no other user can
    /// read), has Everyone read + execute and nothing of the user's is
    /// modified. The exe name carries the build's size/mtime stamp.
    #[test]
    fn helper_image_is_a_readable_copy_in_programdata() {
        let path = helper_image_path().expect("helper copy in ProgramData");
        let root = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
            .join("AccountsStarter");
        assert!(path.starts_with(&root), "{path:?} is not under {root:?}");
        assert!(
            path.file_name()
                .map(|n| n.to_string_lossy().starts_with("accounts_starter_helper_"))
                .unwrap_or(false),
            "unexpected file name: {path:?}"
        );
        let source = std::env::current_exe().unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            std::fs::metadata(&source).unwrap().len(),
            "the copy has the size of the running program"
        );
        // Calling the fixer again finds nothing to fix: Everyone already has
        // read + execute.
        assert_eq!(
            crate::acl::ensure_everyone_rights(&path, crate::acl::READ_EXECUTE_ACCESS).unwrap(),
            crate::acl::AclState::Ok
        );
        assert_eq!(
            crate::acl::ensure_everyone_rights(&root, crate::acl::READ_EXECUTE_ACCESS).unwrap(),
            crate::acl::AclState::Ok
        );
        // Do not leave a copy of the test binary lying around: in a real run
        // it is the application itself that is copied here.
        let _ = std::fs::remove_file(&path);
    }

    /// The Steam watcher must only report "gone" after the instance was seen
    /// running and then disappeared for several polls in a row.
    #[test]
    fn steam_gone_detector_needs_the_instance_to_be_seen_first() {
        // The instance was never seen running -> a slow start, no abort.
        let mut detector = SteamGoneDetector::new(Instant::now());
        for _ in 0..20 {
            assert!(
                !detector.poll(false),
                "a Steam instance that was never seen must not abort the wait"
            );
        }
    }

    /// As long as the Steam instance is running, the wait goes on.
    #[test]
    fn steam_gone_detector_keeps_waiting_while_steam_runs() {
        let mut detector = SteamGoneDetector::new(Instant::now());
        for _ in 0..20 {
            assert!(
                !detector.poll(true),
                "the wait must continue while the Steam instance is running"
            );
        }
    }

    /// When the Steam instance disappears after having been seen, the wait is
    /// given up (after a few polls).
    #[test]
    fn steam_gone_detector_reports_a_closed_steam() {
        // Started long enough ago, so the grace period has passed.
        let mut detector = SteamGoneDetector::new(Instant::now() - Duration::from_secs(30));
        assert!(
            !detector.poll(true),
            "an alive Steam must not abort the wait"
        );
        assert!(!detector.poll(false), "one poll is not enough");
        assert!(!detector.poll(false), "two polls are not enough");
        assert!(
            detector.poll(false),
            "after three polls the wait must be given up"
        );
    }

    /// A Steam that restarts itself must not abort the wait: the instance is
    /// seen again before the third poll.
    #[test]
    fn steam_gone_detector_survives_a_steam_restart() {
        let mut detector = SteamGoneDetector::new(Instant::now() - Duration::from_secs(30));
        assert!(!detector.poll(true));
        assert!(!detector.poll(false));
        assert!(!detector.poll(false));
        // Steam came back — the counter is reset.
        assert!(!detector.poll(true));
        assert!(!detector.poll(false));
        assert!(!detector.poll(false));
    }

    /// The whole detection must work with a real process: a stand-in for
    /// `steam.exe` is started, the watcher must see it, and after it is
    /// closed the watcher must report "gone" — which is what stops the wait
    /// for CS2.
    ///
    /// This is the end-to-end proof of the feature: the user closes the
    /// Steam window -> the wait for CS2 is given up.
    #[test]
    fn steam_watch_detects_a_closed_steam_instance() {
        // A stand-in for steam.exe: a copy of cmd.exe in the temp folder.
        let dir = std::env::temp_dir().join("accounts_starter_watch_test");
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

        let mut child = std::process::Command::new(&exe)
            .args(["/c", "timeout", "/t", "30"])
            .spawn()
            .expect("the stand-in process must start");
        let child_pid = child.id();

        // The watch starts "long ago", so the grace period has passed.
        //
        // The user name is one that cannot exist, so the owner check cannot
        // find a Steam of another account — only the process tree counts.
        let mut watch = SteamWatch::new(
            child_pid,
            "b_account_that_does_not_exist",
            Instant::now() - Duration::from_secs(30),
        );

        // While the stand-in runs, the wait goes on.
        assert!(
            !watch.poll(),
            "the wait must continue while the Steam instance is running"
        );

        // Now the user closes the Steam window -> the process is gone.
        let _ = child.kill();
        let _ = child.wait();
        std::thread::sleep(Duration::from_millis(300));

        // The first poll after the close does not abort yet (the instance has
        // to be gone for several polls), the third one does.
        assert!(!watch.poll(), "one poll is not enough");
        assert!(!watch.poll(), "two polls are not enough");
        assert!(
            watch.poll(),
            "after three polls the wait for CS2 must be given up"
        );

        let _ = std::fs::remove_file(&exe);
    }

    /// SAM model: plain steam.exe, no `-login` (the DPAPI token logs the
    /// account in). The per-account IPC override MUST stay: all instances
    /// run in the caller's session, so without it the second Steam would
    /// hand its launch over to the first one. The CS2 autostart args stay.
    #[test]
    fn command_line_logs_the_account_in() {
        let args = build_steam_command_line("testlogin", 0, 0);
        let tokens: Vec<&str> = args.split_whitespace().collect();

        assert!(
            tokens.contains(&"-master_ipc_name_override") && tokens.contains(&"ttestlogin"),
            "the per-account IPC override must be present: {args}"
        );
        assert!(
            !tokens.contains(&"-noreactlogin"),
            "-noreactlogin must not be used any more: {args}"
        );
        assert!(
            !tokens.contains(&"-vgui"),
            "-vgui must not be used any more: {args}"
        );
        // The CS2 autostart is kept.
        assert!(
            tokens.contains(&"-applaunch") && tokens.contains(&"730"),
            "{args}"
        );
    }

    /// `-login` is never present: it would make Steam log in with a
    /// password instead of the stored token.
    #[test]
    fn the_login_argument_is_optional() {
        let args = build_steam_command_line("testlogin", 0, 0);
        assert!(
            !args.split_whitespace().any(|t| t == "-login"),
            "-login must never be present: {args}"
        );
    }

    /// The command line must start with the (quoted) executable path so
    /// Steam's argv[0] is the exe; the `-master_ipc_name_override`
    /// argument follows right behind it.
    #[test]
    fn command_line_starts_with_the_executable() {
        let login = "testlogin";
        let args = build_steam_command_line(login, 10, 20);

        // This is what the launcher puts into lpCommandLine.
        let exe = "C:\\Program Files (x86)\\Steam\\Steam.exe";
        let command_line = format!("\"{exe}\" {args}");

        // The first token must be the executable path.
        let first_token = command_line
            .split_whitespace()
            .next()
            .expect("the command line must not be empty");
        assert_eq!(
            first_token, "\"C:\\Program",
            "the first token of the command line must be the quoted exe path"
        );

        // The IPC override must be present (per-account isolation — the
        // instances all share the caller's session).
        let tokens: Vec<&str> = command_line.split_whitespace().collect();
        assert!(
            tokens.contains(&"-master_ipc_name_override") && tokens.contains(&"ttestlogin"),
            "-master_ipc_name_override ttestlogin must be present: {command_line}"
        );
    }

    /// Two accounts get command lines that differ ONLY in the IPC name —
    /// that per-account name is what isolates the Steam instances (they all
    /// run in the caller's session).
    #[test]
    fn each_account_gets_its_own_ipc_name() {
        let a = build_steam_command_line("accountone", 0, 0);
        let b = build_steam_command_line("accounttwo", 0, 0);
        assert!(a.contains("-master_ipc_name_override taccountone"), "{a}");
        assert!(b.contains("-master_ipc_name_override taccounttwo"), "{b}");
        assert!(!a.contains("-login") && !b.contains("-login"));
        // Everything besides the IPC name is identical.
        let strip = |s: &str| {
            s.replace("-master_ipc_name_override taccountone", "")
                .replace("-master_ipc_name_override taccounttwo", "")
        };
        assert_eq!(strip(&a), strip(&b));
    }
}
