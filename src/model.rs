//! Account model.
//!
//! An account is a Steam login together with its display username — the
//! accounts are read from Steam's `config\loginusers.vdf` (there is no
//! hand-added list any more).

/// The account id — the *SteamID32* — is the low 32 bits of the SteamID64.
///
/// For an individual account of the public universe the SteamID64 is
/// `76561197960265728` (`0x01100001_00000000`) plus that account id, e.g.
/// `76561198887190131` → `926924403`. Steam names the per-account folders
/// with it: `Steam\userdata\<account id>\730\local\cfg`.
#[derive(Debug, Clone)]
pub struct Account {
    pub login: String,
    pub username: String,
    /// The SteamID64 of the account — the key of its entry in
    /// `loginusers.vdf`. `None` when that key is not a number (a broken file).
    pub steamid64: Option<u64>,
}

impl Account {
    /// The account id (*SteamID32*) — the name of the account's folder in
    /// `Steam\userdata`.
    pub fn steamid32(&self) -> Option<u32> {
        self.steamid64.map(|id| (id & 0xFFFF_FFFF) as u32)
    }

    /// The CS2 friend code of the account (see `friend_code.rs`), e.g.
    /// `SUCVS-FADA`.
    pub fn friend_code(&self) -> Option<String> {
        self.steamid64.and_then(crate::friend_code::cs2_friend_code)
    }
}

/// Name of the Windows user that is used to run the given Steam login.
/// Same scheme as the old C# version: "b_" + login (lower case).
pub fn account_user_name(login: &str) -> String {
    format!("b_{}", login.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(steamid64: u64) -> Account {
        Account {
            login: "login".to_string(),
            username: "user".to_string(),
            steamid64: Some(steamid64),
        }
    }

    /// The account id is the SteamID64 minus the base of the public universe —
    /// the numbers are the real ones of this machine (`76561198887190131`
    /// has its CS2 data in `userdata\926924403`).
    #[test]
    fn steamid32_is_the_low_32_bits_of_steamid64() {
        assert_eq!(account(76561198887190131).steamid32(), Some(926924403));
        assert_eq!(account(76561199060152491).steamid32(), Some(1099886763));
        assert_eq!(
            account(76561197960265728 + 7).steamid32(),
            Some(7),
            "a plain public ID"
        );
    }

    /// A broken key in `loginusers.vdf` yields no IDs — the card then shows
    /// them as unavailable instead of inventing a number.
    #[test]
    fn without_a_steamid_there_is_no_account_id() {
        let broken = Account {
            login: "login".to_string(),
            username: "user".to_string(),
            steamid64: None,
        };
        assert_eq!(broken.steamid32(), None);
    }
}
