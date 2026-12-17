use pumpkin_data::Block;
use pumpkin_data::BlockStateId;
use pumpkin_data::block_properties::TntLikeProperties;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::item::Item;
use pumpkin_data::sound::SoundCategory;
use pumpkin_data::translation;
use pumpkin_macros::pumpkin_block;
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::resource_location::ToResourceLocation;
use pumpkin_util::text::TextComponent;
use pumpkin_world::world::BlockFlags;
use std::sync::Arc;

use super::redstone::block_receives_redstone_power;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, BrokenArgs, ExplodeArgs, OnNeighborUpdateArgs, OnProjectileHitArgs, PlacedArgs,
    UseWithItemArgs,
};
use crate::entity::projectile::may_interact;
use crate::entity::tnt::TNTEntity;
use crate::entity::{Entity, EntityBase};
use crate::plugin::api::events::block::tnt_prime::{TNTPrimeCause, TNTPrimeEvent};
use crate::plugin::api::events::entity::entity_change_block::EntityChangeBlockEvent;
use crate::world::World;

#[pumpkin_block("minecraft:tnt")]
pub struct TNTBlock;

impl TNTBlock {
    /// Vanilla `TntBlock.prime` plus the block removal its callers do. `source` gets the credit
    /// for the explosion.
    pub fn prime(
        world: &Arc<World>,
        location: &BlockPos,
        cause: TNTPrimeCause,
        source: Option<&Entity>,
    ) -> bool {
        Self::prime_by_block(world, location, cause, source, None)
    }

    /// [`Self::prime`] with the block that primes the TNT (Paper `TNTPrimeEvent.getPrimingBlock`).
    pub fn prime_by_block(
        world: &Arc<World>,
        location: &BlockPos,
        cause: TNTPrimeCause,
        source: Option<&Entity>,
        priming_block: Option<BlockPos>,
    ) -> bool {
        if !world.level_info.load().game_rules.tnt_explodes
            || world.get_block(location) != &Block::TNT
            || Self::prime_cancelled(world, location, cause, source, priming_block)
        {
            return false;
        }
        Self::claim_and_spawn(world, location, source)
    }

    /// Removes the TNT block and primes it, crediting `source`.
    fn claim_and_spawn(world: &Arc<World>, location: &BlockPos, source: Option<&Entity>) -> bool {
        // Claim the block atomically: if another task replaced the TNT in the meantime, its
        // block stays untouched and only one caller ever ignites this TNT.
        world
            .set_block_state_if(
                location,
                BlockStateId::AIR,
                BlockFlags::NOTIFY_ALL,
                |state| state.to_block() == &Block::TNT,
            )
            .is_some()
            && Self::spawn_primed(world, location, source)
    }

    /// Whether a plugin forbids to prime the TNT (Paper `CraftEventFactory.callTNTPrimeEvent`).
    pub fn prime_cancelled(
        world: &Arc<World>,
        location: &BlockPos,
        cause: TNTPrimeCause,
        source: Option<&Entity>,
        priming_block: Option<BlockPos>,
    ) -> bool {
        world.cancelled_by_plugin(|| {
            TNTPrimeEvent::new(
                world.clone(),
                *location,
                cause.name().to_string(),
                source.map(|source| source.entity_id),
            )
            .with_priming_block(priming_block)
        })
    }

    /// The second `TNTPrimeEvent` of a burning TNT: Paper's deprecated
    /// `com.destroystokyo.paper.event.block.TNTPrimeEvent(block, FIRE, null)`.
    pub fn legacy_fire_prime_cancelled(world: &Arc<World>, location: &BlockPos) -> bool {
        world.cancelled_by_plugin(|| {
            TNTPrimeEvent::new(
                world.clone(),
                *location,
                TNTPrimeCause::Fire.name().to_string(),
                None,
            )
            .as_legacy_paper_event()
        })
    }

    /// Primes a TNT block the caller already took out of the world.
    pub fn spawn_primed(world: &Arc<World>, location: &BlockPos, source: Option<&Entity>) -> bool {
        if !world.level_info.load().game_rules.tnt_explodes {
            return false;
        }
        let tnt = TNTEntity::primed(world, location, TNTEntity::DEFAULT_FUSE, source);
        let pos = tnt.get_entity().pos.load();
        world.spawn_entity(tnt);
        world.play_sound(
            pumpkin_data::sound::Sound::EntityTntPrimed,
            SoundCategory::Blocks,
            &pos,
        );
        world.emit_game_event(GameEvent::PrimeFuse.name(), location.to_centered_f64());
        true
    }
}

impl BlockBehaviour for TNTBlock {
    fn use_with_item(&self, args: UseWithItemArgs<'_>) -> BlockActionResult {
        let item_id = args.item_stack.item.id;
        if item_id != Item::FLINT_AND_STEEL.id && item_id != Item::FIRE_CHARGE.id {
            return BlockActionResult::PassToDefaultBlockAction;
        }

        if Self::prime(
            args.world,
            args.position,
            TNTPrimeCause::Player,
            Some(args.player.get_entity()),
        ) {
            if args.player.gamemode.load() != GameMode::Creative {
                if item_id == Item::FLINT_AND_STEEL.id {
                    let _ = args.item_stack.damage_item(1);
                } else {
                    args.item_stack.decrement(1);
                }
            }
            BlockActionResult::Success
        } else if !args.world.level_info.load().game_rules.tnt_explodes {
            args.player.send_system_message_raw(
                &TextComponent::translate(translation::java::BLOCK_MINECRAFT_TNT_DISABLED, []),
                true,
            );
            BlockActionResult::Pass
        } else {
            BlockActionResult::Success
        }
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        if args.block != Block::from_state_id(args.old_state_id)
            && block_receives_redstone_power(args.world, args.position)
        {
            Self::prime(args.world, args.position, TNTPrimeCause::Redstone, None);
        }
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        if block_receives_redstone_power(args.world, args.position) {
            Self::prime(args.world, args.position, TNTPrimeCause::Redstone, None);
        }
    }

    fn broken(&self, args: BrokenArgs<'_>) {
        if args.player.gamemode.load() != GameMode::Creative {
            let props = TntLikeProperties::from_state_id(args.state.id);
            if props.r#unstable
                && !Self::prime_cancelled(
                    args.world,
                    args.position,
                    TNTPrimeCause::BlockBreak,
                    Some(args.player.get_entity()),
                    None,
                )
            {
                // `break_block` already swapped the TNT away, so `prime` would find no TNT here.
                Self::spawn_primed(args.world, args.position, None);
            }
        }
    }

    fn on_projectile_hit(&self, args: OnProjectileHitArgs<'_>) {
        if args.projectile.is_on_fire() && may_interact(args.projectile, args.world, args.position)
        {
            let owner = args
                .projectile
                .get_projectile_owner()
                .and_then(|owner| owner.get(args.world))
                .filter(|owner| owner.get_living_entity().is_some());
            let world = args.world;
            let projectile = args.projectile.get_entity();
            // Paper: `EntityChangeBlockEvent(projectile, air)` then
            // `TNTPrimeEvent(PROJECTILE, primingEntity = the projectile)`; the primed TNT is
            // credited to the living owner.
            if !world.level_info.load().game_rules.tnt_explodes
                || world.get_block(args.position) != &Block::TNT
                || world.cancelled_by_plugin(|| {
                    EntityChangeBlockEvent::new(
                        world.clone(),
                        projectile.entity_id,
                        *args.position,
                        (&Block::AIR).to_resource_location(),
                    )
                })
                || Self::prime_cancelled(
                    world,
                    args.position,
                    TNTPrimeCause::Projectile,
                    Some(projectile),
                    None,
                )
            {
                return;
            }
            Self::claim_and_spawn(
                world,
                args.position,
                owner.as_ref().map(|owner| owner.get_entity()),
            );
        }
    }

    fn explode(&self, args: ExplodeArgs<'_>) {
        // Vanilla `TntBlock.wasExploded`: gated on `GameRules.TNT_EXPLODES`, no sound.
        if !args.world.level_info.load().game_rules.tnt_explodes {
            return;
        }
        let fuse = TNTEntity::random_short_fuse(TNTEntity::DEFAULT_FUSE);
        let owner = args.explosion.indirect_source().map(EntityBase::get_entity);
        let tnt = TNTEntity::primed(args.world, args.position, fuse, owner);
        args.world.spawn_entity(tnt);
    }

    fn should_drop_items_on_explosion(&self) -> bool {
        false
    }
}
