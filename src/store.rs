//! Settings on disk, all under %LOCALAPPDATA%\Murmur.
use crate::win;
use std::{fs, path::PathBuf, sync::OnceLock};

pub fn dir() -> PathBuf {
    static D: OnceLock<PathBuf> = OnceLock::new();
    D.get_or_init(|| {
        let d = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_else(|| ".".into())).join("Murmur");
        let _ = fs::create_dir_all(&d);
        d
    }).clone()
}
pub fn client_id() -> String { fs::read_to_string(dir().join("client_id.txt")).unwrap_or_default().trim().to_string() }
pub fn set_client_id(s: &str) { let _ = fs::write(dir().join("client_id.txt"), s); }

/// The refresh token is encrypted for the current Windows user.
pub fn token() -> Option<String> { String::from_utf8(win::dpapi(&fs::read(dir().join("token.bin")).ok()?, false)?).ok() }
pub fn set_token(t: Option<&str>) {
    let p = dir().join("token.bin");
    match t.and_then(|t| win::dpapi(t.as_bytes(), true)) { Some(b) => { let _ = fs::write(p, b); } None => { let _ = fs::remove_file(p); } }
}
pub fn signed_in() -> bool { dir().join("token.bin").exists() }

pub fn soloist_data() -> PathBuf { dir().join("soloist") }
pub fn soloist_exe() -> Option<PathBuf> {
    let p = dir().join("engine").join("soloist.exe");
    p.exists().then_some(p)
}
pub fn has_key() -> bool { dir().join("key_saved").exists() }
pub fn set_has_key(on: bool) { let p = dir().join("key_saved"); if on { let _ = fs::write(p, ""); } else { let _ = fs::remove_file(p); } }

pub fn device_name() -> &'static str {
    static N: OnceLock<String> = OnceLock::new();
    N.get_or_init(|| format!("Murmur ({})", std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into())))
}
