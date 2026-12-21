use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

use crate::config::JellyfinConfig;
use crate::dpapi;

const MAX_CACHE_ENTRIES: usize = 512;
const MAX_SESSIONS_SCANNED: usize = 256;
const MAX_ITEM_LOOKUPS_PER_POLL: usize = 10;
const REQUEST_DEADLINE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct Playing {
    pub title: String,
    pub range: String,
    pub hdr: bool,
    pub client: String,
}

/// Stands for what is playing where the title must not go.
pub const PLAYBACK: &str = "Jellyfin playback";

/// Connection state as data; `text` is only for people.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub connected: bool,
    pub text: String,
}

impl Status {
    fn offline(text: impl Into<String>) -> Self {
        Self {
            connected: false,
            text: text.into(),
        }
    }

    fn online(text: impl Into<String>) -> Self {
        Self {
            connected: true,
            text: text.into(),
        }
    }

    /// One reply for the named pipe: the flag, a tab, the text.
    pub fn to_wire(&self) -> String {
        format!("{}\t{}", u8::from(self.connected), self.text)
    }

    pub fn from_wire(reply: &str) -> Option<Self> {
        match reply.split_once('\t')? {
            ("1", text) => Some(Self::online(text)),
            ("0", text) => Some(Self::offline(text)),
            _ => None,
        }
    }
}

struct SharedState {
    current: Option<Playing>,
    status: Status,
}

pub struct JellyfinWatch {
    get_cfg: Arc<dyn Fn() -> JellyfinConfig + Send + Sync>,
    shared: Arc<Mutex<SharedState>>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    running: AtomicBool,
    local_ips: HashSet<String>,
    range_cache: Mutex<HashMap<String, (String, bool)>>,
    http_session: Mutex<Option<(usize, bool)>>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl JellyfinWatch {
    pub fn new<F>(get_cfg: F) -> Arc<Self>
    where
        F: Fn() -> JellyfinConfig + Send + Sync + 'static,
    {
        let mut local_ips = HashSet::new();
        local_ips.insert("127.0.0.1".to_string());
        local_ips.insert("::1".to_string());
        local_ips.insert("localhost".to_string());
        if let Ok(name) = std::env::var("COMPUTERNAME") {
            if let Ok(iter) = std::net::ToSocketAddrs::to_socket_addrs(&(name.as_str(), 0)) {
                for sa in iter {
                    local_ips.insert(normalize_ip(&sa.ip().to_string()));
                }
            }
        }

        Arc::new(Self {
            get_cfg: Arc::new(get_cfg),
            shared: Arc::new(Mutex::new(SharedState {
                current: None,
                status: Status::offline("not set up"),
            })),
            stop: Arc::new((Mutex::new(false), Condvar::new())),
            running: AtomicBool::new(false),
            local_ips,
            range_cache: Mutex::new(HashMap::new()),
            http_session: Mutex::new(None),
            worker: Mutex::new(None),
        })
    }

    pub fn start(self: &Arc<Self>) {
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = Arc::clone(self);
        let handle = thread::Builder::new()
            .name("jellyfin-watch".into())
            .spawn(move || {
                let (lock, cvar) = &*me.stop;
                loop {
                    let _ = me.poll_once();
                    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *guard {
                        break;
                    }
                    let (guard, _) = cvar
                        .wait_timeout(guard, Duration::from_secs(4))
                        .unwrap_or_else(|e| e.into_inner());
                    if *guard {
                        break;
                    }
                }
            })
            .ok();
        if let Ok(mut w) = self.worker.lock() {
            *w = handle;
        }
    }

    pub fn shutdown(&self) {
        let (lock, cvar) = &*self.stop;
        if let Ok(mut stop) = lock.lock() {
            *stop = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.worker.lock().ok().and_then(|mut w| w.take()) {
            let _ = handle.join();
        }
        if let Some((ptr, _)) = self.http_session.lock().ok().and_then(|mut s| s.take()) {
            unsafe {
                let _ = WinHttpCloseHandle(ptr as *mut std::ffi::c_void);
            }
        }
    }

    pub fn current(&self) -> Option<Playing> {
        self.shared.lock().ok()?.current.clone()
    }

    pub fn status(&self) -> Status {
        self.shared
            .lock()
            .map(|s| s.status.clone())
            .unwrap_or_else(|_| Status::offline("unknown"))
    }

    /// The Jellyfin line of the status report for those who may not learn what is playing.
    pub fn neutral_line(&self) -> String {
        match self.shared.lock() {
            Ok(s) if s.current.is_some() => PLAYBACK.into(),
            Ok(s) => format!("Jellyfin: {}", s.status.text),
            Err(_) => "Jellyfin: unknown".into(),
        }
    }

    pub fn poll_once(&self) -> Status {
        match self.poll_inner() {
            Ok(()) => self.status(),
            Err(e) => {
                if let Ok(mut s) = self.shared.lock() {
                    s.current = None;
                    s.status = Status::offline(format!("Error: {e}"));
                }
                self.status()
            }
        }
    }

    fn poll_inner(&self) -> Result<(), String> {
        let cfg = (self.get_cfg)();
        let key = cfg
            .api_key_protected
            .as_deref()
            .filter(|s| !s.is_empty())
            .and_then(dpapi::unprotect);

        let Some(mut key) = key else {
            if let Ok(mut s) = self.shared.lock() {
                s.current = None;
                s.status = Status::offline("no API key entered");
            }
            return Ok(());
        };

        let result = (|| -> Result<(), String> {
            let body = http_get(
                Some(&self.http_session),
                &cfg.url,
                "/Sessions?activeWithinSeconds=120",
                &key,
                Some(&self.stop.0),
            )?;
            let sessions: Value =
                serde_json::from_str(&body).map_err(|e| format!("invalid JSON response: {e}"))?;

            let mut found: Option<Playing> = None;
            let mut item_lookups = 0usize;
            if let Some(arr) = sessions.as_array() {
                for s in arr.iter().take(MAX_SESSIONS_SCANNED) {
                    let Some(item) = s.get("NowPlayingItem").filter(|v| v.is_object()) else {
                        continue;
                    };
                    if let Some(mt) = item.get("MediaType").and_then(|v| v.as_str()) {
                        if mt != "Video" {
                            continue;
                        }
                    }
                    let ep = s
                        .get("RemoteEndPoint")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if !self.is_local(ep) {
                        continue;
                    }

                    let id = item.get("Id").and_then(|v| v.as_str());
                    let (range, hdr) = self.video_range(&cfg, &key, item, id, &mut item_lookups)?;
                    let item_name = item.get("Name").and_then(|v| v.as_str()).unwrap_or("");
                    let title = match item.get("SeriesName").and_then(|v| v.as_str()) {
                        Some(series) => format!("{series} – {item_name}"),
                        None => item_name.to_string(),
                    };
                    let client = s
                        .get("Client")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    found = Some(Playing {
                        title,
                        range,
                        hdr,
                        client,
                    });
                    if hdr {
                        break;
                    }
                }
            }

            if let Ok(mut s) = self.shared.lock() {
                s.status = Status::online(match &found {
                    None => "connected, nothing playing on this PC".to_string(),
                    Some(p) => format!("playing: {} ({}) in {}", p.title, p.range, p.client),
                });
                s.current = found;
            }
            Ok(())
        })();
        crate::winutil::zero_string(&mut key);
        result
    }

    fn is_local(&self, endpoint: &str) -> bool {
        let ip = normalize_ip(endpoint);
        self.local_ips.contains(&ip) || ip == "127.0.0.1" || ip == "::1"
    }

    fn video_range(
        &self,
        cfg: &JellyfinConfig,
        key: &str,
        item: &Value,
        id: Option<&str>,
        item_lookups: &mut usize,
    ) -> Result<(String, bool), String> {
        if let Some(item_id) = id {
            if let Ok(cache) = self.range_cache.lock() {
                if let Some(hit) = cache.get(item_id) {
                    return Ok(hit.clone());
                }
            }
        }

        let extra_doc: Option<Value>;
        let streams = if let Some(arr) = item.get("MediaStreams").and_then(|v| v.as_array()) {
            Some(arr)
        } else if let Some(item_id) = id {
            if *item_lookups >= MAX_ITEM_LOOKUPS_PER_POLL {
                return Ok(("unknown".to_string(), false));
            }
            *item_lookups += 1;
            let encoded = percent_encode_query(item_id);
            let body = http_get(
                Some(&self.http_session),
                &cfg.url,
                &format!("/Items?ids={encoded}&fields=MediaStreams&enableImages=false"),
                key,
                Some(&self.stop.0),
            )?;
            extra_doc = serde_json::from_str(&body).ok();
            extra_doc
                .as_ref()
                .and_then(|v| v.get("Items"))
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|x| x.get("MediaStreams"))
                .and_then(|v| v.as_array())
        } else {
            None
        };

        let mut result = ("unknown".to_string(), false);
        if let Some(arr) = streams {
            for st in arr {
                if st.get("Type").and_then(|v| v.as_str()) != Some("Video") {
                    continue;
                }
                let kind = st
                    .get("VideoRangeType")
                    .and_then(|v| v.as_str())
                    .or_else(|| st.get("VideoRange").and_then(|v| v.as_str()))
                    .unwrap_or("SDR");
                let is_hdr = is_hdr_range(kind);
                result = (kind.to_string(), is_hdr);
                break;
            }
        }

        if let Some(item_id) = id {
            if let Ok(mut cache) = self.range_cache.lock() {
                if cache.len() >= MAX_CACHE_ENTRIES {
                    cache.clear();
                }
                cache.insert(item_id.to_string(), result.clone());
            }
        }
        Ok(result)
    }
}

fn normalize_ip(endpoint: &str) -> String {
    if let Ok(ip) = endpoint.parse::<IpAddr>() {
        match ip {
            IpAddr::V6(v6) => v6
                .to_ipv4_mapped()
                .map(|v4| v4.to_string())
                .unwrap_or_else(|| v6.to_string()),
            IpAddr::V4(v4) => v4.to_string(),
        }
    } else {
        endpoint.to_ascii_lowercase()
    }
}

struct WinHttpHandle(*mut std::ffi::c_void);
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

fn is_hdr_range(kind: &str) -> bool {
    let k = kind.trim().to_ascii_uppercase();
    k.starts_with("HDR") || k.starts_with("DOVI") || k.starts_with("HLG") || k.starts_with("PQ")
}

fn percent_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl Drop for JellyfinWatch {
    fn drop(&mut self) {
        if let Some((ptr, _)) = self.http_session.lock().ok().and_then(|mut s| s.take()) {
            unsafe {
                let _ = WinHttpCloseHandle(ptr as *mut std::ffi::c_void);
            }
        }
    }
}

fn validate_api_key(api_key: &str) -> Result<(), String> {
    if api_key.is_empty()
        || api_key
            .bytes()
            .any(|b| !(0x21..=0x7E).contains(&b) || b == b'"')
    {
        return Err("API key contains invalid header characters".into());
    }
    Ok(())
}

pub fn is_loopback_host(host: &str) -> bool {
    let clean = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if clean == "localhost" {
        return true;
    }
    clean.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Validates a Jellyfin base URL: only `http`/`https`, no query/fragment/userinfo/control chars,
/// and `https://` is required for non-loopback hosts so API keys never traverse the LAN in cleartext.
pub fn validate_base_url(base_url: &str) -> Result<bool, String> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return Err("Jellyfin URL must not be empty.".into());
    }
    if trimmed
        .bytes()
        .any(|b| b < 0x21 || b == 0x7F || matches!(b, b'?' | b'#' | b'\\'))
    {
        return Err(
            "Jellyfin URL must not contain spaces, control chars, backslashes, query or fragment."
                .into(),
        );
    }
    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| "Jellyfin URL must start with http:// or https://.".to_string())?;
    let is_https = if scheme.eq_ignore_ascii_case("https") {
        true
    } else if scheme.eq_ignore_ascii_case("http") {
        false
    } else {
        return Err("Jellyfin URL must use http:// or https://.".into());
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err("Jellyfin URL must not contain embedded credentials or an empty host.".into());
    }
    let (host, port_opt) = if let Some(after) = authority.strip_prefix('[') {
        let Some((ip, tail)) = after.split_once(']') else {
            return Err("Invalid IPv6 host in Jellyfin URL (missing ']').".into());
        };
        if tail.is_empty() {
            (ip, None)
        } else if let Some(p) = tail.strip_prefix(':') {
            (ip, Some(p))
        } else {
            return Err("Invalid IPv6 authority in Jellyfin URL.".into());
        }
    } else if let Some((h, p)) = authority.split_once(':') {
        (h, Some(p))
    } else {
        (authority, None)
    };
    if host.is_empty() {
        return Err("Jellyfin URL must contain a host.".into());
    }
    if let Some(port_str) = port_opt {
        if port_str.is_empty()
            || !port_str.bytes().all(|b| b.is_ascii_digit())
            || port_str.parse::<u16>().ok().filter(|&p| p > 0).is_none()
        {
            return Err("Invalid port in Jellyfin URL.".into());
        }
    }
    let loopback = is_loopback_host(host);
    if !is_https && !loopback {
        return Err(
            "Non-local Jellyfin servers must use https:// so the API key is never sent in cleartext."
                .into(),
        );
    }
    Ok(loopback)
}

/// Native WinHTTP GET request (redirects disabled, 5 s total deadline, 4 MiB body cap).
fn http_get(
    session_cache: Option<&Mutex<Option<(usize, bool)>>>,
    base_url: &str,
    path: &str,
    api_key: &str,
    stop: Option<&Mutex<bool>>,
) -> Result<String, String> {
    validate_api_key(api_key)?;
    let loopback = validate_base_url(base_url)?;
    let deadline = Instant::now() + REQUEST_DEADLINE;
    let full = format!("{}{}", base_url.trim().trim_end_matches('/'), path);
    let url_w: Vec<u16> = full.encode_utf16().chain(Some(0)).collect();

    let mut host_buf = [0u16; 256];
    let mut path_buf = [0u16; 1024];
    let mut comps = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: windows::core::PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: windows::core::PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        ..Default::default()
    };

    unsafe {
        WinHttpCrackUrl(&url_w[..url_w.len() - 1], 0, &mut comps)
            .map_err(|e| format!("Invalid URL: {e}"))?;
        if comps.nScheme.0 != 1 && comps.nScheme.0 != 2 {
            return Err("Only http and https URLs are allowed".into());
        }
        let access_type = if loopback {
            WINHTTP_ACCESS_TYPE_NO_PROXY
        } else {
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
        };

        let _temp_session;
        let h_session_raw = if let Some(cache) = session_cache {
            let mut slot = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((existing, cached_loopback)) = *slot {
                if cached_loopback == loopback {
                    existing as *mut std::ffi::c_void
                } else {
                    let _ = WinHttpCloseHandle(existing as *mut std::ffi::c_void);
                    *slot = None;
                    let ua: Vec<u16> = "Colorway/1.0\0".encode_utf16().collect();
                    let h = WinHttpOpen(
                        PCWSTR(ua.as_ptr()),
                        access_type,
                        PCWSTR::null(),
                        PCWSTR::null(),
                        0,
                    );
                    if h.is_null() {
                        return Err("WinHttpOpen failed".into());
                    }
                    let _ = WinHttpSetTimeouts(h, 2000, 2000, 3000, 3000);
                    *slot = Some((h as usize, loopback));
                    h
                }
            } else {
                let ua: Vec<u16> = "Colorway/1.0\0".encode_utf16().collect();
                let h = WinHttpOpen(
                    PCWSTR(ua.as_ptr()),
                    access_type,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    0,
                );
                if h.is_null() {
                    return Err("WinHttpOpen failed".into());
                }
                let _ = WinHttpSetTimeouts(h, 2000, 2000, 3000, 3000);
                *slot = Some((h as usize, loopback));
                h
            }
        } else {
            let ua: Vec<u16> = "Colorway/1.0\0".encode_utf16().collect();
            let h = WinHttpOpen(
                PCWSTR(ua.as_ptr()),
                access_type,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
            if h.is_null() {
                return Err("WinHttpOpen failed".into());
            }
            let _ = WinHttpSetTimeouts(h, 2000, 2000, 3000, 3000);
            _temp_session = WinHttpHandle(h);
            h
        };

        let h_connect = WinHttpHandle(WinHttpConnect(
            h_session_raw,
            PCWSTR(host_buf.as_ptr()),
            comps.nPort,
            0,
        ));
        if h_connect.0.is_null() {
            return Err("could not connect to the server".into());
        }

        let verb: Vec<u16> = "GET\0".encode_utf16().collect();
        // INTERNET_SCHEME_HTTPS = 2
        let flags = if comps.nScheme.0 == 2 {
            WINHTTP_FLAG_SECURE
        } else {
            windows::Win32::Networking::WinHttp::WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let h_req = WinHttpHandle(WinHttpOpenRequest(
            h_connect.0,
            PCWSTR(verb.as_ptr()),
            PCWSTR(path_buf.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        ));
        if h_req.0.is_null() {
            return Err("WinHttpOpenRequest failed".into());
        }
        // Never follow redirects (prevents forwarding Authorization header cross-origin / SSRF).
        let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
        WinHttpSetOption(
            Some(h_req.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy),
        )
        .map_err(|e| format!("failed to disable HTTP redirects ({e})"))?;

        let mut auth = format!("Authorization: MediaBrowser Token=\"{api_key}\"\r\n");
        let mut auth_w: Vec<u16> = auth.encode_utf16().collect();
        let send_res = WinHttpSendRequest(h_req.0, Some(&auth_w), None, 0, 0, 0)
            .map_err(|e| format!("server not reachable ({e})"));
        crate::winutil::zero_string(&mut auth);
        for u in &mut auth_w {
            std::ptr::write_volatile(u, 0);
        }
        std::sync::atomic::compiler_fence(Ordering::SeqCst);
        send_res?;
        WinHttpReceiveResponse(h_req.0, std::ptr::null_mut())
            .map_err(|e| format!("no response ({e})"))?;

        let mut status_code: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            h_req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut _),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("could not read HTTP status ({e})"))?;
        if status_code == 401 {
            return Err("key rejected (401)".into());
        }
        if (300..400).contains(&status_code) {
            return Err(format!("refusing HTTP redirect ({status_code})"));
        }
        if !(200..300).contains(&status_code) {
            return Err(format!("HTTP {status_code}"));
        }

        let mut body = Vec::new();
        loop {
            if Instant::now() >= deadline {
                return Err("server response timed out".into());
            }
            if stop.is_some_and(|m| m.lock().is_ok_and(|g| *g)) {
                return Err("stopped".into());
            }
            let mut avail = 0u32;
            if WinHttpQueryDataAvailable(h_req.0, &mut avail).is_err() || avail == 0 {
                break;
            }
            if body.len().saturating_add(avail as usize) > MAX_RESPONSE_BYTES {
                return Err("server response exceeded 4 MiB limit".into());
            }
            let mut chunk = vec![0u8; avail as usize];
            let mut read = 0u32;
            if WinHttpReadData(h_req.0, chunk.as_mut_ptr() as *mut _, avail, &mut read).is_err()
                || read == 0
            {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
        }

        String::from_utf8(body).map_err(|_| "invalid UTF-8 response".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_url_and_api_key_validation_blocks_cleartext_and_bad_chars() {
        assert_eq!(validate_base_url("http://127.0.0.1:8096"), Ok(true));
        assert_eq!(validate_base_url("http://localhost:8096"), Ok(true));
        assert_eq!(validate_base_url("http://[::1]:8096"), Ok(true));
        assert_eq!(validate_base_url("https://jellyfin.lan:8920"), Ok(false));
        assert!(validate_base_url("http://jellyfin.lan:8096").is_err());
        assert!(validate_base_url("ftp://127.0.0.1:8096").is_err());
        assert!(validate_base_url("https://user:pass@jellyfin.lan").is_err());
        assert!(validate_base_url("https://jellyfin.lan?x=1").is_err());
        assert!(validate_base_url("http://[::1]evil.com:8096").is_err());
        assert!(validate_base_url("http://[::1:8096").is_err());
        assert!(validate_base_url("http://127.0.0.1:8096\\path").is_err());
        assert!(validate_base_url("http://127.0.0.1:abc").is_err());
        assert!(validate_api_key("valid-key_123").is_ok());
        assert!(validate_api_key("bad\r\nkey").is_err());
        assert!(validate_api_key("bad\x7fkey").is_err());
        assert!(validate_api_key("bad key").is_err());
    }

    #[test]
    fn the_connection_state_survives_the_pipe() {
        for connected in [true, false] {
            let status = Status {
                connected,
                text: "playing: A	B (HDR10) in C".into(),
            };
            assert_eq!(Status::from_wire(&status.to_wire()), Some(status));
        }
        // What the pipe answers when it does not know the command.
        assert_eq!(Status::from_wire("unknown"), None);
    }

    #[test]
    fn the_neutral_status_line_names_no_title() {
        let watch = JellyfinWatch::new(JellyfinConfig::default);
        assert_eq!(watch.neutral_line(), "Jellyfin: not set up");
        {
            let mut shared = watch.shared.lock().unwrap();
            shared.status = Status::online("playing: Secret (SDR) in Client");
            shared.current = Some(Playing {
                title: "Secret".into(),
                range: "SDR".into(),
                hdr: false,
                client: "Client".into(),
            });
        }
        assert_eq!(watch.neutral_line(), "Jellyfin playback");
    }

    #[test]
    fn query_encoding_header_guard_and_hdr_allowlist() {
        assert_eq!(percent_encode_query("a&b#c %1"), "a%26b%23c%20%251");
        assert!(validate_api_key("abc-123").is_ok());
        assert!(validate_api_key("bad\r\nX-Test: 1").is_err());
        assert!(validate_api_key("bad\"quote").is_err());
        assert!(is_hdr_range("HDR10"));
        assert!(is_hdr_range("DOVIWithHDR10"));
        assert!(is_hdr_range("HLG"));
        assert!(is_hdr_range("PQ"));
        assert!(!is_hdr_range("SDR"));
        assert!(!is_hdr_range("Unknown"));
        assert!(!is_hdr_range("unknown"));
        assert!(!is_hdr_range(""));
    }
}
