//! HTTP `GET` requests — in-process, with WinHTTP.
//!
//! Used to ask Steam for the avatars that are not in its local cache (see
//! `avatar.rs`). No helper program is involved: WinHTTP is a Windows
//! component, called directly.

use std::ffi::c_void;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::GetLastError;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

/// The most that is accepted as an answer (the pictures are ~70 kB).
const MAX_BODY: usize = 8 * 1024 * 1024;

/// A URL, split into what WinHTTP asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    secure: bool,
    host: String,
    port: u16,
    /// The path, with its query.
    path: String,
}

/// Splits an `http`/`https` URL into host, port and path.
pub fn split_url(url: &str) -> Result<Url, String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| format!("'{url}' has no scheme"))?;
    let secure = match scheme {
        "https" => true,
        "http" => false,
        other => return Err(format!("'{url}' is not http(s) but {other}")),
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (
            host,
            port.parse::<u16>()
                .map_err(|_| format!("'{url}' has no valid port"))?,
        ),
        None => (authority, if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(format!("'{url}' has no host"));
    }
    Ok(Url {
        secure,
        host: host.to_string(),
        port,
        path: format!("/{path}"),
    })
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn error(what: &str) -> String {
    format!("{what} (WinHTTP error {})", unsafe { GetLastError().0 })
}

/// Downloads a URL and returns the body.
///
/// The system proxy settings are used. Only a `200 OK` is an answer; anything
/// else (a redirect included) is an error.
pub fn get(url: &str, timeout: Duration) -> Result<Vec<u8>, String> {
    let url = split_url(url)?;
    let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    let agent = wide("AccountsStarter");
    let host = wide(&url.host);
    let path = wide(&url.path);

    // Every handle is closed again on each way out.
    unsafe {
        let session = WinHttpOpen(
            PCWSTR::from_raw(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(error("could not open a WinHTTP session"));
        }
        let result = get_with(session, &url, &host, &path, ms);
        let _ = WinHttpCloseHandle(session);
        result
    }
}

unsafe fn get_with(
    session: *mut c_void,
    url: &Url,
    host: &[u16],
    path: &[u16],
    timeout_ms: i32,
) -> Result<Vec<u8>, String> {
    WinHttpSetTimeouts(session, timeout_ms, timeout_ms, timeout_ms, timeout_ms)
        .map_err(|_| error("could not set the timeouts"))?;

    let connection = WinHttpConnect(session, PCWSTR::from_raw(host.as_ptr()), url.port, 0);
    if connection.is_null() {
        return Err(error("could not connect"));
    }
    let result = request(connection, url, path);
    let _ = WinHttpCloseHandle(connection);
    result
}

unsafe fn request(connection: *mut c_void, url: &Url, path: &[u16]) -> Result<Vec<u8>, String> {
    let flags = if url.secure {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let request = WinHttpOpenRequest(
        connection,
        PCWSTR::from_raw(wide("GET").as_ptr()),
        PCWSTR::from_raw(path.as_ptr()),
        PCWSTR::null(),
        PCWSTR::null(),
        std::ptr::null(),
        flags,
    );
    if request.is_null() {
        return Err(error("could not open the request"));
    }
    let result = send_and_read(request);
    let _ = WinHttpCloseHandle(request);
    result
}

unsafe fn send_and_read(request: *mut c_void) -> Result<Vec<u8>, String> {
    WinHttpSendRequest(request, None, None, 0, 0, 0)
        .map_err(|_| error("could not send the request"))?;
    WinHttpReceiveResponse(request, std::ptr::null_mut())
        .map_err(|_| error("no answer from the server"))?;

    // The status code, as a number.
    let mut status: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    WinHttpQueryHeaders(
        request,
        WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
        PCWSTR::null(),
        Some(&mut status as *mut u32 as *mut c_void),
        &mut size,
        &mut 0,
    )
    .map_err(|_| error("could not read the status of the answer"))?;
    if status != 200 {
        return Err(format!("the server answered {status}, not 200"));
    }

    // The body, in the chunks the connection hands it over.
    let mut body = Vec::new();
    loop {
        let mut available = 0u32;
        WinHttpQueryDataAvailable(request, &mut available)
            .map_err(|_| error("could not read the answer"))?;
        if available == 0 {
            break;
        }
        if body.len() + available as usize > MAX_BODY {
            return Err("the answer is too big".to_string());
        }
        let start = body.len();
        body.resize(start + available as usize, 0);
        let mut read = 0u32;
        WinHttpReadData(
            request,
            body[start..].as_mut_ptr() as *mut c_void,
            available,
            &mut read,
        )
        .map_err(|_| error("could not read the answer"))?;
        body.truncate(start + read as usize);
        if read == 0 {
            break;
        }
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A URL is split into what WinHTTP asks for; the default ports are
    /// filled in, the query stays with the path.
    #[test]
    fn a_url_is_split_into_host_port_and_path() {
        assert_eq!(
            split_url(
                "https://api.steampowered.com/ISteamUser/GetPlayerSummaries/v2/?steamids=1&key=k"
            ),
            Ok(Url {
                secure: true,
                host: "api.steampowered.com".to_string(),
                port: 443,
                path: "/ISteamUser/GetPlayerSummaries/v2/?steamids=1&key=k".to_string(),
            })
        );
        assert_eq!(
            split_url("http://example.com:8080/a/b.png"),
            Ok(Url {
                secure: false,
                host: "example.com".to_string(),
                port: 8080,
                path: "/a/b.png".to_string(),
            })
        );
        assert_eq!(split_url("https://example.com").unwrap().path, "/");
    }

    /// What is not an http(s) URL is refused before WinHTTP sees it.
    #[test]
    fn a_broken_url_is_refused() {
        assert!(split_url("ftp://example.com/a").is_err());
        assert!(split_url("example.com/a").is_err());
        assert!(split_url("https://").is_err());
        assert!(split_url("https://example.com:port/").is_err());
    }

    /// Steam must answer a request — this needs the network, which is why it
    /// is only run when asked for (`cargo test -- --ignored`). Without a key
    /// the Web API answers `403`, which is an answer too.
    #[test]
    #[ignore]
    fn gets_an_answer_from_steam() {
        let answer = get(
            "https://api.steampowered.com/ISteamUser/GetPlayerSummaries/v2/?steamids=1",
            Duration::from_secs(15),
        );
        match answer {
            Ok(body) => assert!(!body.is_empty()),
            Err(e) => assert!(e.contains("the server answered"), "{e}"),
        }
    }
}
