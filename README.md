# Murmur

A small native Windows player for your own Spotify account. It needs Spotify Premium.

- **Sound:** Soloist, Spotify's own small playback engine. Murmur downloads it from Spotify and runs it hidden. It isn't included here because Spotify doesn't allow copies to be passed on.
- **Library:** Spotify's Web API, signed in with your own account and your own Client ID.
- **Window:** drawn directly with Windows. There is no browser inside.

## Controls
Double-click a song to play it. Right-click adds it to the queue. Space plays or pauses, Ctrl+F searches, the wheel over the bottom bar changes the volume, and media keys work while something is loaded. Closing the window stops the music.

## Where things are kept
`%LOCALAPPDATA%\Murmur`. The sign-in is encrypted for your Windows user; Soloist keeps its own key and session in the `soloist` folder. "Disconnect account" in Settings deletes all of it.

## Build
Linux: `rustup target add x86_64-pc-windows-gnu`, install `mingw-w64`, then `cargo build --release --target x86_64-pc-windows-gnu`.
The `mock` feature points the app at a fake local server for testing. Don't ship builds that use it.

## Sharing it with friends
Everyone sets up their own copy: their own Spotify Premium, their own Soloist key and their own Client ID, using the steps on Murmur's first screen. Never share a key. Don't pass on `soloist.exe` either; Murmur downloads it from Spotify.

## Rules to know about
Murmur is an unofficial hobby project and isn't connected to Spotify. Spotify's developer policy requires written permission for apps that replace its core experience, and it doesn't allow selling apps that stream.
