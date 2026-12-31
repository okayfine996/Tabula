//! Keep the full SQL approved by the user, but only shape text for one page.
//! A 16 MiB attachment alone expands to over 32 MiB of hex in a SQL literal.
use std::path::Path;

use super::{changes::Changes, *};
use crate::{
    i18n::{tf, tr},
    local_file::write_atomic,
};

const PAGE_BYTES: usize = 4096;

#[derive(Clone)]
pub(in crate::ui) struct GridPreview {
    sql: Arc<String>,
    statements: usize,
    current: usize,
    changes: Option<Rc<Changes>>,
}

impl GridPreview {
    pub(super) fn new(statements: Vec<String>) -> Self {
        let count = statements.len();
        let mut iter = statements.into_iter();
        let mut sql = iter.next().unwrap_or_default();
        sql.push(';');
        for part in iter {
            sql.push('\n');
            sql.push_str(&part);
            sql.push(';');
        }
        Self {
            sql: Arc::new(sql),
            statements: count,
            current: 0,
            changes: None,
        }
    }

    // Compare every byte, including the invisible pages. Do not execute a
    // partial preview or re-split statement text on semicolons in literals.
    pub(super) fn matches(&self, statements: &[String]) -> bool {
        if self.statements != statements.len() || statements.is_empty() {
            return false;
        }
        let mut rest = self.sql.as_str();
        for (i, part) in statements.iter().enumerate() {
            let Some(next) = rest.strip_prefix(part.as_str()).and_then(|s| {
                s.strip_prefix(if i + 1 == statements.len() {
                    ";"
                } else {
                    ";\n"
                })
            }) else {
                return false;
            };
            rest = next;
        }
        rest.is_empty()
    }

    fn pages(&self) -> usize {
        self.sql.len().div_ceil(PAGE_BYTES).max(1)
    }

    fn section(&self) -> &str {
        let start = self.current.min(self.pages() - 1) * PAGE_BYTES;
        &self.sql[self.sql.floor_char_boundary(start)
            ..self
                .sql
                .floor_char_boundary((start + PAGE_BYTES).min(self.sql.len()))]
    }

    pub(in crate::ui) fn change_button(&self, cx: &Context<Workspace>) -> Button {
        switched(
            tool(
                "grid-diff",
                I::GitCompare,
                tf!("数据对比", "Compare values"),
            ),
            self.changes.is_some(),
        )
        .on_click(cx.listener(|s, _, _, cx| {
            if let Some(preview) = &mut s.grid_sql_preview
                && preview.changes.take().is_some()
            {
                cx.notify();
                return;
            }
            let count = s
                .results
                .lock()
                .get(s.selected_result)
                .map_or(0, |r| r.rows.len());
            let first = (s.page_offset as usize).saturating_add(count);
            let changes = Changes::new(s.grid_snapshot(), first);
            if let Some(preview) = &mut s.grid_sql_preview {
                preview.changes = Some(Rc::new(changes));
                cx.notify();
            }
        }))
    }

    pub(in crate::ui) fn body(
        &self,
        h: f32,
        language: &'static str,
        cx: &mut Context<Workspace>,
    ) -> Div {
        if let Some(changes) = &self.changes {
            return changes.view(h);
        }
        let pages = self.pages();
        let current = self.current;
        column()
            .min_w_0()
            .gap_2()
            .when(pages > 1, |panel| {
                panel.child(
                    row()
                        .text_xs()
                        .gap_1()
                        .text_color(muted())
                        .child(div().flex_1().truncate().child(tf!(
                            "完整 SQL  ·  {} 字节",
                            "Full SQL  ·  {} bytes",
                            self.sql.len()
                        )))
                        .child(
                            icon_btn("sql-first", I::ChevronsLeft, tr("第一页"))
                                .disabled(current == 0)
                                .on_click(
                                    cx.listener(|s, _, _, cx| s.show_grid_preview_page(0, cx)),
                                ),
                        )
                        .child(
                            icon_btn("sql-prev", I::ChevronLeft, tr("上一页"))
                                .disabled(current == 0)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.show_grid_preview_page(current.saturating_sub(1), cx)
                                })),
                        )
                        .child(tf!("第 {} / {pages} 页", "Page {} / {pages}", current + 1))
                        .child(
                            icon_btn("sql-next", I::ChevronRight, tr("下一页"))
                                .disabled(current + 1 >= pages)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.show_grid_preview_page(current + 1, cx)
                                })),
                        )
                        .child(
                            icon_btn("sql-last", I::ChevronsRight, tr("最后一页"))
                                .disabled(current + 1 >= pages)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.show_grid_preview_page(pages - 1, cx)
                                })),
                        ),
                )
            })
            .child(
                div()
                    .max_h(px(
                        (h - if pages > 1 { 330. } else { 288. }).clamp(120., 400.)
                    ))
                    .overflow_y_scrollbar()
                    .id(("grid-sql-section", current))
                    .child(
                        div()
                            .bg(panel())
                            .p_3()
                            .w_full()
                            .whitespace_normal()
                            .text_color(ink())
                            .text_size(px(13.))
                            .font_family(mono_font())
                            // A later page can start inside a literal, where colors would mislead.
                            .map(|block| {
                                let sql = self.section().to_owned();
                                if pages > 1 {
                                    block.child(sql)
                                } else {
                                    block.child(SqlText::new("grid-change-sql", language, sql))
                                }
                            }),
                    ),
            )
    }

    pub(in crate::ui) fn copy(&self, cx: &mut Context<Workspace>) {
        cx.write_to_clipboard(self.sql.as_str().to_owned().into());
    }

    pub(in crate::ui) fn save(&self, cx: &mut Context<Workspace>, runtime: Arc<AppRuntime>) {
        let choice = cx.prompt_for_new_path(Path::new("."), Some("changes.sql"));
        let sql = self.sql.clone();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = choice.await?? else {
                    return Ok(None);
                };
                let dst = path.clone();
                runtime
                    .run_blocking(move || write_atomic(&dst, sql.as_bytes()))
                    .await?;
                Ok::<_, anyhow::Error>(Some(path))
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                *s.notice.lock() = match result {
                    Ok(Some(path)) => {
                        tf!("已保存完整 SQL · {}", "Full SQL saved · {}", path.display())
                    }
                    Ok(None) => return,
                    Err(e) => tf!(
                        "保存 SQL 失败 · {e}",
                        "Could not save SQL · {e}",
                        e = error_text(&e)
                    ),
                };
                cx.notify();
            });
        })
        .detach();
    }
}

impl Workspace {
    fn show_grid_preview_page(&mut self, page: usize, cx: &mut Context<Self>) {
        if let Some(preview) = &mut self.grid_sql_preview {
            preview.current = page.min(preview.pages() - 1);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{GridPreview, PAGE_BYTES};
    #[test]
    fn approval_and_pagination_preserve_every_byte() {
        let mut parts = vec![
            format!("{}城市🙂;", "a".repeat(PAGE_BYTES - 1)),
            format!("UPDATE test SET body='a;\nb;{}'", "😀".repeat(PAGE_BYTES)),
        ];
        let mut preview = GridPreview::new(parts.clone());
        assert!(preview.matches(&parts));
        let mut joined = String::new();
        for i in 0..preview.pages() {
            preview.current = i;
            assert!(preview.section().len() <= PAGE_BYTES + 3);
            joined.push_str(preview.section());
        }
        assert_eq!(joined, parts.join(";\n") + ";");
        assert!(!preview.matches(&parts[..1]));
        assert!(!preview.matches(&[parts.join(";\n")]));
        parts[1].push('x');
        assert!(!preview.matches(&parts));
    }
}
