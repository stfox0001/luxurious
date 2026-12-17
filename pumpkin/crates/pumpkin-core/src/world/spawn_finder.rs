//! Vanilla `PlayerSpawnFinder`, and the search for the spawn of a new world.

use pumpkin_data::BlockState;
use pumpkin_data::entity::EntityType;
use pumpkin_util::GameMode;
use pumpkin_util::math::boundingbox::{BoundingBox, EntityDimensions};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::chunk::ChunkHeightmapType;
use rand::RngExt;

use super::World;
use crate::entity::spawn_util::is_face_full_up;

const MAX_CANDIDATES: i64 = 1024;
/// The chunks around the climate spawn that are searched for a place, in each direction.
const SEARCH_CHUNKS: i32 = 5;
/// Vanilla `ChunkGenerator.getSpawnHeight`, used below a ceiling.
const CAVE_SPAWN_HEIGHT: i32 = 64;

impl World {
    /// Vanilla `PlayerSpawnFinder.findSpawn`: a safe place in the spawn radius around `spawn`.
    pub async fn find_player_spawn(&self, spawn: BlockPos) -> Vector3<f64> {
        let is_adventure = self.server.upgrade().is_some_and(|server| {
            server
                .defaultgamemode
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .gamemode
                == GameMode::Adventure
        });
        if !is_adventure {
            let radius = self.level_info.load().game_rules.respawn_radius;
            let border_distance = self
                .worldborder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_distance_to_border(f64::from(spawn.0.x), f64::from(spawn.0.z))
                .floor();
            let radius = if border_distance <= 1.0 {
                1
            } else {
                radius.max(0).min(border_distance as i64)
            };
            for Vector2 { x, y: z } in spawn_candidates(radius) {
                let column = Vector2::new(spawn.0.x + x, spawn.0.z + z);
                self.load_chunk_of(column).await;
                if let Some(pos) = self.surface_spawn(column)
                    && self.fits_player(&pos)
                {
                    return pos.to_f64();
                }
            }
        }
        self.load_chunk_of(Vector2::new(spawn.0.x, spawn.0.z)).await;
        self.fix_spawn_height(spawn).to_f64()
    }

    async fn load_chunk_of(&self, column: Vector2<i32>) {
        let chunk = Vector2::new(column.x >> 4, column.y >> 4);
        self.level.get_or_fetch_chunk(chunk, |_| ()).await;
    }

    /// Vanilla `getLevelRespawnPos`.
    fn surface_spawn(&self, column: Vector2<i32>) -> Option<BlockPos> {
        let height = |kind| self.get_heightmap_height(kind, column.x, column.y);
        let top = if self.dimension.has_ceiling {
            CAVE_SPAWN_HEIGHT
        } else {
            height(ChunkHeightmapType::MotionBlocking)
        };
        if top < self.min_y {
            return None;
        }
        let surface = height(ChunkHeightmapType::WorldSurface);
        if surface <= top && surface > height(ChunkHeightmapType::OceanFloor) {
            return None;
        }
        for y in (self.min_y..=top + 1).rev() {
            let pos = BlockPos(Vector3::new(column.x, y, column.y));
            let state = self.get_block_state(&pos);
            if has_fluid(state) {
                return None;
            }
            if is_face_full_up(state) {
                return Some(pos.up());
            }
        }
        None
    }

    /// Vanilla `fixupSpawnHeight`: the lowest free place of the column at or above the ground.
    fn fix_spawn_height(&self, mut pos: BlockPos) -> BlockPos {
        let max_y = self.min_y + self.dimension.height - 1;
        while !self.fits_player(&pos) && pos.0.y < max_y {
            pos = pos.up();
        }
        pos = pos.down();
        while self.fits_player(&pos) && pos.0.y > self.min_y {
            pos = pos.down();
        }
        pos.up()
    }

    /// Vanilla `noCollisionNoLiquid`.
    fn fits_player(&self, pos: &BlockPos) -> bool {
        let [width, height] = EntityType::PLAYER.dimension;
        let dimensions = EntityDimensions::new(width, height, EntityType::PLAYER.eye_height);
        let center = pos.to_f64();
        let bounds = BoundingBox::new_from_pos(center.x, center.y, center.z, &dimensions);
        self.is_space_empty(bounds)
            && self.no_entity_collision(None, bounds)
            && BlockPos::iterate(bounds.min_block_pos(), bounds.max_block_pos())
                .all(|pos| !has_fluid(self.get_block_state(&pos)))
    }
}

const fn has_fluid(state: &BlockState) -> bool {
    state.is_liquid() || state.is_waterlogged()
}

/// Finds a place for a player without an own spawn point, around the spawn of the world.
pub async fn find_spawn(world: &World) -> Vector3<f64> {
    let spawn = world.level_info.load().spawn_block();
    world.find_player_spawn(spawn).await
}

/// Vanilla `MinecraftServer.setInitialSpawn`. `origin` is the chunk that the climate suggests.
pub async fn set_initial_spawn(world: &World, origin: Vector2<i32>) {
    let mut spawn = None;
    for chunk in spiral() {
        let chunk = Vector2::new(origin.x + chunk.x, origin.y + chunk.y);
        world
            .load_chunk_of(Vector2::new(chunk.x << 4, chunk.y << 4))
            .await;
        spawn = (0..256).find_map(|column| {
            world.surface_spawn(Vector2::new(
                (chunk.x << 4) + column / 16,
                (chunk.y << 4) + column % 16,
            ))
        });
        if spawn.is_some() {
            break;
        }
    }
    let spawn = spawn.unwrap_or_else(|| {
        BlockPos(Vector3::new(
            (origin.x << 4) + 8,
            CAVE_SPAWN_HEIGHT,
            (origin.y << 4) + 8,
        ))
    });
    world.set_spawn_location(&spawn, 0.0, 0.0);
}

/// The chunks of a square, from the inside to the outside, in vanilla's order.
fn spiral() -> impl Iterator<Item = Vector2<i32>> {
    let side = SEARCH_CHUNKS * 2 + 1;
    let (mut pos, mut step) = (Vector2::new(0, 0), Vector2::new(0, -1));
    (0..side * side).map(move |_| {
        let current = pos;
        if pos.x == pos.y || pos.x < 0 && pos.x == -pos.y || pos.x > 0 && pos.x == 1 - pos.y {
            step = Vector2::new(-step.y, step.x);
        }
        pos = Vector2::new(pos.x + step.x, pos.y + step.y);
        current
    })
}

/// The columns around the spawn in the order vanilla tries them, starting at a random one.
fn spawn_candidates(radius: i64) -> impl Iterator<Item = Vector2<i32>> {
    let side = radius * 2 + 1;
    let count = side.saturating_mul(side).min(MAX_CANDIDATES);
    let step = if count <= 16 { count - 1 } else { 17 };
    let offset = rand::rng().random_range(0..count);
    (0..count).map(move |index| {
        let value = (offset + step * index) % count;
        Vector2::new(
            (value % side - radius) as i32,
            (value / side - radius) as i32,
        )
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{spawn_candidates, spiral};

    #[test]
    fn every_column_of_the_radius_is_tried_once() {
        for radius in [0, 1, 2, 10] {
            let columns: HashSet<_> = spawn_candidates(radius).map(|c| (c.x, c.y)).collect();
            assert_eq!(columns.len() as i64, (radius * 2 + 1).pow(2));
            assert!(
                columns
                    .iter()
                    .all(|(x, z)| i64::from(x.abs().max(z.abs())) <= radius)
            );
        }
        assert_eq!(spawn_candidates(i64::from(i32::MAX)).count(), 1024);
    }

    #[test]
    fn the_spiral_covers_the_square_from_inside() {
        let chunks: Vec<_> = spiral().map(|chunk| (chunk.x, chunk.y)).collect();
        assert_eq!(chunks[..4], [(0, 0), (1, 0), (1, 1), (0, 1)]);
        assert_eq!(chunks.iter().collect::<HashSet<_>>().len(), 121);
        assert!(chunks.iter().all(|(x, z)| x.abs().max(z.abs()) <= 5));
    }
}
