//! Vanilla `TicketType.PORTAL` (`Entity.placePortalTicket`).
//!
//! Every portal arrival keeps the chunks around it loaded and simulated for 300 ticks, so
//! whatever came through goes on ticking in a dimension without players. The ticket has
//! vanilla's levels: level 30 at the center, one more per chunk of distance, so
//! - 3x3 chunks (level 31) are entity ticking: entities, random ticks, weather;
//! - 5x5 chunks (level 32) are block ticking: scheduled block and fluid ticks, block events and
//!   block entities (`ServerLevel.shouldTickBlocksAt`, `isPositionTickingWithEntitiesLoaded`);
//! - 7x7 chunks (level 33) are full chunks with their entities loaded.

use std::sync::Mutex;

use pumpkin_util::math::{position::BlockPos, vector2::Vector2};
use pumpkin_world::{chunk_system::ChunkLoading, level::Level};
use rustc_hash::{FxHashMap, FxHashSet};

/// Vanilla `register("portal", 300L, ...)`.
const TIMEOUT: u32 = 300;
/// Vanilla `addTicketWithRadius(TicketType.PORTAL, chunk, 3)`.
const RADIUS: i8 = 3;
/// The ticket sits at level `FULL - 3`, so chunks up to 1 away are entity ticking (level 31).
const ENTITY_TICKING_RADIUS: i32 = 1;
/// Chunks up to 2 away are block ticking (level 32).
const BLOCK_TICKING_RADIUS: i32 = 2;
/// Chunks up to 3 away are full chunks (level 33): loaded, with their entities.
const FULL_RADIUS: i32 = 3;

/// Center chunk to ticks left. Placing it again resets the time, like vanilla.
#[derive(Default)]
pub struct PortalTickets {
    tickets: Mutex<FxHashMap<Vector2<i32>, u32>>,
}

fn square(center: Vector2<i32>, radius: i32) -> impl Iterator<Item = Vector2<i32>> {
    (-radius..=radius).flat_map(move |dx| (-radius..=radius).map(move |dz| center.add_raw(dx, dz)))
}

fn simulated(center: Vector2<i32>) -> impl Iterator<Item = Vector2<i32>> {
    square(center, ENTITY_TICKING_RADIUS)
}

/// Whether `chunk` is within `radius` chunks (Chebyshev) of `center`.
const fn within(center: Vector2<i32>, chunk: Vector2<i32>, radius: i32) -> bool {
    (chunk.x - center.x).abs() <= radius && (chunk.y - center.y).abs() <= radius
}

impl PortalTickets {
    /// Vanilla `Entity.placePortalTicket`.
    pub fn place(&self, level: &Level, pos: BlockPos) {
        let center = pos.chunk_and_chunk_relative_position().0;
        let new = self
            .tickets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(center, TIMEOUT)
            .is_none();
        if !new {
            return;
        }
        let chunks: Vec<_> = square(center, FULL_RADIUS).collect();
        // The entities of a chunk stay in memory while it has a watcher.
        level.mark_chunks_as_newly_watched(&chunks);
        let mut loading = level
            .chunk_loading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loading.add_ticket(center, ChunkLoading::FULL_CHUNK_LEVEL - RADIUS);
        loading.send_change();
    }

    /// Counts the tickets down and drops the expired ones.
    pub fn tick(&self, level: &Level) {
        let mut expired = Vec::new();
        self.tickets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|center, left| {
                *left -= 1;
                if *left == 0 {
                    expired.push(*center);
                }
                *left > 0
            });
        if expired.is_empty() {
            return;
        }
        let mut loading = level
            .chunk_loading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for center in expired {
            level.mark_chunks_as_not_watched(square(center, FULL_RADIUS));
            loading.remove_ticket(center, ChunkLoading::FULL_CHUNK_LEVEL - RADIUS);
        }
        loading.send_change();
    }

    /// The entity ticking chunks of all tickets.
    pub fn simulated_chunks(&self) -> Vec<Vector2<i32>> {
        self.tickets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .flat_map(|center| simulated(*center))
            .collect()
    }

    /// The chunks the tickets make block ticking but not entity ticking (the ring of 5x5
    /// around each 3x3), without those in `entity_ticking`. Empty without tickets.
    pub fn block_ticking_only(
        &self,
        entity_ticking: &FxHashSet<Vector2<i32>>,
    ) -> FxHashSet<Vector2<i32>> {
        let tickets = self
            .tickets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if tickets.is_empty() {
            return FxHashSet::default();
        }
        tickets
            .keys()
            .flat_map(|center| square(*center, BLOCK_TICKING_RADIUS))
            .filter(|chunk| {
                !entity_ticking.contains(chunk)
                    && !tickets
                        .keys()
                        .any(|center| within(*center, *chunk, ENTITY_TICKING_RADIUS))
            })
            .collect()
    }

    /// Whether a ticket makes `chunk` block ticking (vanilla `shouldTickBlocksAt` for this
    /// ticket type).
    pub fn ticks_blocks_at(&self, chunk: Vector2<i32>) -> bool {
        self.tickets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .any(|center| within(*center, chunk, BLOCK_TICKING_RADIUS))
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_util::math::{position::BlockPos, vector2::Vector2};

    use super::TIMEOUT;
    use crate::entity::ai::test_support;

    fn active(world: &crate::world::World, chunk: Vector2<i32>) -> bool {
        world.active_chunks.read().unwrap().contains(&chunk)
    }

    /// VC-7: what came through a portal goes on ticking in a level without players, 3x3
    /// chunks for 300 ticks, and placing the ticket again resets the time.
    #[tokio::test]
    async fn portal_ticket_simulates_3x3_chunks_for_300_ticks() {
        let folder = tempfile::tempdir().unwrap();
        let world = test_support::world(&folder);
        let arrival = BlockPos::new(1, 88, -7);
        world.portal_tickets.place(&world.level, arrival);
        world.update_active_chunks();
        for dx in -1..=1 {
            for dz in -2..=0 {
                assert!(active(&world, Vector2::new(dx, dz)), "{dx} {dz}");
            }
        }
        assert!(!active(&world, Vector2::new(2, -1)));
        assert!(!active(&world, Vector2::new(0, 1)));
        assert!(world.level.is_chunk_watched(&Vector2::new(0, -1)));

        for _ in 0..TIMEOUT - 10 {
            world.portal_tickets.tick(&world.level);
        }
        world.portal_tickets.place(&world.level, arrival);
        for _ in 0..TIMEOUT - 1 {
            world.portal_tickets.tick(&world.level);
        }
        world.update_active_chunks();
        assert!(active(&world, Vector2::new(0, -1)));
        assert!(
            world.portal_ticks_blocks_at(Vector2::new(2, -1)),
            "the 5x5 ring"
        );
        world.portal_tickets.tick(&world.level);
        world.update_active_chunks();
        assert!(!active(&world, Vector2::new(0, -1)));
        assert!(
            !world.portal_ticks_blocks_at(Vector2::new(2, -1)),
            "an expired ticket leaves no ring"
        );
        assert!(!world.level.is_chunk_watched(&Vector2::new(0, -1)));
        world.level.shutdown().await;
    }

    /// Two tickets: a chunk one of them makes entity ticking is not in the other's ring.
    #[test]
    fn overlapping_tickets_keep_the_higher_level() {
        use rustc_hash::FxHashSet;

        let tickets = super::PortalTickets::default();
        {
            let mut map = tickets.tickets.lock().unwrap();
            map.insert(Vector2::new(0, 0), TIMEOUT);
            map.insert(Vector2::new(2, 0), TIMEOUT)
        };
        let ring = tickets.block_ticking_only(&FxHashSet::default());
        for entity_ticking in [(1, 0), (2, 0), (3, 0), (-1, 1), (3, -1)] {
            let chunk = Vector2::new(entity_ticking.0, entity_ticking.1);
            assert!(!ring.contains(&chunk), "{chunk:?}");
        }
        for block_ticking in [(-2, 0), (4, 0), (1, 2), (4, -2), (-2, -2)] {
            let chunk = Vector2::new(block_ticking.0, block_ticking.1);
            assert!(ring.contains(&chunk), "{chunk:?}");
            assert!(tickets.ticks_blocks_at(chunk));
        }
        assert!(!ring.contains(&Vector2::new(5, 0)));
        assert!(!tickets.ticks_blocks_at(Vector2::new(5, 0)));
        // 5x5 + 5x5 overlapping in 3 columns: 7x5 = 35, minus the 5x3 entity ticking.
        assert_eq!(ring.len(), 35 - 15);
        let mut active = FxHashSet::default();
        active.insert(Vector2::new(-2, 0));
        assert!(
            !tickets
                .block_ticking_only(&active)
                .contains(&Vector2::new(-2, 0))
        );
    }

    /// Vanilla levels of the portal ticket: the 3x3 chunks tick everything; the ring around
    /// them up to 5x5 runs scheduled ticks, block events and block entities only; the 7x7
    /// chunks keep their entities loaded; nothing ticks further out. In global mode and in
    /// region scope (with a second region elsewhere, so the region replaces only its own
    /// running ticks).
    #[tokio::test(flavor = "multi_thread")]
    async fn portal_ticket_ticks_blocks_in_5x5_chunks() -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::Arc;

        use pumpkin_data::{Block, dimension::Dimension};
        use pumpkin_world::tick::TickPriority;
        use pumpkin_world::world::BlockFlags;

        use crate::block::entities::bell::BellBlockEntity;
        use crate::server::regions::regionizer::RegionizerConfig;
        use crate::world::tick_scope::TickScope;

        for regions in [false, true] {
            let folder = tempfile::tempdir()?;
            let server = test_support::server(&folder).await?;
            let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
            let mut chunks = Vec::new();
            for x in -4..=4 {
                for z in -4..=4 {
                    chunks.push(Vector2::new(x, z));
                }
            }
            if regions {
                chunks.push(Vector2::new(1000, 0));
            }
            for chunk in &chunks {
                world.level.loaded_chunks.insert(
                    *chunk,
                    pumpkin_world::chunk::ChunkData::empty_sync(chunk.x, chunk.y),
                );
            }
            world.level.mark_chunks_as_newly_watched(&chunks);
            if regions {
                let regions = world.enable_regions(RegionizerConfig::default())?;
                assert_eq!(regions.region_count(), 2);
            }
            let lit = Block::REDSTONE_LAMP
                .with_property(
                    Block::REDSTONE_LAMP.default_state.id,
                    Block::REDSTONE_LAMP
                        .parse_property("lit", "true")
                        .map_err(|_| "lit")?,
                )
                .ok_or("lit lamp")?;
            let strict = BlockFlags::NOTIFY_LISTENERS
                | BlockFlags::UPDATE_KNOWN_SHAPE
                | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK
                | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK;
            // Chunk x 1: entity ticking; 2: block ticking; 3: full only.
            let mut bells = Vec::new();
            for chunk_x in 1..=3 {
                let lamp = BlockPos::new(chunk_x * 16 + 4, 64, 4);
                world.set_block_state(&lamp, lit, strict);
                world.schedule_block_tick(&Block::REDSTONE_LAMP, lamp, 1, TickPriority::Normal);
                let bell = BlockPos::new(chunk_x * 16 + 8, 64, 8);
                world.set_block_state(&bell, Block::BELL.default_state.id, strict);
                let entity = Arc::new(BellBlockEntity::new(bell));
                entity.ringing.store(true);
                world.add_block_entity(entity.clone());
                bells.push(entity);
            }

            world
                .portal_tickets
                .place(&world.level, BlockPos::new(8, 64, 8));
            for x in -3..=3 {
                assert!(world.level.is_chunk_watched(&Vector2::new(x, 3)), "7x7 {x}");
            }
            if !regions {
                world.update_active_chunks_in(&TickScope::World);
                assert!(active(&world, Vector2::new(1, 0)));
                assert!(!active(&world, Vector2::new(2, 0)));
                assert!(world.portal_ticks_blocks_at(Vector2::new(2, -2)));
                assert!(
                    !world.portal_ticks_blocks_at(Vector2::new(1, 0)),
                    "3x3 is entity ticking"
                );
                assert!(!world.portal_ticks_blocks_at(Vector2::new(3, 0)));
                assert!(TickScope::World.ticks_chunk(&world, Vector2::new(2, 0)));
                assert!(!TickScope::World.ticks_chunk(&world, Vector2::new(3, 0)));
            }

            for _ in 0..2 {
                server.tick_rate_manager.tick();
                server.tick();
                server.update_tick_times(50_000_000);
            }

            let lamp_lit = |chunk_x: i32| {
                world.get_block_state_id(&BlockPos::new(chunk_x * 16 + 4, 64, 4)) == lit
            };
            assert_eq!(
                (lamp_lit(1), lamp_lit(2), lamp_lit(3)),
                (false, false, true),
                "scheduled ticks run in 5x5 (regions: {regions})"
            );
            let rang: Vec<_> = bells.iter().map(|bell| bell.ring_ticks.load()).collect();
            assert_eq!(
                rang,
                vec![2, 2, 0],
                "block entities tick in 5x5 (regions: {regions})"
            );
        }
        Ok(())
    }
}
