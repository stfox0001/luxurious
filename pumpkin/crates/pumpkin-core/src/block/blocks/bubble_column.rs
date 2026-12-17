//! Vanilla `BubbleColumnBlock` plus the bubble column part of `LiquidBlock` (water).
//!
//! Vanilla 26.3: the water block schedules itself a 20 gt tick (`LiquidBlock.onPlace`,
//! `neighborChanged`, `updateShape(DOWN)`) when it is a full source above a block of the
//! `enables_bubble_column_*` tags. Its tick runs `BubbleColumnBlock.updateColumn`, which places
//! the whole column at once with flag 2. A bubble column schedules a 5 gt tick from
//! `updateShape`, and its tick runs `updateColumn` again (which also removes the column).

use std::sync::Arc;

use pumpkin_data::block_properties::BubbleColumnLikeProperties;
use pumpkin_data::fluid::Fluid;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::{Block, BlockDirection, BlockId, BlockStateId};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

use crate::block::{
    BlockBehaviour, BlockMetadata, GetStateForNeighborUpdateArgs, OnEntityCollisionArgs,
    OnNeighborUpdateArgs, OnScheduledTickArgs, PlacedArgs,
};
use crate::entity::{Entity, EntityBase};
use crate::world::World;
use pumpkin_data::particle::Particle;

/// `LiquidBlock.tryScheduleBubbleBlockColumn` delay.
const WATER_COLUMN_DELAY_TICKS: i32 = 20;
/// `BubbleColumnBlock.CHECK_PERIOD`.
const CHECK_PERIOD_TICKS: i32 = 5;
/// `WaterFluid.getTickDelay`.
const WATER_TICK_DELAY: i32 = 5;

const UPWARD_ACCELERATION: f64 = 0.06;
const UPWARD_MAX_SPEED: f64 = 0.7;
pub(crate) const SURFACE_UPWARD_ACCELERATION: f64 = 0.1;
const SURFACE_UPWARD_MAX_SPEED: f64 = 1.8;
const DOWNWARD_ACCELERATION: f64 = -0.03;
const DOWNWARD_MIN_SPEED: f64 = -0.3;

/// Handles both the bubble column and the bubble column part of the water block.
pub struct BubbleColumnBlock;

impl BlockMetadata for BubbleColumnBlock {
    fn ids() -> Box<[BlockId]> {
        [BlockId::BUBBLE_COLUMN, BlockId::WATER].into()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BubbleColumnKind {
    Upward,
    Downward,
}

/// The full water source block state (`water[level=0]`).
fn source_water_state() -> BlockStateId {
    Fluid::WATER
        .states
        .iter()
        .find(|state| state.is_still && state.is_source)
        .map_or(BlockStateId::new_or_air(0), |state| state.block_state_id)
}

fn bubble_column_state(kind: BubbleColumnKind) -> BlockStateId {
    BubbleColumnLikeProperties {
        r#drag: matches!(kind, BubbleColumnKind::Downward),
    }
    .to_state_id(&Block::BUBBLE_COLUMN)
}

fn kind_from_support(block: &Block) -> Option<BubbleColumnKind> {
    if block.has_tag(&tag::Block::MINECRAFT_ENABLES_BUBBLE_COLUMN_PUSH_UP) {
        Some(BubbleColumnKind::Upward)
    } else if block.has_tag(&tag::Block::MINECRAFT_ENABLES_BUBBLE_COLUMN_DRAG_DOWN) {
        Some(BubbleColumnKind::Downward)
    } else {
        None
    }
}

fn kind_from_state(state: BlockStateId) -> BubbleColumnKind {
    let props = BubbleColumnLikeProperties::from_state_id(state);
    if props.r#drag {
        BubbleColumnKind::Downward
    } else {
        BubbleColumnKind::Upward
    }
}

/// `LiquidBlock.shouldBubbleColumnOccupy`: a full source of a fluid in
/// `bubble_column_can_occupy`. For the water block that is only `water[level=0]`.
fn should_bubble_column_occupy(state: BlockStateId) -> bool {
    state == source_water_state()
        && Fluid::WATER.has_tag(&tag::Fluid::MINECRAFT_BUBBLE_COLUMN_CAN_OCCUPY)
}

/// `BubbleColumnBlock.canOccupy`: a bubble column, or a `LiquidBlock` holding a full source of a
/// `bubble_column_can_occupy` fluid. Waterlogged blocks and water plants are not liquid blocks.
fn can_occupy(state: BlockStateId) -> bool {
    state.to_block() == &Block::BUBBLE_COLUMN || should_bubble_column_occupy(state)
}

/// `BubbleColumnBlock.getColumnState`.
fn column_state(below_state: BlockStateId, occupy_state: BlockStateId) -> BlockStateId {
    if below_state.to_block() == &Block::BUBBLE_COLUMN {
        return below_state;
    }
    if let Some(kind) = kind_from_support(below_state.to_block()) {
        return bubble_column_state(kind);
    }
    if occupy_state.to_block() == &Block::BUBBLE_COLUMN {
        Block::WATER.default_state.id
    } else {
        occupy_state
    }
}

/// `BubbleColumnBlock.canSurvive`.
fn can_survive(world: &World, pos: &BlockPos) -> bool {
    let below = world.get_block_state_id(&pos.down()).to_block();
    below == &Block::BUBBLE_COLUMN || kind_from_support(below).is_some()
}

/// `BubbleColumnBlock.updateColumn`: fills (or clears) the column from `occupy_at` upwards in
/// one go, with flag 2. Stops at the first block that cannot hold a column, or at the first
/// block that already has the column state (`setBlock` returning false).
fn update_column(
    world: &Arc<World>,
    occupy_at: BlockPos,
    occupy_state: BlockStateId,
    below_state: BlockStateId,
) {
    if !can_occupy(occupy_state) {
        return;
    }
    let column = column_state(below_state, occupy_state);
    world.set_block_state(&occupy_at, column, BlockFlags::NOTIFY_LISTENERS);
    let mut pos = occupy_at.up();
    while world.is_in_build_limit(pos) && can_occupy(world.get_block_state_id(&pos)) {
        if world.set_block_state(&pos, column, BlockFlags::NOTIFY_LISTENERS) == column {
            return;
        }
        pos = pos.up();
    }
}

/// `LiquidBlock.tryScheduleBubbleBlockColumn`.
fn try_schedule_water_column(world: &World, pos: BlockPos, below_state: BlockStateId) {
    if kind_from_support(below_state.to_block()).is_some() {
        world.schedule_block_tick(
            &Block::WATER,
            pos,
            WATER_COLUMN_DELAY_TICKS,
            TickPriority::Normal,
        );
    }
}

/// The water block changed only its level. Vanilla runs `LiquidBlock.onPlace` for every state
/// change, so a source made by infinite water or a bucket over flowing water starts a column.
pub(crate) fn on_water_state_changed(world: &World, pos: &BlockPos, state: BlockStateId) {
    if should_bubble_column_occupy(state) {
        try_schedule_water_column(world, *pos, world.get_block_state_id(&pos.down()));
    }
}

fn bubble_column_vertical_velocity(
    current_y: f64,
    kind: BubbleColumnKind,
    at_surface: bool,
) -> f64 {
    match (kind, at_surface) {
        (BubbleColumnKind::Upward, true) => {
            (current_y + SURFACE_UPWARD_ACCELERATION).min(SURFACE_UPWARD_MAX_SPEED)
        }
        (BubbleColumnKind::Upward, false) => {
            (current_y + UPWARD_ACCELERATION).min(UPWARD_MAX_SPEED)
        }
        (BubbleColumnKind::Downward, _) => {
            (current_y + DOWNWARD_ACCELERATION).max(DOWNWARD_MIN_SPEED)
        }
    }
}

fn bubble_column_velocity(
    current: Vector3<f64>,
    kind: BubbleColumnKind,
    at_surface: bool,
) -> Vector3<f64> {
    Vector3::new(
        current.x,
        bubble_column_vertical_velocity(current.y, kind, at_surface),
        current.z,
    )
}

/// Pushes an entity in a bubble column. One at the top of the column gets the stronger push.
/// Vanilla: the top is where the block above has an empty collision shape and no fluid.
pub fn entity_inside(world: &World, pos: &BlockPos, state: BlockStateId, entity: &dyn EntityBase) {
    let drag_down = kind_from_state(state) == BubbleColumnKind::Downward;
    let above = world.get_block_state(&pos.up());
    if above.collision_shapes.is_empty() && !above.is_liquid() {
        entity.on_above_bubble_column(drag_down, pos);
    } else {
        entity.on_inside_bubble_column(drag_down);
    }
}

/// The regular entity push, capped at a maximum speed.
pub fn push_entity(entity: &Entity, drag_down: bool, at_surface: bool) {
    let kind = if drag_down {
        BubbleColumnKind::Downward
    } else {
        BubbleColumnKind::Upward
    };
    entity.velocity.store(bubble_column_velocity(
        entity.velocity.load(),
        kind,
        at_surface,
    ));
}

/// The push projectiles get: the same acceleration without the speed caps.
pub fn push_projectile(entity: &Entity, drag_down: bool, at_surface: bool) {
    let push = if drag_down {
        DOWNWARD_ACCELERATION
    } else if at_surface {
        SURFACE_UPWARD_ACCELERATION
    } else {
        UPWARD_ACCELERATION
    };
    let mut velocity = entity.velocity.load();
    velocity.y += push;
    entity.velocity.store(velocity);
}

/// Splash and bubble particles at the top of a bubble column.
pub fn send_bubble_column_particles(world: &World, pos: &BlockPos) {
    for _ in 0..2 {
        for (particle, offset_y, speed) in
            [(Particle::Splash, 0.0, 1.0), (Particle::Bubble, 0.01, 0.2)]
        {
            let at = Vector3::new(
                f64::from(pos.0.x) + rand::random::<f64>(),
                f64::from(pos.0.y + 1),
                f64::from(pos.0.z) + rand::random::<f64>(),
            );
            world.spawn_particle(at, Vector3::new(0.0, offset_y, 0.0), speed, 1, particle);
        }
    }
}

impl BlockBehaviour for BubbleColumnBlock {
    fn on_entity_collision(&self, args: OnEntityCollisionArgs<'_>) {
        {
            if args.block != &Block::BUBBLE_COLUMN {
                return;
            }

            entity_inside(args.world, args.position, args.state.id, args.entity);

            if let Some(player) = args.entity.get_player() {
                player.breath_manager.reset(player);
            }
        }
    }

    /// `LiquidBlock.onPlace` (the bubble column part). `BubbleColumnBlock` has no `onPlace`.
    fn placed(&self, args: PlacedArgs<'_>) {
        if args.block == &Block::WATER && should_bubble_column_occupy(args.state_id) {
            let below = args.world.get_block_state_id(&args.position.down());
            try_schedule_water_column(args.world, *args.position, below);
        }
    }

    /// `LiquidBlock.neighborChanged` (the bubble column part). `BubbleColumnBlock` has none.
    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if args.block != &Block::WATER {
            return;
        }
        let state = args.world.get_block_state_id(args.position);
        if should_bubble_column_occupy(state) {
            let below = args.world.get_block_state_id(&args.position.down());
            try_schedule_water_column(args.world, *args.position, below);
        }
    }

    /// `LiquidBlock.updateShape` / `BubbleColumnBlock.updateShape`. Neither changes the state.
    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if args.block == &Block::WATER {
            if args.direction == BlockDirection::Down && should_bubble_column_occupy(args.state_id)
            {
                try_schedule_water_column(args.world, *args.position, args.neighbor_state_id);
            }
        } else if args.block == &Block::BUBBLE_COLUMN {
            args.world.schedule_fluid_tick(
                &Fluid::WATER,
                *args.position,
                WATER_TICK_DELAY,
                TickPriority::Normal,
            );
            if !can_survive(args.world, args.position)
                || args.direction == BlockDirection::Down
                || (args.direction == BlockDirection::Up
                    && args.neighbor_state_id.to_block() != &Block::BUBBLE_COLUMN
                    && can_occupy(args.neighbor_state_id))
            {
                args.world.schedule_block_tick(
                    &Block::BUBBLE_COLUMN,
                    *args.position,
                    CHECK_PERIOD_TICKS,
                    TickPriority::Normal,
                );
            }
        }
        args.state_id
    }

    /// `LiquidBlock.tick` and `BubbleColumnBlock.tick`: both run `updateColumn`.
    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let state = args.world.get_block_state_id(args.position);
        let block = state.to_block();
        if block == &Block::WATER && !should_bubble_column_occupy(state) {
            return;
        }
        if block != &Block::WATER && block != &Block::BUBBLE_COLUMN {
            return;
        }
        let below = args.world.get_block_state_id(&args.position.down());
        update_column(args.world, *args.position, state, below);
    }
}

#[cfg(test)]
mod tests {
    use pumpkin_data::BlockStateId;
    use pumpkin_data::fluid::{Falling, FlowingFluidProperties, Level};

    use super::*;

    fn flowing_water_state() -> BlockStateId {
        FlowingFluidProperties {
            r#falling: Falling::False,
            r#level: Level::L1,
        }
        .to_state_id(&Fluid::FLOWING_WATER)
    }

    #[test]
    fn support_tags_map_to_expected_kinds() {
        assert_eq!(
            kind_from_support(&Block::SOUL_SAND),
            Some(BubbleColumnKind::Upward)
        );
        assert_eq!(
            kind_from_support(&Block::MAGMA_BLOCK),
            Some(BubbleColumnKind::Downward)
        );
        assert_eq!(kind_from_support(&Block::STONE), None);
    }

    #[test]
    fn source_water_is_the_default_water_state() {
        assert_eq!(source_water_state(), Block::WATER.default_state.id);
        assert!(should_bubble_column_occupy(Block::WATER.default_state.id));
        assert!(!should_bubble_column_occupy(flowing_water_state()));
    }

    #[test]
    fn only_bubble_columns_and_water_sources_can_be_occupied() {
        assert!(can_occupy(bubble_column_state(BubbleColumnKind::Upward)));
        assert!(can_occupy(source_water_state()));
        assert!(!can_occupy(flowing_water_state()));
        assert!(!can_occupy(BlockStateId::AIR));
        assert!(!can_occupy(Block::SEAGRASS.default_state.id));
        assert!(!can_occupy(Block::KELP.default_state.id));
    }

    #[test]
    fn column_state_follows_vanilla_get_column_state() {
        let up = bubble_column_state(BubbleColumnKind::Upward);
        let down = bubble_column_state(BubbleColumnKind::Downward);
        let water = source_water_state();
        assert_eq!(column_state(Block::SOUL_SAND.default_state.id, water), up);
        assert_eq!(
            column_state(Block::MAGMA_BLOCK.default_state.id, water),
            down
        );
        assert_eq!(column_state(up, water), up);
        assert_eq!(column_state(down, up), down);
        assert_eq!(column_state(Block::STONE.default_state.id, up), water);
        assert_eq!(column_state(Block::STONE.default_state.id, water), water);
    }
}

#[cfg(test)]
mod world_tests {
    //! VC-5: bubble columns form ~20 gt after the water sees soul sand or magma below it, all at
    //! once, and go away 5 gt after the support is gone.

    use std::sync::Arc;

    use pumpkin_data::game_rules::{GameRule, GameRuleValue};
    use pumpkin_data::{Block, BlockStateId, dimension::Dimension};
    use pumpkin_util::math::{position::BlockPos, vector2::Vector2};
    use pumpkin_world::world::BlockFlags;

    use super::{BubbleColumnKind, bubble_column_state, source_water_state};
    use crate::{server::Server, world::World};

    const X: i32 = 0;
    const Z: i32 = 0;
    const BOTTOM: i32 = 2;
    const TOP: i32 = 12;

    fn st(spec: &str) -> BlockStateId {
        let (name, props) = spec.split_once('[').unwrap_or((spec, ""));
        let block = Block::from_registry_key(name).expect("block");
        let mut id = block.default_state.id;
        for pair in props
            .trim_end_matches(']')
            .split(',')
            .filter(|p| !p.is_empty())
        {
            let (key, value) = pair.split_once('=').expect("key=value");
            let property = block.parse_property(key, value).expect("property");
            id = block.with_property(id, property).expect("property");
        }
        id
    }

    fn p(y: i32) -> BlockPos {
        BlockPos::new(X, y, Z)
    }

    /// Like `/setblock ... strict`.
    fn put(world: &Arc<World>, pos: BlockPos, state: BlockStateId) {
        world.set_block_state(
            &pos,
            state,
            BlockFlags::NOTIFY_LISTENERS
                | BlockFlags::UPDATE_KNOWN_SHAPE
                | BlockFlags::SKIP_DROPS
                | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK
                | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK,
        );
    }

    /// Like a plain `/setblock` (flag 3).
    fn set(world: &Arc<World>, pos: BlockPos, state: BlockStateId) {
        world.set_block_state(&pos, state, BlockFlags::NOTIFY_ALL);
    }

    async fn test_world() -> (tempfile::TempDir, Arc<Server>, Arc<World>) {
        let folder = tempfile::tempdir().expect("temp dir");
        let server = crate::entity::ai::test_support::server(&folder)
            .await
            .expect("server");
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        for (rule, value) in [
            (GameRule::RandomTickSpeed, GameRuleValue::Int(0)),
            (GameRule::SpawnMobs, GameRuleValue::Bool(false)),
            (GameRule::AdvanceWeather, GameRuleValue::Bool(false)),
        ] {
            assert!(world.set_game_rule(&rule, value));
        }
        {
            let mut forced = world
                .forced_chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for cx in -1..=1 {
                for cz in -1..=1 {
                    let chunk = Vector2::new(cx, cz);
                    world
                        .level
                        .loaded_chunks
                        .insert(chunk, pumpkin_world::chunk::ChunkData::empty_sync(cx, cz));
                    forced.insert(chunk);
                }
            }
        }
        (folder, server, world)
    }

    fn step(server: &Arc<Server>, ticks: usize) {
        for _ in 0..ticks {
            server.tick_rate_manager.tick();
            server.tick();
            server.update_tick_times(50_000_000);
        }
    }

    /// A glass tube from `BOTTOM` to `TOP + 1` with stone below, so the water cannot flow out.
    fn tube(world: &Arc<World>) {
        let glass = Block::GLASS.default_state.id;
        for y in BOTTOM - 1..=TOP + 1 {
            for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                put(world, BlockPos::new(X + dx, y, Z + dz), glass);
            }
        }
        put(world, p(BOTTOM - 1), Block::STONE.default_state.id);
    }

    fn fill_water(world: &Arc<World>, set_fn: fn(&Arc<World>, BlockPos, BlockStateId)) {
        for y in BOTTOM..=TOP {
            set_fn(world, p(y), source_water_state());
        }
    }

    fn count(world: &World, state: BlockStateId) -> usize {
        (BOTTOM..=TOP)
            .filter(|&y| world.get_block_state_id(&p(y)) == state)
            .count()
    }

    const CELLS: usize = (TOP - BOTTOM + 1) as usize;

    #[tokio::test(flavor = "multi_thread")]
    async fn soul_sand_under_water_makes_the_whole_column_after_20_ticks() {
        let (_folder, server, world) = test_world().await;
        tube(&world);
        fill_water(&world, put);
        set(&world, p(BOTTOM - 1), Block::SOUL_SAND.default_state.id);
        let up = bubble_column_state(BubbleColumnKind::Upward);
        step(&server, 19);
        assert_eq!(count(&world, up), 0, "no column before the 20 gt tick");
        step(&server, 1);
        assert_eq!(count(&world, up), CELLS, "the whole column at once");
        server.shutdown().await;
    }

    /// `canOccupy` is false for waterlogged blocks, so the column stops there. (A water plant
    /// is no stop: it loses its support, breaks into a water source and the column goes on.)
    #[tokio::test(flavor = "multi_thread")]
    async fn the_column_stops_below_a_waterlogged_block() {
        let (_folder, server, world) = test_world().await;
        tube(&world);
        fill_water(&world, put);
        let slab = st("oak_slab[type=bottom,waterlogged=true]");
        put(&world, p(7), slab);
        set(&world, p(BOTTOM - 1), Block::SOUL_SAND.default_state.id);
        step(&server, 20);
        let up = bubble_column_state(BubbleColumnKind::Upward);
        for y in BOTTOM..7 {
            assert_eq!(world.get_block_state_id(&p(y)), up, "y={y}");
        }
        assert_eq!(world.get_block_state_id(&p(7)), slab);
        for y in 8..=TOP {
            assert_eq!(
                world.get_block_state_id(&p(y)),
                source_water_state(),
                "y={y}"
            );
        }
        server.shutdown().await;
    }

    /// Vanilla: the column cell below seagrass makes the seagrass break into a water source during
    /// the same `updateColumn` loop, so the loop goes on through it in the same tick.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_column_breaks_through_seagrass_in_one_tick() {
        let (_folder, server, world) = test_world().await;
        tube(&world);
        fill_water(&world, put);
        put(&world, p(7), Block::SEAGRASS.default_state.id);
        set(&world, p(BOTTOM - 1), Block::SOUL_SAND.default_state.id);
        step(&server, 20);
        let up = bubble_column_state(BubbleColumnKind::Upward);
        assert_eq!(count(&world, up), CELLS);
        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn water_filled_over_soul_sand_makes_a_column() {
        let (_folder, server, world) = test_world().await;
        tube(&world);
        put(&world, p(BOTTOM - 1), Block::SOUL_SAND.default_state.id);
        fill_water(&world, set);
        step(&server, 21);
        let up = bubble_column_state(BubbleColumnKind::Upward);
        assert_eq!(count(&world, up), CELLS);
        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn magma_under_water_makes_a_down_column() {
        let (_folder, server, world) = test_world().await;
        tube(&world);
        fill_water(&world, put);
        set(&world, p(BOTTOM - 1), Block::MAGMA_BLOCK.default_state.id);
        step(&server, 21);
        let down = bubble_column_state(BubbleColumnKind::Downward);
        assert_eq!(count(&world, down), CELLS);
        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn removing_the_support_clears_the_column_after_5_ticks() {
        let (_folder, server, world) = test_world().await;
        tube(&world);
        fill_water(&world, put);
        set(&world, p(BOTTOM - 1), Block::SOUL_SAND.default_state.id);
        step(&server, 21);
        let up = bubble_column_state(BubbleColumnKind::Upward);
        assert_eq!(count(&world, up), CELLS);

        set(&world, p(BOTTOM - 1), Block::STONE.default_state.id);
        step(&server, 4);
        assert_eq!(
            count(&world, up),
            CELLS,
            "still there before the 5 gt check"
        );
        step(&server, 1);
        assert_eq!(
            count(&world, source_water_state()),
            CELLS,
            "all water again"
        );
        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn switching_soul_sand_to_magma_flips_the_column() {
        let (_folder, server, world) = test_world().await;
        tube(&world);
        fill_water(&world, put);
        set(&world, p(BOTTOM - 1), Block::SOUL_SAND.default_state.id);
        step(&server, 21);
        set(&world, p(BOTTOM - 1), Block::MAGMA_BLOCK.default_state.id);
        step(&server, 6);
        let down = bubble_column_state(BubbleColumnKind::Downward);
        assert_eq!(count(&world, down), CELLS);
        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_source_made_from_flowing_water_starts_a_column() {
        let (_folder, server, world) = test_world().await;
        tube(&world);
        put(&world, p(BOTTOM - 1), Block::SOUL_SAND.default_state.id);
        put(&world, p(BOTTOM), st("water[level=8]"));
        // Same block, only the level changes: vanilla still runs `LiquidBlock.onPlace`.
        set(&world, p(BOTTOM), source_water_state());
        step(&server, 21);
        assert_eq!(
            world.get_block_state_id(&p(BOTTOM)),
            bubble_column_state(BubbleColumnKind::Upward)
        );
        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn water_added_on_top_extends_the_column_after_5_ticks() {
        let (_folder, server, world) = test_world().await;
        tube(&world);
        for y in BOTTOM..TOP {
            put(&world, p(y), source_water_state());
        }
        set(&world, p(BOTTOM - 1), Block::SOUL_SAND.default_state.id);
        step(&server, 21);
        let up = bubble_column_state(BubbleColumnKind::Upward);
        assert_eq!(count(&world, up), CELLS - 1);

        set(&world, p(TOP), source_water_state());
        step(&server, 6);
        assert_eq!(world.get_block_state_id(&p(TOP)), up);
        server.shutdown().await;
    }
}
