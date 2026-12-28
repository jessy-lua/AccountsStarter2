//! The CS2 friend code of an account.
//!
//! Counter-Strike 2 names an account by a code like `SUCVS-FADA` — the
//! friend code of the game, what its `Add friend` dialog takes. It is the
//! account id (the *SteamID32*) mixed with a hash of itself, written in an
//! alphabet of 32 signs.
//!
//! This is the calculation of Steam Account Manager
//! (`core/cs2/friend_code.cpp`), carried over step by step — the odd shifts
//! included, because that is what the game does.

use crate::md5;

/// The signs of the code: no vowels, no `0`, `1`, `I`, `O`.
const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// The CS2 friend code of the account with the SteamID64 `steamid64`, e.g.
/// `76561197960287930` → `SUCVS-FADA`. `None` for `0` — there is no such
/// account.
pub fn cs2_friend_code(steamid64: u64) -> Option<String> {
    if steamid64 == 0 {
        return None;
    }

    // The account id, tagged with "CSGO", hashed: the first four bytes of
    // the MD5 are a number.
    let account_id = steamid64 & 0xFFFF_FFFF;
    let tagged = account_id | 0x4353_474F_0000_0000; // "CSGO"
    let digest = md5::digest(&tagged.to_le_bytes());
    let hash = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);

    // The eight nibbles of the account id go through a 64-bit register,
    // each together with one bit of the hash.
    let mut id = steamid64;
    let mut r: u64 = 0;
    for i in 0..8 {
        let id_nibble = id & 0xF;
        id >>= 4;
        let hash_bit = (u64::from(hash) >> i) & 1;
        let a = (r << 4) | id_nibble;
        r = ((r >> 28) << 32) | a;
        r = ((r >> 31) << 32) | ((a << 1) | hash_bit);
    }

    // Read back the other way round, in groups of five bits, as
    // `XXXX-XXXXX-XXXX`.
    let mut v = r.swap_bytes();
    let mut code = String::with_capacity(15);
    for i in 0..13 {
        if i == 4 || i == 9 {
            code.push('-');
        }
        code.push(ALPHABET[(v & 0x1F) as usize] as char);
        v >>= 5;
    }
    // A code that starts with four `A` loses them.
    if code.starts_with("AAAA") {
        code.drain(..5);
    }
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example of Steam Account Manager.
    #[test]
    fn the_example_of_sam_is_met() {
        assert_eq!(
            cs2_friend_code(76561197960287930).as_deref(),
            Some("SUCVS-FADA")
        );
    }

    /// The codes of accounts — and a code depends on the account id only.
    #[test]
    fn the_code_follows_the_account_id() {
        for (steamid64, code) in [
            (76561198887190131_u64, "S7NZR-MGNQ"),
            (76561199060152491, "S4GJQ-HTUE"),
            (76561198754533945, "SNQTH-3MJN"),
        ] {
            assert_eq!(cs2_friend_code(steamid64).as_deref(), Some(code));
            assert_eq!(
                cs2_friend_code(steamid64 & 0xFFFF_FFFF).as_deref(),
                Some(code),
                "the account id alone"
            );
            assert_eq!(
                cs2_friend_code(steamid64 | 0x0110_0001_0000_0000).as_deref(),
                Some(code),
                "the high bits do not count"
            );
        }
    }

    /// Every sign of a code is from the alphabet, in the shape
    /// `XXXX-XXXXX-XXXX` — or `XXXXX-XXXX` when it began with `AAAA-`;
    /// only the account id `0` has no code.
    #[test]
    fn the_code_is_written_in_the_alphabet() {
        assert!(cs2_friend_code(0).is_none());
        for steamid64 in [1_u64, 76561197960287930, 0xFFFF_FFFF, u64::MAX] {
            let code = cs2_friend_code(steamid64).expect("an account has a code");
            let dashes: Vec<usize> = code
                .bytes()
                .enumerate()
                .filter(|(_, sign)| *sign == b'-')
                .map(|(at, _)| at)
                .collect();
            assert!(
                matches!(code.len(), 10 | 15) && matches!(dashes.as_slice(), [5] | [4, 10]),
                "the shape of {code}"
            );
            assert!(
                code.bytes()
                    .all(|sign| sign == b'-' || ALPHABET.contains(&sign)),
                "the signs of {code}"
            );
        }
    }
}
