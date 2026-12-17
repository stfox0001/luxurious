//! Host-op classes for region mode (FINAL §3.9.3, step S5).
//!
//! Every host function of this crate (every `fn` in an `impl … for PluginHostState` or
//! `impl … for HasSelf<PluginHostState>` block) has one entry in [`HOST_OPS`]:
//!
//! - class A never borrows a region (atomics and snapshots, event objects, packets, permissions,
//!   plugin-owned objects, leaf-locked global state);
//! - class B calls [`host_ensure!`] as its first statement, before it resolves anything else or
//!   takes any core lock. The macro names the op's target (block, chunk, area, entity, block entity,
//!   inventory, world, all worlds, or unresolved) and its access kind.
//!
//! [`pumpkin_core::server::regions::access::ensure`] is inert until region mode exists (S8), and the
//! macro skips even the target lookup while [`regions_active`] is false, so `mode = "global"` runs
//! today's code plus one relaxed atomic load per class-B call.
//!
//! The test `every_host_fn_has_a_class` scans the sources: it fails when a host fn has no entry,
//! an entry names no host fn, a class-B fn does not start with the macro, or a class-A fn calls it.
//! A host fn without an entry is treated as class B by [`class_of`]. A macro invoked inside a host
//! impl that expands to host fns (the 304 event getter/setter pairs) has one entry named `macro!`.

use std::sync::Arc;

use pumpkin_core::block::entities::BlockEntity;
use pumpkin_core::entity::EntityBase;
use pumpkin_core::entity::decoration::display::{
    BlockDisplayEntity, ItemDisplayEntity, TextDisplayEntity,
};
use pumpkin_core::entity::interaction::InteractionEntity;
use pumpkin_core::entity::player::Player;
pub use pumpkin_core::server::regions::access::{
    Access, HostOpClass, debug_entry_check, regions_active,
};
use pumpkin_core::server::regions::access::{
    AccessError, ENTITY_QUERY_MARGIN, Target, ensure, ensure_without_waiting,
};
use pumpkin_plugin_runtime::{ReentryContext, native_host_call_here, sync_context_scope};
use pumpkin_util::math::vector2::Vector2;
use pumpkin_wasm_host_common::region_admission;
use pumpkin_wasm_host_common::state::{
    ContainerBlockEntity, FromResource, InventoryOwner, InventoryProvider, PluginHostState,
};
use wasmtime::component::Resource;

use crate::pumpkin::plugin::common::BlockPos as WitBlockPos;
use crate::pumpkin::plugin::inventory::Inventory as WitInventory;
use crate::pumpkin::plugin::plugin_data::Holder;
use crate::pumpkin::plugin::uuid::Uuid as WitUuid;
use crate::pumpkin::plugin::world::{Chunk as WitChunk, World as WitWorld};

/// One host function and its class.
#[derive(Clone, Copy, Debug)]
pub struct HostOp {
    /// Source file below `src/`, with `/` separators.
    pub file: &'static str,
    /// The implemented binding trait, e.g. `HostWorldWithStore`.
    pub interface: &'static str,
    pub name: &'static str,
    pub class: HostOpClass,
    /// `Some` exactly for class B.
    pub access: Option<Access>,
}

const fn op(
    file: &'static str,
    interface: &'static str,
    name: &'static str,
    class: HostOpClass,
    access: Option<Access>,
) -> HostOp {
    HostOp {
        file,
        interface,
        name,
        class,
        access,
    }
}

/// The class of a host fn; unknown fns are class B (FINAL §3.9.3).
#[must_use]
pub fn class_of(file: &str, interface: &str, name: &str) -> HostOpClass {
    HOST_OPS
        .iter()
        .find(|op| op.file == file && op.interface == interface && op.name == name)
        .map_or(HostOpClass::B, |op| op.class)
}

/// Entry check of a class-B host fn: `host_ensure!(self, Write, on_block(&world, &pos));` in a
/// `&mut self` host fn, `host_ensure!(store accessor, Read, on_entity(&player));` in a
/// `WithStore` one.
///
/// Debug builds first run the R1 entry check ([`debug_entry_check`], FINAL §6 `no_leaf_lock`), in
/// every mode. Then, while region mode is off, it is one relaxed load and a branch: it resolves
/// nothing, so no resource lookup, no store access and no error path changes. In region mode the
/// resolver names the target as an owned [`Target`] (inside `accessor.with` for the store form, so
/// the store is held only for the lookup) and [`ensure`] runs after the store was released: from S8
/// `ensure` may wait for a lend, and it must never wait while it holds the plugin store (FINAL
/// §3.9.6: the store driver lock ranks below region borrows). A handle that does not resolve gives
/// no target, so the op reports its own error exactly as before.
macro_rules! host_ensure {
    (store $accessor:ident, $kind:ident, $target:ident($($arg:expr),*)) => {
        $crate::host_ops::debug_entry_check();
        if $crate::host_ops::regions_active() {
            let (target, chain) = $accessor.with(|mut host| {
                let state = host.get();
                (
                    $crate::host_ops::$target(state $(, $arg)*),
                    $crate::host_ops::guest_chain(state),
                )
            });
            $crate::host_ops::ensure_target(target, $crate::host_ops::Access::$kind, chain)?;
        }
    };
    ($state:expr, $kind:ident, $target:ident($($arg:expr),*)) => {
        $crate::host_ops::debug_entry_check();
        if $crate::host_ops::regions_active() {
            let target = $crate::host_ops::$target(&*$state $(, $arg)*);
            let chain = $crate::host_ops::guest_chain(&*$state);
            $crate::host_ops::ensure_target(target, $crate::host_ops::Access::$kind, chain)?;
        }
    };
}
pub(crate) use host_ensure;

/// The chain of the guest call that a Wasm component's host op belongs to.
///
/// Wasmtime polls the host functions of a concurrent store outside the guest call's task, so the
/// store's record of active calls names the chain. `None` if the task has a chain itself, and for
/// native plugins: their host calls carry the chain of the calling thread.
pub(crate) fn guest_chain(state: &PluginHostState) -> Option<ReentryContext> {
    if native_host_call_here() || ReentryContext::current().is_some() {
        return None;
    }
    state.plugin.as_ref()?.upgrade()?.store.active_context()
}

/// Why a native plugin's host call was not made yet (see [`retry_native_call`]).
pub(crate) struct NotNow {
    target: Target,
    kind: Access,
    refused: Option<AccessError>,
}

impl std::fmt::Debug for NotNow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::fmt::Display for NotNow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.refused {
            Some(error) => std::fmt::Display::fmt(error, f),
            None => f.write_str("the region of the target is busy"),
        }
    }
}

impl std::error::Error for NotNow {}

/// How often a host call is repeated because its target moved to another region while the thread
/// waited.
const MAX_REPEATS: usize = 64;

/// Makes a native plugin's host call again after its thread got what the call needs: the target's
/// regions (waited for here, where the thread holds no store), or a turn of its own if the thread
/// runs the plugin's synchronous code without one (a plugin being enabled or disabled).
pub(crate) fn retry_native_call(
    error: wasmtime::Error,
    call: &mut dyn FnMut() -> wasmtime::Result<()>,
) -> wasmtime::Result<()> {
    retry_call(error, call, true)
}

fn retry_call(
    mut error: wasmtime::Error,
    call: &mut dyn FnMut() -> wasmtime::Result<()>,
    may_take_turn: bool,
) -> wasmtime::Result<()> {
    for _ in 0..MAX_REPEATS {
        let NotNow {
            target,
            kind,
            refused,
        } = error.downcast::<NotNow>()?;
        if let Some(refused) = refused {
            if !may_take_turn {
                return Err(wasmtime::Error::new(refused));
            }
            let mut result = Err(wasmtime::Error::new(refused));
            region_admission::as_primary_thread(&mut || {
                result = match call() {
                    Err(error) if error.is::<NotNow>() => retry_call(error, call, false),
                    done => done,
                };
            });
            return result;
        }
        ensure(target, kind).map_err(wasmtime::Error::new)?;
        match call() {
            Err(again) if again.is::<NotNow>() => error = again,
            done => return done,
        }
    }
    Err(wasmtime::Error::msg(
        "the target of the call kept moving between regions",
    ))
}

/// Calls [`ensure`] for a resolved target; no target (a handle that does not resolve, or an op that
/// touches only leaf-locked state for this argument) means nothing to borrow.
#[inline]
pub(crate) fn ensure_target(
    target: Option<Target>,
    kind: Access,
    chain: Option<ReentryContext>,
) -> wasmtime::Result<()> {
    let Some(target) = target else {
        return Ok(());
    };
    if native_host_call_here() {
        let refused = match ensure_without_waiting(&target, kind) {
            Ok(true) => return Ok(()),
            Ok(false) => None,
            Err(error) => Some(error),
        };
        return Err(wasmtime::Error::new(NotNow {
            target,
            kind,
            refused,
        }));
    }
    match chain {
        Some(chain) => sync_context_scope(chain, || ensure(target, kind)),
        None => ensure(target, kind),
    }
    .map_err(wasmtime::Error::new)
}

/// A resource whose internal value is an entity.
pub(crate) trait EntityHandle {
    fn entity_arc(&self) -> Arc<dyn EntityBase>;
}

impl EntityHandle for Arc<dyn EntityBase> {
    fn entity_arc(&self) -> Arc<dyn EntityBase> {
        self.clone()
    }
}

macro_rules! entity_handle {
    ($($ty:ty),*) => {$(
        impl EntityHandle for Arc<$ty> {
            fn entity_arc(&self) -> Arc<dyn EntityBase> {
                self.clone()
            }
        }
    )*};
}
entity_handle!(
    Player,
    BlockDisplayEntity,
    ItemDisplayEntity,
    TextDisplayEntity,
    InteractionEntity
);

/// A resource whose internal value is a block entity.
pub(crate) trait BlockEntityHandle {
    fn block_entity(&self) -> &dyn BlockEntity;
}

impl<E: BlockEntity> BlockEntityHandle for Arc<E> {
    fn block_entity(&self) -> &dyn BlockEntity {
        self.as_ref()
    }
}

impl BlockEntityHandle for Arc<dyn BlockEntity> {
    fn block_entity(&self) -> &dyn BlockEntity {
        self.as_ref()
    }
}

impl BlockEntityHandle for ContainerBlockEntity {
    fn block_entity(&self) -> &dyn BlockEntity {
        self.provider.as_ref()
    }
}

pub(crate) fn on_world(state: &PluginHostState, world: &Resource<WitWorld>) -> Option<Target> {
    Some(Target::World(state.get(world).ok()?.clone()))
}

pub(crate) fn on_block(
    state: &PluginHostState,
    world: &Resource<WitWorld>,
    pos: &WitBlockPos,
) -> Option<Target> {
    Some(Target::block(state.get(world).ok()?.clone(), pos.x, pos.z))
}

/// `(x, z)` are block coordinates.
pub(crate) fn on_column(
    state: &PluginHostState,
    world: &Resource<WitWorld>,
    x: i32,
    z: i32,
) -> Option<Target> {
    Some(Target::block(state.get(world).ok()?.clone(), x, z))
}

/// `(x, z)` are chunk coordinates.
pub(crate) fn on_chunk(
    state: &PluginHostState,
    world: &Resource<WitWorld>,
    x: i32,
    z: i32,
) -> Option<Target> {
    Some(Target::Chunk(
        state.get(world).ok()?.clone(),
        Vector2::new(x, z),
    ))
}

pub(crate) fn on_position(
    state: &PluginHostState,
    world: &Resource<WitWorld>,
    pos: &(f64, f64, f64),
) -> Option<Target> {
    Some(Target::position(
        state.get(world).ok()?.clone(),
        pos.0,
        pos.2,
    ))
}

/// Block queries over a box or along a ray (`ray_trace_block(s)`): blocks are cells, so the chunks
/// of the endpoints' rectangle hold every block the query reads.
pub(crate) fn on_box(
    state: &PluginHostState,
    world: &Resource<WitWorld>,
    a: &(f64, f64, f64),
    b: &(f64, f64, f64),
) -> Option<Target> {
    let world = state.get(world).ok()?.clone();
    Some(Target::area(world, (a.0, a.2), (b.0, b.2), 0.0))
}

/// Entity queries over a box or along a ray (`get_entities_in_box`, `ray_trace_entity/entities`):
/// an entity whose position lies outside the box can still overlap it with its hitbox, so the box
/// is widened by [`ENTITY_QUERY_MARGIN`] before it names chunks.
pub(crate) fn on_entity_box(
    state: &PluginHostState,
    world: &Resource<WitWorld>,
    a: &(f64, f64, f64),
    b: &(f64, f64, f64),
) -> Option<Target> {
    let world = state.get(world).ok()?.clone();
    Some(Target::area(
        world,
        (a.0, a.2),
        (b.0, b.2),
        ENTITY_QUERY_MARGIN,
    ))
}

pub(crate) fn on_chunk_res(state: &PluginHostState, chunk: &Resource<WitChunk>) -> Option<Target> {
    let (world, data) = state.get(chunk).ok()?;
    Some(data.upgrade().map_or_else(
        || Target::World(world.clone()),
        |data| Target::Chunk(world.clone(), Vector2::new(data.x, data.z)),
    ))
}

pub(crate) fn on_entity<T>(state: &PluginHostState, entity: &Resource<T>) -> Option<Target>
where
    T: FromResource,
    Resource<T>: Send + Sync + 'static,
    T::Internal: EntityHandle,
{
    Some(Target::Entity(state.get(entity).ok()?.entity_arc()))
}

/// What an entity reaches: the chunks within `reach_x` / `reach_z` blocks of its position, in its
/// current world (looking rays use the ray length for both). Block queries (`entities` false) need
/// no more; entity queries widen by [`ENTITY_QUERY_MARGIN`] for hitboxes reaching into the area.
fn reach<T>(
    state: &PluginHostState,
    entity: &Resource<T>,
    reach_x: f64,
    reach_z: f64,
    entities: bool,
) -> Option<Target>
where
    T: FromResource,
    Resource<T>: Send + Sync + 'static,
    T::Internal: EntityHandle,
{
    let entity = state.get(entity).ok()?.entity_arc();
    let base = entity.get_entity();
    let pos = base.pos.load();
    let margin = if entities { ENTITY_QUERY_MARGIN } else { 0.0 };
    let (rx, rz) = (reach_x.abs() + margin, reach_z.abs() + margin);
    Some(Target::area(
        base.world.load_full(),
        (pos.x - rx, pos.z - rz),
        (pos.x + rx, pos.z + rz),
        0.0,
    ))
}

/// Blocks along an entity's look ray of length `max_distance` (`raycast`, `ray_trace_block`).
pub(crate) fn on_blocks_in_reach<T>(
    state: &PluginHostState,
    entity: &Resource<T>,
    max_distance: f64,
) -> Option<Target>
where
    T: FromResource,
    Resource<T>: Send + Sync + 'static,
    T::Internal: EntityHandle,
{
    reach(state, entity, max_distance, max_distance, false)
}

/// Entities within `reach_x` / `reach_z` of an entity (`get_nearby_entities`).
pub(crate) fn on_entities_in_reach<T>(
    state: &PluginHostState,
    entity: &Resource<T>,
    reach_x: f64,
    reach_z: f64,
) -> Option<Target>
where
    T: FromResource,
    Resource<T>: Send + Sync + 'static,
    T::Internal: EntityHandle,
{
    reach(state, entity, reach_x, reach_z, true)
}

/// Entities along an entity's look ray of length `max_distance` (`ray_trace_entity`).
pub(crate) fn on_entity_ray<T>(
    state: &PluginHostState,
    entity: &Resource<T>,
    max_distance: f64,
) -> Option<Target>
where
    T: FromResource,
    Resource<T>: Send + Sync + 'static,
    T::Internal: EntityHandle,
{
    reach(state, entity, max_distance, max_distance, true)
}

/// The chunk of the block entity in the world whose block-entity map holds this very block entity
/// (pointer identity). A handle to a block entity that is in no world any more names its chunk in
/// every world (a bounded, conservative borrow: one chunk per world).
pub(crate) fn on_block_entity<T>(
    state: &PluginHostState,
    block_entity: &Resource<T>,
) -> Option<Target>
where
    T: FromResource,
    Resource<T>: Send + Sync + 'static,
    T::Internal: BlockEntityHandle,
{
    let block_entity = state.get(block_entity).ok()?.block_entity();
    block_entity_target(state, block_entity)
}

/// See [`on_block_entity`].
fn block_entity_target(state: &PluginHostState, block_entity: &dyn BlockEntity) -> Option<Target> {
    let pos = block_entity.get_position();
    let chunk = pos.chunk_position();
    let this = std::ptr::from_ref(block_entity).cast::<()>();
    let worlds = state.server.as_ref()?.worlds.load();
    let owner = worlds.iter().find(|world| {
        world.block_entities.get(&chunk).is_some_and(|entities| {
            entities
                .get(&pos)
                .is_some_and(|held| std::ptr::eq(Arc::as_ptr(held).cast::<()>(), this))
        })
    });
    Some(owner.map_or(Target::ChunkInEveryWorld(chunk), |world| {
        Target::Chunk(world.clone(), chunk)
    }))
}

pub(crate) fn on_inventory(
    state: &PluginHostState,
    inventory: &Resource<WitInventory>,
) -> Option<Target> {
    Some(match state.get(inventory).ok()? {
        InventoryProvider::PlayerMain(player) | InventoryProvider::PlayerEnderChest(player) => {
            Target::Entity(player.clone())
        }
        // Todo 19: a container's inventory is its block entity's chunk; a GUI's is in no world.
        InventoryProvider::Generic(_, InventoryOwner::BlockEntity(block_entity)) => {
            return block_entity_target(state, block_entity.as_ref());
        }
        InventoryProvider::Generic(_, InventoryOwner::None) => return None,
    })
}

/// An entity or player by UUID (fishing hooks, statistics, recipes).
pub(crate) fn on_entity_uuid(state: &PluginHostState, uuid: &WitUuid) -> Option<Target> {
    let server = state.server.as_ref()?;
    let entity = crate::plugin_data::find_entity(server, uuid)?;
    Some(Target::Entity(entity))
}

/// A player by UUID, including one who is joining or leaving and is in no world yet.
pub(crate) fn on_player_uuid(state: &PluginHostState, uuid: &WitUuid) -> Option<Target> {
    let server = state.server.as_ref()?;
    let player = crate::plugin_data::find_player(server, uuid)?;
    Some(Target::Entity(player))
}

/// `get_entity_changes` (todo 21): nothing to borrow when the log alone answers (no entity was
/// added since `since`: removals and chunk loads are uuids only), else every region of the world
/// (an added entity's NBT is read at poll time, as in `global`; a restart reads every entity).
pub(crate) fn on_entity_changes(
    state: &PluginHostState,
    world: &WitUuid,
    since: Option<u64>,
) -> Option<Target> {
    let found = crate::plugin_data::find_world(state.server.as_ref()?, world)?;
    if since.is_some_and(|since| !found.entity_log.needs_entity_reads(since)) {
        return None;
    }
    Some(Target::World(found))
}

/// Block `pos` of the world with this UUID.
pub(crate) fn on_world_uuid_block(
    state: &PluginHostState,
    world: &WitUuid,
    pos: &WitBlockPos,
) -> Option<Target> {
    let world = crate::plugin_data::find_world(state.server.as_ref()?, world)?;
    Some(Target::block(world, pos.x, pos.z))
}

/// Chunk `(x, z)` (chunk coordinates) of the world with this UUID.
pub(crate) fn on_world_uuid_chunk(
    state: &PluginHostState,
    world: &WitUuid,
    x: i32,
    z: i32,
) -> Option<Target> {
    let world = crate::plugin_data::find_world(state.server.as_ref()?, world)?;
    Some(Target::Chunk(world, Vector2::new(x, z)))
}

/// The holder of a persistent-data write: an entity's owner, a chunk, or nothing for world data
/// (`change_world_plugin_data` writes only the world's leaf-locked plugin-data map, which no
/// region reads outside that lock).
pub(crate) fn on_holder(state: &PluginHostState, holder: &Holder) -> Option<Target> {
    match holder {
        Holder::Entity(uuid) => on_entity_uuid(state, uuid),
        Holder::Chunk(chunk) => on_world_uuid_chunk(state, &chunk.world, chunk.x, chunk.z),
        Holder::World(_) => None,
    }
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "every resolver of host_ensure! returns Option<Target>"
)]
pub(crate) const fn on_all_worlds(_state: &PluginHostState) -> Option<Target> {
    Some(Target::AllWorlds)
}

/// Only for the cases listed at [`Target::Unresolved`].
#[expect(
    clippy::unnecessary_wraps,
    reason = "every resolver of host_ensure! returns Option<Target>"
)]
pub(crate) const fn on_unresolved(_state: &PluginHostState) -> Option<Target> {
    Some(Target::Unresolved)
}

use Access::{Read, Write};
use HostOpClass::{A, B};

/// Every host fn of this crate and its class. Generated by the S5 classifier, reviewed by hand
/// (see `region/impl_S5.md`); kept in sync by the test below.
#[rustfmt::skip]
pub static HOST_OPS: &[HostOp] = &[
    op("block_entity.rs", "HostBlockEntity", "resource_location", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBlockEntity", "get_position", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBlockEntity", "get_id", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBlockEntity", "is_dirty", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostBlockEntity", "clear_dirty", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostBlockEntity", "set_custom_data", B, Some(Write)), // plugin data write on a ticked object
    op("block_entity.rs", "HostBlockEntity", "get_custom_data", A, None), // plugin data read
    op("block_entity.rs", "HostBlockEntity", "remove_custom_data", B, Some(Write)), // plugin data write on a ticked object
    op("block_entity.rs", "HostBlockEntity", "has_custom_data", A, None), // plugin data read
    op("block_entity.rs", "HostBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostContainerBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostContainerBlockEntity", "get_inventory", A, None), // handle conversion / identity
    op("block_entity.rs", "HostContainerBlockEntity", "get_size", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostContainerBlockEntity", "is_empty", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostContainerBlockEntity", "get_stack", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostContainerBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostContainerBlockEntityWithStore", "set_stack", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostContainerBlockEntityWithStore", "remove_stack", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostContainerBlockEntityWithStore", "clear", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostCommandBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostCommandBlockEntity", "last_output", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostCommandBlockEntity", "track_output", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostCommandBlockEntity", "success_count", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostCommandBlockEntity", "command", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostCommandBlockEntity", "auto", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostCommandBlockEntity", "condition_met", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostCommandBlockEntity", "powered", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostCommandBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostSignBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostSignBlockEntity", "get_front_text", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostSignBlockEntity", "set_front_text", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostSignBlockEntity", "get_back_text", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostSignBlockEntity", "set_back_text", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostSignBlockEntity", "is_waxed", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostSignBlockEntity", "set_waxed", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostSignBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostJukeboxBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostJukeboxBlockEntity", "get_container", A, None), // handle conversion / identity
    op("block_entity.rs", "HostJukeboxBlockEntity", "is_playing", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostJukeboxBlockEntity", "start_playing", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostJukeboxBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostJukeboxBlockEntityWithStore", "stop_playing", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostChestBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostChestBlockEntity", "get_container", A, None), // handle conversion / identity
    op("block_entity.rs", "HostChestBlockEntity", "viewer_count", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostChestBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostMobSpawnerBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostMobSpawnerBlockEntity", "get_spawn_count", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostMobSpawnerBlockEntity", "get_spawn_range", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostMobSpawnerBlockEntity", "get_delay", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostMobSpawnerBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostMapBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostMapBlockEntity", "get_map_id", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostMapBlockEntity", "set_map_id", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostMapBlockEntity", "get_colors", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostMapBlockEntity", "set_colors", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostMapBlockEntity", "set_pixel", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostMapBlockEntity", "get_pixel", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostMapBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostMapBlockEntityWithStore", "update", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostMapBlockEntityWithStore", "stream_frame", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostHangingSignBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostHangingSignBlockEntity", "get_front_text", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostHangingSignBlockEntity", "set_front_text", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostHangingSignBlockEntity", "get_back_text", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostHangingSignBlockEntity", "set_back_text", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostHangingSignBlockEntity", "is_waxed", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostHangingSignBlockEntity", "set_waxed", B, Some(Write)), // block entity write
    op("block_entity.rs", "HostHangingSignBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostTrappedChestBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostTrappedChestBlockEntity", "get_container", A, None), // handle conversion / identity
    op("block_entity.rs", "HostTrappedChestBlockEntity", "viewer_count", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostTrappedChestBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "impl_basic_block_entity!", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "impl_basic_block_entity!", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "impl_container_basic_block_entity!", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "impl_container_basic_block_entity!", "get_container", A, None), // handle conversion / identity
    op("block_entity.rs", "impl_container_basic_block_entity!", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "impl_cooking_host_block_entity!", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "impl_cooking_host_block_entity!", "get_container", A, None), // handle conversion / identity
    op("block_entity.rs", "impl_cooking_host_block_entity!", "get_cooking_time_spent", B, Some(Read)), // block entity read
    op("block_entity.rs", "impl_cooking_host_block_entity!", "get_cooking_total_time", B, Some(Read)), // block entity read
    op("block_entity.rs", "impl_cooking_host_block_entity!", "get_lit_time_remaining", B, Some(Read)), // block entity read
    op("block_entity.rs", "impl_cooking_host_block_entity!", "get_lit_total_time", B, Some(Read)), // block entity read
    op("block_entity.rs", "impl_cooking_host_block_entity!", "is_burning", B, Some(Read)), // block entity read
    op("block_entity.rs", "impl_cooking_host_block_entity!", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBannerBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBannerBlockEntity", "get_custom_name", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostBannerBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBarrelBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBarrelBlockEntity", "get_container", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBarrelBlockEntity", "viewer_count", A, None), // not implemented (ignores its handle)
    op("block_entity.rs", "HostBarrelBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBeaconBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBeaconBlockEntity", "get_container", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBeaconBlockEntity", "get_primary_effect", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostBeaconBlockEntity", "get_secondary_effect", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostBeaconBlockEntity", "get_levels", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostBeaconBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBeehiveBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBeehiveBlockEntity", "get_bee_count", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostBeehiveBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBellBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBellBlockEntity", "is_ringing", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostBellBlockEntity", "get_ring_ticks", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostBellBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBrewingStandBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBrewingStandBlockEntity", "get_container", A, None), // handle conversion / identity
    op("block_entity.rs", "HostBrewingStandBlockEntity", "get_brew_time", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostBrewingStandBlockEntity", "get_fuel", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostBrewingStandBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostChiseledBookshelfBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostChiseledBookshelfBlockEntity", "get_container", A, None), // handle conversion / identity
    op("block_entity.rs", "HostChiseledBookshelfBlockEntity", "get_last_interacted_slot", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostChiseledBookshelfBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostComparatorBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostComparatorBlockEntity", "get_output_signal", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostComparatorBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostCrafterBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostCrafterBlockEntity", "get_container", A, None), // handle conversion / identity
    op("block_entity.rs", "HostCrafterBlockEntity", "get_crafting_ticks_remaining", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostCrafterBlockEntity", "is_triggered", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostCrafterBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostCreakingHeartBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostCreakingHeartBlockEntity", "get_creaking_uuid", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostCreakingHeartBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostEndGatewayBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostEndGatewayBlockEntity", "get_age", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostEndGatewayBlockEntity", "is_exact_teleport", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostEndGatewayBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostEnderChestBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostEnderChestBlockEntity", "viewer_count", A, None), // not implemented (ignores its handle)
    op("block_entity.rs", "HostEnderChestBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostShulkerBoxBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostShulkerBoxBlockEntity", "get_container", A, None), // handle conversion / identity
    op("block_entity.rs", "HostShulkerBoxBlockEntity", "viewer_count", A, None), // not implemented (ignores its handle)
    op("block_entity.rs", "HostShulkerBoxBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostHopperBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostHopperBlockEntity", "get_container", A, None), // handle conversion / identity
    op("block_entity.rs", "HostHopperBlockEntity", "get_cooldown", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostHopperBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostJigsawBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostJigsawBlockEntity", "get_name", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostJigsawBlockEntity", "get_target", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostJigsawBlockEntity", "get_pool", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostJigsawBlockEntity", "get_final_state", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostJigsawBlockEntity", "get_selection_priority", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostJigsawBlockEntity", "get_placement_priority", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostJigsawBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostLecternBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostLecternBlockEntity", "get_container", A, None), // handle conversion / identity
    op("block_entity.rs", "HostLecternBlockEntity", "get_page", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostLecternBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostPistonBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostPistonBlockEntity", "get_progress", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostPistonBlockEntity", "is_extending", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostPistonBlockEntity", "is_source", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostPistonBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostSculkShriekerBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostSculkShriekerBlockEntity", "get_warning_level", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostSculkShriekerBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostSkullBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostSkullBlockEntity", "get_note_block_sound", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostSkullBlockEntity", "drop", A, None), // handle conversion / identity
    op("block_entity.rs", "HostStructureBlockBlockEntity", "get_block_entity", A, None), // handle conversion / identity
    op("block_entity.rs", "HostStructureBlockBlockEntity", "get_name", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostStructureBlockBlockEntity", "get_author", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostStructureBlockBlockEntity", "get_mode", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostStructureBlockBlockEntity", "get_integrity", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostStructureBlockBlockEntity", "get_seed", B, Some(Read)), // block entity read
    op("block_entity.rs", "HostStructureBlockBlockEntity", "drop", A, None), // handle conversion / identity
    op("boss_bar.rs", "HostBossBar", "new", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBar", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "get_title", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "set_title", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "get_health", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "set_health", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "get_color", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "set_color", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "get_division", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "set_division", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "get_metadata", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "set_metadata", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "get_players", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "add_player", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "remove_player", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("boss_bar.rs", "HostBossBarWithStore", "remove_all", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostConsumedArgs", "get_value", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostConsumedArgs", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommand", "new", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommand", "then", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommand", "execute_with_handler_id", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommand", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "get_command_sender_type", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "get_name", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "set_success_count", B, Some(Write)), // command block success count
    op("commands/mod.rs", "HostCommandSender", "is_player", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "is_console", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "as_player", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "permission_level", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "has_permission_level", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "position", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "world", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "get_locale", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "should_receive_feedback", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "should_broadcast_console_to_ops", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "should_track_output", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSender", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSenderWithStore", "has_permission", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSenderWithStore", "send_message", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSenderWithStore", "send_system_message", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandSenderWithStore", "send_error", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandNode", "literal", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandNode", "argument", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandNode", "then", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandNode", "execute_with_handler_id", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandNode", "suggest_with_handler_id", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandNode", "require_permission", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandNode", "require_with_handler_id", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("commands/mod.rs", "HostCommandNode", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContext", "register_event", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContext", "register_permission", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContext", "register_java_versions", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContext", "register_wire_translator", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContext", "push_java_connection_packet", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContext", "java_connection_protocol", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContext", "java_connection_open", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContext", "register_bedrock_versions", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContext", "get_data_folder", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContext", "get_server", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContext", "get_marketplace_metadata", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContext", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContextWithStore", "register_command", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("context.rs", "HostContextWithStore", "reload_commands_for_everyone", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("datapack.rs", "HostDatapackManager", "list_all_packs", A, None), // datapack registry read
    op("datapack.rs", "HostDatapackManager", "list_enabled_packs", A, None), // datapack registry read
    op("datapack.rs", "HostDatapackManager", "list_available_packs", A, None), // datapack registry read
    op("datapack.rs", "HostDatapackManager", "get_pack", A, None), // datapack registry read
    op("datapack.rs", "HostDatapackManager", "is_enabled", A, None), // datapack registry read
    op("datapack.rs", "HostDatapackManager", "drop", A, None), // handle conversion / identity
    op("datapack.rs", "HostDatapackManagerWithStore", "enable_pack", B, Some(Write)), // structural server-wide op
    op("datapack.rs", "HostDatapackManagerWithStore", "disable_pack", B, Some(Write)), // structural server-wide op
    op("datapack.rs", "HostDatapackManagerWithStore", "reload", B, Some(Write)), // structural server-wide op
    op("datapack.rs", "HostDatapackManagerWithStore", "execute_function", B, Some(Write)), // core entry point: commands borrow lazily (S8)
    op("display.rs", "HostDisplayEntity", "from_entity", A, None), // handle conversion / identity
    op("display.rs", "HostDisplayEntity", "get_entity", A, None), // handle conversion / identity
    op("display.rs", "HostDisplayEntity", "get_transformation", A, None), // entity atomic/snapshot read
    op("display.rs", "HostDisplayEntity", "set_transformation", B, Some(Write)), // entity write
    op("display.rs", "HostDisplayEntity", "get_interpolation_duration", A, None), // entity atomic/snapshot read
    op("display.rs", "HostDisplayEntity", "set_interpolation_duration", B, Some(Write)), // entity write
    op("display.rs", "HostDisplayEntity", "get_interpolation_start", A, None), // entity atomic/snapshot read
    op("display.rs", "HostDisplayEntity", "set_interpolation_start", B, Some(Write)), // entity write
    op("display.rs", "HostDisplayEntity", "get_teleport_duration", A, None), // entity atomic/snapshot read
    op("display.rs", "HostDisplayEntity", "set_teleport_duration", B, Some(Write)), // entity write
    op("display.rs", "HostDisplayEntity", "get_billboard", A, None), // entity atomic/snapshot read
    op("display.rs", "HostDisplayEntity", "set_billboard", B, Some(Write)), // entity write
    op("display.rs", "HostDisplayEntity", "get_view_range", A, None), // entity atomic/snapshot read
    op("display.rs", "HostDisplayEntity", "set_view_range", B, Some(Write)), // entity write
    op("display.rs", "HostDisplayEntity", "get_shadow_radius", A, None), // entity atomic/snapshot read
    op("display.rs", "HostDisplayEntity", "set_shadow_radius", B, Some(Write)), // entity write
    op("display.rs", "HostDisplayEntity", "get_shadow_strength", A, None), // entity atomic/snapshot read
    op("display.rs", "HostDisplayEntity", "set_shadow_strength", B, Some(Write)), // entity write
    op("display.rs", "HostDisplayEntity", "get_display_width", A, None), // entity atomic/snapshot read
    op("display.rs", "HostDisplayEntity", "set_display_width", B, Some(Write)), // entity write
    op("display.rs", "HostDisplayEntity", "get_display_height", A, None), // entity atomic/snapshot read
    op("display.rs", "HostDisplayEntity", "set_display_height", B, Some(Write)), // entity write
    op("display.rs", "HostDisplayEntity", "get_glow_color_override", A, None), // entity atomic/snapshot read
    op("display.rs", "HostDisplayEntity", "set_glow_color_override", B, Some(Write)), // entity write
    op("display.rs", "HostDisplayEntity", "get_brightness", A, None), // entity atomic/snapshot read
    op("display.rs", "HostDisplayEntity", "set_brightness", B, Some(Write)), // entity write
    op("display.rs", "HostDisplayEntity", "drop", A, None), // handle conversion / identity
    op("display.rs", "HostBlockDisplayEntity", "from_entity", A, None), // handle conversion / identity
    op("display.rs", "HostBlockDisplayEntity", "get_display", A, None), // handle conversion / identity
    op("display.rs", "HostBlockDisplayEntity", "get_entity", A, None), // handle conversion / identity
    op("display.rs", "HostBlockDisplayEntity", "get_block_state_id", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("display.rs", "HostBlockDisplayEntity", "set_block_state_id", B, Some(Write)), // entity write
    op("display.rs", "HostBlockDisplayEntity", "drop", A, None), // handle conversion / identity
    op("display.rs", "HostItemDisplayEntity", "from_entity", A, None), // handle conversion / identity
    op("display.rs", "HostItemDisplayEntity", "get_display", A, None), // handle conversion / identity
    op("display.rs", "HostItemDisplayEntity", "get_entity", A, None), // handle conversion / identity
    op("display.rs", "HostItemDisplayEntity", "get_item", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("display.rs", "HostItemDisplayEntity", "get_item_display_mode", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("display.rs", "HostItemDisplayEntity", "set_item_display_mode", B, Some(Write)), // entity write
    op("display.rs", "HostItemDisplayEntity", "drop", A, None), // handle conversion / identity
    op("display.rs", "HostItemDisplayEntityWithStore", "set_item", B, Some(Write)), // entity write
    op("display.rs", "HostTextDisplayEntity", "from_entity", A, None), // handle conversion / identity
    op("display.rs", "HostTextDisplayEntity", "get_display", A, None), // handle conversion / identity
    op("display.rs", "HostTextDisplayEntity", "get_entity", A, None), // handle conversion / identity
    op("display.rs", "HostTextDisplayEntity", "get_text", A, None), // entity atomic/snapshot read
    op("display.rs", "HostTextDisplayEntity", "set_text", B, Some(Write)), // entity write
    op("display.rs", "HostTextDisplayEntity", "get_line_width", A, None), // entity atomic/snapshot read
    op("display.rs", "HostTextDisplayEntity", "set_line_width", B, Some(Write)), // entity write
    op("display.rs", "HostTextDisplayEntity", "get_background", A, None), // entity atomic/snapshot read
    op("display.rs", "HostTextDisplayEntity", "set_background", B, Some(Write)), // entity write
    op("display.rs", "HostTextDisplayEntity", "get_text_opacity", A, None), // entity atomic/snapshot read
    op("display.rs", "HostTextDisplayEntity", "set_text_opacity", B, Some(Write)), // entity write
    op("display.rs", "HostTextDisplayEntity", "get_shadow", A, None), // entity atomic/snapshot read
    op("display.rs", "HostTextDisplayEntity", "set_shadow", B, Some(Write)), // entity write
    op("display.rs", "HostTextDisplayEntity", "get_see_through", A, None), // entity atomic/snapshot read
    op("display.rs", "HostTextDisplayEntity", "set_see_through", B, Some(Write)), // entity write
    op("display.rs", "HostTextDisplayEntity", "get_default_background", A, None), // entity atomic/snapshot read
    op("display.rs", "HostTextDisplayEntity", "set_default_background", B, Some(Write)), // entity write
    op("display.rs", "HostTextDisplayEntity", "get_alignment", A, None), // entity atomic/snapshot read
    op("display.rs", "HostTextDisplayEntity", "set_alignment", B, Some(Write)), // entity write
    op("display.rs", "HostTextDisplayEntity", "drop", A, None), // handle conversion / identity
    op("display.rs", "HostInteractionEntity", "from_entity", A, None), // handle conversion / identity
    op("display.rs", "HostInteractionEntity", "get_entity", A, None), // handle conversion / identity
    op("display.rs", "HostInteractionEntity", "get_width", A, None), // entity atomic/snapshot read
    op("display.rs", "HostInteractionEntity", "set_width", B, Some(Write)), // entity write
    op("display.rs", "HostInteractionEntity", "get_height", A, None), // entity atomic/snapshot read
    op("display.rs", "HostInteractionEntity", "set_height", B, Some(Write)), // entity write
    op("display.rs", "HostInteractionEntity", "get_response", A, None), // entity atomic/snapshot read
    op("display.rs", "HostInteractionEntity", "set_response", B, Some(Write)), // entity write
    op("display.rs", "HostInteractionEntity", "get_last_attacker", A, None), // entity atomic/snapshot read
    op("display.rs", "HostInteractionEntity", "get_last_interaction", A, None), // entity atomic/snapshot read
    op("display.rs", "HostInteractionEntity", "drop", A, None), // handle conversion / identity
    op("enchantment.rs", "HostEnchantmentManager", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("enchantment.rs", "HostEnchantmentManagerWithStore", "register_enchantment", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("enchantment.rs", "HostEnchantmentManagerWithStore", "get_enchantment", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("enchantment.rs", "HostEnchantmentManagerWithStore", "has_enchantment", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("enchantment.rs", "HostEnchantmentManagerWithStore", "get_all_enchantment_ids", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("entity.rs", "HostEntity", "get_id", A, None), // handle conversion / identity
    op("entity.rs", "HostEntity", "get_uuid", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_type", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_position", A, None), // handle conversion / identity
    op("entity.rs", "HostEntity", "get_world", A, None), // handle conversion / identity
    op("entity.rs", "HostEntity", "get_yaw", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_pitch", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_head_yaw", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "is_on_ground", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "is_sneaking", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "is_sprinting", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "is_invisible", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "is_glowing", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "set_velocity", B, Some(Write)), // entity write
    op("entity.rs", "HostEntity", "get_velocity", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "is_swimming", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "is_fall_flying", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "is_on_fire", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_pose", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_name", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_custom_name", A, None), // entity snapshot / client-only state
    op("entity.rs", "HostEntity", "is_custom_name_visible", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "is_invulnerable", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "set_invulnerable", B, Some(Write)), // entity write
    op("entity.rs", "HostEntity", "get_fire_ticks", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "set_fire_ticks", B, Some(Write)), // entity write
    op("entity.rs", "HostEntity", "get_fall_distance", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "set_fall_distance", B, Some(Write)), // entity write
    op("entity.rs", "HostEntity", "is_silent", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "set_silent", B, Some(Write)), // entity write
    op("entity.rs", "HostEntity", "has_gravity", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "set_has_gravity", B, Some(Write)), // entity write
    op("entity.rs", "HostEntity", "get_eye_height", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_eye_position", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_nearby_entities", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("entity.rs", "HostEntity", "get_vehicle", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("entity.rs", "HostEntity", "get_passengers", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("entity.rs", "HostEntity", "get_bounding_box", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "is_in_water", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "is_in_lava", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "is_in_water_or_rain", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "is_valid", A, None), // handle conversion / identity
    op("entity.rs", "HostEntity", "is_dead", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_freeze_ticks", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_max_freeze_ticks", A, None), // not implemented (ignores its handle)
    op("entity.rs", "HostEntity", "is_frozen", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "add_scoreboard_tag", B, Some(Write)), // entity write
    op("entity.rs", "HostEntity", "remove_scoreboard_tag", B, Some(Write)), // entity write
    op("entity.rs", "HostEntity", "get_scoreboard_tags", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "has_scoreboard_tag", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_ticks_lived", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "set_ticks_lived", B, Some(Write)), // entity write
    op("entity.rs", "HostEntity", "get_width", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_height", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "set_rotation", B, Some(Write)), // entity write
    op("entity.rs", "HostEntity", "has_visual_fire", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_portal_cooldown", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "set_portal_cooldown", B, Some(Write)), // entity write
    op("entity.rs", "HostEntity", "get_remaining_air", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_max_air", A, None), // not implemented (ignores its handle)
    op("entity.rs", "HostEntity", "raycast", B, Some(Read)), // block/entity read along a ray
    op("entity.rs", "HostEntity", "ray_trace_block", B, Some(Read)), // block/entity read along a ray
    op("entity.rs", "HostEntity", "ray_trace_entity", B, Some(Read)), // block/entity read along a ray
    op("entity.rs", "HostEntity", "get_target_entity", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("entity.rs", "HostEntity", "set_custom_data", B, Some(Write)), // plugin data write on a ticked object
    op("entity.rs", "HostEntity", "get_custom_data", A, None), // plugin data read
    op("entity.rs", "HostEntity", "remove_custom_data", B, Some(Write)), // plugin data write on a ticked object
    op("entity.rs", "HostEntity", "has_custom_data", A, None), // plugin data read
    op("entity.rs", "HostEntity", "as_living", A, None), // handle conversion / identity
    op("entity.rs", "HostEntity", "as_mob", A, None), // handle conversion / identity
    op("entity.rs", "HostEntity", "is_living", A, None), // handle conversion / identity
    op("entity.rs", "HostEntity", "is_mob", A, None), // handle conversion / identity
    op("entity.rs", "HostEntity", "is_in_world", A, None), // handle conversion / identity
    op("entity.rs", "HostEntity", "get_projectile_owner", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "get_item_stack", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("entity.rs", "HostEntity", "get_pickup_delay", A, None), // entity atomic/snapshot read
    op("entity.rs", "HostEntity", "set_pickup_delay", B, Some(Write)), // entity write
    op("entity.rs", "HostEntity", "get_nbt", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("entity.rs", "HostEntity", "drop", A, None), // handle conversion / identity
    op("entity.rs", "HostEntityWithStore", "teleport", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "teleport_with_rotation", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_pose", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_swimming", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_vehicle", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "add_passenger", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "remove_passenger", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "eject_passengers", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "merge_nbt", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_item_stack", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_sneaking", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_sprinting", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_invisible", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_glowing", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_fall_flying", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_on_fire", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_custom_name", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_custom_name_visible", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_freeze_ticks", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_visual_fire", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "set_remaining_air", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "remove", B, Some(Write)), // entity write
    op("entity.rs", "HostEntityWithStore", "clear_custom_name", B, Some(Write)), // entity write
    op("events/mod.rs", "HostEvent", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("events/mod.rs", "HostEvent", "impl_event_getter_setter!", A, None), // event object getters/setters (304 pairs)
    op("gametest.rs", "Host", "register", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "Host", "register_async", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "Host", "set_after_batch_callback", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "Host", "set_before_batch_callback", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "Host", "spawn_simulated_player", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSculkSpreader", "get_max_charge", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSculkSpreader", "add_cursors_with_offset", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSculkSpreader", "get_cursor_position", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSculkSpreader", "get_number_of_cursors", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSculkSpreader", "get_total_charge", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSculkSpreader", "drop", A, None), // handle conversion / identity
    op("gametest.rs", "HostRegistrationBuilder", "batch", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostRegistrationBuilder", "max_attempts", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostRegistrationBuilder", "max_ticks", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostRegistrationBuilder", "padding", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostRegistrationBuilder", "required", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostRegistrationBuilder", "required_successful_attempts", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostRegistrationBuilder", "rotate_test", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostRegistrationBuilder", "setup_ticks", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostRegistrationBuilder", "structure_location", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostRegistrationBuilder", "structure_name", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostRegistrationBuilder", "tag", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostRegistrationBuilder", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostGameTestSequence", "then_execute", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostGameTestSequence", "then_execute_after", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostGameTestSequence", "then_execute_for", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostGameTestSequence", "then_fail", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostGameTestSequence", "then_idle", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostGameTestSequence", "then_succeed", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostGameTestSequence", "then_wait", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostGameTestSequence", "then_wait_after", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostGameTestSequence", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("gametest.rs", "HostSimulatedPlayer", "as_player", A, None), // handle conversion / identity
    op("gametest.rs", "HostSimulatedPlayer", "get_head_rotation", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "get_is_sprinting", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "set_is_sprinting", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "attack", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "attack_entity", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "break_block", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "chat", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "disconnect", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "drop_selected_item", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "fly", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "give_item", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "glide", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "interact", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "interact_with_block", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "interact_with_entity", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "jump", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "look_at_block", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "look_at_entity", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "look_at_location", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "move_", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "move_relative", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "move_to_block", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "move_to_location", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "navigate_to_block", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "navigate_to_entity", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "navigate_to_location", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "navigate_to_locations", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "respawn", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "rotate_body", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "set_body_rotation", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "set_item", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "start_build", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "stop_breaking_block", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "stop_build", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "stop_flying", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "stop_gliding", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "stop_interacting", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "stop_moving", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "stop_swimming", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "stop_using_item", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "swim", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "use_item", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "use_item_in_slot", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "use_item_in_slot_on_block", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "use_item_on_block", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostSimulatedPlayer", "drop", A, None), // handle conversion / identity
    op("gametest.rs", "HostTest", "assert", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_block_present", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_block_state", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_can_reach_location", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_container_contains", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_container_empty", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_entity_has_armor", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_entity_has_component", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_entity_instance_present", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_entity_instance_present_in_area", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_entity_present", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_entity_present_in_area", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_entity_state", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_entity_touching", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_is_waterlogged", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_item_entity_count_is", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_item_entity_present", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "assert_redstone_power", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "destroy_block", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "fail", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "fail_if", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "get_dimension", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "get_fence_connectivity", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "get_sculk_spreader", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "get_test_direction", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "idle", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "is_cleaning_up", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "is_completed", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "kill_all_entities", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "on_player_jump", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "press_button", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "print", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "pull_lever", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "pulse_redstone", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "relative_block_location", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "relative_location", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "remove_simulated_player", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "rotate_direction", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "rotate_vector", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "run_after_delay", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "run_at_tick_time", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "run_on_finish", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "set_block_permutation", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "set_block_type", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "set_fluid_container", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "set_tnt_fuse", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "spawn", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "spawn_at_location", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "spawn_item", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "spawn_simulated_player", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "spawn_without_behaviors", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "spawn_without_behaviors_at_location", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "spread_from_face_toward_direction", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "start_sequence", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "succeed", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "succeed_if", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "succeed_on_tick", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "succeed_on_tick_when", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "succeed_when", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "succeed_when_block_present", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "succeed_when_entity_has_component", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "succeed_when_entity_present", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "trigger_internal_block_event", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "until", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "walk_to", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "walk_to_location", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "world_block_location", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "world_location", B, Some(Write)), // game tests (global/lockstep only)
    op("gametest.rs", "HostTest", "drop", A, None), // handle conversion / identity
    op("gui.rs", "HostGui", "new", A, None), // gui settings (plugin-owned)
    op("gui.rs", "HostGui", "drop", A, None), // handle conversion / identity
    op("gui.rs", "HostGuiWithStore", "get_inventory", A, None), // handle conversion / identity
    op("gui.rs", "HostGuiWithStore", "set_item", A, None), // plugin-owned GUI inventory, leaf RwLock (viewers read it under the same lock)
    op("gui.rs", "HostGuiWithStore", "get_item", A, None), // plugin-owned GUI inventory, leaf RwLock
    op("gui.rs", "HostGuiWithStore", "get_type", A, None), // gui settings (plugin-owned)
    op("gui.rs", "HostGuiWithStore", "get_title", A, None), // gui settings (plugin-owned)
    op("gui.rs", "HostGuiWithStore", "get_size", A, None), // gui settings (plugin-owned)
    op("gui.rs", "HostGuiWithStore", "clear_items", A, None), // plugin-owned GUI inventory, leaf RwLock
    op("gui.rs", "HostGuiWithStore", "set_allow_grab_items", A, None), // gui settings (plugin-owned)
    op("gui.rs", "HostGuiWithStore", "get_allow_grab_items", A, None), // gui settings (plugin-owned)
    op("gui.rs", "HostGuiWithStore", "set_allow_put_items", A, None), // gui settings (plugin-owned)
    op("gui.rs", "HostGuiWithStore", "get_allow_put_items", A, None), // gui settings (plugin-owned)
    op("i18n.rs", "Host", "translate", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("i18n.rs", "Host", "load_translations", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("inventory.rs", "HostInventory", "get_size", A, None), // constant
    op("inventory.rs", "HostInventory", "is_empty", B, Some(Read)), // inventory read
    op("inventory.rs", "HostInventory", "get_item", B, Some(Read)), // inventory read
    op("inventory.rs", "HostInventory", "get_all_items", B, Some(Read)), // inventory read
    op("inventory.rs", "HostInventory", "get_storage_contents", B, Some(Read)), // inventory read
    op("inventory.rs", "HostInventory", "count_item", B, Some(Read)), // inventory read
    op("inventory.rs", "HostInventory", "contains_item", B, Some(Read)), // inventory read
    op("inventory.rs", "HostInventory", "get_max_stack_size", A, None), // constant
    op("inventory.rs", "HostInventory", "first_empty", B, Some(Read)), // inventory read
    op("inventory.rs", "HostInventory", "first_by_id", B, Some(Read)), // inventory read
    op("inventory.rs", "HostInventory", "all_slots_by_id", B, Some(Read)), // inventory read
    op("inventory.rs", "HostInventory", "drop", A, None), // handle conversion / identity
    op("inventory.rs", "HostInventoryWithStore", "set_item", B, Some(Write)), // inventory write
    op("inventory.rs", "HostInventoryWithStore", "replace_item", B, Some(Write)), // inventory write
    op("inventory.rs", "HostInventoryWithStore", "remove_item", B, Some(Write)), // inventory write
    op("inventory.rs", "HostInventoryWithStore", "clear", B, Some(Write)), // inventory write
    op("inventory.rs", "HostInventoryWithStore", "set_all_items", B, Some(Write)), // inventory write
    op("inventory.rs", "HostInventoryWithStore", "set_storage_contents", B, Some(Write)), // inventory write
    op("inventory.rs", "HostInventoryWithStore", "add_item", B, Some(Write)), // inventory write
    op("inventory.rs", "HostInventoryWithStore", "add_items", B, Some(Write)), // inventory write
    op("inventory.rs", "HostInventoryWithStore", "remove_item_stack", B, Some(Write)), // inventory write
    op("inventory.rs", "HostInventoryWithStore", "remove_item_stacks", B, Some(Write)), // inventory write
    op("inventory.rs", "HostInventoryWithStore", "remove_matching", B, Some(Write)), // inventory write
    op("inventory.rs", "HostInventoryWithStore", "remove_by_id", B, Some(Write)), // inventory write
    op("inventory.rs", "HostInventoryWithStore", "remove_all_by_id", B, Some(Write)), // inventory write
    op("inventory.rs", "HostInventoryWithStore", "first_matching", B, Some(Read)), // inventory read
    op("inventory.rs", "HostInventoryWithStore", "contains_at_least", B, Some(Read)), // inventory read
    op("inventory.rs", "HostInventoryWithStore", "count_matching", B, Some(Read)), // inventory read
    op("inventory.rs", "HostInventoryWithStore", "has_space_for", B, Some(Read)), // inventory read
    op("inventory.rs", "HostPlayerInventory", "as_inventory", A, None), // handle conversion / identity
    op("inventory.rs", "HostPlayerInventory", "get_cursor_item", B, Some(Read)), // inventory read
    op("inventory.rs", "HostPlayerInventory", "get_storage_contents", B, Some(Read)), // inventory read
    op("inventory.rs", "HostPlayerInventory", "get_armor_contents", B, Some(Read)), // inventory read
    op("inventory.rs", "HostPlayerInventory", "get_main_hand", B, Some(Read)), // inventory read
    op("inventory.rs", "HostPlayerInventory", "get_item_in_hand", B, Some(Read)), // inventory read
    op("inventory.rs", "HostPlayerInventory", "get_selected_slot", B, Some(Read)), // inventory read
    op("inventory.rs", "HostPlayerInventory", "set_selected_slot", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventory", "get_helmet", B, Some(Read)), // inventory read
    op("inventory.rs", "HostPlayerInventory", "get_chestplate", B, Some(Read)), // inventory read
    op("inventory.rs", "HostPlayerInventory", "get_leggings", B, Some(Read)), // inventory read
    op("inventory.rs", "HostPlayerInventory", "get_boots", B, Some(Read)), // inventory read
    op("inventory.rs", "HostPlayerInventory", "get_off_hand", B, Some(Read)), // inventory read
    op("inventory.rs", "HostPlayerInventory", "drop", A, None), // handle conversion / identity
    op("inventory.rs", "HostPlayerInventoryWithStore", "give_item", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "set_cursor_item", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "set_item_in_hand", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "set_storage_contents", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "set_armor_contents", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "set_main_hand", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "set_helmet", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "set_chestplate", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "set_leggings", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "set_boots", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "set_off_hand", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "clear_armor", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "clear_main", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "clear_all", B, Some(Write)), // inventory write
    op("inventory.rs", "HostPlayerInventoryWithStore", "sync", B, Some(Write)), // inventory write
    op("ipc.rs", "HostWithStore", "send_ipc_message", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "ItemStackInterfaceHost", "is_item_in_tag", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "ItemStackInterfaceHost", "get_items_in_tag", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "ItemStackInterfaceHost", "get_item_tags", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStack", "new", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStack", "from_nbt", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStack", "snapshot", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStack", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_registry_key", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_count", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "set_count", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_max_count", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "clone", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "with_count", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "is_similar", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_damage", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "set_damage", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "damage_item", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_max_damage", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "is_damageable", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "is_unbreakable", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "set_unbreakable", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "has_tag", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_tags", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "is_correct_for_drops", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_mining_speed", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_repair_cost", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "set_repair_cost", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_item_model", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "set_item_model", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_enchantment_glint_override", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "set_enchantment_glint_override", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_enchantments", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "add_enchantment", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "remove_enchantment", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_custom_enchantments", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "add_custom_enchantment", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "remove_custom_enchantment", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_custom_enchantment_level", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "has_custom_enchantment", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_attribute_modifiers", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "add_attribute_modifier", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "remove_attribute_modifiers", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "clear_attribute_modifiers", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_lore", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "set_lore", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "add_lore", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_custom_name", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "set_custom_name", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "set_custom_data", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_custom_data", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "remove_custom_data", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "has_custom_data", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_components", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "set_component", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "remove_component", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "to_nbt", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "get_raw_custom_data", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("item_stack.rs", "HostItemStackWithStore", "set_raw_custom_data", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("living_entity.rs", "HostLivingEntity", "as_entity", A, None), // handle conversion / identity
    op("living_entity.rs", "HostLivingEntity", "as_mob", A, None), // handle conversion / identity
    op("living_entity.rs", "HostLivingEntity", "is_mob", A, None), // handle conversion / identity
    op("living_entity.rs", "HostLivingEntity", "get_health", A, None), // entity atomic/snapshot read
    op("living_entity.rs", "HostLivingEntity", "set_health", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntity", "get_max_health", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("living_entity.rs", "HostLivingEntity", "is_dead", A, None), // entity atomic/snapshot read
    op("living_entity.rs", "HostLivingEntity", "get_no_damage_ticks", A, None), // entity atomic/snapshot read
    op("living_entity.rs", "HostLivingEntity", "set_no_damage_ticks", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntity", "get_last_damage", A, None), // entity atomic/snapshot read
    op("living_entity.rs", "HostLivingEntity", "set_last_damage", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntity", "get_absorption", A, None), // entity atomic/snapshot read
    op("living_entity.rs", "HostLivingEntity", "set_absorption", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntity", "get_attribute_value", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("living_entity.rs", "HostLivingEntity", "get_attribute_base", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("living_entity.rs", "HostLivingEntity", "get_attribute_modifiers", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("living_entity.rs", "HostLivingEntity", "get_equipment", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("living_entity.rs", "HostLivingEntity", "get_age", A, None), // entity atomic/snapshot read
    op("living_entity.rs", "HostLivingEntity", "set_age", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntity", "has_effect", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("living_entity.rs", "HostLivingEntity", "get_effect", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("living_entity.rs", "HostLivingEntity", "get_active_effects", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("living_entity.rs", "HostLivingEntity", "is_climbing", A, None), // entity atomic/snapshot read
    op("living_entity.rs", "HostLivingEntity", "is_gliding", A, None), // entity atomic/snapshot read
    op("living_entity.rs", "HostLivingEntity", "is_riptiding", A, None), // entity atomic/snapshot read
    op("living_entity.rs", "HostLivingEntity", "is_sleeping", A, None), // entity atomic/snapshot read
    op("living_entity.rs", "HostLivingEntity", "is_blocking", A, None), // entity snapshot / client-only state
    op("living_entity.rs", "HostLivingEntity", "drop", A, None), // handle conversion / identity
    op("living_entity.rs", "HostLivingEntityWithStore", "set_equipment", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "heal", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "damage", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "damage_from", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "attack", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "die", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "add_effect", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "remove_effect", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "clear_effects", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "swing_hand", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "set_max_health", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "set_attribute_base", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "add_attribute_modifier", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "remove_attribute_modifier", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "reset_attribute", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "reset_all_attributes", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "clear_equipment", B, Some(Write)), // entity write
    op("living_entity.rs", "HostLivingEntityWithStore", "send_system_message", A, None), // packets / client-only state
    op("logging.rs", "Host", "log", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("logging.rs", "Host", "log_tracing", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("mob.rs", "HostMob", "as_entity", A, None), // handle conversion / identity
    op("mob.rs", "HostMob", "as_living", A, None), // handle conversion / identity
    op("mob.rs", "HostMob", "add_ai_goal", B, Some(Write)), // entity write
    op("mob.rs", "HostMob", "add_custom_ai_goal", B, Some(Write)), // entity write
    op("mob.rs", "HostMob", "set_ai_disabled", B, Some(Write)), // entity write
    op("mob.rs", "HostMob", "is_ai_disabled", A, None), // entity atomic/snapshot read
    op("mob.rs", "HostMob", "set_target", B, Some(Write)), // entity write
    op("mob.rs", "HostMob", "get_target", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("mob.rs", "HostMob", "navigate_to_pos", B, Some(Write)), // entity write
    op("mob.rs", "HostMob", "navigate_to_entity", B, Some(Write)), // entity write
    op("mob.rs", "HostMob", "stop_navigation", B, Some(Write)), // entity write
    op("mob.rs", "HostMob", "is_navigating", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("mob.rs", "HostMob", "has_reached_destination", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("mob.rs", "HostMob", "set_navigation_speed", B, Some(Write)), // entity write
    op("mob.rs", "HostMob", "can_reach", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("mob.rs", "HostMob", "set_pathfinding_malus", B, Some(Write)), // entity write
    op("mob.rs", "HostMob", "get_pathfinding_malus", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("mob.rs", "HostMob", "look_at", B, Some(Write)), // entity write
    op("mob.rs", "HostMob", "look_at_entity", B, Some(Write)), // entity write
    op("mob.rs", "HostMob", "get_mob_data", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("mob.rs", "HostMob", "get_freeze_ticks", A, None), // entity atomic/snapshot read
    op("mob.rs", "HostMob", "drop", A, None), // handle conversion / identity
    op("mob.rs", "HostMobWithStore", "clear_ai_goals", B, Some(Write)), // entity write
    op("mob.rs", "HostMobWithStore", "set_freeze_ticks", B, Some(Write)), // entity write
    op("mob.rs", "HostMobWithStore", "set_mob_data", B, Some(Write)), // entity write
    op("player.rs", "Host", "get_world_players", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_inventory", A, None), // handle conversion / identity
    op("player.rs", "HostPlayer", "get_ender_chest", A, None), // handle conversion / identity
    op("player.rs", "HostPlayer", "get_inventory_item", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "get_ender_chest_item", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "get_item_in_hand", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "as_entity", A, None), // handle conversion / identity
    op("player.rs", "HostPlayer", "get_id", A, None), // handle conversion / identity
    op("player.rs", "HostPlayer", "get_name", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_position", A, None), // handle conversion / identity
    op("player.rs", "HostPlayer", "get_yaw", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_pitch", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_world", A, None), // handle conversion / identity
    op("player.rs", "HostPlayer", "get_gamemode", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_locale", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_ping", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_permission_level", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "set_permission", A, None), // permission (leaf)
    op("player.rs", "HostPlayer", "unset_permission", A, None), // permission (leaf)
    op("player.rs", "HostPlayer", "has_permission_set", A, None), // permission (leaf)
    op("player.rs", "HostPlayer", "get_display_name", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_tab_list_name", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_camera_entity_id", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "is_sneaking", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "is_sprinting", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "is_on_ground", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "is_sleeping", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_sleeping_position", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_sleep_ticks", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "is_sleeping_ignored", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "set_sleeping_ignored", B, Some(Write)), // entity write
    op("player.rs", "HostPlayer", "set_movement_locked", B, Some(Write)), // entity write
    op("player.rs", "HostPlayer", "is_movement_locked", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_freeze_ticks", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "has_effect", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "get_effect", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "get_active_effects", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "get_post_effects", A, None), // entity snapshot / client-only state
    op("player.rs", "HostPlayer", "has_post_effect", A, None), // entity snapshot / client-only state
    op("player.rs", "HostPlayer", "get_statistic", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "set_statistic", B, Some(Write)), // entity write
    op("player.rs", "HostPlayer", "get_custom_statistic", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "set_custom_statistic", B, Some(Write)), // entity write
    op("player.rs", "HostPlayer", "get_team", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_cooldown", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "is_on_cooldown", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_player_time", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "is_player_time_relative", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "set_player_weather", A, None), // packets / client-only state
    op("player.rs", "HostPlayer", "reset_player_weather", A, None), // packets / client-only state
    op("player.rs", "HostPlayer", "get_player_weather", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_compass_target", A, None), // entity snapshot / client-only state
    op("player.rs", "HostPlayer", "set_respawn_location", B, Some(Write)), // entity write
    op("player.rs", "HostPlayer", "get_respawn_location", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_last_death_location", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_client_view_distance", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "hide_player", A, None), // packets / client-only state
    op("player.rs", "HostPlayer", "show_player", A, None), // packets / client-only state
    op("player.rs", "HostPlayer", "can_see", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "set_entity_visible", A, None), // packets / client-only state
    op("player.rs", "HostPlayer", "can_see_player", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_item_cooldown", A, None), // entity snapshot / client-only state
    op("player.rs", "HostPlayer", "has_item_cooldown", A, None), // entity snapshot / client-only state
    op("player.rs", "HostPlayer", "ray_trace_block", B, Some(Read)), // block/entity read along a ray
    op("player.rs", "HostPlayer", "ray_trace_entity", B, Some(Read)), // block/entity read along a ray
    op("player.rs", "HostPlayer", "get_target_entity", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "get_target_block", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "get_target_block_exact", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "launch_projectile", A, None), // not implemented (ignores its handle)
    op("player.rs", "HostPlayer", "get_selected_slot", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "get_open_screen", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "has_open_inventory", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "get_health", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_max_health", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "get_food_level", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_saturation", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_exhaustion", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_absorption", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_experience_level", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_experience_progress", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_experience_points", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_exp_to_level", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "is_flying", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_abilities", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_ip", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_skin", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "set_skin", B, Some(Write)), // entity write
    op("player.rs", "HostPlayer", "get_skin_parts", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_advancement_progress", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "has_advancement", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_completed_advancements", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "get_selected_advancement_tab", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "as_java", A, None), // handle conversion / identity
    op("player.rs", "HostPlayer", "as_bedrock", A, None), // handle conversion / identity
    op("player.rs", "HostPlayer", "can_harvest_block", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "get_mining_speed", B, Some(Read)), // entity relation/inventory/effect/attribute/AI read
    op("player.rs", "HostPlayer", "get_port", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "clear_respawn_location", B, Some(Write)), // entity write
    op("player.rs", "HostPlayer", "get_respawn_location_full", A, None), // entity atomic/snapshot read
    op("player.rs", "HostPlayer", "drop", A, None), // handle conversion / identity
    op("player.rs", "HostPlayerWithStore", "open_sign_editor", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_velocity", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "apply_knockback", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_server_links", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "remove_effect", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "increment_statistic", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "increment_custom_statistic", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "sleep", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "wake_up", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_respawn_location_full", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "perform_command", B, Some(Write)), // core entry point: commands borrow lazily (S8)
    op("player.rs", "HostPlayerWithStore", "chat", B, Some(Write)), // core entry point: commands borrow lazily (S8)
    op("player.rs", "HostPlayerWithStore", "send_equipment_change", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_item_in_hand", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_inventory_item", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "damage_item_in_slot", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "damage_held_item", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "damage_item_stack", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "break_block", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "swing_hand", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_ender_chest_item", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "clear_ender_chest", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "delete_message_by_signature", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "delete_message_by_id", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "transfer", A, None), // disconnect only; the removal runs later as its own root (S12)
    op("player.rs", "HostPlayerWithStore", "open_ender_chest", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_gamemode", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_permission_level", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "has_permission", A, None), // permission (leaf)
    op("player.rs", "HostPlayerWithStore", "add_effect", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "add_post_effect", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "remove_post_effect", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "clear_post_effects", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "send_post_effects", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "heal", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "damage", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "kill", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "teleport", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "teleport_world", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "respawn", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "open_gui", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "close_inventory", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "close_container", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_open_screen_slot", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_open_anvil_cost", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "resend_open_screen", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "drop_held_item", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "drop_item", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "ban", A, None), // disconnect only; the removal runs later as its own root (S12)
    op("player.rs", "HostPlayerWithStore", "ban_ip", A, None), // disconnect only; the removal runs later as its own root (S12)
    op("player.rs", "HostPlayerWithStore", "set_food_level", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_experience_level", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_experience_progress", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_experience_points", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "add_experience_levels", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "add_experience_points", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "award_advancement_criterion", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "award_advancement", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_display_name", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_tab_list_name", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "send_system_message", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_camera", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_camera_entity_id", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "reset_camera", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "play_sound", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "play_sound_at", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "stop_sound", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "play_custom_sound", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "play_custom_sound_at", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "stop_custom_sound", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "stop_all_sounds", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "spawn_particles", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "send_block_change", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "reset_block_change", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "send_hurt_animation", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "send_block_damage", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "look_at", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "add_custom_chat_completions", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "remove_custom_chat_completions", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_custom_chat_completions", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "open_book", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_sneaking", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_sprinting", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_freeze_ticks", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "clear_effects", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "send_stats", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "start_cooldown", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_allow_flight", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_fly_speed", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_walk_speed", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_invulnerable", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_player_time", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "reset_player_time", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_compass_target", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_tab_list_ping", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_item_cooldown", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_tab_list_header_footer", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_tab_list_order", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_tab_list_latency", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_tab_list_listed", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "show_title", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "show_subtitle", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "show_actionbar", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "send_title_animation", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "set_health", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_max_health", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_saturation", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_exhaustion", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_absorption", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_flying", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_abilities", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_skin_parts", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "revoke_advancement_criterion", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "revoke_advancement", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "set_selected_advancement_tab", B, Some(Write)), // entity write
    op("player.rs", "HostPlayerWithStore", "clear_display_name", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "send_health", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "reset_title", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "play_sound_at_with_seed", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "play_entity_sound", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "spawn_particle_raw", A, None), // packets / client-only state
    op("player.rs", "HostPlayerWithStore", "send_bossbar_raw", A, None), // packets / client-only state
    op("player.rs", "HostJavaPlayer", "get_version", A, None), // connection info / packets
    op("player.rs", "HostJavaPlayer", "get_connection_id", A, None), // connection info / packets
    op("player.rs", "HostJavaPlayer", "get_brand", A, None), // connection info / packets
    op("player.rs", "HostJavaPlayer", "get_server_address", A, None), // connection info / packets
    op("player.rs", "HostJavaPlayer", "get_settings", A, None), // connection info / packets
    op("player.rs", "HostJavaPlayer", "get_scoreboard", A, None), // handle conversion / identity
    op("player.rs", "HostJavaPlayer", "send_raw_packet_data_unobserved", A, None), // packets / client-only state
    op("player.rs", "HostJavaPlayer", "drop", A, None), // handle conversion / identity
    op("player.rs", "HostJavaPlayerWithStore", "send_packet", A, None), // packets / client-only state
    op("player.rs", "HostJavaPlayerWithStore", "send_tab_list_entries", A, None), // packets / client-only state
    op("player.rs", "HostJavaPlayerWithStore", "send_custom_payload", A, None), // packets / client-only state
    op("player.rs", "HostJavaPlayerWithStore", "send_resource_pack", A, None), // packets / client-only state
    op("player.rs", "HostJavaPlayerWithStore", "remove_resource_pack", A, None), // packets / client-only state
    op("player.rs", "HostJavaPlayerWithStore", "clear_resource_packs", A, None), // packets / client-only state
    op("player.rs", "HostJavaPlayerWithStore", "show_dialog", A, None), // packets / client-only state
    op("player.rs", "HostJavaPlayerWithStore", "clear_dialog", A, None), // packets / client-only state
    op("player.rs", "HostJavaPlayerWithStore", "kick", A, None), // disconnect only; the removal runs later as its own root (S12)
    op("player.rs", "HostJavaPlayerWithStore", "send_raw_packet", A, None), // packets / client-only state
    op("player.rs", "HostJavaPlayerWithStore", "reset_scoreboard", A, None), // packets / client-only state
    op("player.rs", "HostJavaPlayerWithStore", "send_game_event", A, None), // packets / client-only state
    op("player.rs", "HostJavaPlayerWithStore", "send_entity_status", A, None), // packets / client-only state
    op("player.rs", "HostBedrockPlayer", "get_version", A, None), // connection info / packets
    op("player.rs", "HostBedrockPlayer", "get_protocol_version", A, None), // connection info / packets
    op("player.rs", "HostBedrockPlayer", "get_connection_id", A, None), // connection info / packets
    op("player.rs", "HostBedrockPlayer", "get_ability", A, None), // connection info / packets
    op("player.rs", "HostBedrockPlayer", "get_status_flag", A, None), // connection info / packets
    op("player.rs", "HostBedrockPlayer", "get_settings", A, None), // connection info / packets
    op("player.rs", "HostBedrockPlayer", "get_scoreboard", A, None), // handle conversion / identity
    op("player.rs", "HostBedrockPlayer", "drop", A, None), // handle conversion / identity
    op("player.rs", "HostBedrockPlayerWithStore", "set_status_flag", B, Some(Write)), // player state write
    op("player.rs", "HostBedrockPlayerWithStore", "send_packet", A, None), // packets / client-only state
    op("player.rs", "HostBedrockPlayerWithStore", "open_form", A, None), // packets / client-only state
    op("player.rs", "HostBedrockPlayerWithStore", "send_resource_packs_info", A, None), // packets / client-only state
    op("player.rs", "HostBedrockPlayerWithStore", "kick", A, None), // disconnect only; the removal runs later as its own root (S12)
    op("player.rs", "HostBedrockPlayerWithStore", "send_raw_packet", A, None), // packets / client-only state
    op("player.rs", "HostBedrockPlayerWithStore", "set_ability", B, Some(Write)), // player state write
    op("player.rs", "HostBedrockPlayerWithStore", "reset_scoreboard", A, None), // packets / client-only state
    op("plugin_data.rs", "Host", "get_save_folder", A, None), // snapshot read / generation query
    op("plugin_data.rs", "Host", "get", A, None), // snapshot read / generation query
    op("plugin_data.rs", "Host", "update", B, Some(Write)), // entity/chunk/player data write
    op("plugin_data.rs", "Host", "get_entity_changes", B, Some(Read)), // NBT of every entity added since `since`, world-wide (S5 frequency review: was A; hot, polled every tick). S8 todo 21: borrows nothing when the log holds the NBT
    op("plugin_data.rs", "Host", "get_named_statistic", A, None), // snapshot read / generation query
    op("plugin_data.rs", "Host", "set_named_statistic", B, Some(Write)), // entity/chunk/player data write
    op("plugin_data.rs", "Host", "get_known_recipes", A, None), // snapshot read / generation query
    op("plugin_data.rs", "Host", "get_fishing_hook", A, None), // snapshot read / generation query
    op("plugin_data.rs", "Host", "get_awarded_criteria", A, None), // snapshot read / generation query
    op("plugin_data.rs", "HostWithStore", "update_unloaded", B, Some(Write)), // entity/chunk/player data write
    op("plugin_data.rs", "HostWithStore", "locate_structure", A, None), // snapshot read / generation query
    op("plugin_data.rs", "HostWithStore", "locate_biome", A, None), // snapshot read / generation query
    op("plugin_data.rs", "HostWithStore", "render_biome_preview", A, None), // snapshot read / generation query
    op("plugin_data.rs", "HostWithStore", "set_fishing_hook", B, Some(Write)), // entity/chunk/player data write
    op("plugin_data.rs", "HostWithStore", "pull_hooked_entity", B, Some(Write)), // entity/chunk/player data write
    op("plugin_data.rs", "HostWithStore", "retrieve_fishing_hook", B, Some(Write)), // entity/chunk/player data write
    op("plugin_data.rs", "HostWithStore", "award_recipes", B, Some(Write)), // entity/chunk/player data write
    op("plugin_data.rs", "HostWithStore", "reset_recipes", B, Some(Write)), // entity/chunk/player data write
    op("recipe.rs", "HostRecipeManager", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("recipe.rs", "HostRecipeManagerWithStore", "register_shaped", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("recipe.rs", "HostRecipeManagerWithStore", "register_shapeless", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("recipe.rs", "HostRecipeManagerWithStore", "register_cooking", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scheduler.rs", "Host", "schedule_delayed_task", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scheduler.rs", "Host", "schedule_repeating_task", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scheduler.rs", "Host", "cancel_task", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scheduler.rs", "Host", "region_schedule", A, None), // Folia phase 2: queues a plugin task, reads the owner map
    op("scheduler.rs", "Host", "entity_schedule", A, None), // Folia phase 2: queues a plugin task, reads entity positions
    op("scheduler.rs", "Host", "is_owned_by_current_region", A, None), // Folia phase 2: owner map read
    op("scheduler.rs", "Host", "is_entity_owned_by_current_region", A, None), // Folia phase 2: owner map and entity position read
    op("scoreboard.rs", "HostScoreboard", "add_objective", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "update_objective", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "remove_objective", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "set_display_slot", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "clear_display_slot", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "update_score", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "add_score", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "get_score", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "get_scores", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "get_objective_scores", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "remove_score", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "reset_entity_scores", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "get_objectives", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "has_objective", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "get_objective_at_slot", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "create_team", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "remove_team", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "update_team", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "add_player_to_team", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "remove_player_from_team", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "clear_team_players", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "get_teams", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "get_team", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "get_team_players", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "get_player_team", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostScoreboard", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "add_objective", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "update_objective", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "remove_objective", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "set_display_slot", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "clear_display_slot", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "update_score", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "add_score", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "get_score", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "get_scores", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "get_objective_scores", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "remove_score", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "reset_entity_scores", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "get_objectives", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "has_objective", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("scoreboard.rs", "HostBedrockScoreboard", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostServer", "get_sys_info", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_difficulty", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "is_difficulty_locked", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_player_count", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_mspt", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_tps", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_all_players", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_player_by_name", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_player_by_uuid", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_all_worlds", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_world_by_name", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_world_by_uuid", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "set_entity_visible_by_default", A, None), // packets / client-only state
    op("server.rs", "HostServer", "get_entity_by_uuid", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_block_state_id", B, Some(Read)), // block read
    op("server.rs", "HostServer", "has_world", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_players_in_world", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_player_count_in_world", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_max_players", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "is_hardcore", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "is_online_mode", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_motd", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "has_whitelist", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_allow_nether", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_allow_end", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_view_distance", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_simulation_distance", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_default_gamemode", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_spawn_protection_radius", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_port", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_minecraft_version", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_recipe_manager", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_op_manager", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_ban_manager", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_whitelist_manager", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_advancement", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_map", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "create_map", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "set_map_settings", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "take_map_viewers", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_all_advancement_ids", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_enchantment_manager", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_datapack_manager", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_all_permissions", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_java_ip", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_bedrock_ip", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_properties", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "is_pvp_enabled", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "is_whitelist_enforced", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_op_permission_level", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_idle_timeout", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "set_idle_timeout", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "set_default_gamemode", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "get_tick_info", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "list_sounds", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServer", "drop", A, None), // handle conversion / identity
    op("server.rs", "HostServerWithStore", "set_difficulty", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServerWithStore", "set_difficulty_locked", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServerWithStore", "get_enchantment", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServerWithStore", "get_all_enchantment_ids", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServerWithStore", "create_world", B, Some(Write)), // structural server-wide op
    op("server.rs", "HostServerWithStore", "create_world_with_settings", B, Some(Write)), // structural server-wide op
    op("server.rs", "HostServerWithStore", "unload_world", B, Some(Write)), // structural server-wide op
    op("server.rs", "HostServerWithStore", "save_all", B, Some(Write)), // structural server-wide op
    op("server.rs", "HostServerWithStore", "broadcast_message", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServerWithStore", "shutdown", A, None), // stop signal only
    op("server.rs", "HostServerWithStore", "execute_command", B, Some(Write)), // core entry point: commands borrow lazily (S8)
    op("server.rs", "HostServerWithStore", "execute_builtin_command", B, Some(Write)), // core entry point: commands borrow lazily (S8)
    op("server.rs", "HostServerWithStore", "delete_message_by_signature", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServerWithStore", "delete_message_by_id", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServerWithStore", "broadcast_tab_list_header_footer", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServerWithStore", "set_tick_rate", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServerWithStore", "set_tick_frozen", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostServerWithStore", "set_server_links", A, None), // server config, lookups, broadcasts, global atomics
    op("server.rs", "HostOpManager", "is_op", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostOpManager", "get_op", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostOpManager", "get_permission_level", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostOpManager", "list_ops", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostOpManager", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostOpManagerWithStore", "op_player", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostOpManagerWithStore", "deop_player", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostBanManager", "is_player_banned", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostBanManager", "get_player_ban", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostBanManager", "unban_player", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostBanManager", "list_player_bans", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostBanManager", "is_ip_banned", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostBanManager", "get_ip_ban", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostBanManager", "unban_ip", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostBanManager", "list_ip_bans", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostBanManager", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostBanManagerWithStore", "ban_player", A, None), // disconnect only; the removal runs later as its own root (S12)
    op("server.rs", "HostBanManagerWithStore", "ban_ip", A, None), // disconnect only; the removal runs later as its own root (S12)
    op("server.rs", "HostWhitelistManager", "is_enabled", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostWhitelistManager", "is_whitelisted", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostWhitelistManager", "add_player", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostWhitelistManager", "remove_player", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostWhitelistManager", "list_entries", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostWhitelistManager", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("server.rs", "HostWhitelistManagerWithStore", "set_enabled", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "text", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "translate", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "translate_cross", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "entity_names", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "keybind", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "custom", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "from_legacy_string", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "from_legacy_string_with_code", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "from_json", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "to_json", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "add_child", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "add_text", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "get_text", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "encode", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "to_pretty_console", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "color_named", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "color_rgb", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "gradient_named", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "gradient", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "rainbow", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "bold", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "italic", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "underlined", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "strikethrough", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "obfuscated", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "insertion", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "font", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "shadow_color", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "click_open_url", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "click_open_file", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "click_run_command", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "click_suggest_command", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "click_change_page", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "click_copy_to_clipboard", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "hover_show_text", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "hover_show_item", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "hover_show_entity", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("text.rs", "HostTextComponent", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("uuid.rs", "Host", "generate", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("uuid.rs", "Host", "parse", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("uuid.rs", "Host", "to_string", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "resolve_block_state", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "block_state_to_info", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_block_by_id", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_block_by_name", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_all_blocks", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_all_block_names", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_block_count", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_block_state_count", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_states_for_block", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_states_for_block_id", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_state_ids_for_block_id", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_block_properties", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_block_from_state_id", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_block_from_state", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_default_state_from_block", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_default_state_from_block_id", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_block_state_by_id", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "is_block_in_tag", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "is_block_id_in_tag", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_blocks_in_tag", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_block_ids_in_tag", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_block_tags", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "is_entity_type_in_tag", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_entity_types_in_tag", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "Host", "get_entity_type_tags", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorld", "get_id", A, None), // handle conversion / identity
    op("world.rs", "HostWorld", "get_uuid", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_seed", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_border", A, None), // handle conversion / identity
    op("world.rs", "HostWorld", "get_world_border", A, None), // handle conversion / identity
    op("world.rs", "HostWorld", "get_spawn_location", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "set_spawn_location", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "is_chunk_loaded", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "is_chunk_force_loaded", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "set_chunk_force_loaded", B, Some(Write)), // world write
    op("world.rs", "HostWorld", "get_force_loaded_chunks", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_loaded_chunks", A, None), // handle conversion / identity
    op("world.rs", "HostWorld", "get_loaded_chunk_count", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_chunk", A, None), // handle conversion / identity
    op("world.rs", "HostWorld", "get_block_state_id", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "get_block_state", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "get_block", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "get_block_id", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "get_time_of_day", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_world_age", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_dimension", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_top_block_y", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "get_motion_blocking_height", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "is_raining", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "is_thundering", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_weather_duration", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "set_weather_duration", B, Some(Write)), // world clock / weather / world save
    op("world.rs", "HostWorld", "get_thunder_duration", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "set_thunder_duration", B, Some(Write)), // world clock / weather / world save
    op("world.rs", "HostWorld", "get_clear_weather_duration", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "set_clear_weather_duration", B, Some(Write)), // world clock / weather / world save
    op("world.rs", "HostWorld", "get_scoreboard", A, None), // handle conversion / identity
    op("world.rs", "HostWorld", "get_sea_level", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_min_y", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_max_y", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_height", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_logical_height", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_sky_light", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "set_sky_light", B, Some(Write)), // world write
    op("world.rs", "HostWorld", "get_block_light", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "set_block_light", B, Some(Write)), // world write
    op("world.rs", "HostWorld", "get_biome", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "set_biome", B, Some(Write)), // world write
    op("world.rs", "HostWorld", "get_entities", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "get_entity_states", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "get_entity_by_id", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_container_entity_items", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "get_entity_by_uuid", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_entities_in_box", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "ray_trace_blocks", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "ray_trace_block", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "ray_trace_entity", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "ray_trace_entities", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "get_block_entity", A, None), // handle conversion / identity
    op("world.rs", "HostWorld", "get_block_inventory", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "get_block_entity_nbt", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "set_chunk_generator", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_name", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "set_custom_data", A, None), // world plugin data (leaf)
    op("world.rs", "HostWorld", "get_custom_data", A, None), // plugin data read
    op("world.rs", "HostWorld", "remove_custom_data", A, None), // world plugin data (leaf)
    op("world.rs", "HostWorld", "has_custom_data", A, None), // plugin data read
    op("world.rs", "HostWorld", "get_game_rule", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_difficulty", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "set_difficulty", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorld", "get_heightmap_height", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorld", "drop", A, None), // handle conversion / identity
    op("world.rs", "HostWorldWithStore", "set_block_entity_nbt", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "set_container_slot", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "remove_block_entity", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "set_raining", B, Some(Write)), // world clock / weather / world save
    op("world.rs", "HostWorldWithStore", "set_thundering", B, Some(Write)), // world clock / weather / world save
    op("world.rs", "HostWorldWithStore", "create_explosion", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "spawn_entity", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "strike_lightning", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "save", B, Some(Write)), // world clock / weather / world save
    op("world.rs", "HostWorldWithStore", "set_block", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "set_block_by_id", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "set_block_by_name", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "set_block_state", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "is_chunk_generated", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorldWithStore", "load_chunk", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "get_chunk_at_async", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorldWithStore", "delete_chunk", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "break_block", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "break_block_as", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "break_block_naturally", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "get_block_drops", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorldWithStore", "is_preferred_tool", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostWorldWithStore", "drop_item", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "drop_item_naturally", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "drop_stack", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "spawn_experience_orb", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "spawn_entity_with_uuid", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "spawn_entity_from_nbt", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "spawn_item_with_uuid", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "spawn_experience_orb_with_uuid", B, Some(Write)), // world write
    op("world.rs", "HostWorldWithStore", "set_time_of_day", B, Some(Write)), // world clock / weather / world save
    op("world.rs", "HostWorldWithStore", "broadcast_system_message", A, None), // packets
    op("world.rs", "HostWorldWithStore", "play_sound", A, None), // packets
    op("world.rs", "HostWorldWithStore", "play_custom_sound", A, None), // packets
    op("world.rs", "HostWorldWithStore", "spawn_particle", A, None), // packets
    op("world.rs", "HostWorldWithStore", "play_sound_with_seed", A, None), // packets
    op("world.rs", "HostWorldWithStore", "spawn_particle_raw", A, None), // packets
    op("world.rs", "HostWorldWithStore", "set_game_rule", A, None), // world snapshot / leaf state
    op("world.rs", "HostWorldWithStore", "set_world_age", B, Some(Write)), // world clock / weather / world save
    op("world.rs", "HostChunk", "get_x", A, None), // world snapshot / leaf state
    op("world.rs", "HostChunk", "get_z", A, None), // world snapshot / leaf state
    op("world.rs", "HostChunk", "get_world", A, None), // handle conversion / identity
    op("world.rs", "HostChunk", "is_loaded", A, None), // world snapshot / leaf state
    op("world.rs", "HostChunk", "is_force_loaded", A, None), // world snapshot / leaf state
    op("world.rs", "HostChunk", "set_force_loaded", B, Some(Write)), // world write
    op("world.rs", "HostChunk", "get_entities", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostChunk", "get_inhabited_time", A, None), // world snapshot / leaf state
    op("world.rs", "HostChunk", "set_inhabited_time", B, Some(Write)), // world write
    op("world.rs", "HostChunk", "get_block_state_id", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostChunk", "get_block_state", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostChunk", "get_block", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostChunk", "set_block", B, Some(Write)), // world write
    op("world.rs", "HostChunk", "set_block_by_id", B, Some(Write)), // world write
    op("world.rs", "HostChunk", "set_block_state", B, Some(Write)), // world write
    op("world.rs", "HostChunk", "get_biome", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostChunk", "set_biome", B, Some(Write)), // world write
    op("world.rs", "HostChunk", "get_block_entity", A, None), // handle conversion / identity
    op("world.rs", "HostChunk", "get_top_block_y", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostChunk", "get_sections", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostChunk", "get_block_entity_positions", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostChunk", "get_sky_light", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostChunk", "get_block_light", B, Some(Read)), // block/entity/biome/light read
    op("world.rs", "HostChunk", "set_custom_data", B, Some(Write)), // plugin data write on a ticked object
    op("world.rs", "HostChunk", "get_custom_data", A, None), // plugin data read
    op("world.rs", "HostChunk", "remove_custom_data", B, Some(Write)), // plugin data write on a ticked object
    op("world.rs", "HostChunk", "has_custom_data", A, None), // plugin data read
    op("world.rs", "HostChunk", "drop", A, None), // handle conversion / identity
    op("world.rs", "HostWorldBorder", "get_center_x", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "get_center_z", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "get_center", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "get_diameter", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "get_size", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "get_target_diameter", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "get_target_speed", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "get_warning_distance", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "get_warning_delay", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "get_warning_time", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "get_damage_buffer", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "set_damage_buffer", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "get_damage_amount", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "set_damage_amount", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "contains", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "contains_pos", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "get_max_center_coordinate", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "set_max_center_coordinate", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorder", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorderWithStore", "set_center", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorderWithStore", "set_diameter", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorderWithStore", "set_warning_distance", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorderWithStore", "set_warning_delay", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorderWithStore", "reset", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorderWithStore", "set_size", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorderWithStore", "set_size_transition", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostWorldBorderWithStore", "set_warning_time", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostChunkBuffer", "get_x", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostChunkBuffer", "get_z", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostChunkBuffer", "get_min_y", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostChunkBuffer", "get_height", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostChunkBuffer", "set_block_state_id", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostChunkBuffer", "get_block_state_id", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostChunkBuffer", "fill_layer", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostChunkBuffer", "fill_range", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostChunkBuffer", "fill_cuboid", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostChunkBuffer", "set_biome", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostChunkBuffer", "fill_biome", A, None), // interface: plugin-owned, registry or leaf-locked state
    op("world.rs", "HostChunkBuffer", "drop", A, None), // interface: plugin-owned, registry or leaf-locked state
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::path::Path;

    /// Traits implemented for `PluginHostState` that are helpers, not WIT host interfaces.
    const HELPER_TRAITS: &[&str] = &["WorldHostStateExt", "FormsHostStateExt", "RequireServer"];

    struct ScannedFn {
        file: String,
        interface: String,
        name: String,
        line: usize,
        /// First statement line of the body, trimmed: the line after the one that opens the body,
        /// after any leading `use` items and nested `fn` items. Empty for macro groups.
        first: String,
    }

    /// Removes string and char literals and `//` comments, so braces inside them are not counted.
    fn code_only(line: &str) -> String {
        let mut out = String::new();
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' => {
                    while let Some(c) = chars.next() {
                        if c == '\\' {
                            chars.next();
                        } else if c == '"' {
                            break;
                        }
                    }
                }
                '\'' => {
                    // A char literal is 'x' or '\x'; a lifetime has no closing quote nearby.
                    let rest: String = chars.clone().take(3).collect();
                    let len = if rest.starts_with('\\') {
                        rest.find('\'').map(|i| i + 1)
                    } else if rest.chars().nth(1) == Some('\'') {
                        Some(2)
                    } else {
                        None
                    };
                    if let Some(len) = len {
                        for _ in 0..len {
                            chars.next();
                        }
                    }
                }
                '/' if chars.peek() == Some(&'/') => break,
                _ => out.push(c),
            }
        }
        out
    }

    /// The trait of an `impl` header for the host state; `$name` (a macro template) becomes
    /// `macro_name!`.
    fn impl_trait(header: &str, macro_name: Option<&str>) -> Option<String> {
        let header = header.strip_prefix("impl ")?.trim_end_matches('{').trim();
        let (path, target) = header.rsplit_once(" for ")?;
        let target = target.trim();
        if target != "PluginHostState" && target != "HasSelf<PluginHostState>" {
            return None;
        }
        let path = path.trim();
        let path = path.split('<').next()?;
        if path.starts_with('$') {
            return Some(format!("{}!", macro_name?));
        }
        Some(path.rsplit("::").next()?.to_string())
    }

    /// Net `{` minus `}` of a line, outside literals and comments.
    fn brace_delta(line: &str) -> i32 {
        code_only(line)
            .chars()
            .map(|c| match c {
                '{' => 1,
                '}' => -1,
                _ => 0,
            })
            .sum()
    }

    /// The first statement line of a body that starts at `start`, skipping leading items
    /// (`use` declarations and nested `fn`s, which must come before statements).
    fn first_statement(lines: &[&str], start: usize, end: usize) -> String {
        let mut k = start;
        while k < end {
            let line = lines[k].trim();
            if line.is_empty() {
                k += 1;
            } else if line.starts_with("use ") {
                while k < end && !lines[k].trim_end().ends_with(';') {
                    k += 1;
                }
                k += 1;
            } else if line.starts_with("fn ") {
                let mut depth = 0;
                let mut opened = false;
                while k < end {
                    opened |= lines[k].contains('{');
                    depth += brace_delta(lines[k]);
                    k += 1;
                    if opened && depth == 0 {
                        break;
                    }
                }
            } else {
                return line.to_string();
            }
        }
        String::new()
    }

    fn scan(file: &str, text: &str, out: &mut Vec<ScannedFn>) {
        let lines: Vec<&str> = text.lines().collect();
        let mut i = 0;
        let mut macro_name: Option<&str> = None;
        while i < lines.len() {
            if let Some(rest) = lines[i].strip_prefix("macro_rules! ") {
                macro_name = rest.split_whitespace().next();
            }
            let trimmed = lines[i].trim_start_matches(' ');
            let indent = lines[i].len() - trimmed.len();
            if !trimmed.starts_with("impl ") {
                i += 1;
                continue;
            }
            let mut header = trimmed.trim_end().to_string();
            let mut j = i;
            while !(header.ends_with('{') || header.ends_with("{}")) && j + 1 < lines.len() {
                j += 1;
                header.push(' ');
                header.push_str(lines[j].trim());
            }
            if header.ends_with("{}") {
                i = j + 1;
                continue;
            }
            let Some(interface) = impl_trait(&header, macro_name) else {
                i = j + 1;
                continue;
            };
            let mut depth = 0i32;
            let mut end = j;
            let mut started = false;
            while end < lines.len() {
                for c in code_only(lines[end]).chars() {
                    match c {
                        '{' => {
                            depth += 1;
                            started = true;
                        }
                        '}' => depth -= 1,
                        _ => {}
                    }
                }
                if started && depth == 0 {
                    break;
                }
                end += 1;
            }
            if !HELPER_TRAITS.contains(&interface.as_str()) {
                let fn_indent = " ".repeat(indent + 4);
                for t in (j + 1)..end {
                    let Some(line) = lines[t].strip_prefix(fn_indent.as_str()) else {
                        continue;
                    };
                    // A macro that expands to host fns (`impl_event_getter_setter!(..)`) is one
                    // group entry named `macro!`.
                    if let Some((name, _)) = line.split_once("!(")
                        && !name.is_empty()
                        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
                    {
                        out.push(ScannedFn {
                            file: file.to_string(),
                            interface: interface.clone(),
                            name: format!("{name}!"),
                            line: t + 1,
                            first: String::new(),
                        });
                        continue;
                    }
                    let rest = line
                        .strip_prefix("async fn ")
                        .or_else(|| line.strip_prefix("fn "));
                    let Some(rest) = rest else { continue };
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_')
                        .collect();
                    let mut u = t;
                    while !lines[u].trim_end().ends_with('{') && u + 1 < end {
                        u += 1;
                    }
                    out.push(ScannedFn {
                        file: file.to_string(),
                        interface: interface.clone(),
                        name,
                        line: t + 1,
                        first: first_statement(&lines, u + 1, end),
                    });
                }
            }
            i = end + 1;
        }
    }

    fn sources() -> Vec<(String, String)> {
        fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, String)>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, base, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let rel = path
                        .strip_prefix(base)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    if rel != "host_ops.rs" {
                        out.push((rel, std::fs::read_to_string(&path).unwrap()));
                    }
                }
            }
        }
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut out = Vec::new();
        walk(&base, &base, &mut out);
        out.sort();
        out
    }

    #[test]
    fn every_host_fn_has_a_class() {
        let mut found = Vec::new();
        for (file, text) in sources() {
            scan(&file, &text, &mut found);
        }
        assert!(
            found.len() > 1000,
            "scanner found only {} host fns",
            found.len()
        );

        let mut table: HashMap<(&str, &str, &str), &HostOp> = HashMap::new();
        for op in HOST_OPS {
            assert!(
                table.insert((op.file, op.interface, op.name), op).is_none(),
                "duplicate HOST_OPS entry {}::{}::{}",
                op.file,
                op.interface,
                op.name
            );
            assert_eq!(
                op.access.is_some(),
                op.class == HostOpClass::B,
                "{}::{}: access must be set exactly for class B",
                op.interface,
                op.name
            );
        }

        let mut errors = Vec::new();
        let mut seen = HashSet::new();
        for f in &found {
            let key = (f.file.as_str(), f.interface.as_str(), f.name.as_str());
            if seen.contains(&key) && f.name.ends_with('!') {
                continue;
            }
            let Some(op) = table.get(&key) else {
                errors.push(format!(
                    "{}:{} {}::{} has no class in HOST_OPS (unknown = class B: add an entry and a host_ensure! call)",
                    f.file, f.line, f.interface, f.name
                ));
                continue;
            };
            seen.insert(key);
            let ensured = f.first.starts_with("crate::host_ops::host_ensure!(");
            match op.class {
                HostOpClass::A => {
                    if ensured {
                        errors.push(format!(
                            "{}:{} {}::{} is class A but calls host_ensure!",
                            f.file, f.line, f.interface, f.name
                        ));
                    }
                }
                HostOpClass::B => {
                    let kind = match op.access {
                        Some(Access::Read) => ", Read, ",
                        _ => ", Write, ",
                    };
                    if !ensured || !f.first.contains(kind) {
                        errors.push(format!(
                            "{}:{} {}::{} is class B {:?} but does not start with host_ensure!(.., {:?}, ..)",
                            f.file, f.line, f.interface, f.name, op.access, op.access
                        ));
                    }
                }
            }
        }
        for op in HOST_OPS {
            if !seen.contains(&(op.file, op.interface, op.name)) {
                errors.push(format!(
                    "HOST_OPS entry {}::{}::{} names no host fn",
                    op.file, op.interface, op.name
                ));
            }
        }
        assert!(
            errors.is_empty(),
            "{} problems:\n{}",
            errors.len(),
            errors.join("\n")
        );
    }

    #[test]
    fn unknown_ops_are_class_b() {
        assert_eq!(
            class_of("world.rs", "HostWorld", "no_such_fn"),
            HostOpClass::B
        );
        assert_eq!(
            class_of("world.rs", "HostWorld", "get_seed"),
            HostOpClass::A
        );
        assert_eq!(
            class_of("world.rs", "HostWorldWithStore", "set_block_state"),
            HostOpClass::B
        );
    }

    #[test]
    fn global_mode_skips_targets() {
        // The macros resolve nothing while region mode is off (FINAL §5: global is bit-identical).
        assert!(!regions_active());
    }
}
