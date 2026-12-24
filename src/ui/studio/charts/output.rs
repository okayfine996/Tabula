//! One export menu for the editor, chart details and the current dashboard.
use dbtools::graphics::{FileKind, render_graphic};

use super::*;
use crate::i18n::tr;

#[derive(Clone, Copy)]
pub(super) enum Output {
    Editor,
    Card(usize),
    Dashboard,
}

impl Output {
    pub(super) fn menu(self, studio: &Studio, cx: &Context<Studio>) -> AnyElement {
        let page = matches!(self, Self::Dashboard);
        let id = match self {
            Self::Editor => "export-chart".into(),
            Self::Card(id) => ElementId::from(("export-tile", id)),
            Self::Dashboard => "export-board".into(),
        };
        let disabled = studio.busy.is_some()
            || (matches!(self, Self::Editor)
                && (studio.charts.edited || studio.charts.formula.is_some()));
        let owner = cx.weak_entity();
        tool(id, I::Download, tr("导出"))
            .dropdown_caret(true)
            .disabled(disabled)
            .accessibility_label(if page {
                tr("导出当前看板")
            } else {
                tr("导出图表")
            })
            .dropdown_menu(move |menu, w, _| {
                let mut menu = menu.min_w(w.rem_size() * 11.);
                for (label, kind) in [
                    (
                        if page {
                            tr("HTML 报表…")
                        } else {
                            tr("CSV 汇总表…")
                        },
                        None,
                    ),
                    (tr("PNG 图片…"), Some(FileKind::Png)),
                    (tr("PDF 文档…"), Some(FileKind::Pdf)),
                    (tr("SVG 矢量图…"), Some(FileKind::Svg)),
                ] {
                    let weak = owner.clone();
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, app| {
                        let _ = weak.update(app, |s, cx| self.export(s, kind, cx));
                    }));
                }
                menu
            })
            .into_any_element()
    }

    fn export(self, studio: &mut Studio, kind: Option<FileKind>, cx: &mut Context<Studio>) {
        if studio.busy.is_some() {
            return;
        }
        let charts = &studio.charts;
        let graph = match self {
            Self::Editor if !charts.edited && charts.formula.is_none() => charts.graph.clone(),
            Self::Card(id) => charts
                .current_page()
                .and_then(|p| p.charts.iter().find(|g| g.identity == id))
                .cloned(),
            Self::Editor => None,
            Self::Dashboard => {
                let Some(page) = charts.current_page().cloned() else {
                    return;
                };
                let name = format!("dashboard.{}", kind.map_or("html", FileKind::extension));
                studio.save_file(
                    &name,
                    move || {
                        page.validate()?;
                        match kind {
                            Some(kind) => render_graphic(kind, page.svg()),
                            None => Ok(page.html().into_bytes()),
                        }
                    },
                    cx,
                );
                return;
            }
        };
        if let Some(graph) = graph {
            let name = format!("chart.{}", kind.map_or("csv", FileKind::extension));
            studio.save_file(
                &name,
                move || {
                    graph.validate()?;
                    match kind {
                        Some(kind) => render_graphic(kind, graph.svg()),
                        None => Ok(graph.csv()?.into_bytes()),
                    }
                },
                cx,
            )
        }
    }
}
