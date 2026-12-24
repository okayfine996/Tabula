//! Unsaved models belong to an editor. Reserve a place for each editor
//! before loading, so a failed load, a concurrent editor or the order in
//! which windows close cannot silently evict another draft.
use std::{cell::RefCell, rc::Rc};

use anyhow::{Result, ensure};

use super::{Collection, Document, Snapshot, storage::next_name};
use crate::i18n::tf;

const CAPACITY: usize = 32;

#[derive(Default)]
struct State {
    parked: Vec<(String, Draft)>,
    open: usize,
}

#[derive(Default, Clone)]
pub(in crate::ui) struct Drafts(Rc<RefCell<State>>);

#[derive(Clone)]
pub(super) struct Draft {
    doc: Document,
    revision: u64,
}

pub(super) struct Slot {
    store: Drafts,
    scope: String,
    pub(super) draft: Option<Draft>,
}

impl Drafts {
    pub(super) fn reserve(&self, scope: &str) -> Result<Slot> {
        let mut state = self.0.borrow_mut();
        let index = state.parked.iter().rposition(|(s, _)| s == scope);
        ensure!(
            index.is_some() || state.open.saturating_add(state.parked.len()) < CAPACITY,
            tf!(
                "已有 {CAPACITY} 个模型编辑器或草稿，请先保存并关闭不再使用的模型",
                "{CAPACITY} model editors or drafts are already open. Save and close the ones you \
                 no longer use"
            )
        );
        let draft = index.map(|i| state.parked.remove(i).1);
        state.open = state.open.saturating_add(1);
        Ok(Slot {
            store: self.clone(),
            scope: scope.to_owned(),
            draft,
        })
    }

    pub(in crate::ui) fn parked(&self) -> usize {
        self.0.borrow().parked.len()
    }
}

impl Slot {
    pub(super) fn park(&mut self, doc: Document, book: &Snapshot<Collection>) {
        self.draft = Some(Draft {
            doc,
            revision: book.revision(),
        });
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut state = self.store.0.borrow_mut();
        state.open = state.open.saturating_sub(1);
        if let Some(draft) = self.draft.take() {
            state.parked.push((std::mem::take(&mut self.scope), draft));
        }
    }
}

impl Draft {
    pub(super) fn restore(self, book: &Snapshot<Collection>) -> (Document, bool) {
        let mut doc = self.doc;
        let changed = self.revision != book.revision()
            && book
                .data
                .documents
                .iter()
                .any(|stored| stored.name == doc.name);
        if changed {
            // Keep the new name within the model's 256 character limit.
            let base = doc.name.chars().take(220).collect::<String>();
            doc.name = next_name(&book.data, &tf!("{base} 恢复副本", "{base} recovered copy"));
        }
        (doc, changed)
    }
}

#[cfg(test)]
mod tests {
    use anyhow::{Context as _, Result};

    use super::{CAPACITY, Collection, Document, Drafts, Snapshot};
    use crate::config::connection::DatabaseKind;

    #[test]
    fn test_should_keep_independent_drafts_across_failed_loads_and_clean_closes() -> Result<()> {
        let store = Drafts::default();
        let book = Snapshot::default();
        let mut a = store.reserve("a")?;
        let mut b = store.reserve("a")?;
        let clean = store.reserve("a")?;
        a.park(
            Document::blank("first".into(), DatabaseKind::Postgres),
            &book,
        );
        b.park(
            Document::blank("second".into(), DatabaseKind::Postgres),
            &book,
        );
        drop((a, b, clean));
        assert_eq!(store.parked(), 2);
        assert!(store.reserve("b")?.draft.is_none());
        drop(store.reserve("a")?);
        assert_eq!(store.parked(), 2);
        let mut one = store.reserve("a")?;
        let mut two = store.reserve("a")?;
        let mut names = vec![
            one.draft.take().context("first")?.restore(&book).0.name,
            two.draft.take().context("second")?.restore(&book).0.name,
        ];
        names.sort();
        assert_eq!(names, ["first", "second"]);
        drop((one, two));
        assert_eq!(store.parked(), 0);
        Ok(())
    }

    #[test]
    fn test_should_protect_a_newer_saved_model_from_a_recovered_draft() -> Result<()> {
        let mut slot = Drafts::default().reserve("a")?;
        let doc = Document::blank("Notes".into(), DatabaseKind::Postgres);
        slot.park(doc.clone(), &Snapshot::default());
        let book = serde_json::from_value::<Snapshot<Collection>>(
            serde_json::json!({"data":{"documents":[doc]},"revision":2}),
        )?;
        let (copy, changed) = slot.draft.take().context("parked")?.restore(&book);
        assert!(changed);
        assert_eq!(copy.name, "Notes 恢复副本");
        copy.validate()?;
        Ok(())
    }

    #[test]
    fn test_should_reserve_capacity_before_opening_an_editor() -> Result<()> {
        let drafts = Drafts::default();
        let mut slots = (0..CAPACITY)
            .map(|_| drafts.reserve("a"))
            .collect::<Result<Vec<_>>>()?;
        assert!(drafts.reserve("b").is_err());
        if let Some(mut slot) = slots.pop() {
            slot.park(
                Document::blank("A".into(), DatabaseKind::Postgres),
                &Snapshot::default(),
            );
        }
        assert!(drafts.reserve("b").is_err());
        assert!(drafts.reserve("a")?.draft.is_some());
        Ok(())
    }
}
