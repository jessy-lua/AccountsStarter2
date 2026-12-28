//! The shared configuration of the Steam installation.
//!
//! Two files decide *which* account Steam logs in when it starts:
//!
//! * `config\loginusers.vdf` — the accounts of this Steam installation. The
//!   account that may be logged in automatically is marked with
//!   `"AutoLogin" "1"` (and `"RememberPassword" "1"`); all the other
//!   accounts have `"AutoLogin" "0"`.
//! * `config\config.vdf` — the installation wide settings. It holds the
//!   Steam ID of every account (`InstallConfigStore\Software\Valve\Steam\
//!   Accounts\<login>\SteamID`) and the flag that stops Steam from showing
//!   the account chooser (`InstallConfigStore\WebStorage\Auth\
//!   AlwaysShowUserChooser`).
//!
//! Both files are shared by every Steam instance of the installation — that
//! is why the account that is launched has to be marked right before the
//! launch.
//!
//! The files are **not** written back from a parsed tree: Steam writes them
//! itself, with its own formatting and its own escaping. Only the value of
//! the key that has to change is replaced — everything else stays byte for
//! byte the same (see `vdf::set_value_in_text`).

use std::path::{Path, PathBuf};

use crate::vdf::{self, Node};

/// The directory of the Steam installation.
pub fn steam_dir() -> Option<PathBuf> {
    let key = windows_registry::CURRENT_USER
        .open("Software\\Valve\\Steam")
        .ok()?;
    for name in ["SteamPath", "SteamExe"] {
        if let Ok(value) = key.get_string(name) {
            let path = PathBuf::from(value.replace('/', "\\"));
            if path.is_dir() {
                return Some(path);
            }
            if name == "SteamExe" {
                if let Some(parent) = path.parent() {
                    if parent.is_dir() {
                        return Some(parent.to_path_buf());
                    }
                }
            }
        }
    }
    None
}

/// `config\loginusers.vdf` of the Steam installation.
pub fn loginusers_path() -> Option<PathBuf> {
    Some(steam_dir()?.join("config").join("loginusers.vdf"))
}

/// `config\config.vdf` of the Steam installation.
pub fn config_vdf_path() -> Option<PathBuf> {
    Some(steam_dir()?.join("config").join("config.vdf"))
}

/// The Steam ID (64 bit) of an account — the key of its entry in
/// `loginusers.vdf`.
pub fn steam_id_of(login: &str) -> Option<String> {
    let path = loginusers_path()?;
    let text = std::fs::read_to_string(&path).ok()?;
    let root = vdf::parse(&text)?;
    let Node::Block(users) = vdf::get(&root, &["users"])? else {
        return None;
    };
    for (steam_id, node) in users {
        let name = match node {
            Node::Value(value) => value.clone(),
            Node::Block(children) => children
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("AccountName"))
                .and_then(|(_, value)| match value {
                    Node::Value(value) => Some(value.clone()),
                    Node::Block(_) => None,
                })?,
        };
        if name.eq_ignore_ascii_case(login) {
            return Some(steam_id.clone());
        }
    }
    None
}

/// Marks an account as the one Steam logs in automatically.
///
/// The account gets `"RememberPassword" "1"` and `"AutoLogin" "1"`, all the
/// other accounts get `"AutoLogin" "0"` — so that exactly one account can
/// be logged in.
pub fn set_auto_login_account(login: &str) -> Result<(), String> {
    let path = loginusers_path().ok_or_else(|| "Steam installation not found".to_string())?;
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;

    // The accounts of the installation (with their Steam ID).
    let root = vdf::parse(&text).ok_or_else(|| format!("could not parse {}", path.display()))?;
    let Node::Block(users) = vdf::get(&root, &["users"]).ok_or("no users in loginusers.vdf")?
    else {
        return Err("the users block of loginusers.vdf is broken".to_string());
    };

    let mut accounts: Vec<(String, String)> = Vec::new();
    for (steam_id, node) in users {
        let name = match node {
            Node::Value(value) => value.clone(),
            Node::Block(children) => children
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("AccountName"))
                .and_then(|(_, value)| match value {
                    Node::Value(value) => Some(value.clone()),
                    Node::Block(_) => None,
                })
                .unwrap_or_default(),
        };
        accounts.push((steam_id.clone(), name));
    }

    if !accounts
        .iter()
        .any(|(_, name)| name.eq_ignore_ascii_case(login))
    {
        return Err(format!("'{login}' is not listed in {}", path.display()));
    }

    // Change the flags of every account — in the text, so that the rest of
    // the file stays exactly as it was.
    let mut updated = text.clone();
    for (steam_id, name) in &accounts {
        let is_target = name.eq_ignore_ascii_case(login);
        let block = ["users", steam_id.as_str()];
        updated = set_flag(&updated, &block, "RememberPassword", "1")?;
        updated = set_flag(
            &updated,
            &block,
            "AllowAutoLogin",
            if is_target { "1" } else { "0" },
        )?;
        updated = set_flag(
            &updated,
            &block,
            "AutoLogin",
            if is_target { "1" } else { "0" },
        )?;
        updated = set_flag(
            &updated,
            &block,
            "MostRecent",
            if is_target { "1" } else { "0" },
        )?;
        if is_target {
            // The time of the last login — Steam writes it itself when the
            // account signs in; the launch keeps it fresh (the SAM does the
            // same for every launch of an account).
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs().to_string())
                .unwrap_or_default();
            if !now.is_empty() {
                updated = set_flag(&updated, &block, "timestamp", &now)?;
            }
        }
    }

    write_vdf_file(&path, &updated)
}

/// Sets a flag of an account in `loginusers.vdf`.
fn set_flag(text: &str, block: &[&str], key: &str, value: &str) -> Result<String, String> {
    vdf::set_value_in_text(text, block, key, value)
}

/// Writes the Steam ID of an account into `config.vdf` and stops Steam from
/// showing the account chooser.
///
/// The `WebStorage` block with the flag `AlwaysShowUserChooser` is in the
/// `InstallConfigStore` — next to `Software`, not below it. If it is not
/// switched off Steam shows the account chooser (the login window) instead
/// of logging the account in.
pub fn prepare_account_entry(login: &str) -> Result<(), String> {
    let path = config_vdf_path().ok_or_else(|| "Steam installation not found".to_string())?;
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let mut updated = text.clone();

    // The Steam ID of the account — under `Accounts\<lower login>` (the SAM
    // path). If that block does not exist (an older entry with the original
    // case), the original spelling is used as a fallback.
    if let Some(steam_id) = steam_id_of(login) {
        let lower = login.to_lowercase();
        let path = [
            "InstallConfigStore",
            "Software",
            "Valve",
            "Steam",
            "Accounts",
            lower.as_str(),
        ];
        updated = match vdf::set_value_in_text(&updated, &path, "SteamID", &steam_id) {
            Ok(text) => text,
            Err(_) => {
                let original = [
                    "InstallConfigStore",
                    "Software",
                    "Valve",
                    "Steam",
                    "Accounts",
                    login,
                ];
                vdf::set_value_in_text(&updated, &original, "SteamID", &steam_id)?
            }
        };
    }

    // No account chooser — the account is logged in automatically.
    updated = vdf::set_value_in_text(
        &updated,
        &["InstallConfigStore", "WebStorage", "Auth"],
        "AlwaysShowUserChooser",
        "0",
    )?;

    write_vdf_file(&path, &updated)
}

/// Writes a VDF file — with a backup of the original (only the first time:
/// a backup that was created by an earlier run is the untouched original).
fn write_vdf_file(path: &Path, text: &str) -> Result<(), String> {
    let backup = path.with_extension("vdf.bak");
    if !backup.exists() {
        let _ = std::fs::copy(path, &backup);
    }
    std::fs::write(path, text).map_err(|e| format!("could not write {}: {e}", path.display()))
}
