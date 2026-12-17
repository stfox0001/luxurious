//! Regression tests for `PlayerNameEntityEvent`, `EntityEnterBlockEvent` and `EntityRemoveEvent`
//! (fix-events G3): fire sites, values and write-back as in Paper.

use std::sync::{Arc, Mutex, PoisonError};

use pumpkin_data::data_component_impl::CustomNameImpl;
use pumpkin_data::dimension::Dimension;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::text::TextComponent;

use crate::block::entities::beehive::BeehiveBlockEntity;
use crate::entity::item::ItemEntity;
use crate::entity::passive::bee::BeeEntity;
use crate::entity::{Entity, EntityBase, EntityRemoveCause};
use crate::item::ItemBehaviour;
use crate::item::items::name_tag::NameTagItem;
use crate::plugin::api::events::EventPriority;
use crate::plugin::api::events::entity::entity_enter_block::EntityEnterBlockEvent;
use crate::plugin::api::events::entity::entity_remove::EntityRemoveEvent;
use crate::plugin::api::events::player::player_name_entity::PlayerNameEntityEvent;
use crate::plugin::{BoxFuture, EventRwHandler};
use crate::server::Server;
use crate::world::World;

async fn test_world() -> (tempfile::TempDir, Arc<Server>, Arc<World>) {
    let folder = tempfile::tempdir().expect("temp dir");
    let server = crate::entity::ai::test_support::server(&folder)
        .await
        .expect("server");
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    world.level.loaded_chunks.insert(
        pumpkin_util::math::vector2::Vector2::new(0, 0),
        pumpkin_world::chunk::ChunkData::empty_sync(0, 0),
    );
    (folder, server, world)
}

fn spawn(world: &Arc<World>, entity_type: &'static EntityType) -> Arc<dyn EntityBase> {
    let entity = crate::entity::r#type::from_type(
        entity_type,
        Vector3::new(4.5, 64.0, 4.5),
        world,
        uuid::Uuid::new_v4(),
    );
    assert!(world.spawn_entity(entity.clone()));
    entity
}

/// What a `EntityRemoveEvent` listener saw: the cause and whether the entity could be found.
#[derive(Default)]
struct RemoveRecorder {
    seen: Mutex<Vec<(i32, String, bool)>>,
}

impl EventRwHandler<EntityRemoveEvent> for RemoveRecorder {
    fn handle<'a>(
        &'a self,
        server: &'a Arc<Server>,
        event: &'a mut EntityRemoveEvent,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let found = server.worlds.load().iter().any(|world| {
                world.get_entity_by_id(event.entity_id).is_some()
                    || world
                        .get_unplaced_entity(|entity| entity.entity_id == event.entity_id)
                        .is_some()
            });
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((event.entity_id, event.cause.clone(), found));
        })
    }
}

impl RemoveRecorder {
    fn register(server: &Arc<Server>) -> Arc<Self> {
        let recorder = Arc::new(Self::default());
        server
            .plugin_manager
            .register_blocking::<EntityRemoveEvent, _>(
                recorder.clone(),
                EventPriority::Normal,
                None,
            );
        recorder
    }

    fn take(&self) -> Vec<(i32, String, bool)> {
        std::mem::take(&mut *self.seen.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Paper `Entity.setRemoved` fires `EntityRemoveEvent(cause)` before the removal; never for
/// players; `discard()` without a cause fires nothing.
#[tokio::test(flavor = "multi_thread")]
async fn remove_event_comes_before_the_removal_with_its_cause() {
    let (_folder, server, world) = test_world().await;
    let recorder = RemoveRecorder::register(&server);
    let pig = spawn(&world, &EntityType::PIG);
    let id = pig.get_entity().entity_id;

    pig.get_entity()
        .remove_with_cause(EntityRemoveCause::Despawn);
    assert_eq!(recorder.take(), vec![(id, "DESPAWN".to_string(), true)]);
    assert!(world.get_entity_by_id(id).is_none());
    // Already gone: nothing more to tell plugins.
    pig.get_entity().remove_with_cause(EntityRemoveCause::Death);
    assert!(recorder.take().is_empty());

    let cow = spawn(&world, &EntityType::COW);
    cow.get_entity().remove();
    assert!(recorder.take().is_empty(), "no cause, no event");

    let (player, _peer) =
        crate::entity::ai::test_support::java_sound_recipient(&server, &world, "RemoveTest")
            .expect("player");
    player
        .get_entity()
        .fire_remove_event(EntityRemoveCause::Plugin);
    assert!(recorder.take().is_empty(), "never for players");
    server.shutdown().await;
}

/// Paper `ItemEntity.tick`: an item at the end of its life is despawned with `Cause.DESPAWN`.
#[tokio::test(flavor = "multi_thread")]
async fn a_despawning_item_is_removed_with_despawn() {
    let (_folder, server, world) = test_world().await;
    let recorder = RemoveRecorder::register(&server);
    let item = Arc::new(ItemEntity::new(
        Entity::new(
            world.clone(),
            Vector3::new(4.5, 64.0, 4.5),
            &EntityType::ITEM,
        ),
        ItemStack::new(1, &Item::STONE),
    ));
    assert!(world.spawn_entity(item.clone()));
    item.make_fake();
    item.tick(item.as_ref(), &server);
    let id = item.get_entity().entity_id;
    assert_eq!(recorder.take(), vec![(id, "DESPAWN".to_string(), true)]);
    assert!(world.get_entity_by_id(id).is_none());
    server.shutdown().await;
}

/// Paper (moonrise) unloads entities with `setRemoved(UNLOADED_TO_CHUNK, Cause.UNLOAD)`; the
/// listeners can still look the entity up.
#[tokio::test(flavor = "multi_thread")]
async fn unloaded_entities_are_removed_with_unload() {
    let (_folder, server, world) = test_world().await;
    let recorder = RemoveRecorder::register(&server);
    let pig = spawn(&world, &EntityType::PIG);
    let id = pig.get_entity().entity_id;
    world
        .remove_entities_in_chunks([pumpkin_util::math::vector2::Vector2::new(0, 0)])
        .await;
    assert_eq!(recorder.take(), vec![(id, "UNLOAD".to_string(), true)]);
    assert!(world.get_entity_by_id(id).is_none());
    server.shutdown().await;
}

#[derive(Default)]
struct EnterRecorder {
    seen: Mutex<Vec<(i32, BlockPos)>>,
    cancel: bool,
}

impl EventRwHandler<EntityEnterBlockEvent> for EnterRecorder {
    fn handle<'a>(
        &'a self,
        _server: &'a Arc<Server>,
        event: &'a mut EntityEnterBlockEvent,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((event.entity_id, event.block_pos));
            event.cancelled = self.cancel;
        })
    }
}

async fn bee_enters_hive(cancel: bool) {
    let (_folder, server, world) = test_world().await;
    let enter = Arc::new(EnterRecorder {
        cancel,
        ..Default::default()
    });
    server
        .plugin_manager
        .register_blocking::<EntityEnterBlockEvent, _>(enter.clone(), EventPriority::Normal, None);
    let removed = RemoveRecorder::register(&server);
    let pos = BlockPos::new(8, 64, 8);
    let hive = BeehiveBlockEntity::new(pos);
    let bee = BeeEntity::new(Entity::new(
        world.clone(),
        pos.up().to_centered_f64(),
        &EntityType::BEE,
    ));
    world.spawn_entity_for(bee.clone(), crate::world::CreatureSpawnReason::Beehive);
    let id = bee.get_entity().entity_id;
    hive.add_occupant(&world, &bee);

    assert_eq!(
        *enter.seen.lock().unwrap_or_else(PoisonError::into_inner),
        vec![(id, pos)]
    );
    if cancel {
        // Paper: `bee.setStayOutOfHiveCountdown(400)`, the bee stays out.
        assert!(world.get_entity_by_id(id).is_some());
        assert!(hive.is_empty());
        assert_eq!(
            bee.cannot_enter_hive_ticks
                .load(std::sync::atomic::Ordering::Relaxed),
            400
        );
        assert!(removed.take().is_empty());
    } else {
        assert!(world.get_entity_by_id(id).is_none());
        assert!(!hive.is_empty());
        assert_eq!(removed.take(), vec![(id, "ENTER_BLOCK".to_string(), true)]);
    }
    server.shutdown().await;
}

/// Paper `BeehiveBlockEntity.addOccupant`: `EntityEnterBlockEvent(bee, hive)`, then the bee is
/// stored and discarded with `Cause.ENTER_BLOCK`.
#[tokio::test(flavor = "multi_thread")]
async fn a_bee_entering_a_hive_fires_enter_block_then_remove() {
    bee_enters_hive(false).await;
}

/// Cancelled, the bee does not enter and stays out for 400 ticks.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_enter_block_keeps_the_bee_out() {
    bee_enters_hive(true).await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NameAnswer {
    Nothing,
    Cancel,
    Redirect,
}

struct NameRecorder {
    seen: Mutex<Vec<(i32, Option<String>, bool)>>,
    answer: Mutex<NameAnswer>,
    redirect_to: i32,
}

impl EventRwHandler<PlayerNameEntityEvent> for NameRecorder {
    fn handle<'a>(
        &'a self,
        _server: &'a Arc<Server>,
        event: &'a mut PlayerNameEntityEvent,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((
                    event.entity_id,
                    event.name.as_ref().map(|name| name.clone().get_text()),
                    event.persistent,
                ));
            let answer = *self.answer.lock().unwrap_or_else(PoisonError::into_inner);
            match answer {
                NameAnswer::Nothing => {}
                NameAnswer::Cancel => event.cancelled = true,
                NameAnswer::Redirect => {
                    event.entity_id = self.redirect_to;
                    event.name = None;
                    event.persistent = false;
                }
            }
        })
    }
}

fn name_tag() -> ItemStack {
    let mut stack = ItemStack::new(1, &Item::NAME_TAG);
    stack.set_data_component(CustomNameImpl {
        name: TextComponent::text("Dinner"),
    });
    stack
}

fn persistent(entity: &Arc<dyn EntityBase>) -> bool {
    entity.get_mob().is_some_and(|mob| {
        mob.get_mob_entity()
            .persistence_required
            .load(std::sync::atomic::Ordering::Relaxed)
    })
}

/// Paper `NameTagItem.interactLivingEntity`: `PlayerNameEntityEvent(player, target, name,
/// persistent = true)`; cancelled it is `PASS` (nothing named, the tag is kept), otherwise
/// `getEntity()` is named with `getName()` and made persistent if `isPersistent()`.
#[tokio::test(flavor = "multi_thread")]
async fn name_tag_fires_player_name_entity_and_applies_what_listeners_left() {
    let (_folder, server, world) = test_world().await;
    let (player, _peer) =
        crate::entity::ai::test_support::java_sound_recipient(&server, &world, "NameTest")
            .expect("player");
    let pig = spawn(&world, &EntityType::PIG);
    let other = spawn(&world, &EntityType::PIG);
    other
        .get_entity()
        .set_custom_name(TextComponent::text("Old"));
    let pig_id = pig.get_entity().entity_id;
    let other_id = other.get_entity().entity_id;

    let recorder = Arc::new(NameRecorder {
        seen: Mutex::new(Vec::new()),
        answer: Mutex::new(NameAnswer::Nothing),
        redirect_to: other_id,
    });
    server
        .plugin_manager
        .register_blocking::<PlayerNameEntityEvent, _>(
            recorder.clone(),
            EventPriority::Normal,
            None,
        );
    for answer in [
        NameAnswer::Cancel,
        NameAnswer::Redirect,
        NameAnswer::Nothing,
    ] {
        *recorder
            .answer
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = answer;
        let mut stack = name_tag();
        let used = NameTagItem.use_on_entity(&mut stack, &player, pig.clone());
        assert_eq!(
            std::mem::take(&mut *recorder.seen.lock().unwrap_or_else(PoisonError::into_inner)),
            vec![(pig_id, Some("Dinner".to_string()), true)]
        );
        match answer {
            NameAnswer::Cancel => {
                assert!(!used, "a cancelled event is PASS");
                assert_eq!(stack.item_count, 1);
                assert!((**pig.get_entity().custom_name.load()).is_none());
                assert!(!persistent(&pig));
            }
            NameAnswer::Redirect => {
                assert!(used);
                assert_eq!(stack.item_count, 0);
                assert!((**pig.get_entity().custom_name.load()).is_none());
                assert!((**other.get_entity().custom_name.load()).is_none());
                assert!(!persistent(&other));
            }
            NameAnswer::Nothing => {
                assert!(used);
                assert_eq!(stack.item_count, 0);
                assert_eq!(
                    (**pig.get_entity().custom_name.load())
                        .clone()
                        .map(TextComponent::get_text),
                    Some("Dinner".to_string())
                );
                assert!(persistent(&pig));
            }
        }
    }
    server.shutdown().await;
}
