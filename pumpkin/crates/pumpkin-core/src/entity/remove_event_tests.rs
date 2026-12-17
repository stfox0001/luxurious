//! Regression tests for `EntityRemoveEvent` at the removal sites R1-remove routed through the
//! event: the cause Paper passes at the equivalent vanilla call site, fired before the removal
//! (the entity can still be looked up) and, for block-attached entities, before the drops.

use std::sync::{Arc, Mutex, PoisonError};

use pumpkin_data::damage::DamageType;
use pumpkin_data::dimension::Dimension;
use pumpkin_data::entity::EntityType;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_util::Difficulty;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;

use crate::entity::item::ItemEntity;
use crate::entity::projectile::ProjectileHit;
use crate::entity::{Entity, EntityBase};
use crate::plugin::api::events::EventPriority;
use crate::plugin::api::events::entity::entity_remove::EntityRemoveEvent;
use crate::plugin::api::events::player::player_unleash_entity::PlayerUnleashEntityEvent;
use crate::plugin::{BoxFuture, EventRwHandler};
use crate::server::Server;
use crate::world::World;
use pumpkin_data::Block;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockFlags;

/// Like `/setblock ... strict`: no updates, no placement callbacks.
fn put(world: &Arc<World>, pos: BlockPos, block: &Block) {
    world.set_block_state(
        &pos,
        block.default_state.id,
        BlockFlags::NOTIFY_LISTENERS
            | BlockFlags::UPDATE_KNOWN_SHAPE
            | BlockFlags::SKIP_DROPS
            | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK
            | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK,
    );
}

async fn test_world() -> (tempfile::TempDir, Arc<Server>, Arc<World>) {
    let folder = tempfile::tempdir().expect("temp dir");
    let server = crate::entity::ai::test_support::server(&folder)
        .await
        .expect("server");
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let chunk = Vector2::new(0, 0);
    world.level.loaded_chunks.insert(
        chunk,
        pumpkin_world::chunk::ChunkData::empty_sync(chunk.x, chunk.y),
    );
    world
        .forced_chunks
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(chunk);
    (folder, server, world)
}

fn spawn(world: &Arc<World>, entity_type: &'static EntityType) -> Arc<dyn EntityBase> {
    let entity = crate::entity::r#type::from_type(
        entity_type,
        Vector3::new(4.5, 200.0, 4.5),
        world,
        uuid::Uuid::new_v4(),
    );
    assert!(world.spawn_entity(entity.clone()));
    entity
}

fn item_count(world: &World) -> usize {
    world
        .entities
        .load()
        .iter()
        .filter(|entity| entity.get_entity().entity_type == &EntityType::ITEM)
        .count()
}

/// What a listener saw: id, cause, whether the entity could be looked up and how many item
/// entities were in the world at that moment.
#[derive(Default)]
struct Recorder {
    seen: Mutex<Vec<(i32, String, bool, usize)>>,
}

impl EventRwHandler<EntityRemoveEvent> for Recorder {
    fn handle<'a>(
        &'a self,
        server: &'a Arc<Server>,
        event: &'a mut EntityRemoveEvent,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
            let found = world.get_entity_by_id(event.entity_id).is_some();
            let items = item_count(&world);
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((event.entity_id, event.cause.clone(), found, items));
        })
    }
}

impl Recorder {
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

    /// (id, cause, found) of every event since the last call.
    fn take(&self) -> Vec<(i32, String, bool)> {
        self.take_full()
            .into_iter()
            .map(|(id, cause, found, _)| (id, cause, found))
            .collect()
    }

    fn take_full(&self) -> Vec<(i32, String, bool, usize)> {
        std::mem::take(&mut *self.seen.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

fn id(entity: &Arc<dyn EntityBase>) -> i32 {
    entity.get_entity().entity_id
}

/// Paper `Mob.checkDespawn` (Mob.java:797): a monster in Peaceful is discarded with DESPAWN,
/// from the world's entity loop (world/mod.rs `discard_peaceful_mob`).
#[tokio::test(flavor = "multi_thread")]
async fn a_monster_in_peaceful_is_removed_with_despawn() {
    let (_folder, server, world) = test_world().await;
    let recorder = Recorder::register(&server);
    let zombie = spawn(&world, &EntityType::ZOMBIE);
    let pig = spawn(&world, &EntityType::PIG);
    world.set_difficulty(Difficulty::Peaceful);
    server.tick();
    assert_eq!(
        recorder.take(),
        vec![(id(&zombie), "DESPAWN".to_string(), true)]
    );
    assert!(world.get_entity_by_id(id(&zombie)).is_none());
    assert!(world.get_entity_by_id(id(&pig)).is_some());
    server.shutdown().await;
}

/// Paper `ShulkerBullet`: `checkDespawn` DESPAWN (193), `onHit` HIT (338), `hurtServer` DEATH (359).
#[tokio::test(flavor = "multi_thread")]
async fn shulker_bullets_are_removed_with_despawn_hit_and_death() {
    let (_folder, server, world) = test_world().await;
    let recorder = Recorder::register(&server);

    let hit = spawn(&world, &EntityType::SHULKER_BULLET);
    hit.on_hit(ProjectileHit::Block {
        pos: hit.get_entity().block_pos.load(),
        face: pumpkin_data::BlockDirection::Up,
        hit_pos: hit.get_entity().pos.load(),
        normal: Vector3::new(0.0, 1.0, 0.0),
        world_border: false,
    });
    assert_eq!(recorder.take(), vec![(id(&hit), "HIT".to_string(), true)]);

    let hurt = spawn(&world, &EntityType::SHULKER_BULLET);
    hurt.damage(hurt.as_ref(), 1.0, DamageType::GENERIC);
    assert_eq!(
        recorder.take(),
        vec![(id(&hurt), "DEATH".to_string(), true)]
    );

    let peaceful = spawn(&world, &EntityType::SHULKER_BULLET);
    world.set_difficulty(Difficulty::Peaceful);
    peaceful.tick(peaceful.as_ref(), &server);
    assert_eq!(
        recorder.take(),
        vec![(id(&peaceful), "DESPAWN".to_string(), true)]
    );
    assert!(world.get_entity_by_id(id(&peaceful)).is_none());
    server.shutdown().await;
}

/// Paper LeashFenceKnotEntity.notifyLeasheeRemoved DROP (120); hurt -> kill DEATH
/// (Entity.java:731).
#[tokio::test(flavor = "multi_thread")]
async fn leash_knots_are_removed_with_drop_and_death() {
    let (_folder, server, world) = test_world().await;
    let recorder = Recorder::register(&server);

    let unused = spawn(&world, &EntityType::LEASH_KNOT);
    unused.notify_leashee_removed();
    assert_eq!(
        recorder.take(),
        vec![(id(&unused), "DROP".to_string(), true)]
    );
    assert!(world.get_entity_by_id(id(&unused)).is_none());

    let hit = spawn(&world, &EntityType::LEASH_KNOT);
    hit.damage(hit.as_ref(), 1.0, DamageType::GENERIC);
    assert_eq!(recorder.take(), vec![(id(&hit), "DEATH".to_string(), true)]);
    server.shutdown().await;
}

/// Paper BlockAttachedEntity.move: `kill` (DEATH) before `dropItem`, so listeners see the frame
/// before its item is dropped.
#[tokio::test(flavor = "multi_thread")]
async fn a_pushed_item_frame_is_removed_with_death_before_its_drop() {
    let (_folder, server, world) = test_world().await;
    let recorder = Recorder::register(&server);
    let frame = spawn(&world, &EntityType::ITEM_FRAME);
    assert_eq!(item_count(&world), 0);
    frame.move_entity(frame.as_ref(), Vector3::new(0.5, 0.0, 0.0));
    assert_eq!(
        recorder.take_full(),
        vec![(id(&frame), "DEATH".to_string(), true, 0)]
    );
    assert!(world.get_entity_by_id(id(&frame)).is_none());
    assert_eq!(
        item_count(&world),
        1,
        "the frame item comes after the event"
    );
    server.shutdown().await;
}

/// Paper EndCrystal.hurtServer: EXPLODE (133) for a normal hit, DEATH (136) for explosion
/// damage.
#[tokio::test(flavor = "multi_thread")]
async fn end_crystals_are_removed_with_explode_or_death() {
    let (_folder, server, world) = test_world().await;
    let recorder = Recorder::register(&server);

    let hit = spawn(&world, &EntityType::END_CRYSTAL);
    hit.damage(hit.as_ref(), 1.0, DamageType::GENERIC);
    assert_eq!(
        recorder.take(),
        vec![(id(&hit), "EXPLODE".to_string(), true)]
    );

    let blown = spawn(&world, &EntityType::END_CRYSTAL);
    blown.damage(blown.as_ref(), 1.0, DamageType::EXPLOSION);
    assert_eq!(
        recorder.take(),
        vec![(id(&blown), "DEATH".to_string(), true)]
    );
    server.shutdown().await;
}

/// Paper `AbstractWindCharge.tick` (144): above the build limit + 30 it explodes and is discarded
/// with `OUT_OF_WORLD`.
#[tokio::test(flavor = "multi_thread")]
async fn a_wind_charge_above_the_world_is_removed_with_out_of_world() {
    let (_folder, server, world) = test_world().await;
    let recorder = Recorder::register(&server);
    let charge = spawn(&world, &EntityType::WIND_CHARGE);
    charge
        .get_entity()
        .set_pos(Vector3::new(4.5, f64::from(world.get_top_y() + 40), 4.5));
    charge.tick(charge.as_ref(), &server);
    assert_eq!(
        recorder.take(),
        vec![(id(&charge), "OUT_OF_WORLD".to_string(), true)]
    );
    server.shutdown().await;
}

/// Paper LlamaSpit.tick (57): spit in water is discarded with DESPAWN.
#[tokio::test(flavor = "multi_thread")]
async fn llama_spit_in_water_is_removed_with_despawn() {
    let (_folder, server, world) = test_world().await;
    let recorder = Recorder::register(&server);
    let spit = spawn(&world, &EntityType::LLAMA_SPIT);
    // In free air nothing happens.
    spit.tick(spit.as_ref(), &server);
    assert_eq!(recorder.take(), vec![]);
    put(&world, BlockPos::new(4, 200, 4), &Block::WATER);
    spit.get_entity().set_pos(Vector3::new(4.5, 200.2, 4.5));
    spit.get_entity()
        .velocity
        .store(Vector3::new(0.0, 0.0, 0.0));
    spit.tick(spit.as_ref(), &server);
    assert_eq!(
        recorder.take(),
        vec![(id(&spit), "DESPAWN".to_string(), true)]
    );

    // touchesNoAir (LlamaSpit.java:55): a box with no air block in it is DESPAWN too.
    put(&world, BlockPos::new(8, 200, 8), &Block::STONE);
    let buried = spawn(&world, &EntityType::LLAMA_SPIT);
    buried.get_entity().set_pos(Vector3::new(8.5, 200.2, 8.5));
    buried
        .get_entity()
        .velocity
        .store(Vector3::new(0.0, 0.0, 0.0));
    buried.tick(buried.as_ref(), &server);
    assert_eq!(
        recorder.take(),
        vec![(id(&buried), "DESPAWN".to_string(), true)]
    );
    server.shutdown().await;
}

/// Paper LlamaSpit.onHitEntity (69-79) does not discard the spit, only onHitBlock does, with
/// HIT (86).
#[tokio::test(flavor = "multi_thread")]
async fn llama_spit_is_removed_with_hit_only_on_a_block() {
    let (_folder, server, world) = test_world().await;
    let recorder = Recorder::register(&server);
    let pig = spawn(&world, &EntityType::PIG);
    pig.get_entity().set_pos(Vector3::new(4.5, 200.0, 4.5));
    let spit = spawn(&world, &EntityType::LLAMA_SPIT);
    spit.get_entity().set_pos(Vector3::new(4.5, 201.5, 4.5));
    spit.get_entity()
        .velocity
        .store(Vector3::new(0.0, -1.0, 0.0));
    spit.tick(spit.as_ref(), &server);
    assert_eq!(recorder.take(), vec![], "an entity hit removes nothing");
    assert!(!spit.get_entity().is_removed());
    assert!(world.get_entity_by_id(id(&spit)).is_some());

    put(&world, BlockPos::new(10, 200, 10), &Block::STONE);
    let on_block = spawn(&world, &EntityType::LLAMA_SPIT);
    on_block
        .get_entity()
        .set_pos(Vector3::new(10.5, 201.5, 10.5));
    on_block
        .get_entity()
        .velocity
        .store(Vector3::new(0.0, -1.0, 0.0));
    on_block.tick(on_block.as_ref(), &server);
    assert_eq!(
        recorder.take(),
        vec![(id(&on_block), "HIT".to_string(), true)]
    );
    server.shutdown().await;
}

/// Cancels `PlayerUnleashEntityEvent` for one entity id.
struct KeepLeash(i32);

impl EventRwHandler<PlayerUnleashEntityEvent> for KeepLeash {
    fn handle<'a>(
        &'a self,
        _server: &'a Arc<Server>,
        event: &'a mut PlayerUnleashEntityEvent,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if event.entity_id == self.0 {
                event.cancelled = true;
            }
        })
    }
}

/// Paper Entity.dropAllLeashConnections (3185-3202) never removes the knot itself; the knot goes
/// with DROP only when its last leash goes (LeashFenceKnotEntity.notifyLeasheeRemoved, 118-121).
#[tokio::test(flavor = "multi_thread")]
async fn a_sheared_knot_stays_while_a_leash_is_left_on_it() {
    let (_folder, server, world) = test_world().await;
    let recorder = Recorder::register(&server);
    let knot = spawn(&world, &EntityType::LEASH_KNOT);
    let kept = spawn(&world, &EntityType::PIG);
    let freed = spawn(&world, &EntityType::PIG);
    assert!(kept.get_entity().attach_leash(&knot));
    assert!(freed.get_entity().attach_leash(&knot));
    server
        .plugin_manager
        .register_blocking::<PlayerUnleashEntityEvent, _>(
            Arc::new(KeepLeash(id(&kept))),
            EventPriority::Normal,
            None,
        );
    let (player, _peer) =
        crate::entity::ai::test_support::java_sound_recipient(&server, &world, "Shears")
            .expect("player");

    assert!(
        knot.get_entity()
            .drop_all_leash_connections(&player, pumpkin_util::Hand::Right)
    );
    assert_eq!(recorder.take(), vec![], "one leash is left on the knot");
    assert!(!knot.get_entity().is_removed());
    assert!(!freed.get_entity().is_leashed());
    assert!(kept.get_entity().is_leashed());

    // The last leash going through a real unleash removes the knot with DROP.
    assert!(kept.get_entity().remove_leash());
    assert_eq!(recorder.take(), vec![(id(&knot), "DROP".to_string(), true)]);
    assert!(world.get_entity_by_id(id(&knot)).is_none());
    server.shutdown().await;
}

/// Paper BlockAttachedEntity.tick (78): a frame whose wall is gone is discarded with DROP before
/// its item drops.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_frame_without_a_wall_is_removed_with_drop_before_its_drop() {
    let (_folder, server, world) = test_world().await;
    let recorder = Recorder::register(&server);
    let frame = spawn(&world, &EntityType::ITEM_FRAME);
    for _ in 0..=100 {
        if frame.get_entity().is_removed() {
            break;
        }
        frame.tick(frame.as_ref(), &server);
    }
    assert_eq!(
        recorder.take_full(),
        vec![(id(&frame), "DROP".to_string(), true, 0)]
    );
    assert_eq!(item_count(&world), 1);
    server.shutdown().await;
}

/// Paper Panda.pickUpItem (548): the eaten item is discarded with PICKUP.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_a_panda_picks_up_is_removed_with_pickup() {
    let (_folder, server, world) = test_world().await;
    let recorder = Recorder::register(&server);
    let panda = spawn(&world, &EntityType::PANDA);
    let item = Arc::new(ItemEntity::new(
        Entity::new(
            world.clone(),
            Vector3::new(4.5, 200.0, 4.5),
            &EntityType::ITEM,
        ),
        ItemStack::new(1, &Item::BAMBOO),
    ));
    assert!(world.spawn_entity(item.clone()));
    item.set_pickup_delay(0);
    panda.get_mob().expect("mob").pick_up_item(&item);
    assert_eq!(
        recorder.take(),
        vec![(item.get_entity().entity_id, "PICKUP".to_string(), true)]
    );
    server.shutdown().await;
}
