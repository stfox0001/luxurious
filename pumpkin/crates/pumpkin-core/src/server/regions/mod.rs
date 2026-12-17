//! Independent region tick loops (`[world.regions] mode = "regions"`).
//!
//! [`regionizer`] is a pure data structure that turns chunk footprint changes (tickets and loaded
//! chunks) into regions, pending merges and splits. It has no `Server` or `World` dependency; one
//! [`regionizer::Regionizer`] exists per world.
//!
//! The access protocol's primitives: [`gate`] (elements, the region gate, suspension around
//! waits; region-scope ticks run in elements since S6, chains borrow from S8) and [`borrow`] (the
//! main token's record of which regions a plugin/command chain borrowed). [`access`] classifies
//! host operations and checks the access rules (R1, R4) at their entry.
//!
//! [`region`] holds the region records and the per-region hot structures, and one world's region
//! side ([`region::WorldRegions`]) that `TickScope::Region` ticks (S6).
//!
//! [`clock`] (S10) holds the clock domains: every region clock's lag behind the world clock,
//! the lazy rebase of entity tick stamps and the helpers for block entity shifts.
//!
//! Since S8 the protocol is live: [`roots`] is the main token for core code (one root per event
//! dispatch, commands, cross-region mechanics), [`access::ensure`] borrows for the chain that
//! holds it, and [`tasks`] queues chunk work of threads without a chain to the owner region.
//!
//! Since S9 regions tick on their own loops: [`scheduler`] runs them on driver threads, earliest
//! deadline first, while the `Server-Ticker` (G) keeps the world-wide work.
//!
//! S11: [`stats`] reports the loops' numbers (TPS, MSPT, waits) for `/tick query`, `/tps`,
//! `/regions` and the numbers plugins see.
//!
//! Folia API phase 2: [`plugin_tasks`] runs the region and entity scheduler tasks of plugins on
//! the regions that own their location or entity.

pub mod access;
pub mod borrow;
pub mod clock;
pub mod gate;
pub mod plugin_tasks;
pub mod region;
pub mod regionizer;
pub mod roots;
pub mod scheduler;
pub mod stats;
pub mod tasks;
pub mod trace;

#[cfg(test)]
mod folia_tests;
#[cfg(test)]
mod gate_tests;
#[cfg(test)]
mod regionizer_tests;
#[cfg(test)]
mod s11_tests;
#[cfg(test)]
mod stamp_audit;
