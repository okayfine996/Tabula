//! Search, replace, format and navigate the active editor.
use super::*;

impl Workspace {
    fn find_pattern(&self, cx: &Context<Self>) -> anyhow::Result<regex::Regex> {
        let query = self.fields.find.read(cx).value().to_string();
        if query.is_empty() {
            anyhow::bail!("请输入查找内容");
        }
        let pattern = if self.find_regex {
            query
        } else {
            regex::escape(&query)
        };
        regex::RegexBuilder::new(&pattern)
            .case_insensitive(!self.find_case_sensitive)
            .build()
            .map_err(Into::into)
    }

    pub(super) fn find_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.input.as_ref().cloned() else {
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
        let cursor = if selection.start < selection.end {
            selection.end
        } else {
            text_state.cursor()
        };
        let range = pattern
            .find_iter(&text)
            .find(|matched| matched.start() >= cursor)
            .or_else(|| pattern.find(&text))
            .map(|matched| matched.start()..matched.end());
        let Some(range) = range else {
            *self.notice.lock() = "没有找到匹配项".into();
            cx.notify();
            return;
        };
        input.update(cx, |editor, cx| {
            let focus = editor.presentation().focus_handle().clone();
            editor.set_selected_range(range, cx);
            window.focus(&focus, cx);
        });
        *self.notice.lock() = "已选中匹配项".into();
        cx.notify();
    }

    pub(super) fn select_all_matches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.input.as_ref().cloned() else {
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
            *self.notice.lock() = "没有找到匹配的文本".into();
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
        *self.notice.lock() = format!("已选中 {count} 处匹配，可同时编辑");
        cx.notify();
    }

    pub(super) fn replace_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.input.as_ref().cloned() else {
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
        let Some(matched) = text
            .get(range.clone())
            .filter(|value| pattern.is_match(value))
        else {
            *self.notice.lock() = "请先选中要替换的匹配项".into();
            cx.notify();
            return;
        };
        let replaced = pattern.replace(matched, replacement.as_str()).into_owned();
        let updated = format!("{}{}{}", &text[..range.start], replaced, &text[range.end..]);
        input.update(cx, |editor, cx| {
            let focus = editor.presentation().focus_handle().clone();
            editor.replace_all(updated, window, cx);
            window.focus(&focus, cx);
        });
        *self.notice.lock() = "已替换当前匹配项".into();
        cx.notify();
    }

    pub(super) fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.input.as_ref().cloned() else {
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
            *self.notice.lock() = "没有找到匹配项".into();
            cx.notify();
            return;
        }
        let updated = pattern
            .replace_all(&text, replacement.as_str())
            .into_owned();
        input.update(cx, |editor, cx| {
            let focus = editor.presentation().focus_handle().clone();
            editor.replace_all(updated, window, cx);
            window.focus(&focus, cx);
        });
        *self.notice.lock() = format!("已替换 {count} 处匹配");
        cx.notify();
    }

    pub(super) fn format_active_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reformat(false, window, cx)
    }
    pub(super) fn reformat(&mut self, minify: bool, window: &mut Window, cx: &mut Context<Self>) {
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
        let kind = self.active.as_ref().map(|a| &a.config.kind);
        let change = match kind {
            Some(DatabaseKind::Redis) => Err(anyhow::anyhow!(
                "Redis 命令按行执行，参数空格与引号保持原样"
            )),
            Some(DatabaseKind::MongoDb) => crate::db::mongodb::format_commands(sql)
                .map(|t| (t, "已格式化 JSON"))
                .map_err(|e| anyhow::anyhow!("JSON 格式错误 · {e}")),
            _ if minify => crate::db::sql_tools::minify(sql, kind.unwrap_or(&DatabaseKind::Sqlite))
                .map(|t| (t, "已压缩 SQL")),
            _ => Ok((
                crate::db::sql_splitter::format_sql_with_options(
                    sql,
                    kind,
                    self.formatter_lowercase_keywords,
                    self.formatter_indent_width as usize,
                ),
                "已格式化 SQL",
            )),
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
                }
                *self.notice.lock() = msg.into();
            }
            Err(e) => *self.notice.lock() = e.to_string(),
        }
        cx.notify();
    }
    pub(super) fn highlight_matching_bracket(&mut self, cx: &mut Context<Self>) {
        if self.update_bracket_highlight(cx) {
            *self.notice.lock() = "已标出配对括号".into();
        } else {
            *self.notice.lock() = "光标附近没有配对括号".into();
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
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or(DatabaseKind::Sqlite);
        let Some((left, right)) = matching_sql_brackets(&text, cursor, &kind) else {
            return false;
        };
        let collection = input.update(cx, |editor, cx| {
            editor.create_range_decorations_collection(Vec::new(), cx)
        });
        let color = info();
        collection.set(
            vec![
                gpui_kit::component::input::RangeDecoration::new(left)
                    .with_style(gpui_kit::component::input::RangeDecorationStyle::Fill)
                    .with_color(color.into()),
                gpui_kit::component::input::RangeDecoration::new(right)
                    .with_style(gpui_kit::component::input::RangeDecorationStyle::Fill)
                    .with_color(color.into()),
            ],
            cx,
        );
        self.bracket_decorations = Some(collection);
        true
    }
}
