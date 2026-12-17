use rustc_hash::FxHashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

use pumpkin_config::chunk::AnvilChunkConfig;
use pumpkin_data::poi_type::PoiType;
use pumpkin_data::tag::{PointOfInterestType, Taggable};
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::{vector2::Vector2, vector3::Vector3};
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};

use crate::chunk::format::anvil::{AnvilRegion, CHUNK_COUNT, WORLD_DATA_VERSION};
use crate::chunk::io::{RegionFile, region_chunk_index, region_of};

mod record;
mod section_pos;

pub use record::{Occupancy, PoiRecord};
pub use section_pos::SectionPos;

/// POI type identifier for nether portals
pub const POI_TYPE_NETHER_PORTAL: &str = "minecraft:nether_portal";

/// A single Point of Interest entry (serializable)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoiEntry {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    #[serde(rename = "type")]
    pub poi_type: String,
    pub free_tickets: i32,
}

impl PoiEntry {
    #[must_use]
    pub fn new_portal(pos: BlockPos) -> Self {
        Self {
            x: pos.0.x,
            y: pos.0.y,
            z: pos.0.z,
            poi_type: POI_TYPE_NETHER_PORTAL.to_string(),
            free_tickets: 0,
        }
    }

    #[must_use]
    pub const fn pos(&self) -> BlockPos {
        BlockPos(Vector3::new(self.x, self.y, self.z))
    }
}

/// POI data for a single region (32x32 chunks) using MCA format
#[derive(Debug, Default)]
pub struct PoiRegion {
    /// Entries indexed by section, then by block position
    sections: FxHashMap<SectionPos, FxHashMap<(i32, i32, i32), PoiEntry>>,
    /// Track which chunks are dirty
    dirty_chunks: rustc_hash::FxHashSet<(i32, i32)>,
    dirty: bool,
}

impl PoiRegion {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    const fn pos_key(pos: &BlockPos) -> (i32, i32, i32) {
        (pos.0.x, pos.0.y, pos.0.z)
    }

    fn mark_dirty(&mut self, chunk_x: i32, chunk_z: i32) {
        self.dirty_chunks.insert((chunk_x, chunk_z));
        self.dirty = true;
    }

    fn section_entries(
        &self,
        section: SectionPos,
    ) -> Option<&FxHashMap<(i32, i32, i32), PoiEntry>> {
        self.sections.get(&section)
    }

    fn entry_at(&self, pos: &BlockPos) -> Option<&PoiEntry> {
        self.section_entries(SectionPos::of(pos))?
            .get(&Self::pos_key(pos))
    }

    fn entry_at_mut(&mut self, pos: &BlockPos) -> Option<&mut PoiEntry> {
        let section = SectionPos::of(pos);
        let key = Self::pos_key(pos);
        if !self.sections.get(&section)?.contains_key(&key) {
            return None;
        }
        self.mark_dirty(pos.0.x >> 4, pos.0.z >> 4);
        self.sections.get_mut(&section)?.get_mut(&key)
    }

    pub fn add(&mut self, entry: PoiEntry) {
        self.mark_dirty(entry.x >> 4, entry.z >> 4);
        let section = SectionPos::of(&entry.pos());
        let key = (entry.x, entry.y, entry.z);
        self.sections.entry(section).or_default().insert(key, entry);
    }

    pub fn remove(&mut self, pos: &BlockPos) -> bool {
        let section = SectionPos::of(pos);
        let key = Self::pos_key(pos);
        let removed = self
            .sections
            .get_mut(&section)
            .and_then(|entries| entries.remove(&key))
            .is_some();
        if removed {
            self.mark_dirty(pos.0.x >> 4, pos.0.z >> 4);
        }
        removed
    }

    #[must_use]
    pub fn get_all(&self) -> Vec<&PoiEntry> {
        self.sections
            .values()
            .flat_map(|entries| entries.values())
            .collect()
    }

    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_clean(&mut self) {
        self.dirty = false;
        self.dirty_chunks.clear();
    }

    fn chunk_to_nbt(&self, chunk: Vector2<i32>) -> Option<NbtCompound> {
        let mut sections = NbtCompound::new();
        for (section, entries) in &self.sections {
            if section.x != chunk.x || section.z != chunk.y || entries.is_empty() {
                continue;
            }
            let records = entries
                .values()
                .map(|entry| {
                    let mut record = NbtCompound::new();
                    record.put("pos", NbtTag::IntArray(vec![entry.x, entry.y, entry.z]));
                    record.put_string("type", entry.poi_type.clone());
                    record.put_int("free_tickets", entry.free_tickets);
                    NbtTag::Compound(record)
                })
                .collect();
            let mut section_nbt = NbtCompound::new();
            section_nbt.put_bool("Valid", true);
            section_nbt.put_list("Records", records);
            sections.put_compound(&section.y.to_string(), section_nbt);
        }
        if sections.is_empty() {
            return None;
        }
        let mut root = NbtCompound::new();
        root.put_int("DataVersion", WORLD_DATA_VERSION);
        root.put_compound("Sections", sections);
        Some(root)
    }

    /// Reads a record. Pumpkin once wrote the position as `x`, `y` and `z`.
    fn record_from_nbt(record: &NbtCompound) -> Option<PoiEntry> {
        let [x, y, z] = match record.get_int_array("pos") {
            Some(&[x, y, z]) => [x, y, z],
            Some(_) => return None,
            None => [
                record.get_int("x")?,
                record.get_int("y")?,
                record.get_int("z")?,
            ],
        };
        Some(PoiEntry {
            x,
            y,
            z,
            poi_type: record.get_string("type")?.to_string(),
            free_tickets: record.get_int("free_tickets").unwrap_or(0),
        })
    }

    fn read_chunk(&mut self, nbt: &[u8], region: Vector2<i32>, index: usize) -> Result<(), String> {
        let mut cursor = Cursor::new(nbt);
        let mut reader = pumpkin_nbt::deserializer::NbtReadHelperJava::new(&mut cursor);
        let root = pumpkin_nbt::Nbt::read(&mut reader).map_err(|err| err.to_string())?;
        let Some(sections) = root.get_compound("Sections") else {
            return Ok(());
        };
        for section in sections.child_tags.values() {
            let Some(records) = section
                .extract_compound()
                .and_then(|section| section.get_list("Records"))
            else {
                continue;
            };
            for record in records {
                let Some(entry) = record.extract_compound().and_then(Self::record_from_nbt) else {
                    continue;
                };
                let chunk = Vector2::new(entry.x >> 4, entry.z >> 4);
                if region_of(chunk) != region || region_chunk_index(chunk) != index {
                    continue;
                }
                self.sections
                    .entry(SectionPos::of(&entry.pos()))
                    .or_default()
                    .insert((entry.x, entry.y, entry.z), entry);
            }
        }
        Ok(())
    }

    /// Writes the changed chunks into the region file at `path`.
    pub fn save(&mut self, path: &Path, region: Vector2<i32>) -> std::io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = AnvilRegion::open(path, region).map_err(std::io::Error::other)?;
        for &(x, z) in &self.dirty_chunks {
            let chunk = Vector2::new(x, z);
            let index = region_chunk_index(chunk);
            if let Some(nbt) = self.chunk_to_nbt(chunk) {
                let nbt = pumpkin_nbt::Nbt::from(nbt).write();
                let encoded = AnvilRegion::encode_chunk(nbt, &AnvilChunkConfig::default())
                    .map_err(std::io::Error::other)?;
                file.stage_chunk(index, encoded);
            } else {
                file.delete_chunk(index)?;
            }
        }
        if file.has_staged() {
            file.flush(false)?;
        }
        self.mark_clean();
        Ok(())
    }

    pub fn load(path: &Path, region: Vector2<i32>) -> std::io::Result<Self> {
        let mut this = Self::new();
        if !path.exists() {
            return Ok(this);
        }
        let file = AnvilRegion::open(path, region).map_err(std::io::Error::other)?;
        for index in 0..CHUNK_COUNT {
            let result = file
                .read_chunk(index)
                .and_then(|raw| raw.map(AnvilRegion::decode_chunk).transpose())
                .map_err(|err| err.to_string())
                .and_then(|nbt| nbt.map_or(Ok(()), |nbt| this.read_chunk(&nbt, region, index)));
            if let Err(err) = result {
                warn!(
                    "Failed to read POI chunk {index} of {}: {err}",
                    path.display()
                );
            }
        }
        Ok(this)
    }
}

fn poi_type_string(poi_type: PoiType) -> String {
    format!("minecraft:{}", poi_type.name())
}

fn typed_record(entry: &PoiEntry) -> Option<PoiRecord> {
    Some(PoiRecord {
        pos: entry.pos(),
        poi_type: PoiType::from_name(&entry.poi_type)?,
        free_tickets: entry.free_tickets,
    })
}

fn distance_sq(center: BlockPos, pos: BlockPos) -> i64 {
    let dx = i64::from(pos.0.x) - i64::from(center.0.x);
    let dy = i64::from(pos.0.y) - i64::from(center.0.y);
    let dz = i64::from(pos.0.z) - i64::from(center.0.z);
    dx * dx + dy * dy + dz * dz
}

fn sort_records(records: &mut [PoiRecord], center: BlockPos) {
    records.sort_unstable_by_key(|record| {
        (
            distance_sq(center, record.pos),
            record.pos.0.x,
            record.pos.0.y,
            record.pos.0.z,
        )
    });
}

fn sections_at_distance(section: SectionPos, distance: i32) -> Vec<SectionPos> {
    if distance == 0 {
        return vec![section];
    }

    let mut result = Vec::new();
    for dx in -distance..=distance {
        let dx_abs = dx.abs();
        for dy in -distance..=distance {
            let remaining = distance - dx_abs - dy.abs();
            if remaining < 0 {
                continue;
            }
            if remaining == 0 {
                result.push(SectionPos::new(section.x + dx, section.y + dy, section.z));
            } else {
                result.push(SectionPos::new(
                    section.x + dx,
                    section.y + dy,
                    section.z + remaining,
                ));
                result.push(SectionPos::new(
                    section.x + dx,
                    section.y + dy,
                    section.z - remaining,
                ));
            }
        }
    }
    result
}

/// Region-based POI storage using MCA format
pub struct PoiStorage {
    /// Path to the poi folder
    folder: PathBuf,
    /// Loaded regions, keyed by (`region_x`, `region_z`)
    regions: FxHashMap<(i32, i32), PoiRegion>,
    /// Memoised [`Self::sections_to_village`] (Lithium-style, like vanilla's cached
    /// `PoiManager.DistanceTracker`). Cleared by every change of a record or its tickets; a
    /// region load only adds records no cached answer has looked at, since every answer loads
    /// the regions it reads. Loaded regions are never dropped, and the storage (with this
    /// cache) is per world under the world's POI lock, so game region merges and splits do not
    /// touch it.
    ///
    /// INVARIANT: every method that changes a [`PoiRegion`] record or its tickets must call
    /// `self.village_distance.clear()` first (today: `add_with_free_tickets`, `remove`,
    /// `add_poi`, `release`, `acquire_ticket`, `refresh_section`; `add`, `add_portal` and
    /// `take` go through them). Debug builds check every cache hit against the search.
    village_distance: FxHashMap<SectionPos, i32>,
}

impl PoiStorage {
    #[must_use]
    pub fn new(poi_folder: PathBuf) -> Self {
        Self {
            folder: poi_folder,
            regions: FxHashMap::default(),
            village_distance: FxHashMap::default(),
        }
    }

    const fn region_coords(pos: &BlockPos) -> (i32, i32) {
        let chunk_x = pos.0.x >> 4;
        let chunk_z = pos.0.z >> 4;
        (chunk_x >> 5, chunk_z >> 5)
    }

    fn region_path(folder: &Path, rx: i32, rz: i32) -> PathBuf {
        folder.join(format!("r.{rx}.{rz}.mca"))
    }

    fn get_or_load_region(&mut self, rx: i32, rz: i32) -> &mut PoiRegion {
        // The path is only built for a load: no allocation on the hot read path.
        let folder = &self.folder;
        self.regions.entry((rx, rz)).or_insert_with(|| {
            let path = Self::region_path(folder, rx, rz);
            PoiRegion::load(&path, Vector2::new(rx, rz)).unwrap_or_else(|e| {
                if path.exists() {
                    warn!("Failed to load POI region {}: {}", path.display(), e);
                }
                PoiRegion::new()
            })
        })
    }

    fn records_in_square(
        &mut self,
        predicate: &dyn Fn(PoiType) -> bool,
        center: BlockPos,
        radius: i32,
        occupancy: Occupancy,
    ) -> Vec<PoiRecord> {
        let min_x = center.0.x - radius;
        let max_x = center.0.x + radius;
        let min_z = center.0.z - radius;
        let max_z = center.0.z + radius;
        let min_section_x = min_x >> 4;
        let max_section_x = max_x >> 4;
        let min_section_z = min_z >> 4;
        let max_section_z = max_z >> 4;

        let mut records = Vec::new();
        for rx in (min_section_x >> 5)..=(max_section_x >> 5) {
            for rz in (min_section_z >> 5)..=(max_section_z >> 5) {
                let region = self.get_or_load_region(rx, rz);
                for (section, entries) in &region.sections {
                    if section.x < min_section_x
                        || section.x > max_section_x
                        || section.z < min_section_z
                        || section.z > max_section_z
                    {
                        continue;
                    }
                    for entry in entries.values() {
                        if entry.x < min_x || entry.x > max_x || entry.z < min_z || entry.z > max_z
                        {
                            continue;
                        }
                        let Some(record) = typed_record(entry) else {
                            continue;
                        };
                        if predicate(record.poi_type) && occupancy.test(&record) {
                            records.push(record);
                        }
                    }
                }
            }
        }
        records
    }

    fn is_village_center(&mut self, section: SectionPos) -> bool {
        let region = self.get_or_load_region(section.x >> 5, section.z >> 5);
        region.section_entries(section).is_some_and(|entries| {
            entries.values().any(|entry| {
                typed_record(entry).is_some_and(|record| {
                    record
                        .poi_type
                        .has_tag(&PointOfInterestType::MINECRAFT_VILLAGE)
                        && record.is_occupied()
                })
            })
        })
    }

    pub fn add(&mut self, pos: BlockPos, poi_type: &str) {
        self.add_with_free_tickets(pos, poi_type, 0);
    }

    pub fn add_with_free_tickets(&mut self, pos: BlockPos, poi_type: &str, free_tickets: i32) {
        self.village_distance.clear();
        let (rx, rz) = Self::region_coords(&pos);
        let region = self.get_or_load_region(rx, rz);
        region.add(PoiEntry {
            x: pos.0.x,
            y: pos.0.y,
            z: pos.0.z,
            poi_type: poi_type.to_string(),
            free_tickets,
        });
    }

    pub fn add_portal(&mut self, pos: BlockPos) {
        self.add(pos, POI_TYPE_NETHER_PORTAL);
    }

    pub fn remove(&mut self, pos: &BlockPos) -> bool {
        self.village_distance.clear();
        let (rx, rz) = Self::region_coords(pos);
        let region = self.get_or_load_region(rx, rz);
        region.remove(pos)
    }

    pub fn add_poi(&mut self, pos: BlockPos, poi_type: PoiType) -> bool {
        self.village_distance.clear();
        let (rx, rz) = Self::region_coords(&pos);
        let region = self.get_or_load_region(rx, rz);
        if region
            .entry_at(&pos)
            .is_some_and(|entry| PoiType::from_name(&entry.poi_type) == Some(poi_type))
        {
            return false;
        }
        region.add(PoiEntry {
            x: pos.0.x,
            y: pos.0.y,
            z: pos.0.z,
            poi_type: poi_type_string(poi_type),
            free_tickets: poi_type.max_tickets(),
        });
        true
    }

    pub fn get_type(&mut self, pos: &BlockPos) -> Option<PoiType> {
        let (rx, rz) = Self::region_coords(pos);
        let region = self.get_or_load_region(rx, rz);
        let entry = region.entry_at(pos)?;
        PoiType::from_name(&entry.poi_type)
    }

    pub fn exists(&mut self, pos: &BlockPos, predicate: &dyn Fn(PoiType) -> bool) -> bool {
        self.get_type(pos).is_some_and(predicate)
    }

    pub fn get_records_in_square(
        &mut self,
        predicate: &dyn Fn(PoiType) -> bool,
        center: BlockPos,
        radius: i32,
        occupancy: Occupancy,
    ) -> Vec<PoiRecord> {
        let mut records = self.records_in_square(predicate, center, radius, occupancy);
        sort_records(&mut records, center);
        records
    }

    pub fn get_records_in_range(
        &mut self,
        predicate: &dyn Fn(PoiType) -> bool,
        center: BlockPos,
        radius: i32,
        occupancy: Occupancy,
    ) -> Vec<PoiRecord> {
        let radius_sqr = i64::from(radius) * i64::from(radius);
        let mut records = self.records_in_square(predicate, center, radius, occupancy);
        records.retain(|record| distance_sq(center, record.pos) <= radius_sqr);
        sort_records(&mut records, center);
        records
    }

    pub fn find_closest(
        &mut self,
        predicate: &dyn Fn(PoiType) -> bool,
        filter: &dyn Fn(BlockPos) -> bool,
        center: BlockPos,
        radius: i32,
        occupancy: Occupancy,
    ) -> Option<BlockPos> {
        self.get_records_in_range(predicate, center, radius, occupancy)
            .into_iter()
            .find(|record| filter(record.pos))
            .map(|record| record.pos)
    }

    pub fn find_closest_with_type(
        &mut self,
        predicate: &dyn Fn(PoiType) -> bool,
        center: BlockPos,
        radius: i32,
        occupancy: Occupancy,
    ) -> Option<(PoiType, BlockPos)> {
        self.get_records_in_range(predicate, center, radius, occupancy)
            .into_iter()
            .next()
            .map(|record| (record.poi_type, record.pos))
    }

    pub fn find_all_closest_first_with_type(
        &mut self,
        predicate: &dyn Fn(PoiType) -> bool,
        filter: &dyn Fn(BlockPos) -> bool,
        center: BlockPos,
        radius: i32,
        occupancy: Occupancy,
    ) -> Vec<(PoiType, BlockPos)> {
        self.get_records_in_range(predicate, center, radius, occupancy)
            .into_iter()
            .filter(|record| filter(record.pos))
            .map(|record| (record.poi_type, record.pos))
            .collect()
    }

    pub fn take(
        &mut self,
        predicate: &dyn Fn(PoiType) -> bool,
        filter: &dyn Fn(PoiType, BlockPos) -> bool,
        center: BlockPos,
        radius: i32,
    ) -> Option<BlockPos> {
        let record = self
            .get_records_in_range(predicate, center, radius, Occupancy::HasSpace)
            .into_iter()
            .find(|record| filter(record.poi_type, record.pos))?;
        self.acquire_ticket(&record.pos).then_some(record.pos)
    }

    pub fn get_random<R: rand::Rng + ?Sized>(
        &mut self,
        predicate: &dyn Fn(PoiType) -> bool,
        filter: &dyn Fn(BlockPos) -> bool,
        occupancy: Occupancy,
        center: BlockPos,
        radius: i32,
        rng: &mut R,
    ) -> Option<BlockPos> {
        let mut records = self.get_records_in_range(predicate, center, radius, occupancy);
        records.shuffle(rng);
        records
            .into_iter()
            .find(|record| filter(record.pos))
            .map(|record| record.pos)
    }

    pub fn release(&mut self, pos: &BlockPos) -> bool {
        self.village_distance.clear();
        let (rx, rz) = Self::region_coords(pos);
        let region = self.get_or_load_region(rx, rz);
        let Some(entry) = region.entry_at(pos) else {
            return false;
        };
        let Some(poi_type) = PoiType::from_name(&entry.poi_type) else {
            return false;
        };
        if entry.free_tickets >= poi_type.max_tickets() {
            return false;
        }
        let Some(entry) = region.entry_at_mut(pos) else {
            return false;
        };
        entry.free_tickets += 1;
        true
    }

    pub fn acquire_ticket(&mut self, pos: &BlockPos) -> bool {
        self.village_distance.clear();
        let (rx, rz) = Self::region_coords(pos);
        let region = self.get_or_load_region(rx, rz);
        let Some(entry) = region.entry_at(pos) else {
            return false;
        };
        if PoiType::from_name(&entry.poi_type).is_none() || entry.free_tickets <= 0 {
            return false;
        }
        let Some(entry) = region.entry_at_mut(pos) else {
            return false;
        };
        entry.free_tickets -= 1;
        true
    }

    pub const MAX_VILLAGE_DISTANCE: i32 = 6;

    pub fn sections_to_village(&mut self, section: SectionPos) -> i32 {
        if !pumpkin_util::lith::VILLAGE_DISTANCE_CACHE.on() {
            return self.compute_sections_to_village(section);
        }
        if let Some(&distance) = self.village_distance.get(&section) {
            // Debug builds (every test) check each hit against the search: a change path that
            // forgot to clear the cache fails here instead of giving a stale answer.
            #[cfg(debug_assertions)]
            assert_eq!(
                distance,
                self.compute_sections_to_village(section),
                "stale village distance cache at {section:?}"
            );
            return distance;
        }
        // Bounded: a far-travelling crowd of villagers must not grow it without end.
        if self.village_distance.len() >= 1 << 16 {
            self.village_distance.clear();
        }
        let distance = self.compute_sections_to_village(section);
        self.village_distance.insert(section, distance);
        distance
    }

    /// [`Self::sections_to_village`] without the cache, for identity tests.
    #[doc(hidden)]
    pub fn sections_to_village_uncached(&mut self, section: SectionPos) -> i32 {
        self.compute_sections_to_village(section)
    }

    /// Cached entries this storage holds, for tests.
    #[doc(hidden)]
    #[must_use]
    pub fn village_distance_cached(&self) -> usize {
        self.village_distance.len()
    }

    fn compute_sections_to_village(&mut self, section: SectionPos) -> i32 {
        for distance in 0..=Self::MAX_VILLAGE_DISTANCE {
            if sections_at_distance(section, distance)
                .into_iter()
                .any(|candidate| self.is_village_center(candidate))
            {
                return distance;
            }
        }
        Self::MAX_VILLAGE_DISTANCE + 1
    }

    pub fn refresh_section(&mut self, section: SectionPos, found: &[(BlockPos, PoiType)]) {
        self.village_distance.clear();
        let region = self.get_or_load_region(section.x >> 5, section.z >> 5);

        let found_positions: FxHashMap<(i32, i32, i32), PoiType> = found
            .iter()
            .map(|(pos, poi_type)| ((pos.0.x, pos.0.y, pos.0.z), *poi_type))
            .collect();

        let stale: Vec<(i32, i32, i32)> = region
            .section_entries(section)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|(key, entry)| {
                        if PoiType::from_name(&entry.poi_type).is_none()
                            || found_positions.contains_key(key)
                        {
                            None
                        } else {
                            Some(*key)
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        for key in stale {
            region.remove(&BlockPos(Vector3::new(key.0, key.1, key.2)));
        }

        for (pos, poi_type) in found {
            let unchanged = region
                .entry_at(pos)
                .is_some_and(|entry| PoiType::from_name(&entry.poi_type) == Some(*poi_type));
            if unchanged {
                continue;
            }
            region.add(PoiEntry {
                x: pos.0.x,
                y: pos.0.y,
                z: pos.0.z,
                poi_type: poi_type_string(*poi_type),
                free_tickets: poi_type.max_tickets(),
            });
        }
    }

    /// Get all POI positions within a square radius (for portal search)
    #[expect(clippy::similar_names)]
    pub fn get_in_square(
        &mut self,
        center: BlockPos,
        radius: i32,
        poi_type: Option<&str>,
    ) -> Vec<BlockPos> {
        let min_x = center.0.x - radius;
        let max_x = center.0.x + radius;
        let min_z = center.0.z - radius;
        let max_z = center.0.z + radius;

        // Calculate which regions we need to check
        let min_rx = (min_x >> 4) >> 5;
        let max_rx = (max_x >> 4) >> 5;
        let min_rz = (min_z >> 4) >> 5;
        let max_rz = (max_z >> 4) >> 5;

        let mut results = Vec::new();

        for rx in min_rx..=max_rx {
            for rz in min_rz..=max_rz {
                let region = self.get_or_load_region(rx, rz);
                for entry in region.get_all() {
                    if let Some(filter_type) = poi_type
                        && entry.poi_type != filter_type
                    {
                        continue;
                    }

                    let dx = (entry.x - center.0.x).abs();
                    let dz = (entry.z - center.0.z).abs();
                    if dx <= radius && dz <= radius {
                        results.push(entry.pos());
                    }
                }
            }
        }

        results
    }

    /// Finds the closest POI whose type matches `matches`, considering
    /// entries within `radius` blocks of `center` on the x/z axes (like
    /// vanilla's `PoiManager.findClosestWithType`: a chebyshev square gather
    /// followed by picking the smallest 3D squared distance).
    ///
    /// Returns the entry's position together with its type.
    pub fn find_closest_matching(
        &mut self,
        center: BlockPos,
        radius: i32,
        matches: impl Fn(&str) -> bool,
    ) -> Option<(BlockPos, String)> {
        self.find_closest_where(center, radius, |poi_type, _| matches(poi_type))
    }

    pub fn find_closest_where(
        &mut self,
        center: BlockPos,
        radius: i32,
        matches: impl Fn(&str, BlockPos) -> bool,
    ) -> Option<(BlockPos, String)> {
        let min_rx = ((center.0.x - radius) >> 4) >> 5;
        let max_rx = ((center.0.x + radius) >> 4) >> 5;
        let min_rz = ((center.0.z - radius) >> 4) >> 5;
        let max_rz = ((center.0.z + radius) >> 4) >> 5;

        let mut best: Option<(BlockPos, String, i64)> = None;

        for rx in min_rx..=max_rx {
            for rz in min_rz..=max_rz {
                let region = self.get_or_load_region(rx, rz);
                for entry in region.get_all() {
                    if (entry.x - center.0.x).abs() > radius
                        || (entry.z - center.0.z).abs() > radius
                        || !matches(&entry.poi_type, entry.pos())
                    {
                        continue;
                    }

                    let dx = i64::from(entry.x - center.0.x);
                    let dy = i64::from(entry.y - center.0.y);
                    let dz = i64::from(entry.z - center.0.z);
                    let distance_sq = dx * dx + dy * dy + dz * dz;

                    if best.as_ref().is_none_or(|(_, _, d)| distance_sq < *d) {
                        best = Some((entry.pos(), entry.poi_type.clone(), distance_sq));
                    }
                }
            }
        }

        best.map(|(pos, poi_type, _)| (pos, poi_type))
    }

    pub fn save_all(&mut self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.folder)?;

        let mut saved = 0;
        for ((rx, rz), region) in &mut self.regions {
            if region.is_dirty() {
                let path = self.folder.join(format!("r.{rx}.{rz}.mca"));
                region.save(&path, Vector2::new(*rx, *rz))?;
                saved += 1;
            }
        }

        if saved > 0 {
            info!("Saved {saved} POI region(s)");
        }
        Ok(())
    }

    /// Get count of loaded regions
    #[must_use]
    pub fn loaded_region_count(&self) -> usize {
        self.regions.len()
    }

    /// Get total POI count across all loaded regions
    #[must_use]
    pub fn total_poi_count(&self) -> usize {
        self.regions.values().map(|r| r.get_all().len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poi_entry() {
        let entry = PoiEntry::new_portal(BlockPos(Vector3::new(100, 64, 200)));
        assert_eq!(entry.x, 100);
        assert_eq!(entry.y, 64);
        assert_eq!(entry.z, 200);
        assert_eq!(entry.poi_type, POI_TYPE_NETHER_PORTAL);
    }

    #[test]
    fn poi_region() {
        let mut region = PoiRegion::new();
        region.add(PoiEntry::new_portal(BlockPos(Vector3::new(100, 64, 200))));
        region.add(PoiEntry::new_portal(BlockPos(Vector3::new(101, 64, 200))));

        assert_eq!(region.get_all().len(), 2);
        assert!(region.is_dirty());

        region.remove(&BlockPos(Vector3::new(100, 64, 200)));
        assert_eq!(region.get_all().len(), 1);
    }

    #[test]
    fn poi_find_closest_matching() {
        let mut storage = PoiStorage::new(std::env::temp_dir().join("pumpkin_poi_closest_test"));

        storage.add_portal(BlockPos(Vector3::new(100, 64, 100)));
        storage.add_portal(BlockPos(Vector3::new(120, 64, 100)));
        storage.add(BlockPos(Vector3::new(101, 64, 100)), "minecraft:home");

        let center = BlockPos(Vector3::new(105, 64, 100));
        let (pos, poi_type) = storage
            .find_closest_matching(center, 256, |t| t == POI_TYPE_NETHER_PORTAL)
            .unwrap();
        assert_eq!(pos, BlockPos(Vector3::new(100, 64, 100)));
        assert_eq!(poi_type, POI_TYPE_NETHER_PORTAL);

        // The overall closest one ignores the type filter mismatch above.
        let (pos, poi_type) = storage
            .find_closest_matching(center, 256, |_| true)
            .unwrap();
        assert_eq!(pos, BlockPos(Vector3::new(101, 64, 100)));
        assert_eq!(poi_type, "minecraft:home");

        assert!(
            storage
                .find_closest_matching(center, 256, |t| t == "minecraft:lodestone")
                .is_none()
        );
        // Out of horizontal range.
        assert!(
            storage
                .find_closest_matching(BlockPos(Vector3::new(1000, 64, 100)), 16, |_| true)
                .is_none()
        );
    }

    #[test]
    fn poi_storage_mca() {
        let dir = std::env::temp_dir().join("pumpkin_poi_mca_test");
        let _ = std::fs::remove_dir_all(&dir);

        let mut storage = PoiStorage::new(dir.join("poi"));

        storage.add_portal(BlockPos(Vector3::new(100, 64, 100)));
        storage.add_portal(BlockPos(Vector3::new(110, 64, 100)));
        storage.add_portal(BlockPos(Vector3::new(1000, 64, 1000))); // Different region

        let results = storage.get_in_square(
            BlockPos(Vector3::new(105, 64, 100)),
            16,
            Some(POI_TYPE_NETHER_PORTAL),
        );
        assert_eq!(results.len(), 2);

        storage.save_all().unwrap();

        // Verify .mca file was created
        let mca_path = dir.join("poi").join("r.0.0.mca");
        assert!(mca_path.exists());

        // Reload and verify
        let mut storage2 = PoiStorage::new(dir.join("poi"));
        let results2 = storage2.get_in_square(
            BlockPos(Vector3::new(105, 64, 100)),
            16,
            Some(POI_TYPE_NETHER_PORTAL),
        );
        assert_eq!(results2.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn records_have_the_vanilla_layout() {
        let record = |tags: &[(&str, NbtTag)]| {
            let mut nbt = NbtCompound::new();
            nbt.put_string("type", POI_TYPE_NETHER_PORTAL.to_string());
            for (name, tag) in tags {
                nbt.put(name, tag.clone());
            }
            PoiRegion::record_from_nbt(&nbt).map(|entry| (entry.x, entry.y, entry.z))
        };
        let pos = NbtTag::IntArray(vec![-3, 70, 5]);
        assert_eq!(record(&[("pos", pos.clone())]), Some((-3, 70, 5)));
        let old = [("x", -3), ("y", 70), ("z", 5)].map(|(name, value)| (name, NbtTag::Int(value)));
        assert_eq!(record(&old), Some((-3, 70, 5)));

        let mut region = PoiRegion::new();
        region.add(PoiEntry::new_portal(BlockPos::new(-3, 70, 5)));
        let nbt = region.chunk_to_nbt(Vector2::new(-1, 0)).unwrap();
        assert_eq!(nbt.get_int("DataVersion"), Some(WORLD_DATA_VERSION));
        let records = nbt
            .get_compound("Sections")
            .and_then(|sections| sections.get_compound("4"))
            .and_then(|section| section.get_list("Records"))
            .unwrap();
        assert_eq!(
            records[0].extract_compound().unwrap().get("pos"),
            Some(&pos)
        );
    }

    #[test]
    fn poi_ticket_round_trip() {
        let dir = std::env::temp_dir().join("pumpkin_poi_ticket_test");
        let _ = std::fs::remove_dir_all(&dir);
        let mut storage = PoiStorage::new(dir);

        let meeting = BlockPos(Vector3::new(0, 64, 0));
        let home = BlockPos(Vector3::new(5, 64, 0));
        assert!(storage.add_poi(meeting, PoiType::Meeting));
        assert!(storage.add_poi(home, PoiType::Home));

        let meeting_records = storage.get_records_in_range(
            &|poi_type| poi_type == PoiType::Meeting,
            meeting,
            1,
            Occupancy::Any,
        );
        assert_eq!(meeting_records.len(), 1);
        assert_eq!(
            meeting_records[0].free_tickets,
            PoiType::Meeting.max_tickets()
        );

        let center = BlockPos(Vector3::new(0, 64, 0));
        assert_eq!(
            storage.take(
                &|poi_type| poi_type == PoiType::Home,
                &|_, _| true,
                center,
                16
            ),
            Some(home)
        );
        assert_eq!(
            storage.take(
                &|poi_type| poi_type == PoiType::Home,
                &|_, _| true,
                center,
                16
            ),
            None
        );
        assert!(storage.release(&home));
        assert!(!storage.release(&home));
        assert!(storage.acquire_ticket(&home));
        assert!(!storage.acquire_ticket(&home));
    }

    #[test]
    fn poi_occupancy_filters() {
        let dir = std::env::temp_dir().join("pumpkin_poi_occupancy_test");
        let _ = std::fs::remove_dir_all(&dir);
        let mut storage = PoiStorage::new(dir);

        let meeting = BlockPos(Vector3::new(0, 64, 0));
        let home = BlockPos(Vector3::new(10, 64, 0));
        assert!(storage.add_poi(meeting, PoiType::Meeting));
        assert!(storage.add_poi(home, PoiType::Home));
        assert_eq!(
            storage.take(&|poi_type| poi_type == PoiType::Home, &|_, _| true, home, 1),
            Some(home)
        );

        let has_space = storage.get_records_in_range(&|_| true, meeting, 32, Occupancy::HasSpace);
        assert_eq!(has_space.len(), 1);
        assert_eq!(has_space[0].pos, meeting);

        let occupied = storage.get_records_in_range(&|_| true, meeting, 32, Occupancy::IsOccupied);
        assert_eq!(occupied.len(), 1);
        assert_eq!(occupied[0].pos, home);

        let any = storage.get_records_in_range(&|_| true, meeting, 32, Occupancy::Any);
        assert_eq!(any.len(), 2);
    }

    #[test]
    fn poi_sections_to_village() {
        let dir = std::env::temp_dir().join("pumpkin_poi_village_test");
        let _ = std::fs::remove_dir_all(&dir);
        let mut storage = PoiStorage::new(dir);

        let home = BlockPos(Vector3::new(0, 64, 0));
        assert!(storage.add_poi(home, PoiType::Home));
        let origin = SectionPos::of(&home);
        assert_eq!(
            storage.sections_to_village(origin),
            PoiStorage::MAX_VILLAGE_DISTANCE + 1
        );

        assert_eq!(
            storage.take(&|poi_type| poi_type == PoiType::Home, &|_, _| true, home, 1),
            Some(home)
        );
        assert_eq!(storage.sections_to_village(origin), 0);
        assert_eq!(
            storage.sections_to_village(SectionPos::new(origin.x + 3, origin.y, origin.z)),
            3
        );
        assert_eq!(
            storage.sections_to_village(SectionPos::new(origin.x, origin.y, origin.z + 6)),
            6
        );
        assert_eq!(
            storage.sections_to_village(SectionPos::new(origin.x, origin.y + 7, origin.z)),
            PoiStorage::MAX_VILLAGE_DISTANCE + 1
        );
    }

    /// The memoised village distance (Lithium-style) answers like the plain search after every
    /// kind of change (adds with and without free tickets, removes, tickets taken and given
    /// back, section refreshes), each change drops every entry, and cache hits (second sweep)
    /// still equal the search.
    #[test]
    fn village_distance_cache_matches_the_search() {
        let dir = std::env::temp_dir().join("pumpkin_poi_village_cache_test");
        let _ = std::fs::remove_dir_all(&dir);
        let mut storage = PoiStorage::new(dir);
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |bound: i32| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) % bound as u64) as i32
        };
        let types = [
            PoiType::Home,
            PoiType::Meeting,
            PoiType::Farmer,
            PoiType::NetherPortal,
        ];
        let queries: Vec<SectionPos> = (-3..=9)
            .flat_map(|x| {
                (2..=6).flat_map(move |y| (-3..=9).map(move |z| SectionPos::new(x, y, z)))
            })
            .collect();
        pumpkin_util::lith::VILLAGE_DISTANCE_CACHE.set(true);
        let mut hits_checked = 0;
        for round in 0..300 {
            let pos = BlockPos(Vector3::new(next(160) - 20, 40 + next(60), next(160) - 20));
            // The previous round left every query cached: this change must drop them all.
            if round > 0 {
                assert_eq!(storage.village_distance.len(), queries.len());
            }
            match next(6) {
                0 | 1 => {
                    storage.add_poi(pos, types[next(4) as usize]);
                }
                5 => {
                    let poi_type = if next(2) == 0 {
                        "minecraft:home"
                    } else {
                        "minecraft:meeting"
                    };
                    storage.add_with_free_tickets(pos, poi_type, next(2));
                }
                2 => {
                    let near = storage
                        .get_records_in_range(&|_| true, pos, 48, Occupancy::Any)
                        .first()
                        .map(|record| record.pos);
                    // Without a record near, a failed call: it still drops the cache.
                    storage.acquire_ticket(&near.unwrap_or(pos));
                }
                3 => {
                    let near = storage
                        .get_records_in_range(&|_| true, pos, 48, Occupancy::Any)
                        .first()
                        .map(|record| record.pos);
                    let near = near.unwrap_or(pos);
                    if next(2) == 0 {
                        storage.release(&near);
                    } else {
                        storage.remove(&near);
                    }
                }
                _ => storage.refresh_section(SectionPos::of(&pos), &[]),
            }
            assert!(
                storage.village_distance.is_empty(),
                "a change kept stale entries"
            );
            // First sweep: misses that fill the cache.
            for &section in &queries {
                let cached = storage.sections_to_village(section);
                let plain = storage.compute_sections_to_village(section);
                assert_eq!(cached, plain, "section {section:?}");
            }
            assert_eq!(storage.village_distance.len(), queries.len());
            // Second sweep: every answer comes from the cache and still equals the search.
            for &section in &queries {
                assert!(storage.village_distance.contains_key(&section));
                let cached = storage.sections_to_village(section);
                let plain = storage.compute_sections_to_village(section);
                assert_eq!(cached, plain, "cached section {section:?}");
                hits_checked += 1;
            }
        }
        assert_eq!(hits_checked, 300 * queries.len());
        assert!(
            queries
                .iter()
                .any(|&section| storage.compute_sections_to_village(section)
                    <= PoiStorage::MAX_VILLAGE_DISTANCE),
            "the test never built a village"
        );
    }

    #[test]
    fn poi_refresh_section() {
        let dir = std::env::temp_dir().join("pumpkin_poi_refresh_test");
        let _ = std::fs::remove_dir_all(&dir);
        let mut storage = PoiStorage::new(dir);

        let keep = BlockPos(Vector3::new(1, 64, 1));
        let replace = BlockPos(Vector3::new(2, 64, 2));
        let stale = BlockPos(Vector3::new(3, 64, 3));
        let unknown = BlockPos(Vector3::new(4, 64, 4));
        let new = BlockPos(Vector3::new(5, 64, 5));

        assert!(storage.add_poi(keep, PoiType::Home));
        assert!(storage.add_poi(replace, PoiType::Home));
        assert!(storage.add_poi(stale, PoiType::Home));
        storage.add(unknown, "minecraft:unknown_poi");
        assert_eq!(
            storage.take(&|poi_type| poi_type == PoiType::Home, &|_, _| true, keep, 0),
            Some(keep)
        );

        let section = SectionPos::of(&keep);
        storage.refresh_section(
            section,
            &[
                (keep, PoiType::Home),
                (replace, PoiType::Meeting),
                (new, PoiType::Home),
            ],
        );

        assert_eq!(storage.get_type(&keep), Some(PoiType::Home));
        assert!(!storage.acquire_ticket(&keep));
        assert_eq!(storage.get_type(&replace), Some(PoiType::Meeting));
        let replaced = storage.get_records_in_range(
            &|poi_type| poi_type == PoiType::Meeting,
            replace,
            0,
            Occupancy::Any,
        );
        assert_eq!(replaced.len(), 1);
        assert_eq!(replaced[0].free_tickets, PoiType::Meeting.max_tickets());
        assert_eq!(storage.get_type(&stale), None);
        assert_eq!(
            storage.get_in_square(unknown, 0, Some("minecraft:unknown_poi")),
            vec![unknown]
        );
        assert_eq!(storage.get_type(&new), Some(PoiType::Home));
        assert!(storage.acquire_ticket(&new));
        assert_eq!(storage.total_poi_count(), 4);
    }

    #[test]
    fn poi_save_and_reload_typed() {
        let dir = std::env::temp_dir().join("pumpkin_poi_typed_reload_test");
        let _ = std::fs::remove_dir_all(&dir);

        let home = BlockPos(Vector3::new(0, 64, 0));
        let meeting = BlockPos(Vector3::new(20, 64, 0));
        let mut storage = PoiStorage::new(dir.join("poi"));
        assert!(storage.add_poi(home, PoiType::Home));
        assert!(storage.add_poi(meeting, PoiType::Meeting));
        assert_eq!(
            storage.take(&|poi_type| poi_type == PoiType::Home, &|_, _| true, home, 1),
            Some(home)
        );
        storage.save_all().unwrap();

        let mut reloaded = PoiStorage::new(dir.join("poi"));
        assert_eq!(reloaded.get_type(&home), Some(PoiType::Home));
        let home_records = reloaded.get_records_in_range(
            &|poi_type| poi_type == PoiType::Home,
            home,
            8,
            Occupancy::IsOccupied,
        );
        assert_eq!(home_records.len(), 1);
        assert_eq!(home_records[0].free_tickets, 0);
        let meeting_records = reloaded.get_records_in_range(
            &|poi_type| poi_type == PoiType::Meeting,
            home,
            32,
            Occupancy::Any,
        );
        assert_eq!(meeting_records.len(), 1);
        assert_eq!(
            meeting_records[0].free_tickets,
            PoiType::Meeting.max_tickets()
        );
        assert_eq!(
            reloaded.find_closest_with_type(
                &|poi_type| poi_type == PoiType::Meeting,
                home,
                32,
                Occupancy::Any
            ),
            Some((PoiType::Meeting, meeting))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
