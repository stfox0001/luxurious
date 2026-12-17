mod option;
pub mod parser;

use crate::command::argument_types::entity;
use crate::command::argument_types::entity::ENTITY_SELECTOR_PERMISSION;
use crate::command::argument_types::entity_selector::parser::SELECTORS_NOT_ALLOWED_ERROR_TYPE;
use crate::command::argument_types::nbt_path::compare_nbt;
use crate::command::context::command_source::CommandSource;
use crate::command::errors::command_syntax_error::CommandSyntaxError;
use crate::entity::EntityBase;
use crate::entity::player::Player;
use crate::entity::player::advancement::AdvancementProgress;
use crate::world::World;
use pumpkin_data::Advancement;
use pumpkin_data::entity::EntityType;
use pumpkin_data::tag::{RegistryKey, get_tag_ids};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::GameMode;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::bounds::{DoubleBounds, FloatDegreeBounds, IntBounds};
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::math::wrap_degrees;
use rand::seq::SliceRandom;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use uuid::Uuid;

/// The command's chain borrows the regions a selector searches in `world` (FINAL §3.13): the
/// box's regions when the selector has one, else all of the world's. Nothing in `global`.
fn borrow_search(world: &Arc<World>, bounding_box: Option<BoundingBox>) {
    use crate::server::regions::access::{self, Access, ENTITY_QUERY_MARGIN, Target};
    if !access::regions_active() || world.regions().is_none() {
        return;
    }
    let target = bounding_box.map_or_else(
        || Target::World(Arc::clone(world)),
        |b| {
            Target::area(
                Arc::clone(world),
                (b.min.x, b.min.z),
                (b.max.x, b.max.z),
                ENTITY_QUERY_MARGIN,
            )
        },
    );
    // Reads never fail; a selector run without a chain reads as today.
    let _ = access::ensure(target, Access::Read);
}

/// The command's chain borrows the regions of the selected entities (it acts on them next). By
/// entity, so the borrow follows an entity that crosses into another region meanwhile (the
/// owners are resolved again until they stay put).
fn borrow_found(found: impl Iterator<Item = Arc<dyn EntityBase>>) {
    use crate::server::regions::access::{self, Access, Target};
    if !access::regions_active() {
        return;
    }
    for entity in found {
        if entity.get_entity().world.load().regions().is_some() {
            let _ = access::ensure(Target::Entity(entity), Access::Read);
        }
    }
}

/// Represents a structure that can target entities.
///
/// Not all selectors represented by this object start with `@`; this is also used for
/// selectors like *plain player names* and *bare UUIDs*.
pub struct EntitySelector {
    /// The maximum number of possible entities that can be selected.
    pub max_selected: i32,
    /// Whether this selector includes all entities rather than just players.
    pub includes_entities: bool,
    /// A list of predicates that must be satisfied by an entity to be part
    /// of this selector. Used for things like checking a game mode.
    pub predicates: Vec<EntitySelectorPredicate>,
    /// The distance range that this selector allows.
    pub distance: Option<DoubleBounds>,
    /// A function corresponding to how positions are provided for this selector, provided
    /// an initial [`Vector3<f64>`].
    pub position_function: PositionFunction,
    /// The limiting bounding box for this selector.
    pub bounding_box: Option<BoundingBox>,
    /// The sorting order of this selector.
    pub order: Order,
    /// Whether the selector represents the currently executing entity. Only true if `@s` is used.
    pub is_current_entity: bool,
    /// The limiting player name of this selector.
    pub player_name: Option<String>,
    /// The limiting UUID of this selector.
    pub entity_uuid: Option<Uuid>,
    /// The limiting entity type or tag for this selector.
    pub entity_type: Option<&'static EntityType>,
    /// Whether this selector uses a selector variable (like `@p`).
    pub uses_selector_variable: bool,
    /// Whether this selector limits entities to a certain world.
    pub is_world_limited: bool,
}

/// Vanilla `NbtPredicate.getEntityTagToCompare`.
#[must_use]
pub fn entity_tag_to_compare(entity: &dyn EntityBase) -> NbtCompound {
    let mut nbt = NbtCompound::default();
    entity.write_nbt(&mut nbt);
    if let Some(player) = entity.get_player()
        && let Some(selected) = player.inventory().held_item().to_nbt()
    {
        nbt.put_compound("SelectedItem", selected);
    }
    nbt
}

impl EntitySelector {
    /// Returns an [`Err`] if a [`CommandSource`] does not have permission to use
    /// this entity selector.
    pub fn check_permissions(&self, source: &CommandSource) -> Result<(), CommandSyntaxError> {
        if self.uses_selector_variable && !source.has_permission(ENTITY_SELECTOR_PERMISSION) {
            Err(SELECTORS_NOT_ALLOWED_ERROR_TYPE.create_without_context())
        } else {
            Ok(())
        }
    }

    const fn result_limit(&self) -> usize {
        if matches!(self.order, Order::Arbitrary) {
            self.max_selected as usize
        } else {
            usize::MAX
        }
    }

    /// Tries to find a single entity represented by this selector.
    pub fn find_single_entity(
        &self,
        source: &CommandSource,
    ) -> Result<Arc<dyn EntityBase>, CommandSyntaxError> {
        let list = self.find_entities(source)?;
        match list.as_slice() {
            [] => Err(entity::NO_ENTITIES_ERROR_TYPE.create_without_context()),
            [entity] => Ok(entity.clone()),
            _ => Err(entity::NOT_SINGLE_ENTITY_ERROR_TYPE.create_without_context()),
        }
    }

    /// Tries to find any entities represented by this selector. If none are found, an empty `Vec` will still be returned.
    ///
    /// In `regions` mode the command's chain borrows the regions it searches and those of the
    /// entities found (FINAL §3.13: `@e` borrows every region of the worlds it searches).
    pub fn find_entities(
        &self,
        source: &CommandSource,
    ) -> Result<Vec<Arc<dyn EntityBase>>, CommandSyntaxError> {
        let found = self.find_entities_unborrowed(source)?;
        borrow_found(found.iter().cloned());
        Ok(found)
    }

    fn find_entities_unborrowed(
        &self,
        source: &CommandSource,
    ) -> Result<Vec<Arc<dyn EntityBase>>, CommandSyntaxError> {
        self.check_permissions(source)?;
        if !self.includes_entities {
            self.find_players(source)
                .map(|v| v.into_iter().map(|p| p as Arc<dyn EntityBase>).collect())
        } else if let Some(name) = self.player_name.as_ref() {
            // Try to get the player by name.
            let player = source
                .server
                .as_ref()
                .and_then(|s| s.get_player_by_name(name));
            Ok(player.map_or_else(Vec::new, |p| vec![p as Arc<dyn EntityBase>]))
        } else if let Some(uuid) = self.entity_uuid.as_ref() {
            // Try to get an entity by UUID.
            for world in source.server().worlds.load().iter() {
                if let Some(entity) = world.get_entity_by_uuid(*uuid) {
                    return Ok(vec![entity]);
                }
            }
            Ok(Vec::new())
        } else {
            let origin = self.position_function.apply(source.position);
            let bounding_box = self.absolute_bounding_box(origin);
            let predicate = self.predicate(origin, bounding_box);
            if self.is_current_entity {
                Ok(source
                    .entity
                    .as_ref()
                    .filter(|p| predicate.test(p.as_ref()))
                    .map_or_else(Vec::new, |p| vec![p.clone()]))
            } else {
                let mut list = Vec::new();
                if self.is_world_limited {
                    borrow_search(source.world(), bounding_box);
                    self.add_entities(&mut list, source.world().as_ref(), bounding_box, &predicate);
                } else {
                    for world in source.server().worlds.load().iter() {
                        borrow_search(world, bounding_box);
                        self.add_entities(&mut list, world, bounding_box, &predicate);
                    }
                }

                Ok(self.sort_and_limit(origin, list))
            }
        }
    }

    fn add_entities(
        &self,
        list: &mut Vec<Arc<dyn EntityBase>>,
        world: &World,
        bounding_box: Option<BoundingBox>,
        predicate: &EntitySelectorPredicate,
    ) {
        let limit = self.result_limit();
        if let Some(b) = bounding_box {
            world.extend_entities_in_box_where(list, limit, b, |e| predicate.test(e));
        } else {
            world.extend_entities_where(list, limit, |e| predicate.test(e));
        }
    }

    /// Tries to find a single player represented by this selector.
    pub fn find_single_player(
        &self,
        source: &CommandSource,
    ) -> Result<Arc<Player>, CommandSyntaxError> {
        let mut list = self.find_players(source)?;
        match list.len() {
            0 => Err(entity::NO_PLAYERS_ERROR_TYPE.create_without_context()),
            1 => Ok(list.pop().unwrap()),
            _ => Err(entity::NOT_SINGLE_PLAYER_ERROR_TYPE.create_without_context()),
        }
    }

    /// Tries to find any players represented by this selector. In `regions` mode the command's
    /// chain borrows the regions of the players found.
    pub fn find_players(
        &self,
        source: &CommandSource,
    ) -> Result<Vec<Arc<Player>>, CommandSyntaxError> {
        let found = self.find_players_unborrowed(source)?;
        borrow_found(
            found
                .iter()
                .map(|player| Arc::clone(player) as Arc<dyn EntityBase>),
        );
        Ok(found)
    }

    fn find_players_unborrowed(
        &self,
        source: &CommandSource,
    ) -> Result<Vec<Arc<Player>>, CommandSyntaxError> {
        self.check_permissions(source)?;
        if let Some(name) = self.player_name.as_ref() {
            // Try to get the player by name.
            let player = source
                .server
                .as_ref()
                .and_then(|s| s.get_player_by_name(name));
            Ok(player.map_or_else(Vec::new, |p| vec![p]))
        } else if let Some(uuid) = self.entity_uuid.as_ref() {
            // Try to get an entity by UUID.
            for world in source.server().worlds.load().iter() {
                if let Some(player) = world.get_player_by_uuid(*uuid) {
                    return Ok(vec![player]);
                }
            }
            Ok(Vec::new())
        } else {
            let origin = self.position_function.apply(source.position);
            let bounding_box = self.absolute_bounding_box(origin);
            let predicate = self.predicate(origin, bounding_box);
            if self.is_current_entity {
                Ok(source
                    .entity
                    .as_ref()
                    .and_then(|e| {
                        source
                            .server()
                            .get_player_by_uuid(e.get_entity().entity_uuid)
                    })
                    .filter(|p| predicate.test(p.as_ref()))
                    .map_or_else(Vec::new, |p| vec![p]))
            } else {
                let limit = self.result_limit();
                let mut list = Vec::new();
                if limit > 0 {
                    if self.is_world_limited {
                        Self::add_players_from_world(source.world(), &mut list, &predicate, limit);
                    } else {
                        // Vanilla walks `PlayerList.getPlayers()`: join order over every
                        // dimension, not one dimension after the other.
                        for player in source.server().get_all_players() {
                            if predicate.test(player.as_ref()) {
                                list.push(player);
                                if list.len() >= limit {
                                    break;
                                }
                            }
                        }
                    }
                }

                Ok(self.sort_and_limit(origin, list))
            }
        }
    }

    fn add_players_from_world(
        world: &World,
        list: &mut Vec<Arc<Player>>,
        predicate: &EntitySelectorPredicate,
        limit: usize,
    ) {
        for player in world.players.load().iter() {
            if predicate.test(player.as_ref()) {
                list.push(player.clone());
                if list.len() >= limit {
                    return;
                }
            }
        }
    }

    #[must_use]
    pub fn absolute_bounding_box(&self, pos: Vector3<f64>) -> Option<BoundingBox> {
        self.bounding_box.map(|b| b.shift(pos))
    }

    /// Returns a [`EntitySelectorPredicate`] to test against an entity.
    #[must_use]
    fn predicate(
        &self,
        pos: Vector3<f64>,
        bounding_box: Option<BoundingBox>,
    ) -> EntitySelectorPredicate {
        let mut list = self.predicates.clone();

        if let Some(bounding_box) = bounding_box {
            list.push(EntitySelectorPredicate::BoundingBox(bounding_box));
        }
        if let Some(distance_bounds) = self.distance {
            list.push(EntitySelectorPredicate::Distance(distance_bounds, pos));
        }

        EntitySelectorPredicate::new_all_of(list)
    }

    /// Sorts the provided entities according to this selector's order ([`Order::Arbitrary`] by default)
    /// and limits the number of entries depending on this selector's limit.
    fn sort_and_limit<T: EntityBase + ?Sized>(
        &self,
        origin: Vector3<f64>,
        entities: Vec<Arc<T>>,
    ) -> Vec<Arc<T>> {
        self.order.sort_and_limit(
            entities.len().min(self.max_selected as usize),
            origin,
            entities,
        )
    }
}

/// A function that may or may not manipulate a provided position to be used by a parser.
pub enum PositionFunction {
    /// A function that does not affect a position and simply returns it.
    Identity,
    /// A function that may override one or more coordinates of a position depending
    /// on the position of the parse.
    ///
    /// If a position coordinate of the parser is set, the provided position's
    /// corresponding coordinate is replaced, and the new position is returned.
    OverrideWithParser(Vector3<Option<f64>>),
}

impl PositionFunction {
    fn apply(&self, pos: Vector3<f64>) -> Vector3<f64> {
        match self {
            Self::Identity => pos,
            Self::OverrideWithParser(function_pos) => Vector3::new(
                function_pos.x.unwrap_or(pos.x),
                function_pos.y.unwrap_or(pos.y),
                function_pos.z.unwrap_or(pos.z),
            ),
        }
    }
}

/// An order to choose entities that could be selected by an entity selector.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Order {
    Nearest,
    Furthest,
    Random,
    Arbitrary,
}

impl Order {
    fn sort_with_comparator_usage_function<T: EntityBase + ?Sized>(
        mut entities: Vec<Arc<T>>,
        f: impl Fn(&Arc<T>, &Arc<T>) -> std::cmp::Ordering,
    ) -> Vec<Arc<T>> {
        entities.sort_by(f);
        entities
    }

    fn distance_comparator<T: EntityBase + ?Sized>(
        origin: &Vector3<f64>,
        a: &Arc<T>,
        b: &Arc<T>,
    ) -> std::cmp::Ordering {
        a.get_entity()
            .pos
            .load()
            .squared_distance_to_vec(origin)
            .total_cmp(&b.get_entity().pos.load().squared_distance_to_vec(origin))
    }

    #[must_use]
    pub fn sort_and_limit<T: EntityBase + ?Sized>(
        &self,
        limit: usize,
        origin: Vector3<f64>,
        mut entities: Vec<Arc<T>>,
    ) -> Vec<Arc<T>> {
        match self {
            Self::Nearest => Self::sort_with_comparator_usage_function(entities, |a, b| {
                Self::distance_comparator(&origin, a, b)
            }),
            Self::Furthest => Self::sort_with_comparator_usage_function(entities, |a, b| {
                Self::distance_comparator(&origin, b, a)
            }),
            Self::Random => {
                let mut rng = rand::rng();
                entities.shuffle(&mut rng);
                entities
            }
            Self::Arbitrary => entities,
        }
        .into_iter()
        .take(limit)
        .collect()
    }
}

/// A predicate for an entity selector.
#[derive(Debug, Clone)]
pub enum EntitySelectorPredicate {
    /// A predicate to check whether an entity is alive.
    IsAlive,
    /// A predicate to check the game mode of a player. This check can also be inverted.
    GameMode(GameMode, bool),
    /// A predicate to check the experience level of an entity, if any.
    ExperienceLevel(IntBounds),
    /// A predicate to check the rotation coordinate of an entity.
    Rotation(FloatDegreeBounds, RotationType),
    /// A predicate to check whether an entity intersects a bounding box.
    BoundingBox(BoundingBox),
    /// A predicate to check whether an entity is within a specified range from some position.
    Distance(DoubleBounds, Vector3<f64>),
    /// A predicate to check the entity type. This check can also be inverted.
    EntityType(&'static EntityType, bool),
    /// A predicate to check whether the entity type is in a tag. This check can also be inverted.
    EntityTypeTag(String, bool),
    /// A predicate to check the entity's name (custom or profile name).
    Name(String, bool),
    /// A predicate to check the entity's scoreboard tags.
    Tag(String, bool),
    /// A predicate to check the entity's team.
    Team(String, bool),
    /// A predicate to check the entity's scores.
    Scores(HashMap<String, IntBounds>),
    /// A predicate to check the player's advancements.
    Advancements(Vec<(String, ExpectedProgress)>),
    /// A predicate to check the entity's raw NBT data.
    Nbt(NbtTag, bool),
    /// A predicate to check loot table conditions / predicates.
    Predicate(String, bool),

    /// Used to combine sub-predicates.
    AllOf(Vec<Self>),
}

#[derive(Debug, Clone)]
pub enum ExpectedProgress {
    Done(bool),
    /// Whether each of the criteria has to be met.
    Criteria(Vec<(String, bool)>),
}

#[derive(Debug, Clone, Copy)]
pub enum RotationType {
    Yaw,
    Pitch,
}

impl RotationType {
    /// Returns the rotation value corresponding to this rotation type
    /// of the provided entity.
    pub fn value_from_entity(self, entity: &dyn EntityBase) -> f32 {
        match self {
            Self::Yaw => entity.get_entity().yaw.load(),
            Self::Pitch => entity.get_entity().pitch.load(),
        }
    }
}

impl EntitySelectorPredicate {
    #[must_use]
    pub const fn new_all_of(predicates: Vec<Self>) -> Self {
        Self::AllOf(predicates)
    }

    #[allow(clippy::too_many_lines)]
    pub fn test(&self, entity: &dyn EntityBase) -> bool {
        match self {
            // Vanilla `LivingEntity.isAlive` also needs health above 0, so a mob that died but
            // was not removed yet (no entity tick in its chunk) is not selected.
            Self::IsAlive => entity.get_living_entity().map_or_else(
                || entity.get_entity().is_alive(),
                crate::entity::living::LivingEntity::is_alive,
            ),
            Self::GameMode(mode, invert) => entity
                .get_player()
                .is_some_and(|p| (p.gamemode.load() == *mode) ^ invert),
            Self::ExperienceLevel(bounds) => entity
                .get_player()
                .is_some_and(|p| bounds.matches(p.experience_level.load(Ordering::Relaxed))),
            Self::Rotation(bounds, f) => {
                let min = wrap_degrees(bounds.min().unwrap_or(0.0f32));
                let max = wrap_degrees(bounds.max().unwrap_or(359.0f32));
                let degrees = wrap_degrees(f.value_from_entity(entity));
                if min > max {
                    degrees >= min || degrees <= max
                } else {
                    degrees >= min && degrees <= max
                }
            }
            Self::BoundingBox(bounding_box) => entity
                .get_entity()
                .bounding_box
                .load()
                .intersects(bounding_box),
            Self::Distance(bounds, pos) => {
                bounds.matches_square(entity.get_entity().pos.load().squared_distance_to_vec(pos))
            }
            Self::EntityType(expected_type, invert) => {
                let actual_type = entity.get_entity().entity_type;
                (actual_type.id == expected_type.id) ^ invert
            }
            Self::EntityTypeTag(tag, invert) => {
                let entity = entity.get_entity();
                let server = entity.world.load().server.upgrade();
                // The tags of data packs replace the built-in ones.
                let in_pack_tag = server.and_then(|server| {
                    server.datapack_manager.tag_contains(
                        "entity_type",
                        tag,
                        entity.entity_type.resource_name,
                    )
                });
                in_pack_tag.unwrap_or_else(|| {
                    get_tag_ids(RegistryKey::EntityType, tag)
                        .is_some_and(|ids| ids.contains(&entity.entity_type.id))
                }) ^ invert
            }
            Self::Name(expected_name, invert) => {
                let is_expected = entity.get_player().map_or_else(
                    || entity.get_name().get_text() == *expected_name,
                    |player| player.gameprofile.name == *expected_name,
                );
                is_expected ^ invert
            }
            Self::Tag(expected_tag, invert) => {
                let tags = entity
                    .get_entity()
                    .scoreboard_tags
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let has_tag = if expected_tag.is_empty() {
                    tags.is_empty()
                } else {
                    tags.contains(expected_tag)
                };
                has_tag ^ invert
            }
            Self::Team(expected_team, invert) => {
                let holder = entity.get_scoreboard_name();
                let world = entity.get_entity().world.load();
                let scoreboard = world
                    .scoreboard
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let team = scoreboard.get_entity_team(&holder);
                (team.map_or("", |team| &team.name) == expected_team) ^ invert
            }
            Self::Scores(expected) => {
                let holder = entity.get_scoreboard_name();
                let world = entity.get_entity().world.load();
                let scoreboard = world
                    .scoreboard
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                expected.iter().all(|(objective, bounds)| {
                    scoreboard
                        .get_score_value(&holder, objective)
                        .is_some_and(|score| bounds.matches(score))
                })
            }
            Self::Advancements(expected) => {
                let Some(player) = entity.get_player() else {
                    return false;
                };
                let advancements = player
                    .advancements
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                expected.iter().all(|(id, expected)| {
                    let Some(advancement) = Advancement::from_minecraft_name(id) else {
                        return false;
                    };
                    let progress = advancements.progress.map.get(advancement);
                    match expected {
                        ExpectedProgress::Done(done) => {
                            progress.is_some_and(AdvancementProgress::is_done) == *done
                        }
                        ExpectedProgress::Criteria(criteria) => {
                            criteria.iter().all(|(criterion, met)| {
                                let is_known =
                                    || advancement.criteria.contains(&criterion.as_str());
                                progress
                                    .and_then(|progress| progress.criteria.get(criterion.as_str()))
                                    .map_or_else(
                                        || !*met && is_known(),
                                        |progress| progress.is_done() == *met,
                                    )
                            })
                        }
                    }
                })
            }
            Self::Nbt(expected_nbt, invert) => {
                let actual_nbt = entity_tag_to_compare(entity);
                compare_nbt(expected_nbt, &NbtTag::Compound(actual_nbt)) ^ invert
            }
            Self::Predicate(predicate_id, invert) => {
                let ent = entity.get_entity();
                let world_arc = ent.world.load();
                let params = crate::world::loot::LootContextParameters {
                    this_entity: Some(entity),
                    position: Some(ent.pos.load()),
                    world: Some(&world_arc),
                    ..Default::default()
                };
                crate::world::loot::find_predicate(&params, predicate_id).is_some_and(|predicate| {
                    crate::world::loot::evaluate_predicate_value(&predicate, &params) ^ *invert
                })
            }
            Self::AllOf(predicates) => predicates.iter().all(|predicate| predicate.test(entity)),
        }
    }
}

#[cfg(test)]
mod is_alive_predicate_tests {
    use super::EntitySelectorPredicate;
    use crate::entity::mob::Mob;
    use crate::entity::{
        Entity, ai::test_support::world, item::ItemEntity, passive::cow::CowEntity,
    };
    use pumpkin_data::item_stack::ItemStack;
    use pumpkin_data::{entity::EntityType, item::Item};
    use pumpkin_util::math::vector3::Vector3;

    /// Vanilla `LivingEntity.isAlive` is `!isRemoved() && getHealth() > 0`: a dead mob that was
    /// not removed yet (its chunk does not tick) is not matched by `@e`; non-living entities
    /// only check removal.
    #[tokio::test]
    async fn dead_unremoved_living_is_not_selected() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let cow = CowEntity::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::COW,
        ));
        let item = ItemEntity::new(
            Entity::new(
                world.clone(),
                Vector3::new(1.0, 64.0, 0.0),
                &EntityType::ITEM,
            ),
            ItemStack::new(1, &Item::STONE),
        );
        let pred = EntitySelectorPredicate::IsAlive;
        assert!(pred.test(cow.as_ref()));
        assert!(pred.test(&item));
        cow.get_mob_entity().living_entity.health.store(0.0);
        assert!(
            !cow.get_mob_entity()
                .living_entity
                .entity
                .removed
                .load(std::sync::atomic::Ordering::Relaxed)
        );
        assert!(!pred.test(cow.as_ref()));
        assert!(pred.test(&item));
        world.level.shutdown().await;
        Ok(())
    }
}
