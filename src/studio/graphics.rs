//! Render vector graphics authored by the model designer and dashboard.
//! Accepted input is generated locally by Tabula, never external SVG.
use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref};
use resvg::tiny_skia::{Pixmap, Transform};
use svg2pdf::{
    to_chunk, to_pdf,
    usvg::{Options, Tree},
};

use crate::i18n::{tf, tr};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FileKind {
    Svg,
    Png,
    Pdf,
}
impl FileKind {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Svg => "svg",
            Self::Png => "png",
            Self::Pdf => "pdf",
        }
    }
}
fn system_fonts() -> Options<'static> {
    let mut options = Options::default();
    options.fontdb_mut().load_system_fonts();
    // A system sans fallback lets usvg substitute CJK glyphs on platforms
    // whose default SVG family is unavailable.
    let available = [
        "PingFang SC",
        "Microsoft YaHei",
        "Noto Sans CJK SC",
        "Noto Sans",
        "DejaVu Sans",
        "Arial",
    ]
    .into_iter()
    .find(|name| {
        options
            .fontdb
            .faces()
            .any(|f| f.families.iter().any(|(family, _)| family == name))
    });
    if let Some(name) = available {
        options.font_family = name.to_owned();
        options.fontdb_mut().set_sans_serif_family(name);
    }
    options
}

fn parse(svg: &str) -> Result<Tree> {
    Tree::from_str(svg, &system_fonts()).context(tr("无法解析图形"))
}
/// Only called with graphics produced by Tabula, never raw external SVG.
pub(crate) fn render_graphic(kind: FileKind, svg: String) -> Result<Vec<u8>> {
    match kind {
        FileKind::Pdf => to_pdf(&parse(&svg)?, Default::default(), Default::default())
            .map_err(|e| anyhow::anyhow!(tf!("PDF 导出失败 · {e:?}", "PDF export failed · {e:?}"))),
        FileKind::Png => {
            let tree = parse(&svg)?;
            let size = tree.size();
            let scale = (12_000. / size.width().max(size.height())).min(2.0);
            let (w, h) = (
                (size.width() * scale).ceil() as u32,
                (size.height() * scale).ceil() as u32,
            );
            ensure!(
                u64::from(w) * u64::from(h) <= 48_000_000,
                tr("位图过大，请导出 SVG 或 PDF")
            );
            let mut image = Pixmap::new(w, h).context(tr("无法分配位图"))?;
            resvg::render(
                &tree,
                Transform::from_scale(scale, scale),
                &mut image.as_mut(),
            );
            Ok(image.encode_png()?)
        }
        FileKind::Svg => Ok(svg.into_bytes()),
    }
}

/// One locally generated vector graphic per A4 sheet. Preserve aspect ratio,
/// rotate the paper for wide diagrams, and share font discovery across sheets.
pub(crate) fn print_graphics(
    sheets: impl IntoIterator<Item = String>,
    max_sheets: usize,
) -> Result<Vec<u8>> {
    const MAX_BYTES: usize = 128 * 1024 * 1024;
    let mut ids = Ref::new(1);
    let catalog = ids.bump();
    let root = ids.bump();
    let mut pdf = Pdf::new();
    pdf.catalog(catalog).pages(root);
    let options = system_fonts();
    let mut pages = Vec::new();
    let mut bytes = 0usize;
    for svg in sheets {
        ensure!(
            pages.len() < max_sheets,
            tf!(
                "一次最多打印 {max_sheets} 页",
                "At most {max_sheets} pages can be printed at a time"
            )
        );
        bytes = bytes.checked_add(svg.len()).context(tr("图形过大"))?;
        ensure!(bytes <= MAX_BYTES, tr("全部图页超过 128 MiB，请分开导出"));
        let tree = Tree::from_str(&svg, &options).context(tr("无法解析图形"))?;
        let (source, original) = to_chunk(&tree, Default::default()).map_err(|e| {
            anyhow::anyhow!(tf!(
                "PDF 图页转换失败 · {e:?}",
                "Could not convert a page to PDF · {e:?}"
            ))
        })?;
        ensure!(
            pdf.len().saturating_add(source.len()) <= MAX_BYTES,
            tr("PDF 超过 128 MiB，请分开导出")
        );
        // Every converter starts a fresh object-number space.
        let mut refs = HashMap::new();
        source.renumber_into(&mut pdf, |old| {
            *refs.entry(old).or_insert_with(|| ids.bump())
        });
        let graphic = *refs.get(&original).context(tr("PDF 图页缺少根对象"))?;
        let size = tree.size();
        let (w, h) = if size.width() > size.height() {
            (842., 595.)
        } else {
            (595., 842.)
        };
        let scale = ((w - 48.) / size.width()).min((h - 48.) / size.height());
        let width = scale * size.width();
        let height = scale * size.height();
        let id = ids.bump();
        let stream = ids.bump();
        let name = Name(b"Diagram");
        let mut page = pdf.page(id);
        page.parent(root)
            .media_box(Rect::new(0., 0., w, h))
            .contents(stream);
        page.resources().x_objects().pair(name, graphic);
        page.finish();
        let mut content = Content::new();
        content
            .transform([width, 0., 0., height, (w - width) * 0.5, (h - height) * 0.5])
            .x_object(name);
        pdf.stream(stream, &content.finish());
        pages.push(id);
    }
    ensure!(!pages.is_empty(), tr("没有可打印的图页"));
    pdf.pages(root)
        .count(i32::try_from(pages.len())?)
        .kids(pages);
    let bytes = pdf.finish();
    ensure!(bytes.len() <= MAX_BYTES, tr("PDF 超过 128 MiB，请分开导出"));
    Ok(bytes)
}
