//! The low CS2 video settings — hardcoded, no file is shipped.
//!
//! CS2 keeps the video settings of every account in
//! `Steam\userdata\<account id>\730\local\cfg\cs2_video.txt` (KeyValues
//! format, the account id being the *SteamID32*).
//!
//! The template is the current CS2 `video.cfg` (`Version` `17`), with a 640×480
//! bordered window and low quality options, compiled into the exe — the release
//! is the exe alone, there is no template file that could get lost.
//!
//! CS2 only keeps these settings when `VendorID` and `DeviceID` match the GPU
//! it actually renders on (written as **decimal** numbers: `0x10DE` → `4318`,
//! `0x1E07` → `7687`). With wrong IDs CS2 runs auto-configuration and resets
//! everything. So [`apply_low_video_settings`] asks [`crate::gpu::find_primary_gpu`]
//! for the physical graphics card driving the system (skipping integrated
//! graphics, virtual monitors and software adapters) and substitutes its IDs
//! into `%VENDOR_ID%` / `%DEVICE_ID%`. If no suitable GPU can be found, the
//! function fails **without** touching the account's `cs2_video.txt`.
//!
//! A CS2 that is running writes its settings back when it quits, so the new
//! settings take effect the next time the game starts.

use std::path::{Path, PathBuf};

/// The App ID of CS2 — the folder of its data inside `userdata`.
pub const CS2_APP_ID: u32 = 730;

/// The current CS2 `cs2_video.txt` (`Version` `17`) layout, matching CS2's own
/// CRLF line endings and trailing newline. `%VENDOR_ID%` and `%DEVICE_ID%` are
/// replaced with the decimal IDs of the detected GPU.
pub const LOW_VIDEO_TEMPLATE: &str = concat!(
    "\"video.cfg\"\r\n",
    "{\r\n",
    "\t\"Version\"\t\t\"17\"\r\n",
    "\t\"VendorID\"\t\t\"%VENDOR_ID%\"\r\n",
    "\t\"DeviceID\"\t\t\"%DEVICE_ID%\"\r\n",
    "\t\"setting.cpu_level\"\t\t\"1\"\r\n",
    "\t\"setting.gpu_mem_level\"\t\t\"1\"\r\n",
    "\t\"setting.gpu_level\"\t\t\"1\"\r\n",
    "\t\"setting.knowndevice\"\t\t\"0\"\r\n",
    "\t\"setting.defaultres\"\t\t\"640\"\r\n",
    "\t\"setting.defaultresheight\"\t\t\"480\"\r\n",
    "\t\"setting.refreshrate_numerator\"\t\t\"0\"\r\n",
    "\t\"setting.refreshrate_denominator\"\t\t\"0\"\r\n",
    "\t\"setting.fullscreen\"\t\t\"0\"\r\n",
    "\t\"setting.coop_fullscreen\"\t\t\"0\"\r\n",
    "\t\"setting.nowindowborder\"\t\t\"0\"\r\n",
    "\t\"setting.mat_vsync\"\t\t\"0\"\r\n",
    "\t\"setting.fullscreen_min_on_focus_loss\"\t\t\"0\"\r\n",
    "\t\"setting.high_dpi\"\t\t\"0\"\r\n",
    "\t\"Autoconfig\"\t\t\"2\"\r\n",
    "\t\"setting.shaderquality\"\t\t\"0\"\r\n",
    "\t\"setting.r_texturefilteringquality\"\t\t\"0\"\r\n",
    "\t\"setting.msaa_samples\"\t\t\"0\"\r\n",
    "\t\"setting.r_csgo_cmaa_enable\"\t\t\"0\"\r\n",
    "\t\"setting.videocfg_shadow_quality\"\t\t\"0\"\r\n",
    "\t\"setting.videocfg_dynamic_shadows\"\t\t\"0\"\r\n",
    "\t\"setting.videocfg_texture_detail\"\t\t\"0\"\r\n",
    "\t\"setting.videocfg_particle_detail\"\t\t\"0\"\r\n",
    "\t\"setting.videocfg_ao_detail\"\t\t\"0\"\r\n",
    "\t\"setting.videocfg_parallax_detail\"\t\t\"0\"\r\n",
    "\t\"setting.videocfg_hdr_detail\"\t\t\"3\"\r\n",
    "\t\"setting.videocfg_fsr_detail\"\t\t\"4\"\r\n",
    "\t\"setting.monitor_index\"\t\t\"0\"\r\n",
    "\t\"setting.r_low_latency\"\t\t\"0\"\r\n",
    "\t\"setting.aspectratiomode\"\t\t\"0\"\r\n",
    "}\r\n"
);

/// Renders `cs2_video.txt` for a specific GPU's decimal `VendorID`/`DeviceID`.
pub fn low_video_cfg(vendor_id: u32, device_id: u32) -> String {
    LOW_VIDEO_TEMPLATE
        .replace("%VENDOR_ID%", &vendor_id.to_string())
        .replace("%DEVICE_ID%", &device_id.to_string())
}

/// Result of applying the low video settings.
pub struct AppliedVideo {
    pub path: PathBuf,
    pub gpu_name: String,
    pub vendor_id: u32,
    pub device_id: u32,
}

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

/// Writes the low video settings for an account using the IDs of the machine's
/// active graphics card (see [`crate::gpu::find_primary_gpu`]).
///
/// The folder is checked first: when `730\local\cfg` (or any part of the
/// path above it) does not exist, the full path is created.
///
/// Settings that are already there are kept once, as `cs2_video.txt.bak`
/// (a backup of an earlier run is the untouched original and is not
/// overwritten). When GPU detection fails, nothing on disk is changed.
///
/// Returns the written path and the GPU info that was written into it.
pub fn apply_low_video_settings(steam_dir: &Path, account_id: u32) -> Result<AppliedVideo, String> {
    // Detect first — never overwrite settings with mismatched GPU IDs.
    let gpu = crate::gpu::find_primary_gpu()?;
    let content = low_video_cfg(gpu.vendor_id, gpu.device_id);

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

    std::fs::write(&path, content)
        .map_err(|e| format!("could not write {}: {e}", path.display()))?;
    crate::logging::info(format!(
        "low video settings written to {} (GPU {}, VendorID {} / DeviceID {}, backup kept: {})",
        path.display(),
        gpu.name,
        gpu.vendor_id,
        gpu.device_id,
        backup.exists()
    ));
    Ok(AppliedVideo {
        path,
        gpu_name: gpu.name,
        vendor_id: gpu.vendor_id,
        device_id: gpu.device_id,
    })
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

    /// The rendered settings must be valid KeyValues in the Version 17 format
    /// with the exact IDs substituted and low quality options.
    #[test]
    fn low_settings_are_valid_keyvalues_with_version_17_and_gpu_ids() {
        let cfg = low_video_cfg(4318, 7687);
        assert!(!cfg.contains('%'), "all placeholders must be replaced");

        let root = crate::vdf::parse(&cfg).expect("the settings must parse as KeyValues");
        assert_eq!(
            crate::vdf::get_value(&root, &["video.cfg", "Version"]),
            Some("17".to_string())
        );
        assert_eq!(
            crate::vdf::get_value(&root, &["video.cfg", "VendorID"]),
            Some("4318".to_string())
        );
        assert_eq!(
            crate::vdf::get_value(&root, &["video.cfg", "DeviceID"]),
            Some("7687".to_string())
        );
        assert_eq!(
            crate::vdf::get_value(&root, &["video.cfg", "setting.defaultres"]),
            Some("640".to_string())
        );
        assert_eq!(
            crate::vdf::get_value(&root, &["video.cfg", "setting.defaultresheight"]),
            Some("480".to_string())
        );
        for (key, expected) in [
            ("setting.cpu_level", "1"),
            ("setting.gpu_mem_level", "1"),
            ("setting.gpu_level", "1"),
            ("setting.knowndevice", "0"),
            ("setting.fullscreen", "0"),
            ("setting.coop_fullscreen", "0"),
            ("setting.nowindowborder", "0"),
            ("setting.mat_vsync", "0"),
            ("setting.shaderquality", "0"),
            ("setting.r_texturefilteringquality", "0"),
            ("setting.msaa_samples", "0"),
            ("setting.r_csgo_cmaa_enable", "0"),
            ("setting.videocfg_shadow_quality", "0"),
            ("setting.videocfg_dynamic_shadows", "0"),
            ("setting.videocfg_texture_detail", "0"),
            ("setting.videocfg_particle_detail", "0"),
            ("setting.videocfg_ao_detail", "0"),
            ("setting.videocfg_parallax_detail", "0"),
            ("setting.videocfg_hdr_detail", "3"),
            ("setting.videocfg_fsr_detail", "4"),
            ("setting.r_low_latency", "0"),
            ("setting.aspectratiomode", "0"),
        ] {
            assert_eq!(
                crate::vdf::get_value(&root, &["video.cfg", key]),
                Some(expected.to_string()),
                "{key} must be {expected}"
            );
        }
    }

    /// With the NVIDIA IDs of this PC the output is byte-for-byte identical to
    /// CS2's own `cs2_video.txt` reference file when present on this machine.
    #[test]
    fn matches_cs2_own_reference_file_byte_for_byte() {
        let cfg = low_video_cfg(4318, 7687);
        assert_eq!(cfg.as_bytes().len(), 1104);
        let reference = Path::new(r"C:\program files (x86)\steam\userdata\794268217\730\local\cfg\cs2_video.txt");
        if let Ok(reference_bytes) = std::fs::read(reference) {
            assert_eq!(
                cfg.as_bytes(),
                reference_bytes.as_slice(),
                "template must match CS2's own file byte for byte"
            );
        }
    }

    /// An empty Steam folder: the whole path down to `730\local\cfg` is
    /// created and the file gets the settings with this machine's GPU IDs.
    #[test]
    fn applying_creates_the_full_path_and_writes_the_file() {
        let steam = std::env::temp_dir().join(format!(
            "accounts_starter_video_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&steam);
        std::fs::create_dir_all(&steam).expect("the test folder must be created");

        let applied = apply_low_video_settings(&steam, 1234).expect("the settings must be written");

        assert_eq!(applied.path, cs2_video_path(&steam, 1234));
        assert!(applied.path.is_file(), "the settings file must exist");
        let expected = low_video_cfg(applied.vendor_id, applied.device_id);
        assert_eq!(
            std::fs::read_to_string(&applied.path).unwrap(),
            expected,
            "the file must hold the rendered settings"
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

        let applied = apply_low_video_settings(&steam, 1234).expect("the settings must be written");
        let expected = low_video_cfg(applied.vendor_id, applied.device_id);
        let backup = path.with_extension("txt.bak");
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "the user's own settings",
            "the original settings must be kept"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);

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
