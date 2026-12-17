//! Paper's villager plugin events (fix-events branch): `VillagerAcquireTradeEvent`,
//! `VillagerReplenishTradeEvent` and `VillagerCareerChangeEvent`.

use std::borrow::Cow;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use pumpkin_data::environment_attribute::Activity;
use pumpkin_data::{Block, dimension::Dimension, entity::EntityType, item::Item};
use pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer;
use pumpkin_protocol::java::client::play::MerchantOffer;
use pumpkin_util::math::{position::BlockPos, vector2::Vector2, vector3::Vector3};
use pumpkin_world::{chunk::ChunkData, world::BlockFlags};

use super::{VillagerData, VillagerEntity, VillagerProfession, VillagerType};
use crate::entity::ai::brain::behavior::job_site::{
    assign_profession_from_job_site, create_reset_profession,
};
use crate::entity::ai::brain::memory::{GlobalPos, types};
use crate::entity::ai::brain::{Brain, activity::ActivityData};
use crate::entity::ai::test_support::server;
use crate::entity::{Entity, EntityBase, mob::Mob};
use crate::plugin::api::events::EventPriority;
use crate::plugin::api::events::entity::{
    villager_acquire_trade::VillagerAcquireTradeEvent,
    villager_career_change::VillagerCareerChangeEvent,
    villager_replenish_trade::VillagerReplenishTradeEvent,
};
use crate::plugin::{BoxFuture, EventRwHandler, Payload};
use crate::server::Server;
use crate::world::World;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Listener<F>(F);

impl<E: Payload, F: Fn(&mut E) + Send + Sync> EventRwHandler<E> for Listener<F> {
    fn handle<'a>(&'a self, _server: &'a Arc<Server>, event: &'a mut E) -> BoxFuture<'a, ()> {
        Box::pin(async move { (self.0)(event) })
    }
}

fn listen<E: Payload + 'static>(
    server: &Server,
    listener: impl Fn(&mut E) + Send + Sync + 'static,
) {
    server.plugin_manager.register_blocking::<E, _>(
        Arc::new(Listener(listener)),
        EventPriority::Normal,
        None,
    );
}

fn villager(world: &Arc<World>, profession: VillagerProfession) -> Arc<VillagerEntity> {
    world
        .level
        .loaded_chunks
        .insert(Vector2::new(0, 0), ChunkData::empty_sync(0, 0));
    for x in 2..=13 {
        for z in 2..=13 {
            world.set_block_state(
                &BlockPos::new(x, 63, z),
                Block::STONE.default_state.id,
                BlockFlags::empty(),
            );
        }
    }
    let pos = Vector3::new(7.5, 64.0, 8.5);
    let villager = VillagerEntity::new(Entity::new(world.clone(), pos, &EntityType::VILLAGER));
    villager
        .get_entity()
        .on_ground
        .store(true, std::sync::atomic::Ordering::Relaxed);
    world.add_entity_silent(villager.clone());
    villager.set_villager_data(VillagerData::new(VillagerType::Plains, profession, 1));
    villager
}

fn profession(villager: &VillagerEntity) -> VillagerProfession {
    lock(&villager.villager_data).profession_enum()
}

/// Whether the brain can be taken from another thread, i.e. the event runs outside its lock.
fn brain_is_free(body: &Arc<VillagerEntity>) -> bool {
    let (send, receive) = mpsc::channel();
    let body = body.clone();
    std::thread::spawn(move || {
        body.get_mob_entity().with_brain(body.as_ref(), |_| ());
        let _ = send.send(());
    });
    receive.recv_timeout(Duration::from_secs(3)).is_ok()
}

fn offer(item: &'static Item, uses: i32) -> MerchantOffer {
    use pumpkin_data::item_stack::ItemStack;
    MerchantOffer {
        base_cost_a: ItemStackSerializer(Cow::Owned(ItemStack::new(20, item))),
        output: ItemStackSerializer(Cow::Owned(ItemStack::new(1, &Item::EMERALD))),
        cost_b: None,
        reward_exp: true,
        uses,
        max_uses: 16,
        xp: 2,
        special_price: 0,
        price_multiplier: 0.05,
        demand: 0,
    }
}

/// Paper `AbstractVillager.tryAcquireTrade`: one event per new offer with its recipe; a
/// cancelled one is not added, a changed recipe is added as it was left.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acquire_trade_events_decide_and_change_the_added_offers() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let body = villager(&world, VillagerProfession::Farmer);
    let seen = Arc::new(Mutex::new(Vec::new()));
    listen(&server, {
        let seen = seen.clone();
        let id = body.get_entity().entity_id;
        move |event: &mut VillagerAcquireTradeEvent| {
            let mut seen = lock(&seen);
            assert_eq!(event.entity_id, id);
            assert_eq!(event.recipe.uses, 0);
            assert!(event.recipe.experience_reward);
            assert!(!event.recipe.ingredients.is_empty());
            seen.push(event.recipe_index);
            if seen.len() == 1 {
                event.cancelled = true;
            } else {
                event.recipe.max_uses = 99;
                event.recipe.demand = 3;
                event.recipe.result = pumpkin_data::item_stack::ItemStack::new(2, &Item::DIAMOND);
                event.recipe.ingredients = vec![
                    pumpkin_data::item_stack::ItemStack::new(5, &Item::DIRT),
                    pumpkin_data::item_stack::ItemStack::new(1, &Item::STICK),
                ];
            }
        }
    });

    body.generate_trades(VillagerProfession::Farmer, 1);

    // Farmer novice: two offers, the first cancelled, so the second also gets index 0.
    assert_eq!(*lock(&seen), [0, 0]);
    let offers = lock(&body.offers).clone();
    assert_eq!(offers.len(), 1);
    assert_eq!(offers[0].max_uses, 99);
    assert_eq!(offers[0].demand, 3);
    assert_eq!(offers[0].output.0.item.id, Item::DIAMOND.id);
    assert_eq!(offers[0].output.0.item_count, 2);
    assert_eq!(offers[0].base_cost_a.0.item.id, Item::DIRT.id);
    assert_eq!(
        offers[0].cost_b.as_ref().map(|b| b.0.item.id),
        Some(Item::STICK.id)
    );

    server.shutdown().await;
    Ok(())
}

/// Paper `AbstractVillager.getOffers()`: trades are made once while the offers are null. A
/// plugin that cancels every `VillagerAcquireTradeEvent` leaves an empty, non-null list, so later
/// interactions or restock checks fire no new events; a profession change makes them null again
/// (`Villager.setVillagerData`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trades_are_made_once_even_when_every_acquire_event_is_cancelled() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let body = villager(&world, VillagerProfession::Farmer);
    let count = Arc::new(Mutex::new(0));
    listen(&server, {
        let count = count.clone();
        move |event: &mut VillagerAcquireTradeEvent| {
            *lock(&count) += 1;
            event.cancelled = true;
        }
    });

    body.ensure_offers();
    // Farmer novice: two offers.
    assert_eq!(*lock(&count), 2);
    assert!(lock(&body.offers).is_empty());
    body.ensure_offers();
    body.restock(100);
    assert_eq!(*lock(&count), 2, "no second generation for an empty list");

    body.set_villager_data(VillagerData::new(
        VillagerType::Plains,
        VillagerProfession::Librarian,
        1,
    ));
    body.ensure_offers();
    assert_eq!(
        *lock(&count),
        4,
        "a new profession makes the offers null again"
    );

    server.shutdown().await;
    Ok(())
}

/// A recipe without ingredients is not added (`if (ingredients.isEmpty()) return`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_acquired_recipe_without_ingredients_is_not_added() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let body = villager(&world, VillagerProfession::Farmer);
    listen(&server, |event: &mut VillagerAcquireTradeEvent| {
        event.recipe.ingredients.clear();
    });
    body.generate_trades(VillagerProfession::Farmer, 1);
    assert!(lock(&body.offers).is_empty());
    server.shutdown().await;
    Ok(())
}

/// Paper `Villager.restock`: one event per offer; what the listeners set on the recipe is the
/// offer's, its items are not, and a cancelled event keeps the uses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replenish_trade_events_keep_values_and_cancel_the_reset() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let body = villager(&world, VillagerProfession::Farmer);
    *lock(&body.offers) = vec![offer(&Item::WHEAT, 5), offer(&Item::CARROT, 9)];
    let seen = Arc::new(Mutex::new(Vec::new()));
    listen(&server, {
        let seen = seen.clone();
        move |event: &mut VillagerReplenishTradeEvent| {
            let mut seen = lock(&seen);
            seen.push((
                event.restock_quantity,
                event.recipe.ingredients[0].item.id,
                event.recipe.uses,
            ));
            if seen.len() == 1 {
                event.cancelled = true;
                event.recipe.max_uses = 7;
            } else {
                event.recipe.special_price = -4;
                event.recipe.result = pumpkin_data::item_stack::ItemStack::new(1, &Item::DIAMOND);
            }
        }
    });

    body.restock(100);

    // update_demand ran first: demand = uses - (max - uses).
    assert_eq!(
        *lock(&seen),
        [(5, Item::WHEAT.id, 5), (9, Item::CARROT.id, 9)]
    );
    let offers = lock(&body.offers).clone();
    assert_eq!((offers[0].uses, offers[0].max_uses), (5, 7));
    assert_eq!(offers[0].demand, 5 - (16 - 5));
    assert_eq!((offers[1].uses, offers[1].special_price), (0, -4));
    assert_eq!(offers[1].output.0.item.id, Item::EMERALD.id);

    server.shutdown().await;
    Ok(())
}

fn brain_with(behavior: Box<dyn crate::entity::ai::brain::behavior::BehaviorControl>) -> Brain {
    let mut brain = Brain::default();
    brain.add_activity(ActivityData::with_priority_start(
        Activity::Core,
        0,
        vec![behavior],
    ));
    brain
}

/// Paper `ResetProfession`: `VillagerCareerChangeEvent(NONE, LOSING_JOB)` outside the brain
/// lock; cancelled, the job stays, otherwise the profession the listeners left is taken.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn losing_the_job_fires_career_change_with_cancel_and_profession() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let body = villager(&world, VillagerProfession::Mason);
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let seen = Arc::new(Mutex::new(Vec::new()));
    listen(&server, {
        let (seen, cancel, body) = (seen.clone(), cancel.clone(), body.clone());
        move |event: &mut VillagerCareerChangeEvent| {
            lock(&seen).push((
                event.profession.clone(),
                event.reason.clone(),
                brain_is_free(&body),
            ));
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                event.cancelled = true;
            } else {
                event.profession = "minecraft:fisherman".into();
            }
        }
    });

    for _ in 0..2 {
        let mut brain = brain_with(Box::new(create_reset_profession()));
        brain.register_memory(types::JOB_SITE.id());
        body.get_mob_entity().set_brain(brain);
        body.get_mob_entity().tick_brain(body.as_ref());
        if cancel.swap(false, std::sync::atomic::Ordering::Relaxed) {
            assert_eq!(profession(&body), VillagerProfession::Mason);
        }
    }
    assert_eq!(profession(&body), VillagerProfession::Fisherman);
    assert_eq!(
        *lock(&seen),
        vec![("minecraft:none".to_string(), "LOSING_JOB".to_string(), true); 2]
    );

    server.shutdown().await;
    Ok(())
}

/// Paper `AssignProfessionFromJobSite`: `VillagerCareerChangeEvent(<job site profession>,
/// EMPLOYED)`; cancelled, the villager stays jobless, otherwise it takes the event's profession.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn employment_fires_career_change_with_cancel_and_profession() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let body = villager(&world, VillagerProfession::None);
    let pos = BlockPos::new(8, 64, 8);
    let site = GlobalPos::new(&Dimension::OVERWORLD, pos);
    world.set_block_state(&pos, Block::COMPOSTER.default_state.id, BlockFlags::empty());
    lock(&world.portal_poi).add(pos, "minecraft:farmer");
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let seen = Arc::new(Mutex::new(Vec::new()));
    listen(&server, {
        let (seen, cancel, body) = (seen.clone(), cancel.clone(), body.clone());
        move |event: &mut VillagerCareerChangeEvent| {
            lock(&seen).push((
                event.profession.clone(),
                event.reason.clone(),
                brain_is_free(&body),
            ));
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                event.cancelled = true;
            } else {
                event.profession = "minecraft:librarian".into();
            }
        }
    });

    for _ in 0..2 {
        let mut brain = brain_with(Box::new(assign_profession_from_job_site::create()));
        brain.set(types::POTENTIAL_JOB_SITE, site);
        body.get_mob_entity().set_brain(brain);
        lock(&world.level_time).world_age = 100;
        body.get_mob_entity().tick_brain(body.as_ref());
        if cancel.swap(false, std::sync::atomic::Ordering::Relaxed) {
            assert_eq!(profession(&body), VillagerProfession::None);
        }
    }
    assert_eq!(profession(&body), VillagerProfession::Librarian);
    assert_eq!(
        *lock(&seen),
        vec![("minecraft:farmer".to_string(), "EMPLOYED".to_string(), true); 2]
    );

    server.shutdown().await;
    Ok(())
}
