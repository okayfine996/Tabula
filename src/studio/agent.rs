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
pub mod permission;
mod recap;
mod run;
mod session;
mod tools;

pub use self::{
    run::{Conversation, End, Kept, Limits, News, Question, Setting, Step, StepState, run},
    session::Access,
};

#[cfg(test)]
mod tests;
