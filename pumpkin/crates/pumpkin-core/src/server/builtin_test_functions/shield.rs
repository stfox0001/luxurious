use std::sync::Arc;

use pumpkin_data::{Block, item::Item, item_stack::ItemStack};
use pumpkin_gametest::{GameTestContext, GameTestError, GameTestResult};
use pumpkin_util::{GameMode, Hand, math::vector3::Vector3};

use crate::{
    entity::{EntityBase, player::Player},
    item::{ItemBehaviour, items::shield::ShieldItem},
    server::server_test_manager::server_world,
};

struct Fight {
    attacker: Arc<Player>,
    husk: Arc<dyn EntityBase>,
    defender: Arc<Player>,
}

impl Fight {
    /// Turns the defender, where zero degrees faces both attackers.
    fn turn_defender(&self, degrees: f32) {
        let delta = self.attacker.position() - self.defender.position();
        let yaw = delta.z.atan2(delta.x).to_degrees() as f32 - 90.0;
        self.defender.get_entity().set_rotation(yaw + degrees, 0.0);
    }

    /// Returns the health and the shield durability that one attack takes.
    fn losses(&self, attack: impl FnOnce()) -> (f32, i32) {
        let state = || {
            (
                self.defender.living_entity.health.load(),
                self.defender.inventory().held_item().get_damage(),
            )
        };
        let (health, damage) = state();
        attack();
        let (new_health, new_damage) = state();
        (health - new_health, new_damage - damage)
    }

    fn player_attack(&self) -> (f32, i32) {
        self.losses(|| {
            self.attacker
                .attack(&(self.defender.clone() as Arc<dyn EntityBase>));
        })
    }

    fn husk_attack(&self) -> (f32, i32) {
        self.losses(|| {
            if let Some(mob) = self.husk.get_mob() {
                mob.get_mob_entity()
                    .try_attack(self.husk.as_ref(), self.defender.as_ref());
            }
        })
    }
}

pub(super) async fn test_shield_blocks_melee(test: GameTestContext) -> GameTestResult<()> {
    test.set_dimensions(5, 4, 5).await?;
    test.build_floor(5, 5, &Block::STONE).await?;
    let world = server_world(&test)?;
    let get_player = |id| {
        world
            .get_player_by_id(id)
            .ok_or_else(|| GameTestError::World("Simulated player is missing".to_string()))
    };

    let attacker = test
        .spawn_simulated_player("Attacker", Vector3::new(1.5, 1.0, 1.5), GameMode::Survival)
        .await?;
    attacker.set_held_item(Hand::Right, ItemStack::new(1, &Item::DIAMOND_SWORD))?;
    let defender = test
        .spawn_simulated_player("Defender", Vector3::new(1.5, 1.0, 3.5), GameMode::Survival)
        .await?;
    defender.set_held_item(Hand::Right, ItemStack::new(1, &Item::SHIELD))?;
    let husk = test
        .spawn_entity("minecraft:husk", Vector3::new(2.5, 1.0, 1.5))
        .await?;
    husk.set_no_ai(true)?;

    let front = Arc::new(Fight {
        attacker: get_player(attacker.entity_id())?,
        husk: world
            .get_entity_by_id(husk.entity_id())
            .ok_or_else(|| GameTestError::World("The husk is missing".to_string()))?,
        defender: get_player(defender.entity_id())?,
    });
    front.turn_defender(0.0);
    ShieldItem.normal_use_with_hand(&Item::SHIELD, &front.defender, 0.0, 0.0, Hand::Right);

    let [behind_player, behind_husk, axe] = [front.clone(), front.clone(), front.clone()];
    // Each wait covers the attack charge, the block delay and the last hit's damage cooldown.
    test.start_sequence()
        .then_idle(25)
        .then_execute(move |test| {
            let husk = front.husk_attack();
            // Tamed wolves look this up to defend their owner.
            let is_husk_remembered = front.defender.living_entity.get_last_hurt_by_mob_id()
                == Some(front.husk.get_entity().entity_id);
            let player = front.player_attack();
            front.turn_defender(180.0);
            async move {
                // 7 damage takes 1 + 7 durability.
                test.assert_true(
                    player == (0.0, 8) && husk.0 == 0.0,
                    format!("(health, durability) lost in front: sword {player:?}, husk {husk:?}"),
                )?;
                test.assert_true(is_husk_remembered, "The blocked husk was not remembered")
            }
        })
        .then_idle(25)
        .then_execute(move |test| {
            let player = behind_player.player_attack();
            async move {
                test.assert_true(
                    player.0 > 0.0 && player.1 == 0,
                    format!("(health, durability) lost to the sword from behind: {player:?}"),
                )
            }
        })
        .then_idle(25)
        .then_execute(move |test| {
            let husk = behind_husk.husk_attack();
            behind_husk.turn_defender(0.0);
            let result = attacker.set_held_item(Hand::Right, ItemStack::new(1, &Item::DIAMOND_AXE));
            async move {
                result?;
                test.assert_true(
                    husk.0 > 0.0 && husk.1 == 0,
                    format!("(health, durability) lost to the husk from behind: {husk:?}"),
                )
            }
        })
        .then_idle(25)
        .then_execute(move |test| {
            let player = axe.player_attack();
            let is_disabled = axe.defender.is_on_cooldown(Item::SHIELD.registry_key)
                && !axe.defender.living_entity.is_blocking();
            async move {
                test.assert_true(
                    player.0 == 0.0 && is_disabled,
                    format!("The axe took {player:?}, shield disabled: {is_disabled}"),
                )
            }
        })
        .then_succeed();
    Ok(())
}
