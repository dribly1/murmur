//! Runs Spotify's Soloist engine hidden in the background and talks to it over a local WebSocket.
use crate::{api, store, Ev, Post};
use serde::Deserialize;
use std::{
    fs, io::{self, Read, Write}, net::TcpStream, os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Child, Command, Stdio}, sync::{atomic::{AtomicBool, Ordering}, Mutex}, time::{Duration, Instant},
};
use windows_sys::Win32::System::JobObjects::*;

const NO_WINDOW: u32 = 0x0800_0000;
static OUT: Mutex<Option<TcpStream>> = Mutex::new(None);
static STOP: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Deserialize, Default, Debug)] #[serde(default)]
pub struct Msg {
    #[serde(rename = "type")] pub kind: String,
    pub status: Option<String>, pub item: Option<Entity>, pub position: Option<Position>, pub volume: Option<f64>,
    pub options: Option<Options>, pub logged_in: Option<bool>, pub message: Option<String>,
}
#[derive(Deserialize, Default, Debug)] #[serde(default)] pub struct Position { pub position_ms: f64, pub timestamp_ms: f64, pub speed: f64 }
#[derive(Deserialize, Default, Debug)] #[serde(default)] pub struct Options { pub shuffle: bool, pub repeat: String }
#[derive(Deserialize, Default, Debug)] #[serde(default)] pub struct Entity { pub uri: String, pub decorations: Deco }
#[derive(Deserialize, Default, Debug)] #[serde(default)]
pub struct Deco { identity: Option<Ident>, playback: Option<Dur>, visual_identity: Option<Vis>, creators: Vec<Creator>, parent: Option<Creator> }
#[derive(Deserialize, Default, Debug)] #[serde(default)] struct Ident { name: String }
#[derive(Deserialize, Default, Debug)] #[serde(default)] struct Dur { duration_ms: f64 }
#[derive(Deserialize, Default, Debug)] #[serde(default)] struct Vis { cover: Vec<Cover> }
#[derive(Deserialize, Default, Debug)] #[serde(default)] struct Cover { url: String, size: String }
#[derive(Deserialize, Default, Debug)] #[serde(default)] struct Creator { entity: Box<Entity> }

impl Entity {
    pub fn name(&self) -> &str { self.decorations.identity.as_ref().map_or("", |i| &i.name) }
    pub fn artists(&self) -> String { self.decorations.creators.iter().map(|c| c.entity.name()).filter(|n| !n.is_empty()).collect::<Vec<_>>().join(", ") }
    pub fn ms(&self) -> f64 { self.decorations.playback.as_ref().map_or(0.0, |p| p.duration_ms) }
    pub fn cover(&self) -> Option<String> {
        let own = self.decorations.visual_identity.as_ref().map(|v| &v.cover).filter(|c| !c.is_empty());
        let c = match own { Some(c) => c, None => return self.decorations.parent.as_ref()?.entity.cover() };
        c.iter().find(|c| c.size == "default").or(c.first()).map(|c| c.url.clone())
    }
}

fn frame(op: u8, data: &[u8]) -> Vec<u8> {
    let mask = crate::win::random::<4>();
    let mut f = vec![0x80 | op];
    match data.len() {
        n if n < 126 => f.push(0x80 | n as u8),
        n if n < 65536 => { f.push(0x80 | 126); f.extend((n as u16).to_be_bytes()) }
        n => { f.push(0x80 | 127); f.extend((n as u64).to_be_bytes()) }
    }
    f.extend(mask);
    f.extend(data.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}
fn write(op: u8, data: &[u8]) -> bool { OUT.lock().unwrap().as_mut().is_some_and(|s| s.write_all(&frame(op, data)).is_ok()) }
/// Sends one JSON command. Returns false when the engine isn't connected.
pub fn send(json: &str) -> bool { write(1, json.as_bytes()) }
pub fn cmd(name: &str) -> bool { send(&format!(r#"{{"type":"command","command":"{name}"}}"#)) }
pub fn cmd_with(name: &str, field: &str, val: impl Into<serde_json::Value>) -> bool {
    send(&serde_json::json!({"type": "command", "command": name, field: val.into()}).to_string())
}

fn connect(port: u16) -> io::Result<TcpStream> {
    let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(3))?;
    s.set_nodelay(true)?;
    // The key only has to be 16 base64 bytes; this is a loopback link to a process we started.
    write!(s, "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: bXVybXVyLXBsYXllci0xMg==\r\nSec-WebSocket-Version: 13\r\n\r\n")?;
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    let (mut head, mut b) = (Vec::new(), [0u8; 1]);
    while !head.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut b)?;
        head.push(b[0]);
        if head.len() > 8192 { return Err(io::ErrorKind::InvalidData.into()); }
    }
    if !head.starts_with(b"HTTP/1.1 101") { return Err(io::ErrorKind::ConnectionRefused.into()); }
    s.set_read_timeout(None)?;
    Ok(s)
}

fn read_loop(s: TcpStream, post: &Post) -> io::Result<()> {
    let mut s = io::BufReader::with_capacity(4096, s);
    let mut msg = Vec::new();
    loop {
        let mut h = [0u8; 2];
        s.read_exact(&mut h)?;
        let n = match h[1] & 127 {
            126 => { let mut b = [0; 2]; s.read_exact(&mut b)?; u16::from_be_bytes(b) as u64 }
            127 => { let mut b = [0; 8]; s.read_exact(&mut b)?; u64::from_be_bytes(b) }
            n => n as u64,
        };
        if n > 4 << 20 { return Err(io::ErrorKind::InvalidData.into()); }
        let mut data = vec![0; n as usize];
        s.read_exact(&mut data)?;
        match h[0] & 15 {
            8 => return Ok(()),
            9 => { write(10, &data); }
            0..=2 => {
                msg.extend(data);
                if h[0] & 0x80 != 0 {
                    if let Ok(m) = serde_json::from_slice::<Msg>(&msg) { post.send(Ev::Player(m)); }
                    msg = Vec::new();
                }
            }
            _ => {}
        }
    }
}

/// Ties the engine's life to ours, so it never lingers after a crash.
fn tie(child: &Child) {
    static JOB: Mutex<usize> = Mutex::new(0);
    let mut job = JOB.lock().unwrap();
    unsafe {
        if *job == 0 {
            *job = CreateJobObjectW(std::ptr::null(), std::ptr::null()) as usize;
            let mut i: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            i.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(*job as _, JobObjectExtendedLimitInformation, &i as *const _ as _, std::mem::size_of_val(&i) as u32);
        }
        AssignProcessToJobObject(*job as _, child.as_raw_handle() as _);
    }
}

fn launch() -> Result<Child, String> {
    let exe = store::soloist_exe().ok_or("Soloist isn't installed yet.")?;
    let data = store::soloist_data();
    let _ = fs::create_dir_all(&data);
    for f in ["ws.port", "ws.addr"] { let _ = fs::remove_file(data.join(f)); }
    let c = Command::new(exe).arg("--device-name").arg(store::device_name()).args(["--ws", "127.0.0.1:0", "--cache-size", "200"])
        .arg("--data-dir").arg(&data).arg("--cache-dir").arg(store::dir().join("cache"))
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(NO_WINDOW).spawn()
        .map_err(|e| format!("Soloist wouldn't start: {e}"))?;
    tie(&c);
    Ok(c)
}

fn session(child: &mut Option<Child>, post: &Post) -> Result<(), String> {
    #[cfg(feature = "mock")]
    let fixed = std::env::var("MURMUR_WS").ok().and_then(|p| p.parse::<u16>().ok());
    #[cfg(not(feature = "mock"))]
    let fixed: Option<u16> = None;
    if fixed.is_none() { *child = Some(launch()?); }
    let end = Instant::now() + Duration::from_secs(20);
    let s = loop {
        let port = fixed.or_else(|| fs::read_to_string(store::soloist_data().join("ws.port")).ok()?.trim().parse().ok());
        if let Some(s) = port.and_then(|p| connect(p).ok()) { break s; }
        if STOP.load(Ordering::SeqCst) { return Ok(()); }
        if child.as_mut().is_some_and(|c| c.try_wait().ok().flatten().is_some()) { return Err("Soloist closed right after starting. Check the API key in Settings.".into()); }
        if Instant::now() > end { return Err("Soloist started but isn't answering.".into()); }
        std::thread::sleep(Duration::from_millis(150));
    };
    *OUT.lock().unwrap() = s.try_clone().ok();
    post.send(Ev::Engine(true));
    let _ = read_loop(s, post);
    Ok(())
}

pub fn start(post: Post) {
    if RUNNING.swap(true, Ordering::SeqCst) { return; }
    STOP.store(false, Ordering::SeqCst);
    crate::spawn(move || {
        let (mut fails, mut updated) = (0, false);
        while !STOP.load(Ordering::SeqCst) && fails < 4 {
            let (mut child, began) = (None, Instant::now());
            let r = session(&mut child, &post);
            *OUT.lock().unwrap() = None;
            post.send(Ev::Engine(false));
            let mut code = None;
            if let Some(mut c) = child {
                for _ in 0..10 { code = c.try_wait().ok().flatten().and_then(|s| s.code()); if code.is_some() { break; } std::thread::sleep(Duration::from_millis(50)); }
                let _ = c.kill();
                let _ = c.wait();
            }
            if STOP.load(Ordering::SeqCst) { break; }
            // Spotify's builds stop working after 90 days and exit with code 10.
            if code == Some(10) && !updated {
                updated = true;
                post.send(Ev::Toast("Updating Soloist\u{2026}".into()));
                if let Err(e) = api::install_soloist() { post.send(Ev::Toast(e)); break; }
                continue;
            }
            if let Err(e) = r { post.send(Ev::Toast(e)); }
            fails = if began.elapsed() > Duration::from_secs(60) { 0 } else { fails + 1 };
            std::thread::sleep(Duration::from_secs(1 << fails));
        }
        RUNNING.store(false, Ordering::SeqCst);
    });
}
/// Stops the engine and waits briefly for it to go.
pub fn stop() {
    STOP.store(true, Ordering::SeqCst);
    if let Some(s) = OUT.lock().unwrap().as_ref() { let _ = s.shutdown(std::net::Shutdown::Both); }
    for _ in 0..60 { if !RUNNING.load(Ordering::SeqCst) { break; } std::thread::sleep(Duration::from_millis(50)); }
}

/// Hands the key to Soloist through stdin, so it never shows up in a command line.
pub fn save_key(key: &str) -> Result<(), String> {
    let exe = store::soloist_exe().ok_or("Download Soloist first.")?;
    let data = store::soloist_data();
    let _ = fs::create_dir_all(&data);
    let mut c = Command::new(exe).arg("setup-api-key").arg("--data-dir").arg(data).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
        .creation_flags(NO_WINDOW).spawn().map_err(|e| e.to_string())?;
    let _ = writeln!(c.stdin.take().unwrap(), "{key}");
    for _ in 0..100 {
        if let Ok(Some(s)) = c.try_wait() {
            store::set_has_key(s.success());
            return if s.success() { Ok(()) } else { Err("Soloist didn't accept that key.".into()) };
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = c.kill();
    Err("Soloist didn't answer when saving the key.".into())
}
