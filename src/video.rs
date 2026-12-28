//! The low CS2 video settings — hardcoded, no file is shipped.
//!
//! CS2 keeps the video settings of every account in
//! `Steam\userdata\<account id>\730\local\cfg\cs2_video.txt` (KeyValues
//! format, the account id being the *SteamID32*). [`LOW_VIDEO_CFG`] is that
//! file with everything turned down — 640×480, windowed, every quality option
//! at its minimum — compiled into the exe: the release is the exe alone,
//! there is no template file that could get lost.
//!
//! [`apply_low_video_settings`] writes it into the user data folder of an
//! account and creates the whole path when it does not exist yet.
//!
//! A CS2 that is running writes its settings back when it quits, so the new
//! settings take effect the next time the game starts.

use std::path::{Path, PathBuf};

/// The App ID of CS2 — the folder of its data inside `userdata`.
pub const CS2_APP_ID: u32 = 730;

/// The content of `cs2_video.txt` with the lowest video settings.
///
/// Every quality option is at its minimum (`"0"`); the resolution is
/// 640×480 in a bordered window. `VendorID`/`DeviceID` are what CS2 found on
/// the machine the settings were taken from — CS2 detects the device again
/// when it starts.
pub const LOW_VIDEO_CFG: &str = concat!(
    "\"video.cfg\"\n",
    "{\n",
    "\t\"Version\"\t\t\"16\"\n",
    "\t\"VendorID\"\t\t\"4318\"\n",
    "\t\"DeviceID\"\t\t\"7687\"\n",
    "\t\"setting.cpu_level\"\t\t\"0\"\n",
    "\t\"setting.gpu_mem_level\"\t\t\"0\"\n",
    "\t\"setting.gpu_level\"\t\t\"0\"\n",
    "\t\"setting.knowndevice\"\t\t\"1\"\n",
    "\t\"setting.defaultres\"\t\t\"640\"\n",
    "\t\"setting.defaultresheight\"\t\t\"480\"\n",
    "\t\"setting.refreshrate_numerator\"\t\t\"0\"\n",
    "\t\"setting.refreshrate_denominator\"\t\t\"0\"\n",
    "\t\"setting.fullscreen\"\t\t\"0\"\n",
    "\t\"setting.coop_fullscreen\"\t\t\"0\"\n",
    "\t\"setting.nowindowborder\"\t\t\"0\"\n",
    "\t\"setting.mat_vsync\"\t\t\"0\"\n",
    "\t\"setting.fullscreen_min_on_focus_loss\"\t\t\"0\"\n",
    "\t\"setting.high_dpi\"\t\t\"0\"\n",
    "\t\"Autoconfig\"\t\t\"2\"\n",
    "\t\"setting.shaderquality\"\t\t\"0\"\n",
    "\t\"setting.r_texturefilteringquality\"\t\t\"0\"\n",
    "\t\"setting.msaa_samples\"\t\t\"0\"\n",
    "\t\"setting.r_csgo_cmaa_enable\"\t\t\"0\"\n",
    "\t\"setting.videocfg_shadow_quality\"\t\t\"0\"\n",
    "\t\"setting.videocfg_dynamic_shadows\"\t\t\"0\"\n",
    "\t\"setting.videocfg_texture_detail\"\t\t\"0\"\n",
    "\t\"setting.videocfg_particle_detail\"\t\t\"0\"\n",
    "\t\"setting.videocfg_ao_detail\"\t\t\"0\"\n",
    "\t\"setting.videocfg_hdr_detail\"\t\t\"0\"\n",
    "\t\"setting.videocfg_fsr_detail\"\t\t\"4\"\n",
    "\t\"setting.monitor_index\"\t\t\"0\"\n",
    "\t\"setting.r_low_latency\"\t\t\"0\"\n",
    "\t\"setting.aspectratiomode\"\t\t\"0\"\n",
    "}"
);

/// `Steam\userdata\<account id>` — the user data folder of an account.
pub fn user_data_dir(steam_dir: &Path, account_id: u32) -> PathBuf {
    steam_dir.join("userdata").join(account_id.to_string())
}

/// `Steam\userdata\<account id>\730\local\cfg\cs2_video.txt` — the video
/// settings CS2 keeps for an account.
pub fn cs2_video_path(steam_dir: &Path, account_id: u32) -> PathBuf {
    user_data_dir(steam_dir, account_id)
        .join(CS2_APP_ID.to_string())
        .join("local")
        .join("cfg")
        .join("cs2_video.txt")
}

/// Writes the low video settings ([`LOW_VIDEO_CFG`]) for an account.
///
/// The folder is checked first: when `730\local\cfg` (or any part of the
/// path above it) does not exist, the full path is created.
///
/// Settings that are already there are kept once, as `cs2_video.txt.bak`
/// (a backup of an earlier run is the untouched original and is not
/// overwritten).
///
/// Returns the path of the written file.
pub fn apply_low_video_settings(steam_dir: &Path, account_id: u32) -> Result<PathBuf, String> {
    let path = cs2_video_path(steam_dir, account_id);

    // Does the folder exist? If not, create the full path.
    let folder = path
        .parent()
        .ok_or_else(|| format!("{} has no parent folder", path.display()))?;
    if !folder.is_dir() {
        std::fs::create_dir_all(folder)
            .map_err(|e| format!("could not create {}: {e}", folder.display()))?;
        crate::logging::info(format!("user data folder created: {}", folder.display()));
    }

    // Keep the settings that are there — once.
    let backup = path.with_extension("txt.bak");
    if path.exists() && !backup.exists() {
        let _ = std::fs::copy(&path, &backup);
    }

    std::fs::write(&path, LOW_VIDEO_CFG)
        .map_err(|e| format!("could not write {}: {e}", path.display()))?;
    crate::logging::info(format!(
        "low video settings written to {} (backup kept: {})",
        path.display(),
        backup.exists()
    ));
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The account's user data folder is named after its account id, and the
    /// video settings are CS2's (`730`) local cfg.
    #[test]
    fn the_settings_live_in_the_cs2_local_cfg_of_the_account() {
        let steam = Path::new(r"C:\Program Files (x86)\Steam");
        assert_eq!(
            user_data_dir(steam, 926820887),
            steam.join("userdata").join("926820887")
        );
        assert_eq!(
            cs2_video_path(steam, 926820887),
            steam
                .join("userdata")
                .join("926820887")
                .join("730")
                .join("local")
                .join("cfg")
                .join("cs2_video.txt")
        );
    }

    /// The hardcoded settings must be a valid KeyValues file — and really
    /// low: the smallest resolution and every quality option switched off.
    #[test]
    fn the_low_settings_are_valid_and_low() {
        let root = crate::vdf::parse(LOW_VIDEO_CFG).expect("the settings must parse as KeyValues");

        assert_eq!(
            crate::vdf::get_value(&root, &["video.cfg", "setting.defaultres"]),
            Some("640".to_string())
        );
        assert_eq!(
            crate::vdf::get_value(&root, &["video.cfg", "setting.defaultresheight"]),
            Some("480".to_string())
        );
        for key in [
            "setting.cpu_level",
            "setting.gpu_mem_level",
            "setting.gpu_level",
            "setting.fullscreen",
            "setting.coop_fullscreen",
            "setting.nowindowborder",
            "setting.mat_vsync",
            "setting.shaderquality",
            "setting.r_texturefilteringquality",
            "setting.msaa_samples",
            "setting.r_csgo_cmaa_enable",
            "setting.videocfg_shadow_quality",
            "setting.videocfg_dynamic_shadows",
            "setting.videocfg_texture_detail",
            "setting.videocfg_particle_detail",
            "setting.videocfg_ao_detail",
            "setting.videocfg_hdr_detail",
            "setting.r_low_latency",
        ] {
            assert_eq!(
                crate::vdf::get_value(&root, &["video.cfg", key]),
                Some("0".to_string()),
                "{key} must be at its minimum"
            );
        }
    }

    /// An empty Steam folder: the whole path down to `730\local\cfg` is
    /// created and the file gets the hardcoded settings.
    #[test]
    fn applying_creates_the_full_path_and_writes_the_file() {
        let steam = std::env::temp_dir().join(format!(
            "accounts_starter_video_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&steam);
        std::fs::create_dir_all(&steam).expect("the test folder must be created");

        let written = apply_low_video_settings(&steam, 1234).expect("the settings must be written");

        assert_eq!(written, cs2_video_path(&steam, 1234));
        assert!(written.is_file(), "the settings file must exist");
        assert_eq!(
            std::fs::read_to_string(&written).unwrap(),
            LOW_VIDEO_CFG,
            "the file must hold the hardcoded settings"
        );
        assert!(
            user_data_dir(&steam, 1234)
                .join("730")
                .join("local")
                .join("cfg")
                .is_dir(),
            "the folder path must have been created"
        );

        let _ = std::fs::remove_dir_all(&steam);
    }

    /// Settings that are already there are kept once (`.bak`); a second run
    /// does not replace that backup.
    #[test]
    fn existing_settings_are_kept_once() {
        let steam = std::env::temp_dir().join(format!(
            "accounts_starter_video_backup_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&steam);
        std::fs::create_dir_all(&steam).expect("the test folder must be created");

        let path = cs2_video_path(&steam, 1234);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "the user's own settings").unwrap();

        apply_low_video_settings(&steam, 1234).expect("the settings must be written");
        let backup = path.with_extension("txt.bak");
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "the user's own settings",
            "the original settings must be kept"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), LOW_VIDEO_CFG);

        // CS2 rewrote the file in the meantime — the original backup stays.
        std::fs::write(&path, "rewritten by the game").unwrap();
        apply_low_video_settings(&steam, 1234).expect("the settings must be written");
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "the user's own settings",
            "the backup must not be overwritten"
        );

        let _ = std::fs::remove_dir_all(&steam);
    }
}
