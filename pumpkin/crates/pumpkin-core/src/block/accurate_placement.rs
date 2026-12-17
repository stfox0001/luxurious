//! Accurate block placement for schematic mods (Litematica, Tweakeroo, printers).
//!
//! The mods add a number to the x part of the click position, which is between 0 and 1 for a
//! normal click. The number names the wanted facing and some other properties. The block is placed
//! as usual first, then the properties a player could also reach by hand are set from the number.

use std::sync::Arc;

use pumpkin_config::{BuildingToolsConfig, PlacementProtocol};
use pumpkin_data::block_properties::{BellAttachment, BellLikeProperties, HorizontalFacing};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockState, BlockStateId, HorizontalFacingExt};
use pumpkin_protocol::java::server::play::SUseItemOn;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::world::BlockAccessor;

use crate::block::blocks::{bed, chests, doors};
use crate::block::registry::BlockRegistry;
use crate::entity::player::Player;
use crate::server::Server;
use crate::world::World;

/// The order of `Direction.get3DDataValue`.
const DIRECTIONS: [&str; 6] = ["down", "up", "north", "south", "west", "east"];
const AXES: [&str; 3] = ["x", "y", "z"];
const FACES: [&str; 3] = ["wall", "floor", "ceiling"];
/// Far above any number the mods send, and still exact in an `f32`.
const MAX_CURSOR: f32 = 65_536.0;

/// The number a schematic mod put into a click.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AccurateClick {
    value: u32,
    cursor_x: f32,
    protocol: PlacementProtocol,
}

impl AccurateClick {
    /// `None` for a normal click, and when the config turns the feature off.
    #[must_use]
    pub fn read(cursor_x: f32, config: &BuildingToolsConfig) -> Option<Self> {
        // A NaN fails the range test as well.
        if !config.accurate_placement || !(2.0..MAX_CURSOR).contains(&cursor_x) {
            return None;
        }
        // The client adds the block position as a double and the packet holds a float.
        let value = (cursor_x + 0.001) as u32 - 2;
        // Every number is even, so an odd one is a click on the far edge (x = 1).
        let cursor_x = (cursor_x - 2.0 - (value & !1) as f32).clamp(0.0, 1.0);
        Some(Self {
            value,
            cursor_x,
            protocol: config.protocol,
        })
    }

    /// The click as the player made it, without the number.
    #[must_use]
    pub const fn plain(&self, click: &SUseItemOn) -> SUseItemOn {
        SUseItemOn {
            hand: click.hand,
            position: click.position,
            face: click.face,
            cursor_pos: self.plain_cursor(click.cursor_pos),
            inside_block: click.inside_block,
            is_against_world_border: click.is_against_world_border,
            sequence: click.sequence,
        }
    }

    #[must_use]
    pub const fn plain_cursor(&self, cursor: Vector3<f32>) -> Vector3<f32> {
        Vector3::new(self.cursor_x, cursor.y, cursor.z)
    }

    /// The state the click asks for, from the state a normal placement gives. Whether it fits at
    /// the position is up to [`Self::fit`].
    #[must_use]
    pub fn apply(&self, normal: BlockStateId) -> BlockStateId {
        match self.protocol {
            PlacementProtocol::V2 => self.apply_v2(normal),
            PlacementProtocol::V3 => self.apply_v3(normal),
        }
    }

    fn apply_v2(&self, normal: BlockStateId) -> BlockStateId {
        let code = self.value / 2;
        let (low, extra) = (code & 15, code & !15);
        let mut state = with_direction(normal, low);
        if value_of(normal, "facing").is_none() && value_of(normal, "axis").is_some() {
            state = with_value(state, "axis", AXES[low as usize % 3]).unwrap_or(state);
        }

        let block = state.to_block();
        let more = if block == &Block::REPEATER {
            // 0 = the mod does not send a delay. Delays above 4 do not exist.
            with_value(state, "delay", &(extra / 16).to_string())
        } else if extra != 16 {
            None
        } else if block == &Block::COMPARATOR {
            with_value(state, "mode", "subtract")
        } else if value_of(state, "half") == Some("bottom") {
            with_value(state, "half", "top")
        } else if value_of(state, "type") == Some("bottom") {
            with_value(state, "type", "top")
        } else {
            None
        };
        more.unwrap_or(state)
    }

    fn apply_v3(&self, normal: BlockStateId) -> BlockStateId {
        // The lowest bit is spare, then come three bits for the facing if the block has one.
        let mut bits = self.value >> 1;
        // For a standing sign, head or banner the same bits are the rotation.
        let mut state = if value_of(normal, "rotation").is_some() {
            normal
        } else {
            with_direction(normal, bits & 7)
        };
        if value_of(state, "facing").is_some() {
            bits >>= 3;
        }
        let block = state.to_block();
        for name in names_sent_by_v3(state) {
            let values = values_of(block, name);
            let width = values.len().next_power_of_two().trailing_zeros();
            let index = (bits & ((1 << width) - 1)) as usize;
            // Like the sender, an unknown value uses up no bits.
            let Some(value) = values.get(index) else {
                continue;
            };
            bits >>= width;
            if can_be_set_by_hand(state, name, value) {
                state = with_value(state, name, value).unwrap_or(state);
            }
        }
        state
    }

    /// The state to place at `pos`, or `None` when the wanted one cannot be there.
    #[expect(clippy::too_many_arguments)]
    pub fn fit(
        &self,
        registry: &BlockRegistry,
        server: &Server,
        world: &Arc<World>,
        player: &Player,
        pos: &BlockPos,
        click: &SUseItemOn,
        placed: &Block,
        normal: BlockStateId,
    ) -> Option<BlockStateId> {
        let mut state = self.apply(normal);
        if self.protocol == PlacementProtocol::V2
            && let Some(clicked) = with_clicked_face(state, click.cursor_pos)
        {
            state = clicked;
        }
        let block = state.to_block();
        let exact = self.protocol == PlacementProtocol::V3;

        if checks_own_room(block) {
            return bed::has_room(world, pos, state).then_some(state);
        }
        if state == normal && !exact {
            return Some(state);
        }
        if chests::is_chest(block) {
            state = chests::accurate_state(world, player, pos, placed, normal, state, exact);
        } else if block.has_tag(&tag::Block::MINECRAFT_DOORS) {
            if !exact {
                state = doors::with_natural_hinge(world, pos, click, state);
            }
        } else if block.has_tag(&tag::Block::MINECRAFT_STAIRS) || block == &Block::REPEATER {
            // The stair shape and the repeater lock follow from the neighbours and the facing.
            state = world.update_from_neighbor_shapes(state, pos);
        } else if block == &Block::BELL {
            state = with_bell_walls(&**world, pos, state);
        }

        let survives = |state: BlockStateId| {
            registry.can_place_at(
                Some(server),
                Some(world),
                &**world,
                None,
                state.to_block(),
                BlockState::from_id(state),
                pos,
                None,
                None,
            )
        };
        if state == normal || survives(state) {
            return Some(state);
        }
        if !exact && value_of(state, "face").is_some() {
            return FACES
                .iter()
                .filter_map(|face| with_value(state, "face", face))
                .find(|state| survives(*state));
        }
        None
    }
}

/// A bell between two walls needs both of them, otherwise it hangs on one.
fn with_bell_walls(world: &dyn BlockAccessor, pos: &BlockPos, state: BlockStateId) -> BlockStateId {
    let props = BellLikeProperties::from_state_id(state);
    let sturdy = |side: HorizontalFacing| {
        world.is_face_sturdy_at(
            &pos.offset(side.to_offset()),
            side.opposite().to_block_direction(),
        )
    };
    if props.attachment != BellAttachment::DoubleWall
        || (sturdy(props.facing) && sturdy(props.facing.opposite()))
    {
        return state;
    }
    with_value(state, "attachment", "single_wall").unwrap_or(state)
}

/// Whether the block is a bed, whose normal room check follows the player's look.
#[must_use]
pub fn checks_own_room(block: &Block) -> bool {
    block.has_tag(&tag::Block::MINECRAFT_BEDS)
}

/// Whether a lever, button or grindstone is on the wall, floor or ceiling. Version 2 does not say
/// it, but the player clicked the outline of the schematic's block. `None` when the cursor is on
/// none or several of the outlines.
fn with_clicked_face(state: BlockStateId, cursor: Vector3<f32>) -> Option<BlockStateId> {
    value_of(state, "face")?;
    let on = |at: f32, min: f64, max: f64| (min - 0.01..=max + 0.01).contains(&f64::from(at));
    let mut clicked = FACES
        .iter()
        .filter_map(|face| with_value(state, "face", face))
        .filter(|state| {
            BlockState::from_id(*state)
                .get_block_outline_shapes()
                .any(|shape| {
                    on(cursor.x, shape.min.x, shape.max.x)
                        && on(cursor.y, shape.min.y, shape.max.y)
                        && on(cursor.z, shape.min.z, shape.max.z)
                })
        });
    let state = clicked.next()?;
    clicked.next().is_none().then_some(state)
}

/// Sets the facing from its number: 0 to 5 is a direction, 6 the opposite of the normal one. A
/// facing the block does not have changes nothing.
fn with_direction(state: BlockStateId, number: u32) -> BlockStateId {
    if let Some(current) = value_of(state, "facing") {
        let wanted = if number == 6 {
            DIRECTIONS
                .iter()
                .position(|direction| *direction == current)
                .map(|index| DIRECTIONS[index ^ 1])
        } else {
            DIRECTIONS.get(number as usize).copied()
        };
        return wanted
            .and_then(|facing| with_value(state, "facing", facing))
            .unwrap_or(state);
    }
    // A standing torch, sign or head has no facing: the schematic has the wall one here.
    if (2..=5).contains(&number)
        && value_of(state, "axis").is_none()
        && let Some(wall) = wall_block(state.to_block())
    {
        // Everything else, water above all, stays as the normal placement made it.
        let wall = state
            .to_block()
            .properties(state)
            .map_or_else(Vec::new, |props| props.to_props())
            .iter()
            .fold(wall.default_state.id, |wall, p| {
                with_value(wall, p.key().to_str(), p.value_str()).unwrap_or(wall)
            });
        return with_value(wall, "facing", DIRECTIONS[number as usize]).unwrap_or(state);
    }
    state
}

fn wall_block(block: &Block) -> Option<&'static Block> {
    let name = block.name;
    if name.contains("wall_") {
        return None;
    }
    let kind = [
        "hanging_sign",
        "coral_fan",
        "torch",
        "sign",
        "banner",
        "skull",
        "head",
    ]
    .into_iter()
    .find(|kind| name.ends_with(kind))?;
    let start = name.strip_suffix(kind)?;
    Block::from_name(&if kind == "coral_fan" {
        format!("{start}coral_wall_fan")
    } else {
        format!("{start}wall_{kind}")
    })
}

/// The properties version 3 has bits for (Litematica 0.25.3), in the order of the bits.
fn names_sent_by_v3(state: BlockStateId) -> Vec<&'static str> {
    let block = state.to_block();
    let mut names: Vec<&'static str> = block.properties(state).map_or_else(Vec::new, |props| {
        props.to_props().iter().map(|p| p.key().to_str()).collect()
    });
    names.retain(|name| match *name {
        // The halves of doors and tall plants are another property with the same name.
        "half" => matches!(value_of(state, name), Some("top" | "bottom")),
        "mode" => block == &Block::COMPARATOR,
        "type" => chests::is_chest(block) || block.has_tag(&tag::Block::MINECRAFT_SLABS),
        "attachment" | "axis" | "bites" | "copper_golem_pose" | "delay" | "face" | "hinge"
        | "inverted" | "note" | "open" | "orientation" | "rotation" | "shape" => true,
        _ => false,
    });
    names.sort_unstable();
    names
}

/// Whether a player could reach this value by placing and clicking.
fn can_be_set_by_hand(state: BlockStateId, name: &str, value: &str) -> bool {
    let block = state.to_block();
    match name {
        // A barrel is only open while somebody looks into it, and iron needs redstone.
        "open" => {
            block != &Block::BARREL && block != &Block::IRON_DOOR && block != &Block::IRON_TRAPDOOR
        }
        // Stairs follow their neighbours, and so do curves and slopes of rails.
        "shape" => matches!(value, "north_south" | "east_west"),
        // A double slab costs two items.
        "type" => value != "double" && value_of(state, name) != Some("double"),
        _ => true,
    }
}

/// The value of a property of `state`, by name.
fn value_of(state: BlockStateId, name: &str) -> Option<&'static str> {
    state
        .to_block()
        .properties(state)?
        .to_props()
        .iter()
        .find(|p| p.key().to_str() == name)
        .map(|p| p.value_str())
}

/// All values of a property in vanilla's order: numbers going up, `false` before `true`, names as
/// they are declared.
fn values_of(block: &Block, name: &str) -> Vec<&'static str> {
    let mut values: Vec<&'static str> = Vec::new();
    for state in block.states {
        if let Some(value) = value_of(state.id, name)
            && !values.contains(&value)
        {
            values.push(value);
        }
    }
    if values.contains(&"true") {
        values.sort_unstable();
    } else if values.iter().all(|value| value.parse::<u32>().is_ok()) {
        values.sort_by_key(|value| value.parse::<u32>().unwrap_or(0));
    }
    values
}

/// `state` with one property changed, `None` when the block does not have that value.
fn with_value(state: BlockStateId, name: &str, value: &str) -> Option<BlockStateId> {
    let block = state.to_block();
    let mut props = block.properties(state)?.to_props();
    let slot = props.iter_mut().find(|p| p.key().to_str() == name)?;
    *slot = block.states.iter().find_map(|candidate| {
        block
            .properties(candidate.id)?
            .to_props()
            .into_iter()
            .find(|p| p.key().to_str() == name && p.value_str() == value)
    })?;
    Some(block.from_properties(&props).to_state_id(block))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::blocks::coral::coral_fan::CoralFanBlock;
    use crate::block::blocks::redstone::redstone_torch::RedstoneTorchBlock;
    use crate::block::{BlockBehaviour, CanPlaceAtArgs};

    fn config(protocol: PlacementProtocol) -> BuildingToolsConfig {
        BuildingToolsConfig {
            protocol,
            ..BuildingToolsConfig::default()
        }
    }

    fn state(block: &Block, props: &[(&str, &str)]) -> BlockStateId {
        props
            .iter()
            .fold(block.default_state.id, |state, (name, value)| {
                with_value(state, name, value)
                    .unwrap_or_else(|| panic!("{} has no {name}={value}", block.name))
            })
    }

    /// What a client sends for `code` when it clicked at `rel`.
    fn v2(code: u32, rel: f32) -> AccurateClick {
        AccurateClick::read(
            rel + 2.0 + 2.0 * code as f32,
            &config(PlacementProtocol::V2),
        )
        .unwrap()
    }

    fn direction(name: &str) -> u32 {
        DIRECTIONS.iter().position(|d| *d == name).unwrap() as u32
    }

    /// The sender's side of version 3.
    fn v3(wanted: BlockStateId) -> AccurateClick {
        let (mut value, mut shift) = (0u32, 1);
        if let Some(facing) = value_of(wanted, "facing") {
            value |= direction(facing) << shift;
            shift += 3;
        }
        for name in names_sent_by_v3(wanted) {
            let values = values_of(wanted.to_block(), name);
            let index = values
                .iter()
                .position(|v| Some(*v) == value_of(wanted, name))
                .unwrap();
            value |= (index as u32) << shift;
            shift += values.len().next_power_of_two().trailing_zeros();
        }
        AccurateClick::read(2.5 + value as f32, &config(PlacementProtocol::V3)).unwrap()
    }

    #[test]
    fn normal_and_broken_clicks_are_not_accurate() {
        let on = config(PlacementProtocol::V2);
        for x in [
            0.0,
            0.5,
            1.0,
            1.999,
            -3.0,
            -0.001,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            1.0e9,
            MAX_CURSOR,
        ] {
            assert_eq!(AccurateClick::read(x, &on), None, "{x}");
        }
        let off = BuildingToolsConfig {
            accurate_placement: false,
            ..on
        };
        assert_eq!(AccurateClick::read(6.5, &off), None);
    }

    #[test]
    fn the_players_cursor_is_kept() {
        for code in [0, 1, 5, 6, 16 + 2, 16 * 4 + 5] {
            for rel in [0.0, 0.25, 0.5, 0.998, 1.0] {
                let click = v2(code, rel);
                assert_eq!(click.value / 2, code, "{code} {rel}");
                assert!((click.cursor_x - rel).abs() < 1.0e-3, "{code} {rel}");
            }
        }
        // A float that came out a little too small.
        let click = AccurateClick::read(11.999_9, &config(PlacementProtocol::V2)).unwrap();
        assert_eq!(click.value / 2, 5);
    }

    /// Every facing of every machine block, from every state a normal placement could give.
    #[test]
    fn v2_sets_every_facing() {
        for block in [
            &Block::REPEATER,
            &Block::COMPARATOR,
            &Block::OBSERVER,
            &Block::PISTON,
            &Block::STICKY_PISTON,
            &Block::HOPPER,
            &Block::DISPENSER,
            &Block::DROPPER,
            &Block::OAK_STAIRS,
            &Block::OAK_TRAPDOOR,
            &Block::IRON_TRAPDOOR,
            &Block::OAK_DOOR,
            &Block::STONE_BUTTON,
            &Block::LEVER,
            &Block::WHITE_GLAZED_TERRACOTTA,
            &Block::CHEST,
            &Block::TRAPPED_CHEST,
            &Block::FURNACE,
            &Block::BARREL,
            &Block::LECTERN,
            &Block::WALL_TORCH,
            &Block::OAK_FENCE_GATE,
            &Block::SHULKER_BOX,
            &Block::RED_BED,
        ] {
            let facings = values_of(block, "facing");
            assert!(facings.len() >= 4, "{}", block.name);
            for normal in &facings {
                let opposite = DIRECTIONS[direction(normal) as usize ^ 1];
                let normal = state(block, &[("facing", normal)]);
                for wanted in &facings {
                    let got = v2(direction(wanted), 0.5).apply(normal);
                    assert_eq!(got, state(block, &[("facing", wanted)]), "{}", block.name);
                }
                let wanted = if facings.contains(&opposite) {
                    state(block, &[("facing", opposite)])
                } else {
                    normal
                };
                assert_eq!(v2(6, 0.5).apply(normal), wanted, "{} opposite", block.name);
                // Not a facing.
                for code in 7..16 {
                    assert_eq!(v2(code, 0.5).apply(normal), normal);
                }
            }
        }
    }

    type Case<'a> = (&'a Block, u32, &'a [(&'a str, &'a str)]);

    #[test]
    fn v2_sets_the_other_properties() {
        let table: &[Case<'_>] = &[
            (
                &Block::REPEATER,
                5 + 16,
                &[("facing", "east"), ("delay", "1")],
            ),
            (
                &Block::REPEATER,
                2 + 32,
                &[("facing", "north"), ("delay", "2")],
            ),
            (
                &Block::REPEATER,
                3 + 48,
                &[("facing", "south"), ("delay", "3")],
            ),
            (
                &Block::REPEATER,
                4 + 64,
                &[("facing", "west"), ("delay", "4")],
            ),
            (&Block::REPEATER, 5 + 80, &[("facing", "east")]),
            (
                &Block::COMPARATOR,
                4 + 16,
                &[("facing", "west"), ("mode", "subtract")],
            ),
            (&Block::COMPARATOR, 4, &[("facing", "west")]),
            (
                &Block::STONE_STAIRS,
                5 + 16,
                &[("facing", "east"), ("half", "top")],
            ),
            (
                &Block::IRON_TRAPDOOR,
                3 + 16,
                &[("facing", "south"), ("half", "top")],
            ),
            (&Block::STONE_SLAB, 16, &[("type", "top")]),
            (&Block::OAK_LOG, 0, &[("axis", "x")]),
            (&Block::OAK_LOG, 1, &[("axis", "y")]),
            (&Block::OAK_LOG, 2, &[("axis", "z")]),
            (&Block::QUARTZ_PILLAR, 2, &[("axis", "z")]),
            (&Block::IRON_CHAIN, 0, &[("axis", "x")]),
            // Nothing in version 2 for these.
            (&Block::RAIL, 5, &[]),
            (&Block::STONE, 5 + 16, &[]),
        ];
        for (block, code, wanted) in table {
            let got = v2(*code, 0.5).apply(block.default_state.id);
            assert_eq!(got, state(block, wanted), "{} {code}", block.name);
        }
    }

    #[test]
    fn a_standing_block_becomes_the_wall_block() {
        for (standing, wall) in [
            (&Block::TORCH, &Block::WALL_TORCH),
            (&Block::REDSTONE_TORCH, &Block::REDSTONE_WALL_TORCH),
            (&Block::SOUL_TORCH, &Block::SOUL_WALL_TORCH),
            (&Block::OAK_SIGN, &Block::OAK_WALL_SIGN),
            (&Block::OAK_HANGING_SIGN, &Block::OAK_WALL_HANGING_SIGN),
            (&Block::SKELETON_SKULL, &Block::SKELETON_WALL_SKULL),
            (&Block::CREEPER_HEAD, &Block::CREEPER_WALL_HEAD),
            (&Block::WHITE_BANNER, &Block::WHITE_WALL_BANNER),
            (&Block::TUBE_CORAL_FAN, &Block::TUBE_CORAL_WALL_FAN),
        ] {
            let got = v2(5, 0.5).apply(standing.default_state.id);
            assert_eq!(got, state(wall, &[("facing", "east")]), "{}", standing.name);
        }
    }

    #[test]
    fn the_clicked_outline_tells_the_face() {
        let cursor = Vector3::new;
        for (block, facing, face, at) in [
            (
                &Block::STONE_BUTTON,
                "east",
                "wall",
                cursor(0.125, 0.5, 0.5),
            ),
            (
                &Block::STONE_BUTTON,
                "east",
                "floor",
                cursor(0.5, 0.125, 0.5),
            ),
            (
                &Block::STONE_BUTTON,
                "north",
                "ceiling",
                cursor(0.5, 0.875, 0.5),
            ),
            (&Block::LEVER, "south", "wall", cursor(0.5, 0.5, 0.375)),
            (&Block::LEVER, "west", "floor", cursor(0.5, 0.375, 0.5)),
        ] {
            for normal in FACES {
                let normal = state(block, &[("facing", facing), ("face", normal)]);
                let wanted = state(block, &[("facing", facing), ("face", face)]);
                assert_eq!(
                    with_clicked_face(normal, at),
                    Some(wanted),
                    "{}",
                    block.name
                );
            }
        }
        // In the air next to the button, and a block without faces.
        let button = Block::STONE_BUTTON.default_state.id;
        assert_eq!(with_clicked_face(button, cursor(0.9, 0.3, 0.1)), None);
        let piston = Block::PISTON.default_state.id;
        assert_eq!(with_clicked_face(piston, cursor(0.5, 1.0, 0.5)), None);
    }

    #[test]
    fn the_wall_block_keeps_water_and_power() {
        for (block, name) in [
            (&Block::TUBE_CORAL_FAN, "waterlogged"),
            (&Block::DEAD_TUBE_CORAL_FAN, "waterlogged"),
            (&Block::OAK_SIGN, "waterlogged"),
            (&Block::OAK_HANGING_SIGN, "waterlogged"),
            (&Block::SKELETON_SKULL, "powered"),
            (&Block::PLAYER_HEAD, "powered"),
        ] {
            for value in ["true", "false"] {
                let wall = v2(direction("east"), 0.5).apply(state(block, &[(name, value)]));
                assert_ne!(wall.to_block(), block);
                assert_eq!(value_of(wall, "facing"), Some("east"), "{}", block.name);
                assert_eq!(value_of(wall, name), Some(value), "{}", block.name);
            }
        }
    }

    /// Stone at the given places, air everywhere else.
    struct Stones(Vec<BlockPos>);

    impl BlockAccessor for Stones {
        fn get_block(&self, position: &BlockPos) -> &'static Block {
            self.get_block_state_id(position).to_block()
        }
        fn get_block_state(&self, position: &BlockPos) -> &'static BlockState {
            BlockState::from_id(self.get_block_state_id(position))
        }
        fn get_block_state_id(&self, position: &BlockPos) -> BlockStateId {
            if self.0.contains(position) {
                Block::STONE.default_state.id
            } else {
                BlockStateId::AIR
            }
        }
        fn get_block_and_state(
            &self,
            position: &BlockPos,
        ) -> (&'static Block, &'static BlockState) {
            (self.get_block(position), self.get_block_state(position))
        }
    }

    /// A floor and a wall on another side do not hold a block on this side's wall.
    #[test]
    fn wall_torch_and_coral_fan_need_the_wall_behind_them() {
        let pos = BlockPos::new(0, 1, 0);
        let survives = |behaviour: &dyn BlockBehaviour, state: BlockStateId, stones: &Stones| {
            behaviour.can_place_at(CanPlaceAtArgs {
                server: None,
                world: None,
                block_accessor: stones,
                block: state.to_block(),
                state: BlockState::from_id(state),
                position: &pos,
                direction: None,
                player: None,
                use_item_on: None,
            })
        };
        let floor_and_north = Stones(vec![BlockPos::new(0, 0, 0), BlockPos::new(0, 1, -1)]);
        let north = Stones(vec![BlockPos::new(0, 1, -1)]);
        let blocks: [(&dyn BlockBehaviour, _, _); 2] = [
            (
                &RedstoneTorchBlock,
                &Block::REDSTONE_WALL_TORCH,
                &Block::REDSTONE_TORCH,
            ),
            (
                &CoralFanBlock,
                &Block::TUBE_CORAL_WALL_FAN,
                &Block::TUBE_CORAL_FAN,
            ),
        ];
        for (behaviour, wall, standing) in blocks {
            for facing in ["north", "south", "west", "east"] {
                let state = state(wall, &[("facing", facing)]);
                assert_eq!(
                    survives(behaviour, state, &floor_and_north),
                    facing == "south",
                    "{} {facing}",
                    wall.name
                );
            }
            let standing = standing.default_state.id;
            assert!(survives(behaviour, standing, &floor_and_north));
            assert!(!survives(behaviour, standing, &north));
        }
    }

    #[test]
    fn a_double_wall_bell_needs_both_walls() {
        let pos = BlockPos::new(0, 1, 0);
        let (north, south) = (BlockPos::new(0, 1, -1), BlockPos::new(0, 1, 1));
        let double = state(
            &Block::BELL,
            &[("facing", "north"), ("attachment", "double_wall")],
        );
        let single = state(
            &Block::BELL,
            &[("facing", "north"), ("attachment", "single_wall")],
        );
        let both = Stones(vec![north, south]);
        assert_eq!(with_bell_walls(&both, &pos, double), double);
        assert_eq!(with_bell_walls(&both, &pos, single), single);
        for one in [north, south] {
            assert_eq!(with_bell_walls(&Stones(vec![one]), &pos, double), single);
        }
    }

    /// Water, power and slab doubling always stay as the normal placement made them.
    #[test]
    fn state_a_player_cannot_set_is_never_changed() {
        for block in [
            &Block::REPEATER,
            &Block::COMPARATOR,
            &Block::OBSERVER,
            &Block::PISTON,
            &Block::HOPPER,
            &Block::DISPENSER,
            &Block::OAK_STAIRS,
            &Block::OAK_SLAB,
            &Block::OAK_TRAPDOOR,
            &Block::IRON_TRAPDOOR,
            &Block::OAK_DOOR,
            &Block::IRON_DOOR,
            &Block::LEVER,
            &Block::STONE_BUTTON,
            &Block::RAIL,
            &Block::POWERED_RAIL,
            &Block::BARREL,
            &Block::FURNACE,
            &Block::LECTERN,
            &Block::CRAFTER,
            &Block::OAK_LEAVES,
            &Block::CAMPFIRE,
            &Block::REDSTONE_LAMP,
        ] {
            let plain = block.default_state.id;
            for normal in [
                plain,
                with_value(plain, "waterlogged", "true").unwrap_or(plain),
                with_value(plain, "type", "double").unwrap_or(plain),
            ] {
                for (protocol, value) in [PlacementProtocol::V2, PlacementProtocol::V3]
                    .into_iter()
                    .flat_map(|protocol| (0..256).map(move |value| (protocol, value)))
                {
                    let click = AccurateClick::read(2.5 + value as f32, &config(protocol)).unwrap();
                    let got = click.apply(normal);
                    assert_eq!(got.to_block(), block);
                    for name in [
                        "waterlogged",
                        "powered",
                        "triggered",
                        "extended",
                        "enabled",
                        "lit",
                        "locked",
                        "has_book",
                        "crafting",
                        "persistent",
                    ] {
                        assert_eq!(value_of(got, name), value_of(normal, name));
                    }
                    let (before, after) = (value_of(normal, "type"), value_of(got, "type"));
                    assert_eq!(before == Some("double"), after == Some("double"));
                    if [&Block::BARREL, &Block::IRON_DOOR, &Block::IRON_TRAPDOOR].contains(&block) {
                        assert_eq!(value_of(got, "open"), Some("false"));
                    }
                }
            }
        }
    }

    /// Version 3 carries every property it can set, for every state of these blocks.
    #[test]
    fn v3_round_trip() {
        for block in [
            &Block::REPEATER,
            &Block::COMPARATOR,
            &Block::OBSERVER,
            &Block::PISTON,
            &Block::STICKY_PISTON,
            &Block::HOPPER,
            &Block::DISPENSER,
            &Block::DROPPER,
            &Block::OAK_STAIRS,
            &Block::OAK_SLAB,
            &Block::OAK_TRAPDOOR,
            &Block::OAK_DOOR,
            &Block::STONE_BUTTON,
            &Block::LEVER,
            &Block::RAIL,
            &Block::OAK_LOG,
            &Block::WHITE_GLAZED_TERRACOTTA,
            &Block::CHEST,
            &Block::FURNACE,
            &Block::OAK_SIGN,
            &Block::CRAFTER,
        ] {
            let normal = block.default_state.id;
            for wanted in block.states {
                let got = v3(wanted.id).apply(normal);
                let sent = names_sent_by_v3(wanted.id);
                for prop in block.properties(wanted.id).unwrap().to_props() {
                    let (name, value) = (prop.key().to_str(), prop.value_str());
                    let settable = (name == "facing" || sent.contains(&name))
                        && can_be_set_by_hand(normal, name, value);
                    let expected = if settable {
                        Some(value)
                    } else {
                        value_of(normal, name)
                    };
                    assert_eq!(value_of(got, name), expected, "{} {name}", block.name);
                }
            }
        }
    }

    /// The numbers Litematica works out, written down by hand.
    #[test]
    fn v3_known_numbers() {
        let read = |value: u32| {
            AccurateClick::read(2.5 + value as f32, &config(PlacementProtocol::V3)).unwrap()
        };
        // facing east = 5, delay 3 = index 2.
        assert_eq!(
            read((5 << 1) | (2 << 4)).apply(Block::REPEATER.default_state.id),
            state(&Block::REPEATER, &[("facing", "east"), ("delay", "3")])
        );
        // facing south = 3, half bottom = 1, open true = 1.
        assert_eq!(
            read((3 << 1) | (1 << 4) | (1 << 5)).apply(Block::OAK_TRAPDOOR.default_state.id),
            state(
                &Block::OAK_TRAPDOOR,
                &[("facing", "south"), ("half", "bottom"), ("open", "true")]
            )
        );
        // No facing: the axis follows the spare bit.
        assert_eq!(
            read(2 << 1).apply(Block::OAK_LOG.default_state.id),
            state(&Block::OAK_LOG, &[("axis", "z")])
        );
        // Note 17 of 25, after no facing (the instrument is not sent).
        assert_eq!(
            read(17 << 1).apply(Block::NOTE_BLOCK.default_state.id),
            state(&Block::NOTE_BLOCK, &[("note", "17")])
        );
    }
}
