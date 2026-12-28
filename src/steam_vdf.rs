//! Reads the Steam accounts from `config\loginusers.vdf`.
//!
//! The file lives in the Steam installation directory and lists every Steam
//! account that ever logged in on this machine:
//!
//! ```text
//! "users"
//! {
//!     "76561198887190131"
//!     {
//!         "AccountName"      "hues0nh0xdk"
//!         "PersonaName"      "h34p"
//!         ...
//!     }
//! }
//! ```
//!
//! * `AccountName` is the Steam **login**.
//! * `PersonaName` is the **username** (the tag shown in the game).

use crate::model::Account;
use std::path::PathBuf;

/// The Steam installation directory (where `config\loginusers.vdf` lives).
pub fn steam_dir() -> Option<PathBuf> {
    crate::platform::find_steam_dir()
}

/// The full path of `config\loginusers.vdf`.
pub fn loginusers_vdf_path() -> Option<PathBuf> {
    steam_dir().map(|dir| dir.join("config").join("loginusers.vdf"))
}

/// Reads all Steam accounts from `config\loginusers.vdf`.
///
/// Returns an empty list if the file cannot be found or parsed — the program
/// then simply shows the accounts the user added by hand.
pub fn load_steam_accounts() -> Vec<Account> {
    let Some(path) = loginusers_vdf_path() else {
        crate::logging::warn("Steam installation not found — no Steam accounts loaded");
        return Vec::new();
    };
    if !path.exists() {
        crate::logging::warn(format!(
            "{} does not exist — no Steam accounts loaded",
            path.display()
        ));
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        crate::logging::warn(format!("could not read {}", path.display()));
        return Vec::new();
    };

    let accounts = parse_loginusers(&text);
    crate::logging::info(format!(
        "loaded {} Steam accounts from {}",
        accounts.len(),
        path.display()
    ));
    accounts
}

/// Parses the content of a `loginusers.vdf` file.
///
/// The key of a user entry is the account's SteamID64; together with the
/// login and the persona name it makes up the account.
pub fn parse_loginusers(text: &str) -> Vec<Account> {
    let Ok(vdf) = steam_vdf_parser::parse_text(text) else {
        crate::logging::warn("could not parse loginusers.vdf");
        return Vec::new();
    };

    // The file starts with `"users" { … }`, so the root object *is* the user
    // list. Some tools write an extra level, so both are handled.
    let Some(users) = vdf.get_obj(&["users"]).or_else(|| vdf.as_obj()) else {
        return Vec::new();
    };

    let mut accounts: Vec<Account> = Vec::new();
    for (steamid, value) in users.iter() {
        let Some(entry) = value.as_obj() else {
            continue;
        };
        let Some(login) = entry.get("AccountName").and_then(|v| v.as_str()) else {
            continue;
        };
        let login = login.trim().to_string();
        if login.is_empty() {
            continue;
        }
        // The persona name is the "tag" of the account; it may be missing or
        // empty, in which case the login is used as the username.
        let username = entry
            .get("PersonaName")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| login.clone());

        // The key of the entry is the SteamID64 (a broken key is not an ID).
        accounts.push(Account {
            login,
            username,
            steamid64: steamid.parse::<u64>().ok(),
        });
    }
    accounts
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#""users"
{
	"76561198887190131"
	{
		"AccountName"		"hues0nh0xdk"
		"PersonaName"		"h34p"
		"RememberPassword"		"1"
		"WantsOfflineMode"		"0"
		"SkipOfflineModeWarning"		"0"
		"AutoLogin"		"1"
		"timestamp"		"1798001881"
	}
}
"#;

    /// The accounts of `loginusers.vdf` must be read with the login as
    /// `AccountName` and the tag as `PersonaName`.
    #[test]
    fn reads_accounts_from_loginusers_vdf() {
        let accounts = parse_loginusers(SAMPLE);
        assert_eq!(accounts.len(), 1, "one account expected: {accounts:?}");
        assert_eq!(accounts[0].login, "hues0nh0xdk");
        assert_eq!(accounts[0].username, "h34p");
        // The key of the entry is the SteamID64.
        assert_eq!(accounts[0].steamid64, Some(76561198887190131));
        assert_eq!(accounts[0].steamid32(), Some(926924403));
    }

    /// A key that is no number is no SteamID — the account is still listed
    /// (its login and name are fine), it just has no ID to show.
    #[test]
    fn a_broken_key_yields_no_steam_id() {
        let text = r#""users"
{
	"not-a-number"
	{
		"AccountName"		"someguy"
		"PersonaName"		"Some Guy"
	}
}
"#;
        let accounts = parse_loginusers(text);
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].login, "someguy");
        assert_eq!(accounts[0].steamid64, None);
        assert_eq!(accounts[0].steamid32(), None);
    }

    /// A missing persona name must fall back to the login.
    #[test]
    fn missing_persona_name_falls_back_to_the_login() {
        let text = r#""users"
{
	"76561198000000000"
	{
		"AccountName"		"someguy"
		"AutoLogin"		"1"
	}
}
"#;
        let accounts = parse_loginusers(text);
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].login, "someguy");
        assert_eq!(accounts[0].username, "someguy");
    }

    /// Several accounts must be read in the order of the file.
    #[test]
    fn reads_all_users_of_the_file() {
        let text = r#""users"
{
	"1"
	{
		"AccountName"		"first"
		"PersonaName"		"one"
	}
	"2"
	{
		"AccountName"		"second"
		"PersonaName"		"two"
	}
}
"#;
        let accounts = parse_loginusers(text);
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[0].login, "first");
        assert_eq!(accounts[1].login, "second");
    }

    /// Broken content must not crash, it just yields no accounts.
    #[test]
    fn broken_content_yields_no_accounts() {
        assert!(parse_loginusers("this is not a vdf file").is_empty());
        assert!(parse_loginusers("").is_empty());
    }
}
