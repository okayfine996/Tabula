//! Per-thread model controls for the two supported local Agent Client Protocol adapters.
//! Discover options on demand. Opening a thread or the settings never starts an adapter.
use super::*;
use crate::ai::external::{Catalog, OptionValue, catalog};

#[derive(Default)]
pub(super) enum Discovery {
    #[default]
    Unloaded,
    Loading {
        _cancel: DropGuard,
    },
    Ready,
    Failed(String),
}

#[derive(Default)]
pub(super) struct Controls {
    pub(super) selection: Selection,
    pub(super) discovery: Discovery,
    // Keep the last model list usable while looking up a new model's effort
    // levels, even if the adapter refuses the selection or becomes unavailable.
    pub(super) catalog: Catalog,
}

impl Controls {
    pub(super) fn label(&self, kind: Kind) -> String {
        let model = self.selection.model.as_ref().or_else(|| {
            self.catalog
                .models
                .current()
                .filter(|_| matches!(self.discovery, Discovery::Ready))
        });
        let name = model.map_or_else(|| tr("默认模型"), OptionValue::name);
        format!("{} · {name}", kind.vendor())
    }

    pub(super) fn effort(&self) -> Option<&str> {
        if let Some(value) = &self.selection.effort {
            return Some(value.name());
        }
        let options = &self.catalog.efforts;
        if options.choices.is_empty() {
            return None;
        }
        Some(
            options
                .current()
                .map_or_else(|| tr("思考强度"), OptionValue::name),
        )
    }
}

impl Agent {
    /// Cycle only through choices advertised for this model. The shortcut never
    /// starts an adapter or changes its settings outside this thread.
    pub(super) fn cycle_effort(&mut self, cx: &mut Context<Self>) {
        let options = &self.vendor.catalog.efforts;
        if self.external().is_none()
            || !matches!(self.vendor.discovery, Discovery::Ready)
            || options.choices.len() < 2
        {
            cx.propagate();
            return;
        }
        let current = self
            .vendor
            .selection
            .effort
            .as_ref()
            .or_else(|| options.current());
        let next = options
            .choices
            .iter()
            .position(|v| Some(v) == current)
            .and_then(|index| options.choices.get(index + 1))
            .or_else(|| options.choices.first());
        self.vendor.selection.effort = next.cloned();
        cx.notify();
    }

    pub(super) fn read_options(&mut self, cx: &mut Context<Self>) {
        if !self.models.preferences.enabled {
            return;
        }
        let Some(kind) = self.external() else { return };
        let Some(settings) = self.models.external().get(&kind) else {
            return;
        };
        let path = settings.path.clone();
        let selected = self.vendor.selection.clone();
        let runtime = self.runtime.clone();
        let stop = CancellationToken::new();
        let stale = stop.clone();
        self.vendor.discovery = Discovery::Loading {
            _cancel: stop.clone().drop_guard(),
        };
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    let adapter =
                        tokio::task::spawn_blocking(move || Adapter::find(kind, path.as_deref()))
                            .await?
                            .with_context(|| kind.missing())?
                            .with_selection(selected);
                    catalog(&adapter, &stop).await
                })
                .await
                .and_then(|outcome| outcome);
            let _ = this.update(cx, |s, cx| {
                if stale.is_cancelled() || s.external() != Some(kind) {
                    return;
                }
                s.vendor.discovery = match result {
                    Ok(catalog) => {
                        s.vendor.catalog = catalog;
                        Discovery::Ready
                    }
                    Err(error) => Discovery::Failed(error_text(&error)),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn pick_external_model(
        &mut self,
        model: Option<OptionValue>,
        cx: &mut Context<Self>,
    ) {
        if model != self.vendor.selection.model {
            self.vendor.selection = Selection {
                model,
                effort: None,
            };
            self.vendor.catalog.efforts = Default::default();
        } else if !matches!(self.vendor.discovery, Discovery::Failed(_)) {
            return;
        }
        self.read_options(cx);
    }
}
