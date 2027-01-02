//! The agent: a conversation in which the model looks at a database in steps.
//!
//! ```text
//!  interface ──question──▶ run ──request──▶ ai::converse ──▶ AI service
//!      ▲                    │  ◀──text, calls──┘
//!      │ news, questions    │ call
//!      └────────────────────┤ permission: allowed? ask the user? refused?
//!                           ▼
//!                         tools ──▶ session (a connection of its own) ──▶ database
//! ```
//!
//! The model only names a tool and its arguments. What a tool may do, which database it reaches
//! and who receives the result are decided here and by the user, never by text from the model or
//! from the database.
mod attachment;
mod change;
mod chart;
pub mod permission;
pub mod plugin;
mod recap;
mod reference;
mod run;
mod session;
pub mod skill;
mod talk;
mod tools;

pub use self::{
    attachment::{Attachment, Content, add as attach},
    chart::Chart,
    reference::{MAX_SQL, MAX_TABLES, Reference},
    run::{
        Brain, Conversation, DECISION_WAIT, End, Kept, Limits, MAX_RETRIES, News, Proposal,
        Question, Setting, Step, StepKind, StepState, TurnControl, run,
    },
    session::Access,
    talk::Inquiry,
};

#[cfg(test)]
mod tests;
