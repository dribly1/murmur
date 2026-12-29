//! Small wrappers over Windows APIs: strings, HTTP, crypto, clipboard.
use std::{ffi::c_void, io::Write, ptr::{null, null_mut}, sync::OnceLock};
use windows_sys::Win32::{
    Foundation::*, Networking::WinHttp::*, Security::Cryptography::*,
    System::{DataExchange::*, Memory::*}, UI::Shell::*, UI::WindowsAndMessaging::SW_SHOWNORMAL,
};

pub fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

pub fn open_url(url: &str) {
    let (u, o) = (wide(url), wide("open"));
    unsafe { ShellExecuteW(null_mut(), o.as_ptr(), u.as_ptr(), null(), null(), SW_SHOWNORMAL); }
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    let r = unsafe { BCryptGenRandom(null_mut(), b.as_mut_ptr(), N as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    assert!(r == 0, "no system randomness");
    b
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let r = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, null(), 0, data.as_ptr(), data.len() as u32, out.as_mut_ptr(), 32) };
    assert!(r == 0, "sha256 failed");
    out
}

/// Encrypts or decrypts with a key tied to the signed-in Windows user.
pub fn dpapi(data: &[u8], protect: bool) -> Option<Vec<u8>> {
    unsafe {
        let inp = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut out: CRYPT_INTEGER_BLOB = std::mem::zeroed();
        let ok = if protect {
            CryptProtectData(&inp, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&inp, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        if ok == 0 { return None; }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData as *mut c_void);
        Some(v)
    }
}

pub fn copy_text(hwnd: HWND, s: &str) {
    let w = wide(s);
    unsafe {
        if OpenClipboard(hwnd) == 0 { return; }
        EmptyClipboard();
        let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
        if !h.is_null() {
            let p = GlobalLock(h) as *mut u16;
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            GlobalUnlock(h);
            if SetClipboardData(13 /* CF_UNICODETEXT */, h).is_null() { GlobalFree(h); }
        }
        CloseClipboard();
    }
}

pub struct Reply { pub status: u16, pub body: Vec<u8>, pub retry_after: u64 }

struct H(*mut c_void);
impl Drop for H { fn drop(&mut self) { unsafe { if !self.0.is_null() { WinHttpCloseHandle(self.0); } } } }
fn h(p: *mut c_void) -> Result<H, String> { if p.is_null() { Err(net_err()) } else { Ok(H(p)) } }
fn net_err() -> String { format!("Can't reach Spotify (network error {})", unsafe { GetLastError() }) }

fn session() -> *mut c_void {
    static S: OnceLock<usize> = OnceLock::new();
    *S.get_or_init(|| unsafe {
        let s = WinHttpOpen(wide("Murmur/0.1").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0);
        WinHttpSetTimeouts(s, 10_000, 10_000, 20_000, 20_000);
        s as usize
    }) as *mut c_void
}

/// Sends a request. The body goes to `sink` when one is given, otherwise into the reply.
pub fn http(method: &str, url: &str, headers: &str, body: &[u8], sink: Option<&mut dyn Write>) -> Result<Reply, String> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") { (true, r) }
        else if cfg!(feature = "mock") && url.starts_with("http://127.0.0.1:") { (false, &url[7..]) }
        else { return Err("Refused a link that isn't https".into()) };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (host, port) = match host.split_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| "Bad address")?),
        None => (host, if tls { 443 } else { 80 }),
    };
    unsafe {
        let con = h(WinHttpConnect(session(), wide(host).as_ptr(), port, 0))?;
        let req = h(WinHttpOpenRequest(con.0, wide(method).as_ptr(), wide(&format!("/{path}")).as_ptr(), null(), null(), null(),
            if tls { WINHTTP_FLAG_SECURE } else { 0 }))?;
        let hd = wide(headers);
        let ok = WinHttpSendRequest(req.0, if headers.is_empty() { null() } else { hd.as_ptr() }, if headers.is_empty() { 0 } else { u32::MAX },
            body.as_ptr() as *const c_void, body.len() as u32, body.len() as u32, 0);
        if ok == 0 || WinHttpReceiveResponse(req.0, null_mut()) == 0 { return Err(net_err()); }
        let num = |what: u32| {
            let (mut v, mut n) = (0u32, 4u32);
            WinHttpQueryHeaders(req.0, what | WINHTTP_QUERY_FLAG_NUMBER, null(), &mut v as *mut u32 as *mut c_void, &mut n, null_mut());
            v
        };
        let (status, retry_after) = (num(WINHTTP_QUERY_STATUS_CODE) as u16, num(WINHTTP_QUERY_RETRY_AFTER) as u64);
        let mut out = Vec::new();
        {
            let to: &mut dyn Write = match sink { Some(s) if status == 200 => s, _ => &mut out };
            let mut buf = [0u8; 8192];
            loop {
                let mut n = 0u32;
                if WinHttpReadData(req.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut n) == 0 { return Err(net_err()); }
                if n == 0 { break; }
                to.write_all(&buf[..n as usize]).map_err(|e| format!("Couldn't save the download: {e}"))?;
            }
        }
        Ok(Reply { status, body: out, retry_after })
    }
}

pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { o.push(b as char) } else { o.push_str(&format!("%{b:02X}")) }
    }
    o
}
