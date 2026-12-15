//! Ring's brain: the ledger, the queue and the jump keys for a herdr fork.
//!
//! `engine::step` holds every rule and is pure. `daemon` is the only writer: it polls herdr,
//! runs `step`, saves the ledger and sends token changes. `cli` is the `ring` command.
#![warn(clippy::cognitive_complexity, clippy::too_many_lines)]

pub mod card;
pub mod cli;
pub mod daemon;
pub mod engine;
pub mod find;
pub mod herdr;
pub mod hook;
pub mod ledger;
pub mod live;
pub mod model;
pub mod open;
pub mod paths;
pub mod picker;
pub mod popups;
pub mod reentry;
pub mod search;
pub mod settings;
pub mod stats;
pub mod sweep;
pub mod tags;
pub mod transcript;

#[cfg(test)]
pub(crate) mod testing;
