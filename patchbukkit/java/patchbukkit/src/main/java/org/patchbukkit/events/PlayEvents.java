package org.patchbukkit.events;

import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.Objects;

import com.destroystokyo.paper.event.entity.PhantomPreSpawnEvent;
import com.destroystokyo.paper.event.entity.PreCreatureSpawnEvent;
import com.destroystokyo.paper.event.entity.PreSpawnerSpawnEvent;
import net.minecraft.core.BlockPos;
import org.bukkit.Location;
import org.bukkit.NamespacedKey;
import org.bukkit.World;
import org.bukkit.block.Block;
import org.bukkit.block.BlockState;
import org.bukkit.craftbukkit.block.CraftBlockStates;
import org.bukkit.craftbukkit.inventory.CraftItemStack;
import org.bukkit.enchantments.Enchantment;
import org.bukkit.entity.Entity;
import org.bukkit.entity.Item;
import org.bukkit.entity.LightningStrike;
import org.bukkit.entity.Pig;
import org.bukkit.entity.PigZombie;
import org.bukkit.entity.Player;
import org.bukkit.event.entity.CreatureSpawnEvent.SpawnReason;
import org.bukkit.inventory.ItemStack;
import org.jetbrains.annotations.Nullable;
import org.patchbukkit.bootstrap.InventoryBridge;
import org.patchbukkit.bootstrap.PluginDataBridge;
import patchbukkit.common.BlockPosition;
import patchbukkit.common.UUID;
import patchbukkit.common.Vec3;
import patchbukkit.events.BlockDamageEvent;
import patchbukkit.events.BlockDropItemEvent;
import patchbukkit.events.Event;

/** Events about what players and mobs do. */
public final class PlayEvents {
    private PlayEvents() {}

    @Nullable
    static org.bukkit.event.Event create(Event event) {
        return switch (event.getDataCase()) {
            case BLOCK_DAMAGE -> {
                var ev = event.getBlockDamage();
                Player player = player(ev.getPlayerUuid());
                yield player == null ? null : new org.bukkit.event.block.BlockDamageEvent(
                    player, block(player.getWorld(), ev.getBlockPos()), PatchBukkitEventFactory.blockFace(ev.getFace()),
                    player.getInventory().getItemInMainHand(), ev.getInstaBreak());
            }
            case BLOCK_DROP_ITEM -> {
                var ev = event.getBlockDropItem();
                Player player = player(ev.getPlayerUuid());
                if (player == null) yield null;
                List<Item> items = new ArrayList<>(ev.getItemsCount());
                for (int id : ev.getItemsList()) {
                    if (PatchBukkitEventFactory.getEntity(id) instanceof Item item) items.add(item);
                }
                Block block = block(world(ev.getWorldUuid()), ev.getBlockPos());
                yield new org.bukkit.event.block.BlockDropItemEvent(
                    block, removedState(block, ev.getOldState(), ev.hasBlockEntity() ? ev.getBlockEntity().toByteArray() : null),
                    player, items);
            }
            case PRE_CREATURE_SPAWN -> {
                var ev = event.getPreCreatureSpawn();
                World world = world(ev.getWorldUuid());
                Location at = location(world, ev.getPosition());
                var type = org.bukkit.Registry.ENTITY_TYPE.getOrThrow(NamespacedKey.minecraft(ev.getEntityType()));
                if (ev.hasSpawnerPos()) {
                    yield new PreSpawnerSpawnEvent(at, type, location(world, ev.getSpawnerPos()));
                }
                SpawnReason reason = SpawnReason.valueOf(ev.getSpawnReason().toUpperCase(Locale.ROOT));
                Player player = ev.hasPlayerUuid() ? player(ev.getPlayerUuid()) : null;
                yield player != null
                    ? new PhantomPreSpawnEvent(at, player, reason)
                    : new PreCreatureSpawnEvent(at, type, reason);
            }
            case ENTITY_TRANSFORM -> {
                var ev = event.getEntityTransform();
                Entity from = entity(ev.getEntityId());
                List<Entity> to = entities(ev.getNewEntityIdsList());
                yield from == null || to.isEmpty() ? null : new org.bukkit.event.entity.EntityTransformEvent(
                    from, to, org.bukkit.event.entity.EntityTransformEvent.TransformReason.valueOf(ev.getTransformReason()));
            }
            case SLIME_SPLIT -> {
                var ev = event.getSlimeSplit();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.AbstractCubeMob cube
                    ? new org.bukkit.event.entity.SlimeSplitEvent(cube, ev.getCount())
                    : null;
            }
            case PIG_ZAP -> {
                var ev = event.getPigZap();
                Entity entity = entity(ev.getEntityId());
                Entity replacement = entity(ev.getPigZombieId());
                if (entity == null || replacement == null || !(entity(ev.getLightningId()) instanceof LightningStrike bolt)) yield null;
                yield entity instanceof Pig pig && replacement instanceof PigZombie zombie
                    ? new org.bukkit.event.entity.PigZapEvent(pig, bolt, zombie)
                    : new com.destroystokyo.paper.event.entity.EntityZapEvent(entity, bolt, replacement);
            }
            case PLAYER_INTERACT_AT_ENTITY -> {
                var ev = event.getPlayerInteractAtEntity();
                Player player = player(ev.getPlayerUuid());
                Entity clicked = entity(ev.getEntityId());
                yield player == null || clicked == null ? null : new org.bukkit.event.player.PlayerInteractAtEntityEvent(
                    player, clicked, new org.bukkit.util.Vector(ev.getClickedX(), ev.getClickedY(), ev.getClickedZ()), slot(ev.getHand() != 0));
            }
            case ENTITY_REGAIN_HEALTH -> {
                var ev = event.getEntityRegainHealth();
                Entity entity = entity(ev.getEntityId());
                yield entity == null ? null : new org.bukkit.event.entity.EntityRegainHealthEvent(
                    entity, ev.getAmount(), org.bukkit.event.entity.EntityRegainHealthEvent.RegainReason.valueOf(ev.getReason()), ev.getIsFastRegen());
            }
            case PLAYER_ITEM_BREAK -> {
                var ev = event.getPlayerItemBreak();
                Player player = player(ev.getPlayerUuid());
                yield player == null ? null : new org.bukkit.event.player.PlayerItemBreakEvent(player, MachineEvents.item(ev.getItem()));
            }
            case PLAYER_SWAP_HANDS -> {
                var ev = event.getPlayerSwapHands();
                Player player = player(ev.getPlayerUuid());
                yield player == null ? null : new org.bukkit.event.player.PlayerSwapHandItemsEvent(
                    player, MachineEvents.item(ev.getMainHandItem()), MachineEvents.item(ev.getOffHandItem()));
            }
            case PLAYER_SHEAR_ENTITY -> {
                var ev = event.getPlayerShearEntity();
                Player player = player(ev.getPlayerUuid());
                Entity sheared = entity(ev.getEntityId());
                yield player == null || sheared == null ? null : new org.bukkit.event.player.PlayerShearEntityEvent(
                    player, sheared, MachineEvents.item(ev.getItem()), slot(ev.getOffHand()), items(ev.getDropsList()));
            }
            case BLOCK_SHEAR_ENTITY -> {
                var ev = event.getBlockShearEntity();
                Entity sheared = entity(ev.getEntityId());
                yield sheared == null ? null : new org.bukkit.event.block.BlockShearEntityEvent(
                    block(world(ev.getWorldUuid()), ev.getBlockPos()), sheared, MachineEvents.item(ev.getItem()), items(ev.getDropsList()));
            }
            case ENCHANT_ITEM -> {
                var ev = event.getEnchantItem();
                Player player = player(ev.getPlayerUuid());
                if (player == null) yield null;
                java.util.Map<Enchantment, Integer> enchantments = new java.util.HashMap<>();
                ev.getEnchantmentsToAddMap().forEach((name, level) -> enchantments.put(enchantment(name), level));
                yield new org.bukkit.event.enchantment.EnchantItemEvent(
                    player, player.getOpenInventory(), block(player.getWorld(), ev.getBlockPos()), MachineEvents.item(ev.getItem()),
                    ev.getExpLevelCost(), enchantments, enchantment(ev.getHint()), ev.getHintLevel(), ev.getOption());
            }
            case PREPARE_ITEM_ENCHANT -> {
                var ev = event.getPrepareItemEnchant();
                Player player = player(ev.getPlayerUuid());
                if (player == null || !(player.getOpenInventory() instanceof org.bukkit.inventory.view.EnchantmentView view)) yield null;
                var offers = new org.bukkit.enchantments.EnchantmentOffer[3];
                for (int i = 0; i < 3; i++) {
                    if (ev.getEnchantments(i).isEmpty()) continue;
                    offers[i] = new org.bukkit.enchantments.EnchantmentOffer(
                        enchantment(ev.getEnchantments(i)), ev.getLevels(i), ev.getCosts(i));
                }
                var prepare = new org.bukkit.event.enchantment.PrepareItemEnchantEvent(
                    player, view, block(player.getWorld(), ev.getBlockPos()), MachineEvents.item(ev.getItem()), offers, ev.getBookshelfCount());
                prepare.setCancelled(ev.getRefused());
                yield prepare;
            }
            case PLAYER_CHANGED_MAIN_HAND -> {
                var ev = event.getPlayerChangedMainHand();
                Player player = player(ev.getPlayerUuid());
                yield player == null ? null : new org.bukkit.event.player.PlayerChangedMainHandEvent(
                    player, org.bukkit.inventory.MainHand.valueOf(ev.getMainHand()));
            }
            case PLAYER_LOCALE_CHANGE -> {
                var ev = event.getPlayerLocaleChange();
                Player player = player(ev.getPlayerUuid());
                yield player == null ? null : new org.bukkit.event.player.PlayerLocaleChangeEvent(player, ev.getNewLocale());
            }
            case VEHICLE_DAMAGE -> {
                var ev = event.getVehicleDamage();
                Entity attacker = ev.hasAttackerId() ? entity(ev.getAttackerId()) : null;
                yield entity(ev.getVehicleId()) instanceof org.bukkit.entity.Vehicle vehicle
                    ? new org.bukkit.event.vehicle.VehicleDamageEvent(
                        vehicle, source(ev.getDamageType(), ev.hasDirectId(), ev.getDirectId(), attacker), attacker, ev.getDamage())
                    : null;
            }
            case VEHICLE_DESTROY -> {
                var ev = event.getVehicleDestroy();
                Entity attacker = ev.hasAttackerId() ? entity(ev.getAttackerId()) : null;
                yield entity(ev.getVehicleId()) instanceof org.bukkit.entity.Vehicle vehicle
                    ? new org.bukkit.event.vehicle.VehicleDestroyEvent(
                        vehicle, source(ev.getDamageType(), ev.hasDirectId(), ev.getDirectId(), attacker), attacker)
                    : null;
            }
            case VEHICLE_MOVE -> {
                var ev = event.getVehicleMove();
                yield entity(ev.getVehicleId()) instanceof org.bukkit.entity.Vehicle vehicle
                    ? new org.bukkit.event.vehicle.VehicleMoveEvent(
                        vehicle, location(vehicle.getWorld(), ev.getFromPosition(), ev.getFromYaw(), ev.getFromPitch()),
                        location(vehicle.getWorld(), ev.getToPosition(), ev.getToYaw(), ev.getToPitch()))
                    : null;
            }
            case VEHICLE_UPDATE -> {
                yield entity(event.getVehicleUpdate().getVehicleId()) instanceof org.bukkit.entity.Vehicle vehicle
                    ? new org.bukkit.event.vehicle.VehicleUpdateEvent(vehicle)
                    : null;
            }
            case VEHICLE_ENTITY_COLLISION -> {
                var ev = event.getVehicleEntityCollision();
                Entity other = entity(ev.getCollidedEntityId());
                yield other != null && entity(ev.getVehicleId()) instanceof org.bukkit.entity.Vehicle vehicle
                    ? new org.bukkit.event.vehicle.VehicleEntityCollisionEvent(vehicle, other)
                    : null;
            }
            case VEHICLE_BLOCK_COLLISION -> {
                var ev = event.getVehicleBlockCollision();
                yield entity(ev.getVehicleId()) instanceof org.bukkit.entity.Vehicle vehicle
                    ? new org.bukkit.event.vehicle.VehicleBlockCollisionEvent(
                        vehicle, block(vehicle.getWorld(), ev.getBlockPos()),
                        new org.bukkit.util.Vector(ev.getVelocity().getX(), ev.getVelocity().getY(), ev.getVelocity().getZ()))
                    : null;
            }
            case VEHICLE_ENTER -> {
                var ev = event.getVehicleEnter();
                Entity entered = entity(ev.getEnteredId());
                yield entered != null && entity(ev.getVehicleId()) instanceof org.bukkit.entity.Vehicle vehicle
                    ? new org.bukkit.event.vehicle.VehicleEnterEvent(vehicle, entered)
                    : null;
            }
            case VEHICLE_EXIT -> {
                var ev = event.getVehicleExit();
                yield entity(ev.getExitedId()) instanceof org.bukkit.entity.LivingEntity exited
                        && entity(ev.getVehicleId()) instanceof org.bukkit.entity.Vehicle vehicle
                    ? new org.bukkit.event.vehicle.VehicleExitEvent(vehicle, exited)
                    : null;
            }
            case ENTITY_MOUNT -> {
                var ev = event.getEntityMount();
                Entity entity = entity(ev.getEntityId());
                Entity mount = entity(ev.getMountId());
                yield entity == null || mount == null ? null : new org.bukkit.event.entity.EntityMountEvent(entity, mount);
            }
            case ENTITY_DISMOUNT -> {
                var ev = event.getEntityDismount();
                Entity entity = entity(ev.getEntityId());
                Entity dismounted = entity(ev.getDismountedId());
                yield entity == null || dismounted == null ? null : new org.bukkit.event.entity.EntityDismountEvent(entity, dismounted);
            }
            case ENTITY_TAME -> {
                var ev = event.getEntityTame();
                Player owner = player(ev.getOwnerUuid());
                yield owner != null && entity(ev.getEntityId()) instanceof org.bukkit.entity.LivingEntity entity
                    ? new org.bukkit.event.entity.EntityTameEvent(entity, owner)
                    : null;
            }
            case ITEM_DESPAWN -> {
                yield entity(event.getItemDespawn().getEntityId()) instanceof Item item
                    ? new org.bukkit.event.entity.ItemDespawnEvent(item, item.getLocation())
                    : null;
            }
            case ITEM_MERGE -> {
                var ev = event.getItemMerge();
                yield entity(ev.getEntityId()) instanceof Item item && entity(ev.getTargetId()) instanceof Item target
                    ? new org.bukkit.event.entity.ItemMergeEvent(item, target)
                    : null;
            }
            case PLAYER_LEVEL_CHANGE -> {
                var ev = event.getPlayerLevelChange();
                Player player = player(ev.getPlayerUuid());
                yield player == null ? null : new org.bukkit.event.player.PlayerLevelChangeEvent(player, ev.getOldLevel(), ev.getNewLevel());
            }
            case PLAYER_INTERACT_UNKNOWN_ENTITY -> {
                var ev = event.getPlayerInteractUnknownEntity();
                Player player = player(ev.getPlayerUuid());
                yield player == null ? null : new com.destroystokyo.paper.event.player.PlayerUseUnknownEntityEvent(
                    player, ev.getEntityId(), ev.getAction().endsWith("Attack"), org.bukkit.inventory.EquipmentSlot.HAND, null);
            }
            case PLAYER_HARVEST_BLOCK -> {
                var ev = event.getPlayerHarvestBlock();
                Player player = player(ev.getPlayerUuid());
                yield player == null ? null : new org.bukkit.event.player.PlayerHarvestBlockEvent(
                    player, block(player.getWorld(), ev.getBlockPos()), slot(false), items(ev.getHarvestedItemsList()));
            }
            case PLAYER_BUCKET_ENTITY -> {
                var ev = event.getPlayerBucketEntity();
                Player player = player(ev.getPlayerUuid());
                Entity entity = entity(ev.getEntityId());
                if (player == null || entity == null) yield null;
                ItemStack original = MachineEvents.item(ev.getOriginalBucket());
                ItemStack filled = MachineEvents.item(ev.getEntityBucket());
                yield entity instanceof org.bukkit.entity.Fish fish
                    ? new org.bukkit.event.player.PlayerBucketFishEvent(player, fish, original, filled, slot(false))
                    : new org.bukkit.event.player.PlayerBucketEntityEvent(player, entity, original, filled, slot(false));
            }
            case PLAYER_EDIT_BOOK -> {
                var ev = event.getPlayerEditBook();
                Player player = player(ev.getPlayerUuid());
                if (player == null) yield null;
                ItemStack held = player.getInventory().getItem(ev.getSlot());
                if (held == null || !(held.getItemMeta() instanceof org.bukkit.inventory.meta.BookMeta before)) yield null;
                ItemStack written = ev.getSigning() ? held.withType(org.bukkit.Material.WRITTEN_BOOK) : held.clone();
                var after = (org.bukkit.inventory.meta.BookMeta) written.getItemMeta();
                after.setPages(ev.getPagesList());
                if (ev.getSigning()) {
                    after.setTitle(ev.getTitle());
                    after.setAuthor(player.getName());
                }
                yield new org.bukkit.event.player.PlayerEditBookEvent(player, ev.getSlot() <= 8 ? ev.getSlot() : -1, before, after, ev.getSigning());
            }
            case PLAYER_EGG_THROW -> {
                var ev = event.getPlayerEggThrow();
                Player player = player(ev.getPlayerUuid());
                yield player != null && PatchBukkitEventFactory.getEntityByUuid(ev.getEggUuid().getValue()) instanceof org.bukkit.entity.Egg egg
                    ? new org.bukkit.event.player.PlayerEggThrowEvent(
                        player, egg, ev.getHatching(), (byte) ev.getNumHatches(),
                        org.bukkit.Registry.ENTITY_TYPE.getOrThrow(NamespacedKey.minecraft(ev.getHatchingType().replace("minecraft:", "").toLowerCase(Locale.ROOT))))
                    : null;
            }
            case PLAYER_RIPTIDE -> {
                var ev = event.getPlayerRiptide();
                Player player = player(ev.getPlayerUuid());
                yield player == null ? null : new org.bukkit.event.player.PlayerRiptideEvent(
                    player, MachineEvents.item(ev.getItem()),
                    new org.bukkit.util.Vector(ev.getVelocity().getX(), ev.getVelocity().getY(), ev.getVelocity().getZ()));
            }
            case ENTITY_RESURRECT -> {
                var ev = event.getEntityResurrect();
                if (!(entity(ev.getEntityId()) instanceof org.bukkit.entity.LivingEntity entity)) yield null;
                boolean totem = !ev.getHand().isEmpty();
                var resurrect = new org.bukkit.event.entity.EntityResurrectEvent(
                    entity, totem ? org.bukkit.inventory.EquipmentSlot.valueOf(ev.getHand()) : null);
                resurrect.setCancelled(!totem);
                yield resurrect;
            }
            case ENTITY_BREED -> {
                var ev = event.getEntityBreed();
                yield entity(ev.getChildId()) instanceof org.bukkit.entity.LivingEntity child
                        && entity(ev.getMotherId()) instanceof org.bukkit.entity.LivingEntity mother
                        && entity(ev.getFatherId()) instanceof org.bukkit.entity.LivingEntity father
                    ? new org.bukkit.event.entity.EntityBreedEvent(
                        child, mother, father, ev.hasBreederUuid() ? player(ev.getBreederUuid()) : null,
                        ev.hasBredWith() ? MachineEvents.item(ev.getBredWith()) : null, ev.getExperience())
                    : null;
            }
            case EXP_BOTTLE -> {
                var ev = event.getExpBottle();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.ThrownExpBottle bottle
                    ? new org.bukkit.event.entity.ExpBottleEvent(
                        bottle, ev.hasHitEntityId() ? entity(ev.getHitEntityId()) : null,
                        ev.hasBlockPos() ? block(bottle.getWorld(), ev.getBlockPos()) : null,
                        ev.hasFace() ? PatchBukkitEventFactory.blockFace(ev.getFace()) : null, ev.getExperience())
                    : null;
            }
            case PREPARE_INVENTORY_RESULT -> {
                org.patchbukkit.bootstrap.NativeMenus.prepareResult(player(event.getPrepareInventoryResult().getPlayerUuid()));
                yield null;
            }
            case PREPARE_ANVIL -> {
                var ev = event.getPrepareAnvil();
                org.patchbukkit.bootstrap.MenuBridge.rename(player(ev.getPlayerUuid()), ev.getRenameText());
                yield null;
            }
            case ENTITY_UNLEASH -> {
                var ev = event.getEntityUnleash();
                yield new org.bukkit.event.entity.EntityUnleashEvent(
                    entity(ev.getEntityId()), org.bukkit.event.entity.EntityUnleashEvent.UnleashReason.valueOf(ev.getReason()), ev.getDropLeash());
            }
            case PLAYER_UNLEASH_ENTITY -> {
                var ev = event.getPlayerUnleashEntity();
                yield new org.bukkit.event.player.PlayerUnleashEntityEvent(
                    entity(ev.getEntityId()), player(ev.getPlayerUuid()), slot(ev.getOffHand()), ev.getDropLeash());
            }
            case PLAYER_LEASH_ENTITY -> {
                var ev = event.getPlayerLeashEntity();
                yield new org.bukkit.event.entity.PlayerLeashEntityEvent(
                    entity(ev.getEntityId()), entity(ev.getHolderId()), player(ev.getPlayerUuid()), slot(ev.getOffHand()));
            }
            case ENTITY_POTION_EFFECT -> {
                var ev = event.getEntityPotionEffect();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.LivingEntity living
                    ? new org.bukkit.event.entity.EntityPotionEffectEvent(
                        living, ev.hasOldEffect() ? effect(ev.getOldEffect()) : null, ev.hasNewEffect() ? effect(ev.getNewEffect()) : null,
                        ev.hasSourceId() ? entity(ev.getSourceId()) : null,
                        org.bukkit.event.entity.EntityPotionEffectEvent.Cause.valueOf(ev.getCause()),
                        org.bukkit.event.entity.EntityPotionEffectEvent.Action.valueOf(ev.getAction()), ev.getOverrides())
                    : null;
            }
            case ENTITY_KNOCKBACK -> {
                var ev = event.getEntityKnockback();
                if (!(entity(ev.getEntityId()) instanceof org.bukkit.entity.LivingEntity living)) yield null;
                var cause = org.bukkit.event.entity.EntityKnockbackEvent.KnockbackCause.valueOf(ev.getCause());
                var knockback = vector(ev.getKnockback());
                var after = living.getVelocity().add(knockback);
                Entity hitBy = ev.hasHitById() ? entity(ev.getHitById()) : null;
                yield hitBy != null
                    ? new org.bukkit.event.entity.EntityKnockbackByEntityEvent(living, hitBy, cause, ev.getStrength(), knockback, after)
                    : new org.bukkit.event.entity.EntityKnockbackEvent(living, cause, ev.getStrength(), knockback, after);
            }
            case PLAYER_SPAWN_CHANGE -> {
                var ev = event.getPlayerSpawnChange();
                yield new org.bukkit.event.player.PlayerSpawnChangeEvent(
                    player(ev.getPlayerUuid()),
                    ev.hasNewSpawn() ? new Location(world(ev.getSpawnWorldUuid()), ev.getNewSpawn().getX(), ev.getNewSpawn().getY(), ev.getNewSpawn().getZ(), ev.getYaw(), ev.getPitch()) : null,
                    ev.getForced(), org.bukkit.event.player.PlayerSpawnChangeEvent.Cause.valueOf(ev.getCause()));
            }
            case PLAYER_OPEN_SIGN -> {
                var ev = event.getPlayerOpenSign();
                Player player = player(ev.getPlayerUuid());
                yield block(player.getWorld(), ev.getBlockPos()).getState() instanceof org.bukkit.block.Sign sign
                    ? new io.papermc.paper.event.player.PlayerOpenSignEvent(
                        player, sign, ev.getIsFront() ? org.bukkit.block.sign.Side.FRONT : org.bukkit.block.sign.Side.BACK,
                        io.papermc.paper.event.player.PlayerOpenSignEvent.Cause.valueOf(ev.getCause()))
                    : null;
            }
            case PLAYER_INPUT -> {
                var ev = event.getPlayerInput();
                int keys = ev.getInput();
                yield new org.bukkit.event.player.PlayerInputEvent(player(ev.getPlayerUuid()), new org.bukkit.craftbukkit.CraftInput(
                    new net.minecraft.world.entity.player.Input(
                        (keys & 1) != 0, (keys & 2) != 0, (keys & 4) != 0, (keys & 8) != 0, (keys & 16) != 0, (keys & 32) != 0, (keys & 64) != 0)));
            }
            case ENTITY_EXHAUSTION -> {
                var ev = event.getEntityExhaustion();
                yield entity(ev.getEntityId()) instanceof Player player
                    ? new org.bukkit.event.entity.EntityExhaustionEvent(
                        player, org.bukkit.event.entity.EntityExhaustionEvent.ExhaustionReason.valueOf(ev.getReason()), ev.getExhaustion())
                    : null;
            }
            case ENTITY_POSE_CHANGE -> {
                var ev = event.getEntityPoseChange();
                Entity entity = entity(ev.getEntityId());
                yield entity == null ? null : new org.bukkit.event.entity.EntityPoseChangeEvent(entity, org.bukkit.entity.Pose.values()[ev.getPose()]);
            }
            case PLAYER_JUMP -> {
                var ev = event.getPlayerJump();
                Player player = player(ev.getPlayerUuid());
                yield player == null ? null : new com.destroystokyo.paper.event.player.PlayerJumpEvent(player,
                    new Location(player.getWorld(), ev.getFromX(), ev.getFromY(), ev.getFromZ(), ev.getFromYaw(), ev.getFromPitch()),
                    new Location(player.getWorld(), ev.getToX(), ev.getToY(), ev.getToZ(), ev.getToYaw(), ev.getToPitch()));
            }
            case PLAYER_ELYTRA_BOOST -> {
                var ev = event.getPlayerElytraBoost();
                Player player = player(ev.getPlayerUuid());
                var hand = slot(ev.getOffHand());
                yield entity(ev.getFireworkId()) instanceof org.bukkit.entity.Firework firework
                    ? new com.destroystokyo.paper.event.player.PlayerElytraBoostEvent(player, player.getInventory().getItem(hand), firework, hand)
                    : null;
            }
            case ENTITY_TOGGLE_GLIDE -> {
                var ev = event.getEntityToggleGlide();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.LivingEntity living
                    ? new org.bukkit.event.entity.EntityToggleGlideEvent(living, ev.getIsGliding()) : null;
            }
            case ENTITY_TOGGLE_SWIM -> {
                var ev = event.getEntityToggleSwim();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.LivingEntity living
                    ? new org.bukkit.event.entity.EntityToggleSwimEvent(living, ev.getIsSwimming()) : null;
            }
            case PLAYER_EXP_CHANGE -> {
                var ev = event.getPlayerExpChange();
                yield new org.bukkit.event.player.PlayerExpChangeEvent(
                    player(ev.getPlayerUuid()), ev.hasOrbId() ? entity(ev.getOrbId()) : null, ev.getAmount());
            }
            case PLAYER_EXP_COOLDOWN_CHANGE -> {
                var ev = event.getPlayerExpCooldownChange();
                yield new org.bukkit.event.player.PlayerExpCooldownChangeEvent(
                    player(ev.getPlayerUuid()), ev.getNewCooldown(), org.bukkit.event.player.PlayerExpCooldownChangeEvent.ChangeReason.valueOf(ev.getReason()));
            }
            case PLAYER_PICKUP_EXPERIENCE -> {
                var ev = event.getPlayerPickupExperience();
                yield entity(ev.getOrbId()) instanceof org.bukkit.entity.ExperienceOrb orb
                    ? new com.destroystokyo.paper.event.player.PlayerPickupExperienceEvent(player(ev.getPlayerUuid()), orb) : null;
            }
            case PLAYER_BED_ENTER -> {
                var ev = event.getPlayerBedEnter();
                Player player = player(ev.getPlayerUuid());
                yield new org.bukkit.event.player.PlayerBedEnterEvent(
                    player, block(player.getWorld(), ev.getBedPos()), org.bukkit.event.player.PlayerBedEnterEvent.BedEnterResult.valueOf(ev.getResult()),
                    bedAction(ev.getCanSleep(), ev.getCanSetSpawn(), ev.getResult(), ev.hasErrorMessage() ? ev.getErrorMessage() : null));
            }
            case PLAYER_BED_FAIL_ENTER -> {
                var ev = event.getPlayerBedFailEnter();
                Player player = player(ev.getPlayerUuid());
                var action = bedAction(ev.getCanSleep(), ev.getCanSetSpawn(), ev.getReason(), ev.hasMessage() ? ev.getMessage() : null);
                yield new io.papermc.paper.event.player.PlayerBedFailEnterEvent(
                    player, io.papermc.paper.event.player.PlayerBedFailEnterEvent.FailReason.valueOf(ev.getReason()),
                    block(player.getWorld(), ev.getBedPos()), ev.getWillExplode(), action.errorMessage(), action);
            }
            case PLAYER_BED_LEAVE -> {
                var ev = event.getPlayerBedLeave();
                Player player = player(ev.getPlayerUuid());
                yield new org.bukkit.event.player.PlayerBedLeaveEvent(player, block(player.getWorld(), ev.getBedPos()), true);
            }
            case PLAYER_PORTAL -> {
                var ev = event.getPlayerPortal();
                Player player = player(ev.getPlayerUuid());
                yield new org.bukkit.event.player.PlayerPortalEvent(
                    player, player.getLocation(), portalTarget(ev.getToWorldUuid(), ev.getToPosition(), ev.getYaw(), ev.getPitch()),
                    org.bukkit.event.player.PlayerTeleportEvent.TeleportCause.valueOf(ev.getCause()),
                    ev.getSearchRadius(), ev.getCanCreatePortal(), ev.getCreationRadius());
            }
            case ENTITY_PORTAL -> {
                var ev = event.getEntityPortal();
                Entity entity = entity(ev.getEntityId());
                yield entity == null ? null : new org.bukkit.event.entity.EntityPortalEvent(
                    entity, entity.getLocation(), portalTarget(ev.getToWorldUuid(), ev.getToPosition(), ev.getYaw(), ev.getPitch()),
                    ev.getSearchRadius(), ev.getCanCreatePortal(), ev.getCreationRadius(), org.bukkit.PortalType.valueOf(ev.getPortalType()));
            }
            case ENTITY_PORTAL_ENTER -> {
                var ev = event.getEntityPortalEnter();
                Entity entity = entity(ev.getEntityId());
                yield entity == null ? null : new org.bukkit.event.entity.EntityPortalEnterEvent(
                    entity, location(entity.getWorld(), ev.getLocation()), org.bukkit.PortalType.valueOf(ev.getPortalType()));
            }
            case ENTITY_PORTAL_READY -> {
                var ev = event.getEntityPortalReady();
                Entity entity = entity(ev.getEntityId());
                yield entity == null ? null : new io.papermc.paper.event.entity.EntityPortalReadyEvent(
                    entity, world(ev.getTargetUuid()), org.bukkit.PortalType.valueOf(ev.getPortalType()));
            }
            case VAULT_CHANGE_STATE -> {
                var ev = event.getVaultChangeState();
                Block block = block(world(ev.getWorldUuid()), ev.getBlockPos());
                yield new io.papermc.paper.event.block.VaultChangeStateEvent(
                    block, ev.hasPlayerUuid() ? player(ev.getPlayerUuid()) : null,
                    org.bukkit.block.data.type.Vault.State.valueOf(ev.getOldState().toUpperCase(Locale.ROOT)),
                    org.bukkit.block.data.type.Vault.State.valueOf(ev.getNewState().toUpperCase(Locale.ROOT)));
            }
            case VAULT_DISPLAY_ITEM -> {
                var ev = event.getVaultDisplayItem();
                Block block = block(world(ev.getWorldUuid()), ev.getBlockPos());
                yield new org.bukkit.event.block.VaultDisplayItemEvent(block, items(List.of(ev.getItem())).getFirst());
            }
            case BLOCK_DISPENSE_LOOT -> {
                var ev = event.getBlockDispenseLoot();
                Block block = block(world(ev.getWorldUuid()), ev.getBlockPos());
                yield new org.bukkit.event.block.BlockDispenseLootEvent(
                    ev.hasPlayerUuid() ? player(ev.getPlayerUuid()) : null, block, items(ev.getItemsList()),
                    org.bukkit.Bukkit.getLootTable(NamespacedKey.fromString(ev.getLootTable())));
            }
            case BELL_RING -> {
                var ev = event.getBellRing();
                Block block = block(world(ev.getWorldUuid()), ev.getBlockPos());
                yield new io.papermc.paper.event.block.BellRingEvent(
                    block, org.bukkit.block.BlockFace.valueOf(ev.getDirection()), ev.hasEntityId() ? entity(ev.getEntityId()) : null);
            }
            case BELL_RESONATE -> {
                var ev = event.getBellResonate();
                Block block = block(world(ev.getWorldUuid()), ev.getBlockPos());
                yield new org.bukkit.event.block.BellResonateEvent(block, new ArrayList<>(entities(ev.getEntityIdsList()).stream()
                    .map(org.bukkit.entity.LivingEntity.class::cast).toList()));
            }
            case FLUID_LEVEL_CHANGE -> {
                var ev = event.getFluidLevelChange();
                Block block = block(world(ev.getWorldUuid()), ev.getBlockPos());
                yield new org.bukkit.event.block.FluidLevelChangeEvent(block, org.bukkit.craftbukkit.block.data.CraftBlockData.createData(
                    net.minecraft.world.level.block.Block.stateById(ev.getNewStateId())));
            }
            case TARGET_HIT -> {
                var ev = event.getTargetHit();
                Block block = block(world(ev.getWorldUuid()), ev.getBlockPos());
                yield entity(ev.getProjectileId()) instanceof org.bukkit.entity.Projectile projectile
                    ? new io.papermc.paper.event.block.TargetHitEvent(
                        projectile, block, org.bukkit.block.BlockFace.valueOf(ev.getFace()), ev.getSignalStrength())
                    : null;
            }
            case ENTITY_ENTER_LOVE_MODE -> {
                var ev = event.getEntityEnterLoveMode();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.Animals animal
                    ? new org.bukkit.event.entity.EntityEnterLoveModeEvent(
                        animal, ev.hasHumanEntityId() && entity(ev.getHumanEntityId()) instanceof Player human ? human : null, ev.getTicksInLove())
                    : null;
            }
            case PIGLIN_BARTER -> {
                var ev = event.getPiglinBarter();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.Piglin piglin
                    ? new org.bukkit.event.entity.PiglinBarterEvent(
                        piglin, items(List.of(ev.getInputItem())).getFirst(), items(ev.getOutcomeList()))
                    : null;
            }
            case FIREWORK_EXPLODE -> {
                var ev = event.getFireworkExplode();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.Firework firework
                    ? new org.bukkit.event.entity.FireworkExplodeEvent(firework)
                    : null;
            }
            case HORSE_JUMP -> {
                var ev = event.getHorseJump();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.AbstractHorse horse
                    ? new org.bukkit.event.entity.HorseJumpEvent(horse, ev.getPower())
                    : null;
            }
            case PIG_ZOMBIE_ANGER -> {
                var ev = event.getPigZombieAnger();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.PigZombie zombie
                    ? new org.bukkit.event.entity.PigZombieAngerEvent(
                        zombie, ev.hasTargetId() ? entity(ev.getTargetId()) : null, ev.getNewAnger())
                    : null;
            }
            case STRIDER_TEMPERATURE_CHANGE -> {
                var ev = event.getStriderTemperatureChange();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.Strider strider
                    ? new org.bukkit.event.entity.StriderTemperatureChangeEvent(strider, ev.getIsShivering())
                    : null;
            }
            case SHEEP_DYE_WOOL -> {
                var ev = event.getSheepDyeWool();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.Sheep sheep
                    ? new org.bukkit.event.entity.SheepDyeWoolEvent(
                        sheep, org.bukkit.DyeColor.getByWoolData((byte) ev.getDyeColor()),
                        ev.hasPlayerId() && entity(ev.getPlayerId()) instanceof Player player ? player : null)
                    : null;
            }
            case SHEEP_REGROW_WOOL -> {
                var ev = event.getSheepRegrowWool();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.Sheep sheep
                    ? new org.bukkit.event.entity.SheepRegrowWoolEvent(sheep)
                    : null;
            }
            case BAT_TOGGLE_SLEEP -> {
                var ev = event.getBatToggleSleep();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.Bat bat
                    ? new org.bukkit.event.entity.BatToggleSleepEvent(bat, ev.getIsAwake())
                    : null;
            }
            case CREEPER_POWER -> {
                var ev = event.getCreeperPower();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.Creeper creeper
                    ? new org.bukkit.event.entity.CreeperPowerEvent(
                        creeper, ev.hasLightningId() && entity(ev.getLightningId()) instanceof org.bukkit.entity.LightningStrike bolt ? bolt : null,
                        org.bukkit.event.entity.CreeperPowerEvent.PowerCause.valueOf(ev.getCause()))
                    : null;
            }
            case FISH_HOOK_STATE_CHANGE -> {
                var ev = event.getFishHookStateChange();
                yield entity(ev.getEntityId()) instanceof org.bukkit.entity.FishHook hook
                    ? new io.papermc.paper.event.entity.FishHookStateChangeEvent(
                        hook, org.bukkit.entity.FishHook.HookState.valueOf(ev.getNewState()))
                    : null;
            }
            case ENTITY_BREAK_DOOR -> {
                var ev = event.getEntityBreakDoor();
                if (!(entity(ev.getEntityId()) instanceof org.bukkit.entity.LivingEntity mob)) yield null;
                Block door = mob.getWorld().getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield new org.bukkit.event.entity.EntityBreakDoorEvent(mob, door, org.bukkit.Material.AIR.createBlockData());
            }
            case ENTITY_PLACE -> {
                var ev = event.getEntityPlace();
                Entity entity = entity(ev.getEntityId());
                yield entity == null ? null : new org.bukkit.event.entity.EntityPlaceEvent(
                    entity, ev.hasPlayerUuid() ? player(ev.getPlayerUuid()) : null, block(entity.getWorld(), ev.getBlockPos()),
                    org.bukkit.block.BlockFace.valueOf(ev.getFace()), slot(ev.getOffHand()));
            }
            case PLAYER_ADVANCEMENT_CRITERION_GRANT -> {
                var ev = event.getPlayerAdvancementCriterionGrant();
                Player player = player(ev.getPlayerUuid());
                var advancement = org.bukkit.Bukkit.getAdvancement(NamespacedKey.fromString(ev.getAdvancement()));
                yield player == null || advancement == null ? null
                    : new com.destroystokyo.paper.event.player.PlayerAdvancementCriterionGrantEvent(player, advancement, ev.getCriterion());
            }
            case PLAYER_SPAWN_LOCATION -> {
                var ev = event.getPlayerSpawnLocation();
                Player player = player(ev.getPlayerUuid());
                yield player == null ? null : new org.spigotmc.event.player.PlayerSpawnLocationEvent(
                    player, location(world(ev.getWorldUuid()), ev.getSpawnPos(), ev.getYaw(), ev.getPitch()));
            }
            case CHUNK_LOAD -> {
                var ev = event.getChunkLoad();
                yield new org.bukkit.event.world.ChunkLoadEvent(world(ev.getWorldUuid()).getChunkAt(ev.getChunkX(), ev.getChunkZ()), ev.getIsNewChunk());
            }
            case CHUNK_UNLOAD -> {
                var ev = event.getChunkUnload();
                yield new org.bukkit.event.world.ChunkUnloadEvent(world(ev.getWorldUuid()).getChunkAt(ev.getChunkX(), ev.getChunkZ()), true);
            }
            case ENTITIES_LOAD -> {
                var ev = event.getEntitiesLoad();
                yield new org.bukkit.event.world.EntitiesLoadEvent(world(ev.getWorldUuid()).getChunkAt(ev.getChunkX(), ev.getChunkZ()), entities(ev.getEntityIdsList()));
            }
            case ENTITIES_UNLOAD -> {
                var ev = event.getEntitiesUnload();
                yield new org.bukkit.event.world.EntitiesUnloadEvent(world(ev.getWorldUuid()).getChunkAt(ev.getChunkX(), ev.getChunkZ()), entities(ev.getEntityIdsList()));
            }
            case PRE_PLAYER_ATTACK_ENTITY -> {
                var ev = event.getPrePlayerAttackEntity();
                Player player = player(ev.getPlayerUuid());
                if (player == null) yield null;
                Entity target = entity(ev.getTargetId());
                yield target == null ? null : new io.papermc.paper.event.player.PrePlayerAttackEntityEvent(player, target, ev.getWillAttack());
            }
            case PLAYER_PICK_ITEM -> {
                var ev = event.getPlayerPickItem();
                Player player = player(ev.getPlayerUuid());
                if (player == null) yield null;
                ItemStack item = items(List.of(ev.getItem())).getFirst();
                if (ev.hasBlockPos()) {
                    yield new io.papermc.paper.event.player.PlayerPickBlockEvent(
                        player, block(player.getWorld(), ev.getBlockPos()), item, ev.getIncludeData(), ev.getTargetSlot(), ev.getSourceSlot());
                }
                Entity target = entity(ev.getEntityId());
                yield target == null ? null : new io.papermc.paper.event.player.PlayerPickEntityEvent(
                    player, target, item, ev.getIncludeData(), ev.getTargetSlot(), ev.getSourceSlot());
            }
            case PLAYER_STOP_USING_ITEM -> {
                var ev = event.getPlayerStopUsingItem();
                Player player = player(ev.getPlayerUuid());
                if (player == null) yield null;
                yield new io.papermc.paper.event.player.PlayerStopUsingItemEvent(player, items(List.of(ev.getItem())).getFirst(), ev.getTicks());
            }
            case PLAYER_FLOWER_POT_MANIPULATE -> {
                var ev = event.getPlayerFlowerPotManipulate();
                Player player = player(ev.getPlayerUuid());
                if (player == null) yield null;
                yield new io.papermc.paper.event.player.PlayerFlowerPotManipulateEvent(
                    player, block(player.getWorld(), ev.getBlockPos()), items(List.of(ev.getItem())).getFirst(), ev.getPlacing());
            }
            case PLAYER_CLIENT_LOADED_WORLD -> {
                var ev = event.getPlayerClientLoadedWorld();
                Player player = player(ev.getPlayerUuid());
                if (player == null) yield null;
                yield new io.papermc.paper.event.player.PlayerClientLoadedWorldEvent(player, ev.getTimeout());
            }
            case PLAYER_SPECTATE -> {
                var ev = event.getPlayerSpectate();
                Player player = player(ev.getPlayerUuid());
                if (player == null) yield null;
                Entity before = entity(ev.getOldId());
                if (before == null) yield null;
                if (ev.getNewId() == player.getEntityId()) yield new com.destroystokyo.paper.event.player.PlayerStopSpectatingEntityEvent(player, before);
                Entity next = entity(ev.getNewId());
                yield next == null ? null : new com.destroystokyo.paper.event.player.PlayerStartSpectatingEntityEvent(player, before, next);
            }
            case PLAYER_ARMOR_CHANGE -> {
                var ev = event.getPlayerArmorChange();
                Player player = player(ev.getPlayerUuid());
                if (player == null) yield null;
                yield new com.destroystokyo.paper.event.player.PlayerArmorChangeEvent(
                    player, com.destroystokyo.paper.event.player.PlayerArmorChangeEvent.SlotType.valueOf(ev.getSlot()), items(List.of(ev.getOldItem())).getFirst(), items(List.of(ev.getNewItem())).getFirst());
            }
            case PLAYER_INVENTORY_SLOT_CHANGE -> {
                var ev = event.getPlayerInventorySlotChange();
                Player player = player(ev.getPlayerUuid());
                if (player == null) yield null;
                yield new io.papermc.paper.event.player.PlayerInventorySlotChangeEvent(player, ev.getRawSlot(), items(List.of(ev.getOldItem())).getFirst(), items(List.of(ev.getNewItem())).getFirst());
            }
            case ASYNC_TAB_COMPLETE -> {
                var ev = event.getAsyncTabComplete();
                Player player = player(ev.getPlayerUuid());
                if (player == null) yield null;
                yield new com.destroystokyo.paper.event.server.AsyncTabCompleteEvent(player, ev.getBuffer(), true, null);
            }
            case UNKNOWN_COMMAND -> {
                var ev = event.getUnknownCommand();
                org.bukkit.command.CommandSender sender = ev.hasCommandBlock()
                    ? org.patchbukkit.bootstrap.CommandBridge.commandBlockSender(ev.getCommandBlock())
                    : ev.hasSenderUuid() ? player(ev.getSenderUuid()) : org.bukkit.Bukkit.getConsoleSender();
                yield sender == null ? null : new org.bukkit.event.command.UnknownCommandEvent(
                    org.bukkit.craftbukkit.command.VanillaCommandWrapper.getListener(sender), ev.getCommand(), ev.hasMessage() ? net.kyori.adventure.text.serializer.gson.GsonComponentSerializer.gson().deserialize(ev.getMessage()) : null);
            }
            case ENDERMAN_ATTACK_PLAYER -> {
                var ev = event.getEndermanAttackPlayer();
                Player player = player(ev.getPlayerUuid());
                if (player == null || !(entity(ev.getEntityId()) instanceof org.bukkit.entity.Enderman enderman)) yield null;
                var attack = new com.destroystokyo.paper.event.entity.EndermanAttackPlayerEvent(enderman, player);
                attack.setCancelled(!ev.getStaring());
                yield attack;
            }
            default -> null;
        };
    }

    /** What the server has to take over from {@code event}, or null if it is not one of the events made here. */
    @Nullable
    static Event.Builder result(org.bukkit.event.Event event) {
        return switch (event) {
            case org.bukkit.event.block.BlockDamageEvent ev -> Event.newBuilder().setBlockDamage(
                BlockDamageEvent.newBuilder().setInstaBreak(ev.getInstaBreak()));
            case org.bukkit.event.block.BlockDropItemEvent ev -> Event.newBuilder().setBlockDropItem(
                BlockDropItemEvent.newBuilder().addAllItems(ev.getItems().stream().map(Entity::getEntityId).toList()));
            case PreCreatureSpawnEvent ev -> Event.newBuilder().setPreCreatureSpawn(
                patchbukkit.events.PreCreatureSpawnEvent.newBuilder().setAbort(ev.shouldAbortSpawn()));
            case org.bukkit.event.entity.SlimeSplitEvent ev -> Event.newBuilder().setSlimeSplit(
                patchbukkit.events.SlimeSplitEvent.newBuilder().setCount(ev.getCount()));
            case org.bukkit.event.entity.EntityRegainHealthEvent ev -> Event.newBuilder().setEntityRegainHealth(
                patchbukkit.events.EntityRegainHealthEvent.newBuilder().setAmount((float) ev.getAmount()));
            case org.bukkit.event.player.PlayerSwapHandItemsEvent ev -> Event.newBuilder().setPlayerSwapHands(
                patchbukkit.events.PlayerSwapHandsEvent.newBuilder()
                    .setMainHandItem(proto(ev.getMainHandItem())).setOffHandItem(proto(ev.getOffHandItem())));
            case org.bukkit.event.player.PlayerShearEntityEvent ev -> Event.newBuilder().setPlayerShearEntity(
                patchbukkit.events.PlayerShearEntityEvent.newBuilder().addAllDrops(ev.getDrops().stream().map(PlayEvents::proto).toList()));
            case org.bukkit.event.block.BlockShearEntityEvent ev -> Event.newBuilder().setBlockShearEntity(
                patchbukkit.events.BlockShearEntityEvent.newBuilder().addAllDrops(ev.getDrops().stream().map(PlayEvents::proto).toList()));
            case org.bukkit.event.enchantment.EnchantItemEvent ev -> {
                var result = patchbukkit.events.EnchantItemEvent.newBuilder()
                    .setItem(proto(ev.getItem())).setExpLevelCost(ev.getExpLevelCost());
                ev.getEnchantsToAdd().forEach((enchantment, level) ->
                    result.putEnchantmentsToAdd(enchantment.getKey().toString(), level));
                yield Event.newBuilder().setEnchantItem(result);
            }
            case org.bukkit.event.enchantment.PrepareItemEnchantEvent ev -> {
                var result = patchbukkit.events.PrepareItemEnchantEvent.newBuilder();
                for (var offer : ev.getOffers()) {
                    result.addCosts(offer == null ? 0 : offer.getCost())
                        .addEnchantments(offer == null ? "" : offer.getEnchantment().getKey().toString())
                        .addLevels(offer == null ? -1 : offer.getEnchantmentLevel());
                }
                yield Event.newBuilder().setPrepareItemEnchant(result);
            }
            case org.bukkit.event.vehicle.VehicleDamageEvent ev -> Event.newBuilder().setVehicleDamage(
                patchbukkit.events.VehicleDamageEvent.newBuilder().setDamage((float) ev.getDamage()));
            case org.bukkit.event.player.PlayerHarvestBlockEvent ev -> Event.newBuilder().setPlayerHarvestBlock(
                patchbukkit.events.PlayerHarvestBlockEvent.newBuilder().addAllHarvestedItems(ev.getItemsHarvested().stream().map(PlayEvents::proto).toList()));
            case org.bukkit.event.player.PlayerEditBookEvent ev -> {
                var result = patchbukkit.events.PlayerEditBookEvent.newBuilder()
                    .addAllPages(ev.getNewBookMeta().getPages()).setSigning(ev.isSigning());
                if (ev.getNewBookMeta().hasTitle()) result.setTitle(ev.getNewBookMeta().getTitle());
                yield Event.newBuilder().setPlayerEditBook(result);
            }
            case org.bukkit.event.entity.EntityBreedEvent ev -> Event.newBuilder().setEntityBreed(
                patchbukkit.events.EntityBreedEvent.newBuilder().setExperience(ev.getExperience()));
            case org.bukkit.event.entity.ExpBottleEvent ev -> Event.newBuilder().setExpBottle(
                patchbukkit.events.ExpBottleEvent.newBuilder().setExperience(ev.getExperience()).setShowEffect(ev.getShowEffect()));
            case org.bukkit.event.player.PlayerUnleashEntityEvent ev -> Event.newBuilder().setPlayerUnleashEntity(
                patchbukkit.events.PlayerUnleashEntityEvent.newBuilder().setDropLeash(ev.isDropLeash()));
            case org.bukkit.event.entity.EntityUnleashEvent ev -> Event.newBuilder().setEntityUnleash(
                patchbukkit.events.EntityUnleashEvent.newBuilder().setDropLeash(ev.isDropLeash()));
            case org.bukkit.event.entity.EntityPotionEffectEvent ev -> Event.newBuilder().setEntityPotionEffect(
                patchbukkit.events.EntityPotionEffectEvent.newBuilder().setOverrides(ev.isOverride()));
            case io.papermc.paper.event.entity.EntityKnockbackEvent ev -> Event.newBuilder().setEntityKnockback(
                patchbukkit.events.EntityKnockbackEvent.newBuilder().setKnockback(vector(ev.getKnockback())));
            case com.destroystokyo.paper.event.player.PlayerSetSpawnEvent ev -> {
                var result = patchbukkit.events.PlayerSpawnChangeEvent.newBuilder()
                    .setForced(ev.isForced()).setNotify(ev.willNotifyPlayer() && ev.getNotification() != null);
                Location to = ev.getLocation();
                if (to != null) {
                    result.setYaw(to.getYaw()).setPitch(to.getPitch()).setNewSpawn(
                        BlockPosition.newBuilder().setX(to.getBlockX()).setY(to.getBlockY()).setZ(to.getBlockZ()));
                }
                yield Event.newBuilder().setPlayerSpawnChange(result);
            }
            case org.bukkit.event.entity.EntityExhaustionEvent ev -> Event.newBuilder().setEntityExhaustion(
                patchbukkit.events.EntityExhaustionEvent.newBuilder().setExhaustion(ev.getExhaustion()));
            case com.destroystokyo.paper.event.player.PlayerJumpEvent ev -> {
                Location from = ev.getFrom();
                yield Event.newBuilder().setPlayerJump(patchbukkit.events.PlayerJumpEvent.newBuilder()
                    .setFromX(from.getX()).setFromY(from.getY()).setFromZ(from.getZ())
                    .setFromYaw(from.getYaw()).setFromPitch(from.getPitch()));
            }
            case com.destroystokyo.paper.event.player.PlayerElytraBoostEvent ev -> Event.newBuilder().setPlayerElytraBoost(
                patchbukkit.events.PlayerElytraBoostEvent.newBuilder().setShouldConsume(ev.shouldConsume()));
            case org.bukkit.event.player.PlayerExpChangeEvent ev -> Event.newBuilder().setPlayerExpChange(
                patchbukkit.events.PlayerExpChangeEvent.newBuilder().setAmount(ev.getAmount()));
            case org.bukkit.event.player.PlayerExpCooldownChangeEvent ev -> Event.newBuilder().setPlayerExpCooldownChange(
                patchbukkit.events.PlayerExpCooldownChangeEvent.newBuilder().setNewCooldown(ev.getNewCooldown()));
            case org.bukkit.event.player.PlayerBedEnterEvent ev -> Event.newBuilder().setPlayerBedEnter(
                patchbukkit.events.PlayerBedEnterEvent.newBuilder().setDenied(ev.useBed() == org.bukkit.event.Event.Result.DENY));
            case io.papermc.paper.event.player.PlayerBedFailEnterEvent ev -> {
                var result = patchbukkit.events.PlayerBedFailEnterEvent.newBuilder().setWillExplode(ev.getWillExplode());
                if (ev.getMessage() != null) result.setMessage(net.kyori.adventure.text.serializer.gson.GsonComponentSerializer.gson().serialize(ev.getMessage()));
                yield Event.newBuilder().setPlayerBedFailEnter(result);
            }
            case org.bukkit.event.player.PlayerPortalEvent ev -> {
                Location to = ev.getTo();
                if (to == null || to.getWorld() == null) {
                    yield Event.newBuilder();
                }
                yield Event.newBuilder().setPlayerPortal(patchbukkit.events.PlayerPortalEvent.newBuilder()
                    .setToWorldUuid(UUID.newBuilder().setValue(to.getWorld().getUID().toString()))
                    .setToPosition(Vec3.newBuilder().setX(to.getX()).setY(to.getY()).setZ(to.getZ()))
                    .setYaw(to.getYaw()).setPitch(to.getPitch()).setSearchRadius(ev.getSearchRadius())
                    .setCanCreatePortal(ev.getCanCreatePortal()).setCreationRadius(ev.getCreationRadius()));
            }
            case org.bukkit.event.entity.EntityPortalEvent ev -> {
                Location to = ev.getTo();
                if (to == null || to.getWorld() == null) {
                    yield Event.newBuilder();
                }
                yield Event.newBuilder().setEntityPortal(patchbukkit.events.EntityPortalEvent.newBuilder()
                    .setToWorldUuid(UUID.newBuilder().setValue(to.getWorld().getUID().toString()))
                    .setToPosition(Vec3.newBuilder().setX(to.getX()).setY(to.getY()).setZ(to.getZ()))
                    .setYaw(to.getYaw()).setPitch(to.getPitch()).setSearchRadius(ev.getSearchRadius())
                    .setCanCreatePortal(ev.getCanCreatePortal()).setCreationRadius(ev.getCreationRadius()));
            }
            case io.papermc.paper.event.entity.EntityPortalReadyEvent ev -> {
                World to = ev.getTargetWorld();
                if (to == null) {
                    yield Event.newBuilder();
                }
                yield Event.newBuilder().setEntityPortalReady(patchbukkit.events.EntityPortalReadyEvent.newBuilder()
                    .setTargetUuid(UUID.newBuilder().setValue(to.getUID().toString())));
            }
            case org.bukkit.event.block.VaultDisplayItemEvent ev -> Event.newBuilder().setVaultDisplayItem(
                patchbukkit.events.VaultDisplayItemEvent.newBuilder().setItem(proto(ev.getDisplayItem())));
            case org.bukkit.event.block.BlockDispenseLootEvent ev -> Event.newBuilder().setBlockDispenseLoot(
                patchbukkit.events.BlockDispenseLootEvent.newBuilder().addAllItems(ev.getDispensedLoot().stream().map(PlayEvents::proto).toList()));
            case org.bukkit.event.block.BellResonateEvent ev -> Event.newBuilder().setBellResonate(
                patchbukkit.events.BellResonateEvent.newBuilder().addAllEntityIds(ev.getResonatedEntities().stream().map(Entity::getEntityId).toList()));
            case org.bukkit.event.block.FluidLevelChangeEvent ev -> Event.newBuilder().setFluidLevelChange(
                patchbukkit.events.FluidLevelChangeEvent.newBuilder().setNewStateId(net.minecraft.world.level.block.Block.getId(
                    ((org.bukkit.craftbukkit.block.data.CraftBlockData) ev.getNewData()).getState())));
            case io.papermc.paper.event.block.TargetHitEvent ev -> Event.newBuilder().setTargetHit(
                patchbukkit.events.TargetHitEvent.newBuilder().setSignalStrength(ev.getSignalStrength()));
            case org.bukkit.event.entity.EntityEnterLoveModeEvent ev -> Event.newBuilder().setEntityEnterLoveMode(
                patchbukkit.events.EntityEnterLoveModeEvent.newBuilder().setTicksInLove(ev.getTicksInLove()));
            case org.bukkit.event.entity.PiglinBarterEvent ev -> Event.newBuilder().setPiglinBarter(
                patchbukkit.events.PiglinBarterEvent.newBuilder().addAllOutcome(ev.getOutcome().stream().map(PlayEvents::proto).toList()));
            case org.bukkit.event.entity.PigZombieAngerEvent ev -> Event.newBuilder().setPigZombieAnger(
                patchbukkit.events.PigZombieAngerEvent.newBuilder().setNewAnger(ev.getNewAnger()));
            case org.bukkit.event.entity.SheepDyeWoolEvent ev -> Event.newBuilder().setSheepDyeWool(
                patchbukkit.events.SheepDyeWoolEvent.newBuilder().setDyeColor(ev.getColor().getWoolData()));
            case org.spigotmc.event.player.PlayerSpawnLocationEvent ev -> {
                Location at = ev.getSpawnLocation();
                var result = patchbukkit.events.PlayerSpawnLocationEvent.newBuilder()
                    .setSpawnPos(Vec3.newBuilder().setX(at.getX()).setY(at.getY()).setZ(at.getZ()))
                    .setYaw(at.getYaw()).setPitch(at.getPitch());
                if (at.getWorld() != null) result.setWorldUuid(org.patchbukkit.bridge.BridgeUtils.convertUuid(at.getWorld().getUID()));
                yield Event.newBuilder().setPlayerSpawnLocation(result);
            }
            case org.bukkit.event.player.PlayerEggThrowEvent ev -> Event.newBuilder().setPlayerEggThrow(
                patchbukkit.events.PlayerEggThrowEvent.newBuilder().setHatching(ev.isHatching()).setNumHatches(ev.getNumHatches() & 0xFF)
                    .setHatchingType(ev.getHatchingType().getKey().toString()));
            case io.papermc.paper.event.player.PlayerPickItemEvent ev -> Event.newBuilder().setPlayerPickItem(
                patchbukkit.events.PlayerPickItemEvent.newBuilder().setTargetSlot(ev.getTargetSlot()).setSourceSlot(ev.getSourceSlot()));
            case com.destroystokyo.paper.event.server.AsyncTabCompleteEvent ev -> Event.newBuilder().setAsyncTabComplete(
                patchbukkit.events.AsyncTabCompleteEvent.newBuilder()
                    .addAllCompletions(ev.completions().stream().map(completion -> completion.suggestion()).toList())
                    .addAllTooltips(ev.completions().stream()
                        .map(completion -> completion.tooltip() == null ? "" : net.kyori.adventure.text.serializer.gson.GsonComponentSerializer.gson().serialize(completion.tooltip())).toList())
                    .setHandled(ev.isHandled()));
            case org.bukkit.event.command.UnknownCommandEvent ev -> {
                var result = patchbukkit.events.UnknownCommandEvent.newBuilder();
                if (ev.message() != null) result.setMessage(net.kyori.adventure.text.serializer.gson.GsonComponentSerializer.gson().serialize(ev.message()));
                yield Event.newBuilder().setUnknownCommand(result);
            }
            default -> null;
        };
    }

    /** The state of a block that is gone, with its block entity as it was saved. */
    private static BlockState removedState(Block block, int stateId, byte @Nullable [] blockEntity) {
        BlockPos pos = MachineEvents.position(block);
        var state = net.minecraft.world.level.block.Block.stateById(stateId);
        var level = MachineEvents.level(block);
        var removed = blockEntity == null || !state.hasBlockEntity() ? null : net.minecraft.world.level.block.entity.BlockEntity.loadStatic(
            pos, state, PluginDataBridge.read(blockEntity), level.registryAccess());
        if (removed == null && state.getBlock() instanceof net.minecraft.world.level.block.EntityBlock entityBlock) {
            removed = entityBlock.newBlockEntity(pos, state);
        }
        var bukkit = CraftBlockStates.getBlockState(block.getWorld(), pos, state, removed);
        bukkit.setWorldHandle(level);
        return bukkit;
    }

    @Nullable
    public static Entity entity(int id) {
        return PatchBukkitEventFactory.getEntity(id);
    }

    /** The entities of {@code ids} that are still known. */
    static List<Entity> entities(List<Integer> ids) {
        return ids.stream().map(PlayEvents::entity).filter(Objects::nonNull).toList();
    }

    static Location location(World world, Vec3 at) {
        return new Location(world, at.getX(), at.getY(), at.getZ());
    }

    static Location location(World world, BlockPosition pos) {
        return new Location(world, pos.getX(), pos.getY(), pos.getZ());
    }

    static org.bukkit.inventory.EquipmentSlot slot(boolean offHand) {
        return PatchBukkitEventFactory.hand(offHand);
    }

    static patchbukkit.itemstack.ItemStack proto(@Nullable ItemStack item) {
        return InventoryBridge.nmsToProto(CraftItemStack.asNMSCopy(item));
    }

    static List<ItemStack> items(List<patchbukkit.itemstack.ItemStack> items) {
        return items.stream().map(MachineEvents::item).collect(java.util.stream.Collectors.toCollection(ArrayList::new));
    }

    static Enchantment enchantment(String name) {
        return io.papermc.paper.registry.RegistryAccess.registryAccess()
            .getRegistry(io.papermc.paper.registry.RegistryKey.ENCHANTMENT).getOrThrow(NamespacedKey.fromString(name));
    }

    static Location location(World world, Vec3 at, float yaw, float pitch) {
        return new Location(world, at.getX(), at.getY(), at.getZ(), yaw, pitch);
    }

    /** What hit a vehicle. */
    private static org.bukkit.damage.DamageSource source(String type, boolean hasDirect, int direct, @Nullable Entity attacker) {
        Entity by = hasDirect ? entity(direct) : null;
        return PatchBukkitEventFactory.damageSource(PatchBukkitEventFactory.mapDamageType(type), by != null ? by : attacker, attacker);
    }

    private static org.bukkit.potion.PotionEffect effect(patchbukkit.entity.PotionEffectProto effect) {
        return new org.bukkit.potion.PotionEffect(
            org.bukkit.Registry.MOB_EFFECT.getOrThrow(NamespacedKey.fromString(effect.getEffectType())),
            effect.getDuration(), effect.getAmplifier(), effect.getAmbient(), effect.getShowParticles(), effect.getShowIcon());
    }

    private static org.bukkit.util.Vector vector(Vec3 vec) {
        return new org.bukkit.util.Vector(vec.getX(), vec.getY(), vec.getZ());
    }

    private static Vec3 vector(org.bukkit.util.Vector vec) {
        return Vec3.newBuilder().setX(vec.getX()).setY(vec.getY()).setZ(vec.getZ()).build();
    }

    /** The event that Paper fires right after {@code event} about the same thing. Its answer counts. */
    @Nullable
    static org.bukkit.event.Event following(org.bukkit.event.Event event, Event data) {
        return switch (event) {
            // Paper handlePlaceRecipe: the Bukkit event only after Paper's, only with listeners, and with the recipe
            // Paper's listeners left; no Bukkit recipe -> nothing is placed.
            case com.destroystokyo.paper.event.player.PlayerRecipeBookClickEvent ev -> {
                if (ev.isCancelled()
                    || org.bukkit.event.player.PlayerRecipeBookClickEvent.getHandlerList().getRegisteredListeners().length == 0) {
                    yield null;
                }
                org.bukkit.inventory.Recipe recipe = org.bukkit.Bukkit.getRecipe(ev.getRecipe());
                if (recipe == null) {
                    ev.setCancelled(true);
                    yield null;
                }
                yield new org.bukkit.event.player.PlayerRecipeBookClickEvent(ev.getPlayer(), recipe, ev.isMakeAll());
            }
            case org.bukkit.event.entity.EntityKnockbackEvent ev -> {
                var knock = data.getEntityKnockback();
                var cause = io.papermc.paper.event.entity.EntityKnockbackEvent.Cause.valueOf(knock.getCause());
                var knockback = ev.getFinalKnockback().subtract(ev.getEntity().getVelocity());
                Entity attacker = knock.hasAttackerId() ? entity(knock.getAttackerId()) : null;
                var next = attacker != null
                    ? new com.destroystokyo.paper.event.entity.EntityKnockbackByEntityEvent(
                        ev.getEntity(), attacker, cause, (float) ev.getForce(), knockback)
                    : new io.papermc.paper.event.entity.EntityKnockbackEvent(ev.getEntity(), cause, knockback);
                next.setCancelled(ev.isCancelled());
                yield next;
            }
            case org.bukkit.event.hanging.HangingBreakEvent ev -> {
                var cause = io.papermc.paper.event.entity.EntityBreakEvent.RemoveCause.valueOf(ev.getCause().name());
                var next = ev instanceof org.bukkit.event.hanging.HangingBreakByEntityEvent by
                    ? new io.papermc.paper.event.entity.EntityBreakByEntityEvent(ev.getEntity(), by.getRemover(), by.getDamageSource(), cause)
                    : new io.papermc.paper.event.entity.EntityBreakEvent(ev.getEntity(), cause);
                next.setCancelled(ev.isCancelled());
                yield next;
            }
            case org.bukkit.event.player.PlayerSpawnChangeEvent ev -> {
                var next = new com.destroystokyo.paper.event.player.PlayerSetSpawnEvent(
                    ev.getPlayer(), com.destroystokyo.paper.event.player.PlayerSetSpawnEvent.Cause.valueOf(ev.getCause().name()),
                    ev.getNewSpawn(), ev.isForced(), data.getPlayerSpawnChange().getNotify(),
                    data.getPlayerSpawnChange().getNotify() ? net.kyori.adventure.text.Component.translatable("block.minecraft.set_spawn") : null);
                next.setCancelled(ev.isCancelled());
                yield next;
            }
            case io.papermc.paper.event.player.PlayerOpenSignEvent ev when !ev.isCancelled() ->
                new org.bukkit.event.player.PlayerSignOpenEvent(
                    ev.getPlayer(), ev.getSign(), ev.getSide(),
                    org.bukkit.event.player.PlayerSignOpenEvent.Cause.valueOf(ev.getCause().name()));
            default -> null;
        };
    }

    private static io.papermc.paper.block.bed.BedEnterAction bedAction(String canSleep, String canSetSpawn, String result, @Nullable String message) {
        io.papermc.paper.block.bed.BedEnterProblem problem = switch (result) {
            case "TOO_FAR_AWAY" -> io.papermc.paper.block.bed.BedEnterProblem.TOO_FAR_AWAY;
            case "OBSTRUCTED" -> io.papermc.paper.block.bed.BedEnterProblem.OBSTRUCTED;
            case "NOT_SAFE" -> io.papermc.paper.block.bed.BedEnterProblem.NOT_SAFE;
            case "EXPLOSION" -> io.papermc.paper.block.bed.BedEnterProblem.EXPLOSION;
            case "OTHER_PROBLEM" -> io.papermc.paper.block.bed.BedEnterProblem.OTHER;
            default -> null;
        };
        return new io.papermc.paper.block.bed.BedEnterActionImpl(
            bedRule(canSleep), bedRule(canSetSpawn), problem,
            message == null ? null : net.kyori.adventure.text.serializer.gson.GsonComponentSerializer.gson().deserialize(message));
    }

    private static Location portalTarget(UUID world, Vec3 at, float yaw, float pitch) {
        return new Location(world(world), at.getX(), at.getY(), at.getZ(), yaw, pitch);
    }

    /** Whether a plugin left a traveller without a world to go to, which Paper treats like a cancel. */
    static boolean leadsNowhere(org.bukkit.event.Event event) {
        return switch (event) {
            case org.bukkit.event.player.PlayerPortalEvent ev -> ev.getTo().getWorld() == null;
            case org.bukkit.event.entity.EntityPortalEvent ev -> ev.getTo() == null || ev.getTo().getWorld() == null;
            case io.papermc.paper.event.entity.EntityPortalReadyEvent ev -> ev.getTargetWorld() == null;
            default -> false;
        };
    }

    private static io.papermc.paper.block.bed.BedRuleResult bedRule(String name) {
        return switch (name) {
            case "ALLOWED" -> io.papermc.paper.block.bed.BedRuleResult.ALLOWED;
            case "TOO_MUCH_LIGHT" -> io.papermc.paper.block.bed.BedRuleResult.TOO_MUCH_LIGHT;
            default -> io.papermc.paper.block.bed.BedRuleResult.NEVER;
        };
    }

    /** Where the other half of a bed, door or tall plant goes whose first half is placed as {@code state} at {@code block}. */
    @Nullable
    static Block secondHalf(Block block, String state) {
        return switch (org.bukkit.Bukkit.createBlockData(state)) {
            case org.bukkit.block.data.type.Bed bed when bed.getPart() == org.bukkit.block.data.type.Bed.Part.FOOT ->
                block.getRelative(bed.getFacing());
            case org.bukkit.block.data.type.Stairs ignored -> null;
            case org.bukkit.block.data.type.TrapDoor ignored -> null;
            case org.bukkit.block.data.Bisected half when half.getHalf() == org.bukkit.block.data.Bisected.Half.BOTTOM ->
                block.getRelative(org.bukkit.block.BlockFace.UP);
            default -> null;
        };
    }

    @Nullable
    static Player player(UUID uuid) {
        return PatchBukkitEventFactory.getPlayer(uuid.getValue());
    }

    static World world(UUID uuid) {
        return PatchBukkitEventFactory.getWorld(uuid.getValue());
    }

    static Block block(World world, BlockPosition pos) {
        return world.getBlockAt(pos.getX(), pos.getY(), pos.getZ());
    }
}
