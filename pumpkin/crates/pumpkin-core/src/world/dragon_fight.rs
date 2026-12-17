//! End Dragon fight manager. Handles the dragon lifecycle, end crystal
//! spawning, boss bar, gateway spawning, respawn sequence, and exit portal.
//!
//! Matches vanilla `net.minecraft.world.level.dimension.end.EnderDragonFight` behaviour
//! and `DragonRespawnStage`.

use std::sync::{Arc, atomic::Ordering};
use tracing::{debug, info};
use uuid::Uuid;

use pumpkin_data::{Block, entity::EntityType, world::WorldEvent};
use pumpkin_inventory::packet_lock::{LeafGuard, LeafMutex};
use pumpkin_nbt::{compound::NbtCompound, tag::NbtTag};
use pumpkin_util::{
    math::{boundingbox::BoundingBox, position::BlockPos, vector2::Vector2, vector3::Vector3},
    random::{RandomImpl, legacy_rand::LegacyRand},
    text::TextComponent,
};
use pumpkin_world::{chunk_system::ChunkLoading, world::BlockFlags};

use super::{
    World,
    bossbar::{Bossbar, BossbarColor, BossbarDivisions, BossbarFlags},
};
use crate::entity::{
    Entity, EntityBase,
    ai::brain::memory::codec::{block_pos_from_tag, block_pos_to_tag},
    decoration::end_crystal::EndCrystalEntity,
};

// ── Constants (match vanilla exactly) ────────────────────────────────────────

pub const MAX_TICKS_BEFORE_DRAGON_RESPAWN: i32 = 1200;
pub const TIME_BETWEEN_CRYSTAL_SCANS: i32 = 100;
pub const TIME_BETWEEN_PLAYER_SCANS: i32 = 20;
pub const ARENA_SIZE_CHUNKS: i32 = 8;
const ARENA_TICKET_RADIUS: i8 = 9;
pub const GATEWAY_COUNT: usize = 20;
pub const GATEWAY_DISTANCE: f64 = 96.0;
pub const GATEWAY_Y: i32 = 75;
pub const DRAGON_SPAWN_Y: i32 = 128;
pub const ARENA_RADIUS: f64 = 192.0;
pub const EVENT_DISPLAY_NAME: &str = "entity.minecraft.ender_dragon";

// ── End Spike definition ─────────────────────────────────────────────────────

pub use pumpkin_world::generation::feature::features::end_spike::Spike as EndSpike;

// ── Respawn stage ─────────────────────────────────────────────────────────────

/// Mirrors vanilla `net.minecraft.world.level.dimension.end.DragonRespawnStage`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragonRespawnStage {
    Start,
    PreparingToSummonPillars,
    SummoningPillars,
    SummoningDragon,
    End,
}

impl DragonRespawnStage {
    /// The names in vanilla's saved data.
    const NAMES: [(&'static str, Self); 5] = [
        ("start", Self::Start),
        (
            "preparing_to_summon_pillars",
            Self::PreparingToSummonPillars,
        ),
        ("summoning_pillars", Self::SummoningPillars),
        ("summoning_dragon", Self::SummoningDragon),
        ("end", Self::End),
    ];

    fn from_tag(tag: &NbtTag) -> Option<Self> {
        let name = tag.extract_string()?;
        let (_, stage) = Self::NAMES.iter().find(|(known, _)| *known == name)?;
        Some(*stage)
    }

    fn to_tag(self) -> Option<NbtTag> {
        let (name, _) = Self::NAMES.iter().find(|(_, stage)| *stage == self)?;
        Some((*name).into())
    }
}

/// An explosion of the respawn sequence. It can destroy crystals, which then lock the fight.
enum RespawnExplosion {
    Spike(EndSpike),
    RespawnCrystals(Vec<Arc<dyn EntityBase>>),
}

impl RespawnExplosion {
    /// Must be called without a lock on the fight.
    fn run(self, world: &Arc<World>) {
        match self {
            Self::Spike(spike) => DragonFight::rebuild_spike(world, &spike),
            Self::RespawnCrystals(crystals) => {
                for entity in crystals {
                    if let Some(crystal) = entity.cast_any().downcast_ref::<EndCrystalEntity>() {
                        crystal.set_beam_target(None);
                    }
                    let pos = entity.get_entity().pos.load();
                    world.explode_from(
                        entity.as_ref(),
                        pos,
                        6.0,
                        false,
                        crate::world::ExplosionInteraction::None,
                    );
                    // Paper DragonRespawnStage.SUMMONING_DRAGON (DragonRespawnStage.java:85): EXPLODE.
                    entity
                        .get_entity()
                        .remove_with_cause(crate::entity::EntityRemoveCause::Explode);
                }
            }
        }
    }
}

/// World work of a respawn-sequence tick, done after the fight is unlocked.
enum RespawnStep {
    Explosion(RespawnExplosion),
    /// The sequence was aborted: the exit portal turns active again.
    Aborted {
        portal: BlockPos,
    },
    /// The sequence ended: a new dragon, then the respawn crystals of that tick explode.
    SummonDragon(Vec<Arc<dyn EntityBase>>),
}

impl RespawnStep {
    /// Must be called without a lock on the fight.
    fn run(self, fight_mutex: &LeafMutex<DragonFight>, world: &Arc<World>) {
        match self {
            Self::Explosion(explosion) => explosion.run(world),
            Self::Aborted { portal } => super::end_podium::place(world, portal, true),
            Self::SummonDragon(crystals) => {
                DragonFight::create_new_dragon_unlocked(fight_mutex, world);
                DragonFight::lock(fight_mutex).reset_spike_crystals(world);
                RespawnExplosion::RespawnCrystals(crystals).run(world);
            }
        }
    }
}

// ── DragonFight ───────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct DragonFight {
    // ── Persistent state (SavedData in vanilla) ───────────────────────────────
    pub needs_state_scanning: bool,
    pub dragon_killed: bool,
    pub previously_killed: bool,
    pub respawn_stage: Option<DragonRespawnStage>,
    pub respawn_time: i32,
    pub dragon_uuid: Option<Uuid>,
    pub exit_portal_location: Option<BlockPos>,
    pub origin: BlockPos,
    pub gateways: Vec<i32>,
    pub respawn_crystals: Vec<Uuid>,

    // ── Transient counters & testing flags ────────────────────────────────────
    pub skip_arena_loaded_check: bool,
    pub alive_crystals: i32,
    ticks_since_dragon_seen: i32,
    ticks_since_crystals_scanned: i32,
    ticks_since_last_player_scan: i32,
    has_arena_ticket: bool,

    // ── Boss bar ──────────────────────────────────────────────────────────────
    bossbar_uuid: Uuid,
    bossbar_players: Vec<Uuid>,
}

impl Default for DragonFight {
    fn default() -> Self {
        Self::new()
    }
}

impl DragonFight {
    #[must_use]
    pub fn new() -> Self {
        Self {
            needs_state_scanning: true,
            dragon_killed: false,
            previously_killed: false,
            respawn_stage: None,
            respawn_time: 0,
            dragon_uuid: None,
            exit_portal_location: None,
            origin: BlockPos::ZERO,
            gateways: Vec::new(),
            respawn_crystals: Vec::new(),
            skip_arena_loaded_check: false,
            alive_crystals: 0,
            ticks_since_dragon_seen: 0,
            ticks_since_crystals_scanned: 0,
            // Start above threshold so first tick with players triggers a scan
            ticks_since_last_player_scan: TIME_BETWEEN_PLAYER_SCANS + 1,
            has_arena_ticket: false,
            bossbar_uuid: Uuid::new_v4(),
            bossbar_players: Vec::new(),
        }
    }

    /// Called after the saved state was read. A list that is used up starts again, as in vanilla.
    pub fn init(&mut self, seed: u64, origin: BlockPos) {
        self.origin = origin;
        if self.gateways.is_empty() {
            self.gateways = (0..GATEWAY_COUNT as i32).collect();
            // Vanilla `Util.shuffle`
            let mut random = LegacyRand::from_seed(seed);
            for index in (1..GATEWAY_COUNT).rev() {
                let other = random.next_bounded_i32(index as i32 + 1) as usize;
                self.gateways.swap(index, other);
            }
        }
    }

    /// Reads vanilla's `ender_dragon_fight.dat`. A field that is missing has its default.
    pub fn read_nbt(&mut self, data: &NbtCompound) {
        let uuids = |tag: &NbtTag| {
            let uuids = tag.extract_list().unwrap_or_default();
            uuids.iter().filter_map(NbtTag::extract_uuid).collect()
        };
        self.needs_state_scanning = data.get_bool("needs_state_scanning").unwrap_or(true);
        self.dragon_killed = data.get_bool("dragon_killed").unwrap_or(false);
        self.previously_killed = data.get_bool("previously_killed").unwrap_or(false);
        self.respawn_stage = data
            .get("respawn_stage")
            .and_then(DragonRespawnStage::from_tag);
        self.respawn_time = data.get_numeric_int("respawn_time").unwrap_or(0);
        self.dragon_uuid = data.get_uuid("dragon_uuid");
        self.exit_portal_location = data
            .get("exit_portal_location")
            .and_then(block_pos_from_tag);
        self.gateways = match data.get("gateways") {
            Some(NbtTag::IntArray(gateways)) => gateways.clone(),
            Some(NbtTag::List(gateways)) => {
                gateways.iter().filter_map(NbtTag::extract_int).collect()
            }
            _ => Vec::new(),
        };
        self.respawn_crystals = data.get("respawn_crystals").map(uuids).unwrap_or_default();
    }

    pub fn write_nbt(&self, data: &mut NbtCompound) {
        let mut put_optional = |name: &str, tag: Option<NbtTag>| match tag {
            Some(tag) => data.put(name, tag),
            None => {
                data.child_tags.remove(name);
            }
        };
        put_optional(
            "respawn_stage",
            self.respawn_stage.and_then(DragonRespawnStage::to_tag),
        );
        put_optional("dragon_uuid", self.dragon_uuid.map(NbtTag::uuid));
        put_optional(
            "exit_portal_location",
            self.exit_portal_location.map(block_pos_to_tag),
        );
        // Like in vanilla, empty lists are left out.
        let list = |tags: Vec<NbtTag>| (!tags.is_empty()).then_some(NbtTag::List(tags));
        let gateways = self.gateways.iter().copied().map(NbtTag::Int);
        put_optional("gateways", list(gateways.collect()));
        let crystals = self.respawn_crystals.iter().copied().map(NbtTag::uuid);
        put_optional("respawn_crystals", list(crystals.collect()));
        data.put_bool("needs_state_scanning", self.needs_state_scanning);
        data.put_bool("dragon_killed", self.dragon_killed);
        data.put_bool("previously_killed", self.previously_killed);
        data.put_int("respawn_time", self.respawn_time);
    }

    pub const fn skip_arena_loaded_check(&mut self) {
        self.skip_arena_loaded_check = true;
    }

    #[must_use]
    pub fn get_spikes() -> [EndSpike; 10] {
        pumpkin_world::generation::feature::features::end_spike::EndSpikeFeature::get_spikes_for_seed(0)
    }

    // ── Main tick ─────────────────────────────────────────────────────────────

    fn lock(fight_mutex: &LeafMutex<Self>) -> LeafGuard<'_, Self> {
        fight_mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Vanilla `EndDragonFight.tick`. The lock is not held while the world changes, since
    /// spawns and block changes can run plugin code that uses the fight (an end crystal hurt
    /// by a plugin, for example). Like in vanilla, such a change is seen by the rest of the
    /// tick.
    pub fn tick(fight_mutex: &LeafMutex<Self>, world: &Arc<World>) {
        let mut fight = Self::lock(fight_mutex);

        // 1. Update boss-bar recipients every 20 ticks
        fight.ticks_since_last_player_scan += 1;
        if fight.ticks_since_last_player_scan >= TIME_BETWEEN_PLAYER_SCANS {
            fight.update_players(world);
            fight.update_arena_ticket(world);
            fight.ticks_since_last_player_scan = 0;
        }

        // Nothing to do without nearby players
        if fight.bossbar_players.is_empty() {
            return;
        }

        if !fight.is_arena_loaded(world) {
            return;
        }

        // 2. One-time state scan on the first populated tick
        if fight.needs_state_scanning {
            drop(fight);
            Self::scan_state(fight_mutex, world);
            fight = Self::lock(fight_mutex);
            fight.needs_state_scanning = false;
        }

        // 3. Respawn sequence
        if let Some(stage) = fight.respawn_stage {
            // The stage can set the time back to 0 for the next one.
            let time = fight.respawn_time;
            fight.respawn_time += 1;
            let step = fight.tick_respawn_stage(world, stage, time);
            drop(fight);
            if let Some(step) = step {
                step.run(fight_mutex, world);
            }
            return;
        }

        // 4. Normal fight ticking
        if !fight.dragon_killed {
            fight.ticks_since_dragon_seen += 1;
            if fight.dragon_uuid.is_none()
                || fight.ticks_since_dragon_seen >= MAX_TICKS_BEFORE_DRAGON_RESPAWN
            {
                drop(fight);
                Self::find_or_create_dragon(fight_mutex, world);
                fight = Self::lock(fight_mutex);
                fight.ticks_since_dragon_seen = 0;
            }

            fight.ticks_since_crystals_scanned += 1;
            if fight.ticks_since_crystals_scanned >= TIME_BETWEEN_CRYSTAL_SCANS {
                fight.update_crystal_count(world);
                fight.ticks_since_crystals_scanned = 0;
            }
        }
    }

    // ── State scanning ────────────────────────────────────────────────────────

    /// Vanilla `scanState`, with the fight unlocked while the world changes.
    pub fn scan_state(fight_mutex: &LeafMutex<Self>, world: &Arc<World>) {
        info!("Scanning for legacy world dragon fight...");

        let active_portal_exists = Self::has_active_exit_portal(world);

        if active_portal_exists {
            info!("Found that the dragon has been killed in this world already.");
            Self::lock(fight_mutex).previously_killed = true;
        } else {
            info!("Found that the dragon has not yet been killed in this world.");
            let missing_portal = {
                let mut fight = Self::lock(fight_mutex);
                fight.previously_killed = false;
                fight
                    .find_exit_portal(world)
                    .is_none()
                    .then(|| fight.exit_portal_target(world))
            };
            if let Some(portal) = missing_portal {
                super::end_podium::place(world, portal, false);
            }
            Self::spawn_crystals_in(world);
        }

        // Reconcile any live dragon entity.
        let existing =
            Self::first_living_dragon(world).map(|e| (e.get_entity().entity_uuid, e.clone()));

        match existing {
            Some((uuid, _entity)) if !active_portal_exists => {
                info!("Found that there's a dragon still alive ({:?})", uuid);
                let mut fight = Self::lock(fight_mutex);
                fight.dragon_uuid = Some(uuid);
                fight.dragon_killed = false;
            }
            Some((uuid, entity)) => {
                info!(
                    "Found that there's a dragon still alive ({:?}), but we have an active portal. Removing it.",
                    uuid
                );
                entity.get_entity().remove();
                let mut fight = Self::lock(fight_mutex);
                fight.dragon_uuid = None;
                fight.dragon_killed = true;
            }
            None => {
                Self::lock(fight_mutex).dragon_killed = true;
            }
        }

        let mut fight = Self::lock(fight_mutex);
        if !fight.previously_killed && fight.dragon_killed {
            fight.dragon_killed = false;
        }
    }

    /// Checks whether an active exit portal (`EndPortalBlockEntity`) exists within an 8-chunk radius
    /// of the origin, matching vanilla's `hasActiveExitPortal`.
    pub fn has_active_exit_portal(world: &Arc<World>) -> bool {
        for cx in -8i32..=8 {
            for cz in -8i32..=8 {
                let entities = world
                    .block_entities
                    .get(&Vector2::new(cx, cz))
                    .map(|m| m.values().cloned().collect::<Vec<_>>());
                if let Some(list) = entities {
                    for be in list {
                        if be
                            .as_any()
                            .is::<crate::block::entities::end_portal::EndPortalBlockEntity>()
                        {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    // ── Exit portal pattern & discovery ───────────────────────────────────────

    fn matches_exit_portal_pattern(world: &Arc<World>, pos: BlockPos) -> bool {
        let check = |dx: i32, dy: i32, dz: i32| -> bool {
            let p = BlockPos::new(pos.0.x + dx, pos.0.y + dy, pos.0.z + dz);
            world.get_block(&p) == &Block::BEDROCK
        };

        // Central pillar (height 4: dy 0..=3)
        for dy in 0..=3 {
            if !check(0, dy, 0) {
                return false;
            }
        }

        // Rim at dy = 0
        for dx in -1..=1 {
            if !check(dx, 0, -3) || !check(dx, 0, 3) {
                return false;
            }
        }
        if !check(-2, 0, -2) || !check(2, 0, -2) || !check(-2, 0, 2) || !check(2, 0, 2) {
            return false;
        }
        if !check(-3, 0, -1)
            || !check(3, 0, -1)
            || !check(-3, 0, 0)
            || !check(3, 0, 0)
            || !check(-3, 0, 1)
            || !check(3, 0, 1)
        {
            return false;
        }

        // Bowl at dy = -1
        for dx in -1..=1 {
            if !check(dx, -1, -2) || !check(dx, -1, 2) {
                return false;
            }
        }
        for dz in -1..=1 {
            for dx in -2..=2 {
                if !check(dx, -1, dz) {
                    return false;
                }
            }
        }

        true
    }

    pub fn find_exit_portal(&mut self, world: &Arc<World>) -> Option<BlockPos> {
        if let Some(loc) = self.exit_portal_location
            && Self::matches_exit_portal_pattern(world, loc)
        {
            return Some(loc);
        }

        let origin_chunk_x = self.origin.0.x >> 4;
        let origin_chunk_z = self.origin.0.z >> 4;

        for cx in (-8 + origin_chunk_x)..=(8 + origin_chunk_x) {
            for cz in (-8 + origin_chunk_z)..=(8 + origin_chunk_z) {
                let entities = world
                    .block_entities
                    .get(&Vector2::new(cx, cz))
                    .map(|m| m.iter().map(|(p, be)| (*p, be.clone())).collect::<Vec<_>>());
                if let Some(list) = entities {
                    for (pos, be) in list {
                        if be
                            .as_any()
                            .is::<crate::block::entities::end_portal::EndPortalBlockEntity>()
                            || world.get_block(&pos) == &Block::END_PORTAL
                        {
                            let candidate = BlockPos::new(pos.0.x, pos.0.y, pos.0.z);
                            if Self::matches_exit_portal_pattern(world, candidate) {
                                self.exit_portal_location = Some(candidate);
                                return Some(candidate);
                            }
                        }
                    }
                }
            }
        }

        let top_y = world
            .get_top_block(Vector2::new(self.origin.0.x, self.origin.0.z))
            .max(100);
        for y in (40..=top_y).rev() {
            let candidate = BlockPos::new(self.origin.0.x, y, self.origin.0.z);
            if Self::matches_exit_portal_pattern(world, candidate) {
                self.exit_portal_location = Some(candidate);
                return Some(candidate);
            }
        }

        None
    }

    /// Whether the chunks of the arena are loaded with their entities. A dragon or crystal that
    /// is still missing would be replaced, or abort the respawn sequence.
    #[must_use]
    pub fn is_arena_loaded(&self, world: &Arc<World>) -> bool {
        let level = &world.level;
        self.skip_arena_loaded_check
            || self.arena_chunks().all(|pos| {
                let is_live =
                    level.read_entity_chunk_sync(&pos, |chunk| chunk.live.load(Ordering::Acquire));
                // The entities of an unreadable chunk never come.
                level.is_chunk_loaded(&pos)
                    && (is_live == Some(true) || level.is_chunk_unreadable(&pos))
            })
    }

    fn arena_chunks(&self) -> impl Iterator<Item = Vector2<i32>> + use<> {
        let origin = self.origin.chunk_position();
        let range = -ARENA_SIZE_CHUNKS..=ARENA_SIZE_CHUNKS;
        range.clone().flat_map(move |dx| {
            let range = range.clone();
            range.map(move |dz| Vector2::new(origin.x + dx, origin.y + dz))
        })
    }

    /// The chunks that stay loaded with their entities, even if no client sees them.
    pub(super) fn ticket_chunks(&self) -> impl Iterator<Item = Vector2<i32>> + use<> {
        let chunks = self.has_arena_ticket.then(|| self.arena_chunks());
        chunks.into_iter().flatten()
    }

    /// Vanilla `TicketType.DRAGON`, which is there while a player is near.
    fn update_arena_ticket(&mut self, world: &World) {
        let is_needed = !self.bossbar_players.is_empty();
        if is_needed == self.has_arena_ticket {
            return;
        }
        self.has_arena_ticket = is_needed;

        let chunks: Vec<_> = self.arena_chunks().collect();
        // The entities of a chunk stay in memory while it has a watcher.
        if is_needed {
            world.level.mark_chunks_as_newly_watched(&chunks);
        } else {
            world.level.mark_chunks_as_not_watched(&chunks);
        }
        let origin = self.origin.chunk_position();
        let level = ChunkLoading::FULL_CHUNK_LEVEL - ARENA_TICKET_RADIUS;
        let mut loading = world
            .level
            .chunk_loading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if is_needed {
            loading.add_ticket(origin, level);
        } else {
            loading.remove_ticket(origin, level);
        }
        loading.send_change();
    }

    // ── Dragon lifecycle ──────────────────────────────────────────────────────

    /// Vanilla `findOrCreateDragon`, with the fight unlocked while the dragon spawns.
    pub fn find_or_create_dragon(fight_mutex: &LeafMutex<Self>, world: &Arc<World>) {
        let uuid = Self::first_living_dragon(world).map(|e| e.get_entity().entity_uuid);

        if let Some(u) = uuid {
            debug!("Haven't seen our dragon, but found another one to use.");
            let mut fight = Self::lock(fight_mutex);
            fight.dragon_uuid = Some(u);
            fight.ticks_since_dragon_seen = 0;
        } else {
            debug!("Haven't seen the dragon, respawning it");
            Self::create_new_dragon_unlocked(fight_mutex, world);
        }
    }

    /// The exit portal, if the dragon was never killed and it is missing.
    fn missing_exit_portal(&mut self, world: &Arc<World>) -> Option<BlockPos> {
        (!self.previously_killed && self.find_exit_portal(world).is_none())
            .then(|| self.exit_portal_target(world))
    }

    /// Vanilla `createNewDragon`: at the block corner 128 above the origin, a random yaw, the
    /// fight origin and the holding pattern.
    fn new_dragon(&self, world: &Arc<World>, uuid: Uuid) -> Arc<dyn EntityBase> {
        let spawn_y = self.origin.0.y + DRAGON_SPAWN_Y;
        let position = Vector3::new(
            f64::from(self.origin.0.x),
            f64::from(spawn_y),
            f64::from(self.origin.0.z),
        );
        let dragon =
            crate::entity::r#type::from_type(&EntityType::ENDER_DRAGON, position, world, uuid);

        if let Some(dragon_entity) = dragon
            .cast_any()
            .downcast_ref::<crate::entity::boss::ender_dragon::EnderDragonEntity>(
        ) {
            dragon_entity.set_fight_origin(self.origin);
            dragon_entity
                .set_phase(crate::entity::boss::ender_dragon::phase::PhaseId::HoldingPattern);
            let yaw = rand::random::<f32>() * 360.0;
            let entity = dragon.get_entity();
            entity.yaw.store(yaw);
            entity.head_yaw.store(yaw);
            entity.body_yaw.store(yaw);
        }
        dragon
    }

    pub fn create_new_dragon(&mut self, world: &Arc<World>) -> Option<Uuid> {
        if let Some(portal) = self.missing_exit_portal(world) {
            super::end_podium::place(world, portal, false);
        }

        let uuid = Uuid::new_v4();
        world.spawn_entity_non_save(self.new_dragon(world, uuid));
        self.dragon_uuid = Some(uuid);
        self.dragon_killed = false;
        info!("Spawned ender dragon {:?}.", uuid);
        Some(uuid)
    }

    /// [`Self::create_new_dragon`] with the fight unlocked while the world changes.
    fn create_new_dragon_unlocked(fight_mutex: &LeafMutex<Self>, world: &Arc<World>) {
        let portal = Self::lock(fight_mutex).missing_exit_portal(world);
        if let Some(portal) = portal {
            super::end_podium::place(world, portal, false);
        }

        let uuid = Uuid::new_v4();
        let dragon = Self::lock(fight_mutex).new_dragon(world, uuid);
        world.spawn_entity_non_save(dragon);
        let mut fight = Self::lock(fight_mutex);
        fight.dragon_uuid = Some(uuid);
        fight.dragon_killed = false;
        info!("Spawned ender dragon {:?}.", uuid);
    }

    pub fn update_dragon(
        &mut self,
        world: &Arc<World>,
        dragon_uuid: Uuid,
        health: f32,
        max_health: f32,
        custom_name: Option<&TextComponent>,
    ) {
        if Some(dragon_uuid) != self.dragon_uuid {
            return;
        }

        self.ticks_since_dragon_seen = 0;
        let fraction = if max_health > 0.0 {
            (health / max_health).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.update_bossbar_health(world, fraction);

        if let Some(name) = custom_name {
            self.update_bossbar_title(world, name);
        }
    }

    /// Vanilla `setDragonKilled`, with the fight unlocked while the world changes.
    pub fn set_dragon_killed(fight_mutex: &LeafMutex<Self>, world: &Arc<World>, killed_uuid: Uuid) {
        let (portal, gateway, egg) = {
            let mut fight = Self::lock(fight_mutex);
            if fight.dragon_uuid.is_some() && Some(killed_uuid) != fight.dragon_uuid {
                return;
            }
            fight.update_bossbar_health(world, 0.0);
            fight.remove_all_bossbar(world);
            let portal = fight.exit_portal_target(world);
            let gateway = fight.next_gateway();
            // The dragon egg on the first kill, on top of the podium (vanilla
            // `getHeightmapPos(MOTION_BLOCKING, getPodiumLocation(origin))`).
            let egg = (!fight.previously_killed).then(|| {
                let podium = fight.origin;
                let y = world.get_heightmap_height(
                    pumpkin_world::chunk::ChunkHeightmapType::MotionBlocking,
                    podium.0.x,
                    podium.0.z,
                ) + 1;
                BlockPos::new(podium.0.x, y, podium.0.z)
            });
            (portal, gateway, egg)
        };

        // Activate the exit portal.
        super::end_podium::place(world, portal, true);
        // Spawn a new end gateway.
        if let Some(gateway) = gateway {
            info!("Spawning new end gateway at pos {:?}", gateway);
            Self::spawn_new_gateway_at(world, gateway);
        }
        if let Some(egg) = egg {
            world.set_block_state(
                &egg,
                Block::DRAGON_EGG.default_state.id,
                BlockFlags::NOTIFY_LISTENERS,
            );
        }

        let mut fight = Self::lock(fight_mutex);
        fight.previously_killed = true;
        fight.dragon_killed = true;
        fight.dragon_uuid = None;
    }

    pub fn update_crystal_count(&mut self, world: &Arc<World>) {
        self.ticks_since_crystals_scanned = 0;
        self.alive_crystals = 0;

        for spike in &Self::get_spikes() {
            self.alive_crystals += Self::crystals_on(world, spike).len() as i32;
        }

        debug!("Found {} end crystals still alive.", self.alive_crystals);
    }

    // ── Crystal destruction ───────────────────────────────────────────────────

    /// Vanilla `onCrystalDestroyed`, with the fight unlocked while the world changes.
    pub fn on_crystal_destroyed(
        fight_mutex: &LeafMutex<Self>,
        world: &Arc<World>,
        crystal_uuid: Uuid,
    ) {
        Self::on_crystal_destroyed_by(fight_mutex, world, crystal_uuid, None);
    }

    /// Vanilla `onCrystalDestroyed(crystal, source)`: an abort of the respawn, or the crystal
    /// count and then the dragon's own `onCrystalDestroyed`, with the fight unlocked.
    pub fn on_crystal_destroyed_by(
        fight_mutex: &LeafMutex<Self>,
        world: &Arc<World>,
        crystal_uuid: Uuid,
        crystal: Option<(i32, BlockPos, Option<&dyn EntityBase>)>,
    ) {
        let (portal, dragon) = {
            let mut fight = Self::lock(fight_mutex);
            if fight.respawn_stage.is_some() && fight.respawn_crystals.contains(&crystal_uuid) {
                (Some(fight.start_abort(world)), None)
            } else {
                fight.update_crystal_count(world);
                (None, fight.dragon_uuid)
            }
        };
        if let Some(portal) = portal {
            super::end_podium::place(world, portal, true);
        }
        if let Some(dragon_uuid) = dragon
            && let Some((crystal_id, crystal_pos, cause)) = crystal
            && let Some(dragon) = world.get_entity_by_uuid(dragon_uuid)
            && let Some(dragon) = dragon
                .cast_any()
                .downcast_ref::<crate::entity::boss::ender_dragon::EnderDragonEntity>(
            )
        {
            dragon.on_crystal_destroyed(world, crystal_id, crystal_pos, cause);
        }
    }

    /// Vanilla `resetSpikeCrystals` part of the abort. Returns where the exit portal must be
    /// placed (active) once the fight is unlocked.
    fn start_abort(&mut self, world: &Arc<World>) -> BlockPos {
        debug!("Aborting dragon respawn sequence.");
        self.respawn_stage = None;
        self.respawn_time = 0;
        self.reset_spike_crystals(world);
        self.exit_portal_target(world)
    }

    // ── Respawn sequence ──────────────────────────────────────────────────────

    /// Vanilla `tryRespawn`, with the fight unlocked while the world changes.
    pub fn try_respawn(fight_mutex: &LeafMutex<Self>, world: &Arc<World>) {
        let location = {
            let mut fight = Self::lock(fight_mutex);
            if !fight.dragon_killed || fight.respawn_stage.is_some() {
                return;
            }
            fight.exit_portal_location.map_or_else(
                || {
                    debug!("Tried to respawn, but need to find the portal first.");
                    fight.find_exit_portal(world).map_or_else(
                        || {
                            debug!("Couldn't find a portal, so we made one.");
                            Err(fight.exit_portal_target(world))
                        },
                        |found| {
                            debug!("Found the exit portal & saved its location for next time.");
                            Ok(found)
                        },
                    )
                },
                Ok,
            )
        };
        let portal_loc = match location {
            Ok(location) => location,
            Err(portal) => {
                super::end_podium::place(world, portal, true);
                portal
            }
        };

        let center = BlockPos::new(portal_loc.0.x, portal_loc.0.y + 1, portal_loc.0.z);
        // `Direction.Plane.HORIZONTAL` (north, east, south, west): every crystal whose box meets
        // the block three away (`getEntitiesOfClass(EndCrystal.class, new AABB(pos))`).
        let offsets = [
            (0, -3), // North
            (3, 0),  // East
            (0, 3),  // South
            (-3, 0), // West
        ];

        let mut crystals = Vec::new();
        for (dx, dz) in offsets {
            let target_pos = BlockPos::new(center.0.x + dx, center.0.y, center.0.z + dz);
            let found = world
                .get_entities_of_type_at_box(&BoundingBox::from_block(&target_pos), |kind| {
                    kind == &EntityType::END_CRYSTAL
                });
            if found.is_empty() {
                return;
            }
            crystals.extend(found.iter().map(|crystal| crystal.get_entity().entity_uuid));
        }

        debug!("Found all crystals, respawning dragon.");
        Self::respawn_dragon(fight_mutex, world, crystals);
    }

    /// Vanilla `respawnDragon`, with the fight unlocked while the world changes.
    pub fn respawn_dragon(fight_mutex: &LeafMutex<Self>, world: &Arc<World>, crystals: Vec<Uuid>) {
        let location = {
            let mut fight = Self::lock(fight_mutex);
            if !fight.dragon_killed || fight.respawn_stage.is_some() {
                return;
            }
            fight.find_exit_portal(world).or(fight.exit_portal_location)
        };

        if let Some(loc) = location {
            for dy in -1i32..=4 {
                for dx in -3i32..=3 {
                    for dz in -3i32..=3 {
                        let p = BlockPos::new(loc.0.x + dx, loc.0.y + dy, loc.0.z + dz);
                        let b = world.get_block(&p);
                        if b == &Block::BEDROCK || b == &Block::END_PORTAL {
                            world.set_block_state(
                                &p,
                                Block::END_STONE.default_state.id,
                                BlockFlags::NOTIFY_ALL,
                            );
                        }
                    }
                }
            }
        }

        let portal = {
            let mut fight = Self::lock(fight_mutex);
            // Started from another thread while the fight was unlocked.
            if fight.respawn_stage.is_some() {
                return;
            }
            fight.respawn_stage = Some(DragonRespawnStage::Start);
            fight.respawn_time = 0;
            fight.exit_portal_target(world)
        };
        super::end_podium::place(world, portal, false);
        Self::lock(fight_mutex).respawn_crystals = crystals;
    }

    pub fn set_respawn_stage(&mut self, world: &Arc<World>, stage: DragonRespawnStage) {
        if self.respawn_stage.is_none() {
            tracing::warn!("Dragon respawn isn't in progress, can't skip ahead in the animation.");
            return;
        }

        self.respawn_time = 0;
        if stage == DragonRespawnStage::End {
            self.respawn_stage = None;
            self.dragon_killed = false;
            self.create_new_dragon(world);
        } else {
            self.respawn_stage = Some(stage);
        }
    }

    fn tick_respawn_stage(
        &mut self,
        world: &Arc<World>,
        stage: DragonRespawnStage,
        time: i32,
    ) -> Option<RespawnStep> {
        let origin_y = self.origin.0.y + DRAGON_SPAWN_Y;
        let origin_target = BlockPos::new(self.origin.0.x, origin_y, self.origin.0.z);

        let entities = world.entities.load();
        let mut live_crystals = Vec::new();
        for uuid in &self.respawn_crystals {
            if let Some(e) = entities
                .iter()
                .find(|e| e.get_entity().entity_uuid == *uuid)
                && let Some(crystal) = e.cast_any().downcast_ref::<EndCrystalEntity>()
            {
                live_crystals.push(crystal);
            }
        }

        if live_crystals.is_empty() {
            // `abortRespawnSequence`, with the portal placed after the unlock.
            return Some(RespawnStep::Aborted {
                portal: self.start_abort(world),
            });
        }

        match stage {
            DragonRespawnStage::Start => {
                for crystal in &live_crystals {
                    crystal.set_beam_target(Some(origin_target));
                }
                self.set_respawn_stage(world, DragonRespawnStage::PreparingToSummonPillars);
            }
            DragonRespawnStage::PreparingToSummonPillars => {
                if time < 100 {
                    if time == 0 || time == 50 || time == 51 || time == 52 || time >= 95 {
                        world.sync_world_event(
                            WorldEvent::AnimationDragonSummonRoar,
                            origin_target,
                            0,
                        );
                    }
                } else {
                    self.set_respawn_stage(world, DragonRespawnStage::SummoningPillars);
                }
            }
            DragonRespawnStage::SummoningPillars => {
                let flag = time % 40 == 0;
                let flag1 = time % 40 == 39;
                if flag || flag1 {
                    let spikes = Self::get_spikes();
                    let j = (time / 40) as usize;
                    if j < spikes.len() {
                        let spike = &spikes[j];
                        if flag {
                            let spike_target =
                                BlockPos::new(spike.center_x, spike.height + 1, spike.center_z);
                            for crystal in &live_crystals {
                                crystal.set_beam_target(Some(spike_target));
                            }
                        } else {
                            return Some(RespawnStep::Explosion(RespawnExplosion::Spike(*spike)));
                        }
                    } else if flag {
                        self.set_respawn_stage(world, DragonRespawnStage::SummoningDragon);
                    }
                }
            }
            DragonRespawnStage::SummoningDragon => {
                if time >= 100 {
                    // `set_respawn_stage(End)`; the dragon spawns after the unlock.
                    self.respawn_time = 0;
                    self.respawn_stage = None;
                    self.dragon_killed = false;
                    let crystals = entities
                        .iter()
                        .filter(|e| self.respawn_crystals.contains(&e.get_entity().entity_uuid));
                    return Some(RespawnStep::SummonDragon(crystals.cloned().collect()));
                } else if time >= 80 {
                    world.sync_world_event(WorldEvent::AnimationDragonSummonRoar, origin_target, 0);
                } else if time == 0 {
                    for spike in &Self::get_spikes() {
                        for entity in Self::crystals_on(world, spike) {
                            if let Some(crystal) =
                                entity.cast_any().downcast_ref::<EndCrystalEntity>()
                            {
                                crystal.set_beam_target(Some(origin_target));
                            }
                        }
                    }
                } else if time < 5 {
                    world.sync_world_event(WorldEvent::AnimationDragonSummonRoar, origin_target, 0);
                }
            }
            DragonRespawnStage::End => {}
        }
        None
    }

    fn rebuild_spike(world: &Arc<World>, spike: &EndSpike) {
        for dx in -10i32..=10 {
            for dy in -10i32..=10 {
                for dz in -10i32..=10 {
                    let pos =
                        BlockPos::new(spike.center_x + dx, spike.height + dy, spike.center_z + dz);
                    let block = world.get_block(&pos);
                    if block != &Block::BEDROCK && block != &Block::OBSIDIAN && block != &Block::AIR
                    {
                        world.set_block_state(
                            &pos,
                            Block::AIR.default_state.id,
                            BlockFlags::NOTIFY_ALL,
                        );
                    }
                }
            }
        }
        world.explode(
            Vector3::new(
                spike.center_x as f64 + 0.5,
                spike.height as f64,
                spike.center_z as f64 + 0.5,
            ),
            5.0,
            crate::world::ExplosionInteraction::Block,
        );

        Self::regenerate_spike(world, spike);
    }

    fn regenerate_spike(world: &Arc<World>, spike: &EndSpike) {
        let bedrock_pos = BlockPos::new(spike.center_x, spike.height, spike.center_z);
        world.set_block_state(
            &bedrock_pos,
            Block::BEDROCK.default_state.id,
            BlockFlags::NOTIFY_ALL,
        );

        let fire_pos = BlockPos::new(spike.center_x, spike.height + 1, spike.center_z);
        world.set_block_state(
            &fire_pos,
            Block::FIRE.default_state.id,
            BlockFlags::NOTIFY_ALL,
        );

        if spike.guarded {
            for dy in 0i32..=3 {
                for dx in -2i32..=2 {
                    for dz in -2i32..=2 {
                        let x_wall = dx.abs() == 2;
                        let z_wall = dz.abs() == 2;
                        let on_top = dy == 3;
                        if !x_wall && !z_wall && !on_top {
                            continue;
                        }
                        let x_edge = x_wall || on_top;
                        let z_edge = z_wall || on_top;

                        let mut props =
                            pumpkin_data::block_properties::OakFenceLikeProperties::default(
                                &Block::IRON_BARS,
                            );
                        props.north = x_edge && dz != 2;
                        props.south = x_edge && dz != -2;
                        props.west = z_edge && dx != 2;
                        props.east = z_edge && dx != -2;

                        let bar_state = props.to_state_id(&Block::IRON_BARS);
                        world.set_block_state(
                            &BlockPos::new(
                                spike.center_x + dx,
                                spike.height + dy,
                                spike.center_z + dz,
                            ),
                            bar_state,
                            BlockFlags::NOTIFY_ALL,
                        );
                    }
                }
            }
        }

        let entity = Entity::new(
            world.clone(),
            Vector3::new(
                spike.center_x as f64 + 0.5,
                (spike.height + 1) as f64,
                spike.center_z as f64 + 0.5,
            ),
            &EntityType::END_CRYSTAL,
        );
        let crystal = Arc::new(EndCrystalEntity::new(entity));
        crystal.set_show_bottom(true);
        crystal.set_invulnerable(false);
        world.spawn_entity_non_save(crystal);
    }

    pub fn reset_spike_crystals(&self, world: &Arc<World>) {
        for spike in &Self::get_spikes() {
            for entity in Self::crystals_on(world, spike) {
                if let Some(crystal) = entity.cast_any().downcast_ref::<EndCrystalEntity>() {
                    crystal.set_invulnerable(false);
                    crystal.set_beam_target(None);
                }
            }
        }
    }

    /// Vanilla `spike.getTopBoundingBox()`: the spike's square (no extra block) over the whole
    /// `DimensionType` height.
    fn spike_top_box(spike: &EndSpike) -> BoundingBox {
        BoundingBox::new(
            Vector3::new(
                f64::from(spike.center_x - spike.radius),
                -2032.0,
                f64::from(spike.center_z - spike.radius),
            ),
            Vector3::new(
                f64::from(spike.center_x + spike.radius),
                2031.0,
                f64::from(spike.center_z + spike.radius),
            ),
        )
    }

    /// `getEntitiesOfClass(EndCrystal.class, spike.getTopBoundingBox())`: the crystals whose box
    /// meets the spike's top box.
    fn crystals_on(world: &World, spike: &EndSpike) -> Vec<Arc<dyn EntityBase>> {
        world.get_entities_of_type_at_box(&Self::spike_top_box(spike), |kind| {
            kind == &EntityType::END_CRYSTAL
        })
    }

    /// Vanilla `level.getDragons().get(0)`: the first ender dragon of the level that is alive
    /// (`LivingEntity::isAlive`).
    fn first_living_dragon(world: &World) -> Option<Arc<dyn EntityBase>> {
        world
            .entities
            .load()
            .iter()
            .find(|e| {
                e.get_entity().entity_type == &EntityType::ENDER_DRAGON
                    && e.get_entity().is_alive()
                    && e.get_living_entity()
                        .is_some_and(|living| living.health.load() > 0.0)
            })
            .cloned()
    }

    // ── Gateway spawning ──────────────────────────────────────────────────────

    pub fn remove_all_gateways(&mut self) {
        self.gateways.clear();
    }

    pub fn spawn_new_gateway(&mut self, world: &Arc<World>) {
        if let Some(pos) = self.next_gateway() {
            info!("Spawning new end gateway at pos {:?}", pos);
            Self::spawn_new_gateway_at(world, pos);
        }
    }

    /// Takes the next gateway of the list and returns where it goes.
    fn next_gateway(&mut self) -> Option<BlockPos> {
        let gateway = self.gateways.pop()?;
        let angle = 2.0 * (-std::f64::consts::PI + (std::f64::consts::PI / 20.0) * gateway as f64);
        let x = (GATEWAY_DISTANCE * angle.cos()).floor() as i32;
        let z = (GATEWAY_DISTANCE * angle.sin()).floor() as i32;
        Some(BlockPos::new(x, GATEWAY_Y, z))
    }

    pub fn spawn_new_gateway_at(world: &Arc<World>, pos: BlockPos) {
        world.sync_world_event(WorldEvent::AnimationEndGatewaySpawn, pos, 0);

        for dx in -1i32..=1 {
            for dy in -2i32..=2 {
                for dz in -1i32..=1 {
                    let same_x = dx == 0;
                    let same_y = dy == 0;
                    let same_z = dz == 0;
                    let end = dy.abs() == 2;
                    let target = BlockPos::new(pos.0.x + dx, pos.0.y + dy, pos.0.z + dz);

                    if same_x && same_y && same_z {
                        world.set_block_state(
                            &target,
                            Block::END_GATEWAY.default_state.id,
                            BlockFlags::NOTIFY_LISTENERS,
                        );
                    } else if same_y {
                        world.set_block_state(
                            &target,
                            Block::AIR.default_state.id,
                            BlockFlags::NOTIFY_LISTENERS,
                        );
                    } else if (end && same_x && same_z) || ((same_x || same_z) && !end) {
                        world.set_block_state(
                            &target,
                            Block::BEDROCK.default_state.id,
                            BlockFlags::NOTIFY_LISTENERS,
                        );
                    } else {
                        world.set_block_state(
                            &target,
                            Block::AIR.default_state.id,
                            BlockFlags::NOTIFY_LISTENERS,
                        );
                    }
                }
            }
        }
    }

    // ── Crystal spawning ──────────────────────────────────────────────────────

    pub fn spawn_crystals(&mut self, world: &Arc<World>) {
        Self::spawn_crystals_in(world);
    }

    fn spawn_crystals_in(world: &Arc<World>) {
        let spikes = Self::get_spikes();
        for spike in &spikes {
            let already_has_crystal = !Self::crystals_on(world, spike).is_empty();

            if already_has_crystal {
                continue;
            }

            let crystal_entity = Entity::new(
                world.clone(),
                Vector3::new(
                    spike.center_x as f64 + 0.5,
                    (spike.height + 1) as f64,
                    spike.center_z as f64 + 0.5,
                ),
                &EntityType::END_CRYSTAL,
            );
            let crystal = Arc::new(EndCrystalEntity::new(crystal_entity));
            crystal.set_show_bottom(spike.guarded);
            crystal.set_invulnerable(false);
            world.spawn_entity(crystal);
        }
    }

    // ── Exit portal ───────────────────────────────────────────────────────────

    pub fn spawn_exit_portal(&mut self, world: &Arc<World>, active: bool) {
        let portal = self.exit_portal_target(world);
        super::end_podium::place(world, portal, active);
    }

    /// Where the exit portal goes; found and kept on the first call.
    fn exit_portal_target(&mut self, world: &Arc<World>) -> BlockPos {
        if self.exit_portal_location.is_none() {
            let mut portal_y = 65;
            for y in (50..=100).rev() {
                let b = world.get_block(&BlockPos::new(self.origin.0.x, y, self.origin.0.z));
                if b == &Block::END_STONE || b == &Block::BEDROCK {
                    portal_y = y;
                    break;
                }
            }

            self.exit_portal_location =
                Some(BlockPos::new(self.origin.0.x, portal_y, self.origin.0.z));
        }
        self.exit_portal_location.unwrap_or(self.origin)
    }

    // ── Boss-bar management ───────────────────────────────────────────────────

    fn make_bossbar(&self) -> Bossbar {
        Bossbar {
            uuid: self.bossbar_uuid,
            title: TextComponent::translate(
                "entity.minecraft.ender_dragon",
                Vec::<TextComponent>::new(),
            ),
            health: 1.0,
            color: BossbarColor::Pink,
            division: BossbarDivisions::NoDivision,
            flags: BossbarFlags::DRAGON_BAR | BossbarFlags::CREATE_FOG | BossbarFlags::DARKEN_SKY,
        }
    }

    fn update_bossbar_health(&self, world: &Arc<World>, health: f32) {
        for player in world.players.load().iter() {
            if self.bossbar_players.contains(&player.gameprofile.id) {
                player.update_bossbar_health(&self.bossbar_uuid, health);
            }
        }
    }

    fn update_bossbar_title(&self, world: &Arc<World>, title: &TextComponent) {
        for player in world.players.load().iter() {
            if self.bossbar_players.contains(&player.gameprofile.id) {
                player.update_bossbar_title(&self.bossbar_uuid, title.clone());
            }
        }
    }

    fn remove_all_bossbar(&mut self, world: &Arc<World>) {
        for player in world.players.load().iter() {
            if self.bossbar_players.contains(&player.gameprofile.id) {
                player.remove_bossbar(self.bossbar_uuid);
            }
        }
        self.bossbar_players.clear();
    }

    fn update_players(&mut self, world: &Arc<World>) {
        let players = world.players.load();
        let target_y = self.origin.0.y as f64 + DRAGON_SPAWN_Y as f64;
        let origin_x = self.origin.0.x as f64;
        let origin_z = self.origin.0.z as f64;

        // `ENTITY_STILL_ALIVE.and(withinDistance(.., 192))`: alive, and at most 192 away.
        let current: Vec<Uuid> = players
            .iter()
            .filter(|p| {
                let pos = p.living_entity.entity.pos.load();
                let dx = pos.x - origin_x;
                let dy = pos.y - target_y;
                let dz = pos.z - origin_z;
                p.living_entity.entity.is_alive()
                    && p.living_entity.health.load() > 0.0
                    && dx * dx + dy * dy + dz * dz <= ARENA_RADIUS * ARENA_RADIUS
            })
            .map(|p| p.gameprofile.id)
            .collect();

        // Add newly-in-range players
        for &uid in &current {
            if !self.bossbar_players.contains(&uid) {
                if !self.dragon_killed
                    && let Some(p) = players.iter().find(|p| p.gameprofile.id == uid)
                {
                    p.send_bossbar(&self.make_bossbar());
                }
                self.bossbar_players.push(uid);
            }
        }

        // Remove out-of-range players
        let to_remove: Vec<Uuid> = self
            .bossbar_players
            .iter()
            .filter(|uid| !current.contains(uid))
            .copied()
            .collect();

        for uid in &to_remove {
            if let Some(player) = players.iter().find(|player| &player.gameprofile.id == uid) {
                player.remove_bossbar(self.bossbar_uuid);
            }
            self.bossbar_players.retain(|u| u != uid);
        }
    }

    // ── Public queries ────────────────────────────────────────────────────────

    #[must_use]
    pub const fn alive_crystals(&self) -> i32 {
        self.alive_crystals
    }

    #[must_use]
    pub const fn has_previously_killed_dragon(&self) -> bool {
        self.previously_killed
    }

    #[must_use]
    pub const fn is_respawning(&self) -> bool {
        self.respawn_stage.is_some()
    }

    #[must_use]
    pub const fn dragon_uuid(&self) -> Option<Uuid> {
        self.dragon_uuid
    }
}

#[cfg(test)]
impl DragonFight {
    /// Test hook: a player near the fight that stays without a player in the world. The arena
    /// stays in memory, but without a loading ticket, which would generate over the test chunks.
    pub(crate) fn keep_bossbar_player(&mut self, world: &World, player: Uuid) {
        self.bossbar_players.push(player);
        self.has_arena_ticket = true;
        let chunks: Vec<_> = self.arena_chunks().collect();
        world.level.mark_chunks_as_newly_watched(&chunks);
        self.ticks_since_last_player_scan = i32::MIN / 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Like an end crystal hurt by a plugin: a spawn handler that locks the fight.
    struct LockFight {
        calls: std::sync::atomic::AtomicUsize,
    }

    impl
        crate::plugin::EventRwHandler<
            crate::plugin::api::events::entity::entity_spawn::EntitySpawnEvent,
        > for LockFight
    {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<crate::server::Server>,
            event: &'a mut crate::plugin::api::events::entity::entity_spawn::EntitySpawnEvent,
        ) -> futures::future::BoxFuture<'a, ()> {
            Box::pin(async move {
                if let Some(fight) = &event.world.dragon_fight {
                    drop(DragonFight::lock(fight));
                    self.calls.fetch_add(1, Ordering::Relaxed);
                }
            })
        }
    }

    /// A handler of events fired by a block change: it locks the fight too.
    impl
        crate::plugin::EventRwHandler<
            crate::plugin::api::events::block::block_physics::BlockPhysicsEvent,
        > for LockFight
    {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<crate::server::Server>,
            event: &'a mut crate::plugin::api::events::block::block_physics::BlockPhysicsEvent,
        ) -> futures::future::BoxFuture<'a, ()> {
            Box::pin(async move {
                if let Some(fight) = &event.world.dragon_fight {
                    drop(DragonFight::lock(fight));
                    self.calls.fetch_add(1, Ordering::Relaxed);
                }
            })
        }
    }

    /// Like a protocol plugin: a handler of sent packets that locks the fight.
    impl crate::plugin::EventRwHandler<crate::plugin::api::events::server::packet::PacketSentEvent>
        for LockFight
    {
        fn handle<'a>(
            &'a self,
            _server: &'a Arc<crate::server::Server>,
            event: &'a mut crate::plugin::api::events::server::packet::PacketSentEvent,
        ) -> futures::future::BoxFuture<'a, ()> {
            Box::pin(async move {
                if let Some(fight) = &event.player.world().dragon_fight {
                    drop(DragonFight::lock(fight));
                    self.calls.fetch_add(1, Ordering::Relaxed);
                }
            })
        }
    }

    /// A server with an end whose arena chunks are empty.
    async fn end_server() -> Result<
        (tempfile::TempDir, Arc<crate::server::Server>, Arc<World>),
        Box<dyn std::error::Error>,
    > {
        use pumpkin_config::{AdvancedConfiguration, BasicConfiguration};

        let folder = tempfile::tempdir()?;
        let mut advanced_config = AdvancedConfiguration::default();
        // Pinned: this test means the global tick, not the default regions mode.
        advanced_config.world.regions.mode = pumpkin_config::world::RegionMode::Global;
        advanced_config.update_checker.enabled = false;
        advanced_config.networking.java.online_mode = false;
        advanced_config.networking.bedrock.enabled = false;
        let server = crate::server::Server::new(
            BasicConfiguration {
                default_level_name: folder.path().to_string_lossy().into_owned(),
                allow_nether: false,
                allow_end: true,
                ..Default::default()
            },
            advanced_config,
            crate::data::VanillaData::default(),
            Vec::new(),
        )
        .await?;
        let end = server.get_world_from_dimension(&pumpkin_data::dimension::Dimension::THE_END);
        for cx in -ARENA_SIZE_CHUNKS..=ARENA_SIZE_CHUNKS {
            for cz in -ARENA_SIZE_CHUNKS..=ARENA_SIZE_CHUNKS {
                end.level.loaded_chunks.insert(
                    Vector2::new(cx, cz),
                    pumpkin_world::chunk::ChunkData::empty_sync(cx, cz),
                );
            }
        }
        Ok((folder, server, end))
    }

    /// Runs `run` with the end's fight on another thread; an error if it does not end in
    /// 10 s (a deadlock) or panics (in debug builds, a leaf lock held while an event fires).
    fn on_thread(
        end: &Arc<World>,
        run: impl FnOnce(&LeafMutex<DragonFight>, &Arc<World>) + Send + 'static,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (done, finished) = std::sync::mpsc::channel();
        let end = end.clone();
        std::thread::spawn(move || {
            if let Some(fight) = &end.dragon_fight {
                run(fight, &end);
            }
            let _ = done.send(());
        });
        finished
            .recv_timeout(std::time::Duration::from_secs(10))
            .map_err(|_| "the fight did not finish (deadlock or panic)")?;
        Ok(())
    }

    /// The first fight tick spawns the crystals; a handler of their spawn event can use the
    /// fight.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_spawn_handler_can_use_the_fight() -> Result<(), Box<dyn std::error::Error>> {
        let (_folder, server, end) = end_server().await?;
        let fight_mutex = end.dragon_fight.as_ref().ok_or("an end fight")?;
        let mut fight = DragonFight::lock(fight_mutex);
        fight.skip_arena_loaded_check();
        fight.bossbar_players.push(Uuid::new_v4());
        fight.ticks_since_last_player_scan = 0;
        assert!(fight.needs_state_scanning);
        drop(fight);
        let handler = Arc::new(LockFight {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        server.plugin_manager.register_blocking::<
            crate::plugin::api::events::entity::entity_spawn::EntitySpawnEvent,
            _,
        >(
            handler.clone(),
            crate::plugin::api::events::EventPriority::Normal,
            Some("test:lock_fight".to_string()),
        );

        on_thread(&end, DragonFight::tick)?;
        assert_eq!(
            handler.calls.load(Ordering::Relaxed),
            10,
            "one per end spike"
        );
        let fight = DragonFight::lock(fight_mutex);
        assert!(!fight.needs_state_scanning && fight.dragon_uuid.is_some());
        drop(fight);
        server.shutdown().await;
        Ok(())
    }

    /// A respawn from four crystals, its abort by a destroyed crystal and the kill of the
    /// dragon change blocks; handlers of their events can use the fight.
    #[tokio::test(flavor = "multi_thread")]
    async fn handlers_can_use_the_fight_during_a_respawn_and_a_kill()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_folder, server, end) = end_server().await?;
        let fight_mutex = end.dragon_fight.as_ref().ok_or("an end fight")?;
        let portal = BlockPos::new(0, 64, 0);
        super::super::end_podium::place(&end, portal, true);
        let mut fight = DragonFight::lock(fight_mutex);
        fight.skip_arena_loaded_check();
        fight.needs_state_scanning = false;
        fight.dragon_killed = true;
        fight.previously_killed = true;
        fight.exit_portal_location = Some(portal);
        drop(fight);
        let mut crystals = Vec::new();
        // Vanilla `tryRespawn` collects them north, east, south, west.
        for (dx, dz) in [(0, -3), (3, 0), (0, 3), (-3, 0)] {
            let entity = Entity::new(
                end.clone(),
                Vector3::new(f64::from(dx) + 0.5, 65.0, f64::from(dz) + 0.5),
                &EntityType::END_CRYSTAL,
            );
            let crystal: Arc<dyn EntityBase> = Arc::new(EndCrystalEntity::new(entity));
            crystals.push(crystal.get_entity().entity_uuid);
            end.spawn_entity(crystal);
        }
        let handler = Arc::new(LockFight {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        server.plugin_manager.register_blocking::<
            crate::plugin::api::events::block::block_physics::BlockPhysicsEvent,
            _,
        >(
            handler.clone(),
            crate::plugin::api::events::EventPriority::Normal,
            Some("test:lock_fight".to_string()),
        );

        on_thread(&end, DragonFight::try_respawn)?;
        let fight = DragonFight::lock(fight_mutex);
        assert_eq!(fight.respawn_stage, Some(DragonRespawnStage::Start));
        assert_eq!(fight.respawn_crystals, crystals);
        drop(fight);
        assert!(handler.calls.load(Ordering::Relaxed) > 0, "physics events");
        assert!(!DragonFight::has_active_exit_portal(&end));

        let destroyed = crystals[0];
        on_thread(&end, move |fight, end| {
            DragonFight::on_crystal_destroyed(fight, end, destroyed);
        })?;
        assert_eq!(DragonFight::lock(fight_mutex).respawn_stage, None);
        assert!(DragonFight::has_active_exit_portal(&end));

        let dragon = Uuid::new_v4();
        let gateways = {
            let mut fight = DragonFight::lock(fight_mutex);
            fight.dragon_uuid = Some(dragon);
            fight.dragon_killed = false;
            fight.gateways.len()
        };
        on_thread(&end, move |fight, end| {
            DragonFight::set_dragon_killed(fight, end, dragon);
        })?;
        let fight = DragonFight::lock(fight_mutex);
        assert!(fight.dragon_killed && fight.dragon_uuid.is_none());
        assert_eq!(fight.gateways.len() + 1, gateways);
        drop(fight);
        server.shutdown().await;
        Ok(())
    }

    /// The boss bar sent while the fight ticks goes out once the fight is unlocked, so a
    /// handler of sent packets can use the fight.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_packet_handler_can_use_the_fight() -> Result<(), Box<dyn std::error::Error>> {
        let (_folder, server, end) = end_server().await?;
        let fight_mutex = end.dragon_fight.as_ref().ok_or("an end fight")?;
        let (player, mut peer) =
            crate::entity::ai::test_support::java_sound_recipient(&server, &end, "near")?;
        player
            .living_entity
            .entity
            .set_pos(Vector3::new(0.5, 100.0, 0.5));
        server.runtime.spawn(async move {
            let _ = tokio::io::copy(&mut peer, &mut tokio::io::sink()).await;
        });
        let mut fight = DragonFight::lock(fight_mutex);
        fight.skip_arena_loaded_check();
        fight.needs_state_scanning = false;
        fight.dragon_killed = false;
        fight.dragon_uuid = Some(Uuid::new_v4());
        drop(fight);
        let handler = Arc::new(LockFight {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        server
            .plugin_manager
            .register_blocking::<crate::plugin::api::events::server::packet::PacketSentEvent, _>(
                handler.clone(),
                crate::plugin::api::events::EventPriority::Normal,
                Some("test:lock_fight".to_string()),
            );

        on_thread(&end, DragonFight::tick)?;
        assert_eq!(
            DragonFight::lock(fight_mutex).bossbar_players,
            [player.gameprofile.id]
        );
        assert!(
            handler.calls.load(Ordering::Relaxed) > 0,
            "the boss bar was sent"
        );
        server.shutdown().await;
        Ok(())
    }

    #[test]
    fn the_gateways_have_the_order_of_vanilla() {
        // The results of vanilla's `Util.shuffle` in the 26.3 server.
        for (seed, gateways) in [
            (
                0,
                [
                    6, 1, 15, 17, 4, 18, 12, 11, 14, 7, 19, 3, 16, 9, 8, 10, 2, 13, 5, 0,
                ],
            ),
            (
                -1_234_567_890_123i64,
                [
                    4, 9, 10, 7, 11, 16, 17, 19, 6, 5, 2, 18, 0, 15, 14, 1, 3, 13, 12, 8,
                ],
            ),
        ] {
            let mut fight = DragonFight::new();
            fight.init(seed as u64, BlockPos::ZERO);
            assert_eq!(fight.gateways, gateways);
        }
    }

    #[test]
    fn the_saved_fight_is_read_again() {
        let mut fight = DragonFight::new();
        fight.needs_state_scanning = false;
        fight.dragon_killed = true;
        fight.previously_killed = true;
        fight.respawn_stage = Some(DragonRespawnStage::SummoningPillars);
        fight.respawn_time = 77;
        fight.dragon_uuid = Some(Uuid::from_u128(1));
        fight.exit_portal_location = Some(BlockPos::new(0, 60, -1));
        fight.gateways = vec![3, 9];
        fight.respawn_crystals = vec![Uuid::from_u128(2), Uuid::from_u128(u128::MAX)];
        let mut data = NbtCompound::new();
        fight.write_nbt(&mut data);
        assert_eq!(data.child_tags.len(), 9);

        let mut read = DragonFight::new();
        read.read_nbt(&data);
        read.init(0, BlockPos::ZERO);
        let mut written = NbtCompound::new();
        read.write_nbt(&mut written);
        assert_eq!(written, data);
        assert_eq!(read.respawn_stage, fight.respawn_stage);
        assert_eq!(read.dragon_uuid, fight.dragon_uuid);
        assert_eq!(read.exit_portal_location, fight.exit_portal_location);
        assert_eq!(read.gateways, fight.gateways);
        assert_eq!(read.respawn_crystals, fight.respawn_crystals);

        // What is over does not stay in the file.
        read.respawn_stage = None;
        read.dragon_uuid = None;
        read.respawn_crystals.clear();
        read.write_nbt(&mut written);
        for name in ["respawn_stage", "dragon_uuid", "respawn_crystals"] {
            assert_eq!(written.get(name), None, "{name}");
        }

        // A world without the file is scanned.
        read.read_nbt(&NbtCompound::new());
        assert!(read.needs_state_scanning && !read.dragon_killed && read.gateways.is_empty());
    }
}
