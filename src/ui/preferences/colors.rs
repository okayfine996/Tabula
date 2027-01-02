//! Per-type colors with a live example and a compact, accessible swatch grid.
use super::*;
use crate::{
    config::palette::{CellColors, Shade},
    i18n::tr,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) enum Family {
    Text,
    Integer,
    Decimal,
    Boolean,
    Date,
    Json,
    Bytes,
    Null,
}

impl Family {
    const ROWS: [(Self, &'static str, &'static str); 8] = [
        (Self::Text, "文本", "Tabula"),
        (Self::Integer, "整数", "42"),
        (Self::Decimal, "小数", "1250.70"),
        (Self::Boolean, "布尔值", "true"),
        (Self::Date, "日期与时间", "2026-12-18"),
        (Self::Json, "JSON", r#"{"id": 3}"#),
        (Self::Bytes, "二进制", "4f 2a ff"),
        (Self::Null, "空值", "NULL"),
    ];

    pub(in crate::ui) fn declared(ty: &str) -> Option<Self> {
        let lower = ty.trim().to_ascii_lowercase();
        // ClickHouse wraps the type, for example `LowCardinality(Nullable(UInt64))`.
        let name = lower
            .split(['(', ')', ' '])
            .find(|part| !matches!(*part, "nullable" | "lowcardinality"))?;
        Some(match name {
            "decimal" | "numeric" | "number" | "money" | "double" | "float" | "float4"
            | "float8" | "real" | "float32" | "float64" => Self::Decimal,
            "bigint" | "int8" | "int4" | "int2" | "integer" | "int" | "smallint" | "tinyint"
            | "mediumint" | "int16" | "int32" | "int64" | "int128" | "int256" | "uint8"
            | "uint16" | "uint32" | "uint64" | "uint128" | "uint256" => Self::Integer,
            "boolean" | "bool" => Self::Boolean,
            "timestamp" | "timestamptz" | "datetime" | "datetime2" | "smalldatetime" | "date"
            | "time" | "timetz" | "date32" | "datetime64" => Self::Date,
            "json" | "jsonb" => Self::Json,
            _ => return None,
        })
    }

    pub(in crate::ui) fn of(value: &DbValue, declared: Option<Self>) -> Self {
        match value {
            DbValue::Null => Self::Null,
            DbValue::Bool(_) => Self::Boolean,
            DbValue::Json(_) => Self::Json,
            DbValue::DateTime(_) => Self::Date,
            DbValue::Bytes(_) => Self::Bytes,
            DbValue::Text(_) => declared.unwrap_or(Self::Text),
            DbValue::Int(_) => declared
                .filter(|f| matches!(f, Self::Boolean | Self::Decimal))
                .unwrap_or(Self::Integer),
            DbValue::Float(_) => Self::Decimal,
        }
    }

    fn setting(self, colors: &mut CellColors) -> &mut Shade {
        match self {
            Self::Text => &mut colors.text,
            Self::Integer => &mut colors.integer,
            Self::Decimal => &mut colors.decimal,
            Self::Boolean => &mut colors.boolean,
            Self::Date => &mut colors.date_time,
            Self::Json => &mut colors.json,
            Self::Bytes => &mut colors.bytes,
            Self::Null => &mut colors.null,
        }
    }

    pub(in crate::ui) fn color(self, mut colors: CellColors, tag: Option<Rgba>) -> Rgba {
        let shade = *self.setting(&mut colors);
        shade.resolve().unwrap_or_else(|| match self {
            Self::Null => tone(0x596578, 0xa9b4c7),
            Self::Boolean => tone(0x096141, 0x6ed9a7),
            Self::Json | Self::Bytes => tone(0x23528c, 0x91bafa),
            _ => tag.unwrap_or_else(ink),
        })
    }
}

impl Shade {
    const OPTIONS: [(Self, &'static str); 8] = [
        (Self::Auto, "自动"),
        (Self::Neutral, "正文色"),
        (Self::Teal, "青绿"),
        (Self::Blue, "蓝色"),
        (Self::Purple, "紫色"),
        (Self::Rose, "玫红"),
        (Self::Amber, "琥珀"),
        (Self::Green, "绿色"),
    ];
    fn pair(self) -> Option<(u32, u32)> {
        Some(match self {
            Self::Neutral => (0x1f2936, 0xe6e9ef),
            Self::Teal => (0x006257, 0x69d9c2),
            Self::Blue => (0x1c509a, 0x97c8ff),
            Self::Purple => (0x65429f, 0xd1b3ff),
            Self::Rose => (0x99345e, 0xffaac8),
            Self::Amber => (0x814800, 0xf5c17e),
            Self::Green => (0x2d5e22, 0xa4dc94),
            Self::Auto => return None,
        })
    }
    fn resolve(self) -> Option<Rgba> {
        self.pair().map(|(light, dark)| tone(light, dark))
    }
}

impl Workspace {
    fn set_palette(&mut self, palette: CellColors, cx: &mut Context<Self>) {
        self.settings_snapshot.cell_colors = palette;
        self.save_display_settings(self.follow_system_theme, tr("无法保存数据颜色"), cx);
        cx.notify();
    }

    pub(super) fn color_settings(&self, cx: &mut Context<Self>) -> Div {
        let mut colors = self.settings_snapshot.cell_colors;
        let mut rows = column()
            .child(section_header(tr("数据类型颜色")))
            .child(setting_item(
                by_locale("配色方案", "Color Scheme"),
                tr("首项为自动配色，所选颜色会随深浅主题调整。"),
                None,
                row()
                    .gap_2()
                    .child(
                        setting_button("palette-distinct", tr("彩色预设"))
                            .disabled(colors == CellColors::DISTINCT)
                            .on_click(
                                cx.listener(|s, _, _, cx| s.set_palette(CellColors::DISTINCT, cx)),
                            ),
                    )
                    .child(
                        setting_button("palette-reset", tr("恢复默认"))
                            .disabled(colors == CellColors::default())
                            .on_click(
                                cx.listener(|s, _, _, cx| s.set_palette(CellColors::default(), cx)),
                            ),
                    ),
            ));
        for (family, name, example) in Family::ROWS {
            let name = tr(name);
            let selected_shade = *family.setting(&mut colors);
            let mut item = row()
                .h(px(42.))
                .flex_shrink_0()
                .child(
                    div()
                        .w(px(104.))
                        .text_size(px(13.))
                        .text_color(subtext())
                        .child(name),
                )
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .text_size(px(12.))
                        .font_family(mono_font())
                        .text_color(family.color(colors, None))
                        .when(family == Family::Null, |t| t.italic())
                        .child(example),
                );
            for (shade, label) in Shade::OPTIONS {
                let active = selected_shade == shade;
                let title = format!("{name} · {}", tr(label));
                let mark = if let Some(color) = shade.resolve() {
                    dot(color).size(px(14.)).into_any_element()
                } else {
                    glyph(I::CircleDashed, 16.)
                        .text_color(muted())
                        .into_any_element()
                };
                item = item.child(
                    Button::new(format!("type-{family:?}-{shade:?}"))
                        .ghost()
                        .small()
                        .size(px(33.))
                        .p_0()
                        .accessibility_label(title.clone())
                        .tooltip(title)
                        .child(
                            row()
                                .size(px(24.))
                                .flex_shrink_0()
                                .justify_center()
                                .rounded_full()
                                .when(active, |circle| {
                                    circle.border_2().border_color(accent()).bg(selected())
                                })
                                .child(mark),
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            let mut palette = s.settings_snapshot.cell_colors;
                            *family.setting(&mut palette) = shade;
                            s.set_palette(palette, cx);
                        })),
                );
            }
            rows = rows.child(item).child(rule());
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Rgba, TestAppContext, component::ActiveTheme as _, init};

    use super::{Family, Shade};
    use crate::{
        config::palette::CellColors,
        db::value::DbValue,
        ui::{
            style::{
                accent, apply_theme, danger, faint_danger, good, info, inserted_cell,
                modified_cell, soft_icon, warning,
            },
            tests::WORKSPACE_TURN,
        },
    };

    #[test]
    fn test_should_keep_runtime_types_and_recognize_precision_without_coercing_text() {
        assert_eq!(Family::of(&DbValue::Null, Some(Family::Json)), Family::Null);
        let digits = DbValue::Text("012.50".into());
        assert_eq!(Family::of(&digits, None), Family::Text);
        assert_eq!(
            Family::of(&digits, Family::declared("numeric(38, 16)")),
            Family::Decimal
        );
        assert_eq!(
            Family::of(&DbValue::Int(0), Family::declared("boolean")),
            Family::Boolean
        );
        assert_eq!(
            Family::of(&digits, Family::declared("timestamp with time zone")),
            Family::Date
        );
        let wrapped = Family::declared("LowCardinality(Nullable(UInt64))");
        assert_eq!(wrapped, Some(Family::Integer));
        assert_eq!(Family::declared("Nullable(String)"), None);
        assert_eq!(Family::declared("DateTime64(3)"), Some(Family::Date));
    }

    fn luminance(rgb: Rgba) -> f64 {
        let component = |channel: f32| {
            let x = f64::from(channel);
            if x <= 0.04045 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * component(rgb.r) + 0.7152 * component(rgb.g) + 0.0722 * component(rgb.b)
    }

    fn assert_contrast(text: Rgba, background: Rgba, minimum: f64) {
        let (a, b) = (luminance(text), luminance(background));
        let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
        assert!(
            ratio >= minimum,
            "{text:?} on {background:?} contrast {ratio}"
        );
    }

    #[gpui_kit::test]
    async fn test_should_retain_contrast_on_selected_and_modified_rows(cx: &mut TestAppContext) {
        // Theme selection also changes the application's process-wide color mode.
        let _turn = WORKSPACE_TURN.blocking_lock();
        cx.update(|cx| {
            init(cx);
            for light in [true, false] {
                apply_theme(light, cx);
                let theme = cx.theme();
                assert_eq!(theme.tab_active, theme.background);
                assert_eq!(theme.tab_bar, theme.sidebar);
                assert_eq!(theme.status_bar, theme.title_bar);
                assert_contrast(theme.primary_foreground.into(), theme.primary.into(), 4.5);
                for background in [
                    theme.background.into(),
                    theme.sidebar.into(),
                    theme.status_bar.into(),
                    theme.table_even.into(),
                    theme.table_active.into(),
                    theme.table_hover.into(),
                    modified_cell(),
                    inserted_cell(),
                    faint_danger(),
                ] {
                    assert_contrast(soft_icon(), background, 3.);
                    for color in [
                        theme.foreground.into(),
                        theme.muted_foreground.into(),
                        theme.table_head_foreground.into(),
                        accent(),
                        good(),
                        danger(),
                        warning(),
                        info(),
                    ] {
                        assert_contrast(color, background, 4.5);
                    }
                    for (family, _, _) in Family::ROWS {
                        assert_contrast(family.color(CellColors::default(), None), background, 4.5);
                    }
                    for color in Shade::OPTIONS
                        .into_iter()
                        .filter_map(|(shade, _)| shade.resolve())
                    {
                        assert_contrast(color, background, 4.5);
                    }
                }
            }
        });
    }
}
