//! 解碼、重新編碼和縮小圖片。這裡不碰資料庫；對應 images.py 裡用 Pillow 做的部分。
//!
//! 上傳的圖片一定重新編碼，EXIF（GPS 等）和不屬於圖片的內容就不會留下。SVG 可以帶程式，一律不收。

use std::{
    fs,
    io::{self, Cursor, Write},
    path::Path,
};

use chrono::{DateTime, Utc};
use fast_image_resize as resize;
use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat,
    codecs::{gif::GifDecoder, jpeg::JpegDecoder, webp::WebPDecoder},
    metadata::{LoopCount, Orientation},
};
use tempfile::NamedTempFile;

use crate::{files, photo_dates};

const MAX_PIXELS: u64 = 40_000_000;
const MAX_FRAMES: u64 = 500;

pub enum Problem {
    WrongKind,
    TooLarge,
    Unreadable,
}

impl Problem {
    pub fn text(&self) -> &'static str {
        match self {
            Problem::WrongKind => "只接受 PNG、JPEG、GIF 或 WebP 圖片。",
            Problem::TooLarge => "圖片尺寸過大（上限 4000 萬像素）。",
            Problem::Unreadable => "圖片無法讀取，可能已損壞。",
        }
    }
}

/// 解碼和編碼的各種錯誤對使用者來說都一樣。
fn unreadable<E>(_: E) -> Problem {
    Problem::Unreadable
}

pub struct Picture {
    pub bytes: Vec<u8>,
    pub format: &'static str,
    pub width: u32,
    pub height: u32,
    pub taken: Option<(DateTime<Utc>, Option<i16>)>,
}

/// 由開頭的位元組決定格式；檔名和瀏覽器說的種類都不算。
fn sniff(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if data.starts_with(b"\xff\xd8\xff") {
        Some("jpeg")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("gif")
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        Some("webp")
    } else {
        None
    }
}

fn check_size((width, height): (u32, u32), frames: u64) -> Result<(), Problem> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_PIXELS || frames > MAX_FRAMES || pixels * frames > MAX_PIXELS * 4 { Err(Problem::TooLarge) } else { Ok(()) }
}

pub fn reencode(data: &[u8]) -> Result<Picture, Problem> {
    let format = sniff(data).ok_or(Problem::WrongKind)?;
    let (bytes, (width, height), exif) = match format {
        "png" => png(data)?,
        "jpeg" => jpeg(data)?,
        "gif" => gif(data)?,
        _ => webp(data)?,
    };
    Ok(Picture { bytes, format, width, height, taken: exif.as_deref().and_then(photo_dates::taken) })
}

/// 編碼後的內容、大小，以及原本的 EXIF。
type Encoded = Result<(Vec<u8>, (u32, u32), Option<Vec<u8>>), Problem>;

/// PNG 不失真，所以像素、調色盤和位元深度都照原樣，只是重新壓縮。
fn png(data: &[u8]) -> Encoded {
    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_ignore_text_chunk(true);
    let mut reader = decoder.read_info().map_err(unreadable)?;
    let info = reader.info();
    let size = (info.width, info.height);
    check_size(size, 1)?;
    let exif = info.exif_metadata.as_ref().map(|exif| exif.to_vec());
    let mut wanted = png::Info::with_size(size.0, size.1);
    (wanted.color_type, wanted.bit_depth) = (info.color_type, info.bit_depth);
    wanted.palette = info.palette.clone();
    wanted.trns = info.trns.clone();
    wanted.icc_profile = info.icc_profile.clone();

    let turned = exif.as_deref().and_then(Orientation::from_exif_chunk).filter(|turn| *turn != Orientation::NoTransforms);
    let mut pixels = Vec::new();
    let mut size = size;
    if let Some(turn) = turned {
        let mut image = image::load_from_memory_with_format(data, ImageFormat::Png).map_err(unreadable)?;
        image.apply_orientation(turn);
        size = (image.width(), image.height());
        (wanted.width, wanted.height) = size;
        (wanted.bit_depth, wanted.palette, wanted.trns) = (png::BitDepth::Eight, None, None);
        (wanted.color_type, pixels) = if image.color().has_alpha() {
            (png::ColorType::Rgba, image.into_rgba8().into_raw())
        } else {
            (png::ColorType::Rgb, image.into_rgb8().into_raw())
        };
    } else {
        pixels.resize(reader.output_buffer_size().ok_or(Problem::TooLarge)?, 0);
        reader.next_frame(&mut pixels).map_err(unreadable)?;
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::with_info(&mut out, wanted).map_err(unreadable)?;
    encoder.set_compression(png::Compression::Balanced);
    let mut writer = encoder.write_header().map_err(unreadable)?;
    writer.write_image_data(&pixels).map_err(unreadable)?;
    writer.finish().map_err(unreadable)?;
    Ok((out, size, exif))
}

/// 圖片、EXIF、色彩描述檔。
type Upright = (DynamicImage, Option<Vec<u8>>, Option<Vec<u8>>);

/// 依 EXIF 轉正；轉過之後的大小才是圖片的大小。
fn upright(mut decoder: impl ImageDecoder) -> Result<Upright, Problem> {
    let exif = decoder.exif_metadata().ok().flatten();
    let profile = decoder.icc_profile().ok().flatten();
    let turn = exif.as_deref().and_then(|exif| Orientation::from_exif_chunk(exif.strip_prefix(b"Exif\0\0").unwrap_or(exif)));
    let mut image = DynamicImage::from_decoder(decoder).map_err(unreadable)?;
    image.apply_orientation(turn.unwrap_or(Orientation::NoTransforms));
    Ok((image, exif, profile))
}

/// 圖片內容從哪裡開始；前面的 EXIF 可能有自己的縮圖，不能算進去。
fn scan_start(data: &[u8]) -> Option<usize> {
    let mut at = 2;
    loop {
        let marker = *data.get(at + 1)?;
        match (data[at], marker) {
            (0xff, 0xff) => at += 1,
            (0xff, 0xda) => return Some(at + 2),
            (0xff, 0x01 | 0xd0..=0xd8) => at += 2,
            (0xff, _) => at += 2 + usize::from(u16::from_be_bytes([*data.get(at + 2)?, *data.get(at + 3)?])),
            _ => at += 1,
        }
    }
}

/// 檔案不完整時，解碼器平常會用灰色補上而不回報。沒有結尾的檔案要用嚴格的方式再確認一次。
fn check_ending(data: &[u8]) -> Result<(), Problem> {
    const END: &[u8] = b"\xff\xd9";
    let start = scan_start(data).ok_or(Problem::Unreadable)?;
    if data[start..].windows(2).any(|pair| pair == END) {
        return Ok(());
    }
    let whole = [data, END].concat();
    let options = zune_core::options::DecoderOptions::default().set_strict_mode(true).set_max_width(65_535).set_max_height(65_535);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(zune_core::bytestream::ZCursor::new(&whole), options);
    decoder.decode_headers().map_err(unreadable)?;
    let (width, height) = decoder.dimensions().ok_or(Problem::Unreadable)?;
    check_size((width as u32, height as u32), 1)?;
    decoder.decode().map(drop).map_err(unreadable)
}

fn jpeg(data: &[u8]) -> Encoded {
    check_ending(data)?;
    let decoder = JpegDecoder::new(Cursor::new(data)).map_err(unreadable)?;
    check_size(decoder.dimensions(), 1)?;
    let (image, exif, profile) = upright(decoder)?;
    let (width, height) = (image.width(), image.height());
    let side = |length: u32| u16::try_from(length).map_err(unreadable);
    let (across, down) = (side(width)?, side(height)?);
    let is_gray = matches!(image, DynamicImage::ImageLuma8(_));

    let mut out = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut out, 90);
    encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
    encoder.set_optimized_huffman_tables(true);
    // CMYK 已經轉成 RGB，原本的色彩描述檔就不能用了。
    let space: &[u8] = if is_gray { b"GRAY" } else { b"RGB " };
    if let Some(profile) = profile.filter(|profile| profile.get(16..20) == Some(space)) {
        encoder.add_icc_profile(&profile).map_err(unreadable)?;
    }
    let done = if is_gray {
        encoder.encode(&image.into_luma8(), across, down, jpeg_encoder::ColorType::Luma)
    } else {
        encoder.encode(&image.into_rgb8(), across, down, jpeg_encoder::ColorType::Rgb)
    };
    done.map_err(unreadable)?;
    Ok((out, (width, height), exif))
}

fn gif(data: &[u8]) -> Encoded {
    let decoder = GifDecoder::new(Cursor::new(data)).map_err(unreadable)?;
    let size = decoder.dimensions();
    check_size(size, 1)?;
    let repeat = match decoder.loop_count() {
        LoopCount::Infinite => gif::Repeat::Infinite,
        LoopCount::Finite(times) => gif::Repeat::Finite(times.get().try_into().unwrap_or(u16::MAX)),
    };
    let side = |length: u32| u16::try_from(length).map_err(unreadable);
    let (width, height) = (side(size.0)?, side(size.1)?);
    let mut out = Vec::new();
    let mut encoder = gif::Encoder::new(&mut out, width, height, &[]).map_err(unreadable)?;
    let mut frames = decoder.into_frames().peekable();
    let mut count = 0;
    while let Some(frame) = frames.next() {
        let frame = frame.map_err(unreadable)?;
        count += 1;
        check_size(size, count)?;
        if count == 1 && frames.peek().is_some() {
            encoder.set_repeat(repeat).map_err(unreadable)?;
        }
        let (numerator, denominator) = frame.delay().numer_denom_ms();
        let mut frame = gif::Frame::from_rgba_speed(width, height, frame.into_buffer().as_mut(), 10);
        if count > 1 || frames.peek().is_some() {
            frame.delay = (numerator / denominator.max(1) / 10).try_into().unwrap_or(u16::MAX);
            // 每一格都是完整的畫面，換下一格之前先清掉。
            frame.dispose = gif::DisposalMethod::Background;
        }
        encoder.write_frame(&frame).map_err(unreadable)?;
    }
    if count == 0 {
        return Err(Problem::Unreadable);
    }
    drop(encoder);
    Ok((out, size, None))
}

fn webp(data: &[u8]) -> Encoded {
    let mut decoder = WebPDecoder::new(Cursor::new(data)).map_err(unreadable)?;
    let size = decoder.dimensions();
    check_size(size, 1)?;
    if !decoder.has_animation() {
        let (image, exif, profile) = upright(decoder)?;
        let mut bytes = encode_webp(&image, 90.0)?;
        if let Some(profile) = profile {
            bytes = with_profile(&bytes, &profile, (image.width(), image.height())).ok_or(Problem::Unreadable)?;
        }
        return Ok((bytes, (image.width(), image.height()), exif));
    }
    let exif = decoder.exif_metadata().ok().flatten();
    let loops = match decoder.loop_count() {
        LoopCount::Infinite => 0,
        LoopCount::Finite(times) => times.get().try_into().unwrap_or(0),
    };
    let (mut frames, mut total) = (Vec::new(), 0i32);
    for frame in decoder.into_frames() {
        let frame = frame.map_err(unreadable)?;
        check_size(size, frames.len() as u64 + 1)?;
        let (numerator, denominator) = frame.delay().numer_denom_ms();
        frames.push((total, frame.into_buffer()));
        total = i32::try_from(numerator / denominator.max(1)).ok().and_then(|delay| total.checked_add(delay)).ok_or(Problem::Unreadable)?;
    }
    let config = webp_config(80.0)?;
    let mut encoder = webp::AnimEncoder::new(size.0, size.1, &config);
    encoder.set_loop_count(loops);
    for (start, frame) in &frames {
        // 編碼器用整個畫面的大小讀取每一格，大小不同會讀到範圍以外。
        if frame.dimensions() != size {
            return Err(Problem::Unreadable);
        }
        encoder.add_frame(webp::AnimFrame::from_rgba(frame, size.0, size.1, *start));
    }
    let mut bytes = encoder.try_encode().map_err(unreadable)?.to_vec();
    set_last_duration(&mut bytes, total);
    Ok((bytes, size, exif))
}

// ---- WebP ----------------------------------------------------------------------------------

fn webp_config(quality: f32) -> Result<webp::WebPConfig, Problem> {
    let mut config = webp::WebPConfig::new().map_err(unreadable)?;
    (config.quality, config.method) = (quality, 4);
    Ok(config)
}

fn encode_webp(image: &DynamicImage, quality: f32) -> Result<Vec<u8>, Problem> {
    let config = webp_config(quality)?;
    let (width, height) = (image.width(), image.height());
    let done = if image.color().has_alpha() {
        webp::Encoder::from_rgba(&image.to_rgba8(), width, height).encode_advanced(&config)
    } else {
        webp::Encoder::from_rgb(&image.to_rgb8(), width, height).encode_advanced(&config)
    };
    Ok(done.map_err(unreadable)?.to_vec())
}

/// WebP 檔案裡的每一段：名稱，以及內容的位置。
fn chunks(file: &[u8]) -> Vec<([u8; 4], std::ops::Range<usize>)> {
    let (mut found, mut at) = (Vec::new(), 12);
    while let Some(head) = file.get(at..at + 8) {
        let length = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let start = at + 8;
        if file.len() - start < length {
            break;
        }
        found.push(([head[0], head[1], head[2], head[3]], start..start + length));
        at = start + length + length % 2;
    }
    found
}

/// 加上色彩描述檔。編碼器只輸出圖片本身，所以自己組出外層。
fn with_profile(file: &[u8], profile: &[u8], (width, height): (u32, u32)) -> Option<Vec<u8>> {
    const HAS_PROFILE: u8 = 0x20;
    let mut head = [0; 10];
    head[4..7].copy_from_slice(&(width - 1).to_le_bytes()[..3]);
    head[7..10].copy_from_slice(&(height - 1).to_le_bytes()[..3]);
    let parts = chunks(file);
    if let Some((_, at)) = parts.iter().find(|(name, _)| name == b"VP8X") {
        head.copy_from_slice(&file[at.clone()]);
    }
    head[0] |= HAS_PROFILE;
    let mut body = b"WEBP".to_vec();
    let mut add = |name: &[u8], content: &[u8]| {
        body.extend(name);
        body.extend((content.len() as u32).to_le_bytes());
        body.extend(content);
        body.resize(body.len() + content.len() % 2, 0);
    };
    add(b"VP8X", &head);
    add(b"ICCP", profile);
    parts.iter().filter(|(name, _)| name != b"VP8X").for_each(|(name, at)| add(name, &file[at.clone()]));
    let length = u32::try_from(body.len()).ok()?;
    Some([b"RIFF".as_slice(), &length.to_le_bytes(), &body].concat())
}

/// 編碼器不知道最後一格要停多久，會用平均值；這裡改成原本的長度。
fn set_last_duration(file: &mut [u8], total: i32) {
    let frames: Vec<usize> =
        chunks(file).into_iter().filter(|(name, at)| name == b"ANMF" && at.len() >= 16).map(|(_, at)| at.start + 12).collect();
    let duration = |at: usize| i32::from_le_bytes([file[at], file[at + 1], file[at + 2], 0]);
    if let Some((&last, others)) = frames.split_last() {
        let left = (total - others.iter().map(|&at| duration(at)).sum::<i32>()).clamp(0, 0xff_ffff);
        file[last..last + 3].copy_from_slice(&left.to_le_bytes()[..3]);
    }
}

// ---- 縮圖 ----------------------------------------------------------------------------------

/// 先寫到旁邊的暫存檔再換過去，任何時候都不會讀到一半的內容。
pub fn write(path: &Path, content: &[u8]) -> io::Result<()> {
    let folder = path.parent().ok_or_else(|| io::Error::other("沒有資料夾"))?;
    files::folder(folder)?;
    let mut file = NamedTempFile::new_in(folder)?;
    file.write_all(content)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    files::sync(folder)
}

fn broken(problem: impl std::fmt::Display) -> io::Error {
    io::Error::other(problem.to_string())
}

/// 讀取存好的圖片；動畫只取第一格。
fn open(source: &Path, format: &str) -> io::Result<DynamicImage> {
    let format = match format {
        "png" => ImageFormat::Png,
        "jpeg" => ImageFormat::Jpeg,
        "gif" => ImageFormat::Gif,
        _ => ImageFormat::WebP,
    };
    image::load_from_memory_with_format(&fs::read(source)?, format).map_err(broken)
}

/// 改變大小。圖片只能是 RGB 或 RGBA。
fn resized(image: &DynamicImage, (width, height): (u32, u32), filter: resize::FilterType) -> io::Result<DynamicImage> {
    let has_alpha = image.color().has_alpha();
    let kind = if has_alpha { resize::PixelType::U8x4 } else { resize::PixelType::U8x3 };
    let from = resize::images::ImageRef::new(image.width(), image.height(), image.as_bytes(), kind).map_err(broken)?;
    let mut to = resize::images::Image::new(width, height, kind);
    let options = resize::ResizeOptions::new().resize_alg(resize::ResizeAlg::Convolution(filter));
    resize::Resizer::new().resize(&from, &mut to, &options).map_err(broken)?;
    let pixels = to.into_vec();
    let done = if has_alpha {
        image::RgbaImage::from_raw(width, height, pixels).map(DynamicImage::from)
    } else {
        image::RgbImage::from_raw(width, height, pixels).map(DynamicImage::from)
    };
    done.ok_or_else(|| broken("縮小後的大小不對"))
}

/// 縮成最多 `most` 寬的 WebP；`part` 是只取原圖的這一塊（x、y、寬、高）。不會放大，動畫只取第一格。
pub fn shrink(source: &Path, format: &str, target: &Path, most: u32, part: Option<(u32, u32, u32, u32)>) -> io::Result<()> {
    let mut image = open(source, format)?;
    if let Some((x, y, width, height)) = part {
        image = image.crop_imm(x, y, width, height);
    }
    image = if image.color().has_alpha() { image.into_rgba8().into() } else { image.into_rgb8().into() };
    if image.width() > most {
        let (width, height) = (image.width(), image.height());
        let down = (f64::from(height) * f64::from(most) / f64::from(width)).round_ties_even().max(1.0) as u32;
        image = resized(&image, (most, down), resize::FilterType::Lanczos3)?;
    }
    let bytes = encode_webp(&image, 80.0).map_err(|_| broken("無法寫成 WebP"))?;
    write(target, &bytes)
}

/// 整張圖片放進邊長 `side` 的正方形時的大小，和 Pillow 的 thumbnail 相同。不會放大。
fn fitted((width, height): (u32, u32), side: u32) -> (u32, u32) {
    if width <= side && height <= side {
        return (width, height);
    }
    let (aspect, whole) = (f64::from(width) / f64::from(height), f64::from(side));
    // 前後兩個整數裡，比例比較接近原圖的那一個。
    let closer = |exact: f64, ratio: &dyn Fn(f64) -> f64| {
        let off = |side: f64| if side == 0.0 { 0.0 } else { (aspect - ratio(side)).abs() };
        (if off(exact.ceil()) < off(exact.floor()) { exact.ceil() } else { exact.floor() }).max(1.0) as u32
    };
    if aspect <= 1.0 {
        (closer(whole * aspect, &|across| across / whole), side)
    } else {
        (side, closer(whole / aspect, &|down| whole / down))
    }
}

/// 送給 ai 服務的 JPEG，最長邊 1600；以及存著的圖片是它的幾倍大。
pub fn for_ai(source: &Path, format: &str) -> io::Result<(Vec<u8>, f64)> {
    const SIDE: u32 = 1600;
    let mut image = DynamicImage::from(open(source, format)?.into_rgb8());
    let (width, size) = (image.width(), fitted((image.width(), image.height()), SIDE));
    if size != (image.width(), image.height()) {
        image = resized(&image, size, resize::FilterType::CatmullRom)?;
    }
    let mut out = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut out, 90);
    encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
    encoder.encode(image.as_bytes(), size.0 as u16, size.1 as u16, jpeg_encoder::ColorType::Rgb).map_err(broken)?;
    Ok((out, f64::from(width) / f64::from(size.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(width: u32, height: u32) -> DynamicImage {
        image::RgbImage::from_fn(width, height, |x, y| image::Rgb([x as u8, y as u8, (x * y) as u8])).into()
    }

    fn saved(image: &DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    #[test]
    fn png_keeps_every_pixel_but_no_notes() {
        let image = sample(37, 21);
        let mut raw = Vec::new();
        let mut encoder = png::Encoder::new(&mut raw, 37, 21);
        encoder.set_color(png::ColorType::Rgb);
        encoder.add_text_chunk("Comment".into(), "secret place".into()).unwrap();
        encoder.write_header().unwrap().write_image_data(image.as_bytes()).unwrap();
        assert!(raw.windows(6).any(|part| part == b"secret"));
        let picture = reencode(&raw).ok().unwrap();
        assert_eq!((picture.format, picture.width, picture.height), ("png", 37, 21));
        assert!(!picture.bytes.windows(6).any(|part| part == b"secret"));
        assert_eq!(image::load_from_memory(&picture.bytes).unwrap().into_rgb8(), image.into_rgb8());
    }

    #[test]
    fn only_pictures_are_accepted() {
        assert!(matches!(reencode(b"<svg xmlns='http://www.w3.org/2000/svg'/>"), Err(Problem::WrongKind)));
        assert!(matches!(reencode(b"\x89PNG\r\n\x1a\nnothing"), Err(Problem::Unreadable)));
        let jpeg = saved(&sample(64, 64), ImageFormat::Jpeg);
        assert!(matches!(reencode(&jpeg[..jpeg.len() / 2]), Err(Problem::Unreadable)));
        assert!(reencode(&jpeg[..jpeg.len() - 2]).is_ok());
        assert!(matches!(check_size((8000, 5001), 1), Err(Problem::TooLarge)));
        assert!(matches!(check_size((10, 10), 501), Err(Problem::TooLarge)));
    }

    #[test]
    fn profiles_fit_around_a_webp() {
        let plain = encode_webp(&sample(30, 20), 90.0).ok().unwrap();
        let profile = b"not really a profile!";
        let file = with_profile(&plain, profile, (30, 20)).unwrap();
        let mut decoder = WebPDecoder::new(Cursor::new(&file)).unwrap();
        assert_eq!((decoder.dimensions(), decoder.icc_profile().unwrap().unwrap()), ((30, 20), profile.to_vec()));
        let again = reencode(&file).ok().unwrap();
        assert_eq!(WebPDecoder::new(Cursor::new(&again.bytes)).unwrap().icc_profile().unwrap().unwrap(), profile);
    }

    #[test]
    fn animations_keep_their_frames_and_times() {
        let mut raw = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut raw);
            for (n, delay) in [(0u8, 100), (90, 200), (180, 700)] {
                let frame = image::RgbaImage::from_pixel(8, 6, image::Rgba([n, 255 - n, 7, 255]));
                encoder.encode_frame(image::Frame::from_parts(frame, 0, 0, image::Delay::from_numer_denom_ms(delay, 1))).unwrap();
            }
        }
        let picture = reencode(&raw).ok().unwrap();
        let frames = GifDecoder::new(Cursor::new(&picture.bytes)).unwrap().into_frames().collect_frames().unwrap();
        assert_eq!(frames.iter().map(|frame| frame.delay().numer_denom_ms().0).collect::<Vec<_>>(), [100, 200, 700]);
        assert_eq!(frames[1].buffer().get_pixel(3, 3).0, [90, 165, 7, 255]);

        let config = webp_config(80.0).ok().unwrap();
        let mut encoder = webp::AnimEncoder::new(8, 6, &config);
        let shots: Vec<_> = frames.iter().map(|frame| frame.buffer().clone()).collect();
        for (shot, start) in shots.iter().zip([0, 100, 300]) {
            encoder.add_frame(webp::AnimFrame::from_rgba(shot, 8, 6, start));
        }
        let mut raw = encoder.try_encode().unwrap().to_vec();
        set_last_duration(&mut raw, 1000);
        let picture = reencode(&raw).ok().unwrap();
        let frames = WebPDecoder::new(Cursor::new(&picture.bytes)).unwrap().into_frames().collect_frames().unwrap();
        assert_eq!(frames.iter().map(|frame| frame.delay().numer_denom_ms().0).collect::<Vec<_>>(), [100, 200, 700]);
    }

    #[test]
    fn sizes_for_the_ai_service() {
        assert_eq!(fitted((1600, 900), 1600), (1600, 900));
        assert_eq!(fitted((3200, 1000), 1600), (1600, 500));
        assert_eq!(fitted((1000, 3000), 1600), (533, 1600));
        assert_eq!(fitted((4032, 3024), 1600), (1600, 1200));
        assert_eq!(fitted((1, 9000), 1600), (1, 1600));
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("a.png");
        fs::write(&source, saved(&sample(2000, 500), ImageFormat::Png)).unwrap();
        let (jpeg, scale) = for_ai(&source, "png").unwrap();
        let image = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((image.width(), image.height(), scale), (1600, 400, 1.25));
        assert_eq!(for_ai(&folder.path().join("b.png"), "png").unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn small_pictures_are_never_enlarged() {
        let folder = tempfile::tempdir().unwrap();
        let (source, target) = (folder.path().join("a.png"), folder.path().join("thumbs/a.webp"));
        fs::write(&source, saved(&sample(1000, 333), ImageFormat::Png)).unwrap();
        let size = |most, part| {
            shrink(&source, "png", &target, most, part).unwrap();
            let small = image::open(&target).unwrap();
            (small.width(), small.height())
        };
        assert_eq!([size(480, None), size(2000, None), size(640, Some((10, 20, 400, 300)))], [(480, 160), (1000, 333), (400, 300)]);
    }
}
