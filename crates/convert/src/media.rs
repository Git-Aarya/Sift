//! Sound and video, with the encoders Windows has. They use the graphics chip where they can.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{Interface, HSTRING};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Imaging::BitmapDecoder;
use windows::Media::Core::MediaSource;
use windows::Media::Editing::*;
use windows::Media::MediaProperties::*;
use windows::Media::Playback::MediaPlayer;
use windows::Media::Transcoding::{MediaTranscoder, TranscodeFailureReason};
use windows::Storage::StorageFile;
use windows_collections::IIterable;
use windows_future::{AsyncActionProgressHandler, AsyncStatus, IAsyncInfo};

use super::{bad, images, stream, Control, Error, Options, Quality, Result};

/// One second in the units Windows counts in.
const SECOND: i64 = 10_000_000;

fn open(p: &Path) -> Result<StorageFile> {
    Ok(StorageFile::GetFileFromPathAsync(&HSTRING::from(p.as_os_str()))?.join()?)
}

/// Seconds of a sound or video.
pub fn length(p: &Path) -> Option<f64> {
    let f = open(p).ok()?;
    let props = f.Properties().ok()?;
    let video = props.GetVideoPropertiesAsync().and_then(|v| v.join()).and_then(|v| v.Duration()).map(|d| d.Duration).unwrap_or(0);
    let d = if video > 0 { video } else { props.GetMusicPropertiesAsync().and_then(|v| v.join()).and_then(|v| v.Duration()).map(|d| d.Duration).unwrap_or(0) };
    (d > 0).then(|| d as f64 / SECOND as f64)
}

/// Plays a sound from some second on, until it is over or `stop` is set. It says now and then which
/// second it is at, and how many there are.
pub fn play(p: &Path, from: f64, stop: &AtomicBool, mut tell: impl FnMut(f64, f64)) -> Result<()> {
    struct Playing(MediaPlayer);
    impl Drop for Playing {
        fn drop(&mut self) {
            let _ = self.0.Pause();
            let _ = self.0.Close();
        }
    }
    const READY: u8 = 1;
    const OVER: u8 = 2;
    const WRONG: u8 = 3;
    super::runtime();
    let player = Playing(MediaPlayer::new()?);
    // The keys for music and the panel Windows has for it belong to music programs.
    player.0.CommandManager()?.SetIsEnabled(false)?;
    let state = Arc::new(AtomicU8::new(0));
    let to = |n: u8| {
        let s = state.clone();
        move || s.fetch_max(n, Ordering::Relaxed)
    };
    let (ready, over, wrong) = (to(READY), to(OVER), to(WRONG));
    player.0.MediaOpened(&TypedEventHandler::new(move |_, _| {
        ready();
        Ok(())
    }))?;
    player.0.MediaEnded(&TypedEventHandler::new(move |_, _| {
        over();
        Ok(())
    }))?;
    player.0.MediaFailed(&TypedEventHandler::new(move |_, _| {
        wrong();
        Ok(())
    }))?;
    let kind = match super::ext_of(p)?.as_str() {
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" | "m4b" | "mp4" => "audio/mp4",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "wma" => "audio/x-ms-wma",
        "ogg" | "oga" | "opus" => "audio/ogg",
        _ => "",
    };
    // It can still get another name or be deleted while it is played.
    player.0.SetSource(&MediaSource::CreateFromStream(&stream::open(p, false)?, &HSTRING::from(kind))?)?;
    let seconds = |t: TimeSpan| t.Duration as f64 / SECOND as f64;
    let session = player.0.PlaybackSession()?;
    let (start, mut playing, mut said) = (Instant::now(), false, Instant::now());
    while !stop.load(Ordering::Relaxed) {
        match state.load(Ordering::Relaxed) {
            OVER => return Ok(()),
            WRONG => return Err(unreadable()),
            READY if !playing => {
                if from > 0.0 {
                    session.SetPosition(TimeSpan { Duration: (from * SECOND as f64) as i64 })?;
                }
                player.0.Play()?;
                playing = true;
            }
            0 if start.elapsed() > Duration::from_secs(20) => return Err(unreadable()),
            _ => {}
        }
        if playing && said.elapsed() > Duration::from_millis(200) {
            said = Instant::now();
            tell(seconds(session.Position()?), seconds(session.NaturalDuration()?));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

/// How many pixels the longer side of a video has.
pub fn longest(p: &Path) -> Option<u32> {
    let v = MediaEncodingProfile::CreateFromStreamAsync(&stream::open(p, false).ok()?).and_then(|v| v.join()).and_then(|v| v.Video()).ok()?;
    Some(v.Width().ok()?.max(v.Height().ok()?)).filter(|n| *n > 0)
}

fn unreadable() -> Error {
    Error::Unreadable("Windows can\u{2019}t read this file. Installing FFmpeg adds support for many more kinds.".into())
}

pub fn convert(src: &Path, out: &Path, to: &str, o: &Options, c: &Control) -> Result<()> {
    let file = open(src)?;
    if to == "gif" {
        return animate(&file, out, o, c);
    }
    // Windows doesn't open every file that it finds: a path can be too long for that.
    let about = || MediaEncodingProfile::CreateFromFileAsync(&file)?.join().or_else(|_| MediaEncodingProfile::CreateFromStreamAsync(&stream::open(src, false)?)?.join());
    let q = match o.quality {
        Quality::Small => AudioEncodingQuality::Low,
        Quality::Good => AudioEncodingQuality::Medium,
        Quality::Best => AudioEncodingQuality::High,
    };
    let v = VideoEncodingQuality::HD1080p;
    let profile = match to {
        "mp3" => MediaEncodingProfile::CreateMp3(q)?,
        "m4a" => MediaEncodingProfile::CreateM4a(q)?,
        // These two lose nothing, so there is no reason to go below what CDs have.
        "wav" => MediaEncodingProfile::CreateWav(AudioEncodingQuality::High)?,
        "flac" => MediaEncodingProfile::CreateFlac(AudioEncodingQuality::High)?,
        "wma" => MediaEncodingProfile::CreateWma(q)?,
        "mp4" => MediaEncodingProfile::CreateMp4(v)?,
        "wmv" => MediaEncodingProfile::CreateWmv(v)?,
        _ => return Err(Error::Unsupported),
    };
    if matches!(to, "mp4" | "wmv") {
        // The same size and speed as the original, with as many bits as that needs.
        let from = about().map_err(|_| unreadable())?.Video().map_err(|_| unreadable())?;
        let video = profile.Video()?;
        let (w, h) = (from.Width()?, from.Height()?);
        if w == 0 || h == 0 {
            return Err(Error::Unreadable("There\u{2019}s no picture in this file, only sound.".into()));
        }
        let scale = o.max_side.map_or(1.0, |m| (m as f64 / w.max(h) as f64).min(1.0));
        let even = |v: u32| (((v as f64 * scale).round() as u32) & !1).max(2);
        let (w, h) = (even(w), even(h));
        let rate = from.FrameRate()?;
        let (num, den) = (rate.Numerator()?, rate.Denominator()?.max(1));
        let fps = num as f64 / den as f64;
        if (1.0..=240.0).contains(&fps) {
            video.FrameRate()?.SetNumerator(num)?;
            video.FrameRate()?.SetDenominator(den)?;
        }
        video.SetWidth(w)?;
        video.SetHeight(h)?;
        let bits = match o.quality {
            Quality::Small => 0.05,
            Quality::Good => 0.1,
            Quality::Best => 0.18,
        };
        // A copy of the same type is only worth making when it gets smaller.
        let same = src.extension().is_some_and(|e| e.eq_ignore_ascii_case(to));
        let most = match from.Bitrate()? {
            now if same && now > 0 => (now as f64 * 0.7).max(300_000.0),
            _ => 100_000_000.0,
        };
        video.SetBitrate((w as f64 * h as f64 * fps.clamp(10.0, 60.0) * bits).max(300_000.0).min(most) as u32)?;
    } else if about().is_ok_and(|p| p.Video().is_ok() && p.Audio().is_err()) {
        return Err(Error::Unreadable("This video has no sound.".into()));
    }
    let from = file.OpenReadAsync()?.join().and_then(|s| s.cast()).or_else(|_| stream::open(src, false))?;
    let target = stream::open(out, true)?;
    let engine = MediaTranscoder::new()?;
    engine.SetHardwareAccelerationEnabled(true)?;
    engine.SetAlwaysReencode(true)?;
    let ready = engine.PrepareStreamTranscodeAsync(&from, &target, &profile)?.join().map_err(|_| unreadable())?;
    if !ready.CanTranscode()? {
        return Err(match ready.FailureReason()? {
            TranscodeFailureReason::CodecNotFound => unreadable(),
            _ => bad(),
        });
    }
    let run = ready.TranscodeAsync()?;
    let length = length(src);
    let info = run.cast::<IAsyncInfo>()?;
    (c.progress)(-1.0);
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = run.SetProgress(&AsyncActionProgressHandler::new(move |_, p| {
        let _ = tx.send(*p);
        Ok(())
    }));
    while info.Status()? == AsyncStatus::Started {
        if c.check().is_err() {
            info.Cancel()?;
            // The file stays in use until it has really stopped.
            for _ in 0..40 {
                if info.Status()? != AsyncStatus::Started {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            return Err(Error::Cancelled);
        }
        if let Some(p) = rx.try_iter().last().filter(|_| length.is_some()) {
            (c.progress)((p / 100.0) as f32);
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    run.GetResults()?;
    target.Close()?;
    Ok(())
}

/// The first half minute as an animation.
fn animate(file: &StorageFile, out: &Path, o: &Options, c: &Control) -> Result<()> {
    const STEP: i64 = SECOND / 12;
    let clip = MediaClip::CreateFromFileAsync(file)?.join().map_err(|_| unreadable())?;
    let video = clip.GetVideoEncodingProperties()?;
    let (w, h) = (video.Width()?.max(1), video.Height()?.max(1));
    let side = o.max_side.unwrap_or(480).min(960);
    let scale = (side as f64 / w.max(h) as f64).min(1.0);
    let (w, h) = (((w as f64 * scale) as i32).max(1), ((h as f64 * scale) as i32).max(1));
    let all = MediaComposition::new()?;
    all.Clips()?.Append(&clip)?;
    // Times are rounded to milliseconds, and there is no picture at the very end.
    let length = (all.Duration()?.Duration - SECOND / 1000).clamp(1, 30 * SECOND);
    let count = ((length + STEP - 1) / STEP) as usize;
    let mut few = std::collections::VecDeque::new();
    images::gif(out, count, 80, c, |i| {
        if few.is_empty() {
            // Each question starts to read the video anew, so ask for a few at once.
            let times: Vec<_> = (i..(i + 24).min(count)).map(|i| TimeSpan { Duration: i as i64 * STEP }).collect();
            few.extend(all.GetThumbnailsAsync(&IIterable::from(times), w, h, VideoFramePrecision::NearestFrame)?.join()?);
        }
        let s = few.pop_front().ok_or_else(bad)?;
        images::whole(&BitmapDecoder::CreateAsync(&s)?.join()?)
    })
}
