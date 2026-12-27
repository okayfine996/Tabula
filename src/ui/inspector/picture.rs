//! Decode the first frame off the UI thread with fixed memory and dimension
//! limits. The original bytes are retained for save, copy and database writes.
use std::io::Cursor;

use image_codec::{DynamicImage, Frame, ImageDecoder, ImageFormat as Codec, ImageReader, Limits};

use super::*;

pub(in crate::ui) struct Picture {
    pub(super) data: Arc<RenderImage>,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) label: &'static str,
    /// Whether the file may hold more frames than the one shown.
    pub(super) animated: bool,
}

fn supported(bytes: &[u8]) -> Option<(Codec, &'static str)> {
    let format = image_codec::guess_format(bytes).ok()?;
    Some((
        format,
        match format {
            Codec::Png => "PNG",
            Codec::Jpeg => "JPEG",
            Codec::Gif => "GIF",
            Codec::Bmp => "BMP",
            Codec::WebP => "WebP",
            _ => return None,
        },
    ))
}

/// The animation chunk of a PNG or WebP file comes before the pixels, near the start.
fn animated(format: Codec, bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(4096)];
    let has = |chunk: &[u8; 4]| head.array_windows::<4>().any(|window| window == chunk);
    match format {
        Codec::Gif => true,
        Codec::Png => has(b"acTL"),
        Codec::WebP => has(b"ANIM"),
        _ => false,
    }
}

pub(super) fn possible(value: &DbValue) -> bool {
    matches!(value,DbValue::Bytes(bytes) if bytes.len() as u64<=files::MAX_SIZE && supported(bytes).is_some())
}

pub(super) fn decode(value: &DbValue, thumbnail: bool) -> Option<Picture> {
    let DbValue::Bytes(bytes) = value else {
        return None;
    };
    if bytes.len() as u64 > files::MAX_SIZE {
        return None;
    }
    let (format, label) = supported(bytes)?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || u64::from(w) * u64::from(h) > 16_777_216
        || decoder.total_bytes() > 64 * 1024 * 1024
    {
        return None;
    }
    let orientation = decoder.orientation().ok();
    let mut picture = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(value) = orientation {
        picture.apply_orientation(value);
    }
    let (width, height) = (picture.width(), picture.height());
    let (max_w, max_h) = if thumbnail { (490, 400) } else { (4096, 4096) };
    if width > max_w || height > max_h {
        picture = picture.thumbnail(max_w, max_h);
    }
    let mut pixels = picture.into_rgba8();
    for p in pixels.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Some(Picture {
        data: Arc::new(RenderImage::new(vec![Frame::new(pixels)])),
        width,
        height,
        label,
        animated: animated(format, bytes),
    })
}

impl CellInspectorDockPanel {
    pub(super) fn change_thumbnail(
        &mut self,
        pick: Option<&GridPick>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(old) = self.thumbnail.take() {
            cx.drop_image(old.data, Some(window));
        }
        let Some(pick) = pick
            .filter(|p| possible(&p.values.values()[p.col]))
            .cloned()
        else {
            return;
        };
        let Some(runtime) = self.workspace.read_with(cx, |s, _| s.runtime.clone()).ok() else {
            return;
        };
        let selection = self.last_cell;
        cx.spawn(async move |this, cx| {
            let Ok(Some(image)) = runtime
                .run_blocking(move || Ok(decode(&pick.values.values()[pick.col], true)))
                .await
            else {
                return;
            };
            let _ = this.update(cx, |s, cx| {
                if s.last_cell == selection {
                    s.thumbnail = Some(image);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{DbValue, decode, possible};
    #[test]
    fn pictures_are_bounded_static_previews_of_image_bytes_only() {
        let logo = DbValue::Bytes(include_bytes!("../../../icons/tabula.png").to_vec());
        assert!(possible(&logo));
        let icon = decode(&logo, true).unwrap();
        assert_eq!((icon.width, icon.height, icon.label), (1024, 1024, "PNG"));
        assert_eq!(icon.data.frame_count(), 1);
        assert!(!icon.animated);
        assert_eq!(icon.data.as_bytes(0).unwrap().len(), 400 * 400 * 4);
        let bad_header = DbValue::Bytes(b"\x89PNG\r\n\x1a\n".to_vec());
        assert!(possible(&bad_header));
        assert!(decode(&bad_header, false).is_none());
        assert!(!possible(&DbValue::Bytes(
            b"<svg onload='x()'></svg>".to_vec()
        )));
        assert!(!possible(&DbValue::Bytes(vec![0; 16 * 1024 * 1024 + 1])));
    }
}
