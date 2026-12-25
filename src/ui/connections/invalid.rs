//! Says which field of the connection dialog holds an entry that cannot be used.
use std::{
    error::Error,
    fmt::{Display, Formatter, Result as FormatResult},
};

use super::*;

/// An entry that cannot be used, and the field it is in.
#[derive(Debug)]
struct InvalidEntry {
    message: String,
    page: ConnectionPage,
    field: Entity<InputState>,
}

impl Display for InvalidEntry {
    fn fmt(&self, f: &mut Formatter<'_>) -> FormatResult {
        f.write_str(&self.message)
    }
}

impl Error for InvalidEntry {}

pub(super) fn invalid_entry(
    message: String,
    page: ConnectionPage,
    field: &Entity<InputState>,
) -> anyhow::Error {
    InvalidEntry {
        message,
        page,
        field: field.clone(),
    }
    .into()
}

/// Names the field that a failure is about.
pub(super) trait Blame<T> {
    fn blame(self, page: ConnectionPage, field: &Entity<InputState>) -> anyhow::Result<T>;
}

impl<T> Blame<T> for anyhow::Result<T> {
    fn blame(self, page: ConnectionPage, field: &Entity<InputState>) -> anyhow::Result<T> {
        self.map_err(|error| invalid_entry(error.to_string(), page, field))
    }
}

impl Workspace {
    /// Shows why the form cannot be used. When one field is to blame, the dialog opens its page and
    /// puts the cursor in it.
    pub(in crate::ui) fn reject_connection(
        &mut self,
        error: &anyhow::Error,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay_feedback = Some(error.to_string());
        self.invalid_field = None;
        if let Some(entry) = error.downcast_ref::<InvalidEntry>() {
            self.connection_page = entry.page;
            self.invalid_field = Some(entry.field.entity_id());
            let focus = entry.field.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// The field to mark. The mark goes away together with the message.
    pub(in crate::ui) fn field_to_mark(&self) -> Option<EntityId> {
        self.invalid_field
            .filter(|_| self.overlay_feedback.is_some())
    }
}
