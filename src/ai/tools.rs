//! Tools that a model can ask for. This module only describes them. Whoever starts a request runs
//! them and decides whether they may run.
use std::{borrow::Cow, fmt};

use serde_json::Value;

/// What the names of the tools of plugins begin with, so that none can stand for a tool of ours.
pub const PLUGIN_PREFIX: &str = "plugin_";

/// A tool that is offered with a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tool {
    pub name: Cow<'static, str>,
    pub description: String,
    /// The JSON schema of the arguments.
    pub arguments: Value,
}

/// What the model asks for. All of it comes from outside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub id: String,
    pub name: String,
    /// JSON as the model wrote it, which can be broken.
    pub arguments: String,
}

/// A message as the service wrote it. Some services refuse the next request unless the message
/// comes back with all its parts, for example with the signature of the model's thinking.
#[derive(Clone, PartialEq, Eq)]
pub struct Original(Value);

impl Original {
    pub(super) fn new(message: Value) -> Self {
        Self(message)
    }

    pub(super) fn message(&self) -> &Value {
        &self.0
    }
}

impl fmt::Debug for Original {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Original").finish_non_exhaustive()
    }
}
