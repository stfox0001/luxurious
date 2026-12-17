//! The data Bukkit plugins keep in block entities, chunks and worlds, in the form of Paper.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use dashmap::DashMap;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::{position::BlockPos, vector2::Vector2};
use pumpkin_world::chunk::io::Dirtiable;
use pumpkin_world::level::Level;
use pumpkin_world::world_info::MAXIMUM_SUPPORTED_WORLD_DATA_VERSION;
use pumpkin_world::world_info::data_files::{load_saved_data, update_saved_data};
use tracing::error;
use uuid::Uuid;

use super::World;

const BLOCK_ENTITY_TAG: &str = "PublicBukkitValues";
const CHUNK_TAG: &str = "ChunkBukkitValues";
const ENTITY_TAG: &str = "BukkitValues";

pub(super) struct PluginData {
    block_entities: DashMap<BlockPos, NbtCompound>,
    world: Mutex<NbtCompound>,
    is_world_changed: AtomicBool,
    /// `false` if the file could not be read, so that it is not replaced.
    can_save_world: bool,
}

fn world_file(level: &Level) -> PathBuf {
    let data_dir = level.level_folder.dim_folder.join("data");
    data_dir.join("paper").join("persistent_data_container.dat")
}

/// Finds an entity in saved data, where passengers are part of their vehicle.
fn find_record(record: &mut NbtCompound, uuid: Uuid) -> Option<&mut NbtCompound> {
    if record.get_uuid("UUID") == Some(uuid) {
        return Some(record);
    }
    let Some(NbtTag::List(passengers)) = record.child_tags.get_mut("Passengers") else {
        return None;
    };
    passengers.iter_mut().find_map(|passenger| match passenger {
        NbtTag::Compound(passenger) => find_record(passenger, uuid),
        _ => None,
    })
}

impl PluginData {
    pub(super) fn load(level: &Level) -> Self {
        let world = load_saved_data(&world_file(level));
        if let Err(error) = &world {
            error!("Failed to load what plugins saved in the world: {error}");
        }
        Self {
            block_entities: DashMap::new(),
            is_world_changed: AtomicBool::new(false),
            can_save_world: world.is_ok(),
            world: Mutex::new(world.unwrap_or_default()),
        }
    }
}

impl World {
    /// Takes over the data of plugins from the NBT of a block entity, as if it was loaded from it.
    pub fn read_block_entity_plugin_data(&self, pos: BlockPos, nbt: &NbtCompound) {
        match nbt.get_compound(BLOCK_ENTITY_TAG) {
            Some(values) if !values.is_empty() => {
                self.plugin_data.block_entities.insert(pos, values.clone());
            }
            _ => self.remove_block_entity_plugin_data(&pos),
        }
    }

    pub fn write_block_entity_plugin_data(&self, pos: &BlockPos, nbt: &mut NbtCompound) {
        if let Some(values) = self.plugin_data.block_entities.get(pos) {
            nbt.put_compound(BLOCK_ENTITY_TAG, values.clone());
        }
    }

    pub(super) fn remove_block_entity_plugin_data(&self, pos: &BlockPos) {
        self.plugin_data.block_entities.remove(pos);
    }

    /// The data of plugins in a chunk, or `None` if the chunk is not loaded.
    #[must_use]
    pub fn chunk_plugin_data(&self, pos: &Vector2<i32>) -> Option<NbtCompound> {
        self.level.read_chunk_sync(pos, |chunk| {
            chunk
                .preserved_tags
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_compound(CHUNK_TAG)
                .cloned()
                .unwrap_or_default()
        })
    }

    /// Returns whether the chunk is loaded, so that `change` ran.
    pub fn change_chunk_plugin_data(
        &self,
        pos: &Vector2<i32>,
        change: impl Fn(&mut NbtCompound),
    ) -> bool {
        self.level
            .read_chunk_sync(pos, |chunk| {
                let mut tags = chunk
                    .preserved_tags
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let mut values = tags.get_compound(CHUNK_TAG).cloned().unwrap_or_default();
                change(&mut values);
                if values.is_empty() {
                    tags.child_tags.remove(CHUNK_TAG);
                } else {
                    tags.put_compound(CHUNK_TAG, values);
                }
                drop(tags);
                chunk.mark_dirty(true);
            })
            .is_some()
    }

    /// Changes the data of plugins in an entity that a chunk saved when it was unloaded.
    pub async fn change_unloaded_entity_plugin_data(
        &self,
        chunk_pos: Vector2<i32>,
        uuid: Uuid,
        change: impl FnOnce(&mut NbtCompound),
    ) -> bool {
        let chunk = self.level.get_entity_chunk(chunk_pos).await;
        let changed = {
            let mut records = chunk.data.lock().unwrap_or_else(PoisonError::into_inner);
            let record = records
                .iter_mut()
                .find_map(|record| find_record(record, uuid));
            match record {
                Some(record) if !chunk.live.load(Ordering::Acquire) => {
                    let mut values = record.get_compound(ENTITY_TAG).cloned().unwrap_or_default();
                    change(&mut values);
                    record.put_compound(ENTITY_TAG, values);
                    chunk.mark_dirty(true);
                    true
                }
                _ => false,
            }
        };
        self.level.clean_entity_chunk(&chunk_pos);
        changed
    }

    #[must_use]
    pub fn world_plugin_data(&self) -> NbtCompound {
        self.plugin_data
            .world
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn change_world_plugin_data(&self, change: impl FnOnce(&mut NbtCompound)) {
        let mut values = self
            .plugin_data
            .world
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        change(&mut values);
        self.plugin_data
            .is_world_changed
            .store(true, Ordering::Release);
    }

    pub(crate) async fn save_world_plugin_data(&self) {
        let data = &self.plugin_data;
        if !data.can_save_world || !data.is_world_changed.swap(false, Ordering::AcqRel) {
            return;
        }
        let values = self.world_plugin_data();
        let path = world_file(&self.level);
        let save = move || {
            update_saved_data(&path, MAXIMUM_SUPPORTED_WORLD_DATA_VERSION, |data| {
                *data = values;
            })
        };
        let error = match tokio::task::spawn_blocking(save).await {
            Ok(Ok(())) => return,
            Ok(Err(error)) => error.to_string(),
            Err(error) => error.to_string(),
        };
        data.is_world_changed.store(true, Ordering::Release);
        error!("Failed to save what plugins saved in the world: {error}");
    }
}
