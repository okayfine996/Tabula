//! Offline Markdown for a dashboard introduction. The parsed representation
//! has no URLs, resources or HTML. Native and file renderers share the text.
use anyhow::{Result, anyhow, bail, ensure};
use markdown::{ParseOptions, mdast::Node, to_mdast};
use serde::{Deserialize, Serialize};

use crate::{
    i18n::{tf, tr},
    studio::html,
};

const MAX_BYTES: usize = 4096;
const MAX_BLOCKS: usize = 24;
const MAX_DEPTH: usize = 12;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct Note {
    source: String,
    pub(crate) blocks: Vec<Block>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Emphasis {
    pub(crate) strong: bool,
    pub(crate) italic: bool,
    pub(crate) code: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Style {
    #[default]
    Paragraph,
    Heading,
    Quote,
    Code,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Block {
    pub(crate) style: Style,
    pub(crate) spans: Vec<(Emphasis, String)>,
}

impl From<Note> for String {
    fn from(note: Note) -> Self {
        note.source
    }
}

impl TryFrom<String> for Note {
    type Error = anyhow::Error;
    fn try_from(source: String) -> Result<Self> {
        ensure!(
            source.len() <= MAX_BYTES && source.lines().count() <= MAX_BLOCKS,
            tf!(
                "看板说明最多 {MAX_BYTES} 字节、{MAX_BLOCKS} 行",
                "Dashboard notes have at most {MAX_BYTES} bytes and {MAX_BLOCKS} lines"
            )
        );
        ensure!(
            source
                .chars()
                .all(|c| !c.is_control() || matches!(c, '\t' | '\r' | '\n')),
            tr("说明含有无效的控制字符")
        );
        if source.trim().is_empty() {
            return Ok(Self::default());
        }
        let tree = to_mdast(&source, &ParseOptions::default())
            .map_err(|_| anyhow!(tr("无法解析 Markdown 说明")))?;
        let mut note = Self {
            source,
            blocks: Vec::new(),
        };
        note.visit(&tree, Style::Paragraph, 0, "")?;
        ensure!(
            !note.blocks.is_empty() && note.blocks.len() <= MAX_BLOCKS,
            tf!(
                "说明需要 1 至 {MAX_BLOCKS} 个文本段落",
                "The notes need 1 to {MAX_BLOCKS} text paragraphs"
            )
        );
        Ok(note)
    }
}

impl Note {
    pub(crate) fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }
    pub(crate) fn source(&self) -> &str {
        &self.source
    }

    fn visit(&mut self, node: &Node, style: Style, depth: usize, prefix: &str) -> Result<()> {
        ensure!(depth < MAX_DEPTH, tr("说明嵌套过深"));
        match node {
            Node::Root(_) | Node::Blockquote(_) | Node::ListItem(_) => {
                let style = if matches!(node, Node::Blockquote(_)) {
                    Style::Quote
                } else {
                    style
                };
                for (i, child) in node.children().into_iter().flatten().enumerate() {
                    self.visit(child, style, depth + 1, if i == 0 { prefix } else { "" })?;
                }
            }
            Node::List(list) => {
                for (i, item) in list.children.iter().enumerate() {
                    let marker = if list.ordered {
                        format!("{}. ", list.start.unwrap_or(1).saturating_add(i as u32))
                    } else {
                        "•  ".to_owned()
                    };
                    self.visit(item, style, depth + 1, &marker)?;
                }
            }
            Node::Paragraph(_) | Node::Heading(_) => {
                let style = if matches!(node, Node::Heading(_)) {
                    Style::Heading
                } else {
                    style
                };
                let mut block = Block {
                    style,
                    spans: Vec::new(),
                };
                if !prefix.is_empty() {
                    block.spans.push((Emphasis::default(), prefix.to_owned()));
                }
                block.inline(node, Emphasis::default(), depth + 1)?;
                self.blocks.push(block);
            }
            Node::Code(code) => self.blocks.push(Block {
                style: Style::Code,
                spans: vec![(Emphasis::default(), code.value.clone())],
            }),
            _ => bail!(tr(
                "看板说明支持标题、段落、列表、引用和代码，请移除外链、图片或 HTML"
            )),
        }
        Ok(())
    }

    pub(super) fn html(&self) -> String {
        let mut out = String::new();
        for block in &self.blocks {
            let tag = match block.style {
                Style::Paragraph => "p",
                Style::Heading => "h2",
                Style::Quote => "blockquote",
                Style::Code => "pre",
            };
            out.push_str(&format!("<{tag}>"));
            for (style, text) in &block.spans {
                let mut markup = html(text).replace('\n', "<br>");
                if style.code {
                    markup = format!("<code>{markup}</code>");
                }
                if style.italic {
                    markup = format!("<em>{markup}</em>");
                }
                if style.strong {
                    markup = format!("<strong>{markup}</strong>");
                }
                out.push_str(&markup);
            }
            out.push_str(&format!("</{tag}>"));
        }
        out
    }

    pub(super) fn print_lines(&self, cols: usize) -> Vec<(Style, String)> {
        let mut out = Vec::new();
        for block in &self.blocks {
            let width = if block.style == Style::Heading {
                62
            } else {
                76
            } * cols;
            let mut line = String::new();
            let mut n = 0;
            for ch in block.spans.iter().flat_map(|(_, text)| text.chars()) {
                let size = if ch.is_ascii() { 1 } else { 2 };
                if ch == '\n' || n + size > width {
                    out.push((block.style, line));
                    line = String::new();
                    n = 0;
                }
                if ch != '\n' {
                    line.push(ch);
                    n += size;
                }
            }
            if !line.is_empty() {
                out.push((block.style, line));
            }
        }
        out
    }
}

impl Block {
    fn inline(&mut self, node: &Node, mut style: Emphasis, depth: usize) -> Result<()> {
        ensure!(depth <= MAX_DEPTH, tr("说明嵌套过深"));
        match node {
            Node::Strong(_) => style.strong = true,
            Node::Emphasis(_) => style.italic = true,
            Node::Text(text) => self.spans.push((style, text.value.clone())),
            Node::InlineCode(code) => {
                style.code = true;
                self.spans.push((style, code.value.clone()));
            }
            Node::Break(_) => self.spans.push((style, "\n".to_owned())),
            Node::Paragraph(_) | Node::Heading(_) => {}
            _ => bail!(tr("看板说明不加载外链、图片和 HTML，请改用纯文本或代码")),
        }
        for child in node.children().into_iter().flatten() {
            self.inline(child, style, depth + 1)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_should_render_and_persist_offline_markdown_without_links_or_html() -> Result<()> {
        let text = "# 交易趋势\n\n**已支付** 和 *退款* · `a < b`\n\n- 华南\n- 华北\n\n> 单位元";
        let note = Note::try_from(text.to_owned())?;
        let out = note.html();
        assert!(out.contains("<h2>交易趋势</h2>"));
        assert!(out.contains("<strong>已支付</strong>"));
        assert!(out.contains("<code>a &lt; b</code>"));
        assert!(out.contains("<blockquote>单位元</blockquote>"));
        assert!(note.print_lines(1).iter().any(|(_, s)| s.contains("华南")));
        let stored = serde_json::to_string(&note)?;
        assert_eq!(stored, serde_json::to_string(text)?);
        assert_eq!(serde_json::from_str::<Note>(&stored)?.source(), text);
        for s in [
            "<iframe></iframe>",
            "[file](file:///tmp/data)",
            "![remote](https://example.org/x)",
            "a\u{0}b",
        ] {
            assert!(Note::try_from(s.to_owned()).is_err());
        }
        assert!(Note::try_from("行".repeat(1400)).is_err());
        assert!(Note::try_from("a\n".repeat(25)).is_err());
        Ok(())
    }
}
