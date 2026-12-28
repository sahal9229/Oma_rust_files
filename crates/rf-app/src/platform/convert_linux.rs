//! Native Linux conversion backends wired into `crate::platform::{convert, convert_audio,
//! convert_documents, convert_video}`.
//!
//! - Pictures: pure-Rust `image` (with EXIF orientation, 16-bit deep PNG/TIFF, EXIF carry-over,
//!   and animated GIF preservation) + `rf_convert`, with ImageMagick (`magick`) and `ffmpeg`
//!   fallbacks for HEIC/HEIF/RAW/SVG/EXR/PSD/JXL/AVIF.
//! - Pictures ↔ PDF: pure-Rust `rf_convert::PicturePdf`, and `pdftoppm` (or `gs`) for PDF pages.
//! - Audio: `ffmpeg` for all targets (MP3, M4A/AAC, FLAC, WAV, plus arbitrary formats like OGG/Opus)
//!   with pure-Rust `rf_convert::audio` fallback for WAV/FLAC when `ffmpeg` is unavailable.
//! - Video: `ffmpeg` + `ffprobe` for all `VideoTarget` variants plus arbitrary containers.
//! - Office documents: `libreoffice` / `soffice --headless` into an isolated temporary profile.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Creates a unique temporary directory under `std::env::temp_dir()` and removes it on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> anyhow::Result<Self> {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn has_tool(name: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else { return false };
    std::env::split_paths(&path).any(|dir| {
        let cand = dir.join(name);
        cand.is_file()
    })
}

pub(crate) fn office_tool() -> Option<&'static str> {
    if has_tool("soffice") {
        Some("soffice")
    } else if has_tool("libreoffice") {
        Some("libreoffice")
    } else {
        None
    }
}

fn ffprobe_duration_secs(source: &Path) -> Option<f64> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=noprint_wrappers=1:nokey=1"])
        .arg(source)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    s.trim().parse::<f64>().ok().filter(|d| d.is_finite() && *d > 0.0)
}

fn parse_out_time_secs(line: &str) -> Option<f64> {
    if let Some(us) = line.strip_prefix("out_time_us=") {
        return us.trim().parse::<f64>().ok().map(|v| v / 1_000_000.0);
    }
    if let Some(ms) = line.strip_prefix("out_time_ms=") {
        return ms.trim().parse::<f64>().ok().map(|v| v / 1_000_000.0);
    }
    None
}

fn run_ffmpeg_with_progress(
    args: &[String],
    duration: Option<f64>,
    progress: &mut dyn FnMut(f64),
    cancel: &dyn Fn() -> bool,
) -> anyhow::Result<()> {
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .arg("-nostdin")
        .arg("-loglevel")
        .arg("error")
        .arg("-progress")
        .arg("pipe:1")
        .arg("-nostats")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().context("ffmpeg could not be started (install ffmpeg)")?;
    let stdout = child.stdout.take().context("ffmpeg stdout missing")?;
    let stderr = child.stderr.take().context("ffmpeg stderr missing")?;

    let err_handle = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = BufReader::new(stderr).lines().for_each(|l| {
            if let Ok(line) = l {
                if !buf.is_empty() {
                    buf.push(' ');
                }
                if buf.len() < 1024 {
                    buf.push_str(line.trim());
                }
            }
        });
        buf
    });

    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let out_handle = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut cancelled = false;
    let mut last_tick = Instant::now();
    loop {
        if cancel() {
            cancelled = true;
            let _ = child.kill();
            break;
        }
        match rx.recv_timeout(Duration::from_millis(80)) {
            Ok(line) => {
                if let (Some(total), Some(secs)) = (duration, parse_out_time_secs(&line)) {
                    let frac = (secs / total).clamp(0.0, 0.99);
                    progress(frac);
                } else if last_tick.elapsed() >= Duration::from_millis(400) {
                    last_tick = Instant::now();
                }
                if line.trim() == "progress=end" {
                    progress(1.0);
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    let status = child.wait().context("waiting for ffmpeg failed")?;
    let _ = out_handle.join();
    let stderr_msg = err_handle.join().unwrap_or_default();

    if cancelled {
        bail!("cancelled");
    }
    if !status.success() {
        let why = if stderr_msg.is_empty() {
            format!("ffmpeg exited with status {status}")
        } else {
            stderr_msg
        };
        bail!("{why}");
    }
    progress(1.0);
    Ok(())
}

/// Decodes an image file upright to 8-bit RGBA (`image` crate first, then `magick`, then `ffmpeg`).
pub(crate) fn decode_picture_rgba(source: &Path, max_side: Option<u32>) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    let ext = rf_convert::ext_of(source);
    let is_svg = matches!(ext.as_str(), "svg" | "svgz");
    if !is_svg && !rf_convert::is_camera_raw(&ext) {
        if let Ok(reader) = image::ImageReader::open(source)
            && let Ok(guessed) = reader.with_guessed_format()
            && let Ok(mut decoder) = guessed.into_decoder()
        {
            use image::ImageDecoder;
            let orient = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
            if let Ok(mut img) = image::DynamicImage::from_decoder(decoder) {
                img.apply_orientation(orient);
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                return Ok((w, h, rgba.into_raw()));
            }
        }
    }

    if has_tool("magick") {
        let mut cmd = Command::new("magick");
        if is_svg {
            cmd.args(["-background", "none"]);
            if let Some(m) = max_side {
                cmd.args(["-resize", &format!("{m}x{m}")]);
            }
        }
        let spec = if is_svg || rf_convert::is_camera_raw(&ext) {
            source.to_string_lossy().into_owned()
        } else {
            format!("{}[0]", source.display())
        };
        cmd.arg(spec)
            .arg("-auto-orient")
            .arg("png:-")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Ok(out) = cmd.output()
            && out.status.success()
            && !out.stdout.is_empty()
        {
            let img = image::load_from_memory(&out.stdout).context("decoded image from ImageMagick could not be read")?;
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            return Ok((w, h, rgba.into_raw()));
        }
    }

    if has_tool("ffmpeg") {
        let out = Command::new("ffmpeg")
            .args(["-nostdin", "-loglevel", "error", "-i"])
            .arg(source)
            .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output();
        if let Ok(out) = out
            && out.status.success()
            && !out.stdout.is_empty()
        {
            let img = image::load_from_memory(&out.stdout).context("decoded image from ffmpeg could not be read")?;
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            return Ok((w, h, rgba.into_raw()));
        }
    }

    // Final attempt with image::open so the error message reflects the actual format issue.
    let img = image::open(source).with_context(|| format!("could not decode {} (install imagemagick/ffmpeg for RAW/HEIC/SVG)", source.display()))?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Ok((w, h, rgba.into_raw()))
}

pub mod convert {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

    use rf_convert::{Picture, PictureFormat, PictureOptions};

    pub struct Outcome {
        pub source: PathBuf,
        pub result: anyhow::Result<PathBuf>,
    }

    fn exif_for(source: &Path, format: PictureFormat, options: &PictureOptions) -> Option<Vec<u8>> {
        if options.metadata == rf_convert::Metadata::Remove || !matches!(format, PictureFormat::Jpeg | PictureFormat::Png | PictureFormat::Webp) {
            return None;
        }
        rf_convert::read_exif(source).and_then(|raw| rf_convert::prepare_exif(&raw, options.metadata))
    }

    fn try_gif_frames(source: &Path) -> Option<Vec<rf_convert::Frame>> {
        use image::AnimationDecoder;
        let file = std::fs::File::open(source).ok()?;
        let reader = std::io::BufReader::new(file);
        let decoder = image::codecs::gif::GifDecoder::new(reader).ok()?;
        let frames = decoder.into_frames().collect_frames().ok()?;
        if frames.len() <= 1 {
            return None;
        }
        let mut out = Vec::with_capacity(frames.len());
        for frame in frames {
            let (num, den) = frame.delay().numer_denom_ms();
            let delay_ms = if den == 0 { 100 } else { num / den };
            let buf = frame.into_buffer();
            let (w, h) = buf.dimensions();
            out.push(rf_convert::Frame { width: w, height: h, rgba: buf.into_raw(), delay_ms });
        }
        Some(out)
    }

    pub fn picture(source: &Path, format: PictureFormat, options: &PictureOptions) -> anyhow::Result<PathBuf> {
        let dir = source.parent().ok_or_else(|| anyhow::anyhow!("{} has no folder", source.display()))?;
        let name = rf_convert::target_name(source, format.ext());
        let exif = exif_for(source, format, options);

        if matches!(format, PictureFormat::Png | PictureFormat::Tiff)
            && let Some(deep) = rf_convert::read_deep(source)
        {
            let bytes = rf_convert::encode_deep(&deep, format, options, exif.as_deref())?;
            return Ok(rf_convert::write_new(dir, &name, &bytes)?);
        }

        if !options.first_frame_only
            && rf_convert::holds_animation(format)
            && rf_convert::ext_of(source) == "gif"
            && let Some(frames) = try_gif_frames(source)
        {
            let bytes = rf_convert::encode_animation(&frames, format, options)?;
            return Ok(rf_convert::write_new(dir, &name, &bytes)?);
        }

        let (w, h, rgba) = super::decode_picture_rgba(source, options.max_side)?;
        let bytes = rf_convert::encode_picture_with(Picture { width: w, height: h, rgba: &rgba }, format, options, exif.as_deref())?;
        Ok(rf_convert::write_new(dir, &name, &bytes)?)
    }

    fn workers() -> usize {
        (std::thread::available_parallelism().map_or(2, |n| n.get()) / 2).clamp(1, 6)
    }

    pub fn pictures(
        sources: &[PathBuf],
        format: PictureFormat,
        options: &PictureOptions,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u32, u32, &str) + Sync),
    ) -> Vec<Outcome> {
        let total = sources.len();
        if total == 0 {
            return Vec::new();
        }
        let n_workers = workers().min(total);
        let next = AtomicUsize::new(0);
        let done = AtomicU32::new(0);
        let mut results: Vec<Option<Outcome>> = (0..total).map(|_| None).collect();
        let slots = parking_lot::Mutex::new(&mut results);
        std::thread::scope(|sc| {
            for _ in 0..n_workers {
                sc.spawn(|| loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    if idx >= total {
                        break;
                    }
                    let source = &sources[idx];
                    let result = std::panic::catch_unwind(|| picture(source, format, options))
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("the file could not be read as a picture")));
                    let name = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    progress(done.fetch_add(1, Ordering::Relaxed) + 1, total as u32, &name);
                    slots.lock()[idx] = Some(Outcome { source: source.clone(), result });
                });
            }
        });
        results.into_iter().flatten().collect()
    }
}

pub mod convert_audio {
    use std::path::{Path, PathBuf};

    use anyhow::{Context, bail};
    use rf_convert::audio::{AudioFormat, AudioOptions};

    pub fn convert_file(
        source: &Path,
        format: AudioFormat,
        options: &AudioOptions,
        on_dest: &dyn Fn(&Path),
        progress: &mut dyn FnMut(f32),
        cancel: &dyn Fn() -> bool,
    ) -> anyhow::Result<Option<PathBuf>> {
        if super::has_tool("ffmpeg") {
            return convert_ext_with_ffmpeg(source, format.ext(), options, on_dest, progress, cancel);
        }
        // Pure-Rust fallback for lossless WAV and FLAC when ffmpeg is not installed.
        if matches!(format, AudioFormat::Wav | AudioFormat::Flac) {
            let dir = source.parent().context("source has no parent folder")?;
            let dest = rf_convert::video::reserve_new(dir, &rf_convert::target_name(source, format.ext()))?;
            on_dest(&dest);
            let run = (|| -> anyhow::Result<bool> {
                let reader = rf_convert::audio::AudioReader::open(source)?;
                let (sample_rate, channels) = rf_convert::audio::plain_output(reader.sample_rate, reader.channels, format, options);
                let bits = rf_convert::audio::output_bits(options, reader.bits_per_sample);
                let out_file = std::fs::File::create(&dest)?;
                let completed = match format {
                    AudioFormat::Wav => {
                        let sink = rf_convert::audio::WavSink::new(out_file, sample_rate, channels, bits)?;
                        rf_convert::audio::transcode(reader, sample_rate, channels, Box::new(sink), progress, cancel)?
                    }
                    AudioFormat::Flac => {
                        let sink = rf_convert::audio::FlacSink::new(out_file, sample_rate, channels, bits)?;
                        rf_convert::audio::transcode(reader, sample_rate, channels, Box::new(sink), progress, cancel)?
                    }
                    _ => unreachable!(),
                };
                if completed && options.keep_tags {
                    let _ = rf_convert::audio::copy_tags(source, &dest, format);
                }
                Ok(completed)
            })();
            match run {
                Ok(true) => return Ok(Some(dest)),
                Ok(false) => {
                    let _ = std::fs::remove_file(&dest);
                    return Ok(None);
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&dest);
                    if cancel() {
                        return Ok(None);
                    }
                    return Err(e);
                }
            }
        }
        bail!("{} encoding requires ffmpeg (install ffmpeg)", format.label())
    }

    pub fn convert_ext_with_ffmpeg(
        source: &Path,
        target_ext: &str,
        options: &AudioOptions,
        on_dest: &dyn Fn(&Path),
        progress: &mut dyn FnMut(f32),
        cancel: &dyn Fn() -> bool,
    ) -> anyhow::Result<Option<PathBuf>> {
        let dir = source.parent().context("source has no parent folder")?;
        let ext = target_ext.trim_start_matches('.').to_ascii_lowercase();
        let dest = rf_convert::video::reserve_new(dir, &rf_convert::target_name(source, &ext))?;
        on_dest(&dest);

        let mut args = vec!["-i".to_string(), source.to_string_lossy().into_owned(), "-vn".to_string()];
        if options.keep_tags {
            args.extend(["-map_metadata".into(), "0".into()]);
        } else {
            args.extend(["-map_metadata".into(), "-1".into()]);
        }
        if let Some(sr) = options.sample_rate {
            args.extend(["-ar".into(), sr.to_string()]);
        }
        if let Some(ch) = options.channels {
            args.extend(["-ac".into(), ch.to_string()]);
        }
        match ext.as_str() {
            "mp3" => args.extend(["-c:a".into(), "libmp3lame".into(), "-b:a".into(), format!("{}k", options.bitrate_kbps)]),
            "m4a" | "aac" => args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), format!("{}k", options.bitrate_kbps)]),
            "ogg" => args.extend(["-c:a".into(), "libvorbis".into(), "-b:a".into(), format!("{}k", options.bitrate_kbps)]),
            "opus" => args.extend(["-c:a".into(), "libopus".into(), "-b:a".into(), format!("{}k", options.bitrate_kbps.min(510))]),
            "flac" => {
                args.extend(["-c:a".into(), "flac".into()]);
                if options.bits == Some(16) {
                    args.extend(["-sample_fmt".into(), "s16".into()]);
                } else if options.bits == Some(24) {
                    args.extend(["-sample_fmt".into(), "s32".into()]);
                }
            }
            "wav" => {
                let codec = if options.bits == Some(24) { "pcm_s24le" } else { "pcm_s16le" };
                args.extend(["-c:a".into(), codec.into()]);
            }
            "aiff" | "aif" => {
                let codec = if options.bits == Some(24) { "pcm_s24be" } else { "pcm_s16be" };
                args.extend(["-c:a".into(), codec.into()]);
            }
            "ac3" => args.extend(["-c:a".into(), "ac3".into(), "-b:a".into(), format!("{}k", options.bitrate_kbps.max(96))]),
            "wma" => args.extend(["-c:a".into(), "wmav2".into(), "-b:a".into(), format!("{}k", options.bitrate_kbps)]),
            _ => {}
        }
        args.push(dest.to_string_lossy().into_owned());

        let duration = super::ffprobe_duration_secs(source);
        let res = super::run_ffmpeg_with_progress(&args, duration, &mut |f| progress(f as f32), cancel);
        match res {
            Ok(()) => Ok(Some(dest)),
            Err(e) => {
                let _ = std::fs::remove_file(&dest);
                if cancel() {
                    return Ok(None);
                }
                Err(e)
            }
        }
    }
}

pub mod convert_documents {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};

    use anyhow::{Context, bail, ensure};
    use rf_convert::{Picture, PictureFormat, PictureOptions};

    use super::convert::Outcome;

    fn kept_lossless(ext: &str) -> bool {
        !(matches!(ext, "jpg" | "jpeg" | "jpe" | "jfif" | "webp" | "heic" | "heif" | "avif" | "jxl") || rf_convert::is_camera_raw(ext))
    }

    pub struct PdfMade {
        pub path: PathBuf,
        pub skipped: Vec<(PathBuf, String)>,
        pub pages: usize,
    }

    pub struct PagesOutcome {
        pub source: PathBuf,
        pub result: anyhow::Result<Vec<PathBuf>>,
    }

    pub fn pictures_to_pdf(
        sources: &[PathBuf],
        options: &PictureOptions,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u32, u32, &str) + Sync),
    ) -> anyhow::Result<Option<PdfMade>> {
        let mut ordered: Vec<&PathBuf> = sources.iter().collect();
        ordered.sort_by(|a, b| rf_convert::natural_cmp(&a.file_name().unwrap_or_default().to_string_lossy(), &b.file_name().unwrap_or_default().to_string_lossy()));
        let first = ordered.first().ok_or_else(|| anyhow::anyhow!("no pictures given"))?;
        let dir = first.parent().ok_or_else(|| anyhow::anyhow!("{} has no folder", first.display()))?;
        let total = ordered.len() as u32;
        let mut pdf = rf_convert::PicturePdf::new();
        let mut skipped = Vec::new();
        for (i, source) in ordered.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let name = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let lossless = kept_lossless(&rf_convert::ext_of(source));
            let added = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (w, h, rgba) = super::decode_picture_rgba(source, options.max_side)?;
                let lossless = lossless && (w as u64 * h as u64) <= 24_000_000;
                pdf.add(&rgba, w, h, lossless, options.quality)
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the file could not be read as a picture")));
            if let Err(e) = added {
                skipped.push(((*source).clone(), format!("{e:#}")));
            }
            progress(i as u32 + 1, total, &name);
        }
        ensure!(
            !pdf.is_empty(),
            "none of the pictures could be read{}",
            skipped.first().map(|(_, why)| format!(" ({why})")).unwrap_or_default()
        );
        let pages = pdf.len();
        let stem = if sources.len() == 1 {
            first.file_stem().map(|s| s.to_string_lossy().into_owned())
        } else {
            dir.file_name().map(|s| s.to_string_lossy().into_owned())
        }
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "pictures".into());
        let bytes = pdf.finish(&stem);
        let path = rf_convert::write_new(dir, &format!("{stem}.pdf"), &bytes)?;
        Ok(Some(PdfMade { path, skipped, pages }))
    }

    pub fn pictures_to_pdfs(
        sources: &[PathBuf],
        options: &PictureOptions,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u32, u32, &str) + Sync),
    ) -> Vec<Outcome> {
        let total = sources.len() as u32;
        let mut out = Vec::new();
        for (i, source) in sources.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pictures_to_pdf(std::slice::from_ref(source), options, cancel, &|_, _, _| {})))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("the file could not be read as a picture")))
                .and_then(|made| made.map(|m| m.path).ok_or_else(|| anyhow::anyhow!("cancelled")));
            let name = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            out.push(Outcome { source: source.clone(), result });
            progress(i as u32 + 1, total, &name);
        }
        out
    }

    fn render_pdf_to_dir(source: &Path, out_dir: &Path, format: PictureFormat, options: &PictureOptions, dpi: u32) -> anyhow::Result<Vec<PathBuf>> {
        let prefix = out_dir.join("page");
        let dpi = dpi.clamp(36, 600);
        if super::has_tool("pdftoppm") {
            let mut cmd = Command::new("pdftoppm");
            cmd.arg("-r").arg(dpi.to_string());
            match format {
                PictureFormat::Jpeg => {
                    cmd.arg("-jpeg").arg("-jpegopt").arg(format!("quality={}", options.quality.clamp(1, 100)));
                }
                _ => {
                    cmd.arg("-png");
                }
            }
            let out = cmd
                .arg(source)
                .arg(&prefix)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()
                .context("pdftoppm failed to start")?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                bail!("pdftoppm failed: {}", err.trim());
            }
        } else if super::has_tool("gs") {
            let dev = if format == PictureFormat::Jpeg { "jpeg" } else { "png16m" };
            let ext = if format == PictureFormat::Jpeg { "jpg" } else { "png" };
            let pattern = out_dir.join(format!("page-%03d.{ext}"));
            let out = Command::new("gs")
                .args(["-dNOPAUSE", "-dBATCH", "-dSAFER", &format!("-sDEVICE={dev}"), &format!("-r{dpi}"), &format!("-sOutputFile={}", pattern.display())])
                .arg(source)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()
                .context("gs failed to start")?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                bail!("gs failed: {}", err.trim());
            }
        } else {
            bail!("PDF rendering requires poppler (pdftoppm) or ghostscript (gs)");
        }

        let mut pages: Vec<PathBuf> = std::fs::read_dir(out_dir)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        pages.sort_by(|a, b| rf_convert::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
        ensure!(!pages.is_empty(), "the PDF had no renderable pages");
        Ok(pages)
    }

    pub fn pdf_pages(
        sources: &[PathBuf],
        format: PictureFormat,
        options: &PictureOptions,
        dpi: u32,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u32, u32, &str) + Sync),
    ) -> Vec<PagesOutcome> {
        let total = sources.len() as u32;
        let mut out = Vec::new();
        for (i, source) in sources.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let name = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let result = (|| -> anyhow::Result<Vec<PathBuf>> {
                let dir = source.parent().context("PDF has no parent folder")?;
                let stem = source.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "page".into());
                let tmp = super::TempDir::new("rf-pdf-pages")?;
                let rendered = render_pdf_to_dir(source, tmp.path(), format, options, dpi)?;
                let mut written = Vec::with_capacity(rendered.len());
                let digits = rendered.len().to_string().len().max(2);
                let direct_copy = matches!(format, PictureFormat::Png | PictureFormat::Jpeg) && options.max_side.is_none();
                for (pi, page_path) in rendered.iter().enumerate() {
                    if cancel.load(Ordering::Relaxed) {
                        bail!("cancelled");
                    }
                    let out_name = format!("{stem}-{:0width$}.{}", pi + 1, format.ext(), width = digits);
                    let bytes = if direct_copy {
                        std::fs::read(page_path)?
                    } else {
                        let (w, h, rgba) = super::decode_picture_rgba(page_path, options.max_side)?;
                        rf_convert::encode_picture(Picture { width: w, height: h, rgba: &rgba }, format, options)?
                    };
                    written.push(rf_convert::write_new(dir, &out_name, &bytes)?);
                }
                Ok(written)
            })();
            out.push(PagesOutcome { source: source.clone(), result });
            progress(i as u32 + 1, total, &name);
        }
        out
    }

    /// Converts an office/document file (`doc`, `docx`, `odt`, `rtf`, `ppt`, `pptx`, `odp`, `xls`,
    /// `xlsx`, `ods`, etc.) to `target_ext` using LibreOffice headless in an isolated profile.
    pub fn convert_office(source: &Path, target_ext: &str) -> anyhow::Result<PathBuf> {
        let tool = super::office_tool().context("LibreOffice (soffice) is required for Office document conversion")?;
        let dir = source.parent().context("source has no parent folder")?;
        let ext = target_ext.trim_start_matches('.').to_ascii_lowercase();
        let tmp_out = super::TempDir::new("rf-office-out")?;
        let tmp_profile = super::TempDir::new("rf-office-profile")?;
        let profile_url = format!("file://{}", tmp_profile.path().display());

        let mut cmd = Command::new(tool);
        cmd.arg(format!("-env:UserInstallation={profile_url}"))
            .arg("--headless")
            .arg("--nologo")
            .arg("--norestore");
        if rf_convert::ext_of(source) == "pdf" && matches!(ext.as_str(), "docx" | "odt" | "rtf") {
            cmd.arg("--infilter=writer_pdf_import");
        }
        let out = cmd
            .arg("--convert-to")
            .arg(&ext)
            .arg("--outdir")
            .arg(tmp_out.path())
            .arg(source)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .with_context(|| format!("failed to launch {tool}"))?;

        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let msg = if err.trim().is_empty() { String::from_utf8_lossy(&out.stdout).trim().to_string() } else { err.trim().to_string() };
            bail!("LibreOffice conversion failed: {msg}");
        }
        let made = std::fs::read_dir(tmp_out.path())?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.is_file())
            .context("LibreOffice did not produce an output file")?;
        let bytes = std::fs::read(&made)?;
        let actual_ext = made.extension().and_then(|e| e.to_str()).unwrap_or(&ext);
        Ok(rf_convert::write_new(dir, &rf_convert::target_name(source, actual_ext), &bytes)?)
    }
}

pub mod convert_video {
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;

    use anyhow::Context;
    use rf_convert::video::{Encoders, VideoJob, VideoQuality, VideoTarget};

    pub trait Reporter {
        fn progress(&mut self, _fraction: f64) -> bool {
            true
        }
        fn note(&mut self, _what: &str) {}
    }

    pub fn encoders_cached() -> Encoders {
        static ENC: OnceLock<Encoders> = OnceLock::new();
        *ENC.get_or_init(|| {
            if !super::has_tool("ffmpeg") {
                return Encoders::default();
            }
            let Ok(out) = Command::new("ffmpeg")
                .args(["-hide_banner", "-encoders"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            else {
                return Encoders::default();
            };
            let list = String::from_utf8_lossy(&out.stdout);
            Encoders {
                hevc: list.contains("libx265"),
                mp3: list.contains("libmp3lame"),
            }
        })
    }

    fn crf(q: VideoQuality, hevc: bool) -> &'static str {
        match (q, hevc) {
            (VideoQuality::Low, false) => "28",
            (VideoQuality::Medium, false) => "23",
            (VideoQuality::High, false) => "18",
            (VideoQuality::Low, true) => "30",
            (VideoQuality::Medium, true) => "25",
            (VideoQuality::High, true) => "20",
        }
    }

    fn scale_short_filter(short: u32) -> String {
        format!(
            "scale=w='if(lt(iw,ih),min(iw,{short}),-2)':h='if(lt(iw,ih),-2,min(ih,{short}))':force_original_aspect_ratio=decrease,scale=trunc(iw/2)*2:trunc(ih/2)*2"
        )
    }

    pub fn run(job: &VideoJob, rep: &mut dyn Reporter) -> anyhow::Result<()> {
        let duration = super::ffprobe_duration_secs(&job.source);
        let src = job.source.to_string_lossy().into_owned();
        let dst = job.dest.to_string_lossy().into_owned();
        let mut args = Vec::new();
        if job.target.is_frame() && job.options.at_secs > 0.0 {
            args.extend(["-ss".into(), format!("{:.3}", job.options.at_secs)]);
        }
        args.extend(["-i".into(), src]);

        let aac_kbps = rf_convert::video::aac_bytes_per_sec(job.options.quality) * 8 / 1000;
        let mp3_kbps = rf_convert::video::mp3_bytes_per_sec(job.options.quality) * 8 / 1000;

        match job.target {
            VideoTarget::Mp4H264 => {
                if let Some(short) = job.options.short_side {
                    args.extend(["-vf".into(), scale_short_filter(short)]);
                } else {
                    args.extend(["-vf".into(), "scale=trunc(iw/2)*2:trunc(ih/2)*2".into()]);
                }
                args.extend([
                    "-c:v".into(), "libx264".into(),
                    "-preset".into(), "medium".into(),
                    "-crf".into(), crf(job.options.quality, false).into(),
                    "-pix_fmt".into(), "yuv420p".into(),
                    "-movflags".into(), "+faststart".into(),
                    "-c:a".into(), "aac".into(),
                    "-b:a".into(), format!("{aac_kbps}k"),
                ]);
            }
            VideoTarget::Mp4Hevc => {
                if let Some(short) = job.options.short_side {
                    args.extend(["-vf".into(), scale_short_filter(short)]);
                } else {
                    args.extend(["-vf".into(), "scale=trunc(iw/2)*2:trunc(ih/2)*2".into()]);
                }
                args.extend([
                    "-c:v".into(), "libx265".into(),
                    "-preset".into(), "medium".into(),
                    "-crf".into(), crf(job.options.quality, true).into(),
                    "-tag:v".into(), "hvc1".into(),
                    "-pix_fmt".into(), "yuv420p".into(),
                    "-movflags".into(), "+faststart".into(),
                    "-c:a".into(), "aac".into(),
                    "-b:a".into(), format!("{aac_kbps}k"),
                ]);
            }
            VideoTarget::M4a => {
                args.extend(["-vn".into(), "-c:a".into(), "aac".into(), "-b:a".into(), format!("{aac_kbps}k")]);
            }
            VideoTarget::Mp3 => {
                args.extend(["-vn".into(), "-c:a".into(), "libmp3lame".into(), "-b:a".into(), format!("{mp3_kbps}k")]);
            }
            VideoTarget::Wav => {
                args.extend(["-vn".into(), "-c:a".into(), "pcm_s16le".into()]);
            }
            VideoTarget::Gif => {
                let fps = job.options.fps.clamp(1, 30);
                let side = job.options.gif_side.clamp(16, 4096);
                let filter = format!(
                    "fps={fps},scale={side}:{side}:force_original_aspect_ratio=decrease:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse"
                );
                args.extend(["-vf".into(), filter, "-loop".into(), "0".into()]);
            }
            VideoTarget::FramePng => {
                if let Some(short) = job.options.short_side {
                    args.extend(["-vf".into(), scale_short_filter(short)]);
                }
                args.extend(["-frames:v".into(), "1".into()]);
            }
            VideoTarget::FrameJpeg => {
                if let Some(short) = job.options.short_side {
                    args.extend(["-vf".into(), scale_short_filter(short)]);
                }
                let qv = match job.options.quality {
                    VideoQuality::Low => "8",
                    VideoQuality::Medium => "4",
                    VideoQuality::High => "2",
                };
                args.extend(["-frames:v".into(), "1".into(), "-q:v".into(), qv.into()]);
            }
        }
        args.push(dst);

        super::run_ffmpeg_with_progress(&args, duration, &mut |f| { rep.progress(f); }, &|| false)
    }

    /// Converts a video/media file into any container/format extension supported by `ffmpeg`
    /// (`webm`, `mkv`, `mov`, `avi`, `mp4`, `ogg`, `opus`, `flac`, `mp3`, `m4a`, `wav`, etc.).
    pub fn convert_to_ext(
        source: &Path,
        target_ext: &str,
        cancel: &std::sync::atomic::AtomicBool,
        progress: &mut dyn FnMut(f64),
    ) -> anyhow::Result<std::path::PathBuf> {
        let dir = source.parent().context("source has no parent folder")?;
        let ext = target_ext.trim_start_matches('.').to_ascii_lowercase();
        let dest = rf_convert::video::reserve_new(dir, &rf_convert::target_name(source, &ext))?;
        let mut args = vec!["-i".into(), source.to_string_lossy().into_owned()];
        match ext.as_str() {
            "webm" => args.extend(["-c:v".into(), "libvpx-vp9".into(), "-crf".into(), "32".into(), "-b:v".into(), "0".into(), "-c:a".into(), "libopus".into()]),
            "mkv" => args.extend(["-c:v".into(), "libx264".into(), "-crf".into(), "22".into(), "-pix_fmt".into(), "yuv420p".into(), "-c:a".into(), "aac".into()]),
            "mov" => args.extend(["-c:v".into(), "libx264".into(), "-crf".into(), "22".into(), "-pix_fmt".into(), "yuv420p".into(), "-c:a".into(), "aac".into()]),
            "avi" => args.extend(["-c:v".into(), "mpeg4".into(), "-q:v".into(), "4".into(), "-c:a".into(), "libmp3lame".into(), "-b:a".into(), "192k".into()]),
            "mp4" | "m4v" => args.extend(["-c:v".into(), "libx264".into(), "-crf".into(), "23".into(), "-pix_fmt".into(), "yuv420p".into(), "-movflags".into(), "+faststart".into(), "-c:a".into(), "aac".into()]),
            "ogv" => args.extend(["-c:v".into(), "libtheora".into(), "-q:v".into(), "7".into(), "-c:a".into(), "libvorbis".into()]),
            "mp3" => args.extend(["-vn".into(), "-c:a".into(), "libmp3lame".into(), "-b:a".into(), "192k".into()]),
            "m4a" | "aac" => args.extend(["-vn".into(), "-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]),
            "ogg" => args.extend(["-vn".into(), "-c:a".into(), "libvorbis".into(), "-b:a".into(), "192k".into()]),
            "opus" => args.extend(["-vn".into(), "-c:a".into(), "libopus".into(), "-b:a".into(), "128k".into()]),
            "flac" => args.extend(["-vn".into(), "-c:a".into(), "flac".into()]),
            "wav" => args.extend(["-vn".into(), "-c:a".into(), "pcm_s16le".into()]),
            "gif" => args.extend(["-vf".into(), "fps=10,scale=480:480:force_original_aspect_ratio=decrease:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse".into(), "-loop".into(), "0".into()]),
            "png" | "jpg" | "jpeg" | "webp" | "bmp" | "tiff" | "tif" => args.extend(["-frames:v".into(), "1".into()]),
            _ => {}
        }
        args.push(dest.to_string_lossy().into_owned());
        let duration = super::ffprobe_duration_secs(source);
        let res = super::run_ffmpeg_with_progress(&args, duration, progress, &|| cancel.load(std::sync::atomic::Ordering::Relaxed));
        match res {
            Ok(()) => Ok(dest),
            Err(e) => {
                let _ = std::fs::remove_file(&dest);
                Err(e)
            }
        }
    }
}

/// Universal fallback conversion to an arbitrary extension (`ffmpeg` / `magick` / `soffice`).
pub fn convert_any_to_ext(
    source: &Path,
    target_ext: &str,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f64),
) -> anyhow::Result<PathBuf> {
    let ext = target_ext.trim().trim_start_matches('.').to_ascii_lowercase();
    ensure!(!ext.is_empty() && !ext.contains(['/', '\\', '\0']), "invalid target format '{target_ext}'");
    let src_ext = rf_convert::ext_of(source);
    let dir = source.parent().context("source has no parent folder")?;

    // 1. Pure-Rust picture formats when both sides are pictures.
    if rf_convert::is_picture(&src_ext) {
        if let Some(pf) = rf_convert::PictureFormat::of_ext(&ext) {
            return convert::picture(source, pf, &rf_convert::PictureOptions::default());
        }
        if ext == "pdf" {
            let made = convert_documents::pictures_to_pdf(std::slice::from_ref(&source.to_path_buf()), &rf_convert::PictureOptions::default(), cancel, &|_, _, _| {})?;
            return made.map(|m| m.path).context("cancelled");
        }
        if has_tool("magick") {
            let tmp = TempDir::new("rf-magick")?;
            let tmp_out = tmp.path().join(format!("out.{ext}"));
            let out = Command::new("magick")
                .arg(source)
                .arg("-auto-orient")
                .arg(&tmp_out)
                .stdin(Stdio::null())
                .stderr(Stdio::piped())
                .output()
                .context("magick failed to start")?;
            if out.status.success() && tmp_out.is_file() {
                let bytes = std::fs::read(&tmp_out)?;
                return Ok(rf_convert::write_new(dir, &rf_convert::target_name(source, &ext), &bytes)?);
            }
            let err = String::from_utf8_lossy(&out.stderr);
            bail!("ImageMagick failed: {}", err.trim());
        }
    }

    // 2. Office / document conversions via LibreOffice or rf-convert.
    if matches!(src_ext.as_str(), "doc" | "docx" | "odt" | "rtf" | "ppt" | "pptx" | "odp" | "xls" | "xlsx" | "ods")
        && matches!(ext.as_str(), "pdf" | "docx" | "odt" | "rtf" | "txt" | "html" | "ppt" | "pptx" | "odp" | "xls" | "xlsx" | "ods" | "csv")
    {
        return convert_documents::convert_office(source, &ext);
    }
    if let Some(df) = rf_convert::DocFormat::source_of_ext(&src_ext)
        && let Some(target_df) = match ext.as_str() {
            "pdf" => Some(rf_convert::DocFormat::Pdf),
            "docx" => Some(rf_convert::DocFormat::Docx),
            "txt" => Some(rf_convert::DocFormat::Txt),
            "md" => Some(rf_convert::DocFormat::Md),
            "html" | "htm" => Some(rf_convert::DocFormat::Html),
            _ => None,
        }
        && rf_convert::document_targets([df.ext()]).contains(&target_df)
    {
        let conv = rf_convert::convert_document_file(source, target_df)?;
        return conv.files.into_iter().next().context("no output produced");
    }

    // 3. Audio / Video via ffmpeg.
    if rf_convert::is_audio(&src_ext) && has_tool("ffmpeg") {
        let res = convert_audio::convert_ext_with_ffmpeg(
            source,
            &ext,
            &rf_convert::AudioOptions::default(),
            &|_| {},
            &mut |f| progress(f as f64),
            &|| cancel.load(Ordering::Relaxed),
        )?;
        return res.context("cancelled");
    }
    if (rf_convert::is_video(&src_ext) || matches!(src_ext.as_str(), "flv" | "ts" | "vob" | "ogv")) && has_tool("ffmpeg") {
        return convert_video::convert_to_ext(source, &ext, cancel, progress);
    }

    // 4. Table formats via rf-convert.
    if rf_convert::table::TableFormat::reads(&src_ext)
        && let Some(tf) = rf_convert::TableFormat::of_target_name(&ext)
    {
        let files = rf_convert::convert_table_file(source, tf, &rf_convert::TableOptions::default())?;
        return files.into_iter().next().context("no output produced");
    }

    // 5. Generic LibreOffice fallback if it's a PDF/office target, or ffmpeg as last resort.
    if matches!(ext.as_str(), "pdf" | "docx" | "odt" | "rtf" | "txt" | "html") && office_tool().is_some() {
        return convert_documents::convert_office(source, &ext);
    }
    if has_tool("ffmpeg") {
        return convert_video::convert_to_ext(source, &ext, cancel, progress);
    }
    if has_tool("magick") {
        let tmp = TempDir::new("rf-magick")?;
        let tmp_out = tmp.path().join(format!("out.{ext}"));
        let out = Command::new("magick").arg(source).arg(&tmp_out).stdin(Stdio::null()).stderr(Stdio::piped()).output()?;
        if out.status.success() && tmp_out.is_file() {
            let bytes = std::fs::read(&tmp_out)?;
            return Ok(rf_convert::write_new(dir, &rf_convert::target_name(source, &ext), &bytes)?);
        }
    }
    bail!("no available converter for .{src_ext} → .{ext}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rf_convert::{DocFormat, PictureFormat, PictureOptions};

    fn make_png(path: &Path) {
        let mut rgba = vec![0u8; 32 * 32 * 4];
        for y in 0..32u32 {
            for x in 0..32u32 {
                let i = ((y * 32 + x) * 4) as usize;
                rgba[i] = (x * 8) as u8;
                rgba[i + 1] = (y * 8) as u8;
                rgba[i + 2] = 180;
                rgba[i + 3] = 255;
            }
        }
        let bytes = rf_convert::encode_picture(
            rf_convert::Picture { width: 32, height: 32, rgba: &rgba },
            PictureFormat::Png,
            &PictureOptions::default(),
        )
        .unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn converts_pictures_pdfs_docs_audio_and_video_on_linux() {
        let tmp = TempDir::new("rf-conv-linux-test").unwrap();
        let src_png = tmp.path().join("sample.png");
        make_png(&src_png);

        for fmt in [
            PictureFormat::Jpeg,
            PictureFormat::Webp,
            PictureFormat::Bmp,
            PictureFormat::Tiff,
            PictureFormat::Gif,
            PictureFormat::Qoi,
            PictureFormat::Ico,
            PictureFormat::Avif,
            PictureFormat::Jxl,
        ] {
            let out = convert::picture(&src_png, fmt, &PictureOptions::default()).unwrap_or_else(|e| panic!("png->{fmt:?}: {e:#}"));
            assert!(out.is_file() && std::fs::metadata(&out).unwrap().len() > 0, "missing {fmt:?} output");
        }

        let cancel = AtomicBool::new(false);
        let pdf = convert_documents::pictures_to_pdf(std::slice::from_ref(&src_png), &PictureOptions::default(), &cancel, &|_, _, _| {})
            .unwrap()
            .unwrap();
        assert_eq!(pdf.pages, 1);
        assert!(pdf.path.is_file());

        if has_tool("pdftoppm") || has_tool("gs") {
            let pages = convert_documents::pdf_pages(std::slice::from_ref(&pdf.path), PictureFormat::Png, &PictureOptions::default(), 96, &cancel, &|_, _, _| {});
            let made = pages[0].result.as_ref().unwrap();
            assert_eq!(made.len(), 1);
            assert!(made[0].is_file());
        }

        let md = tmp.path().join("note.md");
        std::fs::write(&md, "# Hello\n\nLinux PDF test with **bold** text.\n").unwrap();
        let doc_pdf = rf_convert::convert_document_file(&md, DocFormat::Pdf).unwrap();
        assert!(doc_pdf.files[0].is_file() && std::fs::metadata(&doc_pdf.files[0]).unwrap().len() > 0);

        if has_tool("ffmpeg") {
            let src_wav = tmp.path().join("tone.wav");
            let st = Command::new("ffmpeg")
                .args(["-y", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=0.4"])
                .arg(&src_wav)
                .status()
                .unwrap();
            assert!(st.success());
            for ext in ["mp3", "flac", "m4a", "ogg", "opus"] {
                let out = convert_any_to_ext(&src_wav, ext, &cancel, &mut |_| {}).unwrap_or_else(|e| panic!("wav->{ext}: {e:#}"));
                assert!(out.is_file() && std::fs::metadata(&out).unwrap().len() > 0, "missing {ext} output");
            }

            let src_mp4 = tmp.path().join("clip.mp4");
            let st = Command::new("ffmpeg")
                .args([
                    "-y", "-nostdin", "-loglevel", "error",
                    "-f", "lavfi", "-i", "color=c=blue:s=64x64:d=0.4:r=10",
                    "-f", "lavfi", "-i", "sine=frequency=440:duration=0.4",
                    "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest",
                ])
                .arg(&src_mp4)
                .status()
                .unwrap();
            assert!(st.success());
            for ext in ["webm", "mkv", "gif", "mp3", "png"] {
                let out = convert_video::convert_to_ext(&src_mp4, ext, &cancel, &mut |_| {}).unwrap_or_else(|e| panic!("mp4->{ext}: {e:#}"));
                assert!(out.is_file() && std::fs::metadata(&out).unwrap().len() > 0, "missing video->{ext} output");
            }
        }
    }
}
