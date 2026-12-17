//! The world side of the region access protocol (FINAL §3.9, §3.11, step S8): game mechanics
//! that reach another region run as a core root, chunk work of threads without a chain goes to
//! the owner as a region task. Every helper returns to today's code at its first check when the
//! world does not run in region scope (`global`).

use std::sync::Arc;

use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::level::SyncEntityChunk;

use super::World;
use crate::entity::player::Player;
use crate::server::regions::access::{self, Access, Target};
use crate::server::regions::{borrow, region, tasks};

/// A chunk's entry in `World::pending_forced_entity_chunks`, removed when dropped (also when the
/// task unwinds, or the chunk's entities would never load again).
pub struct PendingForcedChunk(pub Arc<World>, pub Vector2<i32>);

impl Drop for PendingForcedChunk {
    fn drop(&mut self) {
        self.0
            .pending_forced_entity_chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.1);
    }
}

impl World {
    /// Runs a game mechanic that may reach another region (FINAL §3.11: an explosion whose box
    /// leaves the region, an ender pearl whose owner is elsewhere, a kill credit to a far
    /// player, the special spawners of a multi-region world).
    ///
    /// - `global`, or every target owned by the running region (or by nobody): `f()` as today;
    /// - inside a chain that holds the main token: the targets are borrowed, then `f()`;
    /// - else `f()` runs as a core root that first borrows the targets (the caller's element is
    ///   left meanwhile, rule R2). Without core roots (no plugin host) `f()` runs as is.
    pub(crate) fn cross_region<R>(
        self: &Arc<Self>,
        targets: &[Target],
        f: impl FnOnce() -> R,
    ) -> R {
        if self.regions.get().is_none() || !access::regions_active() {
            return f();
        }
        if borrow::current_chain().is_some() {
            for target in targets {
                let _ = access::ensure(target.clone(), Access::Write);
            }
            return f();
        }
        let here = self.current_region().map(|region| region.id);
        if targets.iter().all(|target| access::owned_by(target, here)) {
            return f();
        }
        let Some(server) = self.server.upgrade() else {
            return f();
        };
        if server.plugin_manager.core_roots().is_none() {
            // No core roots (S7's config region mode): nothing could borrow.
            return f();
        }
        server.plugin_manager.run_as_core_root(&server, || {
            for target in targets {
                let _ = access::ensure(target.clone(), Access::Write);
            }
            f()
        })
    }

    /// Runs `task` on `chunk` as its owner may (FINAL §3.9.3 step 4, §3.11 "structure /
    /// chunk-load entities"): now if the world has no regions, the thread runs the owner's
    /// code, the current chain holds the main token (it borrows the owner first), or the chunk
    /// has no owner and the thread runs region code or no region of the world ticks;
    /// otherwise queued for the owner's next tick start ([`tasks`]). An unowned chunk's work
    /// from outside the regions waits while a region ticks (K3 fix: a region can be born for
    /// the chunk during the work, and region code may write into the chunk meanwhile): a
    /// loaded chunk gets an owner at the next G phase, whose tick runs it, as Folia queues
    /// chunk work for the region a ticket makes own the chunk.
    #[cfg(test)]
    pub(crate) fn run_as_owner(
        self: &Arc<Self>,
        chunk: Vector2<i32>,
        task: impl FnOnce() + Send + 'static,
    ) {
        self.run_as_owner_checked(chunk, || true, task);
    }

    /// [`Self::run_as_owner`]; a queued `task` runs only if `still_valid()` holds when the owner
    /// gets to it (the world may have changed in between). Not called when the task runs now.
    pub(crate) fn run_as_owner_checked(
        self: &Arc<Self>,
        chunk: Vector2<i32>,
        still_valid: impl FnOnce() -> bool + Send + 'static,
        task: impl FnOnce() + Send + 'static,
    ) {
        let Some(regions) = self.regions.get() else {
            return task();
        };
        if access::borrow_chunk_for_current_chain(self, chunk) {
            return task();
        }
        let owner = regions.region_of_chunk(chunk);
        match &owner {
            // Region code may write an unowned chunk (`assert_owned`); so may anyone while
            // no region of the world ticks.
            None if !regions.any_ticking()
                || region::with_current_in(self.instance_id, |here| here.is_some()) =>
            {
                return task();
            }
            Some(owner)
                if region::with_current_in(self.instance_id, |here| {
                    here.is_some_and(|r| r.id == owner.id)
                }) =>
            {
                return task();
            }
            _ => {}
        }
        tasks::queue(
            self.instance_id,
            chunk,
            Box::new(move || {
                if still_valid() {
                    task();
                }
            }),
        );
    }

    /// Whether `chunk` is still the loaded entity chunk at its position: a queued activation of
    /// an entity chunk that was unloaded (its records saved as they were) and loaded again as a
    /// new `SyncEntityChunk` must not run, or the new chunk's own activation and this one would
    /// both make the same saved entities live (a duplication, S8 review fix).
    fn is_current_entity_chunk(&self, chunk: &SyncEntityChunk) -> bool {
        self.level
            .get_entity_chunk_sync(&Vector2::new(chunk.x, chunk.z))
            .is_some_and(|current| Arc::ptr_eq(&current, chunk))
    }

    /// The chunk-load half of making saved entities live: for the chunk sender, which then
    /// restores the player's vehicle and spawns the saved entities for the player, in the owner
    /// region ([`Self::run_as_owner`]) instead of beside its tick (S6's interim exemption).
    pub(crate) fn activate_entity_chunk_for(
        self: &Arc<Self>,
        player: &Arc<Player>,
        chunk: SyncEntityChunk,
    ) {
        let position = Vector2::new(chunk.x, chunk.z);
        let world = Arc::clone(self);
        let player = Arc::clone(player);
        let (check_world, check_chunk) = (Arc::clone(self), Arc::clone(&chunk));
        let still_valid = move || check_world.is_current_entity_chunk(&check_chunk);
        self.run_as_owner_checked(position, still_valid, move || {
            if !world.level.is_chunk_watched(&position) {
                // Unwatched while the task waited: leave it to the unload path.
                return;
            }
            if let Some(entities) = world.activate_entity_chunk(&chunk) {
                for entity in entities {
                    player.try_restore_vehicle(&entity);
                }
            } else {
                // Already live for other watchers: pair this player now so spawn packets and
                // vehicle restore do not wait on a tracker tick.
                world
                    .entity_tracker
                    .update_player_chunks(&player, &world, &[position]);
            }
            player.spawn_saved_entities(&world, position);
        });
    }

    /// Makes the saved entities of a forced chunk live, as its owner ([`Self::run_as_owner`]).
    /// `pending` (the chunk's entry in `pending_forced_entity_chunks`) is dropped after the
    /// activation ran or was dropped, so no second activation is started meanwhile. A queued
    /// activation checks again that the chunk is still wanted and still the same entity chunk.
    pub(crate) fn activate_forced_entity_chunk_as_owner(
        self: &Arc<Self>,
        chunk: SyncEntityChunk,
        pending: PendingForcedChunk,
    ) {
        let position = Vector2::new(chunk.x, chunk.z);
        let world = Arc::clone(self);
        let (check_world, check_chunk) = (Arc::clone(self), Arc::clone(&chunk));
        let still_valid = move || {
            check_world.level.is_chunk_loaded(&position)
                && check_world.is_current_entity_chunk(&check_chunk)
                && !check_chunk.live.load(std::sync::atomic::Ordering::Acquire)
                && check_world.is_forced_or_watched(position)
        };
        self.run_as_owner_checked(position, still_valid, move || {
            world.activate_entity_chunk(&chunk);
            drop(pending);
        });
    }

    /// Whether a forced chunk's entities are still wanted (the check of the forced-chunk tasks).
    pub(crate) fn is_forced_or_watched(&self, pos: Vector2<i32>) -> bool {
        self.forced_chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&pos)
            || self
                .game_test_forced_chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&pos)
            || self.level.is_chunk_watched(&pos)
    }

    /// The lazy borrow of a command's block box (`/clone`, `/fill`; FINAL §3.13 "positions
    /// borrow lazily"): every region owning a chunk of the inclusive block box `min..=max`
    /// (x, z), before the command reads its blocks and block entities. Nothing without a chain.
    pub(crate) fn borrow_block_box_for_chain(self: &Arc<Self>, min: (i32, i32), max: (i32, i32)) {
        if !access::regions_active() || borrow::current_chain().is_none() {
            return;
        }
        let _ = access::ensure(
            Target::Area(
                Arc::clone(self),
                access::chunk_of_block(min.0.min(max.0), min.1.min(max.1)),
                access::chunk_of_block(min.0.max(max.0), min.1.max(max.1)),
            ),
            Access::Write,
        );
    }

    /// The borrows of a core root that teleports `entity` (and its riders) to `position` in
    /// `destination` (FINAL §3.11 "portal travel": borrow the destination, borrow the source,
    /// then move), taken before the teleport changes anything. Nothing without regions or
    /// without a chain.
    pub(crate) fn borrow_for_teleport(
        entity: &Arc<dyn crate::entity::EntityBase>,
        destination: &Arc<Self>,
        position: Vector3<f64>,
    ) {
        if !access::regions_active() || borrow::current_chain().is_none() {
            return;
        }
        for rider in crate::entity::r#type::self_and_passengers(entity) {
            let _ = access::ensure(Target::Entity(rider), Access::Write);
        }
        let _ = access::ensure(
            Target::position(Arc::clone(destination), position.x, position.z),
            Access::Write,
        );
    }

    /// vpsand: the borrow of a chain that writes at `x`/`z` of `world` (a deferred end platform
    /// made by the arrival of a portal copy). No chain or no regions: nothing.
    pub(crate) fn borrow_position_for_chain(world: &Arc<Self>, x: f64, z: f64) {
        if !access::regions_active() || borrow::current_chain().is_none() {
            return;
        }
        let _ = access::ensure(Target::position(Arc::clone(world), x, z), Access::Write);
    }

    /// The lazy borrow of a chain that moves an entity (`Entity::set_pos`), before the move is
    /// stored: the region of the chunk it stands in and the region of the chunk it moves to, so
    /// neither region sees a half-done move (S8 review fix; `assert_entity_move` keeps its
    /// check after the store).
    pub(crate) fn borrow_entity_move_for_chain(
        &self,
        old_chunk: Vector2<i32>,
        new_position: Vector3<f64>,
    ) {
        if self.regions.get().is_none() {
            return;
        }
        if access::borrow_chunk_for_current_chain(self, old_chunk) {
            access::borrow_chunk_for_current_chain(
                self,
                access::chunk_of_position(new_position.x, new_position.z),
            );
        }
    }

    /// The special spawners of a world with several regions pick `player` (FINAL §3.3 "special
    /// spawner timers"): the G phase runs them as a core root ([`Self::cross_region`] in
    /// `tick_special_spawners_now`), which borrows the picked player's region before the spawner
    /// reads blocks around it. Nothing without a chain (one region, `global`).
    pub(crate) fn special_spawner_picks(&self, player: &Arc<Player>) {
        if self.regions.get().is_none() || borrow::current_chain().is_none() {
            return;
        }
        let _ = access::ensure(
            Target::Entity(Arc::clone(player) as Arc<dyn crate::entity::EntityBase>),
            Access::Write,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::thread;
    use std::time::Duration;

    use futures::future::BoxFuture;
    use pumpkin_data::dimension::Dimension;
    use pumpkin_util::math::position::BlockPos;
    use pumpkin_util::math::vector2::Vector2;

    use crate::plugin::api::events::server::server_command::ServerCommandEvent;
    use crate::plugin::{EventPriority, EventRwHandler, is_async_event};
    use crate::server::Server;
    use crate::server::regions::access::{self, Access, Target};
    use crate::server::regions::borrow::{current_chain, main_token};
    use crate::server::regions::gate::{
        ChainId, GateState, OwnershipChecks, element, with_ownership_checks,
    };
    use crate::server::regions::region::{Region, with_region};
    use crate::server::regions::regionizer::{RegionId, RegionizerConfig};
    use crate::server::regions::roots::test_roots::{MAIN_TOKEN_TESTS, roots};
    use crate::server::regions::tasks;
    use crate::world::World;

    const MINE: Vector2<i32> = Vector2::new(0, 0);
    const THEIRS: Vector2<i32> = Vector2::new(1000, 0);

    /// A server whose overworld has two regions (chunks 0,0 and 1000,0) and the test core roots.
    async fn two_regions(
        folder: &tempfile::TempDir,
    ) -> Result<(Arc<Server>, Arc<World>, Arc<Region>, Arc<Region>), Box<dyn std::error::Error>>
    {
        let server = crate::entity::ai::test_support::server(folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        for chunk in [MINE, THEIRS] {
            world.level.loaded_chunks.insert(
                chunk,
                pumpkin_world::chunk::ChunkData::empty_sync(chunk.x, chunk.y),
            );
        }
        let regions = world.enable_regions(RegionizerConfig::default())?;
        assert_eq!(regions.region_count(), 2);
        let mine = regions.region_of_chunk(MINE).ok_or("mine")?;
        let theirs = regions.region_of_chunk(THEIRS).ok_or("theirs")?;
        assert!(server.plugin_manager.install_core_roots(roots()));
        Ok((server, world, mine, theirs))
    }

    fn holds(chain: Option<ChainId>, region: RegionId) -> bool {
        chain.is_some_and(|chain| main_token().holds(chain, region))
    }

    /// FINAL §3.9.3: a core root borrows what it `ensure`s and, lazily, the owner of every chunk
    /// it writes through the core; a nested root inherits the chain; everything reopens when the
    /// root ends.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_core_root_borrows_on_ensure_and_on_core_writes()
    -> Result<(), Box<dyn std::error::Error>> {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (server, world, mine, theirs) = two_regions(&folder).await?;
        let (mine_id, theirs_id) = (mine.id, theirs.id);
        let result = {
            thread::spawn(move || {
                server.plugin_manager.run_as_core_root(&server, || {
                    let chain = current_chain();
                    let parallel = access::parallel_allowed_here();
                    access::ensure(Target::Chunk(world.clone(), THEIRS), Access::Write)
                        .expect("a chain's ensure never fails");
                    let after_ensure = (holds(chain, theirs_id), holds(chain, mine_id));
                    // A core write entry point: the lazy borrow of the chunk's owner.
                    world.add_synced_block_event(BlockPos::new(3, 64, 3), 1, 2);
                    let after_write = holds(chain, mine_id);
                    let nested = server
                        .plugin_manager
                        .run_as_core_root(&server, current_chain);
                    (chain, parallel, after_ensure, after_write, nested)
                })
            })
            .join()
            .map_err(|_| "root thread panicked")?
        };
        let (chain, parallel, after_ensure, after_write, nested) = result;
        assert!(chain.is_some(), "the body runs in a chain that holds MT");
        assert!(
            !parallel,
            "the MT holder runs pool work serially (todo 18, R4)"
        );
        assert_eq!(
            after_ensure,
            (true, false),
            "ensure borrows exactly its target"
        );
        assert!(after_write, "a core write borrows its chunk's owner");
        assert_eq!(nested, chain, "a nested root inherits the chain");
        assert_eq!(main_token().holder(), None);
        assert_eq!(mine.gate.state(), GateState::Open);
        assert_eq!(theirs.gate.state(), GateState::Open);
        assert!(
            access::parallel_allowed_here(),
            "no chain: pool work allowed"
        );
        Ok(())
    }

    /// FINAL §3.9.3 step 2: region code that reaches another region's chunk without the main
    /// token is reported; its own chunks are fine. `cross_region` turns the reach into a core
    /// root that borrows the other region, and runs code that stays home without one.
    #[tokio::test(flavor = "multi_thread")]
    async fn cross_region_reach_is_reported_or_runs_as_a_core_root()
    -> Result<(), Box<dyn std::error::Error>> {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (_server, world, mine, theirs) = two_regions(&folder).await?;
        let theirs_id = theirs.id;
        let (home, reported, remote) = {
            thread::spawn(move || {
                with_ownership_checks(OwnershipChecks::Panic, || {
                    element(&mine.gate, || {
                        with_region(&mine, || {
                            let home =
                                access::ensure(Target::Chunk(world.clone(), MINE), Access::Read);
                            let reported =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    access::ensure(
                                        Target::Chunk(world.clone(), THEIRS),
                                        Access::Read,
                                    )
                                }))
                                .is_err();
                            let stays_home = world
                                .cross_region(&[Target::Chunk(world.clone(), MINE)], current_chain);
                            assert_eq!(stays_home, None, "no root for code that stays home");
                            let remote = world
                                .cross_region(&[Target::Chunk(world.clone(), THEIRS)], || {
                                    holds(current_chain(), theirs_id)
                                });
                            (home.is_ok(), reported, remote)
                        })
                    })
                })
            })
            .join()
            .map_err(|_| "region thread panicked")?
        };
        assert!(home, "a region reads its own chunks");
        assert!(reported, "cross_region_access is reported");
        assert!(remote, "cross_region borrows the other region");
        assert_eq!(main_token().holder(), None);
        assert_eq!(theirs.gate.state(), GateState::Open);
        Ok(())
    }

    /// Records what each handler of a dispatch saw.
    struct Borrower {
        world: Arc<World>,
        region: RegionId,
        other_done: Arc<AtomicBool>,
        seen: Mutex<Vec<(Option<ChainId>, bool, bool)>>,
    }

    impl EventRwHandler<ServerCommandEvent> for Borrower {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<Server>,
            _event: &'a mut ServerCommandEvent,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                let chain = current_chain();
                // A host op on the origin region (the X3 handler copies an item entity there).
                let _ = access::ensure(Target::Chunk(Arc::clone(&self.world), MINE), Access::Write);
                let lent = holds(chain, self.region);
                self.seen
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((chain, lent, self.other_done.load(Ordering::SeqCst)));
            })
        }
    }

    /// Todo item 7 / X3 live (`impl_S4.md`): an event fired from an element of region R runs as one
    /// core root (one admission for all handlers); a handler's host op borrows R, which waits
    /// for R's other element in flight, so nothing of R runs beside the handler.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_event_fired_in_an_element_is_one_root_that_borrows_its_region()
    -> Result<(), Box<dyn std::error::Error>> {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (server, world, mine, _theirs) = two_regions(&folder).await?;
        let other_inside = Arc::new(AtomicBool::new(false));
        let other_done = Arc::new(AtomicBool::new(false));
        let borrower = Arc::new(Borrower {
            world: world.clone(),
            region: mine.id,
            other_done: other_done.clone(),
            seen: Mutex::new(Vec::new()),
        });
        for _ in 0..2 {
            server
                .plugin_manager
                .register_blocking::<ServerCommandEvent, _>(
                    borrower.clone(),
                    EventPriority::Normal,
                    None,
                );
        }
        // R's other parallel group, in flight when the event fires; it ends after 50 ms.
        let other = {
            let (gate, inside, done) =
                (mine.gate.clone(), other_inside.clone(), other_done.clone());
            thread::spawn(move || {
                element(&gate, || {
                    inside.store(true, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(50));
                    done.store(true, Ordering::SeqCst);
                });
            })
        };
        while !other_inside.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
        let admitted_before = roots().admitted.load(Ordering::Relaxed);
        let firing = {
            let (server, gate) = (server.clone(), mine.gate.clone());
            thread::spawn(move || {
                element(&gate, || {
                    server
                        .plugin_manager
                        .fire_blocking(&server, ServerCommandEvent::new("x3".to_owned()));
                });
            })
        };
        firing.join().map_err(|_| "firing thread panicked")?;
        other.join().map_err(|_| "other group panicked")?;
        let seen = borrower
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(seen.len(), 2);
        assert_eq!(
            roots().admitted.load(Ordering::Relaxed) - admitted_before,
            1,
            "one root per dispatch"
        );
        assert!(
            seen[0].0.is_some() && seen[0].0 == seen[1].0,
            "handlers share the chain"
        );
        assert!(
            seen.iter().all(|(_, lent, done)| *lent && *done),
            "R lent after its element"
        );
        assert_eq!(main_token().holder(), None);
        assert_eq!(mine.gate.state(), GateState::Open);
        assert_eq!(mine.gate.in_flight(), 0);
        Ok(())
    }

    /// Bug lock-2: Bukkit's asynchronous events take no core root.
    #[test]
    fn async_bukkit_events_take_no_root() {
        use crate::plugin::api::events::Payload;
        use crate::plugin::api::events::player::{
            AsyncPlayerChatEvent, AsyncPlayerPreLoginEvent, PlayerChatEvent,
        };
        assert!(is_async_event(AsyncPlayerPreLoginEvent::get_name_static()));
        assert!(is_async_event(AsyncPlayerChatEvent::get_name_static()));
        assert!(!is_async_event(PlayerChatEvent::get_name_static()));
        assert!(!is_async_event(ServerCommandEvent::get_name_static()));
    }

    /// FINAL §3.11 "chunk-load entities": work of a thread without a chain on an owned chunk
    /// waits for the owner; the owner runs it, another region does not; unowned chunks now.
    #[tokio::test(flavor = "multi_thread")]
    async fn chunk_work_without_a_chain_goes_to_the_owner() -> Result<(), Box<dyn std::error::Error>>
    {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (_server, world, mine, theirs) = two_regions(&folder).await?;
        let regions = world.regions().ok_or("regions")?;
        let ran = Arc::new(Mutex::new(Vec::new()));
        for (name, chunk) in [("theirs", THEIRS), ("unowned", Vector2::new(-500, 0))] {
            let ran = ran.clone();
            world.run_as_owner(chunk, move || {
                ran.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(name);
            });
        }
        let log = |ran: &Mutex<Vec<&'static str>>| {
            ran.lock().unwrap_or_else(PoisonError::into_inner).clone()
        };
        assert_eq!(log(&ran), ["unowned"], "an unowned chunk's work runs now");
        assert_eq!(tasks::queued(world.instance_id), 1);
        tasks::run_owned(regions, &mine);
        assert_eq!(log(&ran), ["unowned"], "not mine");
        tasks::run_owned(regions, &theirs);
        assert_eq!(log(&ran), ["unowned", "theirs"]);
        assert_eq!(tasks::queued(world.instance_id), 0);
        // The owner's own code runs it at once.
        let here = Arc::new(AtomicBool::new(false));
        with_region(&theirs, || {
            let here = here.clone();
            world.run_as_owner(THEIRS, move || here.store(true, Ordering::SeqCst));
        });
        assert!(here.load(Ordering::SeqCst));
        Ok(())
    }

    /// S8 review fixes: a queued task whose world changed meanwhile is dropped by its owner
    /// (the stale entity-chunk activation duplicate), and a write from a thread without a chain
    /// into an owned chunk is refused (no host-op queue yet), reads go on.
    #[tokio::test(flavor = "multi_thread")]
    async fn stale_queued_tasks_are_dropped_and_unchained_writes_refused()
    -> Result<(), Box<dyn std::error::Error>> {
        let _serial = MAIN_TOKEN_TESTS.lock().await;
        let folder = tempfile::tempdir()?;
        let (_server, world, _mine, theirs) = two_regions(&folder).await?;
        let regions = world.regions().ok_or("regions")?;
        let ran = Arc::new(Mutex::new(Vec::new()));
        for (name, valid) in [("stale", false), ("valid", true)] {
            let ran = ran.clone();
            world.run_as_owner_checked(
                THEIRS,
                move || valid,
                move || {
                    ran.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(name);
                },
            );
        }
        assert_eq!(tasks::queued(world.instance_id), 2);
        tasks::run_owned(regions, &theirs);
        assert_eq!(
            *ran.lock().unwrap_or_else(PoisonError::into_inner),
            ["valid"]
        );
        // Run now (unowned chunk): the check is not asked.
        let now = Arc::new(AtomicBool::new(false));
        let ran_now = now.clone();
        world.run_as_owner_checked(
            Vector2::new(-500, 0),
            || false,
            move || ran_now.store(true, Ordering::SeqCst),
        );
        assert!(now.load(Ordering::SeqCst));
        let world_for_thread = world.clone();
        let (write, read) = thread::spawn(move || {
            (
                access::ensure(
                    Target::Chunk(world_for_thread.clone(), THEIRS),
                    Access::Write,
                ),
                access::ensure(Target::Chunk(world_for_thread, THEIRS), Access::Read),
            )
        })
        .join()
        .map_err(|_| "thread panicked")?;
        assert_eq!(write, Err(access::AccessError::AsyncWrite));
        assert_eq!(read, Ok(()));
        Ok(())
    }
}
