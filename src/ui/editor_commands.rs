//! Search, replace, format and navigate the active editor.
use gpui_kit::component::input::{RangeDecoration, RangeDecorationStyle};
use regex::{NoExpand, Regex, RegexBuilder};

use super::*;
use crate::i18n::{tf, tr};

pub(super) const MAX_FIND_BYTES: usize = 8192;

/// Common search grammar and compilation limits for the editor and Agent transcripts.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FindOptions {
    pub(super) regex: bool,
    pub(super) case_sensitive: bool,
    pub(super) whole_word: bool,
}

impl FindOptions {
    pub(super) fn pattern(self, query: &str) -> anyhow::Result<Regex> {
        if query.is_empty() {
            anyhow::bail!(tr("请输入查找内容"));
        }
        anyhow::ensure!(
            query.len() <= MAX_FIND_BYTES,
            tf!(
                "查找内容不能超过 8192 字节",
                "Search text cannot exceed 8192 bytes"
            )
        );
        let pattern = if self.regex {
            query.to_owned()
        } else {
            regex::escape(query)
        };
        let pattern = if self.whole_word {
            format!(r"\b(?:{pattern})\b")
        } else {
            pattern
        };
        RegexBuilder::new(&pattern)
            .size_limit(10 << 20)
            .dfa_size_limit(2 << 20)
            .case_insensitive(!self.case_sensitive)
            .build()
            .map_err(Into::into)
    }
}

/// A mark behind text, light enough to read the text through it.
fn marked(color: Rgba) -> Hsla {
    Hsla::from(color).opacity(0.28)
}

impl Workspace {
    pub(super) fn find_pattern(&self, cx: &Context<Self>) -> anyhow::Result<Regex> {
        let query = self.fields.find.read(cx).value().to_string();
        FindOptions {
            regex: self.find_regex,
            case_sensitive: self.find_case_sensitive,
            whole_word: self.find_whole_word,
        }
        .pattern(&query)
    }

    /// Selects the next match. From the find field the focus stays there, so that Enter can be
    /// pressed again without typing over the match.
    pub(super) fn find_next(
        &mut self,
        direction: Direction,
        focus_editor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.awaits_review(cx) {
            return;
        }
        let Some(input) = self.active_find_editor().cloned() else {
            return;
        };
        let pattern = match self.find_pattern(cx) {
            Ok(pattern) => pattern,
            Err(error) => {
                *self.notice.lock() = error.to_string();
                cx.notify();
                return;
            }
        };
        let text_state = input.read(cx);
        let text = text_state.value().to_string();
        let selection = text_state.selected_range();
        let mut matches = pattern.find_iter(&text);
        let range = match direction {
            Direction::Forward => matches
                .find(|m| m.start() >= selection.end && m.range() != selection)
                .or_else(|| pattern.find(&text)),
            Direction::Back => matches
                .take_while(|m| m.end() <= selection.start && m.range() != selection)
                .last()
                .or_else(|| pattern.find_iter(&text).last()),
        }
        .map(|m| m.range());
        let Some(range) = range else {
            *self.notice.lock() = tr("没有找到匹配项").into();
            cx.notify();
            return;
        };
        input.update(cx, |editor, cx| {
            let focus = editor.presentation().focus_handle().clone();
            editor.set_selected_range(range.clone(), cx);
            if focus_editor {
                window.focus(&focus, cx);
            }
        });
        self.clear_found(cx);
        if !focus_editor {
            let mark = RangeDecoration::new(range)
                .with_style(RangeDecorationStyle::Fill)
                .with_color(marked(accent()));
            self.found_decoration = Some(input.update(cx, |editor, cx| {
                editor.create_range_decorations_collection(vec![mark], cx)
            }));
        }
        *self.notice.lock() = tr("已选中匹配项").into();
        cx.notify();
    }

    pub(super) fn clear_found(&mut self, cx: &mut Context<Self>) {
        if let Some(mark) = self.found_decoration.take() {
            mark.dispose(cx);
        }
    }

    pub(super) fn select_all_matches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.active_find_editor().cloned() else {
            return;
        };
        let pattern = match self.find_pattern(cx) {
            Ok(pattern) => pattern,
            Err(error) => {
                *self.notice.lock() = error.to_string();
                cx.notify();
                return;
            }
        };
        let text = input.read(cx).value().to_string();
        let ranges = pattern
            .find_iter(&text)
            .filter(|matched| matched.start() < matched.end())
            .map(|matched| matched.start()..matched.end())
            .collect::<Vec<_>>();
        if ranges.is_empty() {
            *self.notice.lock() = tr("没有找到匹配的文本").into();
            cx.notify();
            return;
        }
        let count = ranges.len();
        input.update(cx, |editor, cx| {
            let focus = editor.presentation().focus_handle().clone();
            editor.set_selected_range(ranges[0].clone(), cx);
            for range in ranges.into_iter().skip(1) {
                editor.add_selection(range, cx);
            }
            window.focus(&focus, cx);
        });
        *self.notice.lock() = tf!(
            "已选中 {count} 处匹配，可同时编辑",
            "Matches selected: {count}. You can edit them together"
        );
        cx.notify();
    }

    pub(super) fn replace_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.awaits_review(cx) {
            return;
        }
        let Some(input) = self.active_find_editor().cloned() else {
            return;
        };
        let pattern = match self.find_pattern(cx) {
            Ok(pattern) => pattern,
            Err(error) => {
                *self.notice.lock() = error.to_string();
                cx.notify();
                return;
            }
        };
        let replacement = self.fields.replace.read(cx).value().to_string();
        let text = input.read(cx).value().to_string();
        let range = input.read(cx).selected_range();
        let Some(captures) = pattern
            .captures_at(&text, range.start)
            .filter(|captures| captures.get(0).is_some_and(|m| m.range() == range))
        else {
            *self.notice.lock() = tr("请先选中要替换的匹配项").into();
            cx.notify();
            return;
        };
        let replaced = if self.find_regex {
            let mut expanded = String::new();
            captures.expand(&replacement, &mut expanded);
            expanded
        } else {
            replacement
        };
        input.update(cx, |editor, cx| {
            let focus = editor.presentation().focus_handle().clone();
            editor.replace_ranges([(range, replaced)], window, cx);
            window.focus(&focus, cx);
        });
        *self.notice.lock() = tr("已替换当前匹配项").into();
        cx.notify();
    }

    pub(super) fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.awaits_review(cx) {
            return;
        }
        let Some(input) = self.active_find_editor().cloned() else {
            return;
        };
        let pattern = match self.find_pattern(cx) {
            Ok(pattern) => pattern,
            Err(error) => {
                *self.notice.lock() = error.to_string();
                cx.notify();
                return;
            }
        };
        let replacement = self.fields.replace.read(cx).value().to_string();
        let text = input.read(cx).value().to_string();
        let count = pattern.find_iter(&text).count();
        if count == 0 {
            *self.notice.lock() = tr("没有找到匹配项").into();
            cx.notify();
            return;
        }
        let updated = if self.find_regex {
            pattern.replace_all(&text, replacement.as_str())
        } else {
            pattern.replace_all(&text, NoExpand(&replacement))
        }
        .into_owned();
        input.update(cx, |editor, cx| {
            let focus = editor.presentation().focus_handle().clone();
            editor.replace_all(updated, window, cx);
            window.focus(&focus, cx);
        });
        self.draft_changed(input.entity_id(), cx);
        *self.notice.lock() = tf!("已替换 {count} 处匹配", "Matches replaced: {count}");
        cx.notify();
    }

    pub(super) fn format_active_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reformat(false, window, cx)
    }

    pub(super) fn format_with_profile(
        &mut self,
        profile: crate::db::sql_splitter::FormatProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reformat_profile(false, Some(profile), window, cx)
    }

    pub(super) fn reformat(&mut self, minify: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.reformat_profile(minify, None, window, cx)
    }

    fn reformat_profile(
        &mut self,
        minify: bool,
        profile: Option<crate::db::sql_splitter::FormatProfile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.awaits_review(cx) {
            return;
        }
        let Some(input) = self.input.clone() else {
            return;
        };
        let state = input.read(cx);
        let mut text = state.value().to_string();
        let selection = state.selected_range();
        let selected = !selection.is_empty();
        let region = if selected { selection } else { 0..text.len() };
        let Some(part) = text.get(region.clone()) else {
            return;
        };
        if part.trim().is_empty() {
            return;
        }
        let start = if selected {
            region.start + part.len() - part.trim_start().len()
        } else {
            region.start
        };
        let end = if selected {
            region.start + part.trim_end().len()
        } else {
            region.end
        };
        let sql = &text[start..end];
        let kind = self.session.active.as_ref().map(|a| &a.config.kind);
        let change = match kind.and_then(DatabaseKind::commands) {
            Some(commands) => commands.format(sql),
            None if minify => {
                crate::db::sql_tools::minify(sql, kind.unwrap_or(&DatabaseKind::default()))
                    .map(|t| (t, tr("已压缩 SQL")))
            }
            None => {
                let fmt_profile = profile.unwrap_or(crate::db::sql_splitter::FormatProfile {
                    lowercase_keywords: self.formatter_lowercase_keywords,
                    indent_width: self.formatter_indent_width as usize,
                    ..crate::db::sql_splitter::FormatProfile::standard()
                });
                Ok((
                    crate::db::sql_splitter::format_sql_with_profile(sql, kind, &fmt_profile),
                    tr("已格式化 SQL"),
                ))
            }
        };
        match change {
            Ok((output, msg)) => {
                if sql != output {
                    text.replace_range(start..end, &output);
                    input.update(cx, |editor, cx| {
                        let focus = editor.presentation().focus_handle().clone();
                        editor.replace_all(text, window, cx);
                        if selected {
                            editor.set_selected_range(start..start + output.len(), cx);
                        }
                        window.focus(&focus, cx);
                    });
                    self.draft_changed(input.entity_id(), cx);
                }
                *self.notice.lock() = msg.into();
            }
            Err(e) => *self.notice.lock() = e.to_string(),
        }
        cx.notify();
    }
    pub(super) fn highlight_matching_bracket(&mut self, cx: &mut Context<Self>) {
        if self.update_bracket_highlight(cx) {
            *self.notice.lock() = tr("已标出配对括号").into();
        } else {
            *self.notice.lock() = tr("光标附近没有配对括号").into();
        }
        cx.notify();
    }

    pub(super) fn update_bracket_highlight(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(input) = self.input.as_ref().cloned() else {
            return false;
        };
        if let Some(previous) = self.bracket_decorations.take() {
            previous.dispose(cx);
        }
        let (text, cursor) = {
            let editor = input.read(cx);
            (editor.value().to_string(), editor.cursor())
        };
        let kind = self
            .session
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or_default();
        let Some((left, right)) = matching_sql_brackets(&text, cursor, &kind) else {
            return false;
        };
        let collection = input.update(cx, |editor, cx| {
            editor.create_range_decorations_collection(Vec::new(), cx)
        });
        let color = marked(info());
        collection.set(
            vec![
                RangeDecoration::new(left)
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(color),
                RangeDecoration::new(right)
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(color),
            ],
            cx,
        );
        self.bracket_decorations = Some(collection);
        true
    }
}
