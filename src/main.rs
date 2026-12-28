#![windows_subsystem = "windows"]
// The program runs without a console window by default and writes no log:
// `-console` shows a console (the log then goes to the console only), `-log`
// opens `accounts_starter.log` next to the executable (the log then goes to
// the file only). Without either argument nothing is logged anywhere.

mod acl;
mod avatar;
mod cs2ch;
mod friend_code;
mod gpu;
mod hive;
mod http;
mod icons;
mod logging;
mod login;
mod md5;
mod model;
mod platform;
mod procs;
mod steam_cfg;
mod steam_vdf;
mod ui;
mod vdf;
mod video;

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;

use windows::core::PCWSTR;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// Is the process running with an elevated (administrator) token?
fn is_elevated() -> bool {
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token = windows::Win32::Foundation::HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut c_void),
            size,
            &mut size,
        )
        .is_ok()
    };
    let _ = unsafe { windows::Win32::Foundation::CloseHandle(token) };
    ok && elevation.TokenIsElevated != 0
}

/// Restarts the program with administrator rights (UAC prompt).
///
/// Administrator rights are required because
/// * the per-account Windows users have to be created,
/// * their registry hives have to be written, and
/// * the `csgo_singleton_mutex` of a CS2 instance that runs as *another*
///   user can only be closed with `SeDebugPrivilege`.
///
/// Returns `true` if the elevated instance was started.
fn elevate_and_restart() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_wide: Vec<u16> = exe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let arguments = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let arguments_wide: Vec<u16> = arguments.encode_utf16().chain(std::iter::once(0)).collect();

    let runas: Vec<u16> = "runas".encode_utf16().chain(std::iter::once(0)).collect();
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR::from_raw(runas.as_ptr()),
            PCWSTR::from_raw(exe_wide.as_ptr()),
            PCWSTR::from_raw(arguments_wide.as_ptr()),
            None,
            SW_SHOWNORMAL,
        )
    };
    // ShellExecute returns a value > 32 on success.
    (result.0 as isize) > 32
}

/// Loads the window/taskbar icon from the embedded `app_icon.ico`.
///
/// eframe wants raw RGBA (`IconData`). The largest BMP frame of the .ico
/// (48×48, 32 bpp BGRA, stored bottom-up) is decoded to top-down RGBA here;
/// the 256×256 frame is skipped because it is PNG-encoded.
fn load_window_icon() -> Option<egui::IconData> {
    const ICO: &[u8] = include_bytes!("../app_icon.ico");
    if ICO.len() < 6 {
        return None;
    }
    let count = u16::from_le_bytes([ICO[4], ICO[5]]) as usize;
    // Find the largest BMP frame (width != 0; a width of 0 means 256 and is
    // the PNG-encoded frame).
    let mut best: Option<(u32, usize)> = None; // (width, image offset)
    for i in 0..count {
        let e = 6 + i * 16;
        if e + 16 > ICO.len() {
            break;
        }
        let w = ICO[e] as u32;
        if w == 0 {
            continue;
        }
        let off = u32::from_le_bytes([ICO[e + 12], ICO[e + 13], ICO[e + 14], ICO[e + 15]]) as usize;
        if off + 4 > ICO.len() {
            continue;
        }
        // A BMP frame starts with its BITMAPINFOHEADER; a PNG frame starts
        // with the PNG signature (0x89 'P') — skip those.
        if ICO[off] == 0x89 && ICO[off + 1] == b'P' {
            continue;
        }
        if best.is_none_or(|(bw, _)| w > bw) {
            best = Some((w, off));
        }
    }
    let (w, off) = best?;
    let header = u32::from_le_bytes([ICO[off], ICO[off + 1], ICO[off + 2], ICO[off + 3]]) as usize;
    let px = off + header;
    let n = (w * w * 4) as usize;
    if px + n > ICO.len() {
        return None;
    }
    // The XOR plane is BGRA and bottom-up; eframe wants RGBA and top-down.
    let w = w as usize;
    let mut rgba = vec![0u8; n];
    for row in 0..w {
        let src = (w - 1 - row) * w; // bottom-up
        for col in 0..w {
            let si = px + (src + col) * 4;
            let di = (row * w + col) * 4;
            rgba[di] = ICO[si + 2]; // R
            rgba[di + 1] = ICO[si + 1]; // G
            rgba[di + 2] = ICO[si]; // B
            rgba[di + 3] = ICO[si + 3]; // A
        }
    }
    Some(egui::IconData {
        rgba,
        width: w as u32,
        height: w as u32,
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("");

    // The product starts these two helper modes itself (as the account's own
    // Windows user, via CreateProcessWithLogonW) during the launch flow — they
    // are an implementation detail, *not* a user-facing argument. They never
    // open a console window; their result travels in the status file.
    let helper_mode = mode == "--protect" || mode == "--harvest";

    // Two independent user-facing arguments:
    //   `-console` — a console window; the log then goes to the console only.
    //   `-log`     — the log file `accounts_starter.log` next to the exe.
    // Without either there is no logging at all (windows subsystem: nothing
    // is shown or written by default).
    let want_console = args.iter().skip(1).any(|arg| arg == "-console");
    let want_log_file = args.iter().skip(1).any(|arg| arg == "-log");
    if helper_mode {
        logging::attach_parent_console();
    } else if want_console {
        logging::init_console();
    }
    if want_log_file {
        logging::init_log_file();
    }
    // A panic goes into the log — there is no console to show it.
    logging::install_panic_hook();
    // Debug logging can be switched on with ACCOUNTS_STARTER_DEBUG=1.
    logging::set_debug(std::env::var("ACCOUNTS_STARTER_DEBUG").is_ok());
    logging::info("AccountsStarter started");

    // Helper mode: `accounts_starter.exe --protect <login> <file>` protects a
    // login token *in the context of the current Windows user* and writes it
    // into that user's `local.vdf`.
    //
    // This has to happen in the account's own session: the DPAPI master key
    // of the user is only available there — a token that was protected in
    // another session cannot be read by the Steam client.
    if args.len() >= 4 && mode == "--protect" {
        let login = &args[2];
        let file = &args[3];
        // The result is written into a file (the output of the process cannot
        // be captured reliably).
        let status_file = args.get(4).cloned().unwrap_or_default();
        let status: String;
        let Ok(token) = std::fs::read(file) else {
            status = format!("could not read {file}");
            eprintln!("{status}");
            if !status_file.is_empty() {
                let _ = std::fs::write(&status_file, &status);
            }
            return;
        };
        let user_name = model::account_user_name(login);
        let Some(profile) = hive::profile_dir(&user_name) else {
            status = format!("no profile for {user_name}");
            eprintln!("{status}");
            if !status_file.is_empty() {
                let _ = std::fs::write(&status_file, &status);
            }
            return;
        };
        let path = login::local_vdf_path(&profile);
        let blob = match login::protect(&token, &login::entropy(login)) {
            Some(blob) => blob,
            None => {
                status = "could not protect the token".to_string();
                eprintln!("{status}");
                if !status_file.is_empty() {
                    let _ = std::fs::write(&status_file, &status);
                }
                return;
            }
        };
        let mut entries = login::read_connect_cache(&path);
        entries.insert(login::connect_cache_key(login), login::bytes_to_hex(&blob));
        status = match login::write_connect_cache(&path, &entries) {
            Ok(()) => format!("OK ({} entries)", entries.len()),
            Err(e) => format!("FAILED — {e}"),
        };
        println!("protected: {status}");
        if !status_file.is_empty() {
            let _ = std::fs::write(&status_file, &status);
        }
        return;
    }

    // Helper mode: `accounts_starter.exe --harvest <login> [status-file]`
    // harvests the rotated token after sign-in. Run *as* `b_<login>` (the
    // launch does that via CreateProcessWithLogonW): it decrypts the
    // ConnectCache entry of that user and overwrites the plain-token `.bin`
    // with the fresh token, so the next launch starts from it. The result
    // (with the harvested `iat`) goes to stdout and the optional status file.
    if args.len() >= 3 && mode == "--harvest" {
        let login = &args[2];
        let status_file = args.get(3).cloned().unwrap_or_default();
        let user_name = model::account_user_name(login);
        let status = match login::harvest_rotated_token(login, &user_name) {
            Ok(iat) => {
                let bin = login::addon_token_path(&user_name, login);
                let exp = std::fs::read(&bin)
                    .map(|plain| login::token_field(&plain, "exp").unwrap_or_default())
                    .unwrap_or_default();
                format!("OK iat={iat} exp={exp}")
            }
            Err(e) => format!("FAILED — {e}"),
        };
        println!("harvested: {status}");
        if !status_file.is_empty() {
            let _ = std::fs::write(&status_file, &status);
        }
        return;
    }

    // Minimal / low-resource rendering: no MSAA, no depth or stencil buffer.
    // eframe still requires a GPU renderer (wgpu on Windows), but these
    // settings keep it as lightweight as possible.
    //
    // Administrator rights are required (creating the accounts, writing their
    // registry hives and closing the `csgo_singleton_mutex` of a CS2 that
    // runs as another user), so the program asks for them — exactly like the
    // old batch file did with `UAC.ShellExecute "cmd.exe" … "runas"`.
    //
    // `ACCOUNTS_STARTER_NO_ELEVATE=1` skips the prompt: a diagnostic escape
    // hatch to look at the window (and its log) without a UAC prompt — the
    // program then runs like after a declined prompt.
    if std::env::var("ACCOUNTS_STARTER_NO_ELEVATE").as_deref() == Ok("1") {
        logging::warn(
            "not asking for administrator rights (ACCOUNTS_STARTER_NO_ELEVATE=1) — \
             accounts cannot be created and foreign CS2 instances cannot be patched",
        );
    } else if !is_elevated() {
        logging::info("not running as administrator — requesting elevation (UAC prompt)");
        if elevate_and_restart() {
            return;
        }
        logging::warn(
            "elevation was declined — the CS2 instances of other accounts cannot be patched",
        );
    } else {
        logging::info("running as administrator");
    }

    // Needed to close the csgo_singleton_mutex in CS2 instances that run as
    // another user.
    if let Err(e) = hive::enable_debug_privilege() {
        logging::warn(format!(
            "{e} (the CS2 instances of other accounts cannot be patched)"
        ));
    }

    // The window is wide enough for the account cards with their row of
    // buttons next to the panel of the running accounts.
    let options = eframe::NativeOptions {
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(egui::Vec2::new(940.0, 640.0))
            .with_min_inner_size(egui::Vec2::new(740.0, 440.0))
            .with_icon(load_window_icon().unwrap_or_default()),
        ..Default::default()
    };

    let creator = Box::new(
        |cc: &eframe::CreationContext<'_>| -> Result<
            Box<dyn eframe::App>,
            Box<dyn std::error::Error + Send + Sync>,
        > {
            // The look of the window — the fonts of Windows and the dark
            // theme — is set up before the first frame.
            let ctx = cc.egui_ctx.clone();
            let fonts = ui::install_fonts(&ctx);
            ui::install_style(&ctx, &fonts);
            Ok(Box::new(ui::App::new(ctx, fonts)))
        },
    );
    // The end of the program is logged too: a line here means the window was
    // closed normally — without it, the program died (see the log above).
    match eframe::run_native("AccountsStarter", options, creator) {
        Ok(()) => logging::info("the window was closed — AccountsStarter exits"),
        Err(e) => logging::error(format!("eframe error: {e} — AccountsStarter exits")),
    }
}

#[cfg(test)]
mod tests {
    use super::load_window_icon;

    #[test]
    fn window_icon_decodes_from_the_embedded_ico() {
        let icon = load_window_icon().expect("app_icon.ico must be decodable");
        // The decoder picks the largest BMP frame of the .ico (the 256x256
        // PNG frame is skipped).
        assert_eq!(icon.width, 48);
        assert_eq!(icon.height, 48);
        assert_eq!(icon.rgba.len(), 48 * 48 * 4);
        // The background is transparent, the icon body is opaque.
        assert!(icon.rgba.chunks(4).any(|p| p[3] == 0));
        assert!(icon.rgba.chunks(4).any(|p| p[3] == 255));
    }
}
