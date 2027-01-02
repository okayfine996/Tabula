//! Explicit context is snapshotted with the prompt. Every recipient sees the same material.
use anyhow::ensure;

use super::*;
use crate::{
    ai::Part,
    studio::agent::{Attachment, Reference},
};

pub(super) struct Material {
    references: Vec<Reference>,
    tables: Selection,
    files: Vec<Attachment>,
    enabled: BTreeMap<String, String>,
}

impl Material {
    pub(super) fn needs_preview(&self) -> bool {
        !self.files.is_empty()
            || self
                .references
                .iter()
                .any(|item| !matches!(item, Reference::Table { .. }))
    }

    pub(super) fn skill_choices(&self) -> BTreeMap<String, String> {
        self.references
            .iter()
            .filter_map(|item| match item {
                Reference::Skill { name, digest } => Some((name.clone(), digest.clone())),
                _ => None,
            })
            .collect()
    }

    /// Load only referenced skills, verify their saved digest and check all files before sending.
    pub(super) async fn append(self, drafts: &mut [Draft]) -> anyhow::Result<()> {
        let chosen = self.skill_choices();
        let tables =
            self.tables
                .including(self.references.iter().filter_map(|item| match item {
                    Reference::Table { schema: None, name } => Some(name.clone()),
                    _ => None,
                }))?;
        ensure!(
            chosen
                .iter()
                .all(|(name, digest)| self.enabled.get(name) == Some(digest)),
            tr("引用的技能已更改或停用，请重新选择")
        );
        let enabled = skills(chosen).await?;
        let mut parts = self
            .references
            .iter()
            .filter_map(|item| item.material(&enabled).transpose())
            .collect::<anyhow::Result<Vec<Part>>>()?;
        parts.extend(self.files.iter().map(|file| file.part(true)));
        for draft in drafts {
            draft.tables.clone_from(&tables);
            draft.material.extend(parts.iter().cloned());
        }
        Ok(())
    }
}

impl Inline {
    pub(super) fn material(&self, cx: &App) -> Material {
        Material {
            references: self.mentions.references(&self.prompt.read(cx).content()),
            tables: self.tables.clone(),
            files: self
                .files
                .added
                .iter()
                .map(|added| added.file.clone())
                .collect(),
            enabled: self.models.skills().clone(),
        }
    }
}
