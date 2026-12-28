//! The avatars of the accounts.
//!
//! Steam keeps a picture of every account that signed in with the client in
//! `Steam\config\avatarcache\<SteamID64>.png` (184×184) and refreshes it
//! itself — that is where the avatars come from: read from disk, no network.
//!
//! An account that is not in that cache is asked for at Steam, the way the
//! Steam Account Manager does it: the Web API
//! (`ISteamUser/GetPlayerSummaries/v2`, all accounts in one call) names the
//! picture (`avatarfull`), which is then downloaded and kept in the avatar
//! cache of the program (`%LOCALAPPDATA%\AccountsStarter\avatars`). Should
//! the API not answer (no valid key), the public profile of the account
//! (`steamcommunity.com/profiles/<SteamID64>?xml=1`) names it as well.
//!
//! The pictures are decoded with WIC, the image decoder of Windows, and read
//! on a background thread — the window is handed them one by one.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;

use egui::ColorImage;
use windows::core::Interface;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Shell::SHCreateMemStream;

/// The key of the Steam Web API — `GetPlayerSummaries` insists on one.
const STEAM_API_KEY: &str = "86F86B86670DDEBD20B082CC5799DF6B";

/// How long to wait for an answer of Steam.
const TIMEOUT: Duration = Duration::from_secs(12);

/// An avatar that is ready to be shown.
pub struct Avatar {
    pub steamid64: u64,
    pub image: ColorImage,
}

/// `Steam\config\avatarcache\<SteamID64>.png` — Steam's own avatar cache.
pub fn steam_cache_path(steam_dir: &Path, steamid64: u64) -> PathBuf {
    steam_dir
        .join("config")
        .join("avatarcache")
        .join(format!("{steamid64}.png"))
}

/// The avatar cache of the program: `%LOCALAPPDATA%\AccountsStarter\avatars`.
///
/// It holds the pictures that were downloaded because Steam did not have them.
pub fn own_cache_dir() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    if local.is_empty() {
        return None;
    }
    Some(PathBuf::from(local).join("AccountsStarter").join("avatars"))
}

/// Where the program keeps the avatar of an account it downloaded itself.
pub fn own_cache_path(steamid64: u64) -> Option<PathBuf> {
    Some(own_cache_dir()?.join(format!("{steamid64}.img")))
}

/// Loads the avatars of the accounts on a background thread; every picture
/// that is ready is sent down `ready`, and `ctx` is asked to repaint then.
pub fn load(steamid64s: Vec<u64>, ready: Sender<Avatar>, ctx: egui::Context) {
    std::thread::spawn(move || {
        // First the caches — Steam's, then the program's own.
        let mut missing = Vec::new();
        for &steamid64 in &steamid64s {
            let cached = crate::platform::find_steam_dir()
                .and_then(|dir| read_file(&steam_cache_path(&dir, steamid64)))
                .or_else(|| read_file(&own_cache_path(steamid64)?));
            match cached {
                Some(bytes) => match decode(&bytes) {
                    Ok(image) => deliver(ready.clone(), &ctx, steamid64, image),
                    Err(e) => crate::logging::warn(format!(
                        "the avatar of {steamid64} in the cache is not readable: {e}"
                    )),
                },
                None => missing.push(steamid64),
            }
        }
        if missing.is_empty() {
            return;
        }
        crate::logging::info(format!(
            "{} avatar(s) are not in Steam's cache — asking Steam",
            missing.len()
        ));

        // Then Steam, for the rest.
        for (steamid64, url) in avatar_urls(&missing) {
            let picture = crate::http::get(&url, TIMEOUT).and_then(|bytes| {
                // Kept, so the next start does not have to ask again.
                if let Some(path) = own_cache_path(steamid64) {
                    let _ = store(&path, &bytes);
                }
                decode(&bytes)
            });
            match picture {
                Ok(image) => deliver(ready.clone(), &ctx, steamid64, image),
                Err(e) => crate::logging::warn(format!(
                    "the avatar of {steamid64} could not be fetched from {url}: {e}"
                )),
            }
        }
    });
}

/// Hands a picture to the window.
fn deliver(ready: Sender<Avatar>, ctx: &egui::Context, steamid64: u64, image: ColorImage) {
    let _ = ready.send(Avatar { steamid64, image });
    ctx.request_repaint();
}

fn read_file(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok().filter(|bytes| !bytes.is_empty())
}

/// Keeps a downloaded picture (the folder is created when it is missing).
fn store(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|e| format!("could not create {}: {e}", folder.display()))?;
    }
    std::fs::write(path, bytes).map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// The address of the full avatar of every account in the list.
///
/// The Web API names them all in one call; when it does not answer, the
/// public profile of each account is read instead.
fn avatar_urls(steamid64s: &[u64]) -> Vec<(u64, String)> {
    let ids = steamid64s
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let api = format!(
        "https://api.steampowered.com/ISteamUser/GetPlayerSummaries/v2/?format=json&key={STEAM_API_KEY}&steamids={ids}"
    );
    match crate::http::get(&api, TIMEOUT) {
        Ok(body) => {
            let found = avatar_full_from_summaries(&String::from_utf8_lossy(&body));
            if !found.is_empty() {
                return found;
            }
            crate::logging::warn("the Web API named no avatars — reading the public profiles");
        }
        Err(e) => crate::logging::warn(format!(
            "the Web API did not answer ({e}) — reading the public profiles"
        )),
    }

    steamid64s
        .iter()
        .filter_map(|&steamid64| {
            let profile = format!("https://steamcommunity.com/profiles/{steamid64}?xml=1");
            let body = crate::http::get(&profile, TIMEOUT).ok()?;
            avatar_full_from_profile(&String::from_utf8_lossy(&body)).map(|url| (steamid64, url))
        })
        .collect()
}

/// Reads `steamid` → `avatarfull` out of the answer of `GetPlayerSummaries`.
///
/// Every player object in that answer starts with its `"steamid"`, so the
/// text is cut at those and each piece is read on its own — no JSON parser
/// is needed for two keys.
pub fn avatar_full_from_summaries(json: &str) -> Vec<(u64, String)> {
    let mut avatars = Vec::new();
    for player in json.split("\"steamid\"").skip(1) {
        let Some(steamid) = string_value(player) else {
            continue;
        };
        let Some(at) = player.find("\"avatarfull\"") else {
            continue;
        };
        let Some(url) = string_value(&player[at + "\"avatarfull\"".len()..]) else {
            continue;
        };
        // A broken ID or address is skipped.
        if url.starts_with("http") {
            if let Ok(steamid64) = steamid.parse::<u64>() {
                avatars.push((steamid64, url));
            }
        }
    }
    avatars
}

/// Reads the `<avatarFull>` address out of the public profile of an account.
pub fn avatar_full_from_profile(xml: &str) -> Option<String> {
    let rest = xml.split("<avatarFull>").nth(1)?;
    let (rest, end) = match rest.strip_prefix("<![CDATA[") {
        Some(inner) => (inner, "]]>"),
        None => (rest, "</avatarFull>"),
    };
    Some(rest.split(end).next()?.trim().to_string()).filter(|url| url.starts_with("http"))
}

/// The string value that follows right at `text` — what comes after the
/// colon of a JSON key.
fn string_value(text: &str) -> Option<String> {
    let rest = text.trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(unescape(&rest[..end]))
}

/// Resolves the escapes of a JSON string (the address of a picture only ever
/// has `\/`).
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(escaped) => out.push(escaped),
                None => break,
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Turns the bytes of a picture (PNG, JPEG, …) into RGBA pixels — with WIC,
/// the image decoder of Windows.
pub fn decode(bytes: &[u8]) -> Result<ColorImage, String> {
    // WIC is a COM component: COM has to be running on this thread.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let decoded = unsafe { decode_with_com(bytes) };
    if com.is_ok() {
        unsafe { CoUninitialize() };
    }
    decoded
}

unsafe fn decode_with_com(bytes: &[u8]) -> Result<ColorImage, String> {
    let factory: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("the image decoder of Windows is not available: {e}"))?;
    let stream = SHCreateMemStream(Some(bytes))
        .ok_or_else(|| "could not wrap the picture bytes".to_string())?;
    let decoder = factory
        .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
        .map_err(|_| "it is not a picture (no PNG, JPEG, …)".to_string())?;
    let frame = decoder
        .GetFrame(0)
        .map_err(|_| "the picture is empty".to_string())?;
    let source: IWICBitmapSource = frame
        .cast()
        .map_err(|e| format!("the picture is of an unknown kind: {e}"))?;
    let converter = factory
        .CreateFormatConverter()
        .map_err(|e| format!("could not convert the picture: {e}"))?;
    converter
        .Initialize(
            &source,
            &GUID_WICPixelFormat32bppRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .map_err(|_| "the picture is in a pixel format Windows cannot convert".to_string())?;

    let (mut width, mut height) = (0u32, 0u32);
    converter
        .GetSize(&mut width, &mut height)
        .map_err(|_| "the picture has no size".to_string())?;
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    converter
        .CopyPixels(std::ptr::null(), width * 4, &mut pixels)
        .map_err(|_| "the picture could not be read".to_string())?;
    Ok(ColorImage::from_rgba_unmultiplied(
        [width as usize, height as usize],
        &pixels,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answer of `GetPlayerSummaries`: every player names its avatar.
    #[test]
    fn the_summaries_name_the_avatars() {
        let json = r#"{"response":{"players":[
            {"steamid":"76561198887190131","personaname":"h34p","avatarfull":"https://avatars.cloudflare.steamstatic.com/ab12_full.jpg","profileurl":"https://steamcommunity.com/id/h34p/"},
            {"steamid":"76561199060152491","avatarfull":"https:\/\/avatars.cloudflare.steamstatic.com\/cd34_full.jpg"}
        ]}}"#;
        assert_eq!(
            avatar_full_from_summaries(json),
            vec![
                (
                    76561198887190131,
                    "https://avatars.cloudflare.steamstatic.com/ab12_full.jpg".to_string()
                ),
                (
                    76561199060152491,
                    "https://avatars.cloudflare.steamstatic.com/cd34_full.jpg".to_string()
                ),
            ]
        );
        // Nothing to read is nothing found — not an error.
        assert!(avatar_full_from_summaries("{\"response\":{\"players\":[]}}").is_empty());
        assert!(avatar_full_from_summaries("not json").is_empty());
    }

    /// The public profile of an account names the avatar in a CDATA block.
    #[test]
    fn the_profile_names_the_avatar() {
        let xml = r#"<profile><steamID64>76561198887190131</steamID64><avatarFull><![CDATA[https://avatars.cloudflare.steamstatic.com/ab12_full.jpg]]></avatarFull></profile>"#;
        assert_eq!(
            avatar_full_from_profile(xml).as_deref(),
            Some("https://avatars.cloudflare.steamstatic.com/ab12_full.jpg")
        );
        assert_eq!(
            avatar_full_from_profile("<avatarFull>https://x/y.jpg</avatarFull>").as_deref(),
            Some("https://x/y.jpg")
        );
        assert_eq!(avatar_full_from_profile("<profile></profile>"), None);
    }

    /// Steam's cache names the pictures by SteamID64, the program's own by
    /// SteamID64 as well, in `%LOCALAPPDATA%`.
    #[test]
    fn the_caches_are_named_by_the_steam_id() {
        assert_eq!(
            steam_cache_path(Path::new(r"C:\Steam"), 76561198887190131),
            PathBuf::from(r"C:\Steam\config\avatarcache\76561198887190131.png")
        );
        let own = own_cache_path(42).expect("%LOCALAPPDATA% is set on Windows");
        assert_eq!(own.file_name().and_then(|n| n.to_str()), Some("42.img"));
        assert_eq!(
            own.parent()
                .and_then(|dir| dir.file_name())
                .and_then(|n| n.to_str()),
            Some("avatars"),
            "the program's own cache folder: {}",
            own.display()
        );
    }

    /// The decoder reads a real picture: the PNG frame of the program's own
    /// icon (the 256×256 one).
    #[test]
    fn a_png_is_decoded_to_rgba_pixels() {
        const ICO: &[u8] = include_bytes!("../app_icon.ico");
        // The directory entry whose width byte is 0 is the 256×256 PNG frame.
        let count = u16::from_le_bytes([ICO[4], ICO[5]]) as usize;
        let mut png: Option<&[u8]> = None;
        for entry in 0..count {
            let at = 6 + entry * 16;
            if ICO[at] == 0 {
                let offset =
                    u32::from_le_bytes([ICO[at + 12], ICO[at + 13], ICO[at + 14], ICO[at + 15]])
                        as usize;
                let size =
                    u32::from_le_bytes([ICO[at + 8], ICO[at + 9], ICO[at + 10], ICO[at + 11]])
                        as usize;
                png = Some(&ICO[offset..offset + size]);
            }
        }
        let png = png.expect("the icon has a PNG frame");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']), "it is a PNG");

        let image = decode(png).expect("the PNG must be decoded");
        assert_eq!(image.resolution(), [256, 256]);
        assert_eq!(image.pixels().len(), 256 * 256);
    }

    /// What is not a picture is refused, not shown.
    #[test]
    fn garbage_is_not_a_picture() {
        assert!(decode(b"this is not a picture").is_err());
        assert!(decode(&[]).is_err());
    }

    /// The avatars Steam cached for the accounts of this machine are read —
    /// when they are there.
    #[test]
    fn the_avatars_of_steam_cache_are_decoded() {
        let Some(steam) = crate::platform::find_steam_dir() else {
            println!("no Steam installation — skipping the test");
            return;
        };
        let path = steam_cache_path(&steam, 76561198887190131);
        let Ok(bytes) = std::fs::read(&path) else {
            println!("{} is not there — skipping the test", path.display());
            return;
        };
        let image = decode(&bytes).expect("Steam's avatar cache holds PNG pictures");
        assert_eq!(image.resolution(), [184, 184]);
    }
}
