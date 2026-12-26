//! Pictures that the user sends to a model.
//!
//! Only the pixels leave the computer. The file is decoded and written again, so the place, the
//! camera and everything else that was stored with them is gone. Nobody can check the pixels for
//! passwords, and the interface says so.
use std::{fmt, io::Cursor, sync::Arc};

use anyhow::{Context, Result, ensure};
use image_codec::{
    DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbImage,
    codecs::jpeg::JpegEncoder, imageops,
};

use crate::i18n::tr;

/// The largest file that is read.
pub const MAX_FILE: u64 = 20 * 1024 * 1024;
/// Services shrink larger pictures anyway.
const MAX_SIDE: u32 = 2_000;
const MAX_SOURCE_SIDE: u32 = 16_384;
const MAX_MEMORY: u64 = 256 * 1024 * 1024;
/// Letters stay sharp in a PNG. A photo is far smaller as a JPEG.
const MAX_PNG: usize = 1024 * 1024;
const QUALITY: u8 = 85;

#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    name: String,
    media: &'static str,
    width: u32,
    height: u32,
    bytes: Arc<[u8]>,
}

impl Picture {
    /// Reads the first frame of a PNG, JPEG, WebP, GIF or BMP file. This takes a while.
    ///
    /// # Errors
    /// Returns an error if the bytes are not such a picture or if it is too large.
    pub fn new(name: String, bytes: &[u8]) -> Result<Self> {
        ensure!(
            u64::try_from(bytes.len())? <= MAX_FILE,
            tr("图片超过 20 MB")
        );
        let pixels = decode(bytes)?;
        let (width, height) = (pixels.width(), pixels.height());
        let mut png = Vec::new();
        pixels.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)?;
        let (media, bytes) = if png.len() <= MAX_PNG {
            ("image/png", png)
        } else {
            let mut jpeg = Vec::new();
            JpegEncoder::new_with_quality(&mut jpeg, QUALITY).encode_image(&on_white(&pixels))?;
            ("image/jpeg", jpeg)
        };
        Ok(Self {
            name,
            media,
            width,
            height,
            bytes: bytes.into(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The same pixels under another name.
    pub fn renamed(&self, name: String) -> Self {
        Self {
            name,
            ..self.clone()
        }
    }

    pub fn media(&self) -> &'static str {
        self.media
    }

    /// The width and the height as they are sent.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Tells copies of one picture from another picture.
    pub(super) fn address(&self) -> usize {
        self.bytes.as_ptr().addr()
    }
}

impl fmt::Debug for Picture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Picture")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

fn decode(bytes: &[u8]) -> Result<DynamicImage> {
    let unknown = || tr("不支持此图片格式。请使用 PNG、JPEG、WebP、GIF 或 BMP");
    let format = image_codec::guess_format(bytes).with_context(unknown)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_SIDE);
    limits.max_image_height = Some(MAX_SOURCE_SIDE);
    limits.max_alloc = Some(MAX_MEMORY);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().with_context(unknown)?;
    ensure!(decoder.total_bytes() <= MAX_MEMORY, tr("图片的尺寸过大"));
    // The orientation is one of the notes that get lost.
    let orientation = decoder.orientation().ok();
    let mut pixels = DynamicImage::from_decoder(decoder).context(tr("图片已损坏，无法读取"))?;
    if let Some(orientation) = orientation {
        pixels.apply_orientation(orientation);
    }
    if pixels.width().max(pixels.height()) > MAX_SIDE {
        pixels = pixels.resize(MAX_SIDE, MAX_SIDE, imageops::FilterType::CatmullRom);
    }
    Ok(if pixels.color().has_alpha() {
        pixels.into_rgba8().into()
    } else {
        pixels.into_rgb8().into()
    })
}

/// A JPEG has no transparency. Without this, clear parts turn black.
fn on_white(pixels: &DynamicImage) -> RgbImage {
    if !pixels.color().has_alpha() {
        return pixels.to_rgb8();
    }
    let pixels = pixels.to_rgba8();
    RgbImage::from_fn(pixels.width(), pixels.height(), |x, y| {
        let [red, green, blue, alpha] = pixels.get_pixel(x, y).0;
        let mix = |color: u8| {
            let (color, alpha) = (u16::from(color), u16::from(alpha));
            u8::try_from((color * alpha + 255 * (255 - alpha)) / 255).unwrap_or(u8::MAX)
        };
        image_codec::Rgb([mix(red), mix(green), mix(blue)])
    })
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A PNG file with a note in it, as a camera or an editor writes one.
    pub(crate) fn png(width: u32, height: u32, note: &str) -> Vec<u8> {
        let mut file = Vec::new();
        let pixels = RgbImage::from_pixel(width, height, image_codec::Rgb([10, 120, 90]));
        let mut place = Cursor::new(&mut file);
        assert!(pixels.write_to(&mut place, ImageFormat::Png).is_ok());
        // The chunk goes after the header, which always has the same length.
        let mut chunk = b"tEXtComment\0".to_vec();
        chunk.extend_from_slice(note.as_bytes());
        let mut sum = u32::MAX;
        for byte in &chunk {
            sum ^= u32::from(*byte);
            for _ in 0..8 {
                sum = (sum >> 1) ^ (0xEDB8_8320 & (sum & 1).wrapping_neg());
            }
        }
        let length = u32::try_from(chunk.len() - 4).unwrap_or_default();
        let mut whole = length.to_be_bytes().to_vec();
        whole.extend(chunk);
        whole.extend((!sum).to_be_bytes());
        file.splice(33..33, whole);
        file
    }
}

#[cfg(test)]
mod tests {
    use super::{testing::png, *};

    fn holds(bytes: &[u8], text: &str) -> bool {
        bytes
            .windows(text.len())
            .any(|part| part == text.as_bytes())
    }

    #[test]
    fn test_should_send_only_the_pixels() -> Result<()> {
        let file = png(40, 20, "GPS 31.2304 121.4737");
        assert!(holds(&file, "GPS"));
        let picture = Picture::new("a.png".into(), &file)?;
        assert_eq!((picture.size(), picture.media()), ((40, 20), "image/png"));
        assert!(!holds(picture.bytes(), "GPS") && !holds(picture.bytes(), "tEXt"));
        Ok(())
    }

    /// A camera stores how it was held as a note. The picture has to stay upright without it.
    #[test]
    fn test_should_turn_a_photo_before_its_notes_are_dropped() -> Result<()> {
        let mut jpeg = Vec::new();
        let pixels = RgbImage::new(40, 20);
        JpegEncoder::new(&mut jpeg).encode_image(&pixels)?;
        let mut note = b"\xFF\xE1\x00\x22Exif\0\0MM\0\x2A\0\0\0\x08".to_vec();
        // One entry: the orientation 6, which is a quarter turn.
        note.extend(b"\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0");
        jpeg.splice(2..2, note);
        let picture = Picture::new("a.jpg".into(), &jpeg)?;
        assert_eq!(picture.size(), (20, 40));
        assert!(!holds(picture.bytes(), "Exif"));
        Ok(())
    }

    #[test]
    fn test_should_shrink_large_pictures_and_refuse_other_files() -> Result<()> {
        let picture = Picture::new("a.png".into(), &png(4_000, 1_000, ""))?;
        assert_eq!(picture.size(), (2_000, 500));
        for bytes in [&b"SELECT 1"[..], b"", b"\x89PNG\r\n\x1a\nbroken", b"<svg/>"] {
            assert!(Picture::new("a.png".into(), bytes).is_err());
        }
        Ok(())
    }

    #[test]
    fn test_should_put_clear_parts_on_white() {
        let clear = image_codec::RgbaImage::from_pixel(1, 1, image_codec::Rgba([0, 0, 0, 0]));
        assert_eq!(on_white(&clear.into()).get_pixel(0, 0).0, [255; 3]);
    }
}
