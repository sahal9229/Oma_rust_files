//! Önizleme için saf Rust oynatıcı: FilmCraft çözücüleriyle açma ve çözme, ses çıkışı, video çizimi.

mod audio_out;
mod clock;
mod convert;
mod player;
mod png;
#[cfg(windows)]
mod present;
mod source;
mod stream;

pub use audio_out::{AudioSink, NullSink, wasapi_sink};
pub use clock::Clock;
pub use convert::to_bgra;
pub use player::{Player, PlayerState};
#[cfg(windows)]
pub use present::{Presenter, render_offscreen};
#[cfg(not(windows))]
pub use linux_stub::{Presenter, render_offscreen};
pub use source::{Frame, Media, Planes, can_open, open};
pub use stream::{HttpReader, head as stream_head, open_stream};

#[cfg(not(windows))]
mod linux_stub {
    use crate::source::Frame;

    pub struct Presenter;

    impl Presenter {
        pub fn new(_hwnd: isize) -> anyhow::Result<Self> {
            anyhow::bail!("D3D11 video presenter is only available on Windows")
        }
        pub fn resize(&mut self, _w: u32, _h: u32) {}
        pub fn present(&mut self, _frame: &Frame) {}
        pub fn redraw(&mut self) {}
    }

    pub fn render_offscreen(_frame: &Frame, _w: u32, _h: u32) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("D3D11 offscreen renderer is only available on Windows")
    }
}
