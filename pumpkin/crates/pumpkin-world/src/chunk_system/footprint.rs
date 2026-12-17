//! Ticket footprint hook for the region runtime (FINAL §3.2 "Inputs", step S7).
//!
//! The chunk system reports when a chunk gains or loses ticket intent: its loading level reaches
//! [`FOOTPRINT_LEVEL`] or better (a full chunk with one ring of margin) or leaves it. The region
//! runtime in `pumpkin-core` implements [`FootprintListener`] and turns these edges into
//! regionizer footprint changes, so a chunk requested by one region is owned before it loads.
//!
//! Nothing is installed in `global` mode: [`super::ChunkLoading`] then skips the bookkeeping.

use super::{ChunkLoading, ChunkPos};

/// Chunks whose loading level is at most this have ticket intent: the full-chunk level plus one
/// ring, i.e. a player ticket covers `view distance + 1` chunks around the player.
pub const FOOTPRINT_LEVEL: i8 = ChunkLoading::FULL_CHUNK_LEVEL + 1;

/// Receives ticket footprint edges from [`super::ChunkLoading`].
///
/// Called with the chunk-loading lock held, from whatever thread changed the tickets: it must not
/// wait and must not call back into the chunk loading.
pub trait FootprintListener: Send + Sync {
    /// `edges` in the order they happened: `(chunk, true)` when the chunk gained ticket intent,
    /// `(chunk, false)` when it lost it. Each chunk alternates, starting with `true`.
    fn ticket_edges(&self, edges: &[(ChunkPos, bool)]);
}
