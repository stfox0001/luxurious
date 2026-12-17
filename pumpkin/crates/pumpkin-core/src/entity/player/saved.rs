use super::{Player, RespawnExperience};
use crate::entity::EntityBase;
use crate::entity::r#type::{load_entity_from_nbt, self_and_passengers};
use crate::world::World;
use crossbeam::atomic::AtomicCell;
use pumpkin_data::dimension::Dimension;
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::{vector2::Vector2, vector3::Vector3};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// Tags that are absent from a save because of the player's state, or that only mattered for the
/// session that saved them. Any other tag that the server does not write stays as it was.
const TAGS_WITH_STATE: &[&str] = &[
    "AbsorptionAmount",
    "BukkitValues",
    "CustomName",
    "CustomNameVisible",
    "DeathTime",
    "FallDistance",
    "FallFlying",
    "Glowing",
    "HasVisualFire",
    "HurtByTimestamp",
    "HurtTime",
    "LastDeathLocation",
    "NoGravity",
    "Passengers",
    "PumpkinCustomData",
    "RootVehicle",
    "ShoulderEntityLeft",
    "ShoulderEntityRight",
    "Silent",
    "SpawnAngle",
    "SpawnDimension",
    "SpawnForced",
    "SpawnX",
    "SpawnY",
    "SpawnZ",
    "Statistics",
    "Tags",
    "Team",
    "TicksFrozen",
    "active_effects",
    "current_explosion_impact_pos",
    "current_impulse_context_reset_grace_time",
    "data",
    "ender_pearls",
    "entered_nether_pos",
    "equipment",
    "ignore_fall_damage_from_current_explosion",
    "last_explosion_impact_pos",
    "last_hurt_by_mob",
    "last_hurt_by_player",
    "last_hurt_by_player_memory_time",
    "post_effects",
    "previousPlayerGameType",
    "raid_omen_position",
    "respawn",
    "sleeping_pos",
    "ticks_since_last_hurt_by_mob",
];

/// What is saved with a player beside the state of the game.
pub struct SavedTags {
    unknown: Mutex<NbtCompound>,
    /// The compounds `CraftBukkit` and Paper keep in the player data, as they were loaded.
    bukkit: Mutex<NbtCompound>,
    paper: Mutex<NbtCompound>,
    first_played: AtomicCell<i64>,
    login_time: i64,
    ticks_lived: AtomicI32,
    entered_nether_pos: AtomicCell<Option<Vector3<f64>>>,
    /// Entities Minecraft saves in the player data, which join the world together with them.
    entities: Mutex<SavedEntities>,
}

#[derive(Default)]
pub struct SavedEntities {
    pub root_vehicle: Option<NbtCompound>,
    pub ender_pearls: Vec<NbtCompound>,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as i64)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn is_in_chunk(entity: &NbtCompound, chunk: Vector2<i32>) -> bool {
    let Some([x, _, z]) = entity.get_list("Pos") else {
        return false;
    };
    let section = |coordinate: &NbtTag| {
        let coordinate = coordinate.extract_double()?;
        Some((coordinate.floor() as i32) >> 4)
    };
    section(x) == Some(chunk.x) && section(z) == Some(chunk.y)
}

impl SavedTags {
    pub(super) fn new() -> Self {
        let now = now();
        Self {
            unknown: Mutex::default(),
            bukkit: Mutex::default(),
            paper: Mutex::default(),
            first_played: AtomicCell::new(now),
            login_time: now,
            ticks_lived: AtomicI32::new(0),
            entered_nether_pos: AtomicCell::new(None),
            entities: Mutex::default(),
        }
    }

    /// Takes the entities that belong in a chunk which is loaded now.
    fn take_entities(&self, dimension: &Dimension, chunk: Vector2<i32>) -> Vec<NbtCompound> {
        let mut entities = lock(&self.entities);
        let mut taken = Vec::new();
        taken.extend(
            entities
                .root_vehicle
                .take_if(|vehicle| is_in_chunk(vehicle, chunk)),
        );
        taken.extend(entities.ender_pearls.extract_if(.., |pearl| {
            pearl.get_string("ender_pearl_dimension") == Some(dimension.minecraft_name)
                && is_in_chunk(pearl, chunk)
        }));
        taken
    }
}

impl Player {
    /// Remembers the tags of the player's file that the server does not write itself.
    pub fn keep_unknown_tags(&self, loaded: &NbtCompound) {
        let mut written = NbtCompound::new();
        EntityBase::write_nbt(self, &mut written);
        let mut unknown = NbtCompound::new();
        for (key, tag) in &loaded.child_tags {
            if written.get(key).is_none() && !TAGS_WITH_STATE.contains(&&**key) {
                unknown.put(key, tag.clone());
            }
        }
        *lock(&self.saved.unknown) = unknown;
    }

    /// Adds the vehicle and ender pearls Minecraft saved in the player's file to the world, once
    /// their chunk is there.
    pub(crate) fn spawn_saved_entities(self: &Arc<Self>, world: &Arc<World>, chunk: Vector2<i32>) {
        for nbt in self.saved.take_entities(&world.dimension, chunk) {
            let Some(root) = load_entity_from_nbt(&nbt, Vector3::default(), world) else {
                let mut entities = lock(&self.saved.entities);
                if nbt.get("ender_pearl_dimension").is_some() {
                    entities.ender_pearls.push(nbt);
                } else {
                    entities.root_vehicle = Some(nbt);
                }
                continue;
            };
            for entity in self_and_passengers(&root) {
                match entity.get_mob() {
                    Some(mob) => mob.mob_init_data_tracker(),
                    None => entity.init_data_tracker(),
                }
                if world.add_entity_silent(entity.clone()) {
                    self.try_restore_vehicle(&entity);
                }
            }
        }
    }

    pub(super) fn read_saved_tags(&self, nbt: &NbtCompound) {
        let saved = &self.saved;
        let bukkit = nbt.get_compound("bukkit").cloned().unwrap_or_default();
        // `CraftPlayer.readExtraData` leaves a player without the compound at the current time
        if let Some(first_played) = bukkit.get_long("firstPlayed") {
            saved.first_played.store(first_played);
        }
        *lock(&saved.bukkit) = bukkit;
        *lock(&saved.paper) = nbt.get_compound("Paper").cloned().unwrap_or_default();
        saved.ticks_lived.store(
            nbt.get_int("Spigot.ticksLived").unwrap_or(0),
            Ordering::Relaxed,
        );
        saved
            .entered_nether_pos
            .store(
                nbt.get_list("entered_nether_pos")
                    .and_then(|position| match position {
                        [x, y, z] => Some(Vector3::new(
                            x.extract_double()?,
                            y.extract_double()?,
                            z.extract_double()?,
                        )),
                        _ => None,
                    }),
            );
        *self.post_effects.lock_ignore_poison() = nbt
            .get_list("post_effects")
            .unwrap_or_default()
            .iter()
            .filter_map(|effect| effect.extract_string().map(str::to_owned))
            .collect();
        *lock(&saved.entities) = SavedEntities {
            root_vehicle: nbt
                .get_compound("RootVehicle")
                .and_then(|vehicle| vehicle.get_compound("Entity"))
                .cloned(),
            ender_pearls: nbt
                .get_list("ender_pearls")
                .unwrap_or_default()
                .iter()
                .filter_map(|pearl| pearl.extract_compound().cloned())
                .collect(),
        };
    }

    /// Call this last: it only adds unknown tags that are still missing.
    pub(super) fn write_saved_tags(&self, nbt: &mut NbtCompound) {
        let saved = &self.saved;
        let now = now();

        let mut bukkit = lock(&saved.bukkit).clone();
        let experience = self
            .respawn_experience
            .load()
            .unwrap_or_else(|| RespawnExperience {
                keep_level: self.living_entity.health.load() <= 0.0
                    && self.keeps_inventory_on_death(),
                new_level: 0,
                new_exp: 0,
            });
        bukkit.put_bool("keepLevel", experience.keep_level);
        bukkit.put_int("newLevel", experience.new_level);
        bukkit.put_int("newExp", experience.new_exp);
        for key in ["newTotalExp", "expToDrop"] {
            if bukkit.get(key).is_none() {
                bukkit.put_int(key, 0);
            }
        }
        bukkit.put_long("firstPlayed", saved.first_played.load());
        bukkit.put_long("lastPlayed", now);
        bukkit.put_string("lastKnownName", self.gameprofile.name.clone());
        nbt.put_compound("bukkit", bukkit);

        let mut paper = lock(&saved.paper).clone();
        paper.put_long("LastLogin", saved.login_time);
        paper.put_long("LastSeen", now);
        nbt.put_compound("Paper", paper);

        nbt.put_int(
            "Spigot.ticksLived",
            saved
                .ticks_lived
                .load(Ordering::Relaxed)
                .saturating_add(self.tick_counter.load(Ordering::Relaxed)),
        );
        nbt.put_int("Bukkit.updateLevel", 2);
        let (most, least) = self.world().uuid.as_u64_pair();
        nbt.put_long("WorldUUIDMost", most as i64);
        nbt.put_long("WorldUUIDLeast", least as i64);

        if let Some(position) = saved.entered_nether_pos.load() {
            nbt.put(
                "entered_nether_pos",
                NbtTag::List(vec![
                    position.x.into(),
                    position.y.into(),
                    position.z.into(),
                ]),
            );
        }
        let post_effects = self.post_effects.lock_ignore_poison();
        if !post_effects.is_empty() {
            nbt.put(
                "post_effects",
                NbtTag::List(
                    post_effects
                        .iter()
                        .map(|effect| NbtTag::String(effect.as_str().into()))
                        .collect(),
                ),
            );
        }
        drop(post_effects);

        // Entities that have not joined the world yet
        let entities = lock(&saved.entities);
        if let Some(entity) = &entities.root_vehicle {
            let mut vehicle = nbt.get_compound("RootVehicle").cloned().unwrap_or_default();
            vehicle.put_compound("Entity", entity.clone());
            nbt.put_compound("RootVehicle", vehicle);
        }
        if !entities.ender_pearls.is_empty() {
            nbt.put(
                "ender_pearls",
                NbtTag::List(
                    entities
                        .ender_pearls
                        .iter()
                        .cloned()
                        .map(NbtTag::Compound)
                        .collect(),
                ),
            );
        }
        drop(entities);

        for (key, tag) in &lock(&saved.unknown).child_tags {
            if nbt.get(key).is_none() {
                nbt.put(key, tag.clone());
            }
        }
    }

    /// Remembers where the player went to the nether. Vanilla `ServerPlayer.teleport` and
    /// `triggerDimensionChangeTriggers`.
    pub(super) fn update_entered_nether_pos(&self, from: &Dimension, to: &Dimension) {
        if from == &Dimension::OVERWORLD && to == &Dimension::THE_NETHER {
            self.saved
                .entered_nether_pos
                .store(Some(self.living_entity.entity.pos.load()));
        } else if to != &Dimension::THE_NETHER {
            self.saved.entered_nether_pos.store(None);
        }
    }
}
