//! Regression tests for the vanilla-parity sweep: searches that vanilla answers with one
//! `getEntities` walk, the player-list searches, and the strict distance checks.

use std::sync::Arc;

use pumpkin_data::dimension::Dimension;
use pumpkin_data::entity::EntityType;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::vector3::Vector3;

use crate::entity::ai::test_support::{java_sound_recipient, server};
use crate::entity::passive::cow::CowEntity;
use crate::entity::player::Player;
use crate::entity::{Entity, EntityBase};
use crate::server::Server;
use crate::world::World;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const CENTER: Vector3<f64> = Vector3::new(8.5, 70.0, 8.5);
/// In the entity section (0, 4, 0), like `CENTER`.
const PLAYER_POS: Vector3<f64> = Vector3::new(9.5, 70.0, 8.5);
const SAME_SECTION_COW: Vector3<f64> = Vector3::new(7.5, 70.0, 8.5);
/// The section (-1, 4, 0): it comes before (0, 4, 0) in vanilla's walk.
const WEST_SECTION_COW: Vector3<f64> = Vector3::new(-0.5, 70.0, 8.5);

struct Scene {
    server: Arc<Server>,
    world: Arc<World>,
    player: Arc<Player>,
    cow: Arc<CowEntity>,
    _peer: tokio::io::DuplexStream,
    _folder: tempfile::TempDir,
}

impl Scene {
    /// A player at `PLAYER_POS` and a cow at `cow_pos`; `player_first` decides who entered the
    /// level and its section first.
    async fn new(
        cow_pos: Vector3<f64>,
        player_first: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let server = server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        let (player, peer) = java_sound_recipient(&server, &world, "SweepParity")?;
        player.get_entity().set_pos(PLAYER_POS);
        let cow = CowEntity::new(Entity::new(world.clone(), cow_pos, &EntityType::COW));
        world.entities.store(Arc::new(vec![cow.clone()]));
        let (first, second) = if player_first {
            (player.get_entity(), cow.get_entity())
        } else {
            (cow.get_entity(), player.get_entity())
        };
        first.enter_level();
        second.enter_level();
        Ok(Self {
            server,
            world,
            player,
            cow,
            _peer: peer,
            _folder: folder,
        })
    }

    fn cow_id(&self) -> i32 {
        self.cow.get_entity().entity_id
    }

    fn player_id(&self) -> i32 {
        self.player.get_entity().entity_id
    }
}

fn ids(found: &[Arc<dyn EntityBase>]) -> Vec<i32> {
    found
        .iter()
        .map(|entity| entity.get_entity().entity_id)
        .collect()
}

/// The three layouts (cow position, player entered first, player listed first): the same
/// section with either one first, and the cow in an earlier section although the player
/// entered first.
const LAYOUTS: [(Vector3<f64>, bool, bool); 3] = [
    (SAME_SECTION_COW, true, true),
    (SAME_SECTION_COW, false, false),
    (WEST_SECTION_COW, true, false),
];

/// Vanilla `ThrownSplashPotion.applySplash` walks one `getEntitiesOfClass(LivingEntity)` list,
/// so the player is affected in its place in section order, not after every mob.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn splash_potion_targets_follow_section_order() -> TestResult {
    for (cow_pos, entered_first, player_first) in LAYOUTS {
        let scene = Scene::new(cow_pos, entered_first).await?;
        // The potion lands within 4 blocks of both: for the cow in the western section the
        // player moves to x 1.5, still in its own section (0, 4, 0).
        let hit = if cow_pos == WEST_SECTION_COW {
            scene
                .player
                .get_entity()
                .set_pos(Vector3::new(1.5, 70.0, 8.5));
            Vector3::new(0.5, 70.0, 8.5)
        } else {
            CENTER
        };
        let potion = Entity::new(scene.world.clone(), hit, &EntityType::SPLASH_POTION);
        let targets: Vec<i32> =
            crate::entity::projectile::splash_potion::splash_targets(&potion, &scene.world, hit)
                .into_iter()
                .map(|(entity, _)| entity.get_entity().entity_id)
                .collect();
        let expected = if player_first {
            [scene.player_id(), scene.cow_id()]
        } else {
            [scene.cow_id(), scene.player_id()]
        };
        assert_eq!(targets, expected, "player first: {player_first}");
        scene.server.shutdown().await;
    }
    Ok(())
}

/// `ProjectileUtil.getEntityHitResult` keeps the first of equally near entities of its one
/// list: a player and a cow standing in the same spot are hit in section order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ray_trace_ties_follow_section_order() -> TestResult {
    for player_first in [true, false] {
        let scene = Scene::new(PLAYER_POS, player_first).await?;
        let start = PLAYER_POS - Vector3::new(0.0, 10.0, 0.0);
        let end = PLAYER_POS + Vector3::new(0.0, 0.5, 0.0);
        let first = scene
            .world
            .ray_trace_entity(start, end)
            .map(|(entity, ..)| entity.get_entity().entity_id);
        let expected = if player_first {
            scene.player_id()
        } else {
            scene.cow_id()
        };
        assert_eq!(first, Some(expected), "player first: {player_first}");
        scene.server.shutdown().await;
    }
    Ok(())
}

/// The no-box `getEntities(type, predicate)` walk lists players among the other entities by the
/// order they entered the level.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn level_order_lists_players_by_entry() -> TestResult {
    for player_first in [true, false] {
        let scene = Scene::new(SAME_SECTION_COW, player_first).await?;
        let order: Vec<i32> = ids(&scene.world.entities_in_level_order())
            .into_iter()
            .filter(|&id| id == scene.cow_id() || id == scene.player_id())
            .collect();
        let expected = if player_first {
            [scene.player_id(), scene.cow_id()]
        } else {
            [scene.cow_id(), scene.player_id()]
        };
        assert_eq!(order, expected, "player first: {player_first}");
        scene.server.shutdown().await;
    }
    Ok(())
}

/// Vanilla `getNearestPlayer(x, y, z, range, predicate)` needs a distance below the range.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nearest_player_range_is_strict() -> TestResult {
    let scene = Scene::new(SAME_SECTION_COW, true).await?;
    // The player is exactly 1 block from `CENTER`.
    let at_range = scene.world.nearest_player_within(CENTER, 1.0, |_| true);
    assert!(at_range.is_none());
    let beyond = scene
        .world
        .nearest_player_within(CENTER, 1.000_001, |_| true)
        .map(|player| player.entity_id());
    assert_eq!(beyond, Some(scene.player_id()));
    let unlimited = scene
        .world
        .nearest_player_within(CENTER, -1.0, |_| true)
        .map(|player| player.entity_id());
    assert_eq!(unlimited, Some(scene.player_id()));
    scene.server.shutdown().await;
    Ok(())
}

/// Vanilla `getNearbyPlayers(conditions, source, box)` keeps the players whose position (not
/// box) lies in the box.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nearby_players_need_their_position_in_the_box() -> TestResult {
    let scene = Scene::new(SAME_SECTION_COW, true).await?;
    // Meets the player's box (x 9.2..9.8) but not its position (x 9.5).
    let edge = BoundingBox::new(Vector3::new(9.7, 69.0, 7.0), Vector3::new(12.0, 73.0, 10.0));
    assert!(scene.world.players_with_position_in(&edge).is_empty());
    assert_eq!(scene.world.get_players_at_box(&edge).len(), 1);
    let around = edge.expand(1.0, 0.0, 0.0);
    let found: Vec<i32> = scene
        .world
        .players_with_position_in(&around)
        .iter()
        .map(|player| player.entity_id())
        .collect();
    assert_eq!(found, [scene.player_id()]);
    scene.server.shutdown().await;
    Ok(())
}

/// Vanilla `Block.pushEntitiesUp`: an entity is lifted by `1 + Shapes.collide(Y, box + 1, shape,
/// -1)`, so onto the top of the new shape, and not at all if the shape is beside it.
#[test]
fn push_up_lands_on_the_new_shape() {
    let shape = BoundingBox::new(Vector3::new(0.0, 0.0, 0.0), Vector3::new(1.0, 1.0, 1.0));
    // An entity standing at y 0.5 inside the grown block: its box moved up by 1 starts at 1.5.
    let raised = BoundingBox::new(Vector3::new(0.2, 1.5, 0.2), Vector3::new(0.8, 3.3, 0.8));
    let offset = crate::block::collide_down(&raised, &[shape], -1.0);
    assert!((offset - -0.5).abs() < 1e-9);
    // Lifted by 0.5: its feet end on the top at y 1.
    assert!((0.5 + 1.0 + offset - 1.0).abs() < 1e-9);
    let beside = BoundingBox::new(Vector3::new(1.0, 1.5, 0.2), Vector3::new(1.6, 3.3, 0.8));
    assert!((crate::block::collide_down(&beside, &[shape], -1.0) - -1.0).abs() < 1e-9);
}

/// `Shapes.joinUnoptimized(old, new, ONLY_SECOND)` is the cell-wise difference: where the new
/// shape is wider than the old one below the old top, that part grows too.
#[test]
fn push_up_shape_is_the_whole_difference() {
    let cube = |min: [f64; 3], max: [f64; 3]| {
        BoundingBox::new(
            Vector3::new(min[0], min[1], min[2]),
            Vector3::new(max[0], max[1], max[2]),
        )
    };
    let corners = |boxes: &[BoundingBox]| -> Vec<[f64; 6]> {
        boxes
            .iter()
            .map(|b| [b.min.x, b.min.y, b.min.z, b.max.x, b.max.y, b.max.z])
            .collect()
    };
    // The old shape is a top slab, the new one a full block: the bottom half is new.
    let grown = crate::block::shape_difference(
        &[cube([0.0, 0.0, 0.0], [1.0, 1.0, 1.0])],
        &[cube([0.0, 0.5, 0.0], [1.0, 1.0, 1.0])],
    );
    assert_eq!(
        corners(&grown),
        corners(&[cube([0.0, 0.0, 0.0], [1.0, 0.5, 1.0])])
    );
    // Farmland (15/16) to dirt: only the top sixteenth.
    let grown = crate::block::shape_difference(
        &[cube([0.0, 0.0, 0.0], [1.0, 1.0, 1.0])],
        &[cube([0.0, 0.0, 0.0], [1.0, 0.9375, 1.0])],
    );
    assert_eq!(
        corners(&grown),
        corners(&[cube([0.0, 0.9375, 0.0], [1.0, 1.0, 1.0])])
    );
    // Nothing new: empty, and nobody is pushed.
    assert!(
        crate::block::shape_difference(
            &[cube([0.0, 0.0, 0.0], [1.0, 0.5, 1.0])],
            &[cube([0.0, 0.0, 0.0], [1.0, 1.0, 1.0])],
        )
        .is_empty()
    );
}

/// Vanilla `onTrackingStart`/`onTrackingEnd`: a dragon's parts are in `dragonParts` only while
/// the dragon is in the world. Building more dragons first adds and removes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dragon_parts_follow_the_dragon_in_the_world() -> TestResult {
    use crate::entity::boss::ender_dragon::EnderDragonEntity;
    let folder = tempfile::tempdir()?;
    let world = crate::entity::ai::test_support::world(&folder);
    let dragon = |x: f64| {
        EnderDragonEntity::new(Entity::new(
            world.clone(),
            Vector3::new(x, 100.0, 0.5),
            &EntityType::ENDER_DRAGON,
        ))
    };
    let first = dragon(0.5);
    let second = dragon(20.5);
    assert!(world.dragon_parts().is_empty());
    assert!(world.add_entity_silent(first.clone()));
    let first_parts: Vec<i32> = first
        .parts
        .iter()
        .map(|part| part.entity.entity_id)
        .collect();
    let mut found = ids(&world.dragon_parts());
    found.sort_unstable();
    assert_eq!(found, first_parts);
    // Another dragon built (not added) changes nothing.
    let _third = dragon(40.5);
    assert_eq!(world.dragon_parts().len(), 8);
    assert!(world.get_entity_by_id(first_parts[0]).is_some());
    assert!(world.add_entity_silent(second.clone()));
    assert_eq!(world.dragon_parts().len(), 16);
    world.remove_entity(first.as_ref());
    let left = ids(&world.dragon_parts());
    assert_eq!(left.len(), 8);
    assert!(left.iter().all(|id| !first_parts.contains(id)));
    assert!(world.get_entity_by_id(first_parts[0]).is_none());
    world.level.shutdown().await;
    Ok(())
}

/// The no-box walk follows the level entry stamps even when the entity list is not in that
/// order (spawns of parallel player turns go in as the turns finish), and a limit takes the
/// first by entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn level_order_follows_entry_stamps_not_list_order() -> TestResult {
    let folder = tempfile::tempdir()?;
    let world = crate::entity::ai::test_support::world(&folder);
    let cow = |x: f64| {
        CowEntity::new(Entity::new(
            world.clone(),
            Vector3::new(x, 64.0, 0.5),
            &EntityType::COW,
        ))
    };
    let (early, late) = (cow(0.5), cow(30.5));
    early.get_entity().enter_level();
    late.get_entity().enter_level();
    world
        .entities
        .store(Arc::new(vec![late.clone(), early.clone()]));
    let (early_id, late_id) = (early.get_entity().entity_id, late.get_entity().entity_id);
    assert_eq!(ids(&world.entities_in_level_order()), [early_id, late_id]);
    let mut first = Vec::new();
    world.extend_entities_where(&mut first, 1, |_| true);
    assert_eq!(ids(&first), [early_id]);
    world.level.shutdown().await;
    Ok(())
}

/// Vanilla `EuclideanGameEventListenerRegistry` keeps one list per section: block entities and
/// entities are told in the order they registered there, and an entity that moves to another
/// section registers there again, last.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn game_event_listeners_follow_their_registration() -> TestResult {
    use crate::block::entities::sculk_sensor::SculkSensorBlockEntity;
    use crate::entity::passive::allay::AllayEntity;
    use pumpkin_data::game_event::GameEvent;
    use pumpkin_util::math::position::BlockPos;
    for allay_first in [true, false] {
        let folder = tempfile::tempdir()?;
        let world = crate::entity::ai::test_support::world(&folder);
        world.level.loaded_chunks.insert(
            pumpkin_util::math::vector2::Vector2::new(0, 0),
            pumpkin_world::chunk::ChunkData::empty_sync(0, 0),
        );
        let allay = AllayEntity::new(Entity::new(
            world.clone(),
            Vector3::new(6.5, 64.0, 2.5),
            &EntityType::ALLAY,
        ));
        let sensor = || Arc::new(SculkSensorBlockEntity::new(BlockPos::new(2, 64, 2)));
        if allay_first {
            assert!(world.add_entity_silent(allay.clone()));
            world.add_block_entity(sensor());
        } else {
            world.add_block_entity(sensor());
            assert!(world.add_entity_silent(allay.clone()));
        }
        let order = |world: &World| -> Vec<Option<i32>> {
            let mut order: Vec<Option<i32>> = world
                .game_event_walk(GameEvent::BlockPlace, Vector3::new(4.5, 64.5, 2.5))
                .iter()
                .map(|(recipient, ..)| recipient.entity_id())
                .collect();
            // An allay has two listeners, told one after the other.
            order.dedup();
            order
        };
        let allay_id = Some(allay.get_entity().entity_id);
        let expected = if allay_first {
            [allay_id, None]
        } else {
            [None, allay_id]
        };
        assert_eq!(order(&world), expected, "allay first: {allay_first}");
        // Into the next section x and back: registered again, after the sensor.
        allay.get_entity().set_pos(Vector3::new(16.5, 64.0, 2.5));
        allay.get_entity().set_pos(Vector3::new(6.5, 64.0, 2.5));
        assert_eq!(
            order(&world),
            [None, allay_id],
            "allay first: {allay_first}"
        );
        world.level.shutdown().await;
    }
    Ok(())
}

/// A player that disconnected while its respawn awaited the network is not put back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_respawn_does_not_bring_back_a_gone_player() -> TestResult {
    use tokio::io::AsyncReadExt;
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let (player, mut peer) = java_sound_recipient(&server, &world, "GoneRespawn")?;
    let drain = tokio::spawn(async move {
        let mut buffer = vec![0; 1 << 16];
        while peer.read(&mut buffer).await.is_ok_and(|read| read > 0) {}
    });
    world.players.store(Arc::new(Vec::new()));
    world.respawn_player(&player, false).await;
    assert!(world.players.load().is_empty());
    server.shutdown().await;
    drain.abort();
    Ok(())
}

/// Vanilla `ItemStack.matches` against the raid banner: the same item, components and count.
#[test]
fn only_the_raid_banner_is_ominous() {
    use crate::entity::mob::raider::{create_ominous_banner, is_ominous_banner};
    use pumpkin_data::item::Item;
    use pumpkin_data::item_stack::ItemStack;
    assert!(is_ominous_banner(&create_ominous_banner()));
    assert!(!is_ominous_banner(&ItemStack::new(1, &Item::WHITE_BANNER)));
    let mut two = create_ominous_banner();
    two.item_count = 2;
    assert!(!is_ominous_banner(&two));
}
