//! The login token of a Steam account — this is what makes Steam log an
//! account in automatically.
//!
//! Steam remembers an account that was logged in on this machine in
//! `%LOCALAPPDATA%\Steam\local.vdf`:
//!
//! ```text
//! "MachineUserConfigStore" { "Software" { "Valve" { "Steam" { "ConnectCache" {
//!     "<crc32 of the account name>1"  "<DPAPI protected refresh token>"
//! }}}}}
//! ```
//!
//! Two things are important:
//!
//! * The key is the CRC-32 of the *lower case* account name, plus a `1`.
//! * The value is protected with DPAPI (user scope) and the account name is
//!   used as the *entropy* — so the token can only be read by the Windows
//!   user that owns the file.
//!
//! Every account runs as its own Windows user (`b_<login>`), so the token
//! has to be handed over to that user: it is decrypted (as the user that
//! owns it) and encrypted again *in the context of the target user*.
//! Otherwise Steam finds no token for the account and asks for the password
//! — the account *is* logged in on this machine, but the program does not
//! know it.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB,
};
use windows::Win32::Security::{
    ImpersonateLoggedOnUser, LogonUserW, RevertToSelf, LOGON32_LOGON_INTERACTIVE,
    LOGON32_PROVIDER_DEFAULT,
};
use windows::Win32::UI::Shell::{LoadUserProfileW, UnloadUserProfile, PROFILEINFOW};

use crate::vdf::{self, Node};

/// The password of the per-account Windows users (same scheme as the old
/// C# version).
pub const ACCOUNT_PASSWORD: &str = "123";

/// The CRC-32 (IEEE 802.3, the zlib/Steam variant) of a byte slice.
///
/// Steam keys the `ConnectCache` entries of `local.vdf` with this value.
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for byte in data {
        crc ^= *byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    crc ^ 0xFFFF_FFFF
}

/// The key of the `ConnectCache` entry of an account.
pub fn connect_cache_key(login: &str) -> String {
    format!("{:x}1", crc32_ieee(login.to_lowercase().as_bytes()))
}

/// The path of the `ConnectCache` block in a `local.vdf`.
const CONNECT_CACHE: [&str; 5] = [
    "MachineUserConfigStore",
    "Software",
    "Valve",
    "Steam",
    "ConnectCache",
];

/// The `local.vdf` of a Windows user profile.
pub fn local_vdf_path(profile_dir: &Path) -> PathBuf {
    profile_dir
        .join("AppData")
        .join("Local")
        .join("Steam")
        .join("local.vdf")
}

/// Reads the `ConnectCache` entries of a `local.vdf` file.
pub fn read_connect_cache(path: &Path) -> BTreeMap<String, String> {
    let mut entries = BTreeMap::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return entries;
    };
    let Some(root) = vdf::parse(&text) else {
        return entries;
    };
    let Some(Node::Block(children)) = vdf::get(&root, &CONNECT_CACHE) else {
        return entries;
    };
    for (key, node) in children {
        if let Node::Value(value) = node {
            entries.insert(key.clone(), value.clone());
        }
    }
    entries
}

/// Writes the `ConnectCache` entries back into a `local.vdf` file.
///
/// The file is changed *in place* (only the value of the key is replaced) —
/// so that the rest of the file stays exactly as Steam wrote it.
pub fn write_connect_cache(path: &Path, entries: &BTreeMap<String, String>) -> Result<(), String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut updated = text.clone();
    let mut in_place = true;

    for (key, value) in entries {
        match crate::vdf::set_value_in_text(
            &updated,
            &[
                "MachineUserConfigStore",
                "Software",
                "Valve",
                "Steam",
                "ConnectCache",
            ],
            key,
            value,
        ) {
            Ok(next) => updated = next,
            Err(_) => {
                in_place = false;
                break;
            }
        }
    }

    if !in_place {
        // The file (or the block path in it) does not exist yet — build the
        // `MachineUserConfigStore\...\ConnectCache` skeleton Steam itself
        // writes, keeping any entries that were already in the file.
        let mut all = read_connect_cache(path);
        all.extend(entries.iter().map(|(k, v)| (k.clone(), v.clone())));
        updated = skeleton_local_vdf(&all);
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    std::fs::write(path, updated).map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// Builds a minimal `local.vdf` in the format Steam writes, containing only
/// the given `ConnectCache` entries.
///
/// Used when the file (or the block path in it) does not exist yet, so that
/// the token can still be injected into a brand-new profile.
fn skeleton_local_vdf(entries: &BTreeMap<String, String>) -> String {
    let mut out = String::new();
    out.push_str("\"MachineUserConfigStore\"\n{\n");
    out.push_str("\t\"Software\"\n\t{\n");
    out.push_str("\t\t\"Valve\"\n\t\t{\n");
    out.push_str("\t\t\t\"Steam\"\n\t\t\t{\n");
    out.push_str("\t\t\t\t\"ConnectCache\"\n\t\t\t\t{\n");
    for (key, value) in entries {
        out.push_str(&format!(
            "\t\t\t\t\t\"{key}\"\t\t\"{}\"\n",
            value.replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }
    out.push_str("\t\t\t\t}\n");
    out.push_str("\t\t\t}\n");
    out.push_str("\t\t}\n");
    out.push_str("\t}\n");
    out.push_str("}\n");
    out
}

// ----------------------------------------------------------------------------
// DPAPI
// ----------------------------------------------------------------------------

/// Protects data with DPAPI (user scope, with the account name as entropy).
///
/// This runs in the context of the *current* user.
///
/// Steam describes the blobs it writes with `ObjectBuffer` — the same
/// description is used here, so that the blob looks exactly like the ones
/// Steam writes itself.
pub fn protect(plaintext: &[u8], entropy: &[u8]) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: plaintext.len() as u32,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let ent = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_ptr() as *mut u8,
    };
    let description = wide("ObjectBuffer");
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::from_raw(description.as_ptr()),
            if entropy.is_empty() { None } else { Some(&ent) },
            None,
            None,
            windows::Win32::Security::Cryptography::CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .ok()?;
        let data = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(output.pbData as *mut c_void)));
        Some(data)
    }
}

/// Unprotects DPAPI data (user scope, with the account name as entropy).
pub fn unprotect(blob: &[u8], entropy: &[u8]) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: blob.len() as u32,
        pbData: blob.as_ptr() as *mut u8,
    };
    let ent = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            if entropy.is_empty() { None } else { Some(&ent) },
            None,
            None,
            windows::Win32::Security::Cryptography::CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .ok()?;
        let data = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(output.pbData as *mut c_void)));
        Some(data)
    }
}

/// Runs a function in the context of another Windows user.
///
/// The token is created with the account's password, so DPAPI uses that
/// user's master key — the data can be read by that user afterwards.
pub fn as_user<T>(user_name: &str, password: &str, action: impl FnOnce() -> T) -> Option<T> {
    let user_wide = wide(user_name);
    let domain_wide = wide(".");
    let password_wide = wide(password);

    let mut token: HANDLE = HANDLE::default();
    let logged_on = unsafe {
        LogonUserW(
            PCWSTR::from_raw(user_wide.as_ptr()),
            PCWSTR::from_raw(domain_wide.as_ptr()),
            PCWSTR::from_raw(password_wide.as_ptr()),
            LOGON32_LOGON_INTERACTIVE,
            LOGON32_PROVIDER_DEFAULT,
            &mut token,
        )
    };
    if logged_on.is_err() {
        return None;
    }

    // The profile of the user has to be loaded: only then Windows uses the
    // *cached* DPAPI master key of that user — the same key that the Steam
    // client of the account uses. Without the profile DPAPI would derive a
    // new key from the password, and Steam could not read the data again.
    let mut profile_info: PROFILEINFOW = unsafe { std::mem::zeroed() };
    profile_info.dwFlags = 0;
    let mut profile_user = wide(user_name);
    profile_info.lpUserName = PWSTR(profile_user.as_mut_ptr());
    let profile_loaded = unsafe { LoadUserProfileW(token, &mut profile_info) }.is_ok();

    let impersonated = unsafe { ImpersonateLoggedOnUser(token) }.is_ok();
    if !impersonated {
        if profile_loaded {
            let _ = unsafe { UnloadUserProfile(token, profile_info.hProfile) };
        }
        let _ = unsafe { CloseHandle(token) };
        return None;
    }

    let result = action();

    let _ = unsafe { RevertToSelf() };
    // Unload the profile again (symmetric to the load above): leaving it
    // loaded leaks a profile reference — the next CreateProcessWithLogonW
    // with LOGON_WITH_PROFILE for this user then races an already-loaded
    // profile (ERROR_INVALID_PARAMETER) and Steam starts with a profile
    // that is still being loaded/unloaded by another process.
    if profile_loaded {
        let _ = unsafe { UnloadUserProfile(token, profile_info.hProfile) };
    }
    let _ = unsafe { CloseHandle(token) };
    Some(result)
}

/// The bytes of the entropy DPAPI uses for an account: the lower case
/// account name.
pub fn entropy(login: &str) -> Vec<u8> {
    login.to_lowercase().as_bytes().to_vec()
}

// ----------------------------------------------------------------------------
// The token of an account
// ----------------------------------------------------------------------------

/// The profile directories of the local Windows users.
fn user_profile_dirs() -> Vec<(String, PathBuf)> {
    let mut dirs = Vec::new();
    let Ok(entries) = std::fs::read_dir("C:\\Users") else {
        return dirs;
    };
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "Public" || name == "Default" || name == "All Users" {
            continue;
        }
        let path = entry.path();
        if path.join("NTUSER.DAT").exists() {
            dirs.push((name, path));
        }
    }
    dirs
}

/// Every `local.vdf` on this machine that can hold a login token.
///
/// That is the `local.vdf` of every Windows user **and** the per account
/// client directories (`%LOCALAPPDATA%\SteamAccounts\<login>\Steam`) —
/// Steam writes the rotated token into the directory it runs with, so the
/// newest copy of a token is often in one of those.
fn token_locations() -> Vec<(String, PathBuf)> {
    let mut locations = Vec::new();
    for (owner, profile) in user_profile_dirs() {
        locations.push((owner.clone(), local_vdf_path(&profile)));

        let accounts = profile.join("AppData").join("Local").join("SteamAccounts");
        let Ok(entries) = std::fs::read_dir(&accounts) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path().join("Steam").join("local.vdf");
            if path.is_file() {
                locations.push((owner.clone(), path));
            }
        }
    }
    locations
}

/// Every copy of the login token of an account that is on this machine.
///
/// The token is rotated when it is used, so the *newest* copy is the one
/// that still works — the older ones are refused by Steam.
pub fn find_all_tokens(login: &str) -> Vec<(String, Vec<u8>)> {
    let key = connect_cache_key(login);
    let mut found = Vec::new();
    for (owner, path) in token_locations() {
        if !path.exists() {
            continue;
        }
        let entries = read_connect_cache(&path);
        if let Some(value) = entries.get(&key) {
            if let Some(bytes) = hex_to_bytes(value) {
                found.push((owner, bytes));
            }
        }
    }
    found
}

/// The moment the token of an account was issued (`iat`) — the copy in the
/// profile of the given Windows user.
///
/// `None` when that profile does not have a token of the account (or it
/// cannot be read).
pub fn issued_at_in_profile(profile_dir: &Path, user_name: &str, login: &str) -> Option<String> {
    let key = connect_cache_key(login);
    let value = read_connect_cache(&local_vdf_path(profile_dir))
        .get(&key)?
        .clone();
    let blob = hex_to_bytes(&value)?;
    let plain = decrypt_token(user_name, &blob, login)?;
    token_field(&plain, "iat")
}

/// The payload of a login token (the second part of the JWT, decoded).
///
/// The interesting values are `iat` (when the token was issued), `exp` (when
/// it expires) and `sub` (the Steam ID of the account).
pub fn token_payload(token: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(token);
    let mut parts = text.split('.');
    let _header = parts.next()?;
    let payload = parts.next()?;
    // Base64 url safe decoding (without padding).
    let mut bytes = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for c in payload.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => continue,
        } as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    String::from_utf8(bytes).ok()
}

/// The value of a field of the token payload (e.g. `"iat"`).
pub fn token_field(token: &[u8], field: &str) -> Option<String> {
    let payload = token_payload(token)?;
    let needle = format!("\"{field}\"");
    let start = payload.find(&needle)? + needle.len();
    let rest = &payload[start..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"')?;
        Some(stripped[..end].to_string())
    } else {
        let end = rest.find([',', '}', ' ']).unwrap_or(rest.len());
        Some(rest[..end].to_string())
    }
}

/// Decrypts the token of an account — as the user that owns it.
pub fn decrypt_token(owner: &str, blob: &[u8], login: &str) -> Option<Vec<u8>> {
    let ent = entropy(login);
    // The token of our own user can be read directly.
    if let Some(plain) = unprotect(blob, &ent) {
        return Some(plain);
    }
    // Otherwise the owner has to be impersonated (their password is known).
    as_user(owner, ACCOUNT_PASSWORD, || unprotect(blob, &ent)).flatten()
}

/// Encrypts a token *for* a Windows user — so that the user's Steam can
/// read it.
pub fn encrypt_for_user(user_name: &str, plaintext: &[u8], login: &str) -> Option<Vec<u8>> {
    let ent = entropy(login);
    as_user(user_name, ACCOUNT_PASSWORD, || protect(plaintext, &ent)).flatten()
}

/// The file in which the addon (`OurSteamAddon.dll`) keeps the token of an
/// account.
///
/// Steam rotates the token on every login — the addon catches the new one
/// and writes it there (as plain text: it is the token *of* that user). It is
/// the freshest token of the account.
pub fn addon_token_path(user_name: &str, login: &str) -> PathBuf {
    PathBuf::from("C:\\Users")
        .join(user_name)
        .join("AppData")
        .join("Local")
        .join("Steam")
        .join(format!("accounts_starter_token_{login}.bin"))
}

/// The token from the file of the addon (if it is there).
pub fn addon_token(user_name: &str, login: &str) -> Option<Vec<u8>> {
    let data = std::fs::read(addon_token_path(user_name, login)).ok()?;
    if data.is_empty() {
        None
    } else {
        Some(data)
    }
}

/// The newest plain token of an account, taking the copies belonging to
/// `user_name` (its `ConnectCache` **and** its plain-token `.bin` file) into
/// account as well.
///
/// This is the SAM-aligned harvest used before every (own-user) launch: the
/// plain token with the highest `iat` — including the rotated token the
/// addon may have captured into `accounts_starter_token_<login>.bin` — is
/// the source that gets re-protected for `b_<login>`.
pub fn newest_token_for_user(login: &str, user_name: &str) -> Option<(String, Vec<u8>)> {
    newest_token_among(login, &[user_name.to_string()])
}

/// Unix time (seconds) — the reference for the `exp`/`nbf` checks below.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Whether the payload audience (`aud`) of a token contains `client` — the
/// audience Steam's client validates before it uses a refresh token. A
/// token for another audience (e.g. only `web`) is refused by the client
/// even though its signature and `iat` look fine.
fn aud_contains_client(payload: &str) -> bool {
    // `"aud": [ "client", ... ]` (Steam) — look inside the array only.
    let Some(start) = payload.find("\"aud\"") else {
        return false;
    };
    let rest = &payload[start..];
    let Some(array_start) = rest.find('[') else {
        // Single string form: `"aud": "client"`.
        return rest[rest.find(':').unwrap_or(0)..].contains("\"client\"");
    };
    let array_end = rest[array_start..]
        .find(']')
        .map(|end| array_start + end)
        .unwrap_or(rest.len());
    rest[array_start..array_end].contains("\"client\"")
}

/// Whether a plain token can be used by Steam *now*: it carries a subject,
/// its audience contains `client`, it is not expired (`exp` > now) and not
/// yet-before-its-time (`nbf` <= now when present). Steam silently refuses
/// an expired or wrong-audience refresh token (clean login window).
fn token_is_usable(plain: &[u8], now: i64) -> bool {
    let Some(payload) = token_payload(plain) else {
        return false;
    };
    if token_field(plain, "sub").is_none_or(|sub| sub.is_empty()) {
        return false;
    }
    if !aud_contains_client(&payload) {
        return false;
    }
    let Some(exp) = token_field(plain, "exp").and_then(|value| value.parse::<i64>().ok()) else {
        return false;
    };
    if exp <= now {
        return false;
    }
    if let Some(nbf) = token_field(plain, "nbf").and_then(|value| value.parse::<i64>().ok()) {
        if nbf > now {
            return false;
        }
    }
    true
}

/// Picks the usable token with the highest `iat` out of the given copies.
///
/// Copies that are expired, not yet valid, or meant for another audience
/// are skipped — even when they carry the newest `iat` (a copy harvested
/// just before a rotation/expiry must never shadow a still-valid one).
fn pick_newest_usable(candidates: Vec<(String, Vec<u8>)>, now: i64) -> Option<(String, Vec<u8>)> {
    let mut best: Option<(String, Vec<u8>, i64)> = None;
    for (owner, plain) in candidates {
        if !token_is_usable(&plain, now) {
            continue;
        }
        let issued = token_field(&plain, "iat")
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(0);
        if best
            .as_ref()
            .map(|(_, _, best_issued)| issued > *best_issued)
            .unwrap_or(true)
        {
            best = Some((owner, plain, issued));
        }
    }
    best.map(|(owner, plain, _)| (owner, plain))
}

/// The newest copy of the token — the copies of the given owners are read
/// as well (the owner of a copy can usually be read directly, because the
/// program runs as that user).
fn newest_token_among(login: &str, extra_owners: &[String]) -> Option<(String, Vec<u8>)> {
    let mut candidates: Vec<(String, Vec<u8>)> = Vec::new();
    for (owner, blob) in find_all_tokens(login) {
        if let Some(plain) = decrypt_token(&owner, &blob, login) {
            candidates.push((owner, plain));
        }
    }
    for owner in extra_owners {
        if let Some(plain) = token_of_owner(login, owner) {
            candidates.push((owner.clone(), plain));
        }
    }
    // The file of the addon — it holds the token that Steam rotated last
    // (the newest one of all).
    for owner in extra_owners {
        if let Some(plain) = addon_token(owner, login) {
            candidates.push((owner.clone(), plain));
        }
    }
    pick_newest_usable(candidates, unix_now())
}

/// The token of an account in the profile of a given user.
fn token_of_owner(login: &str, user_name: &str) -> Option<Vec<u8>> {
    let key = connect_cache_key(login);
    let path = local_vdf_path(&PathBuf::from(format!("C:\\Users\\{user_name}")));
    if !path.exists() {
        return None;
    }
    let value = read_connect_cache(&path).get(&key)?.clone();
    let blob = hex_to_bytes(&value)?;
    decrypt_token(user_name, &blob, login)
}

/// Hands the login token of an account over to the account's own Windows
/// user, so that its Steam logs the account in automatically.
///
/// The token is taken from the `local.vdf` of the user that logged the
/// account in the last time (it is protected with *that* user's DPAPI key),
/// decrypted, encrypted again for the account's own user and written into
/// that user's `local.vdf`.
pub fn seed_token(login: &str, user_name: &str, profile_dir: &Path) -> Result<(), String> {
    let path = local_vdf_path(profile_dir);

    // The newest copy of the token — an older one was already rotated by
    // Steam and would be refused.
    let (owner, plain) = newest_token_among(login, &[user_name.to_string()])
        .ok_or_else(|| format!("no login token of '{login}' found on this machine"))?;
    let wanted = token_field(&plain, "iat").unwrap_or_default();

    // Is that copy already the one in the account's own profile? Then there
    // is nothing to do — Steam wrote it there itself.
    if owner.eq_ignore_ascii_case(user_name)
        && issued_at_in_profile(profile_dir, user_name, login).as_deref() == Some(wanted.as_str())
    {
        return Ok(());
    }

    let new_blob = encrypt_for_user(user_name, &plain, login).ok_or_else(|| {
        format!("the login token of '{login}' could not be encrypted for '{user_name}'")
    })?;

    let mut entries = read_connect_cache(&path);
    entries.insert(connect_cache_key(login), bytes_to_hex(&new_blob));
    write_connect_cache(&path, &entries)
        .map_err(|e| format!("could not write the login token of '{login}': {e}"))
}

/// Harvests the rotated token of an account after sign-in.
///
/// Steam writes a *new* DPAPI blob into the `ConnectCache` of
/// `b_<login>`'s `local.vdf` on every sign-in. This decrypts that entry
/// (in the context of `user_name` — directly when the `--harvest` helper runs
/// as that user, via impersonation otherwise) and overwrites the plain-token
/// `.bin` file with it, so the fresh token is the source for the next launch.
///
/// Returns the `iat` of the harvested token.
pub fn harvest_rotated_token(login: &str, user_name: &str) -> Result<String, String> {
    let profile_dir = crate::hive::profile_dir(user_name)
        .unwrap_or_else(|| PathBuf::from(format!("C:\\Users\\{user_name}")));
    let path = local_vdf_path(&profile_dir);
    let key = connect_cache_key(login);
    let value = read_connect_cache(&path)
        .get(&key)
        .ok_or_else(|| format!("no ConnectCache entry of '{login}' in {}", path.display()))?
        .clone();
    let blob = hex_to_bytes(&value)
        .ok_or_else(|| format!("the ConnectCache entry of '{login}' is broken"))?;
    let plain = decrypt_token(user_name, &blob, login)
        .ok_or_else(|| format!("the token of '{login}' could not be decrypted as '{user_name}'"))?;
    let iat = token_field(&plain, "iat").unwrap_or_default();

    let bin = addon_token_path(user_name, login);
    if let Some(parent) = bin.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    std::fs::write(&bin, &plain).map_err(|e| format!("could not write {}: {e}", bin.display()))?;
    Ok(iat)
}

/// The bytes of a hex string.
pub fn hex_to_bytes(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(text.len() / 2);
    let chars: Vec<char> = text.chars().collect();
    for pair in chars.chunks(2) {
        let high = pair[0].to_digit(16)?;
        let low = pair[1].to_digit(16)?;
        bytes.push((high * 16 + low) as u8);
    }
    Some(bytes)
}

/// The hex representation of a byte slice (lower case, as Steam writes it).
pub fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_the_known_test_vector() {
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn the_connect_cache_key_is_the_crc_of_the_account_name() {
        // The keys of a real `local.vdf` of this machine.
        assert_eq!(connect_cache_key("hues0nh0xdk"), "e73cfa1b1");
        assert_eq!(connect_cache_key("hues04j3m8f"), "500e227a1");
        assert_eq!(connect_cache_key("HUES04J3M8F"), "500e227a1");
    }

    #[test]
    fn hex_is_converted_both_ways() {
        assert_eq!(bytes_to_hex(&[0x01, 0xab, 0xff]), "01abff");
        assert_eq!(hex_to_bytes("01abff"), Some(vec![0x01, 0xab, 0xff]));
        assert_eq!(hex_to_bytes("0"), None);
    }

    /// Builds a JWT-shaped token (`header.payload.sig`, base64url) from a
    /// payload JSON text, the way `token_payload` reads real tokens.
    fn fake_token(payload: &str) -> Vec<u8> {
        fn enc(data: &[u8]) -> String {
            const ALPHABET: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let mut out = String::new();
            for chunk in data.chunks(3) {
                let b = [
                    chunk[0],
                    *chunk.get(1).unwrap_or(&0),
                    *chunk.get(2).unwrap_or(&0),
                ];
                out.push(ALPHABET[(b[0] >> 2) as usize] as char);
                out.push(ALPHABET[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
                if chunk.len() > 1 {
                    out.push(ALPHABET[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char);
                }
                if chunk.len() > 2 {
                    out.push(ALPHABET[(b[2] & 63) as usize] as char);
                }
            }
            out
        }
        format!(
            "{}.{}.sig",
            enc(br#"{"typ":"JWT","alg":"EdDSA"}"#),
            enc(payload.as_bytes())
        )
        .into_bytes()
    }

    #[test]
    fn a_valid_client_token_is_usable() {
        // The shape of a real token of this machine (iat/exp far apart).
        let token = fake_token(
            r#"{ "iss": "steam", "sub": "76561198887190131", "aud": [ "client", "web" ], "exp": 2000000000, "nbf": 1000, "iat": 1500 }"#,
        );
        assert!(token_is_usable(&token, 1_700_000_000));
    }

    #[test]
    fn an_expired_token_is_not_usable_even_with_the_newest_iat() {
        // The newest copy by iat expired (exp <= now) — Steam refuses it,
        // so selection must fall back to the older, still-valid copy.
        let expired_newest = fake_token(
            r#"{ "sub": "76561198887190131", "aud": [ "client" ], "exp": 1600000000, "iat": 1599999000 }"#,
        );
        let valid_older = fake_token(
            r#"{ "sub": "76561198887190131", "aud": [ "client" ], "exp": 2000000000, "iat": 1500000000 }"#,
        );
        assert!(!token_is_usable(&expired_newest, 1_700_000_000));
        let picked = pick_newest_usable(
            vec![
                ("newest_expired".to_string(), expired_newest),
                ("older_valid".to_string(), valid_older.clone()),
            ],
            1_700_000_000,
        )
        .expect("the still-valid copy must be picked");
        assert_eq!(picked.0, "older_valid");
        assert_eq!(picked.1, valid_older);
    }

    #[test]
    fn a_wrong_audience_token_is_not_usable() {
        // No "client" in aud (e.g. a web-only token) — refused by the client.
        let web_only = fake_token(
            r#"{ "sub": "76561198887190131", "aud": [ "web", "renew" ], "exp": 2000000000, "iat": 1500000000 }"#,
        );
        assert!(!token_is_usable(&web_only, 1_700_000_000));
        assert!(pick_newest_usable(vec![("web".to_string(), web_only)], 1_700_000_000).is_none());
    }

    #[test]
    fn a_not_yet_valid_token_is_not_usable() {
        let future = fake_token(
            r#"{ "sub": "76561198887190131", "aud": [ "client" ], "exp": 2000000000, "nbf": 1900000000, "iat": 1899999000 }"#,
        );
        assert!(!token_is_usable(&future, 1_700_000_000));
    }

    #[test]
    fn among_usable_tokens_the_newest_iat_wins() {
        let older = fake_token(
            r#"{ "sub": "76561198887190131", "aud": [ "client" ], "exp": 2000000000, "iat": 1500000000 }"#,
        );
        let newer = fake_token(
            r#"{ "sub": "76561198887190131", "aud": [ "client" ], "exp": 2000000000, "iat": 1600000000 }"#,
        );
        let picked = pick_newest_usable(
            vec![
                ("older".to_string(), older),
                ("newer".to_string(), newer.clone()),
            ],
            1_700_000_000,
        )
        .expect("a usable token must be picked");
        assert_eq!(picked.0, "newer");
        assert_eq!(picked.1, newer);
    }

    /// A `local.vdf` that does not exist yet must still be written — the
    /// skeleton is created so that a brand-new profile gets a token.
    #[test]
    fn a_missing_local_vdf_is_created_with_the_skeleton() {
        let dir =
            std::env::temp_dir().join(format!("accounts_starter_skeleton_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("local.vdf");

        let mut entries = BTreeMap::new();
        entries.insert("e73cfa1b1".to_string(), "01000000d08c9ddf".to_string());
        write_connect_cache(&path, &entries).expect("the file must be created");

        // The file exists and can be read back with the same entry.
        let read = read_connect_cache(&path);
        assert_eq!(
            read.get("e73cfa1b1").map(String::as_str),
            Some("01000000d08c9ddf")
        );

        // The skeleton is valid VDF that Steam can parse.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"MachineUserConfigStore\""));
        assert!(text.contains("\"ConnectCache\""));
        assert!(
            crate::vdf::parse(&text).is_some(),
            "the skeleton must parse"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When the file already holds entries, a new entry is merged into the
    /// skeleton instead of replacing the file.
    #[test]
    fn an_existing_entry_is_kept_when_a_new_one_is_added() {
        let dir =
            std::env::temp_dir().join(format!("accounts_starter_skeleton2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("local.vdf");

        let mut first = BTreeMap::new();
        first.insert("aaaa1".to_string(), "01aa".to_string());
        write_connect_cache(&path, &first).expect("first write");

        let mut second = BTreeMap::new();
        second.insert("bbbb1".to_string(), "02bb".to_string());
        write_connect_cache(&path, &second).expect("second write");

        let read = read_connect_cache(&path);
        assert_eq!(read.get("aaaa1").map(String::as_str), Some("01aa"));
        assert_eq!(read.get("bbbb1").map(String::as_str), Some("02bb"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
