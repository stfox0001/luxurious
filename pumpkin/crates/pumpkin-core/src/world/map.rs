//! Filled maps, in vanilla's files `data/minecraft/maps/<id>.dat`.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use dashmap::DashMap;
use indexmap::IndexMap;
use pumpkin_data::{
    Block, BlockDirection, BlockStateId,
    block_properties::{
        Axis, BedPart, PaleOakWoodLikeProperties, WheatLikeProperties, WhiteBedLikeProperties,
    },
    data_component_impl::{EquipmentSlot, MapDecorationsImpl, MapIdImpl},
    dye_color::DyeColor,
    fluid::Fluid,
    item_stack::ItemStack,
    map_color::MapColor,
    map_decoration::MapDecorationType,
    tag::{self, Taggable},
};
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_protocol::{
    codec::var_int::VarInt,
    java::client::play::{CMapItemData, MapIcon, MapPatch},
};
use pumpkin_util::{
    math::{position::BlockPos, vector2::Vector2, vector3::Vector3},
    text::TextComponent,
};
use pumpkin_world::world_info::{
    MAXIMUM_SUPPORTED_WORLD_DATA_VERSION, WorldInfoError,
    data_files::{load_saved_data, minecraft_data_dir, update_saved_data},
};
use pumpkin_world::{
    chunk::{ChunkData, ChunkHeightmapType},
    generation::generator::{WorldGenerator, biome_finder::noise_biomes},
    level::SyncChunk,
};
use tracing::error;

use super::{
    World,
    saved_data::{update_bool, update_field, update_int},
};
use crate::{
    block::entities::banner::{BannerBlockEntity, banner_base_color_from_block_name},
    entity::player::Player,
    plugin::api::events::server::map_initialize::MapInitializeEvent,
    server::Server,
};

const LAST_ID_FILE: &str = "last_id.dat";
const LAST_ID: &str = "map";
const COLORS: &str = "colors";
const BANNERS: &str = "banners";
const FRAMES: &str = "frames";

const MAP_SIZE: i32 = 128;
const MAX_SCALE: i8 = 4;
/// The last pixel from the center that markers can have.
const HALF_SIZE: f32 = 63.0;

/// The default of Paper's `item-frame-cursor-limit`.
const CURSOR_LIMIT: usize = 128;

/// Vanilla `MapColor.Brightness`.
#[derive(Clone, Copy)]
enum Brightness {
    Low = 0,
    Normal = 1,
    High = 2,
    Lowest = 3,
}

type SharedMap = Arc<Mutex<MapData>>;

pub struct MapManager {
    folder: PathBuf,
    /// The maps that were used since the start, `None` if there is no map with the id.
    maps: DashMap<i32, Option<SharedMap>>,
    /// The maps that plugins were not told of yet.
    uninitialized: Mutex<Vec<i32>>,
    /// The players that look at maps which a plugin draws.
    plugin_viewers: Mutex<HashSet<(i32, uuid::Uuid)>>,
}

impl MapManager {
    #[must_use]
    pub fn new(world_path: &Path) -> Self {
        Self {
            folder: minecraft_data_dir(world_path).join("maps"),
            maps: DashMap::new(),
            uninitialized: Mutex::default(),
            plugin_viewers: Mutex::default(),
        }
    }

    fn file(&self, id: i32) -> PathBuf {
        self.folder.join(format!("{id}.dat"))
    }

    /// The id after the last one that was given out, 0 if there was none.
    pub(crate) fn load_next_id(&self) -> Result<i32, WorldInfoError> {
        let data = load_saved_data(&self.folder.join(LAST_ID_FILE))?;
        Ok(data
            .get_numeric_int(LAST_ID)
            .map_or(0, |last| last.saturating_add(1)))
    }

    /// Whether a new map must not get this id.
    pub(crate) fn is_taken(&self, id: i32) -> bool {
        self.maps.get(&id).is_some_and(|map| map.is_some())
            || self.file(id).try_exists().unwrap_or(true)
    }

    #[must_use]
    pub fn get_map(&self, id: i32) -> Option<SharedMap> {
        if let Some(map) = self.maps.get(&id) {
            return map.clone();
        }
        // Not inside `entry`, which would keep other maps waiting for the disk.
        let loaded = match load_saved_data(&self.file(id)) {
            Ok(data) => MapData::from_nbt(&data).map(|map| Arc::new(Mutex::new(map))),
            Err(error) => {
                error!("Failed to load the map {id}: {error}");
                None
            }
        };
        let map = self.maps.entry(id).or_insert(loaded).clone();
        if map.is_some() {
            self.add_uninitialized(id);
        }
        map
    }

    fn add_uninitialized(&self, id: i32) {
        self.uninitialized
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(id);
    }

    /// Tells plugins of the maps that were loaded or created. Not where that happens, because
    /// inventories can be locked there.
    pub(crate) fn initialize_maps(&self, server: &Arc<Server>) {
        let ids = std::mem::take(
            &mut *self
                .uninitialized
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        if !ids.is_empty() && server.plugin_manager.has_handlers::<MapInitializeEvent>() {
            for id in ids {
                server
                    .plugin_manager
                    .fire_blocking(server, MapInitializeEvent::new(id));
            }
        }
    }

    /// The map ids and players since the last call, for the plugins that draw the maps.
    #[must_use]
    pub fn take_plugin_viewers(&self) -> HashSet<(i32, uuid::Uuid)> {
        std::mem::take(
            &mut *self
                .plugin_viewers
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    pub fn create_map(&self, id: i32, map: MapData) {
        self.maps.insert(id, Some(Arc::new(Mutex::new(map))));
        self.add_uninitialized(id);
    }

    /// Writes the last id and the maps that changed since they were last written.
    ///
    /// # Errors
    /// Returns the first error. The files after it are still written.
    pub(crate) fn save(&self, next_id: i32) -> Result<(), WorldInfoError> {
        let version = MAXIMUM_SUPPORTED_WORLD_DATA_VERSION;
        let mut result = if next_id > 0 {
            update_saved_data(&self.folder.join(LAST_ID_FILE), version, |data| {
                update_int(data, LAST_ID, next_id - 1, -1);
            })
        } else {
            Ok(())
        };

        let maps: Vec<_> = self
            .maps
            .iter()
            .filter_map(|entry| Some((*entry.key(), entry.value().clone()?)))
            .collect();
        for (id, map) in maps {
            // A copy, because the tick needs the map while the file is written.
            let Some(changed) = map
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take_unsaved()
            else {
                continue;
            };
            let saved = update_saved_data(&self.file(id), version, |data| changed.write_nbt(data));
            if saved.is_err() {
                map.lock().unwrap_or_else(PoisonError::into_inner).unsaved = true;
            }
            result = result.and(saved);
        }
        result
    }
}

#[derive(Clone)]
pub struct MapData {
    pub scale: i8,
    pub locked: bool,
    pub tracking_position: bool,
    /// Whether markers beyond the map are shown at its edge.
    pub unlimited_tracking: bool,
    /// The id of the dimension, which this server does not need to know.
    pub dimension: String,
    pub center_x: i32,
    pub center_z: i32,
    pub colors: Box<[u8; (MAP_SIZE * MAP_SIZE) as usize]>,
    banners: Vec<MapBanner>,
    frames: Vec<MapFrame>,
    /// The markers that are shown, by the name of the player, frame, banner or target.
    decorations: IndexMap<String, MapDecoration>,
    /// Whether the map differs from its file.
    unsaved: bool,
    carried_by: Vec<HoldingPlayer>,
    /// Whether a plugin sends the map to the players.
    rendered_by_plugin: bool,
}

#[derive(Clone, PartialEq)]
struct MapDecoration {
    decoration_type: MapDecorationType,
    x: i8,
    z: i8,
    rotation: i8,
    name: Option<NbtTag>,
}

impl MapDecoration {
    fn icon(&self) -> MapIcon {
        MapIcon {
            icon_type: VarInt(self.decoration_type.id as i32),
            x: self.x,
            z: self.z,
            direction: self.rotation,
            display_name: self.name.as_ref().map(TextComponent::from_nbt),
        }
    }
}

#[derive(Clone, PartialEq)]
struct MapBanner {
    pos: BlockPos,
    color: DyeColor,
    name: Option<NbtTag>,
}

impl MapBanner {
    fn from_world(world: &World, pos: &BlockPos) -> Option<Self> {
        let entity = world.get_block_entity(pos)?;
        let banner = entity.as_any().downcast_ref::<BannerBlockEntity>()?;
        let name = banner
            .custom_name
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Some(Self {
            pos: *pos,
            color: banner_base_color_from_block_name(world.get_block(pos).name)?,
            name: name.as_ref().map(crate::entity::component_to_nbt),
        })
    }

    fn from_nbt(tag: &NbtTag) -> Option<Self> {
        let data = tag.extract_compound()?;
        Some(Self {
            pos: read_pos(data)?,
            color: data
                .get_string("color")
                .and_then(DyeColor::by_name)
                .unwrap_or(DyeColor::White),
            name: data.get("name").cloned(),
        })
    }

    fn to_nbt(&self) -> NbtTag {
        let mut data = NbtCompound::new();
        put_pos(&mut data, &self.pos);
        if self.color != DyeColor::White {
            data.put_string("color", self.color.name().to_string());
        }
        if let Some(name) = &self.name {
            data.put("name", name.clone());
        }
        NbtTag::Compound(data)
    }

    fn id(&self) -> String {
        let pos = self.pos.0;
        format!("banner-{},{},{}", pos.x, pos.y, pos.z)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct MapFrame {
    pos: BlockPos,
    rotation: i32,
    entity_id: i32,
}

impl MapFrame {
    #[must_use]
    pub const fn new(pos: BlockPos, facing: BlockDirection, entity_id: i32) -> Self {
        // Vanilla `Direction.get2DDataValue`
        let direction = match facing {
            BlockDirection::South => 0,
            BlockDirection::West => 1,
            BlockDirection::North => 2,
            BlockDirection::East => 3,
            BlockDirection::Up | BlockDirection::Down => -1,
        };
        Self {
            pos,
            rotation: direction * 90,
            entity_id,
        }
    }

    fn from_nbt(tag: &NbtTag) -> Option<Self> {
        let data = tag.extract_compound()?;
        Some(Self {
            pos: read_pos(data)?,
            rotation: data.get_numeric_int("rotation")?,
            entity_id: data.get_numeric_int("entity_id")?,
        })
    }

    fn to_nbt(&self) -> NbtTag {
        let mut data = NbtCompound::new();
        put_pos(&mut data, &self.pos);
        data.put_int("rotation", self.rotation);
        data.put_int("entity_id", self.entity_id);
        NbtTag::Compound(data)
    }
}

fn frame_key(entity_id: i32) -> String {
    format!("frame-{entity_id}")
}

fn read_pos(data: &NbtCompound) -> Option<BlockPos> {
    match data.get_int_array("pos")? {
        &[x, y, z] => Some(BlockPos::new(x, y, z)),
        _ => None,
    }
}

fn put_pos(data: &mut NbtCompound, pos: &BlockPos) {
    data.put("pos", NbtTag::IntArray([pos.0.x, pos.0.y, pos.0.z].into()));
}

/// The columns and rows that changed, both ends included.
#[derive(Clone, Copy)]
struct DirtyColors {
    min: (usize, usize),
    max: (usize, usize),
}

/// Vanilla `MapItemSavedData.HoldingPlayer`.
#[derive(Clone)]
struct HoldingPlayer {
    uuid: uuid::Uuid,
    entity_id: i32,
    name: String,
    dirty_colors: Option<DirtyColors>,
    dirty_decorations: bool,
    tick: i32,
    step: i32,
}

impl HoldingPlayer {
    fn new(player: &Player) -> Self {
        Self {
            uuid: player.gameprofile.id,
            entity_id: player.entity_id(),
            name: player.gameprofile.name.clone(),
            dirty_colors: Some(DirtyColors {
                min: (0, 0),
                max: (127, 127),
            }),
            dirty_decorations: true,
            tick: 0,
            step: 0,
        }
    }

    fn mark_colors_dirty(&mut self, x: usize, z: usize) {
        self.dirty_colors = Some(self.dirty_colors.map_or(
            DirtyColors {
                min: (x, z),
                max: (x, z),
            },
            |dirty| DirtyColors {
                min: (dirty.min.0.min(x), dirty.min.1.min(z)),
                max: (dirty.max.0.max(x), dirty.max.1.max(z)),
            },
        ));
    }
}

/// What a map has to know of a player that carries it.
struct Carrier {
    entity_id: i32,
    position: Vector3<f64>,
    yaw: f32,
    is_in_dimension: bool,
    has_map: bool,
    is_invisible: bool,
}

/// The id of the map that `stack` shows.
#[must_use]
pub fn map_id(stack: &ItemStack) -> Option<i32> {
    if stack.is_empty() || !stack.item.has_tag(&tag::Item::MINECRAFT_CLONABLE_MAPS) {
        return None;
    }
    stack.get_data_component::<MapIdImpl>().map(|map| map.id)
}

fn carries_map(player: &Player, stack: &ItemStack, id: i32) -> bool {
    !player
        .inventory()
        .find_stacks(|carried| carried.item.id == stack.item.id && map_id(carried) == Some(id))
        .is_empty()
}

/// Vanilla `MapItemSavedData.hasMapInvisibilityItemEquipped`.
fn has_map_invisibility_item_equipped(player: &Player) -> bool {
    let inventory = player.inventory();
    let equipment = inventory
        .entity_equipment
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    inventory.equipment_slots.values().any(|slot| {
        !matches!(slot, EquipmentSlot::MainHand(_) | EquipmentSlot::OffHand(_))
            && equipment
                .get(slot)
                .item
                .has_tag(&tag::Item::MINECRAFT_MAP_INVISIBILITY_EQUIPMENT)
    })
}

/// Vanilla `MapItemSavedData.tickCarriedBy`.
pub fn tick_carried_by(
    map: &Mutex<MapData>,
    player: &Player,
    server: &Server,
    stack: &ItemStack,
    id: i32,
    frame: Option<&MapFrame>,
) {
    let lock = || map.lock().unwrap_or_else(PoisonError::into_inner);
    let (holders, dimension) = {
        let mut map = lock();
        map.holding_player(player);
        let holders: Vec<_> = map
            .carried_by
            .iter()
            .map(|holder| (holder.uuid, holder.entity_id))
            .collect();
        (holders, map.dimension.clone())
    };
    // Not while the map is locked: crafting locks an inventory before a map.
    let carriers: Vec<_> = holders
        .into_iter()
        .filter_map(|(uuid, entity_id)| {
            let other = server.get_player_by_uuid(uuid).filter(|other| {
                other.entity_id() == entity_id && !other.living_entity.entity.is_removed()
            })?;
            Some(Carrier {
                entity_id,
                position: other.position(),
                yaw: other.living_entity.entity.yaw.load(),
                is_in_dimension: other.world().dimension.minecraft_name == dimension,
                has_map: carries_map(&other, stack, id),
                is_invisible: entity_id != player.entity_id()
                    && has_map_invisibility_item_equipped(&other),
            })
        })
        .collect();

    let time = player.world().get_world_age();
    let mut map = lock();
    map.update_carriers(player, &carriers, frame, time);
    if let Some(markers) = stack.get_data_component::<MapDecorationsImpl>() {
        for (key, marker) in &markers.decorations {
            let name = &marker.decoration_type;
            if !map.decorations.contains_key(key)
                && let Some(decoration_type) =
                    MapDecorationType::from_name(name.strip_prefix("minecraft:").unwrap_or(name))
            {
                map.add_decoration(
                    decoration_type,
                    Some(time),
                    key.clone(),
                    (marker.x, marker.z),
                    f64::from(marker.rotation),
                    None,
                );
            }
        }
    }
}

/// Vanilla `BlockState.getMapColor`.
fn state_map_color(state: BlockStateId) -> u8 {
    let block = Block::from_state_id(state);
    let side_color = match block.id {
        id if id == Block::WHEAT.id => {
            return if WheatLikeProperties::from_state_id(state).age >= 6 {
                MapColor::COLOR_YELLOW.id
            } else {
                MapColor::PLANT.id
            };
        }
        id if id == Block::BARRIER.id || id == Block::LIGHT.id => {
            return if state.is_waterlogged() {
                MapColor::WATER.id
            } else {
                MapColor::NONE_0.id
            };
        }
        id if id == Block::OAK_LOG.id
            || id == Block::JUNGLE_LOG.id
            || id == Block::MANGROVE_LOG.id
            || id == Block::POPLAR_LOG.id =>
        {
            MapColor::PODZOL.id
        }
        id if id == Block::SPRUCE_LOG.id => MapColor::COLOR_BROWN.id,
        id if id == Block::BIRCH_LOG.id => MapColor::QUARTZ.id,
        id if id == Block::ACACIA_LOG.id => MapColor::STONE.id,
        id if id == Block::CHERRY_LOG.id => MapColor::TERRACOTTA_GRAY.id,
        id if id == Block::PALE_OAK_LOG.id => Block::PALE_OAK_WOOD.map_color,
        id if id == Block::BAMBOO_BLOCK.id => MapColor::PLANT.id,
        id if id == Block::STRIPPED_CHERRY_LOG.id => MapColor::TERRACOTTA_PINK.id,
        _ if block.has_tag(&tag::Block::MINECRAFT_BEDS) => {
            return if WhiteBedLikeProperties::from_state_id(state).part == BedPart::Head {
                MapColor::WOOL.id
            } else {
                // The foot of a bed has the color of its dye, like the concrete.
                let color = block.name.trim_end_matches("_bed");
                Block::from_name(&format!("{color}_wool"))
                    .map_or(block.map_color, |wool| wool.map_color)
            };
        }
        _ => return block.map_color,
    };
    if PaleOakWoodLikeProperties::from_state_id(state).axis == Axis::Y {
        block.map_color
    } else {
        side_color
    }
}

/// The top of a column as it is seen on a map.
struct Column {
    y: i32,
    color: u8,
    fluid_depth: i32,
}

impl Column {
    fn new(world: &World, chunk: &ChunkData, x: i32, z: i32) -> Self {
        let min_y = world.dimension.min_y;
        let state = |y| {
            chunk
                .section
                .get_block_absolute_y((x & 15) as usize, y, (z & 15) as usize)
                .unwrap_or(BlockStateId::AIR)
        };
        let has_fluid = |state| Fluid::of_block_state(state).id != Fluid::EMPTY.id;
        let mut y = chunk
            .heightmap
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(ChunkHeightmapType::WorldSurface, x, z, min_y);
        if y < min_y {
            return Self {
                y: min_y,
                color: Block::BEDROCK.map_color,
                fluid_depth: 0,
            };
        }
        let mut top = state(y);
        while state_map_color(top) == MapColor::NONE_0.id && y > min_y {
            y -= 1;
            top = state(y);
        }
        let mut color = state_map_color(top);
        let mut fluid_depth = 0;
        if y > min_y && has_fluid(top) {
            let mut below = y - 1;
            loop {
                let is_fluid = has_fluid(state(below));
                below -= 1;
                fluid_depth += 1;
                if below <= min_y || !is_fluid {
                    break;
                }
            }
            // Vanilla `MapItem.getCorrectStateForFluidBlock`
            if !top.is_side_solid(BlockDirection::Up) {
                let is_lava = Fluid::of_block_state(top).has_tag(&tag::Fluid::MINECRAFT_LAVA);
                let fluid = if is_lava { Block::LAVA } else { Block::WATER };
                color = fluid.map_color;
            }
        }
        Self {
            y,
            color,
            fluid_depth,
        }
    }
}

/// What one pixel of a map shows.
struct Area {
    color: u8,
    height: f64,
    fluid_depth: i32,
}

impl Area {
    fn new(world: &World, chunk: &ChunkData, min_x: i32, min_z: i32, scale: i32) -> Self {
        let size = scale * scale;
        let mut height = 0.0;
        let mut fluid_depth = 0;
        // In the order in which they were found: the first of the most frequent ones wins.
        let mut counts: Vec<(u8, i32)> = Vec::new();
        for x in min_x..min_x + scale {
            for z in min_z..min_z + scale {
                let column = Column::new(world, chunk, x, z);
                height += f64::from(column.y) / f64::from(size);
                fluid_depth += column.fluid_depth;
                match counts.iter_mut().find(|(color, _)| *color == column.color) {
                    Some((_, count)) => *count += 1,
                    None => counts.push((column.color, 1)),
                }
            }
        }
        let mut most = (MapColor::NONE_0.id, 0);
        for count in counts {
            if count.1 > most.1 {
                most = count;
            }
        }
        Self {
            color: most.0,
            height,
            fluid_depth: fluid_depth / size,
        }
    }

    /// Below a ceiling, a map shows only noise.
    const fn ceiling(x: i32, z: i32) -> Self {
        let noise = x.wrapping_add(z.wrapping_mul(231_871));
        let noise = noise
            .wrapping_mul(noise)
            .wrapping_mul(31_287_121)
            .wrapping_add(noise.wrapping_mul(11));
        Self {
            color: if (noise >> 20) & 1 == 0 {
                MapColor::DIRT.id
            } else {
                MapColor::STONE.id
            },
            height: 100.0,
            fluid_depth: 0,
        }
    }

    fn brightness(&self, previous_height: f64, scale: i32, is_odd: bool) -> Brightness {
        let odd = f64::from(u8::from(is_odd));
        if self.color == MapColor::WATER.id {
            match f64::from(self.fluid_depth).mul_add(0.1, odd * 0.2) {
                depth if depth < 0.5 => Brightness::High,
                depth if depth > 0.9 => Brightness::Low,
                _ => Brightness::Normal,
            }
        } else {
            let slope = (self.height - previous_height) * 4.0 / f64::from(scale + 4);
            match (odd - 0.5).mul_add(0.4, slope) {
                slope if slope > 0.6 => Brightness::High,
                slope if slope < -0.6 => Brightness::Low,
                _ => Brightness::Normal,
            }
        }
    }
}

/// The color of a pixel of an unexplored map, with the number of watery pixels around it.
fn preview_color(x: usize, z: usize, is_watery: bool, around: usize) -> Option<(u8, Brightness)> {
    if !is_watery {
        let brightness = if around > 3 {
            Brightness::Normal
        } else {
            Brightness::Lowest
        };
        return (around > 0).then_some((MapColor::COLOR_BROWN.id, brightness));
    }
    let brightness = match around {
        8.. if z.is_multiple_of(2) => {
            let wave = x as i32 + (pumpkin_util::math::sin(z as f32) * 7.0) as i32;
            match wave / 8 % 5 {
                0 | 4 => Brightness::Low,
                1 | 3 => Brightness::Normal,
                2 => Brightness::High,
                _ => Brightness::Lowest,
            }
        }
        8.. => return None,
        6..8 => Brightness::Normal,
        2..6 => Brightness::Low,
        _ => Brightness::Lowest,
    };
    Some((MapColor::COLOR_ORANGE.id, brightness))
}

impl MapData {
    /// Vanilla `MapItemSavedData.createFresh`: the maps of a scale are tiles of a grid.
    #[must_use]
    pub fn create_fresh(
        dimension: impl Into<String>,
        x: f64,
        z: f64,
        scale: i8,
        tracking_position: bool,
        unlimited_tracking: bool,
    ) -> Self {
        let size = MAP_SIZE * (1 << scale);
        let center = |origin: f64| {
            let tile = ((origin + 64.0) / f64::from(size)).floor() as i32;
            tile.wrapping_mul(size)
                .wrapping_add(size / 2)
                .wrapping_sub(64)
        };
        Self {
            scale,
            locked: false,
            tracking_position,
            unlimited_tracking,
            dimension: dimension.into(),
            center_x: center(x),
            center_z: center(z),
            colors: Box::new([0; (MAP_SIZE * MAP_SIZE) as usize]),
            banners: Vec::new(),
            frames: Vec::new(),
            decorations: IndexMap::new(),
            unsaved: true,
            carried_by: Vec::new(),
            rendered_by_plugin: false,
        }
    }

    /// Vanilla `MapItem.renderBiomePreviewMap`: the water of an area that nobody has explored yet.
    pub fn render_biome_preview(&mut self, world: &World) {
        let generator = world.level.world_gen();
        let WorldGenerator::Noise(generator) = &*generator else {
            return;
        };
        let scale = 1 << self.scale;
        let start_x = self.center_x / scale - 64;
        let start_z = self.center_z / scale - 64;
        let positions = (0..MAP_SIZE * MAP_SIZE).map(|pixel| {
            BlockPos::new(
                (start_x + pixel % MAP_SIZE) * scale,
                world.sea_level,
                (start_z + pixel / MAP_SIZE) * scale,
            )
        });
        let watery: Vec<bool> = noise_biomes(generator, positions)
            .into_iter()
            .map(|biome| biome.has_tag(&tag::WorldgenBiome::MINECRAFT_WATER_ON_MAP_OUTLINES))
            .collect();
        for x in 1..127usize {
            for z in 1..127usize {
                let is_watery = watery[z * 128 + x];
                let around = (z - 1..=z + 1)
                    .flat_map(|z| (x - 1..=x + 1).map(move |x| z * 128 + x))
                    .filter(|&pixel| watery[pixel])
                    .count()
                    - usize::from(is_watery);
                if let Some((color, brightness)) = preview_color(x, z, is_watery, around) {
                    self.set_color(x, z, (color << 2) | brightness as u8);
                }
            }
        }
    }

    /// Vanilla `MapItemSavedData.scaled`: an empty map of the next scale around this one.
    fn scaled(&self) -> Self {
        Self::create_fresh(
            self.dimension.clone(),
            f64::from(self.center_x),
            f64::from(self.center_z),
            (self.scale + 1).clamp(0, MAX_SCALE),
            self.tracking_position,
            self.unlimited_tracking,
        )
    }

    /// Vanilla `MapItemSavedData.locked`: a copy that does not change anymore.
    fn locked(&self) -> Self {
        Self {
            locked: true,
            unsaved: true,
            frames: Vec::new(),
            carried_by: Vec::new(),
            rendered_by_plugin: false,
            ..self.clone()
        }
    }

    #[must_use]
    pub fn to_nbt(&self) -> NbtCompound {
        let mut data = NbtCompound::new();
        self.write_nbt(&mut data);
        data
    }

    /// Takes over everything but the colors and markers from a map that a plugin changed.
    pub fn set_settings(&mut self, changed: Self, rendered_by_plugin: bool) {
        self.scale = changed.scale;
        self.locked = changed.locked;
        self.tracking_position = changed.tracking_position;
        self.unlimited_tracking = changed.unlimited_tracking;
        self.dimension = changed.dimension;
        self.center_x = changed.center_x;
        self.center_z = changed.center_z;
        self.unsaved = true;
        self.rendered_by_plugin = rendered_by_plugin;
        // The next packet has the whole map.
        self.carried_by.clear();
    }

    /// Returns `None` if a field is missing that vanilla's codec requires.
    pub fn from_nbt(data: &NbtCompound) -> Option<Self> {
        let mut colors = Box::new([0; (MAP_SIZE * MAP_SIZE) as usize]);
        let saved_colors = data.get_byte_array(COLORS)?;
        // Like vanilla, colors of another length are ignored.
        if saved_colors.len() == colors.len() {
            for (color, saved) in colors.iter_mut().zip(saved_colors) {
                *color = *saved as u8;
            }
        }
        let list = |name| data.get_list(name).unwrap_or_default().iter();
        let mut map = Self {
            scale: read_scale(data.get("scale")),
            locked: data.get_bool("locked").unwrap_or(false),
            tracking_position: data.get_bool("trackingPosition").unwrap_or(true),
            unlimited_tracking: data.get_bool("unlimitedTracking").unwrap_or(false),
            dimension: data.get_string("dimension")?.to_string(),
            center_x: data.get_numeric_int("xCenter")?,
            center_z: data.get_numeric_int("zCenter")?,
            colors,
            banners: list(BANNERS).filter_map(MapBanner::from_nbt).collect(),
            frames: list(FRAMES).filter_map(MapFrame::from_nbt).collect(),
            decorations: IndexMap::new(),
            unsaved: false,
            carried_by: Vec::new(),
            rendered_by_plugin: false,
        };
        for banner in map.banners.clone() {
            let pos = banner.pos.0;
            map.add_banner_decoration(&banner, None, (pos.x.into(), pos.z.into()));
        }
        for frame in map.frames.clone() {
            map.add_frame_decoration(&frame, None);
        }
        Some(map)
    }

    /// Leaves the fields alone that this server does not know.
    fn write_nbt(&self, data: &mut NbtCompound) {
        data.put_string("dimension", self.dimension.clone());
        data.put_int("xCenter", self.center_x);
        data.put_int("zCenter", self.center_z);
        update_field(data, "scale", &self.scale, read_scale, |scale| {
            Some(NbtTag::Byte(*scale))
        });
        let colors: Box<[i8]> = self.colors.iter().map(|color| *color as i8).collect();
        data.put(COLORS, NbtTag::ByteArray(colors));
        update_bool(data, "trackingPosition", self.tracking_position, true);
        update_bool(data, "unlimitedTracking", self.unlimited_tracking, false);
        update_bool(data, "locked", self.locked, false);
        let banners: Vec<_> = self.banners.iter().map(MapBanner::to_nbt).collect();
        let frames: Vec<_> = self.frames.iter().map(MapFrame::to_nbt).collect();
        for (name, list) in [(BANNERS, banners), (FRAMES, frames)] {
            if list.is_empty() {
                data.child_tags.remove(name);
            } else {
                data.put_list(name, list);
            }
        }
    }

    /// A copy to write to the file if the map changed since the last one.
    fn take_unsaved(&mut self) -> Option<Self> {
        std::mem::take(&mut self.unsaved).then(|| self.clone())
    }

    /// Returns whether the color is another one than before.
    pub fn set_color(&mut self, x: usize, z: usize, color: u8) -> bool {
        let Some(current) = (x < 128 && z < 128).then(|| &mut self.colors[z * 128 + x]) else {
            return false;
        };
        if *current == color {
            return false;
        }
        *current = color;
        self.unsaved = true;
        for holder in &mut self.carried_by {
            holder.mark_colors_dirty(x, z);
        }
        true
    }

    fn holding_player(&mut self, player: &Player) -> &mut HoldingPlayer {
        let entity_id = player.entity_id();
        let index = self
            .carried_by
            .iter()
            .position(|holder| holder.entity_id == entity_id)
            .unwrap_or_else(|| {
                self.carried_by.push(HoldingPlayer::new(player));
                self.carried_by.len() - 1
            });
        &mut self.carried_by[index]
    }

    fn update_carriers(
        &mut self,
        player: &Player,
        carriers: &[Carrier],
        frame: Option<&MapFrame>,
        time: i64,
    ) {
        let carrier = |entity_id| {
            carriers
                .iter()
                .find(|carrier| carrier.entity_id == entity_id)
        };
        if !carrier(player.entity_id()).is_some_and(|carrier| carrier.has_map) {
            self.remove_decoration(&player.gameprofile.name);
        }
        for holder in self.carried_by.clone() {
            let Some(carrier) =
                carrier(holder.entity_id).filter(|carrier| frame.is_some() || carrier.has_map)
            else {
                self.carried_by
                    .retain(|other| other.entity_id != holder.entity_id);
                self.remove_decoration(&holder.name);
                continue;
            };
            if carrier.is_invisible {
                self.remove_decoration(&holder.name);
            } else if frame.is_none() && carrier.is_in_dimension && self.tracking_position {
                self.add_decoration(
                    &MapDecorationType::PLAYER,
                    Some(time),
                    holder.name,
                    (carrier.position.x, carrier.position.z),
                    f64::from(carrier.yaw),
                    None,
                );
            }
        }
        if let Some(frame) = frame.filter(|_| self.tracking_position) {
            self.update_frame(frame, time);
        }
    }

    fn update_frame(&mut self, frame: &MapFrame, time: i64) {
        let existing = self.frames.iter().position(|other| other.pos == frame.pos);
        if let Some(index) = existing
            && self.frames[index].entity_id != frame.entity_id
        {
            self.remove_decoration(&frame_key(self.frames[index].entity_id));
        }
        if self.decorations.len() >= CURSOR_LIMIT {
            return;
        }
        self.add_frame_decoration(frame, Some(time));
        match existing {
            Some(index) if self.frames[index] == *frame => return,
            Some(index) => self.frames[index] = frame.clone(),
            None => self.frames.push(frame.clone()),
        }
        self.unsaved = true;
    }

    /// Vanilla `MapItemSavedData.removedFromFrame`.
    pub fn removed_from_frame(&mut self, pos: &BlockPos, entity_id: i32) {
        self.remove_decoration(&frame_key(entity_id));
        self.frames.retain(|frame| frame.pos != *pos);
        self.unsaved = true;
    }

    fn mark_decorations_dirty(&mut self) {
        for holder in &mut self.carried_by {
            holder.dirty_decorations = true;
        }
    }

    fn remove_decoration(&mut self, key: &str) {
        if self.decorations.shift_remove(key).is_some() {
            self.mark_decorations_dirty();
        }
    }

    fn add_frame_decoration(&mut self, frame: &MapFrame, time: Option<i64>) {
        self.add_decoration(
            &MapDecorationType::FRAME,
            time,
            frame_key(frame.entity_id),
            (frame.pos.0.x.into(), frame.pos.0.z.into()),
            f64::from(frame.rotation),
            None,
        );
    }

    fn add_banner_decoration(&mut self, banner: &MapBanner, time: Option<i64>, at: (f64, f64)) {
        let decoration_type = format!("banner_{}", banner.color.name());
        if let Some(decoration_type) = MapDecorationType::from_name(&decoration_type) {
            let name = banner.name.clone();
            self.add_decoration(decoration_type, time, banner.id(), at, 180.0, name);
        }
    }

    /// Vanilla `MapItemSavedData.addDecoration`. `time` is the game time, if the world is known.
    fn add_decoration(
        &mut self,
        decoration_type: &MapDecorationType,
        time: Option<i64>,
        key: String,
        (x, z): (f64, f64),
        yaw: f64,
        name: Option<NbtTag>,
    ) {
        const PLAYER_LIMIT: f32 = 320.0;

        let scale = (1 << self.scale) as f32;
        let x = (x - f64::from(self.center_x)) as f32 / scale;
        let z = (z - f64::from(self.center_z)) as f32 / scale;
        let is_inside = |offset: f32| (-HALF_SIZE..=HALF_SIZE).contains(&offset);
        let is_player = *decoration_type == MapDecorationType::PLAYER;
        let shown_type = if is_inside(x) && is_inside(z) {
            *decoration_type
        } else if is_player && x.abs() < PLAYER_LIMIT && z.abs() < PLAYER_LIMIT {
            MapDecorationType::PLAYER_OFF_MAP
        } else if !self.unlimited_tracking {
            self.remove_decoration(&key);
            return;
        } else if is_player {
            MapDecorationType::PLAYER_OFF_LIMITS
        } else {
            *decoration_type
        };
        let clamp = |offset: f32| {
            if offset <= -HALF_SIZE {
                i8::MIN
            } else if offset >= HALF_SIZE {
                i8::MAX
            } else {
                (f64::from(offset * 2.0) + 0.5) as i8
            }
        };
        let decoration = MapDecoration {
            decoration_type: shown_type,
            x: clamp(x),
            z: clamp(z),
            rotation: self.decoration_rotation(time, yaw),
            name,
        };
        if self.decorations.get(&key) != Some(&decoration) {
            self.decorations.insert(key, decoration);
            self.mark_decorations_dirty();
        }
    }

    /// Vanilla `MapItemSavedData.calculateRotation`.
    fn decoration_rotation(&self, time: Option<i64>, yaw: f64) -> i8 {
        if self.dimension == "minecraft:the_nether"
            && let Some(time) = time
        {
            let step = (time / 10) as i32;
            let noise = step
                .wrapping_mul(step)
                .wrapping_mul(34_187_121)
                .wrapping_add(step.wrapping_mul(121));
            return ((noise >> 15) & 15) as i8;
        }
        let yaw = if yaw < 0.0 { yaw - 8.0 } else { yaw + 8.0 };
        (yaw * 16.0 / 360.0) as i32 as i8
    }

    /// Vanilla `MapItemSavedData.toggleBanner`.
    pub fn toggle_banner(&mut self, world: &World, pos: &BlockPos) -> bool {
        let at = (f64::from(pos.0.x) + 0.5, f64::from(pos.0.z) + 0.5);
        let scale = f64::from(1 << self.scale);
        let is_inside = |position: f64, center: i32| {
            ((position - f64::from(center)) / scale).abs() <= f64::from(HALF_SIZE)
        };
        if !is_inside(at.0, self.center_x) || !is_inside(at.1, self.center_z) {
            return false;
        }
        let Some(banner) = MapBanner::from_world(world, pos) else {
            return false;
        };
        if let Some(index) = self.banners.iter().position(|other| *other == banner) {
            self.banners.remove(index);
            self.remove_decoration(&banner.id());
        } else {
            let decorations = self.decorations.values();
            let tracked = decorations.filter(|decoration| decoration.decoration_type.track_count);
            if tracked.count() > CURSOR_LIMIT {
                return false;
            }
            self.banners.retain(|other| other.pos != *pos);
            self.add_banner_decoration(&banner, Some(world.get_world_age()), at);
            self.banners.push(banner);
        }
        self.unsaved = true;
        true
    }

    /// Vanilla `MapItemSavedData.checkBanners` for the blocks of a pixel.
    fn check_banners(&mut self, world: &World, min_x: i32, min_z: i32, scale: i32) {
        let gone: Vec<_> = self
            .banners
            .iter()
            .filter(|banner| {
                (min_x..min_x + scale).contains(&banner.pos.0.x)
                    && (min_z..min_z + scale).contains(&banner.pos.0.z)
                    && MapBanner::from_world(world, &banner.pos).as_ref() != Some(banner)
            })
            .cloned()
            .collect();
        for banner in gone {
            self.banners.retain(|other| *other != banner);
            self.remove_decoration(&banner.id());
            self.unsaved = true;
        }
    }

    /// Vanilla `MapItemSavedData.getUpdatePacket`, sent to the player.
    pub fn send_update(&mut self, id: i32, player: &Player, server: &Server) {
        const DECORATION_INTERVAL: i32 = 5;

        if self.rendered_by_plugin {
            server
                .map_manager
                .plugin_viewers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert((id, player.gameprofile.id));
            return;
        }

        let entity_id = player.entity_id();
        let mut holders = self.carried_by.iter_mut();
        let Some(holder) = holders.find(|holder| holder.entity_id == entity_id) else {
            return;
        };
        let dirty_colors = holder.dirty_colors.take();
        let is_due = holder.tick % DECORATION_INTERVAL == 0;
        if holder.dirty_decorations || dirty_colors.is_none() && !is_due {
            holder.tick = holder.tick.wrapping_add(1);
        }
        let with_decorations = holder.dirty_decorations && is_due;
        if with_decorations {
            holder.dirty_decorations = false;
        }
        if dirty_colors.is_none() && !with_decorations {
            return;
        }

        let colors = dirty_colors.map(|dirty| {
            let patch: Vec<u8> = (dirty.min.1..=dirty.max.1)
                .flat_map(|row| &self.colors[row * 128 + dirty.min.0..=row * 128 + dirty.max.0])
                .copied()
                .collect();
            (dirty, patch)
        });
        let icons: Option<Vec<MapIcon>> = with_decorations.then(|| {
            self.decorations
                .iter()
                .filter(|(key, _)| {
                    server
                        .get_player_by_name(key)
                        .is_none_or(|other| player.can_see(&other.gameprofile.id))
                })
                .map(|(_, decoration)| decoration.icon())
                .collect()
        });
        player.try_send_client_packet(&CMapItemData {
            map_id: VarInt(id),
            scale: self.scale,
            tracking_position: self.tracking_position,
            locked: self.locked,
            icons: icons.as_deref(),
            data: colors.as_ref().map(|(dirty, patch)| MapPatch {
                columns: (dirty.max.0 + 1 - dirty.min.0) as u8,
                rows: (dirty.max.1 + 1 - dirty.min.1) as u8,
                x: dirty.min.0 as i8,
                z: dirty.min.1 as i8,
                data: patch,
            }),
        });
    }

    /// Vanilla `MapItem.update`.
    pub fn update(&mut self, player: &Player) {
        let world = player.world();
        if self.dimension != world.dimension.minecraft_name {
            return;
        }
        let has_ceiling = world.dimension.has_ceiling;
        let scale = 1 << self.scale;
        let position = player.position();
        let player_pixel = |position: f64, center: i32| {
            (position - f64::from(center)).floor() as i32 / scale + MAP_SIZE / 2
        };
        let player_x = player_pixel(position.x, self.center_x);
        let player_z = player_pixel(position.z, self.center_z);
        let radius = MAP_SIZE / scale / if has_ceiling { 2 } else { 1 };
        let holder = self.holding_player(player);
        holder.step = holder.step.wrapping_add(1);
        let step = holder.step & 15;

        let mut found_consecutive_changes = false;
        let mut chunk: Option<(Vector2<i32>, Option<SyncChunk>)> = None;
        for x in player_x - radius + 1..player_x + radius {
            if x & 15 != step && !found_consecutive_changes {
                continue;
            }
            found_consecutive_changes = false;
            if !(0..MAP_SIZE).contains(&x) {
                continue;
            }
            let mut previous_height = 0.0;
            for z in (player_z - radius - 1).max(-1)..(player_z + radius).min(MAP_SIZE) {
                let min_x = (self.center_x / scale + x - MAP_SIZE / 2) * scale;
                let min_z = (self.center_z / scale + z - MAP_SIZE / 2) * scale;
                let chunk_pos = Vector2::new(min_x >> 4, min_z >> 4);
                if chunk.as_ref().is_none_or(|(pos, _)| *pos != chunk_pos) {
                    let loaded = world.level.read_chunk_sync(&chunk_pos, Clone::clone);
                    chunk = Some((chunk_pos, loaded));
                }
                let Some((_, Some(chunk))) = &chunk else {
                    continue;
                };
                let area = if has_ceiling {
                    Area::ceiling(min_x, min_z)
                } else {
                    self.check_banners(&world, min_x, min_z, scale);
                    Area::new(&world, chunk, min_x, min_z, scale)
                };
                let is_odd = (x + z) & 1 != 0;
                let brightness = area.brightness(previous_height, scale, is_odd);
                previous_height = area.height;
                let distance = (x - player_x).pow(2) + (z - player_z).pow(2);
                let is_dithered = distance > (radius - 2) * (radius - 2);
                if z >= 0 && distance < radius * radius && (!is_dithered || is_odd) {
                    let color = area.color << 2 | brightness as u8;
                    found_consecutive_changes |= self.set_color(x as usize, z as usize, color);
                }
            }
        }
    }
}

fn read_scale(tag: Option<&NbtTag>) -> i8 {
    tag.and_then(NbtTag::extract_byte)
        .unwrap_or(0)
        .clamp(0, MAX_SCALE)
}

/// Resolves `minecraft:map_post_processing` (`MapItem.onCraftedPostProcess`) on a crafted map stack.
pub fn resolve_map_post_processing(stack: &mut ItemStack, server: &Server) -> bool {
    use pumpkin_data::data_component::DataComponent;
    use pumpkin_data::data_component_impl::{MapPostProcessing, MapPostProcessingImpl};

    let Some(post) = stack
        .get_data_component::<MapPostProcessingImpl>()
        .and_then(|p| p.processing)
    else {
        return false;
    };
    stack
        .patch
        .retain(|(id, _)| *id != DataComponent::MapPostProcessing);
    let original = stack
        .get_data_component::<MapIdImpl>()
        .and_then(|map| server.map_manager.get_map(map.id));
    if let Some(original) = original {
        let map = {
            let original = original.lock().unwrap_or_else(PoisonError::into_inner);
            match post {
                MapPostProcessing::Scale => original.scaled(),
                MapPostProcessing::Lock => original.locked(),
            }
        };
        let new_id = server.create_map(map);
        stack.set_data_component(MapIdImpl { id: new_id });
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const OVERWORLD: &str = "minecraft:overworld";

    fn map_at(x: f64, z: f64, scale: i8) -> MapData {
        MapData::create_fresh(OVERWORLD, x, z, scale, true, false)
    }

    fn lock(map: &SharedMap) -> std::sync::MutexGuard<'_, MapData> {
        map.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[test]
    fn maps_have_the_center_of_vanilla() {
        // The results of `createFresh` and `scaled` in the 26.3 server.
        for (x, z, scale, center, zoomed_out) in [
            (0.0, 0.0, 0, (0, 0), (64, 64)),
            (-65.0, 63.0, 0, (-128, 0), (-192, 64)),
            (-64.0, 64.0, 0, (0, 128), (64, 64)),
            (-65.0, 63.0, 2, (-320, 192), (-576, 448)),
            (1000.0, -2000.0, 0, (1024, -2048), (1088, -1984)),
            (1000.0, -2000.0, 3, (1472, -1600), (960, -1088)),
            (1000.0, -2000.0, 4, (960, -1088), (960, -1088)),
        ] {
            let map = map_at(x, z, scale);
            assert_eq!((map.center_x, map.center_z), center, "{x} {z} {scale}");
            let scaled = map.scaled();
            assert_eq!((scaled.center_x, scaled.center_z), zoomed_out);
            assert_eq!(scaled.scale, (scale + 1).min(4));
        }
    }

    #[test]
    fn a_marker_beyond_the_map_needs_unlimited_tracking() {
        let mut map = map_at(0.0, 0.0, 2);
        let shown = |map: &mut MapData, x, z| {
            let target = &MapDecorationType::TARGET_X;
            map.add_decoration(target, None, "+".to_string(), (x, z), 180.0, None);
            let marker = map.decorations.get("+");
            marker.map(|marker| (marker.x, marker.z, marker.rotation))
        };
        // The center is 192 192, and each pixel is 4 blocks.
        assert_eq!(shown(&mut map, 212.0, 152.0), Some((10, -19, 8)));
        assert_eq!(shown(&mut map, 1000.0, 192.0), None);
        map.unlimited_tracking = true;
        assert_eq!(shown(&mut map, 1000.0, 192.0), Some((127, 0, 8)));
    }

    #[test]
    fn a_save_keeps_what_this_server_does_not_know() -> Result<(), WorldInfoError> {
        let folder = tempfile::tempdir()?;
        let file = MapManager::new(folder.path()).file(7);
        let mut marker = NbtCompound::new();
        put_pos(&mut marker, &BlockPos::new(1, 2, 3));
        marker.put_string("color", "red".to_string());
        let markers = vec![NbtTag::Compound(marker)];
        let frame = MapFrame::new(BlockPos::new(4, 5, 6), BlockDirection::West, 12);
        update_saved_data(&file, MAXIMUM_SUPPORTED_WORLD_DATA_VERSION, |data| {
            map_at(0.0, 0.0, 1).write_nbt(data);
            data.put_list(BANNERS, markers.clone());
            data.put_list(FRAMES, vec![frame.to_nbt()]);
            data.put_long("UUIDMost", 5);
        })?;
        let written = load_saved_data(&file)?;
        // Like in vanilla, fields that have their default are left out.
        assert_eq!(written.get("locked"), None);

        let maps = MapManager::new(folder.path());
        let map = maps.get_map(7).ok_or_else(|| not_found(7))?;
        maps.save(8)?;
        assert_eq!(load_saved_data(&file)?, written);

        lock(&map).set_color(3, 5, 200);
        let locked = lock(&map).locked();
        maps.create_map(8, locked);
        maps.save(9)?;
        let changed = load_saved_data(&file)?;
        assert_ne!(changed.get(COLORS), written.get(COLORS));
        for name in [BANNERS, FRAMES, "UUIDMost", "xCenter", "scale"] {
            assert_eq!(changed.get(name), written.get(name), "{name}");
        }

        // The copy has the banners, but not the frames.
        let copy = load_saved_data(&maps.file(8))?;
        assert_eq!(copy.get_bool("locked"), Some(true));
        assert_eq!(copy.get(COLORS), changed.get(COLORS));
        assert_eq!(copy.get_list(BANNERS), Some(&markers[..]));
        assert_eq!(copy.get(FRAMES), None);
        Ok(())
    }

    fn not_found(id: i32) -> WorldInfoError {
        WorldInfoError::DeserializationError(format!("map {id} is missing"))
    }

    #[test]
    fn a_damaged_map_is_set_aside_and_its_id_is_not_used_again() -> Result<(), WorldInfoError> {
        let folder = tempfile::tempdir()?;
        let maps = MapManager::new(folder.path());
        maps.create_map(0, map_at(0.0, 0.0, 0));
        maps.save(1)?;
        std::fs::write(maps.file(0), b"damaged")?;

        let maps = MapManager::new(folder.path());
        assert!(maps.is_taken(0));
        assert!(maps.get_map(0).is_none());
        assert_eq!(maps.load_next_id()?, 1);
        maps.save(1)?;
        let files = std::fs::read_dir(&maps.folder)?;
        let kept = files
            .filter_map(Result::ok)
            .any(|file| std::fs::read(file.path()).is_ok_and(|content| content == b"damaged"));
        assert!(kept);
        Ok(())
    }

    /// Some programs lock a file while they read it.
    #[cfg(windows)]
    #[test]
    fn a_map_that_is_locked_when_it_is_needed_is_not_replaced() -> Result<(), WorldInfoError> {
        use std::os::windows::fs::OpenOptionsExt;

        let folder = tempfile::tempdir()?;
        let maps = MapManager::new(folder.path());
        maps.create_map(0, map_at(0.0, 0.0, 0));
        maps.save(1)?;
        let saved = std::fs::read(maps.file(0))?;

        let maps = MapManager::new(folder.path());
        let mut options = std::fs::OpenOptions::new();
        let locked = options.read(true).share_mode(0).open(maps.file(0))?;
        assert!(maps.get_map(0).is_none());
        drop(locked);
        assert!(maps.is_taken(0));
        maps.save(1)?;
        assert_eq!(std::fs::read(maps.file(0))?, saved);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn a_map_that_could_not_be_written_is_written_by_the_next_save() -> Result<(), WorldInfoError> {
        use std::os::windows::fs::OpenOptionsExt;

        let folder = tempfile::tempdir()?;
        let maps = MapManager::new(folder.path());
        maps.create_map(0, map_at(0.0, 0.0, 0));
        maps.save(1)?;
        let map = maps.get_map(0).ok_or_else(|| not_found(0))?;
        lock(&map).set_color(0, 0, 9);

        let mut options = std::fs::OpenOptions::new();
        let locked = options.read(true).share_mode(0).open(maps.file(0))?;
        assert!(maps.save(1).is_err());
        drop(locked);
        maps.save(1)?;
        let colors = load_saved_data(&maps.file(0))?;
        assert_eq!(colors.get_byte_array(COLORS).map(|c| c[0]), Some(9));
        Ok(())
    }
}
