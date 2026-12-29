//! Pictures and the pages of PDFs, through the decoders that come with Windows.

use std::fs;
use std::path::{Path, PathBuf};

use windows::core::{Interface, GUID, HSTRING};
use windows::Data::Pdf::PdfDocument;
use windows::Foundation::{PropertyType, PropertyValue};
use windows::Graphics::Imaging::*;
use windows::Storage::Streams::InMemoryRandomAccessStream;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_COLOR_F};
use windows::Win32::System::WinRT::Pdf::{PdfCreateRenderer, PDF_RENDER_PARAMS};

use super::{bad, bare, canvas, ext_of, page_note, pdf, routes, stream, svg, Control, Error, Options, Piece, Quality, Result};

/// Straight blue, green, red and alpha bytes from the top left.
pub struct Pixels {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

/// A picture ready for the screen.
pub struct Look {
    pub w: u32,
    pub h: u32,
    /// How many pages or frames there are to look at.
    pub pages: u32,
    /// Blue, green, red and alpha, with the colours already multiplied by alpha.
    pub px: Vec<u8>,
}

/// Decoding more than this would take gigabytes.
const MOST_PIXELS: u64 = 400_000_000;

fn decoder(p: &Path) -> Result<BitmapDecoder> {
    BitmapDecoder::CreateAsync(&stream::open(p, false)?).and_then(|d| d.join()).map_err(|e| match e.code().0 as u32 {
        // No codec for this kind of file. The common ones are always there, so there the name is wrong.
        0x8898_2f50 | 0xc00d_5212 if ext_of(p).is_ok_and(|e| routes::needs_codec(&e)) => Error::Missing("Windows needs an extension from the Microsoft Store to read this kind of picture.".into()),
        _ => e.into(),
    })
}

/// How many pixels the longer side has.
pub fn longest(p: &Path) -> Option<u32> {
    let d = decoder(p).ok()?;
    Some(d.PixelWidth().ok()?.max(d.PixelHeight().ok()?))
}

/// The frames worth converting: all pages of a TIFF, the largest size of an icon, otherwise the
/// first.
fn frames(d: &BitmapDecoder, ext: &str) -> Result<Vec<IBitmapFrame>> {
    let count = d.FrameCount()?;
    let get = |i| -> Result<IBitmapFrame> { Ok(d.GetFrameAsync(i)?.join()?.cast()?) };
    match ext {
        "tiff" if count > 5000 => Err(Error::Other("This picture has more than 5,000 pages.".into())),
        "tiff" => (0..count).map(get).collect(),
        "ico" => {
            let all = (0..count.min(64)).map(get).collect::<Result<Vec<_>>>()?;
            Ok(all.into_iter().max_by_key(|f| f.PixelWidth().unwrap_or(0)).into_iter().collect())
        }
        _ => Ok(vec![d.cast()?]),
    }
}

/// Reads a frame, upright and in normal colours, no longer than `limit` and turned by quarters.
fn pixels(f: &IBitmapFrame, limit: Option<u32>, turn: u8, alpha: BitmapAlphaMode) -> Result<Pixels> {
    let (mut w, mut h) = (f.OrientedPixelWidth()?, f.OrientedPixelHeight()?);
    if w == 0 || h == 0 || w as u64 * h as u64 > MOST_PIXELS {
        return Err(bad());
    }
    let t = BitmapTransform::new()?;
    if let Some(most) = limit.filter(|l| *l < w.max(h)) {
        let scale = most.max(1) as f64 / w.max(h) as f64;
        w = ((w as f64 * scale).round() as u32).max(1);
        h = ((h as f64 * scale).round() as u32).max(1);
        // Scaling happens before the camera's rotation is applied.
        let (sw, sh) = if f.PixelWidth()? == f.OrientedPixelWidth()? { (w, h) } else { (h, w) };
        t.SetScaledWidth(sw)?;
        t.SetScaledHeight(sh)?;
        t.SetInterpolationMode(BitmapInterpolationMode::Fant)?;
    }
    if turn != 0 {
        t.SetRotation(BitmapRotation(turn as i32))?;
        if turn % 2 == 1 {
            std::mem::swap(&mut w, &mut h);
        }
    }
    let get = |c| f.GetPixelDataTransformedAsync(BitmapPixelFormat::Bgra8, alpha, &t, ExifOrientationMode::RespectExifOrientation, c)?.join()?.DetachPixelData();
    // A broken colour profile is no reason to refuse the picture.
    let data = get(ColorManagementMode::ColorManageToSRgb).or_else(|_| get(ColorManagementMode::DoNotColorManage))?.to_vec();
    if data.len() != w as usize * h as usize * 4 {
        return Err(bad());
    }
    Ok(Pixels { w, h, data })
}

fn encoder(e: &str) -> Result<GUID> {
    Ok(match e {
        "jpg" => BitmapEncoder::JpegEncoderId()?,
        "png" => BitmapEncoder::PngEncoderId()?,
        "bmp" => BitmapEncoder::BmpEncoderId()?,
        "gif" => BitmapEncoder::GifEncoderId()?,
        "tiff" => BitmapEncoder::TiffEncoderId()?,
        _ => return Err(Error::Unsupported),
    })
}

/// Puts a picture on white.
fn flatten(data: &mut [u8]) {
    for p in data.chunks_exact_mut(4) {
        let a = p[3] as u32;
        for b in &mut p[..3] {
            *b = ((*b as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
        }
        p[3] = 255;
    }
}

/// Undoes the multiplication of the colours by alpha.
pub fn straight(data: &mut [u8]) {
    for p in data.chunks_exact_mut(4).filter(|p| !matches!(p[3], 0 | 255)) {
        let a = p[3] as u32;
        p[..3].iter_mut().for_each(|b| *b = ((*b as u32 * 255 + a / 2) / a).min(255) as u8);
    }
}

fn number(v: u16) -> windows::core::Result<BitmapTypedValue> {
    BitmapTypedValue::Create(&PropertyValue::CreateUInt16(v)?, PropertyType::UInt16)
}

fn put(enc: &BitmapEncoder, mut image: Pixels, ext: &str) -> Result<()> {
    let opaque = matches!(ext, "jpg" | "bmp");
    if opaque {
        flatten(&mut image.data);
    }
    let alpha = if opaque { BitmapAlphaMode::Ignore } else { BitmapAlphaMode::Straight };
    enc.SetPixelData(BitmapPixelFormat::Bgra8, alpha, image.w, image.h, 96.0, 96.0, &image.data)?;
    Ok(())
}

pub fn write(path: &Path, e: &str, image: Pixels, quality: Quality) -> Result<()> {
    let out = stream::open(path, true)?;
    let enc = if e == "jpg" {
        let q = match quality {
            Quality::Small => 0.6,
            Quality::Good => 0.87,
            Quality::Best => 0.96,
        };
        let o = BitmapPropertySet::new()?;
        o.Insert(&HSTRING::from("ImageQuality"), &BitmapTypedValue::Create(&PropertyValue::CreateSingle(q)?, PropertyType::Single)?)?;
        BitmapEncoder::CreateWithEncodingOptionsAsync(encoder(e)?, &out, &o)?.join()?
    } else {
        BitmapEncoder::CreateAsync(encoder(e)?, &out)?.join()?
    };
    put(&enc, image, e)?;
    enc.FlushAsync()?.join()?;
    drop(enc);
    out.Close()?;
    Ok(())
}

/// An icon holds the same picture in several sizes.
fn icon(f: &IBitmapFrame, dir: &Path, out: &Path) -> Result<()> {
    let sizes = [16u32, 24, 32, 48, 64, 128, 256];
    let mut head = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut body = Vec::new();
    for side in sizes {
        let image = pixels(f, Some(side), 0, BitmapAlphaMode::Straight)?;
        // Centred on a square, as icons can't be anything else.
        let mut square = vec![0; (side * side * 4) as usize];
        let (left, top) = ((side - image.w.min(side)) / 2, (side - image.h.min(side)) / 2);
        for (y, row) in image.data.chunks_exact(image.w as usize * 4).enumerate() {
            let at = (((top + y as u32) * side + left) * 4) as usize;
            square[at..at + row.len()].copy_from_slice(row);
        }
        let p = dir.join(format!("{side}.png"));
        write(&p, "png", Pixels { w: side, h: side, data: square }, Quality::Best)?;
        let png = fs::read(p)?;
        // 256 is written as 0.
        head.extend([side as u8, side as u8, 0, 0, 1, 0, 32, 0]);
        head.extend((png.len() as u32).to_le_bytes());
        head.extend(((6 + 16 * sizes.len() + body.len()) as u32).to_le_bytes());
        body.extend(png);
    }
    head.extend(body);
    fs::write(out, head)?;
    Ok(())
}

pub fn convert(src: &Path, dir: &Path, to: &str, o: &Options, c: &Control) -> Result<Vec<Piece>> {
    let out = dir.join(format!("result.{to}"));
    let from = ext_of(src)?;
    if to == "pdf" {
        let mut doc = pdf::Writer::new(&out)?;
        page(src, &mut doc, o)?;
        doc.finish()?;
        return Ok(vec![out.into()]);
    }
    let all = frames(&decoder(src)?, &from)?;
    if from == to {
        smaller(src, all.first().ok_or_else(bad)?, &out, to, o)?;
        return Ok(vec![out.into()]);
    }
    let mut made = Vec::new();
    for (i, f) in all.iter().enumerate() {
        c.check()?;
        let out = if all.len() > 1 { dir.join(format!("{i}.{to}")) } else { out.clone() };
        if to == "ico" {
            icon(f, dir, &out)?;
        } else {
            write(&out, to, pixels(f, o.max_side, 0, BitmapAlphaMode::Straight)?, o.quality)?;
        }
        made.push(Piece { path: out, note: if all.len() > 1 { page_note(i, all.len()) } else { String::new() }, links: 0 });
        (c.progress)((i + 1) as f32 / all.len() as f32);
    }
    Ok(made)
}

/// A copy of the same type that takes up less room, or says less about where it is from. The picture
/// is only written again when there is something to gain from it.
fn smaller(src: &Path, f: &IBitmapFrame, out: &Path, kind: &str, o: &Options) -> Result<()> {
    let old = fs::read(src)?;
    let shrinks = o.max_side.is_some_and(|m| f.OrientedPixelWidth().unwrap_or(0).max(f.OrientedPixelHeight().unwrap_or(0)) > m);
    if shrinks || kind == "jpg" && o.quality != Quality::Best {
        write(out, kind, pixels(f, o.max_side, 0, BitmapAlphaMode::Straight)?, o.quality)?;
        if !o.strip_metadata && kind == "jpg" {
            copy_details(src, out)?;
        }
        if shrinks || fs::metadata(out)?.len() < old.len() as u64 {
            return Ok(());
        }
        fs::remove_file(out)?;
    }
    let new = match kind {
        _ if !o.strip_metadata => Some(old),
        "png" => bare::png(&old),
        _ => bare::jpeg(&old, direction(&old).map_or(1, |d| d.1)),
    };
    match new {
        Some(b) => Ok(fs::write(out, b)?),
        None => write(out, kind, pixels(f, None, 0, BitmapAlphaMode::Straight)?, Quality::Best),
    }
}

/// Adds a picture to a PDF as a page, or several when it has several.
pub fn page(src: &Path, doc: &mut pdf::Writer, o: &Options) -> Result<()> {
    let from = ext_of(src)?;
    if from == "svg" {
        let mut p = svg::render(src, svg::Size::Longest(2400))?;
        straight(&mut p.data);
        return lossless(p, doc);
    }
    let d = decoder(src)?;
    let all = frames(&d, &from)?;
    if from == "jpg" && o.max_side.is_none() && o.quality != Quality::Small {
        let bytes = fs::read(src)?;
        // A plain upright JPEG goes in as it is.
        if direction(&bytes).is_none_or(|v| v.1 == 1) && is_plain_rgb(&bytes) {
            return doc.picture(d.PixelWidth()?, d.PixelHeight()?, "/Filter /DCTDecode", &bytes);
        }
    }
    for f in &all {
        let mut p = pixels(f, o.max_side, 0, BitmapAlphaMode::Straight)?;
        if matches!(from.as_str(), "png" | "bmp" | "gif" | "ico" | "tiff") {
            lossless(p, doc)?;
        } else {
            flatten(&mut p.data);
            doc.picture(p.w, p.h, "/Filter /DCTDecode", &jpeg(p, o.quality)?)?;
        }
    }
    Ok(())
}

/// A JPEG in memory.
fn jpeg(p: Pixels, q: Quality) -> Result<Vec<u8>> {
    let q = match q {
        Quality::Small => 0.6f32,
        Quality::Good => 0.87,
        Quality::Best => 0.96,
    };
    let s = InMemoryRandomAccessStream::new()?;
    let o = BitmapPropertySet::new()?;
    o.Insert(&HSTRING::from("ImageQuality"), &BitmapTypedValue::Create(&PropertyValue::CreateSingle(q)?, PropertyType::Single)?)?;
    let enc = BitmapEncoder::CreateWithEncodingOptionsAsync(encoder("jpg")?, &s, &o)?.join()?;
    put(&enc, p, "jpg")?;
    enc.FlushAsync()?.join()?;
    let len = s.Size()? as u32;
    let r = windows::Storage::Streams::DataReader::CreateDataReader(&s.GetInputStreamAt(0)?)?;
    r.LoadAsync(len)?.join()?;
    let mut v = vec![0; len as usize];
    r.ReadBytes(&mut v)?;
    Ok(v)
}

/// Screenshots and drawings stay sharp: each row is stored as its difference to the one above.
fn lossless(mut p: Pixels, doc: &mut pdf::Writer) -> Result<()> {
    use std::io::Write;
    flatten(&mut p.data);
    let row = p.w as usize * 3;
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(5));
    let (mut above, mut line) = (vec![0u8; row], vec![0u8; row]);
    let mut out = vec![2u8; row + 1];
    for r in p.data.chunks_exact(p.w as usize * 4) {
        for (d, s) in line.chunks_exact_mut(3).zip(r.chunks_exact(4)) {
            d.copy_from_slice(&[s[2], s[1], s[0]]);
        }
        for i in 0..row {
            out[i + 1] = line[i].wrapping_sub(above[i]);
        }
        z.write_all(&out)?;
        std::mem::swap(&mut above, &mut line);
    }
    let kind = format!("/Filter /FlateDecode /DecodeParms << /Predictor 15 /Colors 3 /BitsPerComponent 8 /Columns {} >>", p.w);
    doc.picture(p.w, p.h, &kind, &z.finish()?)
}

/// Whether a JPEG has the three ordinary colour channels. Files for printing have four.
fn is_plain_rgb(b: &[u8]) -> bool {
    let mut at = 2;
    while let Some(&[0xff, m, a, l]) = b.get(at..at + 4) {
        // The start of a frame says how many channels there are.
        if matches!(m, 0xc0..=0xc2) {
            return b.get(at + 9) == Some(&3);
        }
        at += 2 + u16::from_be_bytes([a, l]) as usize;
    }
    false
}

/// Pictures as the frames of an animation. All get the size of the first.
pub fn animate(sources: &[PathBuf], ms: u32, out: &Path, o: &Options, c: &Control) -> Result<()> {
    let limit = Some(o.max_side.unwrap_or(1280));
    gif(out, sources.len(), ms, c, |i| {
        let f = frames(&decoder(&sources[i])?, &ext_of(&sources[i])?)?;
        pixels(f.first().ok_or_else(bad)?, limit, 0, BitmapAlphaMode::Straight)
    })
}

pub fn gif(out: &Path, count: usize, ms: u32, c: &Control, mut get: impl FnMut(usize) -> Result<Pixels>) -> Result<()> {
    if count == 0 {
        return Err(bad());
    }
    let s = stream::open(out, true)?;
    let enc = BitmapEncoder::CreateAsync(encoder("gif")?, &s)?.join()?;
    // Repeats forever, which has to be said in the words of an old browser.
    let app = BitmapPropertySet::new()?;
    let bytes = |b: &[u8]| -> windows::core::Result<BitmapTypedValue> { BitmapTypedValue::Create(&PropertyValue::CreateUInt8Array(b)?, PropertyType::UInt8Array) };
    app.Insert(&HSTRING::from("/appext/Application"), &bytes(b"NETSCAPE2.0")?)?;
    app.Insert(&HSTRING::from("/appext/Data"), &bytes(&[3, 1, 0, 0, 0])?)?;
    let _ = enc.BitmapContainerProperties()?.SetPropertiesAsync(&app)?.join();
    let mut size = None;
    for i in 0..count {
        c.check()?;
        let mut image = get(i)?;
        let (w, h) = *size.get_or_insert((image.w, image.h));
        if (w, h) != (image.w, image.h) {
            image = fit(&image, w, h);
        }
        put(&enc, image, "gif")?;
        let p = BitmapPropertySet::new()?;
        p.Insert(&HSTRING::from("/grctlext/Delay"), &number((ms / 10).clamp(2, 6000) as u16)?)?;
        enc.BitmapProperties()?.SetPropertiesAsync(&p)?.join()?;
        if i + 1 < count {
            enc.GoToNextFrameAsync()?.join()?;
        }
        (c.progress)((i + 1) as f32 / count as f32);
    }
    enc.FlushAsync()?.join()?;
    drop(enc);
    s.Close()?;
    Ok(())
}

/// Scales a picture into a box of another shape, with white around it.
fn fit(p: &Pixels, w: u32, h: u32) -> Pixels {
    let scale = (w as f64 / p.w as f64).min(h as f64 / p.h as f64);
    let (iw, ih) = (((p.w as f64 * scale) as u32).clamp(1, w), ((p.h as f64 * scale) as u32).clamp(1, h));
    let (left, top) = ((w - iw) / 2, (h - ih) / 2);
    let mut data = vec![255; w as usize * h as usize * 4];
    for y in 0..ih {
        for x in 0..iw {
            let from = ((y as u64 * p.h as u64 / ih as u64) * p.w as u64 + x as u64 * p.w as u64 / iw as u64) as usize * 4;
            let to = ((y + top) as usize * w as usize + (x + left) as usize) * 4;
            data[to..to + 4].copy_from_slice(&p.data[from..from + 4]);
        }
    }
    Pixels { w, h, data }
}

fn open_pdf(src: &Path) -> Result<PdfDocument> {
    PdfDocument::LoadFromStreamAsync(&stream::open(src, false)?).and_then(|d| d.join()).map_err(|e| match e.code().0 as u32 {
        0x8007_052b => Error::Unreadable("This PDF has a password.".into()),
        _ => e.into(),
    })
}

fn render(doc: &PdfDocument, page: u32, size: impl Fn(f32, f32) -> f32) -> Result<Pixels> {
    let page = doc.GetPage(page)?;
    let z = page.Size()?;
    let scale = size(z.Width, z.Height);
    let side = |v: f32| (v * scale).round().clamp(1.0, 12000.0) as u32;
    let (w, h) = (side(z.Width), side(z.Height));
    let white = D2D_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
    let how = PDF_RENDER_PARAMS { DestinationWidth: w, DestinationHeight: h, BackgroundColor: white, IgnoreHighContrast: true, ..Default::default() };
    let data = canvas::draw(w, h, |ctx, device| unsafe {
        // Windows leaves the paper out when anything on the page is see-through.
        ctx.Clear(Some(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }));
        PdfCreateRenderer(device)?.RenderPageToDeviceContext(&page, ctx, Some(&how))
    })?;
    Ok(Pixels { w, h, data })
}

/// Each page of a PDF as a picture, sharp enough to print.
pub fn pages(src: &Path, dir: &Path, to: &str, o: &Options, c: &Control) -> Result<Vec<Piece>> {
    let doc = open_pdf(src)?;
    let count = doc.PageCount()?;
    let mut made = Vec::new();
    for i in 0..count {
        c.check()?;
        let image = render(&doc, i, |w, h| o.max_side.map_or(2.0, |m| m as f32 / w.max(h)).min(8000.0 / w.max(h)))?;
        let path = dir.join(format!("{i}.{to}"));
        write(&path, to, image, o.quality)?;
        made.push(Piece { path, note: page_note(i as usize, count as usize), links: 0 });
        (c.progress)((i + 1) as f32 / count as f32);
    }
    Ok(made)
}

/// A page or picture for the screen, no larger than the given box.
pub fn look(src: &Path, w: u32, h: u32, page: u32) -> Result<Look> {
    super::runtime();
    let (w, h) = (w.clamp(1, 8000), h.clamp(1, 8000));
    let ext = ext_of(src)?;
    let done = |p: Pixels, pages| Ok(Look { w: p.w, h: p.h, pages, px: p.data });
    match ext.as_str() {
        "ttf" | "otf" | "ttc" | "otc" | "woff" | "woff2" => super::specimen::draw(src, w, h, page),
        "pdf" => {
            let doc = open_pdf(src)?;
            let count = doc.PageCount()?;
            done(render(&doc, page.min(count.saturating_sub(1)), |pw, ph| (w as f32 / pw).min(h as f32 / ph))?, count)
        }
        "svg" => done(svg::render(src, svg::Size::Within(w, h))?, 1),
        _ => {
            let all = frames(&decoder(src)?, &ext)?;
            let f = all.get(page as usize).or(all.first()).ok_or_else(bad)?;
            let (fw, fh) = (f.OrientedPixelWidth()?.max(1) as f64, f.OrientedPixelHeight()?.max(1) as f64);
            let scale = (w as f64 / fw).min(h as f64 / fh).min(1.0);
            let limit = (scale < 1.0).then(|| (fw.max(fh) * scale).round().max(1.0) as u32);
            done(pixels(f, limit, 0, BitmapAlphaMode::Premultiplied)?, all.len() as u32)
        }
    }
}

/// Where a JPEG keeps what the camera wrote about it.
fn details(b: &[u8]) -> Option<(usize, usize)> {
    if !b.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut at = 2;
    while b.get(at) == Some(&0xff) {
        let marker = *b.get(at + 1)?;
        if marker == 0xff {
            // There can be any number of these in between.
            at += 1;
            continue;
        }
        if matches!(marker, 0xda | 0xd9) {
            break;
        }
        let len = u16::from_be_bytes(b.get(at + 2..at + 4)?.try_into().ok()?) as usize;
        let end = at + len + 2;
        if len < 2 {
            return None;
        }
        if marker == 0xe1 && b.get(at + 4..end)?.starts_with(b"Exif\0\0") {
            return Some((at, end));
        }
        at = end;
    }
    None
}

/// Which way up a JPEG is, and where that is written.
fn direction(b: &[u8]) -> Option<(usize, u8)> {
    let (start, end) = details(b)?;
    let base = start + 10;
    let t = b.get(base..end)?;
    let little = t.starts_with(b"II");
    let short = |i: usize| {
        let v: [u8; 2] = t.get(i..i + 2)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(v) } else { u16::from_be_bytes(v) })
    };
    let v: [u8; 4] = t.get(4..8)?.try_into().ok()?;
    let list = if little { u32::from_le_bytes(v) } else { u32::from_be_bytes(v) } as usize;
    for i in 0..short(list)? as usize {
        let at = list + 2 + 12 * i;
        if short(at)? == 274 && short(at + 2)? == 3 {
            // Some write a zero when they don't know.
            let v = short(at + 8)?;
            return (v <= 8).then(|| (base + at + 8 + usize::from(!little), v.max(1) as u8));
        }
    }
    None
}

/// Makes room for the direction in a JPEG that doesn't have it. What the camera wrote stays where it
/// is, since much of it says where something else is. Only the list of it moves to the end.
fn with_direction(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = b.to_vec();
    let Some((start, end)) = details(b) else {
        // The block that has to be the first one stays that.
        let first = b.get(2..4)? == [0xff, 0xe0];
        let at = if first { 4 + u16::from_be_bytes(b.get(4..6)?.try_into().ok()?) as usize } else { 2 };
        if at > b.len() {
            return None;
        }
        out.splice(at..at, bare::upright(1));
        return Some(out);
    };
    let t = b.get(start + 10..end)?;
    let little = t.starts_with(b"II");
    let short = |b: &[u8], i: usize| {
        let v: [u8; 2] = b.get(i..i + 2)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(v) } else { u16::from_be_bytes(v) })
    };
    let v: [u8; 4] = t.get(4..8)?.try_into().ok()?;
    let list = if little { u32::from_le_bytes(v) } else { u32::from_be_bytes(v) } as usize;
    let n = short(t, list)?;
    let rows = t.get(list + 2..list + 2 + 12 * n as usize)?;
    let next = t.get(list + 2 + rows.len()..list + 6 + rows.len())?;
    let names: Vec<u16> = rows.chunks_exact(12).filter_map(|r| short(r, 0)).collect();
    if names.contains(&274) {
        return None;
    }
    let mut new = if t.len() % 2 == 1 { vec![0] } else { vec![] };
    let place = ((t.len() + new.len()) as u32, if little { u32::to_le_bytes } else { u32::to_be_bytes });
    let two = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
    let at = 12 * names.iter().position(|&t| t > 274).unwrap_or(names.len());
    new.extend(two(n.checked_add(1)?));
    new.extend(&rows[..at]);
    // Number 274, one short number, which is a 1.
    for v in [two(274), two(3)] {
        new.extend(v);
    }
    new.extend((place.1)(1));
    new.extend(two(1));
    new.extend([0, 0]);
    new.extend(&rows[at..]);
    new.extend(next);
    let len = u16::try_from(end - start - 2 + new.len()).ok()?;
    out.splice(end..end, new);
    out[start + 2..start + 4].copy_from_slice(&len.to_be_bytes());
    out[start + 14..start + 18].copy_from_slice(&(place.1)(place.0));
    Some(out)
}

/// Takes over camera, date and place from the original. The new picture is already upright.
fn copy_details(src: &Path, dest: &Path) -> Result<()> {
    let mut b = fs::read(src)?;
    if let Some((start, end)) = details(&b) {
        if let Some((at, _)) = direction(&b) {
            b[at] = 1;
        }
        let mut image = fs::read(dest)?;
        if image.len() < 2 {
            return Err(bad());
        }
        image.splice(2..2, b[start..end].iter().copied());
        fs::write(dest, image)?;
    }
    Ok(())
}

pub fn rotate(src: &Path, turn: u8, out: &Path, c: &Control) -> Result<()> {
    let e = ext_of(src)?;
    let d = decoder(src)?;
    if e == "jpg" {
        let mut b = fs::read(src)?;
        if !b.starts_with(&[0xff, 0xd8]) {
            return Err(bad());
        }
        if direction(&b).is_none() {
            b = with_direction(&b).unwrap_or(b);
        }
        if let Some((at, mut v)) = direction(&b) {
            for _ in 0..turn {
                v = [0, 6, 7, 8, 5, 2, 3, 4, 1][v as usize];
            }
            b[at] = v;
            c.check()?;
            fs::write(out, b)?;
            return Ok(());
        }
    }
    if d.FrameCount()? > 1 {
        return Err(Error::Other("Pictures with several frames can\u{2019}t be turned.".into()));
    }
    write(out, &e, pixels(&d.cast()?, None, turn, BitmapAlphaMode::Straight)?, Quality::Best)?;
    if e == "jpg" { copy_details(src, out) } else { Ok(()) }
}

/// Everything in a picture that is already open.
pub fn whole(d: &BitmapDecoder) -> Result<Pixels> {
    pixels(&d.cast()?, None, 0, BitmapAlphaMode::Straight)
}
