//! Players take their place in vanilla's entity section order like every other entity: box
//! queries that vanilla answers with one `getEntities` walk list them among the other entities,
//! and the order they enter a section follows vanilla's one-connection-after-another turns.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use pumpkin_data::dimension::Dimension;
use pumpkin_data::entity::EntityType;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::vector3::Vector3;

use crate::entity::ai::target_match::{SearchArea, TargetMatch};
use crate::entity::ai::test_support::{java_sound_recipient, server};
use crate::entity::passive::cow::CowEntity;
use crate::entity::player::Player;
use crate::entity::{Entity, EntityBase, section_key};
use crate::server::Server;
use crate::world::World;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A cow and a player in the entity section (0, 4, 0), equally far from `CENTER`.
const CENTER: Vector3<f64> = Vector3::new(8.5, 70.0, 8.5);
const COW_POS: Vector3<f64> = Vector3::new(7.5, 70.0, 8.5);
const PLAYER_POS: Vector3<f64> = Vector3::new(9.5, 70.0, 8.5);

struct Scene {
    server: Arc<Server>,
    world: Arc<World>,
    player: Arc<Player>,
    cow: Arc<CowEntity>,
    _peer: tokio::io::DuplexStream,
    _folder: tempfile::TempDir,
}

impl Scene {
    /// The cow and the player in one section; `player_first` decides who entered it first.
    async fn new(player_first: bool) -> Result<Self, Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let server = server(&folder).await?;
        let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
        let (player, peer) = java_sound_recipient(&server, &world, "SectionOrder")?;
        player.get_entity().set_pos(PLAYER_POS);
        let cow = CowEntity::new(Entity::new(world.clone(), COW_POS, &EntityType::COW));
        world.entities.store(Arc::new(vec![cow.clone()]));
        let (first, second) = if player_first {
            (player.get_entity(), cow.get_entity())
        } else {
            (cow.get_entity(), player.get_entity())
        };
        first.enter_section();
        second.enter_section();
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

    fn area() -> BoundingBox {
        BoundingBox::new(
            CENTER - Vector3::new(3.0, 1.0, 3.0),
            CENTER + Vector3::new(3.0, 3.0, 3.0),
        )
    }
}

fn ids(found: &[Arc<dyn EntityBase>]) -> Vec<i32> {
    found
        .iter()
        .map(|entity| entity.get_entity().entity_id)
        .collect()
}

/// `get_all_at_box` puts a player between the entities of its section by entry order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_at_box_merges_players_by_section_entry() -> TestResult {
    let scene = Scene::new(false).await?;
    let late = CowEntity::new(Entity::new(
        scene.world.clone(),
        Vector3::new(8.0, 70.0, 9.0),
        &EntityType::COW,
    ));
    // Another section that comes first: x = -1.
    let west = CowEntity::new(Entity::new(
        scene.world.clone(),
        Vector3::new(-1.5, 70.0, 8.5),
        &EntityType::COW,
    ));
    scene.world.entities.store(Arc::new(vec![
        late.clone(),
        scene.cow.clone(),
        west.clone(),
    ]));
    late.get_entity().enter_section();
    let area = BoundingBox::new(
        Vector3::new(-3.0, 69.0, 6.0),
        Vector3::new(11.0, 73.0, 11.0),
    );
    assert_eq!(
        ids(&scene.world.get_all_at_box(&area)),
        [
            west.get_entity().entity_id,
            scene.cow_id(),
            scene.player_id(),
            late.get_entity().entity_id
        ]
    );
    scene.server.shutdown().await;
    Ok(())
}

/// Vanilla `getNearestEntity` over one `getEntitiesOfClass` list: an equally near player wins
/// only when it comes first in section order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nearest_target_ties_follow_section_order_with_players() -> TestResult {
    for player_first in [false, true] {
        let scene = Scene::new(player_first).await?;
        let area = SearchArea {
            origin: CENTER,
            area: Scene::area(),
            players_anywhere: true,
        };
        let nearest = TargetMatch::Any
            .find_nearest(&scene.world, &area, |_| true)
            .map(|entity| entity.get_entity().entity_id);
        let expected = if player_first {
            scene.player_id()
        } else {
            scene.cow_id()
        };
        assert_eq!(nearest, Some(expected), "player first: {player_first}");
        scene.server.shutdown().await;
    }
    Ok(())
}

/// Vanilla `ChargeAttack.tick` hits the first living entity of one section walk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn charge_hits_the_first_in_section_order() -> TestResult {
    let scene = Scene::new(true).await?;
    let hit = crate::entity::ai::brain::behavior::charge_attack::first_charge_hit(
        &scene.world,
        &Scene::area(),
        |_| true,
    );
    assert_eq!(
        hit.map(|entity| entity.get_entity().entity_id),
        Some(scene.player_id())
    );
    scene.server.shutdown().await;
    Ok(())
}

/// Projectile candidates are one section-ordered list, so clip-distance ties follow it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn projectile_candidates_follow_section_order() -> TestResult {
    let scene = Scene::new(true).await?;
    assert_eq!(
        ids(&crate::entity::projectile::entities_in(
            &scene.world,
            &Scene::area()
        )),
        [scene.player_id(), scene.cow_id()]
    );
    scene.server.shutdown().await;
    Ok(())
}

/// Vanilla `DragonFireball.onHit` moves the cloud to the first living entity within 4 blocks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dragon_breath_lands_on_the_first_in_section_order() -> TestResult {
    let scene = Scene::new(true).await?;
    let pos = crate::entity::projectile::dragon_fireball::splash_cloud_pos(
        &scene.world,
        &Scene::area(),
        CENTER,
    );
    assert_eq!(pos, PLAYER_POS);
    scene.server.shutdown().await;
    Ok(())
}

/// Vanilla `AreaEffectCloud.serverTick` affects one section-ordered list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn effect_cloud_reaches_entities_in_section_order() -> TestResult {
    let scene = Scene::new(true).await?;
    assert_eq!(
        ids(&crate::entity::area_effect_cloud::living_in_cloud(
            &scene.world,
            &Scene::area()
        )),
        [scene.player_id(), scene.cow_id()]
    );
    scene.server.shutdown().await;
    Ok(())
}

/// Vanilla `PlayerList.respawn` adds a new player last to its section, also when it respawns in
/// the section it was in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn respawn_in_the_same_section_enters_it_last() -> TestResult {
    use tokio::io::AsyncReadExt;
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    world.level_info.rcu(|info| {
        let mut next = (**info).clone();
        next.game_rules.respawn_radius = 0;
        next
    });
    let (player, mut peer) = java_sound_recipient(&server, &world, "RespawnOrder")?;
    // Nobody reads the client side otherwise.
    let drain = tokio::spawn(async move {
        let mut buffer = vec![0; 1 << 16];
        while peer.read(&mut buffer).await.is_ok_and(|read| read > 0) {}
    });
    world.respawn_player(&player, false).await;
    let first = player.get_entity().pos.load();
    let cow = CowEntity::new(Entity::new(world.clone(), first, &EntityType::COW));
    world.entities.store(Arc::new(vec![cow.clone()]));
    cow.get_entity().enter_section();
    world.respawn_player(&player, false).await;
    let second = player.get_entity().pos.load();
    let block = |pos: Vector3<f64>| pumpkin_util::math::position::BlockPos::floored_v(pos);
    assert_eq!(section_key(block(first)), section_key(block(second)));
    let around = BoundingBox::new(
        second - Vector3::new(1.0, 1.0, 1.0),
        second + Vector3::new(1.0, 2.0, 1.0),
    );
    let order: Vec<i32> = ids(&world.get_all_at_box(&around))
        .into_iter()
        .filter(|&id| id == cow.get_entity().entity_id || id == player.get_entity().entity_id)
        .collect();
    assert_eq!(
        order,
        [cow.get_entity().entity_id, player.get_entity().entity_id]
    );
    server.shutdown().await;
    drain.abort();
    Ok(())
}

/// Players handled in parallel enter sections in their list order (vanilla handles one
/// connection after another), whatever the worker timing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_player_turns_enter_sections_in_list_order() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let (early, _early_peer) = java_sound_recipient(&server, &world, "EarlyTurn")?;
    let (late, _late_peer) = java_sound_recipient(&server, &world, "LateTurn")?;
    let players = [early.clone(), late.clone()];
    for player in &players {
        player.get_entity().set_pos(CENTER);
    }
    world.par_player_turns(&players, |player| {
        if Arc::ptr_eq(player, &early) {
            // The later player's turn would enter first without its own order slot.
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        player
            .get_entity()
            .set_pos(CENTER + Vector3::new(32.0, 0.0, 0.0));
    });
    assert!(
        early.get_entity().section_entry.load(Relaxed)
            < late.get_entity().section_entry.load(Relaxed)
    );
    server.shutdown().await;
    Ok(())
}

/// Entities spawned in parallel player turns enter the level in the turns' order (vanilla
/// handles one connection after another), and the no-box walk lists them so, though the later
/// turn's spawn reaches the entity list first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_turn_spawns_keep_the_turn_order() -> TestResult {
    let folder = tempfile::tempdir()?;
    let server = server(&folder).await?;
    let world = server.get_world_from_dimension(&Dimension::OVERWORLD);
    let (early, _early_peer) = java_sound_recipient(&server, &world, "EarlySpawn")?;
    let (late, _late_peer) = java_sound_recipient(&server, &world, "LateSpawn")?;
    let players = [early.clone(), late.clone()];
    let spawned = std::sync::Mutex::new(Vec::new());
    world.par_player_turns(&players, |player| {
        if Arc::ptr_eq(player, &early) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let cow = CowEntity::new(Entity::new(world.clone(), COW_POS, &EntityType::COW));
        let id = cow.get_entity().entity_id;
        assert!(world.add_entity_silent(cow));
        spawned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((Arc::ptr_eq(player, &early), id));
    });
    let spawned = spawned
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let by_turn = |is_early: bool| {
        spawned
            .iter()
            .find(|(early_turn, _)| *early_turn == is_early)
            .map(|(_, id)| *id)
    };
    let (early_cow, late_cow) = (by_turn(true), by_turn(false));
    // With two workers the late turn's cow usually reaches the entity list first; the walk
    // does not depend on that.
    let walked: Vec<i32> = ids(&world.entities_in_level_order())
        .into_iter()
        .filter(|id| Some(*id) == early_cow || Some(*id) == late_cow)
        .collect();
    assert_eq!(
        walked,
        [early_cow.unwrap_or_default(), late_cow.unwrap_or_default()]
    );
    // A limited selector-style search takes the early turn's cow.
    let mut first = Vec::new();
    world.extend_entities_where(&mut first, 1, |entity| {
        Some(entity.get_entity().entity_id) == early_cow
            || Some(entity.get_entity().entity_id) == late_cow
    });
    assert_eq!(ids(&first), [early_cow.unwrap_or_default()]);
    server.shutdown().await;
    Ok(())
}
