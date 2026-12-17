use crate::entity::projectile::owner::ProjectileOwner;
use rand::{Rng, RngExt, rng};
use std::cell::RefCell;
use std::sync::Arc;
use uuid::Uuid;

use crate::block::blocks::carved_pumpkin::can_spawn_golem;
use crate::block::blocks::redstone::block_receives_redstone_power;
use crate::block::blocks::redstone::rails::rails_tag_shape;
use crate::block::blocks::tnt::TNTBlock;
use crate::block::blocks::wither_skull::find_wither_pattern;
use crate::block::registry::BlockActionResult;
use crate::block::{
    BlockBehaviour, GetComparatorOutputArgs, GetScreenHandlerFactoryArgs, NormalUseArgs,
    OnNeighborUpdateArgs, OnPlaceArgs, OnScheduledTickArgs, PlacedArgs,
};
use crate::entity::decoration::armor_stand::ArmorStandEntity;
use crate::entity::item::ItemEntity;
use crate::entity::mob::Mob;
use crate::entity::mob::sulfur_cube::{SulfurCubeEntity, is_swallowable_item};
use crate::entity::passive::abstract_horse::try_equip_dispenser_chest;
use crate::entity::passive::armadillo::{ArmadilloEntity, BRUSH_DURABILITY_COST};
use crate::entity::projectile::ThrownItemEntity;
use crate::entity::projectile::arrow::{ArrowEntity, ArrowPickup};
use crate::entity::projectile::egg::EggEntity;
use crate::entity::projectile::experience_bottle::ExperienceBottleEntity;
use crate::entity::projectile::firework_rocket::FireworkRocketEntity;
use crate::entity::projectile::lingering_potion::LingeringPotionEntity;
use crate::entity::projectile::small_fireball::SmallFireballEntity;
use crate::entity::projectile::snowball::SnowballEntity;
use crate::entity::projectile::splash_potion::SplashPotionEntity;
use crate::entity::projectile::wind_charge::{WIND_CHARGE_GRAVITY, WindChargeEntity};
use crate::entity::tnt::TNTEntity;
use crate::entity::r#type::from_type;
use crate::entity::vehicle::boat::BoatEntity;
use crate::entity::vehicle::minecart::{AbstractMinecart, MinecartType};
use crate::entity::{Entity, EntityBase};
use crate::item::ItemMetadata;
use crate::item::items::boat::BoatItem;
use crate::item::items::bone_meal::BoneMealItem;
use crate::item::items::bucket::{
    FilledBucketItem, bucket_for_pickup, dispense_filled_bucket_at, try_pickup_fluid_at,
};
use crate::item::items::honeycomb::try_wax_block;
use crate::item::items::ignite::ignition::{Ignition, IgnitionResult};
use crate::item::items::spawn_egg::prepare_egg_mob;
use crate::plugin::api::events::block::block_dispense::BlockDispenseEvent;
use crate::plugin::api::events::block::block_dispense_armor::BlockDispenseArmorEvent;
use crate::plugin::api::events::block::block_ignite::{BlockIgniteEvent, IgniteCause};
use crate::plugin::api::events::block::block_shear_entity::BlockShearEntityEvent;
use crate::plugin::api::events::block::tnt_prime::TNTPrimeCause;
use crate::plugin::api::events::entity::creature_spawn::CreatureSpawnReason;
use crate::world::{World, growth::GrowthCause};

use crate::block::entities::dispenser::DispenserBlockEntity;
use pumpkin_data::block_properties::{
    BeeNestLikeProperties, EndRodLikeProperties, Facing, RespawnAnchorLikeProperties,
    SkeletonSkullLikeProperties,
};
use pumpkin_data::block_transformer::get_waxed;
use pumpkin_data::data_component::DataComponent;
use pumpkin_data::data_component_impl::{EquippableImpl, IDSet, PotionContentsImpl};
use pumpkin_data::entity::{EntityType, entity_from_egg};
use pumpkin_data::fluid::Fluid;
use pumpkin_data::game_event::GameEvent;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::particle::Particle;
use pumpkin_data::potion::Potion;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::{self, Taggable};
use pumpkin_data::translation;
use pumpkin_data::world::WorldEvent;
use pumpkin_data::{Block, BlockStateId, FacingExt};
use pumpkin_inventory::Inventory;
use pumpkin_inventory::generic_container_screen_handler::create_generic_3x3;
use pumpkin_inventory::packet_lock::PacketMutex;
use pumpkin_inventory::player::player_inventory::PlayerInventory;
use pumpkin_inventory::screen_handler::{
    InventoryPlayer, ScreenHandlerFactory, SharedScreenHandler,
};
use pumpkin_macros::pumpkin_block;
use pumpkin_util::math::boundingbox::BoundingBox;
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_util::math::wrap_degrees;
use pumpkin_util::text::TextComponent;
use pumpkin_world::tick::TickPriority;
use pumpkin_world::world::BlockFlags;

struct DispenserScreenFactory(Arc<dyn Inventory>);

impl ScreenHandlerFactory for DispenserScreenFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        player_inventory: &Arc<PlayerInventory>,
        player: &dyn InventoryPlayer,
    ) -> Option<SharedScreenHandler> {
        let handler = create_generic_3x3(sync_id, player_inventory, self.0.clone(), player);
        let screen_handler_arc = Arc::new(PacketMutex::new(handler));

        Some(screen_handler_arc as SharedScreenHandler)
    }

    fn get_display_name(&self) -> TextComponent {
        pumpkin_macros::translate_cross!(
            translation::java::CONTAINER_DISPENSER,
            translation::bedrock::CONTAINER_DISPENSER
        )
    }
}

#[pumpkin_block("minecraft:dispenser")]
pub struct DispenserBlock;

type DispenserLikeProperties = pumpkin_data::block_properties::DispenserLikeProperties;

/// The slot an item is dispensed from.
struct DispensedSlot<'a> {
    dispenser: &'a DispenserBlockEntity,
    index: usize,
    /// What this dispense last left in the slot.
    left: RefCell<ItemStack>,
}

impl DispensedSlot<'_> {
    /// Leaves `stack` in the slot. Items others took or added while a plugin was asked are not undone.
    fn leave(&self, stack: &ItemStack) {
        let left = self.left.replace(stack.clone());
        self.dispenser.update_stack(self.index, &mut |current| {
            if current.are_equal(&left) {
                *current = stack.clone();
            } else if current.are_items_and_components_equal(&left) {
                current.decrement(left.item_count.saturating_sub(stack.item_count));
                current.increment(stack.item_count.saturating_sub(left.item_count));
            } else {
                return false;
            }
            true
        });
        self.dispenser.mark_dirty();
    }
}

struct DispenseContext<'a> {
    world: &'a Arc<World>,
    position: &'a BlockPos,
    facing: Facing,
    /// `None` for an item a plugin put in the place of the one in the dispenser.
    slot: Option<&'a DispensedSlot<'a>>,
    /// How often a plugin has already replaced the item of this dispense.
    replacements: u8,
}

/// Which `DispenseItemBehavior` vanilla registers for an item.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DispenseBehaviour {
    Default,
    Equipment,
    SulfurCubeBlock,
    SpawnEgg,
    FilledBucket,
    ShulkerBox,
    /// The item has its own one.
    Item(u16),
}

impl DispenseBehaviour {
    fn of(stack: &ItemStack) -> Self {
        let item = stack.item;
        if FilledBucketItem::ids().contains(&item.id) {
            Self::FilledBucket
        } else if Block::from_item_id(item.id)
            .is_some_and(|block| block.has_tag(&tag::Block::MINECRAFT_SHULKER_BOXES))
        {
            Self::ShulkerBox
        } else if projectile_launch_event(item).is_some()
            || BoatItem::ids().contains(&item.id)
            || MinecartType::from_item(item).is_some()
            || [
                Item::ARMOR_STAND.id,
                Item::TNT.id,
                Item::BUCKET.id,
                Item::FLINT_AND_STEEL.id,
                Item::BONE_MEAL.id,
                Item::BRUSH.id,
                Item::CHEST.id,
                Item::HONEYCOMB.id,
                Item::SHEARS.id,
                Item::GLASS_BOTTLE.id,
                Item::POTION.id,
                Item::GLOWSTONE.id,
                Item::WITHER_SKELETON_SKULL.id,
                Item::CARVED_PUMPKIN.id,
            ]
            .contains(&item.id)
        {
            Self::Item(item.id)
        } else if stack.get_data_component::<EquippableImpl>().is_some() {
            Self::Equipment
        } else if is_swallowable_item(stack) {
            Self::SulfurCubeBlock
        } else if entity_from_egg(item.id).is_some() {
            Self::SpawnEgg
        } else {
            Self::Default
        }
    }
}

/// What the plugins made of a dispensed item.
enum DispenseAnswer {
    Refused,
    /// The item a plugin put in its place was dispensed, the one in the dispenser stays.
    Replaced,
    Approved(ApprovedItem),
}

impl DispenseAnswer {
    const fn is_approved(&self) -> bool {
        matches!(self, Self::Approved(_))
    }
}

struct ApprovedItem {
    item: ItemStack,
    velocity: Vector3<f64>,
    /// Whether the item in the dispenser is used up. It stays if a plugin set another one.
    consume: bool,
}

/// The sound of a dispensed projectile, `None` for any other item.
fn projectile_launch_event(item: &Item) -> Option<WorldEvent> {
    match item.id {
        id if id == Item::FIRE_CHARGE.id => Some(WorldEvent::SoundBlazeFireball),
        id if id == Item::WIND_CHARGE.id => Some(WorldEvent::SoundWindChargeShoot),
        id if id == Item::FIREWORK_ROCKET.id => Some(WorldEvent::SoundFireworkShoot),
        id if [
            Item::ARROW.id,
            Item::TIPPED_ARROW.id,
            Item::SPECTRAL_ARROW.id,
            Item::EGG.id,
            Item::BLUE_EGG.id,
            Item::BROWN_EGG.id,
            Item::SNOWBALL.id,
            Item::EXPERIENCE_BOTTLE.id,
            Item::SPLASH_POTION.id,
            Item::LINGERING_POTION.id,
        ]
        .contains(&id) =>
        {
            Some(WorldEvent::SoundDispenserProjectileLaunch)
        }
        _ => None,
    }
}

/// Vanilla `DefaultDispenseItemBehavior.prepareItem`: where an ejected item starts.
pub(super) fn eject_position(position: &BlockPos, facing: Facing) -> Vector3<f64> {
    let mut start = position.to_centered_f64().add(&(to_normal(facing) * 0.7));
    start.y -= match facing {
        Facing::Up | Facing::Down => 0.125,
        _ => 0.15625,
    };
    start
}

/// Vanilla `DefaultDispenseItemBehavior.prepareItem`: how fast an ejected item flies.
pub(super) fn eject_velocity(facing: Facing) -> Vector3<f64> {
    let facing = to_normal(facing);
    let rd = rng().random::<f64>().mul_add(0.1, 0.2);
    Vector3::new(
        triangle(&mut rng(), facing.x * rd, 0.017_227_5 * 6.),
        triangle(&mut rng(), 0.2, 0.017_227_5 * 6.),
        triangle(&mut rng(), facing.z * rd, 0.017_227_5 * 6.),
    )
}

fn triangle<R: Rng>(rng: &mut R, min: f64, max: f64) -> f64 {
    (rng.random::<f64>() - rng.random::<f64>()).mul_add(max, min)
}

const fn to_normal(facing: Facing) -> Vector3<f64> {
    match facing {
        Facing::North => Vector3::new(0., 0., -1.),
        Facing::East => Vector3::new(1., 0., 0.),
        Facing::South => Vector3::new(0., 0., 1.),
        Facing::West => Vector3::new(-1., 0., 0.),
        Facing::Up => Vector3::new(0., 1., 0.),
        Facing::Down => Vector3::new(0., -1., 0.),
    }
}

const fn to_data3d(facing: Facing) -> i32 {
    match facing {
        Facing::North => 2,
        Facing::East => 5,
        Facing::South => 3,
        Facing::West => 4,
        Facing::Up => 1,
        Facing::Down => 0,
    }
}

const fn to_rotation16(facing: Facing) -> u8 {
    match facing {
        Facing::South | Facing::Up | Facing::Down => 0,
        Facing::West => 4,
        Facing::North => 8,
        Facing::East => 12,
    }
}

fn is_allowed_entity(
    allowed: Option<&IDSet<EntityType>>,
    entity_type: &'static EntityType,
) -> bool {
    match allowed {
        None => true,
        Some(IDSet::Tag(tag)) => entity_type.is_tagged_with(tag).unwrap_or(false),
        Some(IDSet::IDs(types)) => types.contains(&entity_type),
    }
}

fn water_bottle() -> ItemStack {
    ItemStack::new_with_component(
        1,
        &Item::POTION,
        vec![(
            DataComponent::PotionContents,
            Some(Box::new(PotionContentsImpl {
                potion_id: Some(i32::from(Potion::WATER.id)),
                custom_color: None,
                custom_effects: Vec::new(),
                custom_name: None,
            }) as Box<_>),
        )],
    )
}

fn is_water_bottle(stack: &ItemStack) -> bool {
    stack.item.id == Item::POTION.id
        && stack
            .get_data_component::<PotionContentsImpl>()
            .and_then(|contents| contents.potion_id)
            == Some(i32::from(Potion::WATER.id))
}

impl BlockBehaviour for DispenserBlock {
    fn normal_use(&self, args: NormalUseArgs<'_>) -> BlockActionResult {
        if let Some(factory) = self.get_screen_handler_factory(GetScreenHandlerFactoryArgs {
            server: args.server,
            world: args.world,
            block: args.block,
            position: args.position,
            player: args.player,
        }) {
            args.player.increment_stat(
                pumpkin_data::statistic::StatisticCategory::Custom,
                pumpkin_data::statistic::CustomStatistic::InspectDispenser as i32,
                1,
            );
            args.player
                .open_handled_screen(factory.as_ref(), Some(*args.position));
        }
        BlockActionResult::Success
    }

    fn get_screen_handler_factory(
        &self,
        args: GetScreenHandlerFactoryArgs<'_>,
    ) -> Option<Box<dyn ScreenHandlerFactory>> {
        let block_entity = args.world.get_block_entity(args.position)?;
        let inventory = block_entity.get_inventory()?;
        Some(Box::new(DispenserScreenFactory(inventory)))
    }

    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let mut props = DispenserLikeProperties::default(args.block);
        props.facing = args.player.get_entity().get_facing().opposite();
        props.to_state_id(args.block)
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        let dispenser_block_entity = DispenserBlockEntity::new(*args.position);
        args.world
            .add_block_entity(Arc::new(dispenser_block_entity));
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        let powered = block_receives_redstone_power(args.world, args.position)
            || block_receives_redstone_power(args.world, &args.position.up());

        let mut props =
            DispenserLikeProperties::from_state_id(args.world.get_block_state(args.position).id);

        if powered && !props.triggered {
            args.world
                .schedule_block_tick(args.block, *args.position, 4, TickPriority::Normal);
            props.triggered = true;
            args.world.set_block_state(
                args.position,
                props.to_state_id(args.block),
                BlockFlags::NOTIFY_LISTENERS,
            );
        } else if !powered && props.triggered {
            props.triggered = false;
            args.world.set_block_state(
                args.position,
                props.to_state_id(args.block),
                BlockFlags::NOTIFY_LISTENERS,
            );
        }
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let (_block, state) = args.world.get_block_and_state(args.position);
        if let Some(block_entity) = args.world.get_block_entity(args.position) {
            crate::block::blocks::chests::unpack_loot_table(args.world, &block_entity, None);
            let Some(dispenser) = block_entity.as_any().downcast_ref::<DispenserBlockEntity>()
            else {
                return;
            };

            if let Some((slot_index, mut item)) = dispenser.get_random_slot() {
                let props = DispenserLikeProperties::from_state_id(state.id);
                let slot = DispensedSlot {
                    dispenser,
                    index: slot_index,
                    left: RefCell::new(item.clone()),
                };
                let ctx = DispenseContext {
                    world: args.world,
                    position: args.position,
                    facing: props.facing,
                    slot: Some(&slot),
                    replacements: 0,
                };
                Self::dispense(&ctx, dispenser, &mut item);
                slot.leave(&item);
            } else {
                args.world
                    .sync_world_event(WorldEvent::SoundDispenserFail, *args.position, 0);
                args.world.emit_game_event(
                    GameEvent::BlockActivate.name(),
                    args.position.to_centered_f64(),
                );
            }
        }
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        crate::block::container_comparator_output(&args)
    }
}

impl DispenserBlock {
    // Velocity values match the vanilla dispenser projectile settings.
    const DEFAULT_PROJECTILE_POWER: f64 = 1.1;
    const DEFAULT_PROJECTILE_UNCERTAINTY: f64 = 6.0;
    const POTION_PROJECTILE_POWER: f64 = 1.375;
    const POTION_PROJECTILE_UNCERTAINTY: f64 = 3.0;
    // Fire charges and wind charges share these values.
    const FIREBALL_PROJECTILE_POWER: f64 = 1.0;
    const FIREBALL_PROJECTILE_UNCERTAINTY: f64 = 6.666_666_5;
    const FIREWORK_PROJECTILE_POWER: f64 = 0.5;
    const FIREWORK_PROJECTILE_UNCERTAINTY: f64 = 1.0;

    /// Plugins that answer each other's items would otherwise never end.
    const MAX_REPLACEMENTS: u8 = 16;

    fn dispense_replacement(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        replacement: &mut ItemStack,
    ) {
        if ctx.replacements < Self::MAX_REPLACEMENTS {
            let ctx = DispenseContext {
                slot: None,
                replacements: ctx.replacements + 1,
                ..*ctx
            };
            Self::dispense(&ctx, dispenser, replacement);
        }
    }

    /// An item with another behaviour is dispensed at once, like on Paper.
    fn answer(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        offered: &ItemStack,
        mut answered: ItemStack,
        velocity: Vector3<f64>,
    ) -> DispenseAnswer {
        let consume = answered.are_equal(offered);
        if !consume && DispenseBehaviour::of(&answered) != DispenseBehaviour::of(offered) {
            Self::dispense_replacement(ctx, dispenser, &mut answered);
            return DispenseAnswer::Replaced;
        }
        DispenseAnswer::Approved(ApprovedItem {
            item: answered,
            velocity,
            consume,
        })
    }

    /// Asks the plugins about an item that is not simply ejected.
    fn ask(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: ItemStack,
        velocity: Vector3<f64>,
    ) -> DispenseAnswer {
        match ctx.world.plugin_event(|| {
            BlockDispenseEvent::new(ctx.world.clone(), *ctx.position, item.clone(), velocity)
        }) {
            None => DispenseAnswer::Approved(ApprovedItem {
                item,
                velocity,
                consume: true,
            }),
            Some(event) if event.cancelled => DispenseAnswer::Refused,
            Some(event) => Self::answer(ctx, dispenser, &item, event.item, event.velocity),
        }
    }

    /// Paper's `handleBlockDispenseEvent`: asks about an item used on the block in front.
    fn ask_front(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &ItemStack,
    ) -> DispenseAnswer {
        let offered = if item.is_damageable() {
            item.clone()
        } else {
            item.copy_with_count(1)
        };
        let front = Self::target_position(ctx).0;
        let velocity = Vector3::new(f64::from(front.x), f64::from(front.y), f64::from(front.z));
        Self::ask(ctx, dispenser, offered, velocity)
    }

    /// Asks the plugins about an item put on or used on an entity.
    fn ask_equip(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: ItemStack,
        target: &Arc<dyn EntityBase>,
    ) -> DispenseAnswer {
        let velocity = Vector3::new(0.0, 0.0, 0.0);
        match ctx.world.plugin_event(|| {
            BlockDispenseArmorEvent::new(
                *ctx.position,
                ctx.world.clone(),
                target.clone(),
                item.clone(),
            )
        }) {
            None => DispenseAnswer::Approved(ApprovedItem {
                item,
                velocity,
                consume: true,
            }),
            Some(event) if event.cancelled => DispenseAnswer::Refused,
            Some(event) => Self::answer(ctx, dispenser, &item, event.item, velocity),
        }
    }

    fn dispense(ctx: &DispenseContext<'_>, dispenser: &DispenserBlockEntity, item: &mut ItemStack) {
        // Still missing some specific dispenser behavior that you can find here:
        // https://minecraft.wiki/w/Dispenser#Usage
        if let Some(launch_event) = projectile_launch_event(item.item) {
            let direction = to_normal(ctx.facing);
            if let DispenseAnswer::Approved(approved) =
                Self::ask(ctx, dispenser, item.copy_with_count(1), direction)
            {
                Self::dispense_projectile(ctx, approved.item, approved.velocity);
                if approved.consume {
                    item.decrement(1);
                }
            }
            Self::play_dispense_effects(ctx, launch_event);
            return;
        }

        let boats = BoatItem::ids();
        if boats.contains(&item.item.id) {
            // Boats
            if !Self::dispense_boat(ctx, dispenser, item) {
                Self::drop_item(ctx, dispenser, item);
            }
        } else if let Some(kind) = MinecartType::from_item(item.item) {
            // Minecarts
            if !Self::dispense_minecart(ctx, dispenser, item, kind) {
                Self::drop_item(ctx, dispenser, item);
            }
        } else if item.item.id == Item::ARMOR_STAND.id {
            // Armor stands
            Self::dispense_armor_stand(ctx, dispenser, item);
        } else if item.item.id == Item::TNT.id {
            // TNT
            Self::dispense_tnt(ctx, dispenser, item);
        } else if item.item.id == Item::BUCKET.id {
            // Empty buckets pick up the fluid in front of the dispenser
            Self::dispense_empty_bucket(ctx, dispenser, item);
        } else if FilledBucketItem::ids().contains(&item.item.id) {
            // Filled buckets place their fluid and any stored mob in front of the dispenser
            Self::dispense_filled_bucket(ctx, dispenser, item);
        } else if item.item.id == Item::FLINT_AND_STEEL.id {
            // Flint and steel prime explosive sulfur cubes, light fires, and prime TNT
            Self::dispense_flint_and_steel(ctx, dispenser, item);
        } else if item.item.id == Item::BONE_MEAL.id {
            Self::dispense_bone_meal(ctx, dispenser, item);
        } else if item.item.id == Item::BRUSH.id {
            Self::dispense_brush(ctx, dispenser, item);
        } else if item.item.id == Item::CHEST.id {
            Self::dispense_chest(ctx, dispenser, item);
        } else if item.item.id == Item::HONEYCOMB.id {
            // Honeycombs wax copper blocks or drop when facing non-waxable blocks
            Self::dispense_honeycomb(ctx, dispenser, item);
        } else if crate::item::items::spawn_egg::entity_type_from_spawn_egg_stack(item).is_some()
            && entity_from_egg(item.item.id).is_some()
        {
            // Spawn eggs
            Self::dispense_spawn_egg(ctx, dispenser, item);
        } else if item.item.id == Item::SHEARS.id {
            // Shears harvest full beehives, snip leashes, and shear shearable mobs
            Self::dispense_shears(ctx, dispenser, item);
        } else if item.item.id == Item::GLASS_BOTTLE.id {
            // Glass bottles fill from water and full beehives
            Self::dispense_glass_bottle(ctx, dispenser, item);
        } else if is_water_bottle(item) {
            // Water bottles convert dirt-likes into mud
            if !Self::dispense_water_bottle(ctx, dispenser, item) {
                Self::drop_item(ctx, dispenser, item);
            }
        } else if item.item.id == Item::GLOWSTONE.id {
            match Self::dispense_glowstone(ctx, dispenser, item) {
                Some(true) => Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense),
                Some(false) => Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail),
                None => Self::drop_item(ctx, dispenser, item),
            }
        } else if item.item.id == Item::WITHER_SKELETON_SKULL.id {
            // Placed only when it completes a wither, otherwise worn as a helmet
            Self::dispense_mob_head(ctx, dispenser, item, &Block::WITHER_SKELETON_SKULL);
        } else if item.item.id == Item::CARVED_PUMPKIN.id {
            // Placed only when it completes a golem, otherwise worn as a helmet
            Self::dispense_mob_head(ctx, dispenser, item, &Block::CARVED_PUMPKIN);
        } else if Block::from_item_id(item.item.id)
            .is_some_and(|block| block.has_tag(&tag::Block::MINECRAFT_SHULKER_BOXES))
        {
            // Shulker boxes place themselves
            if !Self::dispense_shulker_box(ctx, dispenser, item) {
                Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail);
            }
        } else if Self::dispense_equipment(ctx, dispenser, item) {
            // Armor, elytra, heads, saddles, horse/wolf armor and llama carpets
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
        } else if is_swallowable_item(item) {
            if Self::dispense_sulfur_cube_block(ctx, dispenser, item) {
                Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
            } else {
                Self::drop_item(ctx, dispenser, item);
            }
        } else {
            // Default / Drop
            Self::drop_item(ctx, dispenser, item);
        }
    }

    fn dispense_projectile(
        ctx: &DispenseContext<'_>,
        projectile: ItemStack,
        direction: Vector3<f64>,
    ) {
        let id = projectile.item.id;
        if id == Item::ARROW.id || id == Item::TIPPED_ARROW.id || id == Item::SPECTRAL_ARROW.id {
            Self::fire_arrow(ctx, &projectile, direction);
        } else if id == Item::SNOWBALL.id {
            Self::dispense_snowball(ctx, direction);
        } else if id == Item::EGG.id || id == Item::BLUE_EGG.id || id == Item::BROWN_EGG.id {
            Self::dispense_egg(ctx, projectile, direction);
        } else if id == Item::SPLASH_POTION.id {
            Self::dispense_splash_potion(ctx, projectile, direction);
        } else if id == Item::LINGERING_POTION.id {
            Self::dispense_lingering_potion(ctx, projectile, direction);
        } else if id == Item::FIRE_CHARGE.id {
            Self::dispense_fire_charge(ctx, direction);
        } else if id == Item::WIND_CHARGE.id {
            Self::dispense_wind_charge(ctx, direction);
        } else if id == Item::FIREWORK_ROCKET.id {
            Self::dispense_firework_rocket(ctx, projectile, direction);
        } else if id == Item::EXPERIENCE_BOTTLE.id {
            Self::dispense_experience_bottle(ctx, projectile, direction);
        }
    }

    // Vanilla default `DispenseConfig` position: 0.7 blocks out, 0.1 up.
    fn projectile_spawn_position(ctx: &DispenseContext<'_>) -> Vector3<f64> {
        ctx.position
            .to_centered_f64()
            .add(&(to_normal(ctx.facing) * 0.7))
            .add(&Vector3::new(0.0, 0.1, 0.0))
    }

    // Fire charge and wind charge `DispenseConfig` position: 1 block out.
    fn charge_spawn_position(ctx: &DispenseContext<'_>) -> Vector3<f64> {
        ctx.position.to_centered_f64().add(&to_normal(ctx.facing))
    }

    fn launch_thrown(
        thrown: &ThrownItemEntity,
        direction: Vector3<f64>,
        power: f64,
        uncertainty: f64,
    ) {
        thrown.set_velocity(direction.x, direction.y, direction.z, power, uncertainty);
    }

    fn play_dispense_effects(ctx: &DispenseContext<'_>, sound_event: WorldEvent) {
        ctx.world.sync_world_event(sound_event, *ctx.position, 0);
        ctx.world.sync_world_event(
            WorldEvent::ParticlesShootSmoke,
            *ctx.position,
            to_data3d(ctx.facing),
        );
    }

    fn fire_arrow(ctx: &DispenseContext<'_>, projectile: &ItemStack, direction: Vector3<f64>) {
        let arrow_entity = Entity::new(
            ctx.world.clone(),
            Self::projectile_spawn_position(ctx),
            ArrowEntity::entity_type_for_item(projectile.item),
        );
        let arrow =
            ArrowEntity::new_with_item(arrow_entity, None, projectile, ArrowPickup::Allowed);
        arrow.apply_on_projectile_spawned(projectile);

        arrow.set_velocity(
            direction.x,
            direction.y,
            direction.z,
            Self::DEFAULT_PROJECTILE_POWER,
            Self::DEFAULT_PROJECTILE_UNCERTAINTY,
        );

        ctx.world.spawn_entity(Arc::new(arrow));
    }

    fn target_position(ctx: &DispenseContext<'_>) -> BlockPos {
        let facing = to_normal(ctx.facing);
        ctx.position.offset(Vector3::new(
            facing.x as i32,
            facing.y as i32,
            facing.z as i32,
        ))
    }

    fn dispense_boat(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) -> bool {
        let target = Self::target_position(ctx);
        let is_water = |id: u16| Fluid::same_fluid_type(id, Fluid::WATER.id);

        let height = if is_water(ctx.world.get_fluid(&target).id) {
            1.0
        } else if ctx.world.get_block_state(&target).is_air()
            && is_water(ctx.world.get_fluid(&target.down()).id)
        {
            0.0
        } else {
            return false;
        };

        // Vanilla `BoatDispenseItemBehavior.execute`.
        let entity_type = BoatItem::item_to_entity(item.item);
        let facing = to_normal(ctx.facing);
        let outside = f64::from(entity_type.dimension[0]).mul_add(0.5, 0.5625);
        let center = ctx.position.to_centered_f64();
        let spawn_pos = Vector3::new(
            facing.x.mul_add(outside, center.x),
            facing.y.mul_add(1.125, center.y) + height,
            facing.z.mul_add(outside, center.z),
        );

        if let DispenseAnswer::Approved(approved) =
            Self::ask(ctx, dispenser, item.copy_with_count(1), spawn_pos)
        {
            let entity = Entity::new(ctx.world.clone(), approved.velocity, entity_type);
            entity.set_rotation(facing.x.atan2(facing.z) as f32 * 57.295_776, 0.0);
            let boat = Arc::new(BoatEntity::new(entity));
            crate::item::items::spawn_egg::apply_entity_variant(item, boat.as_ref(), None);
            ctx.world.spawn_entity(boat);
            if approved.consume {
                item.decrement(1);
            }
        }

        Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
        true
    }

    fn dispense_armor_stand(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) {
        let velocity = Vector3::new(0.0, 0.0, 0.0);
        if let DispenseAnswer::Approved(approved) =
            Self::ask(ctx, dispenser, item.copy_with_count(1), velocity)
        {
            let spawn_pos = Self::target_position(ctx).to_f64();
            let facing = to_normal(ctx.facing);
            let entity = Entity::new(ctx.world.clone(), spawn_pos, &EntityType::ARMOR_STAND);
            entity.set_rotation(facing.x.atan2(facing.z) as f32 * 57.295_776, 0.0);

            let armor_stand = Arc::new(ArmorStandEntity::new(entity));
            crate::item::items::spawn_egg::apply_entity_variant(
                &approved.item,
                armor_stand.as_ref(),
                None,
            );
            ctx.world.spawn_entity(armor_stand);
            if approved.consume {
                item.decrement(1);
            }
        }

        Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
    }

    fn dispense_sulfur_cube_block(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) -> bool {
        if !Self::ask_front(ctx, dispenser, item).is_approved() {
            return false;
        }
        let target_box = BoundingBox::from_block(&Self::target_position(ctx));
        for entity in ctx.world.get_entities_at_box(&target_box) {
            let Some(sulfur_cube) = entity.cast_any().downcast_ref::<SulfurCubeEntity>() else {
                continue;
            };
            if sulfur_cube.equip_item(item) {
                item.decrement(1);
                return true;
            }
        }
        false
    }

    fn dispense_tnt(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) {
        // Vanilla keeps the item and plays the fail click when TNT is disabled.
        if !ctx.world.level_info.load().game_rules.tnt_explodes {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail);
            return;
        }

        if Self::dispense_sulfur_cube_block(ctx, dispenser, item) {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
            return;
        }

        let target = Self::target_position(ctx);
        let tnt = TNTEntity::primed(ctx.world, &target, TNTEntity::DEFAULT_FUSE, None);
        let spawn_pos = tnt.get_entity().pos.load();
        if let DispenseAnswer::Approved(approved) =
            Self::ask(ctx, dispenser, item.copy_with_count(1), spawn_pos)
        {
            let spawn_pos = approved.velocity;
            tnt.get_entity().set_pos(spawn_pos);
            ctx.world.spawn_entity(tnt);
            ctx.world
                .play_sound(Sound::EntityTntPrimed, SoundCategory::Blocks, &spawn_pos);
            ctx.world.emit_game_event(
                GameEvent::EntityPlace.name(),
                spawn_pos.to_block_pos().to_centered_f64(),
            );
            if approved.consume {
                item.decrement(1);
            }
        }

        Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
    }

    fn dispense_spawn_egg(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) {
        let velocity = Vector3::new(0.0, 0.0, 0.0);
        if let DispenseAnswer::Approved(approved) =
            Self::ask(ctx, dispenser, item.copy_with_count(1), velocity)
            && let Some(entity_type) =
                crate::item::items::spawn_egg::entity_type_from_spawn_egg_stack(&approved.item)
        {
            let spawn_pos = Self::target_position(ctx).to_f64();

            let mob = from_type(entity_type, spawn_pos, ctx.world, Uuid::new_v4());
            let yaw = wrap_degrees(rng().random::<f32>() * 360.0) % 360.0;
            mob.get_entity().set_rotation(yaw, 0.0);
            // A dispenser has no acting player, matching vanilla's null `user` for this source.
            prepare_egg_mob(
                &approved.item,
                &mob,
                ctx.world,
                crate::entity::mob::spawn::EntitySpawnReason::Dispenser,
                None,
            );

            // Vanilla SpawnEggItemBehavior keeps the egg when nothing spawned.
            if ctx
                .world
                .spawn_creature(mob, CreatureSpawnReason::DispenseEgg, None)
                && approved.consume
            {
                item.decrement(1);
            }
        }

        Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
    }

    fn dispense_snowball(ctx: &DispenseContext<'_>, direction: Vector3<f64>) {
        let entity = Entity::new(
            ctx.world.clone(),
            Self::projectile_spawn_position(ctx),
            &EntityType::SNOWBALL,
        );
        let snowball = SnowballEntity::new(entity);
        Self::launch_thrown(
            &snowball.thrown,
            direction,
            Self::DEFAULT_PROJECTILE_POWER,
            Self::DEFAULT_PROJECTILE_UNCERTAINTY,
        );
        ctx.world.spawn_entity(Arc::new(snowball));
    }

    fn dispense_egg(ctx: &DispenseContext<'_>, projectile: ItemStack, direction: Vector3<f64>) {
        let entity = Entity::new(
            ctx.world.clone(),
            Self::projectile_spawn_position(ctx),
            &EntityType::EGG,
        );
        let egg = EggEntity::new(entity);
        egg.set_item_stack(projectile);
        Self::launch_thrown(
            &egg.thrown,
            direction,
            Self::DEFAULT_PROJECTILE_POWER,
            Self::DEFAULT_PROJECTILE_UNCERTAINTY,
        );
        ctx.world.spawn_entity(Arc::new(egg));
    }

    fn dispense_splash_potion(
        ctx: &DispenseContext<'_>,
        projectile: ItemStack,
        direction: Vector3<f64>,
    ) {
        let entity = Entity::new(
            ctx.world.clone(),
            Self::projectile_spawn_position(ctx),
            &EntityType::SPLASH_POTION,
        );
        let potion = SplashPotionEntity::new(entity);
        potion.set_item_stack(projectile);
        Self::launch_thrown(
            &potion.thrown,
            direction,
            Self::POTION_PROJECTILE_POWER,
            Self::POTION_PROJECTILE_UNCERTAINTY,
        );
        ctx.world.spawn_entity(Arc::new(potion));
    }

    fn dispense_lingering_potion(
        ctx: &DispenseContext<'_>,
        projectile: ItemStack,
        direction: Vector3<f64>,
    ) {
        let entity = Entity::new(
            ctx.world.clone(),
            Self::projectile_spawn_position(ctx),
            &EntityType::LINGERING_POTION,
        );
        let potion = LingeringPotionEntity::new(entity);
        potion.set_item_stack(projectile);
        Self::launch_thrown(
            &potion.thrown,
            direction,
            Self::POTION_PROJECTILE_POWER,
            Self::POTION_PROJECTILE_UNCERTAINTY,
        );
        ctx.world.spawn_entity(Arc::new(potion));
    }

    fn dispense_fire_charge(ctx: &DispenseContext<'_>, direction: Vector3<f64>) {
        let entity = Entity::new(
            ctx.world.clone(),
            Self::charge_spawn_position(ctx),
            &EntityType::SMALL_FIREBALL,
        );
        let fireball = SmallFireballEntity::new(entity);
        let direction = direction.normalize();
        let dir = Vector3::new(
            triangle(&mut rng(), direction.x, 0.114_850_000_000_000_01),
            triangle(&mut rng(), direction.y, 0.114_850_000_000_000_01),
            triangle(&mut rng(), direction.z, 0.114_850_000_000_000_01),
        )
        .normalize();
        fireball.thrown.assign_directional_movement(dir);
        ctx.world.spawn_entity(Arc::new(fireball));
    }

    fn dispense_wind_charge(ctx: &DispenseContext<'_>, direction: Vector3<f64>) {
        let entity = Entity::new(
            ctx.world.clone(),
            Self::charge_spawn_position(ctx),
            &EntityType::WIND_CHARGE,
        );
        let thrown = ThrownItemEntity {
            entity,
            owner: ProjectileOwner::none(),
            gravity: WIND_CHARGE_GRAVITY,
        };
        Self::launch_thrown(
            &thrown,
            direction,
            Self::FIREBALL_PROJECTILE_POWER,
            Self::FIREBALL_PROJECTILE_UNCERTAINTY,
        );
        ctx.world
            .spawn_entity(Arc::new(WindChargeEntity::new_normal(thrown)));
    }

    fn dispense_firework_rocket(
        ctx: &DispenseContext<'_>,
        projectile: ItemStack,
        direction: Vector3<f64>,
    ) {
        let facing = to_normal(ctx.facing);
        // Vanilla `getEntityJustOutsideOfBlockPos`.
        let position = ctx
            .position
            .to_centered_f64()
            .add(&(facing * 0.500_009_999_999_747_4));
        let entity = Entity::new(ctx.world.clone(), position, &EntityType::FIREWORK_ROCKET);
        let rocket = FireworkRocketEntity::new_with_stack(entity, projectile);
        rocket.set_shot_at_angle(true);

        // `FireworkRocketEntity` does not expose its inner projectile, so replicate
        // `ThrownItemEntity::set_velocity` here.
        let deviation = 0.017_227_5 * Self::FIREWORK_PROJECTILE_UNCERTAINTY;
        let velocity = direction
            .normalize()
            .add_raw(
                triangle(&mut rng(), 0.0, deviation),
                triangle(&mut rng(), 0.0, deviation),
                triangle(&mut rng(), 0.0, deviation),
            )
            .multiply(
                Self::FIREWORK_PROJECTILE_POWER,
                Self::FIREWORK_PROJECTILE_POWER,
                Self::FIREWORK_PROJECTILE_POWER,
            );
        let rocket_entity = rocket.get_entity();
        rocket_entity.set_velocity(velocity);
        rocket_entity.set_rotation(
            velocity.x.atan2(velocity.z) as f32 * 57.295_776,
            velocity.y.atan2(velocity.horizontal_length()) as f32 * 57.295_776,
        );

        ctx.world.spawn_entity(Arc::new(rocket));
    }

    fn dispense_empty_bucket(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) {
        let front = Self::target_position(ctx);
        if bucket_for_pickup(ctx.world, front).is_none() {
            Self::drop_item(ctx, dispenser, item);
            return;
        }

        if Self::ask_front(ctx, dispenser, item).is_approved()
            && let Some(filled) = try_pickup_fluid_at(ctx.world, front)
        {
            Self::consume_with_remainder(ctx, dispenser, item, ItemStack::new(1, filled));
        }
        Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
    }

    /// Places `stack` into the first empty slot, returning it back if every slot is occupied.
    /// The slot currently being dispensed from still holds its pre-dispense stack, so it is
    /// never considered free.
    fn add_to_first_free_slot(
        dispenser: &DispenserBlockEntity,
        stack: ItemStack,
    ) -> Option<ItemStack> {
        let mut items = dispenser
            .items
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in items.iter_mut() {
            if slot.is_empty() {
                *slot = stack;
                dispenser.mark_dirty();
                return None;
            }
        }
        Some(stack)
    }

    fn dispense_filled_bucket(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) {
        let direction = ctx.facing.to_block_direction();
        let mut answer = None;
        let mut emptied =
            dispense_filled_bucket_at(ctx.world, *ctx.position, direction, item, |_| {
                // Paper only asks about buckets with a fluid or powder snow.
                if item.item == &Item::SULFUR_CUBE_BUCKET {
                    return true;
                }
                let given = answer.insert(Self::ask_front(ctx, dispenser, item));
                matches!(given, DispenseAnswer::Approved(approved) if approved.consume)
            });
        match answer {
            Some(DispenseAnswer::Refused | DispenseAnswer::Replaced) => {
                Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
                return;
            }
            Some(DispenseAnswer::Approved(approved)) if !approved.consume => {
                emptied = dispense_filled_bucket_at(
                    ctx.world,
                    *ctx.position,
                    direction,
                    &approved.item,
                    |_| true,
                );
            }
            _ => {}
        }

        if emptied {
            Self::consume_with_remainder(ctx, dispenser, item, ItemStack::new(1, &Item::BUCKET));
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
        } else {
            Self::drop_item(ctx, dispenser, item);
        }
    }

    fn try_ignite_explosive_entities(world: &Arc<World>, pos: &BlockPos) -> bool {
        let target_box = BoundingBox::from_block(pos);
        for entity in world.get_entities_at_box(&target_box) {
            let Some(sulfur_cube) = entity.cast_any().downcast_ref::<SulfurCubeEntity>() else {
                continue;
            };
            if sulfur_cube.can_explode() {
                sulfur_cube.prime_time(false);
                return true;
            }
        }
        false
    }

    fn dispense_flint_and_steel(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) {
        if !Self::ask_front(ctx, dispenser, item).is_approved() {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail);
            return;
        }

        let front = Self::target_position(ctx);
        let front_block = ctx.world.get_block(&front);

        let ignited = if Self::try_ignite_explosive_entities(ctx.world, &front) {
            true
        } else if front_block == &Block::TNT {
            TNTBlock::prime_by_block(
                ctx.world,
                &front,
                TNTPrimeCause::Dispenser,
                None,
                Some(*ctx.position),
            )
        } else {
            Ignition::ignite_block(
                |world: Arc<World>, pos: BlockPos, new_state_id: BlockStateId| {
                    world.set_block_state(&pos, new_state_id, BlockFlags::NOTIFY_ALL);
                },
                |world, pos| {
                    BlockIgniteEvent::by_block(
                        world,
                        pos,
                        *ctx.position,
                        IgniteCause::FlintAndSteel,
                    )
                },
                None,
                ctx.world,
                front,
                front,
                front_block,
            ) == IgnitionResult::Ignited
        };

        if ignited {
            // `damage_item` already consumes the tool from the stack when it breaks.
            let _ = item.damage_item(1);
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
        } else {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail);
        }
    }

    fn dispense_bone_meal(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) {
        if !Self::ask_front(ctx, dispenser, item).is_approved() {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail);
            return;
        }

        let target = Self::target_position(ctx);
        let (grown, _) = ctx
            .world
            .grow_with_plugins(target, &GrowthCause::Dispenser, || {
                BoneMealItem::grow_crop(item, ctx.world, &target)
                    || BoneMealItem::grow_water_plant(item, ctx.world, &target, None)
            });
        if grown {
            ctx.world
                .sync_world_event(WorldEvent::ParticlesAndSoundPlantGrowth, target, 15);
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
        } else {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail);
        }
    }

    fn dispense_brush(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) {
        let target_box = BoundingBox::from_block(&Self::target_position(ctx));
        let mut armadillos = ctx.world.get_entities_at_box(&target_box);
        armadillos
            .retain(|entity| entity.cast_any().is::<ArmadilloEntity>() && !entity.is_spectator());
        let brushed = armadillos.first().is_some_and(|first| {
            Self::ask_equip(ctx, dispenser, item.clone(), first).is_approved()
        }) && armadillos
            .iter()
            .filter_map(|entity| entity.cast_any().downcast_ref::<ArmadilloEntity>())
            .any(|armadillo| armadillo.brush_off_scute(None, item));
        if brushed {
            let _ = item.damage_item(BRUSH_DURABILITY_COST);
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
        } else {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail);
        }
    }

    fn dispense_chest(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) {
        let target_box = BoundingBox::from_block(&Self::target_position(ctx));
        for entity in ctx.world.get_entities_at_box(&target_box) {
            let mut answer = None;
            let equipped = try_equip_dispenser_chest(entity.as_ref(), &mut || {
                let chest = item.copy_with_count(1);
                answer
                    .insert(Self::ask_equip(ctx, dispenser, chest, &entity))
                    .is_approved()
            });
            match answer {
                None => {}
                Some(DispenseAnswer::Approved(approved)) => {
                    if equipped && approved.consume {
                        item.decrement(1);
                    }
                    Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
                    return;
                }
                Some(DispenseAnswer::Refused | DispenseAnswer::Replaced) => {
                    Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail);
                    return;
                }
            }
        }
        Self::drop_item(ctx, dispenser, item);
    }

    fn dispense_honeycomb(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) {
        let front = Self::target_position(ctx);
        let front_block = ctx.world.get_block(&front);

        if get_waxed(front_block.id).is_none() {
            Self::drop_item(ctx, dispenser, item);
        } else if Self::ask_front(ctx, dispenser, item).is_approved()
            && try_wax_block(ctx.world, None, front, ctx.world.get_block(&front))
        {
            item.decrement(1);
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
        } else {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail);
        }
    }

    /// Vanilla `MinecartDispenseItemBehavior.execute`.
    fn dispense_minecart(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
        kind: MinecartType,
    ) -> bool {
        let shape_at = |pos: &BlockPos| {
            let (block, state_id) = ctx.world.get_block_and_state_id(pos);
            rails_tag_shape(block, state_id)
        };

        let target = Self::target_position(ctx);
        let height = if let Some(shape) = shape_at(&target) {
            if shape.is_ascending() { 0.6 } else { 0.1 }
        } else if ctx.world.get_block_state(&target).is_air()
            && let Some(shape) = shape_at(&target.down())
        {
            if shape.is_ascending() && ctx.facing != Facing::Down {
                -0.4
            } else {
                -0.9
            }
        } else {
            return false;
        };

        let normal = to_normal(ctx.facing);
        let center = ctx.position.to_centered_f64();
        let spawn_pos = Vector3::new(
            normal.x.mul_add(1.125, center.x),
            f64::from(ctx.position.0.y) + normal.y + height,
            normal.z.mul_add(1.125, center.z),
        );

        if let DispenseAnswer::Approved(approved) =
            Self::ask(ctx, dispenser, item.copy_with_count(1), spawn_pos)
        {
            let minecart = Arc::new(AbstractMinecart::create(
                ctx.world.clone(),
                approved.velocity,
                kind,
                &approved.item,
                None,
            ));
            ctx.world.spawn_entity(minecart);
            if approved.consume {
                item.decrement(1);
            }
        }

        Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
        true
    }

    fn dispense_shears(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) {
        let velocity = Vector3::new(0.0, 0.0, 0.0);
        if Self::ask(ctx, dispenser, item.clone(), velocity).is_approved()
            && (Self::shear_beehive(ctx, item) || Self::shear_entity_in_front(ctx, item))
        {
            // `damage_item` already consumes the tool from the stack when it breaks.
            let _ = item.damage_item(1);
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
        } else {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail);
        }
    }

    fn shear_beehive(ctx: &DispenseContext<'_>, tool: &ItemStack) -> bool {
        const FULL_HONEY_LEVEL: u8 = 5;

        let target = Self::target_position(ctx);
        let (block, state_id) = ctx.world.get_block_and_state_id(&target);
        if !block.has_tag(&tag::Block::MINECRAFT_BEEHIVES) {
            return false;
        }

        let mut props = BeeNestLikeProperties::from_state_id(state_id);
        if props.honey_level < FULL_HONEY_LEVEL {
            return false;
        }

        ctx.world
            .play_block_sound(Sound::BlockBeehiveShear, SoundCategory::Blocks, target);
        if let Some(table) = ctx.world.get_loot_table("minecraft:harvest/beehive") {
            let params = crate::world::loot::LootContextParameters {
                world: Some(ctx.world),
                position: Some(target.to_f64()),
                block_state: Some(pumpkin_data::BlockState::from_id(state_id)),
                tool: Some(tool.clone()),
                ..Default::default()
            };
            for stack in
                crate::world::loot::generate_loot_from_handle(&table, rand::random(), &params)
            {
                Self::drop_at(ctx.world, target.to_centered_f64(), stack);
            }
        }

        props.honey_level = 0;
        ctx.world
            .set_block_state(&target, props.to_state_id(block), BlockFlags::NOTIFY_ALL);

        true
    }

    fn shear_entity_in_front(ctx: &DispenseContext<'_>, tool: &ItemStack) -> bool {
        let target = Self::target_position(ctx);
        let target_box = BoundingBox::from_block(&target);

        // `getEntitiesOfClass(Entity.class, new AABB(pos), NO_SPECTATORS)`: players included, so
        // a player holding leads in front of the dispenser has them cut.
        for entity in ctx.world.get_all_at_box(&target_box) {
            if entity.is_spectator() {
                continue;
            }

            match entity
                .get_entity()
                .shear_off_all_leash_connections(entity.as_ref(), None)
            {
                Some(true) => return true,
                Some(false) => continue,
                None => {}
            }

            // Vanilla `LivingEntity.isAlive` also needs health left, so mobs in their death animation are skipped.
            if !entity.get_entity().is_alive()
                || entity
                    .get_living_entity()
                    .is_some_and(|living| living.health.load() <= 0.0)
            {
                continue;
            }
            let Some(shearable) = entity.get_mob().and_then(Mob::as_shearable) else {
                continue;
            };
            if !shearable.ready_for_shearing() {
                continue;
            }

            let mut drops = shearable.shearing_drops(tool);
            if ctx.world.has_plugin_handlers::<BlockShearEntityEvent>()
                && let Some(event) = ctx.world.plugin_event(|| BlockShearEntityEvent {
                    block_pos: *ctx.position,
                    world: ctx.world.clone(),
                    entity_id: entity.get_entity().entity_id,
                    item: tool.clone(),
                    drops: std::mem::take(&mut drops),
                    cancelled: false,
                })
            {
                if event.cancelled {
                    continue;
                }
                drops = event.drops;
            }

            if !shearable.shear(SoundCategory::Blocks, drops) {
                continue;
            }
            ctx.world
                .emit_game_event(GameEvent::Shear.name(), target.to_centered_f64());
            return true;
        }

        false
    }

    fn dispense_glass_bottle(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) {
        const FULL_HONEY_LEVEL: u8 = 5;

        if !Self::ask_front(ctx, dispenser, item).is_approved() {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail);
            return;
        }

        let target = Self::target_position(ctx);
        let (block, state_id) = ctx.world.get_block_and_state_id(&target);

        let filled = if block.has_tag(&tag::Block::MINECRAFT_BEEHIVES)
            && BeeNestLikeProperties::from_state_id(state_id).honey_level >= FULL_HONEY_LEVEL
        {
            let mut props = BeeNestLikeProperties::from_state_id(state_id);
            props.honey_level = 0;
            ctx.world
                .set_block_state(&target, props.to_state_id(block), BlockFlags::NOTIFY_ALL);
            ItemStack::new(1, &Item::HONEY_BOTTLE)
        } else if ctx.world.get_fluid(&target).matches_type(&Fluid::WATER) {
            water_bottle()
        } else {
            Self::drop_item_with_sound(ctx, dispenser, item, WorldEvent::SoundDispenserFail);
            return;
        };
        Self::consume_with_remainder(ctx, dispenser, item, filled);
        Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
    }

    fn dispense_water_bottle(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) -> bool {
        let target = Self::target_position(ctx);
        if !ctx
            .world
            .get_block(&target)
            .has_tag(&tag::Block::MINECRAFT_CONVERTIBLE_TO_MUD)
        {
            return false;
        }
        if !Self::ask_front(ctx, dispenser, item).is_approved() {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
            return true;
        }

        ctx.world.spawn_particle(
            target.to_centered_f64(),
            Vector3::new(0.5, 0.5, 0.5),
            1.0,
            5,
            Particle::Splash,
        );
        ctx.world
            .play_block_sound(Sound::ItemBottleEmpty, SoundCategory::Blocks, *ctx.position);
        ctx.world
            .emit_game_event(GameEvent::FluidPlace.name(), ctx.position.to_centered_f64());
        ctx.world
            .set_block_state(&target, Block::MUD.default_state.id, BlockFlags::NOTIFY_ALL);

        Self::consume_with_remainder(ctx, dispenser, item, ItemStack::new(1, &Item::GLASS_BOTTLE));
        Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
        true
    }

    fn dispense_glowstone(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) -> Option<bool> {
        const MAX_CHARGES: u8 = 4;

        let target = Self::target_position(ctx);
        let (block, state_id) = ctx.world.get_block_and_state_id(&target);
        if block != &Block::RESPAWN_ANCHOR {
            return None;
        }

        let mut props = RespawnAnchorLikeProperties::from_state_id(state_id);
        if props.charges >= MAX_CHARGES || !Self::ask_front(ctx, dispenser, item).is_approved() {
            return Some(false);
        }

        props.charges += 1;
        let _ = item.split(1);
        ctx.world
            .set_block_state(&target, props.to_state_id(block), BlockFlags::NOTIFY_ALL);
        ctx.world.play_block_sound(
            Sound::BlockRespawnAnchorCharge,
            SoundCategory::Blocks,
            target,
        );

        Some(true)
    }

    fn dispense_experience_bottle(
        ctx: &DispenseContext<'_>,
        projectile: ItemStack,
        direction: Vector3<f64>,
    ) {
        let entity = Entity::new(
            ctx.world.clone(),
            Self::projectile_spawn_position(ctx),
            &EntityType::EXPERIENCE_BOTTLE,
        );
        let bottle = ExperienceBottleEntity::new(entity);
        bottle.set_item_stack(projectile);
        Self::launch_thrown(
            &bottle.thrown,
            direction,
            Self::POTION_PROJECTILE_POWER,
            Self::POTION_PROJECTILE_UNCERTAINTY,
        );
        ctx.world.spawn_entity(Arc::new(bottle));
    }

    fn dispense_mob_head(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
        block: &'static Block,
    ) {
        if !Self::ask_front(ctx, dispenser, item).is_approved() {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail);
            return;
        }

        let target = Self::target_position(ctx);

        let summons_mob = ctx.world.get_block_state(&target).is_air()
            && if block == &Block::WITHER_SKELETON_SKULL {
                find_wither_pattern(ctx.world, &target).is_some()
            } else {
                can_spawn_golem(ctx.world, &target)
            };

        if summons_mob {
            let state_id = if block == &Block::WITHER_SKELETON_SKULL {
                let mut props = SkeletonSkullLikeProperties::default(block);
                props.rotation = to_rotation16(ctx.facing);
                props.to_state_id(block)
            } else {
                block.default_state.id
            };

            let _ = item.split(1);
            ctx.world
                .set_block_state(&target, state_id, BlockFlags::NOTIFY_ALL);
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
        } else if Self::dispense_equipment(ctx, dispenser, item) {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);
        } else {
            Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserFail);
        }
    }

    fn dispense_shulker_box(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) -> bool {
        let DispenseAnswer::Approved(approved) = Self::ask_front(ctx, dispenser, item) else {
            return false;
        };
        let Some(block) = Block::from_item_id(approved.item.item.id) else {
            return false;
        };

        let target = Self::target_position(ctx);
        if !ctx.world.get_block_state(&target).replaceable() {
            return false;
        }

        let mut props = EndRodLikeProperties::default(block);
        props.facing = if ctx.world.get_block_state(&target.down()).is_air() {
            ctx.facing
        } else {
            Facing::Up
        };

        item.decrement(1);
        ctx.world
            .set_block_state(&target, props.to_state_id(block), BlockFlags::NOTIFY_ALL);
        if let Some(block_entity) = ctx.world.get_block_entity(&target) {
            block_entity.apply_item_components(&approved.item);
            // The components may fill a container after it was added: sleepers look again.
            crate::block::entities::stamp_contents(target);
        }
        Self::play_dispense_effects(ctx, WorldEvent::SoundDispenserDispense);

        true
    }

    fn dispense_equipment(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) -> bool {
        let (slot, allowed_entities, equip_sound) = {
            let Some(equippable) = item.get_data_component::<EquippableImpl>() else {
                return false;
            };
            if !equippable.dispensable {
                return false;
            }
            (
                equippable.slot,
                equippable.allowed_entities.clone(),
                equippable.equip_sound.clone(),
            )
        };

        let target_box = BoundingBox::from_block(&Self::target_position(ctx));
        // Vanilla `getEntitiesOfClass(LivingEntity.class, ...)`.getFirst(): players and mobs in
        // one entity section order.
        for entity in ctx.world.get_all_at_box(&target_box) {
            let Some(living) = entity.get_living_entity() else {
                continue;
            };
            if !living.is_alive()
                || entity.is_spectator()
                || !is_allowed_entity(allowed_entities.as_ref(), entity.get_entity().entity_type)
                || entity.get_mob().is_some_and(|mob| {
                    !mob.can_use_slot(slot) || !mob.can_dispenser_equip_into_slot(slot)
                })
            {
                continue;
            }

            let is_free = living
                .entity_equipment
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(slot)
                .is_empty();
            if !is_free {
                continue;
            }

            let approved = match Self::ask_equip(ctx, dispenser, item.copy_with_count(1), &entity) {
                DispenseAnswer::Approved(approved) => approved,
                DispenseAnswer::Refused => return false,
                DispenseAnswer::Replaced => return true,
            };
            let stack = approved.item;
            living
                .entity_equipment
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .put(slot, stack.clone());
            if approved.consume {
                item.decrement(1);
            }

            living.send_equipment_changes(&[(slot.clone(), stack)]);
            let pos = entity.get_entity().pos.load();
            ctx.world.emit_game_event(GameEvent::Equip.name(), pos);
            if let Some(mob) = entity.get_mob() {
                let mob_entity = mob.get_mob_entity();
                mob_entity.set_guaranteed_drop(slot);
                mob_entity
                    .persistence_required
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                match mob.get_equip_sound(slot) {
                    Some(sound) => ctx.world.play_sound(sound, SoundCategory::Neutral, &pos),
                    None => ctx
                        .world
                        .play_sound_event(&equip_sound, SoundCategory::Blocks, &pos),
                }
            } else {
                ctx.world
                    .play_sound_event(&equip_sound, SoundCategory::Blocks, &pos);
            }

            return true;
        }

        false
    }

    fn consume_with_remainder(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
        remainder: ItemStack,
    ) {
        item.decrement(1);
        if item.is_empty() {
            *item = remainder;
        } else if let Some(rest) = Self::add_to_first_free_slot(dispenser, remainder) {
            Self::eject_item(ctx, rest, eject_velocity(ctx.facing));
        }
    }

    fn drop_at(world: &Arc<World>, position: Vector3<f64>, stack: ItemStack) {
        let entity = Entity::new(world.clone(), position, &EntityType::ITEM);
        world.spawn_entity(Arc::new(ItemEntity::new(entity, stack)));
    }

    fn drop_item(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
    ) {
        Self::drop_item_with_sound(ctx, dispenser, item, WorldEvent::SoundDispenserDispense);
    }

    /// Paper's `DefaultDispenseItemBehavior.execute`.
    fn drop_item_with_sound(
        ctx: &DispenseContext<'_>,
        dispenser: &DispenserBlockEntity,
        item: &mut ItemStack,
        sound: WorldEvent,
    ) {
        if !item.is_empty() {
            let dropped = item.split(1);
            // The dispenser is already without the item when plugins look at it or break it.
            if let Some(slot) = ctx.slot {
                slot.leave(item);
            }
            let velocity = eject_velocity(ctx.facing);
            match ctx.world.plugin_event(|| {
                BlockDispenseEvent::new(ctx.world.clone(), *ctx.position, dropped.clone(), velocity)
            }) {
                None => Self::eject_item(ctx, dropped, velocity),
                Some(event) if event.cancelled => item.increment(1),
                Some(event) if event.item.item == dropped.item => {
                    Self::eject_item(ctx, event.item, event.velocity);
                }
                Some(mut event) => {
                    item.increment(1);
                    if DispenseBehaviour::of(&event.item) == DispenseBehaviour::Default {
                        Self::eject_item(ctx, event.item, event.velocity);
                    } else {
                        Self::dispense_replacement(ctx, dispenser, &mut event.item);
                    }
                }
            }
        }
        Self::play_dispense_effects(ctx, sound);
    }

    fn eject_item(ctx: &DispenseContext<'_>, stack: ItemStack, velocity: Vector3<f64>) {
        if stack.is_empty() {
            return;
        }
        let entity = Entity::new(
            ctx.world.clone(),
            eject_position(ctx.position, ctx.facing),
            &EntityType::ITEM,
        );
        let item_entity = Arc::new(ItemEntity::new_with_velocity(entity, stack, velocity, 40));
        ctx.world.spawn_entity(item_entity);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::ageable::AgeableMob;
    use crate::entity::ai::test_support::world;
    use crate::entity::mob::skeleton::bogged::BoggedSkeletonEntity;
    use crate::entity::passive::abstract_horse::AbstractHorse;
    use crate::entity::passive::copper_golem::CopperGolemEntity;
    use crate::entity::passive::copper_golem::EQUIPMENT_SLOT_ANTENNA;
    use crate::entity::passive::donkey::DonkeyEntity;
    use crate::entity::passive::snow_golem::SnowGolemEntity;
    use crate::entity::shearable::Shearable;
    use pumpkin_data::data_component_impl::SulfurCubeContentImpl;

    #[test]
    fn slot_keeps_what_others_did_while_a_plugin_was_asked() {
        let dispenser = DispenserBlockEntity::new(BlockPos::new(0, 64, 0));
        dispenser.set_stack(0, ItemStack::new(3, &Item::STICK));
        let slot = DispensedSlot {
            dispenser: &dispenser,
            index: 0,
            left: RefCell::new(ItemStack::new(5, &Item::STICK)),
        };
        slot.leave(&ItemStack::new(4, &Item::STICK));
        assert_eq!(dispenser.get_stack(0).item_count, 2);

        dispenser.set_stack(0, ItemStack::new(1, &Item::DIAMOND));
        slot.leave(&ItemStack::new(3, &Item::STICK));
        assert!(
            dispenser
                .get_stack(0)
                .are_equal(&ItemStack::new(1, &Item::DIAMOND))
        );
    }

    #[tokio::test]
    async fn dispenser_cuts_leash_connections_before_shearing_the_pumpkin()
    -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let golem = SnowGolemEntity::new(Entity::new(
            world.clone(),
            Vector3::new(1.5, 64.0, 0.5),
            &EntityType::SNOW_GOLEM,
        ));
        let holder = SnowGolemEntity::new(Entity::new(
            world.clone(),
            Vector3::new(8.5, 64.0, 0.5),
            &EntityType::SNOW_GOLEM,
        ));
        let attached = SnowGolemEntity::new(Entity::new(
            world.clone(),
            Vector3::new(10.5, 64.0, 0.5),
            &EntityType::SNOW_GOLEM,
        ));
        let outside = SnowGolemEntity::new(Entity::new(
            world.clone(),
            Vector3::new(17.9, 64.0, 0.5),
            &EntityType::SNOW_GOLEM,
        ));
        world.spawn_entity(golem.clone());
        world.spawn_entity(holder.clone());
        world.spawn_entity(attached.clone());
        world.spawn_entity(outside.clone());
        golem
            .get_entity()
            .attach_leash(&(holder as Arc<dyn EntityBase>));
        let golem_base: Arc<dyn EntityBase> = golem.clone();
        attached.get_entity().attach_leash(&golem_base);
        outside.get_entity().attach_leash(&golem_base);
        let position = BlockPos::new(0, 64, 0);
        let ctx = DispenseContext {
            world: &world,
            position: &position,
            facing: Facing::East,
            slot: None,
            replacements: 0,
        };
        let dispenser = DispenserBlockEntity::new(position);
        let mut shears = ItemStack::new(1, &Item::SHEARS);
        DispenserBlock::dispense_shears(&ctx, &dispenser, &mut shears);
        assert!(golem.has_pumpkin());
        assert!(golem.get_entity().get_leash_holder().is_none());
        assert!(attached.get_entity().get_leash_holder().is_none());
        assert!(outside.get_entity().get_leash_holder().is_some());
        assert_eq!(shears.get_damage(), 1);
        let leads: usize = world
            .entities
            .load()
            .iter()
            .filter_map(|entity| entity.cast_any().downcast_ref::<ItemEntity>())
            .map(|item| {
                let stack = item.get_item_stack().lock().unwrap();
                if stack.item == &Item::LEAD {
                    usize::from(stack.item_count)
                } else {
                    0
                }
            })
            .sum();
        assert_eq!(leads, 2);
        DispenserBlock::dispense_shears(&ctx, &dispenser, &mut shears);
        assert!(!golem.has_pumpkin());
        assert_eq!(shears.get_damage(), 2);
        world.level.shutdown().await;
        Ok(())
    }

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn fire_dispenser(
        world: &Arc<World>,
        pos: BlockPos,
        facing: Facing,
        stack: ItemStack,
    ) -> ItemStack {
        let dispenser = DispenserBlockEntity::new(pos);
        dispenser.set_stack(0, stack);
        let mut dispensed = dispenser.get_stack(0);
        let ctx = DispenseContext {
            world,
            position: &pos,
            facing,
            slot: None,
            replacements: 0,
        };
        DispenserBlock::dispense(&ctx, &dispenser, &mut dispensed);
        dispenser.set_stack(0, dispensed);
        dispenser.get_stack(0)
    }

    #[tokio::test]
    async fn dispenser_sulfur_cube_swallows_tnt_primes_with_flint_and_shears() -> TestResult {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let dispenser_pos = BlockPos::new(0, 64, 0);
        let target_pos = BlockPos::new(0, 64, 1);

        let cube = SulfurCubeEntity::new(Entity::new(
            world.clone(),
            target_pos.to_centered_f64(),
            &EntityType::SULFUR_CUBE,
        ));
        cube.set_size(2, true);
        world.spawn_entity(cube.clone());

        // Dispensing TNT into an adult SulfurCube feeds TNT to the cube instead of spawning PrimedTnt
        let remaining_tnt = fire_dispenser(
            &world,
            dispenser_pos,
            Facing::South,
            ItemStack::new(2, &Item::TNT),
        );
        assert_eq!(remaining_tnt.item_count, 1);
        assert!(cube.has_body_item());
        assert!(cube.can_explode());
        let has_primed_tnt = world
            .get_entities_at_box(&BoundingBox::from_block(&target_pos).expand_all(2.0))
            .iter()
            .any(|e| e.get_entity().entity_type == &EntityType::TNT);
        assert!(!has_primed_tnt);

        // Dispensing Shears ejects the body item from the SulfurCube and damages shears by 1
        let remaining_shears = fire_dispenser(
            &world,
            dispenser_pos,
            Facing::South,
            ItemStack::new(1, &Item::SHEARS),
        );
        assert!(!cube.has_body_item());
        assert_eq!(remaining_shears.get_damage(), 1);

        // Dispensing TNT again and then Flint & Steel primes the SulfurCube
        let _ = fire_dispenser(
            &world,
            dispenser_pos,
            Facing::South,
            ItemStack::new(1, &Item::TNT),
        );
        assert!(cube.can_explode());
        let remaining_flint = fire_dispenser(
            &world,
            dispenser_pos,
            Facing::South,
            ItemStack::new(1, &Item::FLINT_AND_STEEL),
        );
        assert!(cube.is_primed());
        assert_eq!(remaining_flint.get_damage(), 1);

        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn dispenser_shears_bogged_copper_golem_snow_golem_and_leash() -> TestResult {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let dispenser_pos = BlockPos::new(10, 64, 0);
        let target_pos = BlockPos::new(10, 64, 1);

        let bogged = BoggedSkeletonEntity::new(Entity::new(
            world.clone(),
            target_pos.to_centered_f64(),
            &EntityType::BOGGED,
        ));
        world.spawn_entity(bogged.clone());
        assert!(!bogged.is_sheared());
        let shears = fire_dispenser(
            &world,
            dispenser_pos,
            Facing::South,
            ItemStack::new(1, &Item::SHEARS),
        );
        assert!(bogged.is_sheared());
        assert_eq!(shears.get_damage(), 1);
        bogged.get_entity().remove();

        let golem = CopperGolemEntity::new(Entity::new(
            world.clone(),
            target_pos.to_centered_f64(),
            &EntityType::COPPER_GOLEM,
        ));
        golem
            .mob_entity
            .set_item_slot(&EQUIPMENT_SLOT_ANTENNA, ItemStack::new(1, &Item::POPPY));
        world.spawn_entity(golem.clone());
        assert!(golem.ready_for_shearing());
        let shears = fire_dispenser(&world, dispenser_pos, Facing::South, shears);
        assert!(!golem.ready_for_shearing());
        assert_eq!(shears.get_damage(), 2);

        // Leash golem to snow golem and verify shears snip the leash first before shearing pumpkin
        let snow_golem = SnowGolemEntity::new(Entity::new(
            world.clone(),
            target_pos.to_centered_f64(),
            &EntityType::SNOW_GOLEM,
        ));
        world.spawn_entity(snow_golem.clone());
        snow_golem.get_entity().attach_leash(&(golem.clone() as _));
        assert!(snow_golem.get_entity().is_leashed());

        let shears = fire_dispenser(&world, dispenser_pos, Facing::South, shears);
        assert!(!snow_golem.get_entity().is_leashed());
        assert!(snow_golem.has_pumpkin());
        assert_eq!(shears.get_damage(), 3);

        let shears = fire_dispenser(&world, dispenser_pos, Facing::South, shears);
        assert!(!snow_golem.has_pumpkin());
        assert_eq!(shears.get_damage(), 4);

        world.level.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn dispenser_chest_brush_colored_eggs_and_sulfur_cube_bucket() -> TestResult {
        let folder = tempfile::tempdir()?;
        let world = world(&folder);
        let dispenser_pos = BlockPos::new(20, 64, 0);
        let target_pos = BlockPos::new(20, 64, 1);

        // Tamed donkey receives chest from dispenser
        let donkey = DonkeyEntity::new(Entity::new(
            world.clone(),
            target_pos.to_centered_f64(),
            &EntityType::DONKEY,
        ));
        donkey.set_tamed(true);
        world.spawn_entity(donkey.clone());
        let remaining_chest = fire_dispenser(
            &world,
            dispenser_pos,
            Facing::South,
            ItemStack::new(2, &Item::CHEST),
        );
        assert!(donkey.has_chest());
        assert_eq!(remaining_chest.item_count, 1);
        donkey.get_entity().remove();

        // Baby armadillo is skipped; adult armadillo is brushed and damages brush by 16
        let baby_armadillo = ArmadilloEntity::new(Entity::new(
            world.clone(),
            target_pos.to_centered_f64(),
            &EntityType::ARMADILLO,
        ));
        baby_armadillo.set_baby(true);
        world.spawn_entity(baby_armadillo.clone());
        let untouched_brush = fire_dispenser(
            &world,
            dispenser_pos,
            Facing::South,
            ItemStack::new(1, &Item::BRUSH),
        );
        assert_eq!(untouched_brush.get_damage(), 0);

        let adult_armadillo = ArmadilloEntity::new(Entity::new(
            world.clone(),
            target_pos.to_centered_f64(),
            &EntityType::ARMADILLO,
        ));
        world.spawn_entity(adult_armadillo.clone());
        let used_brush = fire_dispenser(&world, dispenser_pos, Facing::South, untouched_brush);
        assert_eq!(used_brush.get_damage(), 16);
        baby_armadillo.get_entity().remove();
        adult_armadillo.get_entity().remove();

        // Blue egg launches EggEntity carrying Item::BLUE_EGG
        let remaining_eggs = fire_dispenser(
            &world,
            dispenser_pos,
            Facing::South,
            ItemStack::new(2, &Item::BLUE_EGG),
        );
        assert_eq!(remaining_eggs.item_count, 1);
        let launched_egg = world
            .get_entities_at_box(&BoundingBox::from_block(&target_pos).expand_all(2.0))
            .into_iter()
            .find(|e| e.get_entity().entity_type == &EntityType::EGG);
        assert!(launched_egg.is_some());

        // Sulfur cube bucket spawns SulfurCube with stored body item and returns empty bucket
        let mut bucket = ItemStack::new(1, &Item::SULFUR_CUBE_BUCKET);
        bucket.set_data_component(SulfurCubeContentImpl {
            item: ItemStack::new(1, &Item::TNT),
        });
        let result_bucket = fire_dispenser(&world, dispenser_pos, Facing::South, bucket);
        assert_eq!(result_bucket.item.id, Item::BUCKET.id);
        let spawned_cube = world
            .get_entities_at_box(&BoundingBox::from_block(&target_pos).expand_all(2.0))
            .into_iter()
            .find_map(|e| {
                e.cast_any()
                    .downcast_ref::<SulfurCubeEntity>()
                    .map(|c| (c.has_body_item(), c.can_explode()))
            });
        assert_eq!(spawned_cube, Some((true, true)));

        world.level.shutdown().await;
        Ok(())
    }
}
