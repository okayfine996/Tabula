//! Redis GEO members have ZSET storage, so interpreting scores is explicit.
use super::*;
use crate::i18n::{tf, tr};

impl Studio {
    fn location_row(
        &self,
        index: usize,
        place: &r::Place,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let lon = place.longitude;
        let lat = place.latitude;
        let coords = format!("{lon},{lat}");
        let use_center = format!("{lon:.7}, {lat:.7}");
        let distance = place
            .distance
            .map_or_else(|| "—".into(), |d| format!("{d:.3}"));
        table_row()
            .map(|row| {
                let member = r::label(&place.member, 128);
                if self.narrow_pane() {
                    return row
                        .h(STACKED_ROW)
                        .child(stacked(member, format!("{lon:.6}, {lat:.6}")));
                }
                let width = if compact { 92. } else { 132. };
                row.child(cell(0., member))
                    .child(cell(width, format!("{lon:.6}")))
                    .child(cell(width, format!("{lat:.6}")))
            })
            .child(cell(88., distance))
            .child(
                icon_btn(
                    ("redis-geo-center", index),
                    I::ScanSearch,
                    tr("用此坐标作为搜索中心"),
                )
                .disabled(self.busy.is_some())
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.redis
                        .center
                        .update(cx, |i, cx| i.set_value(use_center.clone(), w, cx));
                    w.focus(s.redis.radius.read(cx).presentation().focus_handle(), cx);
                })),
            )
            .child(
                icon_btn(("redis-geo-edit", index), I::Pencil, tr("修改此成员的坐标"))
                    .disabled(self.key_locked())
                    .on_click(cx.listener(move |s, _, w, cx| {
                        let Some(view) = s.redis.detail.as_ref() else {
                            return;
                        };
                        let Detail::Geo { items, .. } = view.data.as_ref() else {
                            return;
                        };
                        let Some(item) = items.get(index) else {
                            return;
                        };
                        let (v, hex) = match std::str::from_utf8(&item.member) {
                            Ok(text) if !text.chars().any(char::is_control) => {
                                (text.to_owned(), false)
                            }
                            _ => (hex_bytes(&item.member), true),
                        };
                        s.key_draft(Op::GeoAdd, coords.clone(), v, hex, w, cx);
                    })),
            )
    }

    pub(super) fn locations(
        &self,
        start: u64,
        total: u64,
        items: &[r::Place],
        search: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let busy = self.busy.is_some();
        let end = start.saturating_add(items.len() as u64);
        let center = field(&self.redis.center, tr("搜索中心经度和纬度"), 0.);
        let searchbar = if self.narrow_pane() {
            wrapping_toolbar().child(row().w_full().child(center))
        } else {
            toolbar().child(center)
        };
        let searchbar = searchbar
            .child(field(&self.redis.radius, tr("搜索半径（公里）"), 75.))
            .child(caption("km"))
            .child(
                tool("redis-geo-search", I::Search, tr("附近"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.inspect_key(
                            Inspect::Nearby {
                                center: value(&s.redis.center, cx),
                                radius: value(&s.redis.radius, cx),
                            },
                            w,
                            cx,
                        )
                    })),
            )
            .child(
                compact_tool("redis-geo-all", I::List, tr("全部"), self.half_width())
                    .disabled(busy || !search)
                    .on_click(
                        cx.listener(|s, _, w, cx| s.inspect_key(Inspect::Locations(0), w, cx)),
                    ),
            )
            .child(separator())
            .child(
                compact_tool("redis-geo-add", I::Plus, tr("坐标…"), self.half_width())
                    .disabled(self.key_locked())
                    .on_click(
                        cx.listener(|s, _, w, cx| s.edit_redis(Some(Op::GeoAdd), None, w, cx)),
                    ),
            );
        let mut out = column().flex_1().min_h_0().child(searchbar).child(
            table_header()
                .child(cell(0., tr("成员")))
                .when(!self.narrow_pane(), |head| {
                    let width = if compact { 92. } else { 132. };
                    head.child(cell(width, tr("经度")))
                        .child(cell(width, tr("纬度")))
                })
                .child(cell(88., tr("距离 (km)")))
                .child(div().w_7())
                .child(div().w_7()),
        );
        let body = if items.is_empty() {
            blank(
                I::ScanSearch,
                tr("没有匹配的坐标"),
                tr("试试更大的搜索半径，或选择「全部」。"),
            )
        } else {
            scroll_body(
                column().children(
                    items
                        .iter()
                        .enumerate()
                        .map(|(i, item)| self.location_row(i, item, compact, cx)),
                ),
            )
        };
        out = out.child(body);
        let foot = if search {
            table_header()
                .child(cell(0., tr("按距离由近到远 · 最多显示 64 个成员")))
                .child(caption(tf!("{total} 个结果", "Results: {total}")))
        } else {
            table_header()
                .child(cell(0., tr("按 GEO 分数解释此有序集合")))
                .child(caption(format!(
                    "{} – {end} / {total}",
                    (start + 1).min(total)
                )))
                .child(
                    icon_btn("redis-geo-prev", I::ChevronLeft, tr("上一页"))
                        .disabled(busy || start == 0)
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.inspect_key(
                                Inspect::Locations(start.saturating_sub(r::GEO_PAGE)),
                                w,
                                cx,
                            )
                        })),
                )
                .child(
                    icon_btn("redis-geo-next", I::ChevronRight, tr("下一页"))
                        .disabled(busy || end >= total || end == start)
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.inspect_key(Inspect::Locations(end), w, cx)
                        })),
                )
        };
        out.child(foot)
    }
}
