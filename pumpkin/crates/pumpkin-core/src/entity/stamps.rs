//! Entity tick stamps across clock domains (FINAL §3.8, step S10).
//!
//! Every stored game-time stamp of an entity counts on the entity's clock (`Entity::clock`, 0 =
//! the world clock). [`adopt_clock`] runs at the start of an entity's (or player's) turn in a
//! region: when the region runs on another clock it moves all the entity's stamps by the
//! clocks' difference ([`rebase_entity`]) and takes the region's clock id. The audit list of
//! the stamps it moves is `server/regions/stamp_audit.txt` (checked by the `stamp_audit` test).
//!
//! The layers: [`Entity`] (piston deltas), `LivingEntity` (last damage stamp, combat tracker),
//! `MobEntity` (goals, navigation, brain), `NeutralMob` (anger end), then the entity type's own
//! fields through [`super::EntityBase::rebase_own_stamps`] (mobs: `Mob::mob_rebase_stamps`).
//!
//! In `global` mode every entity stays on clock 0, so this never runs.

use std::sync::atomic::Ordering;

use super::{Entity, EntityBase};
use crate::server::regions::clock::{self, ClockId, TickStamps};

impl TickStamps for Entity {
    fn rebase(&self, delta: i64) {
        if delta == 0 {
            return;
        }
        // Read and written inside the entity's turn (or a borrow), so a plain store is enough.
        let (last, deltas) = self.piston_deltas.load();
        self.piston_deltas
            .store((clock::shifted(last, delta), deltas));
    }
}

/// Moves every game-time stamp of `entity` by `delta` ticks. `delta == 0` changes nothing.
pub fn rebase_entity(entity: &dyn EntityBase, delta: i64) {
    if delta == 0 {
        return;
    }
    entity.get_entity().rebase(delta);
    if let Some(living) = entity.get_living_entity() {
        living.rebase(delta);
    }
    if let Some(mob) = entity.get_mob() {
        mob.get_mob_entity().rebase(delta);
        if let Some(neutral) = mob.as_neutral() {
            neutral.rebase_anger(delta);
        }
    }
    entity.rebase_own_stamps(delta);
}

/// The `region_busy` value of G (or another taker outside every region turn) while it moves
/// an entity onto its owner's clock eagerly, on a merge or a split ([`adopt_clock_eagerly`]).
pub const G_HOLDER: u64 = u64::MAX;

/// Puts `entity` (and its passengers, which turn with it) on clock `clock`: if it counts on
/// another clock, its stamps move by the difference first (lazy rebase). Returns the delta
/// applied to `entity` itself.
///
/// The caller holds `entity`'s turn: its `region_busy` flag is `holder` (an entity or player
/// element of region `holder`, or [`G_HOLDER`]). Each passenger's flag is taken too (or found
/// held by `holder` already); a passenger whose flag another region holds is skipped, it adopts
/// at its own turn. The clock id switches by compare-and-swap before the stamps move, so of two
/// racing callers only one applies the delta.
pub fn adopt_clock(entity: &dyn EntityBase, clock: u32, holder: u64) -> i64 {
    let delta = switch_clock(entity, clock);
    adopt_passengers(entity, clock, holder);
    delta
}

/// Moves `entity`'s own stamps onto `clock` and takes its id (single winner).
fn switch_clock(entity: &dyn EntityBase, clock: u32) -> i64 {
    let base = entity.get_entity();
    let from = base.clock.load(Ordering::Acquire);
    if from == clock
        || base
            .clock
            .compare_exchange(from, clock, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return 0;
    }
    let delta = clock::clocks().rebase_delta(ClockId(from), ClockId(clock));
    rebase_entity(entity, delta);
    delta
}

/// [`adopt_clock`] for the passengers of `entity`: every rider is walked, also when the
/// vehicle already counts on `clock` (a mob that mounted it from another clock).
fn adopt_passengers(entity: &dyn EntityBase, clock: u32, holder: u64) {
    let passengers = {
        let riders = entity
            .get_entity()
            .passengers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if riders.is_empty() {
            return;
        }
        riders.clone()
    };
    for passenger in &passengers {
        let base = passenger.get_entity();
        let took =
            match base
                .region_busy
                .compare_exchange(0, holder, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => true,
                Err(held) if held == holder => false,
                // Another region runs this rider now: it adopts at its own turn.
                Err(_) => continue,
            };
        switch_clock(passenger.as_ref(), clock);
        adopt_passengers(passenger.as_ref(), clock, holder);
        if took {
            base.region_busy.store(0, Ordering::Release);
        }
    }
}

/// Moves `entity` onto `clock` now, outside its turn.
///
/// G does it for the entities and players of the regions a merge or a split just changed,
/// while it holds those regions (FINAL §3.8; S10 review fix). Afterwards a stamp that another element of the region writes before the
/// entity's own turn is on the right clock. An entity whose turn runs right now (its busy flag
/// is held) is left to adopt at that turn.
pub fn adopt_clock_eagerly(entity: &dyn EntityBase, clock: u32) {
    let base = entity.get_entity();
    if base.clock.load(Ordering::Acquire) == clock {
        return;
    }
    if base
        .region_busy
        .compare_exchange(0, G_HOLDER, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    switch_clock(entity, clock);
    base.region_busy.store(0, Ordering::Release);
}

/// The clock a new entity starts on (S10 review fix).
///
/// It is that of the region whose code creates it (a natural spawn, breeding, a spawn egg, a chain's time context), so stamps written before
/// its first turn already count on it; the world clock (0) outside any region and in `global`.
#[must_use]
pub fn initial_clock(world: &crate::world::World) -> u32 {
    if world.regions().is_none() {
        return 0;
    }
    crate::server::regions::region::with_time_region_in(world.instance_id, |region| {
        region.map_or(0, |region| region.clock.load(Ordering::Acquire))
    })
}

/// The time on clock `to` of time `time` on clock `from` (`time` itself when they are equal,
/// so always in `global`): for a stamp one entity writes into another with its own time.
#[inline]
#[must_use]
pub fn time_on(time: i64, from: &Entity, to: &Entity) -> i64 {
    let (from, to) = (
        from.clock.load(Ordering::Acquire),
        to.clock.load(Ordering::Acquire),
    );
    if from == to {
        return time;
    }
    clock::shifted(
        time,
        clock::clocks().rebase_delta(ClockId(from), ClockId(to)),
    )
}

impl Entity {
    /// The game time on this entity's own clock: the time its stamps are written in and
    /// compared with (FINAL §3.8; S10 review fix).
    ///
    /// - `global` (the world has no regions): [`crate::world::World::get_world_age`], as before.
    /// - In code of a region (an element, or a chain's time context) whose clock is the
    ///   entity's: that region's time `rt`, exactly what `get_world_age` returns there.
    /// - Otherwise (a plugin or command outside any region, another region's element, an entity
    ///   that has not turned since it changed regions): the world clock minus the entity's
    ///   clock lag, so a stamp written now still counts right after the entity's next rebase.
    #[must_use]
    pub fn clock_now(&self) -> i64 {
        let world = self.world.load();
        if world.regions().is_none() {
            return world.get_world_age();
        }
        let clock = self.clock.load(Ordering::Acquire);
        if let Some(rt) =
            crate::server::regions::region::with_time_region_in(world.instance_id, |region| {
                region
                    .filter(|region| region.clock.load(Ordering::Acquire) == clock)
                    .map(crate::server::regions::region::Region::game_time)
            })
        {
            return rt;
        }
        world.world_clock_age() - clock::lag_of(clock)
    }

    /// A stamp on this entity's clock as a world-clock value, for saving (FINAL §3.8 "saved
    /// stamps"). The identity on the world clock (`global` mode).
    #[inline]
    #[must_use]
    pub fn stamp_to_world(&self, stamp: i64) -> i64 {
        clock::to_world(self.clock.load(Ordering::Acquire), stamp)
    }

    /// A world-clock value read from a save as a stamp on this entity's clock. A loaded entity
    /// is on the world clock, so this only changes data merged into a running entity.
    #[inline]
    #[must_use]
    pub fn stamp_from_world(&self, stamp: i64) -> i64 {
        clock::from_world(self.clock.load(Ordering::Acquire), stamp)
    }
}
