//! A review of disjoint, local replacements against one immutable editor snapshot.
//! Only the affected lines are diffed. A hunk is either kept or skipped as a unit.
use std::{ops::Range, time::Duration};

use similar::{Algorithm, ChangeTag, TextDiff};

use crate::i18n::tf;

/// Fall back to coarser edits if a comparison is expensive.
const DIFF_TIME: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Same,
    Removed,
    Added,
}

/// A comparison for the read-only editor. Rows index this text, never the original buffer.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Merged {
    pub text: String,
    pub lines: Vec<LineKind>,
    pub rows: Vec<usize>,
}

impl Merged {
    fn append(&mut self, text: &str, kind: LineKind) {
        if text.is_empty() {
            return;
        }
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push('\n');
        }
        self.text.push_str(text);
        self.lines.extend(text.lines().map(|_| kind));
    }

    /// The changes in words, for people who cannot see the colors.
    pub fn summary(&self) -> String {
        let count = |kind| self.lines.iter().filter(|line| **line == kind).count();
        let (added, removed) = (count(LineKind::Added), count(LineKind::Removed));
        tf!(
            "增加 {added} 行，删除 {removed} 行",
            "Lines added: {added}, removed: {removed}"
        )
    }
}

#[derive(Debug)]
struct Hunk {
    range: Range<usize>,
    replacement: String,
    keep: bool,
}

/// A group of replacements sharing source lines. Keep the source offsets so
/// a partial review can be checked without parsing the red and green diff.
#[derive(Debug)]
struct Region {
    original: Range<usize>,
    hunks: Range<usize>,
}

/// A set of independently reviewable changes. All byte ranges refer to the same original.
#[derive(Debug)]
pub struct Patch {
    original: String,
    hunks: Vec<Hunk>,
    regions: Vec<Region>,
}

impl Patch {
    /// Expand to whole lines only for comparison. Edits sharing a line form a single hunk.
    /// Invalid, overlapping or stale ranges cannot produce a partial patch.
    pub fn new(original: String, mut edits: Vec<(Range<usize>, &str)>) -> Option<Self> {
        edits.sort_by_key(|(range, _)| range.start);
        let mut edits = edits.into_iter().peekable();
        let mut hunks = Vec::new();
        let mut regions = Vec::new();
        while let Some((range, replacement)) = edits.next() {
            let before = original.get(..range.start)?;
            let start = before.rfind('\n').map_or(0, |at| at + 1);
            let mut changed = original.get(start..range.start)?.to_owned();
            original.get(range.clone())?;
            changed.push_str(replacement);
            let mut end = range.end;
            while let Some((next, replacement)) = edits.peek() {
                let gap = original.get(end..next.start)?;
                if gap.contains('\n') {
                    break;
                }
                original.get(next.clone())?;
                changed.push_str(gap);
                changed.push_str(replacement);
                end = next.end;
                edits.next();
            }
            let after = original.get(end..)?;
            let tail = after.split_inclusive('\n').next().unwrap_or_default();
            changed.push_str(tail);
            let range = start..end.checked_add(tail.len())?;
            let old = original.get(range.clone())?;
            let first = hunks.len();
            Self::compare(old, &changed, start, &mut hunks);
            regions.push(Region {
                original: range,
                hunks: first..hunks.len(),
            });
        }
        Some(Self {
            original,
            hunks,
            regions,
        })
    }

    fn compare(old: &str, new: &str, start: usize, hunks: &mut Vec<Hunk>) {
        let diff = TextDiff::configure()
            .algorithm(Algorithm::Patience)
            .timeout(DIFF_TIME)
            .diff_lines(old, new);
        let mut offset = start;
        let mut current = None;
        for change in diff.iter_all_changes() {
            if change.tag() == ChangeTag::Equal {
                if let Some(hunk) = current.take() {
                    hunks.push(hunk);
                }
                offset += change.value().len();
                continue;
            }
            let hunk = current.get_or_insert_with(|| Hunk {
                range: offset..offset,
                replacement: String::new(),
                keep: true,
            });
            if change.tag() == ChangeTag::Delete {
                offset += change.value().len();
                hunk.range.end = offset;
            } else {
                hunk.replacement.push_str(change.value());
            }
        }
        hunks.extend(current);
    }

    pub fn original(&self) -> &str {
        &self.original
    }

    /// True when the proposal was identical to the original, before review decisions.
    pub fn is_empty(&self) -> bool {
        self.hunks.is_empty()
    }

    pub fn len(&self) -> usize {
        self.hunks.len()
    }

    pub fn kept(&self, index: usize) -> bool {
        self.hunks.get(index).is_some_and(|hunk| hunk.keep)
    }

    pub fn set_kept(&mut self, index: usize, keep: bool) {
        if let Some(hunk) = self.hunks.get_mut(index) {
            hunk.keep = keep;
        }
    }

    /// Changes for one atomic editor transaction, expressed in pre-edit offsets.
    pub fn edits(&self) -> impl Iterator<Item = (Range<usize>, &str)> {
        self.hunks
            .iter()
            .filter(|h| h.keep)
            .map(|h| (h.range.clone(), h.replacement.as_str()))
    }

    /// Each affected SQL fragment after reviewing the changes. The offset identifies
    /// the fragment across decisions, including multiple edits on the same line.
    pub fn snippets(&self) -> Vec<(usize, String)> {
        self.regions
            .iter()
            .map(|region| {
                let mut offset = region.original.start;
                let mut text = String::new();
                for hunk in &self.hunks[region.hunks.clone()] {
                    if hunk.keep {
                        text.push_str(&self.original[offset..hunk.range.start]);
                        text.push_str(&hunk.replacement);
                        offset = hunk.range.end;
                    }
                }
                text.push_str(&self.original[offset..region.original.end]);
                (region.original.start, text)
            })
            .collect()
    }

    /// Show both versions of kept changes and the original text of skipped changes.
    pub fn merged(&self) -> Merged {
        let mut view = Merged::default();
        let mut offset = 0;
        for hunk in &self.hunks {
            // The private ranges come from exact slices of this immutable UTF-8 text.
            view.append(&self.original[offset..hunk.range.start], LineKind::Same);
            view.rows.push(view.lines.len());
            let old = &self.original[hunk.range.clone()];
            if hunk.keep {
                view.append(old, LineKind::Removed);
                view.append(&hunk.replacement, LineKind::Added);
            } else {
                view.append(old, LineKind::Same);
            }
            offset = hunk.range.end;
        }
        view.append(&self.original[offset..], LineKind::Same);
        if view.text.ends_with('\n') {
            view.lines.push(LineKind::Same);
        }
        view
    }
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result};

    use super::{
        LineKind::{Added, Removed, Same},
        Patch,
    };

    fn apply(patch: &Patch) -> String {
        let mut text = patch.original().to_owned();
        for (range, replacement) in patch.edits().collect::<Vec<_>>().into_iter().rev() {
            text.replace_range(range, replacement);
        }
        text
    }

    #[test]
    fn test_should_preserve_neighbors_at_unicode_and_blank_selections() -> Result<()> {
        let text = "-- 一\nSELECT 1;\nSELECT 2;\n\n";
        let patch = Patch::new(text.into(), vec![(7..15, "SELECT 0")]).context("no patch")?;
        let merged = patch.merged();
        assert_eq!(merged.text, "-- 一\nSELECT 1;\nSELECT 0;\nSELECT 2;\n\n");
        assert_eq!(merged.lines, [Same, Removed, Added, Same, Same, Same]);
        assert_eq!(merged.rows, [1]);
        assert_eq!(apply(&patch), "-- 一\nSELECT 0;\nSELECT 2;\n\n");
        let patch = Patch::new("a\n\nb".into(), vec![(2..2, "x\ny")]).context("no insertion")?;
        assert_eq!(apply(&patch), "a\nx\ny\nb");
        let view = patch.merged();
        assert_eq!(view.text.split('\n').count(), view.lines.len());
        Ok(())
    }

    #[test]
    fn test_should_keep_and_restore_separate_hunks_without_rebasing() -> Result<()> {
        let old = "SELECT a\r\nFROM t\r\nWHERE x;\r\n-- 末尾";
        let new = "SELECT b,\r\n       c\r\nFROM t\r\nWHERE y;\r\n-- 末尾";
        let mut patch = Patch::new(old.into(), vec![(0..old.len(), new)]).context("no diff")?;
        assert_eq!(patch.len(), 2);
        assert_eq!(patch.merged().rows, [0, 4]);
        assert_eq!(apply(&patch), new);
        patch.set_kept(0, false);
        assert_eq!(patch.merged().rows, [0, 2]);
        assert_eq!(apply(&patch), old.replace("WHERE x", "WHERE y"));
        assert_eq!(patch.snippets(), [(0, apply(&patch))]);
        patch.set_kept(1, false);
        assert_eq!(apply(&patch), old);
        assert_eq!(patch.merged().text, old);
        patch.set_kept(0, true);
        assert_eq!(apply(&patch), new.replace("WHERE y", "WHERE x"));
        Ok(())
    }

    #[test]
    fn test_should_group_changes_on_the_same_line_and_reject_overlaps() -> Result<()> {
        let text = "SELECT 1, 2;\nSELECT 3;";
        let edits = vec![(20..21, "三"), (7..8, "一"), (10..11, "二")];
        let patch = Patch::new(text.into(), edits).context("missing patch")?;
        assert_eq!(patch.len(), 2);
        assert_eq!(apply(&patch), "SELECT 一, 二;\nSELECT 三;");
        assert_eq!(
            patch.snippets(),
            [(0, "SELECT 一, 二;\n".into()), (13, "SELECT 三;".into())]
        );
        assert!(Patch::new(text.into(), vec![(0..10, "a"), (9..11, "b")]).is_none());
        assert!(Patch::new("一".into(), vec![(1..3, "b")]).is_none());
        let same = Patch::new("x".into(), vec![(0..1, "x")]).context("no patch")?;
        assert_eq!(same.len(), 0);
        Ok(())
    }
}
