#![windows_subsystem = "windows"]
//! Murmur: a small native player for your own Spotify account.
//! Sound comes from Soloist, Spotify's engine; the library comes from the Web API.
mod api;
mod gfx;
mod soloist;
mod store;
mod win;

use api::{Api, Playlist, Req, Source, Track};
use gfx::*;
use std::{cell::RefCell, ptr::{null, null_mut}, sync::mpsc::{channel, Sender}, time::{SystemTime, UNIX_EPOCH}};
use win::wide;
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::*, System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

pub enum Ev {
    Playlists(Vec<Playlist>),
    Tracks { src: Source, offset: u32, items: Vec<Track>, next: u32, total: u32, note: Option<String> },
    Cover { uri: String, artist: String, bytes: Vec<u8> },
    Player(soloist::Msg),
    Engine(bool),
    SignedIn, SignedOut, Installed(Result<(), String>), KeySaved(Result<(), String>),
    Toast(String),
}
/// Hands events from worker threads to the window.
#[derive(Clone)]
pub struct Post(usize);
impl Post {
    pub fn send(&self, e: Ev) {
        let p = Box::into_raw(Box::new(e));
        unsafe { if PostMessageW(self.0 as HWND, WM_EVENT, 0, p as isize) == 0 { drop(Box::from_raw(p)); } }
    }
}
pub fn spawn(f: impl FnOnce() + Send + 'static) { let _ = std::thread::Builder::new().stack_size(256 << 10).spawn(f); }

const WM_EVENT: u32 = WM_APP + 1;
const WM_SUBMIT: u32 = WM_APP + 2;
const TICK: usize = 1;
const TOAST: usize = 2;
const SIDE_W: i32 = 232;
const BAR_H: i32 = 92;
const HEAD_H: i32 = 108;
const ROW: i32 = 40;
const PL_TOP: i32 = 128;
const PL_ROW: i32 = 34;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    None, Liked, Playlist(usize), Track(usize), PlayAll, Toggle, Prev, Next, Shuffle, Repeat, Seek, Volume, Scroll, OpenSpotify, Settings,
    Install, KeyPage, SaveKey, Dash, CopyUri, SignIn, Disconnect, Done,
}
#[derive(Default)]
struct Now { uri: String, name: String, artist: String, ms: f64 }

struct App {
    hwnd: HWND, dpi: i32, fonts: Fonts, tx: Sender<Req>, api: Api, post: Post,
    search: HWND, id_box: HWND, key_box: HWND,
    setup: bool, signed_in: bool, installed: bool, has_key: bool, busy: bool, engine: bool, paired: bool,
    lists: Vec<Playlist>, side_scroll: i32,
    src: Source, tracks: Vec<Track>, next: u32, total: u32, loading: bool, note: Option<String>, scroll: i32, sel: usize,
    now: Now, cover: Option<Cover>, playing: bool, pos: f64, at: f64, shuffle: bool, repeat: u8, vol: i32,
    toast: Option<String>, hits: Vec<(RECT, Act)>, hover: Act, drag: Act, drag_x: f64, keys: bool,
}

thread_local! { static APP: RefCell<Option<App>> = const { RefCell::new(None) }; }

fn epoch() -> f64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0) }
fn clock(ms: f64) -> String { let s = (ms / 1000.0) as u32; if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) } }
fn rc(x: i32, y: i32, w: i32, h: i32) -> RECT { RECT { left: x, top: y, right: x + w, bottom: y + h } }
fn inside(r: &RECT, x: i32, y: i32) -> bool { x >= r.left && x < r.right && y >= r.top && y < r.bottom }
fn edit_text(h: HWND) -> String {
    let mut b = [0u16; 1024];
    let n = unsafe { GetWindowTextW(h, b.as_mut_ptr(), 1024) };
    String::from_utf16_lossy(&b[..n as usize]).trim().to_string()
}

impl App {
    fn px(&self, v: i32) -> i32 { v * self.dpi / 96 }
    fn size(&self) -> (i32, i32) { let mut r = rc(0, 0, 0, 0); unsafe { GetClientRect(self.hwnd, &mut r); } (r.right, r.bottom) }
    fn redraw(&self) { unsafe { InvalidateRect(self.hwnd, null(), 0); } }
    fn redraw_bar(&self) { let (w, h) = self.size(); let b = self.px(BAR_H); unsafe { InvalidateRect(self.hwnd, &rc(0, h - b, w, b), 0); } }
    fn say(&mut self, s: impl Into<String>) { self.toast = Some(s.into()); unsafe { SetTimer(self.hwnd, TOAST, 7000, None); } self.redraw(); }
    fn position(&self) -> f64 { let p = if self.playing { self.pos + (epoch() - self.at).max(0.0) } else { self.pos }; if self.now.ms > 0.0 { p.clamp(0.0, self.now.ms) } else { p.max(0.0) } }
    fn ready(&self) -> bool { self.installed && self.has_key && self.signed_in }

    fn open(&mut self, src: Source) {
        self.src = src;
        self.tracks = Vec::new();
        (self.next, self.total, self.scroll, self.sel, self.note) = (0, 0, 0, usize::MAX, None);
        self.load();
    }
    fn load(&mut self) { self.loading = true; let _ = self.tx.send(Req::Tracks { src: self.src.clone(), offset: self.next }); self.redraw(); }
    fn list_h(&self) -> i32 { self.size().1 - self.px(BAR_H + HEAD_H) }
    fn max_scroll(&self) -> i32 { (self.tracks.len() as i32 * self.px(ROW) - self.list_h()).max(0) }
    fn scroll_to(&mut self, y: i32) {
        self.scroll = y.clamp(0, self.max_scroll());
        if !self.loading && self.next < self.total && self.scroll + self.list_h() * 2 > self.max_scroll() { self.load(); }
        self.redraw();
    }
    fn title(&self) -> (String, String) {
        let n = |t: u32| if t == 1 { "1 song".to_string() } else { format!("{t} songs") };
        match &self.src {
            Source::Liked => ("Liked songs".into(), if self.total > 0 { n(self.total) } else { String::new() }),
            Source::Playlist(id) => { let p = self.lists.iter().find(|p| p.id == *id); (p.map_or(String::new(), |p| p.name.to_string()), p.map_or(String::new(), |p| n(p.total.max(self.total)))) }
            Source::Search(q) => (format!("\u{201c}{q}\u{201d}"), "Search results from Spotify".into()),
        }
    }
    fn refresh_state(&mut self) {
        self.installed = store::soloist_exe().is_some() || cfg!(feature = "mock");
        self.has_key = store::has_key();
        self.signed_in = store::signed_in();
        if self.installed && self.has_key { soloist::start(self.post.clone()); }
        if self.signed_in && self.lists.is_empty() { let _ = self.tx.send(Req::Playlists); let s = self.src.clone(); self.open(s); }
    }

    fn play_track(&mut self, i: usize) {
        let Some(t) = self.tracks.get(i) else { return };
        if t.uri.starts_with("spotify:local:") { return self.say("Local files only play in the official app."); }
        self.sel = i;
        let r = match &self.src {
            Source::Playlist(id) => Req::PlayAt { playlist: id.clone(), pos: t.pos },
            Source::Search(_) => Req::PlayUris(vec![t.uri.to_string()]),
            Source::Liked => Req::PlayUris(self.tracks[i..].iter().filter(|t| !t.uri.starts_with("spotify:local:")).take(100).map(|t| t.uri.to_string()).collect()),
        };
        let _ = self.tx.send(r);
        self.redraw();
    }
    fn need(&mut self, ok: bool) { if !ok { self.say(if self.engine { "That didn't go through. Try again." } else { "The player engine isn't running yet." }); } }
    fn toggle(&mut self) { let ok = soloist::cmd(if self.playing { "pause" } else { "play" }); self.need(ok); }

    fn act(&mut self, a: Act) {
        match a {
            Act::Liked => self.open(Source::Liked),
            Act::Playlist(i) => if let Some(p) = self.lists.get(i) { let s = Source::Playlist(p.id.clone()); self.open(s) },
            Act::Track(i) => { self.sel = i; self.redraw() }
            Act::PlayAll => match &self.src {
                Source::Playlist(id) => { let u = format!("spotify:playlist:{id}"); let ok = soloist::cmd_with("play", "uri", u); self.need(ok) }
                _ => self.play_track(0),
            },
            Act::Toggle => self.toggle(),
            Act::Prev => { let ok = soloist::cmd("skip_prev"); self.need(ok) }
            Act::Next => { let ok = soloist::cmd("skip_next"); self.need(ok) }
            Act::Shuffle => { let ok = soloist::cmd_with("set_shuffle", "enabled", !self.shuffle); self.need(ok) }
            Act::Repeat => {
                // off -> all -> one -> off; Soloist keeps the two repeat switches separate.
                let ok = match self.repeat {
                    0 => soloist::cmd_with("set_repeat_context", "enabled", true),
                    1 => soloist::cmd_with("set_repeat_track", "enabled", true),
                    _ => soloist::cmd_with("set_repeat_track", "enabled", false) && soloist::cmd_with("set_repeat_context", "enabled", false),
                };
                self.need(ok)
            }
            Act::OpenSpotify => { let mut p = self.now.uri.split(':').skip(1); if let (Some(k), Some(id)) = (p.next(), p.next()) { win::open_url(&format!("https://open.spotify.com/{k}/{id}")) } }
            Act::Settings => { self.setup = true; self.redraw() }
            Act::Done => { self.setup = false; self.redraw() }
            Act::Install => if !self.busy {
                self.busy = true;
                let p = self.post.clone();
                spawn(move || { soloist::stop(); p.send(Ev::Installed(api::install_soloist())) });
                self.redraw()
            },
            Act::KeyPage => win::open_url("https://developer.spotify.com/dashboard/soloist"),
            Act::Dash => win::open_url("https://developer.spotify.com/dashboard/create"),
            Act::CopyUri => { win::copy_text(self.hwnd, api::REDIRECT); self.say("Copied.") }
            Act::SaveKey => {
                let k = edit_text(self.key_box);
                if k.is_empty() || !k.bytes().all(|b| b.is_ascii_graphic()) { return self.say("Paste your Soloist key first."); }
                let p = self.post.clone();
                spawn(move || { soloist::stop(); p.send(Ev::KeySaved(soloist::save_key(&k))) });
            }
            Act::SignIn => {
                let id = edit_text(self.id_box);
                if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) { return self.say("The Client ID is the 32-character code on your app's page."); }
                store::set_client_id(&id);
                self.api.clone().sign_in();
            }
            Act::Disconnect => {
                self.api.forget();
                self.lists = Vec::new();
                self.open(Source::Liked);
                self.now = Now::default();
                self.cover = None;
                self.has_key = false;
                self.signed_in = false;
                spawn(|| { soloist::stop(); store::set_has_key(false); let _ = std::fs::remove_dir_all(store::soloist_data()); let _ = std::fs::remove_dir_all(store::dir().join("cache")); let _ = std::fs::remove_file(store::dir().join("client_id.txt")); });
                self.say("Disconnected. Your sign-in and key were deleted from this PC.")
            }
            _ => {}
        }
    }

    fn event(&mut self, e: Ev) {
        match e {
            Ev::Playlists(l) => self.lists = l,
            Ev::Tracks { src, offset, items, next, total, note } => {
                if src != self.src || offset != self.next { return; }
                self.loading = false;
                self.tracks.extend(items);
                self.tracks.shrink_to_fit();
                (self.next, self.total, self.note) = (next, total, note);
                let y = self.scroll;
                self.scroll_to(y);
            }
            Ev::Cover { uri, artist, bytes } => if uri == self.now.uri { if self.now.artist.is_empty() { self.now.artist = artist; } self.cover = Cover::decode(&bytes, self.px(60)); },
            Ev::Engine(on) => { self.engine = on; if !on { self.pos = self.position(); self.playing = false; self.media_keys(); } }
            Ev::SignedIn => { self.lists.clear(); self.refresh_state(); if self.ready() && self.paired { self.setup = false; } self.say("Signed in to Spotify.") }
            Ev::SignedOut => { self.signed_in = false; self.setup = true; }
            Ev::Installed(r) => { self.busy = false; self.refresh_state(); if let Err(e) = r { self.say(e) } }
            Ev::KeySaved(r) => { self.refresh_state(); match r { Ok(()) => self.say("Key saved."), Err(e) => self.say(e) } }
            Ev::Toast(s) => self.say(s),
            Ev::Player(m) => self.player(m),
        }
        self.redraw();
    }

    fn player(&mut self, m: soloist::Msg) {
        if let Some(l) = m.logged_in {
            if l && !self.paired && self.setup && self.ready() { self.setup = false; }
            self.paired = l;
        }
        if m.kind == "error" { if let Some(t) = m.message { self.say(format!("Soloist: {t}")); } return; }
        if let Some(i) = m.item {
            if i.uri != self.now.uri {
                self.cover = None;
                let _ = self.tx.send(Req::Cover { uri: i.uri.clone(), url: i.cover() });
                (self.pos, self.at) = (0.0, epoch());
            }
            // Soloist may leave the artist out, so fall back to the row we already have.
            let row = self.tracks.iter().find(|t| *t.uri == *i.uri);
            let pick = |a: String, b: Option<&str>| if a.is_empty() { b.unwrap_or("").to_string() } else { a };
            self.now = Now {
                name: pick(i.name().into(), row.map(|t| &*t.name)), artist: pick(i.artists(), row.map(|t| &*t.artist)),
                ms: if i.ms() > 0.0 { i.ms() } else { row.map_or(0.0, |t| t.ms as f64) }, uri: i.uri,
            };
        }
        if let Some(s) = m.status {
            (self.pos, self.at) = (self.position(), epoch());
            self.playing = s == "playing";
        }
        if let Some(p) = m.position {
            (self.pos, self.at) = (p.position_ms, if p.timestamp_ms > 0.0 { p.timestamp_ms } else { epoch() });
        }
        if let (Some(v), false) = (m.volume, self.drag == Act::Volume) { self.vol = v as i32; }
        if let Some(o) = m.options { self.shuffle = o.shuffle; self.repeat = match o.repeat.as_str() { "context" => 1, "track" => 2, _ => 0 }; }
        self.media_keys();
        self.tick();
    }
    /// Takes the keyboard's media keys only while there is something to control.
    fn media_keys(&mut self) {
        let want = self.engine && !self.now.uri.is_empty();
        if want == self.keys { return; }
        self.keys = want;
        for (i, k) in [VK_MEDIA_PLAY_PAUSE, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PREV_TRACK].into_iter().enumerate() {
            unsafe { if want { RegisterHotKey(self.hwnd, i as i32 + 1, MOD_NOREPEAT, k as u32); } else { UnregisterHotKey(self.hwnd, i as i32 + 1); } }
        }
    }
    /// The once-a-second repaint only runs while music plays in a visible window.
    fn tick(&self) { unsafe { if self.playing && IsIconic(self.hwnd) == 0 { SetTimer(self.hwnd, TICK, 1000, None); } else { KillTimer(self.hwnd, TICK); } } }

    fn paint(&mut self) {
        unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(self.hwnd, &mut ps);
            let (w, h) = self.size();
            if w > 0 && h > 0 {
                // The back buffer lives only for this paint, so an idle window holds no pixels.
                let (mem, bmp) = (CreateCompatibleDC(dc), CreateCompatibleBitmap(dc, w, h));
                let old = SelectObject(mem, bmp);
                self.hits.clear();
                let fonts = std::mem::replace(&mut self.fonts, Fonts { small: null_mut(), body: null_mut(), bold: null_mut(), title: null_mut() });
                {
                    let c = Canvas::new(mem, &fonts, self.dpi);
                    c.fill(rc(0, 0, w, h), BG);
                    if self.setup { self.draw_setup(&c, w, h); } else { self.draw_list(&c, w, h); self.draw_side(&c, h); }
                    self.draw_bar(&c, w, h);
                    self.draw_toast(&c, w, h);
                }
                self.fonts = fonts;
                let r = ps.rcPaint;
                BitBlt(dc, r.left, r.top, r.right - r.left, r.bottom - r.top, mem, r.left, r.top, SRCCOPY);
                SelectObject(mem, old);
                DeleteObject(bmp);
                DeleteDC(mem);
            }
            EndPaint(self.hwnd, &ps);
        }
    }
    fn hit(&mut self, r: RECT, a: Act) -> bool { self.hits.push((r, a)); self.hover == a }

    fn draw_side(&mut self, c: &Canvas, h: i32) {
        let p = |v| self.px(v);
        let (w, bottom, top, rh, pad) = (p(SIDE_W), h - p(BAR_H), p(PL_TOP), p(PL_ROW), p(20));
        c.fill(rc(0, 0, w, bottom), SIDE);
        let max = (self.lists.len() as i32 * rh - (bottom - top)).max(0);
        self.side_scroll = self.side_scroll.clamp(0, max);
        for i in (self.side_scroll / rh) as usize..self.lists.len() {
            let y = top + i as i32 * rh - self.side_scroll;
            if y > bottom { break; }
            let r = RECT { left: 0, top: y.max(top), right: w, bottom: (y + rh).min(bottom) };
            let hov = self.hit(r, Act::Playlist(i));
            let on = self.src == Source::Playlist(self.lists[i].id.clone());
            if on || hov { c.fill(rc(0, y, w, rh), HOVER); }
            c.line(&self.lists[i].name, rc(pad, y, w - pad * 2, rh), c.f.body, if on { ACCENT } else { TEXT });
        }
        let p = |v| self.px(v);
        c.fill(rc(0, 0, w, top), SIDE);
        c.round(rc(p(12), p(14), w - p(24), p(36)), p(8), FIELD);
        c.icon(Icon::Search, p(30), p(32), DIM);
        let (r, on) = (rc(0, p(62), w, p(34)), self.src == Source::Liked);
        let (th, lh) = (p(100), p(24));
        if self.hit(r, Act::Liked) || on { c.fill(r, HOVER); }
        c.line("Liked songs", rc(pad, r.top, w - pad * 2, r.bottom - r.top), c.f.bold, if on { ACCENT } else { TEXT });
        c.line("Playlists", rc(pad, th, w - pad * 2, lh), c.f.small, DIM);
    }

    fn draw_list(&mut self, c: &Canvas, w: i32, h: i32) {
        let p = |v| self.px(v);
        let (x, top, bottom, rh) = (p(SIDE_W), p(HEAD_H), h - p(BAR_H), p(ROW));
        let (l, right, time_w) = (x + p(28), w - p(28), p(56));
        let cols = right - time_w - l;
        let wide_enough = cols > p(560);
        let (tw, aw) = if wide_enough { (cols * 42 / 100, cols * 30 / 100) } else { (cols * 58 / 100, cols * 42 / 100) };
        let gap = p(16);
        for i in (self.scroll / rh) as usize..self.tracks.len() {
            let y = top + i as i32 * rh - self.scroll;
            if y > bottom { break; }
            let hov = self.hit(RECT { left: x, top: y.max(top), right: w - self.px(12), bottom: (y + rh).min(bottom) }, Act::Track(i));
            let t = &self.tracks[i];
            let on = *t.uri == *self.now.uri;
            if hov || self.sel == i { c.round(rc(l - gap, y, right - l + gap * 2, rh), self.px(6), HOVER); }
            c.line(&t.name, rc(l, y, tw - gap, rh), c.f.body, if on { ACCENT } else { TEXT });
            c.line(&t.artist, rc(l + tw, y, aw - gap, rh), c.f.body, DIM);
            if wide_enough { c.line(&t.album, rc(l + tw + aw, y, cols - tw - aw - gap, rh), c.f.body, DIM); }
            c.text(&clock(t.ms as f64), rc(right - time_w, y, time_w, rh), c.f.body, DIM, DT_SINGLELINE | DT_VCENTER | DT_RIGHT);
        }
        let p = |v| self.px(v);
        c.fill(rc(x, 0, w - x, top), BG);
        let (name, sub) = self.title();
        c.line(&name, rc(l, p(22), right - l - p(130), p(38)), c.f.title, TEXT);
        c.line(&sub, rc(l, p(62), right - l - p(130), p(20)), c.f.small, DIM);
        let b = rc(right - p(104), p(32), p(104), p(38));
        let empty = if self.tracks.is_empty() { Some(match (&self.note, self.loading) { (Some(n), _) => n.clone(), (_, true) => "Loading\u{2026}".into(), _ => "Nothing here yet.".to_string() }) } else { None };
        if let Some(s) = empty { c.text(&s, rc(l, top + p(16), right - l, p(80)), c.f.body, DIM, DT_WORDBREAK); }
        if !matches!(self.src, Source::Search(_)) { self.button(c, b, "Play", Act::PlayAll, true); }
        let (max, lh) = (self.max_scroll(), bottom - top);
        if max > 0 {
            let bar = (lh * lh / (max + lh)).max(self.px(32));
            let y = top + (lh - bar) * self.scroll / max;
            let hov = self.hit(rc(w - self.px(12), top, self.px(12), lh), Act::Scroll);
            c.round(rc(w - self.px(8), y, self.px(5), bar), self.px(2), if hov || self.drag == Act::Scroll { DIM } else { LINE });
        }
    }

    fn button(&mut self, c: &Canvas, r: RECT, s: &str, a: Act, main: bool) {
        let hov = self.hit(r, a);
        c.round(r, self.px(8), match (main, hov) { (true, false) => ACCENT, (true, true) => 0xB7BFFF, (_, true) => LINE, _ => FIELD });
        c.text(s, r, c.f.bold, if main { SIDE } else { TEXT }, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
    }

    fn draw_bar(&mut self, c: &Canvas, w: i32, h: i32) {
        let k = self.dpi;
        let p = |v: i32| v * k / 96;
        let top = h - p(BAR_H);
        c.fill(rc(0, top, w, p(BAR_H)), BAR);
        let side = (w * 30 / 100).min(p(320));
        let art = p(60);
        if !self.now.uri.is_empty() {
            let area = rc(0, top, side, p(BAR_H));
            let hov = self.hit(area, Act::OpenSpotify);
            match &self.cover { Some(i) => c.image(i, p(16), top + p(16), art), None => c.fill(rc(p(16), top + p(16), art, art), FIELD) }
            let (x, tw) = (p(88), side - p(88));
            c.line(&self.now.name, rc(x, top + p(15), tw, p(22)), c.f.bold, TEXT);
            c.line(&self.now.artist, rc(x, top + p(36), tw, p(20)), c.f.small, DIM);
            c.line("Open in Spotify", rc(x, top + p(57), tw, p(18)), c.f.small, if hov { ACCENT } else { DIM });
        } else {
            let s = if !self.engine { "Player engine is off" } else if self.paired { "Nothing playing" } else { "Not paired with Spotify yet" };
            c.line(s, rc(p(20), top, side - p(20), p(BAR_H)), c.f.body, DIM);
        }
        let cx = w / 2;
        let y = top + p(30);
        let rep = [Icon::Repeat, Icon::Repeat, Icon::RepeatOne][self.repeat as usize];
        for (dx, i, a, on) in [(-92, Icon::Shuffle, Act::Shuffle, self.shuffle), (-48, Icon::Prev, Act::Prev, false), (48, Icon::Next, Act::Next, false), (92, rep, Act::Repeat, self.repeat > 0)] {
            let hov = self.hit(rc(cx + p(dx) - p(18), y - p(18), p(36), p(36)), a);
            c.icon(i, cx + p(dx), y, if on { ACCENT } else if hov { TEXT } else { DIM });
        }
        let r = rc(cx - p(20), y - p(20), p(40), p(40));
        let hov = self.hit(r, Act::Toggle);
        c.round(r, p(20), if hov { 0xFFFFFF } else { TEXT });
        c.icon(if self.playing { Icon::Pause } else { Icon::Play }, cx, y, BAR);
        // Seek bar
        let sw = (w - side * 2 - p(120)).clamp(p(80), p(520));
        let (sx, sy) = (cx - sw / 2, top + p(68));
        let pos = if self.drag == Act::Seek { self.drag_x * self.now.ms } else { self.position() };
        let f = if self.now.ms > 0.0 { pos / self.now.ms } else { 0.0 };
        let hov = self.hit(rc(sx, sy - p(10), sw, p(20)), Act::Seek);
        self.slider(c, sx, sy, sw, f, hov);
        c.text(&clock(pos), rc(sx - p(60), sy - p(10), p(50), p(20)), c.f.small, DIM, DT_SINGLELINE | DT_VCENTER | DT_RIGHT);
        c.line(&clock(self.now.ms), rc(sx + sw + p(10), sy - p(10), p(50), p(20)), c.f.small, DIM);
        // Volume and settings
        let gx = w - p(32);
        let hov = self.hit(rc(gx - p(16), top + p(30), p(32), p(32)), Act::Settings);
        c.icon(Icon::Gear, gx, top + p(46), if hov { TEXT } else { DIM });
        let (vw, vx) = (p(90), gx - p(28) - p(90));
        let hov = self.hit(rc(vx, top + p(36), vw, p(20)), Act::Volume);
        self.slider(c, vx, top + p(46), vw, self.vol as f64 / 100.0, hov);
        c.icon(Icon::Speaker, vx - p(18), top + p(46), DIM);
    }
    fn slider(&self, c: &Canvas, x: i32, y: i32, w: i32, f: f64, hot: bool) {
        let p = |v| self.px(v);
        let fill = (w as f64 * f.clamp(0.0, 1.0)) as i32;
        c.round(rc(x, y - p(2), w, p(4)), p(2), LINE);
        if fill > p(3) { c.round(rc(x, y - p(2), fill, p(4)), p(2), if hot { ACCENT } else { TEXT }); }
        if hot { c.round(rc(x + fill - p(6), y - p(6), p(12), p(12)), p(6), TEXT); }
    }
    fn draw_toast(&mut self, c: &Canvas, w: i32, h: i32) {
        let Some(t) = self.toast.clone() else { return };
        let p = |v| self.px(v);
        let tw = (w - p(40)).min(p(620));
        let r = rc((w - tw) / 2, h - p(BAR_H + 56), tw, p(42));
        c.round(r, p(8), LINE);
        c.text(&t, rc(r.left + p(14), r.top, tw - p(28), p(42)), c.f.body, TEXT, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_CENTER);
    }

    fn setup_x(&self, w: i32) -> i32 { ((w - self.px(660)) / 2).max(self.px(20)) }
    fn draw_setup(&mut self, c: &Canvas, w: i32, _h: i32) {
        let k = self.dpi;
        let p = |v: i32| v * k / 96;
        let (x, cw) = (self.setup_x(w), p(660));
        c.line("Set up Murmur", rc(x, p(20), cw, p(38)), c.f.title, TEXT);
        let step = |y: i32, n: &str, done: bool, t: &str| {
            c.round(rc(x, p(y), p(24), p(24)), p(12), if done { ACCENT } else { FIELD });
            c.text(if done { "\u{2713}" } else { n }, rc(x, p(y), p(24), p(24)), c.f.bold, if done { SIDE } else { TEXT }, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            c.line(t, rc(x + p(36), p(y), cw - p(36), p(24)), c.f.bold, TEXT);
        };
        let note = |y: i32, t: &str| c.text(t, rc(x + p(36), p(y), cw - p(36), p(40)), c.f.small, DIM, DT_WORDBREAK);
        let field = |y: i32| c.round(rc(x + p(36), p(y), p(330), p(36)), p(8), FIELD);
        step(76, "1", self.installed && self.has_key, "Get the sound engine");
        note(102, "Soloist is Spotify's own small player. Murmur downloads it from Spotify, then needs your free key (Premium only).");
        field(180);
        step(240, "2", self.signed_in, "Connect your library");
        note(266, "Create an app on Spotify's page with any name, tick Web API, and paste in the redirect address. Then copy its Client ID here.");
        field(344);
        step(404, "3", self.paired, "Pair once");
        note(430, &format!("Play something in the Spotify app on this PC or a phone on the same Wi-Fi, open its device list, and pick \u{201c}{}\u{201d}. After that you don't need the Spotify app open. If Windows asks about network access, allow it.", store::device_name()));
        let (b, h) = (x + p(36), p(36));
        let s = if self.busy { "Downloading\u{2026}" } else if self.installed { "Download again" } else { "Download Soloist" };
        self.button(c, rc(b, p(138), p(160), h), s, Act::Install, !self.installed);
        self.button(c, rc(b + p(170), p(138), p(160), h), "Get my key", Act::KeyPage, self.installed && !self.has_key);
        self.button(c, rc(b + p(340), p(180), p(100), h), "Save key", Act::SaveKey, false);
        self.button(c, rc(b, p(302), p(160), h), "Create the app", Act::Dash, !self.signed_in);
        self.button(c, rc(b + p(170), p(302), p(210), h), "Copy redirect address", Act::CopyUri, false);
        self.button(c, rc(b + p(340), p(344), p(100), h), "Sign in", Act::SignIn, false);
        if self.signed_in || self.has_key { self.button(c, rc(b, p(492), p(180), h), "Disconnect account", Act::Disconnect, false); }
        if self.ready() { self.button(c, rc(b + p(190), p(492), p(140), h), "Open player", Act::Done, true); }
    }

    fn at(&self, x: i32, y: i32) -> Act { self.hits.iter().rev().find(|(r, _)| inside(r, x, y)).map_or(Act::None, |h| h.1) }
    fn drag_to(&mut self, x: i32, y: i32) {
        let Some(r) = self.hits.iter().find(|h| h.1 == self.drag).map(|h| h.0) else { return };
        let f = ((x - r.left) as f64 / (r.right - r.left).max(1) as f64).clamp(0.0, 1.0);
        match self.drag {
            Act::Seek => { self.drag_x = f; self.redraw_bar() }
            Act::Volume => { let v = (f * 100.0).round() as i32; if v != self.vol { self.vol = v; soloist::cmd_with("set_volume", "volume", v); self.redraw_bar() } }
            Act::Scroll => { let g = (y - r.top) as f64 / (r.bottom - r.top).max(1) as f64; self.scroll_to((g * self.max_scroll() as f64) as i32) }
            _ => {}
        }
    }
    fn key(&mut self, k: u16) {
        let last = self.tracks.len().saturating_sub(1);
        let cur = if self.sel > last { None } else { Some(self.sel) };
        match k {
            VK_SPACE => self.toggle(),
            VK_RETURN => if let Some(i) = cur { self.play_track(i) },
            VK_DOWN | VK_UP if !self.tracks.is_empty() => {
                self.sel = match (cur, k) { (None, _) => 0, (Some(i), VK_DOWN) => (i + 1).min(last), (Some(i), _) => i.saturating_sub(1) };
                let (y, rh, lh) = (self.sel as i32 * self.px(ROW), self.px(ROW), self.list_h());
                let s = if y < self.scroll { y } else if y + rh > self.scroll + lh { y + rh - lh } else { self.scroll };
                self.scroll_to(s)
            }
            VK_NEXT => self.scroll_to(self.scroll + self.list_h()),
            VK_PRIOR => self.scroll_to(self.scroll - self.list_h()),
            _ => {}
        }
    }
}

fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> { APP.with(|a| a.try_borrow_mut().ok()?.as_mut().map(f)) }

/// Shows and places the text boxes. Runs with the app state released, because Windows calls back into the window here.
fn place_edits() {
    let Some((s, i, k, setup, dpi, x, font)) = with(|a| (a.search, a.id_box, a.key_box, a.setup, a.dpi, a.setup_x(a.size().0), a.fonts.body)) else { return };
    let p = |v: i32| v * dpi / 96;
    unsafe {
        for (h, show, l, t, w) in [(s, !setup, p(46), p(22), p(SIDE_W - 64)), (k, setup, x + p(48), p(188), p(306)), (i, setup, x + p(48), p(352), p(306))] {
            if SendMessageW(h, WM_GETFONT, 0, 0) != font as isize { SendMessageW(h, WM_SETFONT, font as usize, 1); }
            SetWindowPos(h, null_mut(), l, t, w, p(20), SWP_NOZORDER | SWP_NOACTIVATE | if show { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW });
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = ((lp & 0xFFFF) as i16 as i32, (lp >> 16 & 0xFFFF) as i16 as i32);
    match msg {
        WM_EVENT => {
            let e = *Box::from_raw(lp as *mut Ev);
            with(|a| a.event(e));
            place_edits();
        }
        WM_PAINT => { if with(|a| a.paint()).is_none() { return DefWindowProcW(hwnd, msg, wp, lp); } }
        WM_ERASEBKGND => return 1,
        WM_SIZE => { place_edits(); with(|a| { a.tick(); let s = a.scroll; a.scroll_to(s) }); }
        WM_DPICHANGED => {
            // Keep the old fonts alive until the text boxes have moved to the new ones.
            let old = with(|a| { a.dpi = (wp & 0xFFFF) as i32; a.cover = None; if !a.now.uri.is_empty() { let _ = a.tx.send(Req::Cover { uri: a.now.uri.clone(), url: None }); } std::mem::replace(&mut a.fonts, Fonts::new((wp & 0xFFFF) as i32)) });
            let r = &*(lp as *const RECT);
            SetWindowPos(hwnd, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            place_edits();
            drop(old);
        }
        WM_GETMINMAXINFO => {
            let d = GetDpiForWindow(hwnd).max(96) as i32;
            (*(lp as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: 820 * d / 96, y: 660 * d / 96 };
        }
        WM_CTLCOLOREDIT => {
            SetTextColor(wp as HDC, colorref(TEXT));
            SetBkColor(wp as HDC, colorref(FIELD));
            SetDCBrushColor(wp as HDC, colorref(FIELD));
            return GetStockObject(DC_BRUSH) as isize;
        }
        WM_LBUTTONDOWN => {
            SetFocus(hwnd);
            let drag = with(|a| {
                let t = a.at(x, y);
                let d = matches!(t, Act::Seek if a.now.ms > 0.0) || matches!(t, Act::Volume | Act::Scroll);
                if d { a.drag = t; a.drag_to(x, y); } else { a.act(t); }
                d
            });
            if drag == Some(true) { SetCapture(hwnd); }
            place_edits();
        }
        WM_LBUTTONDBLCLK => { with(|a| match a.at(x, y) { Act::Track(i) => a.play_track(i), t => a.act(t) }); place_edits(); }
        WM_LBUTTONUP => {
            with(|a| {
                if a.drag == Act::Seek {
                    let ms = (a.drag_x * a.now.ms) as i64;
                    (a.pos, a.at) = (ms as f64, epoch());
                    soloist::cmd_with("seek", "position_ms", ms);
                }
                a.drag = Act::None;
                a.redraw()
            });
            ReleaseCapture();
        }
        WM_RBUTTONUP => { with(|a| if let Act::Track(i) = a.at(x, y) {
            let u = a.tracks[i].uri.to_string();
            if u.starts_with("spotify:track:") { if soloist::cmd_with("add_to_queue", "uri", u) { a.say("Added to queue.") } else { a.need(false) } }
        }); }
        WM_MOUSEMOVE => {
            with(|a| {
                if a.drag != Act::None { return a.drag_to(x, y); }
                let t = a.at(x, y);
                if t != a.hover { a.hover = t; a.redraw(); }
            });
            let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            TrackMouseEvent(&mut t);
        }
        WM_MOUSELEAVE => { with(|a| if a.hover != Act::None { a.hover = Act::None; a.redraw() }); }
        WM_MOUSEWHEEL => {
            let d = (wp >> 16) as i16 as i32;
            let mut pt = POINT { x, y };
            ScreenToClient(hwnd, &mut pt);
            with(|a| {
                let by = a.px(d);
                if a.setup { return; }
                if pt.y > a.size().1 - a.px(BAR_H) {
                    a.vol = (a.vol + d.signum() * 5).clamp(0, 100);
                    soloist::cmd_with("set_volume", "volume", a.vol);
                    a.redraw_bar()
                } else if pt.x < a.px(SIDE_W) { a.side_scroll -= by; a.redraw() } else { let s = a.scroll - by; a.scroll_to(s) }
            });
        }
        WM_KEYDOWN => { with(|a| if !a.setup { a.key(wp as u16) }); }
        WM_HOTKEY => { with(|a| a.act([Act::Toggle, Act::Next, Act::Prev][(wp - 1).min(2)])); }
        WM_SUBMIT => {
            let which = lp as HWND;
            with(|a| if which == a.search { let q = edit_text(a.search); a.open(if q.is_empty() { Source::Liked } else { Source::Search(q) }) }
                else if which == a.key_box { a.act(Act::SaveKey) } else if which == a.id_box { a.act(Act::SignIn) });
        }
        WM_TIMER => match wp {
            TICK => { with(|a| a.redraw_bar()); }
            _ => { KillTimer(hwnd, TOAST); with(|a| { a.toast = None; a.redraw() }); }
        },
        WM_CLOSE => { ShowWindow(hwnd, SW_HIDE); soloist::stop(); DestroyWindow(hwnd); }
        WM_DESTROY => PostQuitMessage(0),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

fn main() {
    unsafe {
        let inst = GetModuleHandleW(null());
        let class = wide("MurmurWindow");
        // A second launch just brings the first window forward.
        let other = FindWindowW(class.as_ptr(), null());
        if !other.is_null() { ShowWindow(other, SW_RESTORE); SetForegroundWindow(other); return; }
        gfx::start();
        let wc = WNDCLASSW {
            style: CS_DBLCLKS, lpfnWndProc: Some(wndproc), cbClsExtra: 0, cbWndExtra: 0, hInstance: inst,
            hIcon: LoadIconW(inst, 1 as _), hCursor: LoadCursorW(null_mut(), IDC_ARROW), hbrBackground: null_mut(), lpszMenuName: null(), lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        let d = GetDpiForSystem() as i32;
        let hwnd = CreateWindowExW(0, class.as_ptr(), wide("Murmur").as_ptr(), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, CW_USEDEFAULT, CW_USEDEFAULT, 1040 * d / 96, 700 * d / 96, null_mut(), null_mut(), inst, null());
        let dark = 1i32;
        dark_title(hwnd, &dark);
        let edit = |cue: &str, extra: i32| {
            let h = CreateWindowExW(0, wide("EDIT").as_ptr(), null(), WS_CHILD | WS_TABSTOP | (ES_AUTOHSCROLL | extra) as u32, 0, 0, 10, 10, hwnd, null_mut(), inst, null());
            SendMessageW(h, EM_SETCUEBANNER, 1, wide(cue).as_ptr() as isize);
            h
        };
        let (search, key_box, id_box) = (edit("Search songs", 0), edit("Paste your Soloist key", ES_PASSWORD), edit("Paste your Client ID", 0));
        SetWindowTextW(id_box, wide(&store::client_id()).as_ptr());
        let post = Post(hwnd as usize);
        let api = Api::new(post.clone());
        let (tx, rx) = channel();
        let worker = api.clone();
        spawn(move || worker.run(rx));
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let mut a = App {
            hwnd, dpi, fonts: Fonts::new(dpi), tx, api, post, search, id_box, key_box,
            setup: false, signed_in: false, installed: false, has_key: false, busy: false, engine: false, paired: false,
            lists: vec![], side_scroll: 0, src: Source::Liked, tracks: vec![], next: 0, total: 0, loading: false, note: None, scroll: 0, sel: usize::MAX,
            now: Now::default(), cover: None, playing: false, pos: 0.0, at: 0.0, shuffle: false, repeat: 0, vol: 40,
            toast: None, hits: vec![], hover: Act::None, drag: Act::None, drag_x: 0.0, keys: false,
        };
        a.refresh_state();
        a.setup = !a.ready();
        APP.with(|c| *c.borrow_mut() = Some(a));
        place_edits();
        ShowWindow(hwnd, SW_SHOWDEFAULT);
        let mut m: MSG = std::mem::zeroed();
        while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
            if m.message == WM_KEYDOWN {
                let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
                if ctrl && m.wParam == 'F' as usize { SetFocus(search); SendMessageW(search, EM_SETSEL, 0, -1); continue; }
                if m.hwnd != hwnd && m.wParam == VK_RETURN as usize { PostMessageW(hwnd, WM_SUBMIT, 0, m.hwnd as isize); continue; }
                if m.hwnd != hwnd && m.wParam == VK_ESCAPE as usize { SetFocus(hwnd); continue; }
            }
            TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

/// Matches the title bar to the dark window.
unsafe fn dark_title(hwnd: HWND, on: &i32) {
    use windows_sys::Win32::Graphics::Dwm::*;
    DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, on as *const i32 as _, 4);
}
