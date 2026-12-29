//! Spotify Web API: sign-in (PKCE), library reads, choosing what to play.
use crate::{store, win::{self, esc, http, Reply}, Ev, Post};
use serde::Deserialize;
use std::{io::{Read, Write}, net::TcpListener, sync::{atomic::{AtomicBool, Ordering}, mpsc::Receiver, Arc, Mutex}, time::{Duration, Instant}};

pub const REDIRECT: &str = "http://127.0.0.1:43117/callback";
const SCOPES: &str = "playlist-read-private playlist-read-collaborative user-library-read user-read-playback-state user-modify-playback-state";
const SOLOIST_ZIP: &str = "https://soloist-builds.spotifycdn.com/soloist_release_windows_x86_64.zip";

#[derive(Clone, PartialEq, Debug)]
pub enum Source { Liked, Playlist(String), Search(String) }
pub struct Playlist { pub id: String, pub name: Box<str>, pub total: u32 }
pub struct Track { pub uri: Box<str>, pub name: Box<str>, pub artist: Box<str>, pub album: Box<str>, pub ms: u32, pub pos: u32 }

pub enum Req {
    Playlists,
    Tracks { src: Source, offset: u32 },
    PlayAt { playlist: String, pos: u32 },
    PlayUris(Vec<String>),
    Cover { uri: String, url: Option<String> },
}

#[derive(Default)]
pub struct Auth { access: String, until: Option<Instant> }
#[derive(Clone)]
pub struct Api { auth: Arc<Mutex<Auth>>, post: Post }

#[derive(Deserialize)] struct Tok { access_token: String, expires_in: u64, refresh_token: Option<String> }
#[derive(Deserialize)] struct Page<T> { items: Vec<Option<T>>, #[serde(default)] total: u32 }
#[derive(Deserialize)] struct Count { #[serde(default)] total: u32 }
#[derive(Deserialize)] struct PlObj { id: String, name: String, items: Option<Count> }
#[derive(Deserialize)] struct Named { name: Option<String> }
#[derive(Deserialize)] struct Img { url: String, width: Option<u32> }
#[derive(Deserialize)] struct Item { uri: String, name: Option<String>, #[serde(default)] duration_ms: u32, #[serde(default)] artists: Vec<Named>, album: Option<Named>, show: Option<Named> }
#[derive(Deserialize)] struct Row { item: Option<Item>, track: Option<Item> }
#[derive(Deserialize)] struct Found { tracks: Page<Item> }
#[derive(Deserialize)] struct Dev { id: Option<String>, name: String }
#[derive(Deserialize)] struct Devs { devices: Vec<Dev> }
#[derive(Deserialize)] struct Album { images: Vec<Img> }
#[derive(Deserialize)] struct Full { album: Option<Album>, #[serde(default)] artists: Vec<Named>, #[serde(default)] images: Vec<Img> }

fn base() -> String {
    #[cfg(feature = "mock")]
    if let Ok(b) = std::env::var("MURMUR_API") { if !b.is_empty() { return b; } }
    "https://api.spotify.com/v1".into()
}
fn accounts() -> String {
    #[cfg(feature = "mock")]
    if let Ok(b) = std::env::var("MURMUR_API") { if !b.is_empty() { return format!("{b}/accounts"); } }
    "https://accounts.spotify.com".into()
}
fn parse<'a, T: Deserialize<'a>>(b: &'a [u8]) -> Result<T, String> {
    serde_json::from_slice(b).map_err(|e| format!("Spotify sent something unexpected ({e})"))
}
fn b64url(d: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut o = String::new();
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() { o.push(A[(n >> (18 - 6 * i) & 63) as usize] as char); }
    }
    o
}
fn track(i: Item, pos: u32) -> Track {
    let artist = i.artists.iter().filter_map(|a| a.name.as_deref()).collect::<Vec<_>>().join(", ");
    let album = i.album.or(i.show).and_then(|a| a.name).unwrap_or_default();
    Track { uri: i.uri.into(), name: i.name.unwrap_or_default().into(), artist: artist.into(), album: album.into(), ms: i.duration_ms, pos }
}

impl Api {
    pub fn new(post: Post) -> Self { Api { auth: Default::default(), post } }
    pub fn forget(&self) { *self.auth.lock().unwrap() = Auth::default(); store::set_token(None); }

    fn token_call(&self, form: &str) -> Result<(), String> {
        let r = http("POST", &format!("{}/api/token", accounts()), "Content-Type: application/x-www-form-urlencoded", form.as_bytes(), None)?;
        if r.status == 400 && String::from_utf8_lossy(&r.body).contains("invalid_grant") {
            self.forget();
            self.post.send(Ev::SignedOut);
            return Err("Your Spotify sign-in expired. Please sign in again.".into());
        }
        if r.status != 200 { return Err(format!("Spotify refused the sign-in ({}). Check the Client ID.", r.status)); }
        let t: Tok = parse(&r.body)?;
        if let Some(rt) = &t.refresh_token { store::set_token(Some(rt)); }
        *self.auth.lock().unwrap() = Auth { access: t.access_token, until: Some(Instant::now() + Duration::from_secs(t.expires_in.saturating_sub(60))) };
        Ok(())
    }
    fn bearer(&self) -> Result<String, String> {
        {
            let a = self.auth.lock().unwrap();
            if a.until.is_some_and(|u| u > Instant::now()) { return Ok(a.access.clone()); }
        }
        let rt = store::token().ok_or("Sign in to Spotify first.")?;
        self.token_call(&format!("grant_type=refresh_token&refresh_token={}&client_id={}", esc(&rt), esc(&store::client_id())))?;
        Ok(self.auth.lock().unwrap().access.clone())
    }
    fn call(&self, method: &str, path: &str, body: &str) -> Result<Reply, String> {
        let mut tries = 0;
        loop {
            tries += 1;
            let hd = format!("Authorization: Bearer {}\r\nContent-Type: application/json", self.bearer()?);
            let r = http(method, &format!("{}{path}", base()), &hd, body.as_bytes(), None)?;
            match r.status {
                401 if tries < 3 => self.auth.lock().unwrap().until = None,
                429 if tries < 3 && r.retry_after <= 10 => std::thread::sleep(Duration::from_secs(r.retry_after.max(1))),
                429 => return Err("Spotify is limiting requests right now. Try again in a while.".into()),
                401 => return Err("Spotify rejected the sign-in. Sign in again from Settings.".into()),
                403 => return Err("Spotify said no. This needs a Premium account that owns the Client ID.".into()),
                _ => return Ok(r),
            }
        }
    }
    fn get(&self, path: &str) -> Result<Reply, String> {
        let r = self.call("GET", path, "")?;
        if r.status == 200 { Ok(r) } else { Err(format!("Spotify error {}", r.status)) }
    }

    fn playlists(&self) -> Result<(), String> {
        let (mut all, mut off) = (Vec::new(), 0);
        loop {
            let r = self.get(&format!("/me/playlists?limit=50&offset={off}"))?;
            let p: Page<PlObj> = parse(&r.body)?;
            let n = p.items.len() as u32;
            all.extend(p.items.into_iter().flatten().map(|o| Playlist { id: o.id, name: o.name.into(), total: o.items.map_or(0, |c| c.total) }));
            off += n;
            if n == 0 || off >= p.total { break; }
        }
        self.post.send(Ev::Playlists(all));
        Ok(())
    }

    fn tracks(&self, src: Source, offset: u32) -> Result<(), String> {
        let (items, next, total) = match &src {
            Source::Search(q) => {
                let r = self.get(&format!("/search?type=track&limit=10&offset={offset}&q={}", esc(q)))?;
                let p = parse::<Found>(&r.body)?.tracks;
                let n = p.items.len() as u32;
                // Search totals run into the thousands; a few pages are plenty.
                (p.items.into_iter().enumerate().filter_map(|(i, t)| Some(track(t?, offset + i as u32))).collect(), offset + n, if n == 0 { offset } else { p.total.min(50) })
            }
            _ => {
                let path = match &src {
                    Source::Playlist(id) => format!("/playlists/{id}/items?limit=100&offset={offset}&fields={}",
                        esc("total,items(item(uri,name,duration_ms,artists(name),album(name),show(name)))")),
                    _ => format!("/me/tracks?limit=50&offset={offset}"),
                };
                let r = self.call("GET", &path, "")?;
                if r.status == 404 || r.status != 200 {
                    self.post.send(Ev::Tracks { src, offset, items: vec![], next: 0, total: 0, note: Some(if r.status == 404 {
                        "Spotify doesn't share the track list for this playlist. Press Play to hear it.".into()
                    } else { format!("Spotify error {}", r.status) }) });
                    return Ok(());
                }
                let p: Page<Row> = parse(&r.body)?;
                let n = p.items.len() as u32;
                let v = p.items.into_iter().enumerate().filter_map(|(i, r)| { let r = r?; Some(track(r.item.or(r.track)?, offset + i as u32)) }).collect();
                (v, offset + n, if n == 0 { offset } else { p.total })
            }
        };
        self.post.send(Ev::Tracks { src, offset, items, next, total, note: None });
        Ok(())
    }

    fn device(&self) -> Result<String, String> {
        for i in 0..4 {
            let r = self.get("/me/player/devices")?;
            let d: Devs = parse(&r.body)?;
            if let Some(id) = d.devices.into_iter().find(|d| d.name == store::device_name()).and_then(|d| d.id) { return Ok(id); }
            if i == 0 { crate::soloist::send(r#"{"type":"command","command":"activate"}"#); }
            std::thread::sleep(Duration::from_millis(700));
        }
        Err(format!("Spotify can't see this player yet. Pick \u{201c}{}\u{201d} in the Spotify app's device list once.", store::device_name()))
    }
    fn play(&self, body: String, dev: &mut Option<String>) -> Result<(), String> {
        for _ in 0..2 {
            let id = match dev { Some(d) => d.clone(), None => { let d = self.device()?; *dev = Some(d.clone()); d } };
            let r = self.call("PUT", &format!("/me/player/play?device_id={}", esc(&id)), &body)?;
            if r.status < 300 { return Ok(()); }
            *dev = None;
            if r.status != 404 { return Err(format!("Spotify wouldn't play that ({})", r.status)); }
        }
        Err("Spotify lost track of this player. Try again in a moment.".into())
    }

    fn cover(&self, uri: String, url: Option<String>) -> Result<(), String> {
        let mut artist = String::new();
        let url = match url {
            Some(u) => match u.strip_prefix("spotify:image:") { Some(id) => format!("https://i.scdn.co/image/{id}"), None => u },
            None => {
                let mut p = uri.split(':').skip(1);
                let (Some(kind @ ("track" | "episode")), Some(id)) = (p.next(), p.next()) else { return Ok(()) };
                let r = self.get(&format!("/{kind}s/{id}"))?;
                let f: Full = parse(&r.body)?;
                artist = f.artists.into_iter().filter_map(|a| a.name).collect::<Vec<_>>().join(", ");
                let imgs = f.album.map_or(f.images, |a| a.images);
                match imgs.into_iter().min_by_key(|i| i.width.unwrap_or(300).abs_diff(300)) { Some(i) => i.url, None => return Ok(()) }
            }
        };
        let r = http("GET", &url, "", b"", None)?;
        if r.status == 200 { self.post.send(Ev::Cover { uri, artist, bytes: r.body }); }
        Ok(())
    }

    /// Runs library requests one at a time.
    pub fn run(self, rx: Receiver<Req>) {
        let mut dev = None;
        while let Ok(req) = rx.recv() {
            let r = match req {
                Req::Playlists => self.playlists(),
                Req::Tracks { src, offset } => {
                    let r = self.tracks(src.clone(), offset);
                    if let Err(e) = &r {
                        self.post.send(Ev::Tracks { src, offset, items: vec![], next: 0, total: 0, note: Some(e.clone()) });
                    }
                    Ok(())
                }
                Req::PlayAt { playlist, pos } => self.play(format!(r#"{{"context_uri":"spotify:playlist:{playlist}","offset":{{"position":{pos}}}}}"#), &mut dev),
                Req::PlayUris(u) => self.play(serde_json::json!({ "uris": u }).to_string(), &mut dev),
                Req::Cover { uri, url } => { let _ = self.cover(uri, url); Ok(()) }
            };
            if let Err(e) = r { self.post.send(Ev::Toast(e)); }
        }
    }

    pub fn sign_in(self) {
        static BUSY: AtomicBool = AtomicBool::new(false);
        if BUSY.swap(true, Ordering::SeqCst) { return self.post.send(Ev::Toast("Finish signing in from your browser.".into())); }
        crate::spawn(move || {
            let r = self.sign_in_flow();
            BUSY.store(false, Ordering::SeqCst);
            self.post.send(match r { Ok(()) => Ev::SignedIn, Err(e) => Ev::Toast(e) });
        });
    }
    fn sign_in_flow(&self) -> Result<(), String> {
        let l = TcpListener::bind("127.0.0.1:43117").map_err(|_| "Another program is using port 43117, so sign-in can't finish.")?;
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
        let (verifier, state) = (b64url(&win::random::<48>()), b64url(&win::random::<16>()));
        win::open_url(&format!("{}/authorize?client_id={}&response_type=code&redirect_uri={}&state={state}&scope={}&code_challenge_method=S256&code_challenge={}",
            accounts(), esc(&store::client_id()), esc(REDIRECT), esc(SCOPES), b64url(&win::sha256(verifier.as_bytes()))));
        #[cfg(feature = "mock")]
        let _ = std::fs::write(store::dir().join("state.txt"), format!("{state} {verifier} {}", b64url(&win::sha256(verifier.as_bytes()))));
        let end = Instant::now() + Duration::from_secs(300);
        while Instant::now() < end {
            let Ok((mut s, _)) = l.accept() else { std::thread::sleep(Duration::from_millis(150)); continue };
            let _ = s.set_nonblocking(false);
            let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]);
            let target = head.split(' ').nth(1).unwrap_or("");
            let q = target.strip_prefix("/callback?").unwrap_or("");
            let arg = |k: &str| q.split('&').find_map(|p| p.strip_prefix(k)?.strip_prefix('=')).unwrap_or("").to_string();
            if q.is_empty() || arg("state") != state {
                let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                continue;
            }
            let code = arg("code");
            let r = if code.is_empty() { Err("Sign-in was cancelled.".to_string()) } else {
                self.token_call(&format!("grant_type=authorization_code&code={code}&redirect_uri={}&client_id={}&code_verifier={verifier}", esc(REDIRECT), esc(&store::client_id())))
            };
            let msg = if r.is_ok() { "You're signed in. You can close this tab and go back to Murmur." } else { "Sign-in didn't work. Go back to Murmur and try again." };
            let page = format!("<!doctype html><meta charset=utf-8><title>Murmur</title><body style='font:18px Segoe UI,sans-serif;background:#16171d;color:#eceaf2;display:grid;place-items:center;height:90vh'><p>{msg}</p>");
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
            return r;
        }
        Err("Sign-in timed out. Try again.".into())
    }
}

/// Downloads Soloist from Spotify's own server and unpacks it with the tar.exe built into Windows.
pub fn install_soloist() -> Result<(), String> {
    let dir = store::dir().join("engine");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let zip = dir.join("soloist.zip");
    let mut f = std::fs::File::create(&zip).map_err(|e| e.to_string())?;
    let r = http("GET", SOLOIST_ZIP, "", b"", Some(&mut f))?;
    drop(f);
    if r.status != 200 { return Err(format!("The Soloist download failed ({})", r.status)); }
    let tar = std::path::Path::new(&std::env::var("SystemRoot").unwrap_or("C:\\Windows".into())).join("System32\\tar.exe");
    use std::os::windows::process::CommandExt;
    let ok = std::process::Command::new(tar).arg("-xf").arg(&zip).arg("-C").arg(&dir).creation_flags(0x0800_0000).status().is_ok_and(|s| s.success());
    let _ = std::fs::remove_file(&zip);
    if ok && store::soloist_exe().is_some() { Ok(()) } else { Err("Couldn't unpack Soloist.".into()) }
}
