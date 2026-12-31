//! Only the two model selectors of the tested adapters cross this boundary.
//! In particular, a permission, provider or mode advertised by an adapter is never forwarded.
use agent_client_protocol::v1::schema::{
    InitialSessionConfigOption, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionCategory, SessionConfigOptionValue, SessionConfigSelectOption,
    SessionConfigSelectOptions,
};
use anyhow::{Result, ensure};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{Adapter, Job, Kind, Request, talk};
use crate::i18n::tr;

const MAX_CHOICES: usize = 256;
const MAX_LABEL: usize = 256;
const MODEL: &str = "model";

fn effort_id(kind: Kind) -> &'static str {
    match kind {
        Kind::Codex => "reasoning_effort",
        Kind::Claude => "effort",
    }
}

/// A label and opaque value returned by this adapter, never an executable argument.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionValue {
    id: String,
    name: String,
}

impl OptionValue {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    fn initial(&self, key: &'static str) -> InitialSessionConfigOption {
        InitialSessionConfigOption::new(key, SessionConfigOptionValue::value_id(self.id.clone()))
    }
}

/// Choices stay in this thread and never alter the vendor's global settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub model: Option<OptionValue>,
    pub effort: Option<OptionValue>,
}

impl Selection {
    pub(super) fn is_empty(&self) -> bool {
        self.model.is_none() && self.effort.is_none()
    }

    pub(super) fn initial(&self, kind: Kind) -> Vec<InitialSessionConfigOption> {
        // Changing the model can change which effort values are available.
        let model = self.model.as_ref().map(|v| v.initial(MODEL));
        let effort = self.effort.as_ref().map(|v| v.initial(effort_id(kind)));
        model.into_iter().chain(effort).collect()
    }

    /// ACP can ignore stale initial values. Refuse to send a prompt on a silent fallback.
    pub(super) fn check(&self, catalog: &Catalog) -> Result<()> {
        let matches = |value: &Option<OptionValue>, options: &Options| {
            value.as_ref().is_none_or(|value| {
                options
                    .current()
                    .is_some_and(|active| active.id == value.id)
            })
        };
        ensure!(
            matches(&self.model, &catalog.models) && matches(&self.effort, &catalog.efforts),
            tr("外部 Agent 未接受所选模型或思考强度，请刷新模型列表后重选")
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    current: Option<usize>,
    pub choices: Vec<OptionValue>,
}

impl Options {
    pub fn current(&self) -> Option<&OptionValue> {
        self.current.and_then(|i| self.choices.get(i))
    }

    fn read(
        source: &[SessionConfigOption],
        id: &str,
        category: SessionConfigOptionCategory,
    ) -> Self {
        let mut entries = source.iter().filter(|entry| entry.id.0.as_ref() == id);
        let Some(entry) = entries.next() else {
            return Self::default();
        };
        if entries.next().is_some() || entry.category.as_ref() != Some(&category) {
            return Self::default();
        }
        let SessionConfigKind::Select(select) = &entry.kind else {
            return Self::default();
        };
        let mut values = Self::default();
        let mut add = |option: &SessionConfigSelectOption| {
            let id = option.value.0.as_ref();
            if values.choices.len() >= MAX_CHOICES
                || !valid_id(id)
                || !valid_label(&option.name)
                || values.choices.iter().any(|item| item.id == id)
            {
                return;
            }
            if option.value == select.current_value {
                values.current = Some(values.choices.len());
            }
            values.choices.push(OptionValue {
                id: id.to_owned(),
                name: option.name.clone(),
            });
        };
        match &select.options {
            SessionConfigSelectOptions::Ungrouped(options) => {
                options.iter().take(MAX_CHOICES).for_each(&mut add)
            }
            SessionConfigSelectOptions::Grouped(groups) => groups
                .iter()
                .take(MAX_CHOICES)
                .flat_map(|group| &group.options)
                .take(MAX_CHOICES)
                .for_each(&mut add),
            _ => {}
        }
        values
    }
}

fn valid_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_LABEL
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:/@+[]".contains(&b))
}

fn valid_label(text: &str) -> bool {
    text.len() <= MAX_LABEL
        && !text.trim().is_empty()
        && text.chars().all(|c| {
            c.is_alphanumeric() || c.is_ascii_punctuation() || " ·—–…（）【】，：".contains(c)
        })
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub models: Options,
    pub efforts: Options,
}

impl Catalog {
    pub(super) fn read(kind: Kind, source: &[SessionConfigOption]) -> Self {
        if source.len() > MAX_CHOICES {
            return Self::default();
        }
        Self {
            models: Options::read(source, MODEL, SessionConfigOptionCategory::Model),
            efforts: Options::read(
                source,
                effort_id(kind),
                SessionConfigOptionCategory::ThoughtLevel,
            ),
        }
    }
}

/// Look up the model and reasoning controls without sending a question, schema, or tools.
///
/// # Errors
/// Returns an error if the adapter fails its version or policy checks or rejects the selection.
pub async fn catalog(adapter: &Adapter, stop: &CancellationToken) -> Result<Catalog> {
    let (send, receive) = oneshot::channel();
    let (events, _received) = mpsc::unbounded_channel();
    let job = Job {
        kind: adapter.kind,
        system: String::new(),
        request: Request::Catalog(send),
        tools: Vec::new(),
    };
    talk(adapter, job, events, stop, None).await?;
    Ok(receive.await?)
}

#[cfg(test)]
mod tests {
    use agent_client_protocol::v1::schema::SessionConfigSelectGroup;
    use anyhow::Context as _;

    use super::*;

    #[test]
    fn test_should_select_only_the_supported_model_and_effort_in_order() -> Result<()> {
        let model = SessionConfigOption::select(
            "model",
            "Models",
            "a",
            vec![SessionConfigSelectGroup::new(
                "group",
                "Series",
                vec![
                    SessionConfigSelectOption::new("a", "Alpha"),
                    SessionConfigSelectOption::new("bad", "Not\na label"),
                    SessionConfigSelectOption::new("b", "Beta"),
                ],
            )],
        )
        .category(SessionConfigOptionCategory::Model);
        let effort = SessionConfigOption::select(
            "reasoning_effort",
            "Effort",
            "low",
            vec![
                SessionConfigSelectOption::new("low", "Low"),
                SessionConfigSelectOption::new("high", "High"),
            ],
        )
        .category(SessionConfigOptionCategory::ThoughtLevel);
        let mode = SessionConfigOption::select(
            "mode",
            "Mode",
            "allow",
            vec![SessionConfigSelectOption::new("allow", "Allow")],
        )
        .category(SessionConfigOptionCategory::Model);
        let options = [mode, model, effort];
        let catalog = Catalog::read(Kind::Codex, &options);
        assert_eq!(catalog.models.choices.len(), 2);
        assert_eq!(catalog.models.current().context("model")?.name(), "Alpha");
        assert!(
            Catalog::read(Kind::Claude, &options)
                .efforts
                .choices
                .is_empty()
        );
        let mut selection = Selection {
            model: catalog.models.current().cloned(),
            effort: catalog.efforts.current().cloned(),
        };
        selection.check(&catalog)?;
        let initial = selection.initial(Kind::Codex);
        let keys = initial
            .iter()
            .map(|item| &*item.config_id.0)
            .collect::<Vec<_>>();
        assert_eq!(keys, ["model", "reasoning_effort"]);
        selection.effort = catalog.efforts.choices.last().cloned();
        assert!(selection.check(&catalog).is_err());
        selection.effort = None;
        selection.model = catalog.models.choices.last().cloned();
        assert!(selection.check(&catalog).is_err());
        assert!(selection.check(&Catalog::default()).is_err());
        Selection::default().check(&Catalog::default())?;
        Ok(())
    }

    #[test]
    fn test_should_ignore_duplicate_or_misclassified_and_oversize_options() {
        let option = SessionConfigOption::select(
            "model",
            "Model",
            "a",
            vec![
                SessionConfigSelectOption::new("a", "A"),
                SessionConfigSelectOption::new("a", "A again"),
                SessionConfigSelectOption::new("a b", "B"),
                SessionConfigSelectOption::new("b", "B\u{202e}"),
                SessionConfigSelectOption::new("c", "C".repeat(MAX_LABEL + 1)),
                SessionConfigSelectOption::new("x".repeat(MAX_LABEL + 1), "Oversized"),
            ],
        )
        .category(SessionConfigOptionCategory::Model);
        let modes = option.clone().category(SessionConfigOptionCategory::Mode);
        assert!(
            Catalog::read(Kind::Codex, &[modes])
                .models
                .choices
                .is_empty()
        );
        assert_eq!(
            Catalog::read(Kind::Codex, std::slice::from_ref(&option))
                .models
                .choices
                .len(),
            1
        );
        assert!(
            Catalog::read(Kind::Codex, &[option.clone(), option])
                .models
                .choices
                .is_empty()
        );
    }
}
