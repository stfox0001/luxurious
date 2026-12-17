use crate::chunk::ChunkData;
use crate::chunk::io::Dirtiable;
use crate::chunk::palette::BlockPalette;
use crate::level::{Level, SyncChunk};
use pumpkin_config::lighting::LightingEngineConfig;
use pumpkin_data::{Block, BlockDirection, BlockState};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector2::Vector2;
use rustc_hash::FxHashSet;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

/// Keeps the light of loaded chunks up to date when blocks change.
///
/// Like vanilla's `ThreadedLevelLightEngine` this is no work of the tick: once
/// [`Self::start_thread`] ran, changed blocks are collected and a thread of the level lights them
/// in batches. A block that changes several times before its batch counts once.
pub struct DynamicLightEngine {
    min_y: i32,
    max_y: i32,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    pending: Mutex<Pending>,
    added: Condvar,
}

#[derive(Default)]
struct Pending {
    blocks: FxHashSet<BlockPos>,
    /// Whether a thread takes `blocks`. Without one, every change is lit at once.
    has_thread: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Changes of at least this stretch of time share a batch.
const BATCH_PAUSE: Duration = Duration::from_millis(10);
/// How often an idle thread looks whether its level is gone.
const IDLE_CHECK: Duration = Duration::from_millis(250);

impl DynamicLightEngine {
    #[must_use]
    pub fn new(min_y: i32, max_y: i32) -> Self {
        Self {
            min_y,
            max_y,
            shared: Arc::default(),
        }
    }

    /// Lights block changes on a thread of their own from now on. It ends with the level, after
    /// it lit what was left.
    pub fn start_thread(&self, level: &Arc<Level>) {
        {
            let mut pending = self.shared.lock();
            if pending.has_thread {
                return;
            }
            pending.has_thread = true;
        }
        let shared = Arc::clone(&self.shared);
        let weak = Arc::downgrade(level);
        let spawned = std::thread::Builder::new()
            .name("Light engine".into())
            .spawn(move || run_thread(&shared, &weak));
        match spawned {
            Ok(thread) => level
                .thread_tracker
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(thread),
            Err(err) => {
                tracing::warn!("No thread for the light engine, the tick does its work: {err}");
                self.shared.lock().has_thread = false;
            }
        }
    }

    /// Handles all lighting updates triggered by a block change (placement/break).
    pub fn update_lighting_at(&self, level: &Arc<Level>, pos: BlockPos) {
        if pumpkin_util::lith::LIGHT_THREAD.on() {
            let mut pending = self.shared.lock();
            if pending.has_thread {
                let was_empty = pending.blocks.is_empty();
                pending.blocks.insert(pos);
                drop(pending);
                if was_empty {
                    self.shared.added.notify_one();
                }
                return;
            }
        }
        self.light(level, vec![pos]);
    }

    /// Updates block light and sky light around blocks that changed.
    fn light(&self, level: &Level, mut blocks: Vec<BlockPos>) {
        // From the top: sky light comes from there.
        blocks.sort_unstable_by_key(|pos| std::cmp::Reverse(pos.0.y));
        let full = match level.lighting_config {
            LightingEngineConfig::Default => None,
            LightingEngineConfig::Full => Some(15),
            LightingEngineConfig::Dark => Some(0),
        };
        let has_sky = level.world_gen.load().dimension().has_skylight;
        let mut pass = LightPass::new(level, self.min_y, self.max_y);
        if let Some(light) = full {
            for pos in &blocks {
                pass.set::<false>(pos, light);
                pass.set::<true>(pos, light);
            }
            return;
        }
        pass.update::<false>(&blocks);
        if has_sky {
            pass.update::<true>(&blocks);
        }
    }
}

/// Gives the work back to the tick when the thread ends, also by a panic.
struct ThreadEnd<'a>(&'a Shared);

impl Drop for ThreadEnd<'_> {
    fn drop(&mut self) {
        self.0.lock().has_thread = false;
    }
}

fn run_thread(shared: &Shared, level: &Weak<Level>) {
    let _end = ThreadEnd(shared);
    loop {
        let mut pending = shared.lock();
        if pending.blocks.is_empty() {
            pending = shared
                .added
                .wait_timeout(pending, IDLE_CHECK)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        let Some(level) = level.upgrade() else {
            return;
        };
        let ending = level.cancel_token.is_cancelled();
        if pending.blocks.is_empty() {
            if ending {
                // Still locked: a change after this finds no thread and is lit at once.
                pending.has_thread = false;
                return;
            }
            continue;
        }
        let blocks = pending.blocks.drain().collect();
        drop(pending);
        level.light_engine.light(&level, blocks);
        drop(level);
        if !ending {
            std::thread::sleep(BATCH_PAUSE);
        }
    }
}

/// How much light a block takes from light that enters it.
fn opacity(state: &BlockState) -> u8 {
    if state.can_occlude() {
        state.opacity.max(1)
    } else {
        state.opacity
    }
}

/// The light a block with `opacity` gets from a neighbour with `light`, when `dir` leads from the
/// neighbour to it. `SKY`: full sky light goes down without loss.
const fn passed_on<const SKY: bool>(light: u8, opacity: u8, dir: BlockDirection) -> u8 {
    if SKY && light == 15 && opacity == 0 && matches!(dir, BlockDirection::Down) {
        return 15;
    }
    light.saturating_sub(if opacity == 0 { 1 } else { opacity })
}

/// The chunks a batch touches, each looked up once.
struct LightPass<'a> {
    level: &'a Level,
    min_y: i32,
    max_y: i32,
    chunks: Vec<Option<(Vector2<i32>, Option<SyncChunk>)>>,
}

/// Chunks kept at hand, as a square of 8 by 8 that repeats.
const CHUNK_SLOTS: i32 = 8;

impl<'a> LightPass<'a> {
    fn new(level: &'a Level, min_y: i32, max_y: i32) -> Self {
        Self {
            level,
            min_y,
            max_y,
            chunks: vec![None; (CHUNK_SLOTS * CHUNK_SLOTS) as usize],
        }
    }

    fn chunk(&mut self, pos: &BlockPos) -> Option<&ChunkData> {
        let at = Vector2::new(pos.0.x >> 4, pos.0.z >> 4);
        let slot = at.x.rem_euclid(CHUNK_SLOTS) * CHUNK_SLOTS + at.y.rem_euclid(CHUNK_SLOTS);
        let slot = &mut self.chunks[slot as usize];
        if slot.as_ref().is_none_or(|(found, _)| *found != at) {
            *slot = Some((at, self.level.read_chunk_sync(&at, Clone::clone)));
        }
        slot.as_ref()?.1.as_deref()
    }

    const fn in_height(&self, pos: &BlockPos) -> bool {
        pos.0.y >= self.min_y && pos.0.y < self.max_y
    }

    /// The light at `pos`, `None` where none can be stored.
    fn get<const SKY: bool>(&mut self, pos: &BlockPos) -> Option<u8> {
        let chunk = self.chunk(pos)?;
        let y = (pos.0.y - chunk.section.min_y) as usize;
        let light = chunk
            .light_engine
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let sections = if SKY {
            &light.sky_light
        } else {
            &light.block_light
        };
        let section = sections.get(y / BlockPalette::SIZE)?;
        Some(section.get(
            (pos.0.x & 15) as usize,
            y % BlockPalette::SIZE,
            (pos.0.z & 15) as usize,
        ))
    }

    fn set<const SKY: bool>(&mut self, pos: &BlockPos, value: u8) {
        let Some(chunk) = self.chunk(pos) else {
            return;
        };
        let y = (pos.0.y - chunk.section.min_y) as usize;
        {
            let mut light = chunk
                .light_engine
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let sections = if SKY {
                &mut light.sky_light
            } else {
                &mut light.block_light
            };
            let Some(section) = sections.get_mut(y / BlockPalette::SIZE) else {
                return;
            };
            section.set(
                (pos.0.x & 15) as usize,
                y % BlockPalette::SIZE,
                (pos.0.z & 15) as usize,
                value,
            );
        }
        // Mark chunk as dirty so lighting changes are saved to disk
        if !chunk.is_dirty() {
            chunk.mark_dirty(true);
        }
    }

    fn state(&mut self, pos: &BlockPos) -> &'static BlockState {
        self.chunk(pos)
            .and_then(|chunk| {
                chunk.section.get_block_absolute_y(
                    (pos.0.x & 15) as usize,
                    pos.0.y,
                    (pos.0.z & 15) as usize,
                )
            })
            .unwrap_or(Block::VOID_AIR.default_state.id)
            .to_state()
    }

    /// The light `pos` has by itself and from its neighbours as they are now.
    fn light_from_neighbors<const SKY: bool>(&mut self, pos: &BlockPos) -> u8 {
        let state = self.state(pos);
        let opacity = opacity(state);
        let mut best = if SKY {
            if state.is_solid_render() {
                return 0;
            }
            // The sky starts above the highest block.
            if pos.0.y == self.max_y - 1 {
                passed_on::<SKY>(15, opacity, BlockDirection::Down)
            } else {
                0
            }
        } else {
            state.luminance
        };
        for dir in BlockDirection::all() {
            // Nothing a neighbour can have gives more.
            if best >= 15 || opacity >= 15 {
                break;
            }
            let neighbor = pos.offset(dir.to_offset());
            if self.in_height(&neighbor)
                && let Some(light) = self.get::<SKY>(&neighbor)
            {
                best = best.max(passed_on::<SKY>(light, opacity, dir.opposite()));
            }
        }
        best
    }

    /// Lights `blocks` anew. First everything that may have had its light from one of them goes
    /// dark, then the dark blocks take the light around them, then that light spreads.
    fn update<const SKY: bool>(&mut self, blocks: &[BlockPos]) {
        let mut darker: Vec<(BlockPos, u8)> = Vec::new();
        let mut brighter: Vec<(BlockPos, u8)> = Vec::new();

        for pos in blocks {
            let Some(old) = self.get::<SKY>(pos) else {
                continue;
            };
            let new = self.light_from_neighbors::<SKY>(pos);
            if new != old {
                self.set::<SKY>(pos, new);
            }
            if new < old {
                darker.push((*pos, old));
            } else if new > 0 {
                brighter.push((*pos, new));
            }
        }

        let mut next = 0;
        while let Some(&(pos, removed)) = darker.get(next) {
            next += 1;
            for dir in BlockDirection::all() {
                let neighbor = pos.offset(dir.to_offset());
                if !self.in_height(&neighbor) {
                    continue;
                }
                let light = self.get::<SKY>(&neighbor).unwrap_or(0);
                if light > 0
                    && (light < removed || SKY && light == 15 && dir == BlockDirection::Down)
                {
                    self.set::<SKY>(&neighbor, 0);
                    darker.push((neighbor, light));
                }
            }
        }

        for (pos, _) in darker {
            let old = self.get::<SKY>(&pos).unwrap_or(0);
            let new = self.light_from_neighbors::<SKY>(&pos);
            if new > old {
                self.set::<SKY>(&pos, new);
            }
            if new.max(old) > 0 {
                brighter.push((pos, new.max(old)));
            }
        }

        let mut next = 0;
        while let Some(&(pos, light)) = brighter.get(next) {
            next += 1;
            // Went dark or got brighter since: not its light, or a later entry spreads it.
            if self.get::<SKY>(&pos) != Some(light) {
                continue;
            }
            for dir in BlockDirection::all() {
                let neighbor = pos.offset(dir.to_offset());
                if !self.in_height(&neighbor) {
                    continue;
                }
                let Some(old) = self.get::<SKY>(&neighbor) else {
                    continue;
                };
                // Saves the block lookup where no light can be added.
                if old >= light && light < 15 || old == 15 {
                    continue;
                }
                let state = self.state(&neighbor);
                if SKY && state.is_solid_render() {
                    continue;
                }
                let new = passed_on::<SKY>(light, opacity(state), dir);
                if new > old {
                    self.set::<SKY>(&neighbor, new);
                    brighter.push((neighbor, new));
                }
            }
        }
    }
}

impl DynamicLightEngine {
    pub fn get_block_light_level_sync(&self, level: &Level, position: &BlockPos) -> Option<u8> {
        let (chunk_pos, relative) = position.chunk_and_chunk_relative_position();

        level.read_chunk_sync(&chunk_pos, |chunk| {
            let section_idx = (relative.y - chunk.section.min_y) as usize / 16;
            let light_engine = chunk.light_engine.lock().ok()?;

            light_engine
                .block_light
                .get(section_idx)?
                .get(
                    relative.x as usize,
                    (relative.y - chunk.section.min_y) as usize % 16,
                    relative.z as usize,
                )
                .into()
        })?
    }

    pub fn get_sky_light_level_sync(&self, level: &Level, position: &BlockPos) -> u8 {
        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        level
            .read_chunk_sync(&chunk_coordinate, |chunk| {
                let section_index =
                    (relative.y - chunk.section.min_y) as usize / BlockPalette::SIZE;

                let light_engine = chunk
                    .light_engine
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // Bounds check for section index (lock the light engine)
                if section_index >= light_engine.sky_light.len() {
                    return 15;
                }

                light_engine.sky_light[section_index].get(
                    relative.x as usize,
                    (relative.y - chunk.section.min_y) as usize % BlockPalette::SIZE,
                    relative.z as usize,
                )
            })
            .unwrap_or(0)
    }

    pub fn get_block_light_level(&self, level: &Arc<Level>, position: &BlockPos) -> Option<u8> {
        let (chunk_pos, relative) = position.chunk_and_chunk_relative_position();

        level
            .read_chunk_sync(&chunk_pos, |chunk| {
                let section_idx = (relative.y - chunk.section.min_y) as usize / 16;
                chunk
                    .light_engine
                    .lock()
                    .ok()?
                    .block_light
                    .get(section_idx)
                    .map(|section| {
                        section.get(
                            relative.x as usize,
                            (relative.y - chunk.section.min_y) as usize % 16,
                            relative.z as usize,
                        )
                    })
            })
            .flatten()
    }

    pub fn set_block_light_level(
        &self,
        level: &Arc<Level>,
        position: &BlockPos,
        light_level: u8,
    ) -> Result<(), String> {
        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        level.read_chunk_sync(&chunk_coordinate, |chunk| {
            let section_index = (relative.y - chunk.section.min_y) as usize / BlockPalette::SIZE;
            {
                let mut light_engine = chunk
                    .light_engine
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if section_index >= light_engine.block_light.len() {
                    return Err("Invalid section index".to_string());
                }
                let relative_y = (relative.y - chunk.section.min_y) as usize % BlockPalette::SIZE;
                light_engine.block_light[section_index].set(
                    relative.x as usize,
                    relative_y,
                    relative.z as usize,
                    light_level,
                );
            };
            // Mark chunk as dirty so lighting changes are saved to disk
            if !chunk.is_dirty() {
                chunk.mark_dirty(true);
            }
            Ok(())
        });
        Ok(())
    }

    pub fn get_sky_light_level(&self, level: &Arc<Level>, position: &BlockPos) -> u8 {
        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        level
            .read_chunk_sync(&chunk_coordinate, |chunk| {
                let section_index =
                    (relative.y - chunk.section.min_y) as usize / BlockPalette::SIZE;

                let light_engine = chunk
                    .light_engine
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // Bounds check for section index (lock the light engine)
                if section_index >= light_engine.sky_light.len() {
                    return 15;
                }

                light_engine.sky_light[section_index].get(
                    relative.x as usize,
                    (relative.y - chunk.section.min_y) as usize % BlockPalette::SIZE,
                    relative.z as usize,
                )
            })
            .unwrap_or(0)
    }

    pub fn set_sky_light_level(
        &self,
        level: &Arc<Level>,
        position: &BlockPos,
        light_level: u8,
    ) -> Result<(), String> {
        let (chunk_coordinate, relative) = position.chunk_and_chunk_relative_position();
        level.read_chunk_sync(&chunk_coordinate, |chunk| {
            let section_index = (relative.y - chunk.section.min_y) as usize / BlockPalette::SIZE;
            {
                let mut light_engine = chunk
                    .light_engine
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if section_index >= light_engine.sky_light.len() {
                    return Err("Invalid section index".to_string());
                }
                let relative_y = (relative.y - chunk.section.min_y) as usize % BlockPalette::SIZE;
                light_engine.sky_light[section_index].set(
                    relative.x as usize,
                    relative_y,
                    relative.z as usize,
                    light_level,
                );
            };
            // Mark chunk as dirty so lighting changes are saved to disk
            if !chunk.is_dirty() {
                chunk.mark_dirty(true);
            }
            Ok(())
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::format::LightContainer;
    use pumpkin_config::world::LevelConfig;
    use pumpkin_data::dimension::Dimension;
    use std::collections::VecDeque;

    const CHUNKS: std::ops::Range<i32> = -1..2;
    const SIDE: i32 = 48;
    const MIN_Y: i32 = -64;
    const HEIGHT: i32 = 384;

    /// Three by three chunks of air in full sky light.
    fn air_level(folder: &tempfile::TempDir) -> Arc<Level> {
        let level = Level::from_root_folder(
            &LevelConfig::default(),
            folder.path().to_path_buf(),
            0,
            Dimension::OVERWORLD,
        );
        for x in CHUNKS {
            for z in CHUNKS {
                let chunk = ChunkData::empty_sync(x, z);
                {
                    let mut light = chunk.light_engine.lock().unwrap();
                    light.sky_light = vec![LightContainer::new_empty(15); 24].into();
                    light.block_light = vec![LightContainer::new_empty(0); 24].into();
                }
                level.loaded_chunks.insert(Vector2::new(x, z), chunk);
            }
        }
        level
    }

    fn put(level: &Level, pos: BlockPos, block: &Block) {
        let chunk = level
            .read_chunk_sync(&pos.chunk_position(), Clone::clone)
            .unwrap();
        chunk.set_block_absolute_y(
            (pos.0.x & 15) as usize,
            pos.0.y,
            (pos.0.z & 15) as usize,
            block.default_state.id,
        );
    }

    /// The light of the whole area from nothing but its blocks.
    fn lit_anew<const SKY: bool>(pass: &mut LightPass<'_>) -> Vec<u8> {
        let index = |pos: &BlockPos| {
            let (x, z) = (pos.0.x + 16, pos.0.z + 16);
            ((0..SIDE).contains(&x) && (0..SIDE).contains(&z) && pass_height(pos))
                .then(|| (((pos.0.y - MIN_Y) * SIDE + z) * SIDE + x) as usize)
        };
        let mut light = vec![0; (SIDE * SIDE * HEIGHT) as usize];
        let mut queue = VecDeque::new();
        for y in MIN_Y..MIN_Y + HEIGHT {
            for z in -16..32 {
                for x in -16..32 {
                    let pos = BlockPos::new(x, y, z);
                    let state = pass.state(&pos);
                    let own = if !SKY {
                        state.luminance
                    } else if y == MIN_Y + HEIGHT - 1 && !state.is_solid_render() {
                        passed_on::<true>(15, opacity(state), BlockDirection::Down)
                    } else {
                        0
                    };
                    if own > 0 {
                        light[index(&pos).unwrap()] = own;
                        queue.push_back(pos);
                    }
                }
            }
        }
        while let Some(pos) = queue.pop_front() {
            let from = light[index(&pos).unwrap()];
            for dir in BlockDirection::all() {
                let to = pos.offset(dir.to_offset());
                let Some(at) = index(&to) else { continue };
                let state = pass.state(&to);
                let new = passed_on::<SKY>(from, opacity(state), dir);
                if new > light[at] && !(SKY && state.is_solid_render()) {
                    light[at] = new;
                    queue.push_back(to);
                }
            }
        }
        light
    }

    const fn pass_height(pos: &BlockPos) -> bool {
        pos.0.y >= MIN_Y && pos.0.y < MIN_Y + HEIGHT
    }

    fn assert_as_lit_anew<const SKY: bool>(level: &Level, what: &str) {
        let mut pass = LightPass::new(level, MIN_Y, MIN_Y + HEIGHT);
        let expected = lit_anew::<SKY>(&mut pass);
        let mut wrong = 0;
        for (index, expected) in expected.into_iter().enumerate() {
            let index = index as i32;
            let pos = BlockPos::new(
                index % SIDE - 16,
                index / (SIDE * SIDE) + MIN_Y,
                index / SIDE % SIDE - 16,
            );
            let found = pass.get::<SKY>(&pos).unwrap();
            if found != expected {
                wrong += 1;
                if wrong < 6 {
                    eprintln!("{what}: {pos:?} has {found}, not {expected}");
                }
            }
        }
        assert_eq!(wrong, 0, "{what}, sky {SKY}");
    }

    /// A pile of changes lit in batches of any size ends as if the area was lit anew.
    #[tokio::test]
    async fn batches_end_with_the_light_of_a_new_area() {
        let folder = tempfile::tempdir().unwrap();
        let level = air_level(&folder);
        let palette = [
            &Block::STONE,
            &Block::STONE,
            &Block::AIR,
            &Block::AIR,
            &Block::GLOWSTONE,
            &Block::WATER,
            &Block::OAK_LEAVES,
            &Block::GLASS,
            &Block::TORCH,
        ];
        let mut seed = 7u32;
        let mut roll = |below: i32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as i32 % below
        };
        for batch in [1, 400, 3000, 60] {
            for _ in 0..3 {
                let mut blocks = FxHashSet::default();
                for _ in 0..batch {
                    let pos = BlockPos::new(roll(20) - 2, 305 + roll(15), roll(20) - 2);
                    put(&level, pos, palette[roll(9) as usize]);
                    blocks.insert(pos);
                }
                level
                    .light_engine
                    .light(&level, blocks.into_iter().collect());
            }
            assert_as_lit_anew::<false>(&level, &format!("batches of {batch}"));
            assert_as_lit_anew::<true>(&level, &format!("batches of {batch}"));
        }
        level.shutdown().await;
    }

    /// The thread takes the changes, and ends with everything lit when the level shuts down.
    #[tokio::test]
    async fn the_thread_lights_what_is_left_at_shutdown() {
        let folder = tempfile::tempdir().unwrap();
        let level = air_level(&folder);
        let chunk = level
            .read_chunk_sync(&Vector2::new(0, 0), Clone::clone)
            .unwrap();
        level.light_engine.start_thread(&level);
        for x in 0..16 {
            let pos = BlockPos::new(x, 100, 3);
            put(&level, pos, &Block::GLOWSTONE);
            level.light_engine.update_lighting_at(&level, pos);
        }
        level.shutdown().await;
        let light = chunk.light_engine.lock().unwrap();
        for x in 0..16 {
            assert_eq!(light.block_light[(100 + 64) / 16].get(x, 4, 3), 15);
            assert_eq!(light.block_light[(100 + 64) / 16].get(x, 4, 5), 13);
            assert_eq!(light.sky_light[(100 + 64) / 16].get(x, 3, 3), 14);
        }
    }
}
