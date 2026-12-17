//! Regression tests for plugin events of blocks that differed from Paper (fix-events branch).

use std::sync::{Arc, Mutex, PoisonError};

use pumpkin_data::entity::EntityType;
use pumpkin_data::game_rules::{GameRule, GameRuleValue};
use pumpkin_data::{Block, dimension::Dimension};
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::{position::BlockPos, vector2::Vector2};
use pumpkin_world::world::BlockFlags;

use crate::block::blocks::fire::fire::FireBlock;
use crate::block::{BlockBehaviour, OnScheduledTickArgs};
use crate::plugin::api::events::EventPriority;
use crate::plugin::api::events::block::tnt_prime::TNTPrimeEvent;
use crate::plugin::{BoxFuture, EventRwHandler};
use crate::{server::Server, world::World};

fn p(x: i32, y: i32, z: i32) -> BlockPos {
    BlockPos::new(x, y, z)
}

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
    for (rule, value) in [
        (GameRule::RandomTickSpeed, GameRuleValue::Int(0)),
        (GameRule::SpawnMobs, GameRuleValue::Bool(false)),
        (GameRule::AdvanceWeather, GameRuleValue::Bool(false)),
        (
            GameRule::FireSpreadRadiusAroundPlayer,
            GameRuleValue::Int(-1),
        ),
    ] {
        assert!(world.set_game_rule(&rule, value));
    }
    {
        let mut forced = world
            .forced_chunks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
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
    for x in -4..=4 {
        for z in -4..=4 {
            put(&world, p(x, 0, z), &Block::STONE);
        }
    }
    (folder, server, world)
}

/// One `TNTPrimeEvent` as a plugin saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    cause: String,
    priming_block: Option<BlockPos>,
    legacy: bool,
    block_then: &'static str,
}

#[derive(Default)]
struct TntRecorder {
    seen: Mutex<Vec<Seen>>,
    cancel_legacy: bool,
}

impl TntRecorder {
    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl EventRwHandler<TNTPrimeEvent> for TntRecorder {
    fn handle<'a>(
        &'a self,
        _server: &'a Arc<Server>,
        event: &'a mut TNTPrimeEvent,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(Seen {
                    cause: event.prime_reason.clone(),
                    priming_block: event.priming_block_pos,
                    legacy: event.legacy_paper_event,
                    block_then: event.world.get_block(&event.block_pos).name,
                });
            if self.cancel_legacy && event.legacy_paper_event {
                event.cancelled = true;
            }
        })
    }
}

fn fire_tick(world: &Arc<World>, pos: BlockPos) {
    FireBlock.on_scheduled_tick(OnScheduledTickArgs {
        world,
        block: &Block::FIRE,
        position: &pos,
    });
}

fn primed_tnt_near(world: &Arc<World>, pos: BlockPos) -> usize {
    world
        .get_entities_at_box(&BoundingBox::from_block(&pos).expand_all(2.0))
        .iter()
        .filter(|e| e.get_entity().entity_type == &EntityType::TNT)
        .count()
}

/// Burns TNT next to a fire until it has burnt `times` times; calls `after` right after each
/// burn with its events, and returns the events of each burn.
fn burn_tnt(
    world: &Arc<World>,
    recorder: &TntRecorder,
    times: usize,
    mut after: impl FnMut(&[Seen]),
) -> Vec<Vec<Seen>> {
    let (fire, tnt) = (p(0, 1, 0), p(1, 1, 0));
    let mut burns = Vec::new();
    for _ in 0..4000 {
        if burns.len() == times {
            break;
        }
        put(world, fire, &Block::FIRE);
        put(world, tnt, &Block::TNT);
        fire_tick(world, fire);
        let seen = recorder.take();
        if !seen.is_empty() {
            after(&seen);
            burns.push(seen);
        }
    }
    assert_eq!(burns.len(), times, "the TNT should burn now and then");
    burns
}

/// Paper `FireBlock.checkBurnOut` fires `TNTPrimeEvent(FIRE, primingBlock = the fire)` and then
/// its deprecated `com.destroystokyo` `TNTPrimeEvent(FIRE)` before the TNT is primed.
#[tokio::test(flavor = "multi_thread")]
async fn burning_tnt_fires_both_paper_prime_events() {
    let (_folder, server, world) = test_world().await;
    let recorder = Arc::new(TntRecorder::default());
    server.plugin_manager.register_blocking::<TNTPrimeEvent, _>(
        recorder.clone(),
        EventPriority::Normal,
        None,
    );
    for seen in burn_tnt(&world, &recorder, 20, |_| {
        assert_eq!(world.get_block(&p(1, 1, 0)), &Block::AIR);
    }) {
        assert_eq!(seen.len(), 2, "two events per burnt TNT: {seen:?}");
        assert_eq!(
            seen[0],
            Seen {
                cause: "FIRE".into(),
                priming_block: Some(p(0, 1, 0)),
                legacy: false,
                block_then: "tnt",
            }
        );
        assert_eq!(seen[1].cause, "FIRE");
        assert_eq!(seen[1].priming_block, None);
        assert!(seen[1].legacy);
        // Paper's second event sees the block as it is then: still TNT, or the fire that
        // replaced it.
        assert!(matches!(seen[1].block_then, "tnt" | "fire"), "{seen:?}");
    }
    server.shutdown().await;
}

/// Cancelling the second (deprecated) event returns before the removal: no primed TNT, and the
/// block stays as the first part of the burn left it (TNT, or the fire that replaced it).
#[tokio::test(flavor = "multi_thread")]
async fn cancelling_the_second_prime_event_keeps_the_block_and_primes_nothing() {
    let (_folder, server, world) = test_world().await;
    let recorder = Arc::new(TntRecorder {
        cancel_legacy: true,
        ..TntRecorder::default()
    });
    server.plugin_manager.register_blocking::<TNTPrimeEvent, _>(
        recorder.clone(),
        EventPriority::Normal,
        None,
    );
    let mut kinds = std::collections::BTreeSet::new();
    burn_tnt(&world, &recorder, 30, |seen| {
        assert_eq!(seen.len(), 2, "{seen:?}");
        let left = world.get_block(&p(1, 1, 0));
        assert_eq!(left.name, seen[1].block_then, "{seen:?}");
        assert_eq!(primed_tnt_near(&world, p(1, 1, 0)), 0);
        kinds.insert(left.name);
    });
    // Both outcomes of Paper's age roll were seen: the TNT kept, or replaced by the fire.
    assert_eq!(kinds.len(), 2, "{kinds:?}");
    server.shutdown().await;
}

/// Vanilla `BaseFireBlock.onPlace`: a fire placed where it cannot survive goes out at once
/// (`fireExtinguished`), so the second TNT event of a TNT on top of the fire sees air.
#[tokio::test(flavor = "multi_thread")]
async fn a_fire_placed_where_it_cannot_survive_goes_out_at_once() {
    let (_folder, server, world) = test_world().await;
    world.set_block_state(
        &p(2, 1, 2),
        Block::FIRE.default_state.id,
        BlockFlags::NOTIFY_ALL,
    );
    assert_eq!(
        world.get_block(&p(2, 1, 2)).name,
        "fire",
        "on stone it stays"
    );
    world.set_block_state(
        &p(-2, 5, -2),
        Block::FIRE.default_state.id,
        BlockFlags::NOTIFY_ALL,
    );
    assert_eq!(
        world.get_block(&p(-2, 5, -2)).name,
        "air",
        "in the air it goes out"
    );
    server.shutdown().await;
}
