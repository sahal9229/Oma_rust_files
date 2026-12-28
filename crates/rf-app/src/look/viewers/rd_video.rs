//! DirectLook's rustdecoder route (opt-in: `RUSTYFILES_RUSTDECODER=1`): MP4 / MOV files with H.264
//! or HEVC play through `rustdecoder` (own container parser, GPU video decoder, WASAPI sound,
//! flip-model swap chain) on Windows. On Linux/Wayland this falls back to FilmCraft (`video.rs`).

use std::path::Path;

use rustdecoder::mp4::Codec;
#[cfg(windows)]
use rustdecoder::window::{Placement, VideoWindow, WindowOptions};
#[cfg(windows)]
pub use rustdecoder::window::{WindowEvent, WindowState};

#[cfg(not(windows))]
#[derive(Debug, Clone, Default)]
pub struct WindowState {
    pub playing: bool,
    pub ended: bool,
    pub position: f64,
    pub duration: f64,
    pub video_size: (u32, u32),
    pub has_audio: bool,
    pub audio_note: String,
}

#[cfg(not(windows))]
#[derive(Debug, Clone, Copy)]
pub enum WindowEvent {
    Click,
    DoubleClick,
    Wheel(i32),
    MouseMove,
    Leave,
    Closed,
}

/// The route is on only when `RUSTYFILES_RUSTDECODER=1`.
pub fn enabled() -> bool {
    cfg!(windows) && std::env::var("RUSTYFILES_RUSTDECODER").is_ok_and(|v| v == "1")
}

/// What the container says about a file rustdecoder might play.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Probe {
    /// Size as displayed (after the rotation).
    pub width: u32,
    pub height: u32,
    pub codec: &'static str,
}

/// Reads the container's index (no GPU).
pub fn probe(path: &Path) -> Option<Probe> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "mkv" | "webm" | "ts" | "m2ts" | "mts" | "avi" | "mxf" | "mpg" | "mpeg" | "vob" | "m2v") {
        return None;
    }
    let movie = rustdecoder::container::read(&mut std::fs::File::open(path).ok()?).ok()?;
    let t = movie.video()?;
    let codec = match t.codec {
        Codec::H264 { .. } => "H.264",
        Codec::Hevc { .. } => "HEVC",
        Codec::Vp9 { .. } => "VP9",
        Codec::Av1 { .. } => "AV1",
        _ if rustdecoder::prores::is_prores_fourcc(&t.fourcc) => "ProRes",
        _ if rustdecoder::dnx::is_dnx_fourcc(&t.fourcc) => "DNxHR",
        _ if &t.fourcc == b"mpg2" => "MPEG-2",
        _ => return None,
    };
    let (w, h) = if matches!(t.rotation % 360, 90 | 270) { (t.height, t.width) } else { (t.width, t.height) };
    Some(Probe { width: w, height: h, codec })
}

/// What a playing rustdecoder window needs from the viewer.
pub struct Settings {
    pub volume: f32,
    pub muted: bool,
    pub looping: bool,
}

#[cfg(windows)]
pub struct RdVideo {
    win: Option<VideoWindow>,
}

#[cfg(not(windows))]
pub struct RdVideo;

#[cfg(windows)]
impl RdVideo {
    pub fn open(path: &Path, owner: isize, rect: [i32; 4], s: &Settings) -> Result<RdVideo, String> {
        let place = Placement::Popup { owner, x: rect[0], y: rect[1], width: (rect[2] - rect[0]).max(1) as u32, height: (rect[3] - rect[1]).max(1) as u32 };
        let muted = s.muted || std::env::var_os("RUSTYFILES_MUTE").is_some();
        let opts = WindowOptions { background: [0.0, 0.0, 0.0, 1.0], audio: true, muted, volume: s.volume, looping: s.looping, autoplay: true, visible: true, ring: 6 };
        let win = VideoWindow::open(path, place, opts).map_err(|e| e.to_string())?;
        let st = win.state();
        if !st.has_audio && !st.audio_note.is_empty() && st.audio_note != "no audio track" {
            log::warn!("directlook: no sound for {}: {}", path.display(), st.audio_note);
        }
        Ok(RdVideo { win: Some(win) })
    }

    fn w(&self) -> &VideoWindow {
        self.win.as_ref().expect("window present until drop")
    }

    pub fn state(&self) -> WindowState {
        self.w().state()
    }

    pub fn toggle(&self) {
        self.w().toggle();
    }

    pub fn seek_fraction(&self, f: f64) {
        self.w().seek_fraction(f);
    }

    pub fn set_volume(&self, v: f32) {
        self.w().set_volume(v);
    }

    pub fn set_muted(&self, m: bool) {
        self.w().set_muted(m);
    }

    pub fn set_looping(&self, l: bool) {
        self.w().set_looping(l);
    }

    pub fn reposition(&self, rect: [i32; 4]) {
        self.w().set_rect(rect[0], rect[1], (rect[2] - rect[0]).max(1) as u32, (rect[3] - rect[1]).max(1) as u32);
    }

    pub fn take_events(&self) -> Vec<WindowEvent> {
        self.w().take_events()
    }
}

#[cfg(windows)]
impl Drop for RdVideo {
    fn drop(&mut self) {
        if let Some(w) = self.win.take() {
            w.set_visible(false);
            let _ = std::thread::Builder::new().name("rd-video-teardown".into()).spawn(move || drop(w));
        }
    }
}

#[cfg(not(windows))]
impl RdVideo {
    pub fn open(_path: &Path, _owner: isize, _rect: [i32; 4], _s: &Settings) -> Result<RdVideo, String> {
        Err("rustdecoder popup window is Windows-only".into())
    }

    pub fn state(&self) -> WindowState {
        WindowState::default()
    }

    pub fn toggle(&self) {}
    pub fn seek_fraction(&self, _f: f64) {}
    pub fn set_volume(&self, _v: f32) {}
    pub fn set_muted(&self, _m: bool) {}
    pub fn set_looping(&self, _l: bool) {}
    pub fn reposition(&self, _rect: [i32; 4]) {}

    pub fn take_events(&self) -> Vec<WindowEvent> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_by_default() {
        if std::env::var_os("RUSTYFILES_RUSTDECODER").is_none() {
            assert!(!enabled());
        }
    }

    #[test]
    fn other_containers_are_not_probed() {
        assert_eq!(probe(Path::new("clip.mkv")), None);
        assert_eq!(probe(Path::new("clip.avi")), None);
        assert_eq!(probe(Path::new("no-such-file.mp4")), None);
        assert_eq!(probe(Path::new("noextension")), None);
    }
}
