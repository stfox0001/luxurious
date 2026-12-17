package org.patchbukkit.events;

import com.google.common.base.Function;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.Collections;
import java.util.EnumMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.WeakHashMap;
import java.util.logging.Level;
import java.util.logging.Logger;
import net.kyori.adventure.text.serializer.gson.GsonComponentSerializer;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.entity.EntitySpawnReason;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.LightningBolt;
import net.minecraft.world.entity.item.ItemEntity;
import org.bukkit.Location;
import org.bukkit.Material;
import org.bukkit.Sound;
import org.bukkit.SoundCategory;
import org.bukkit.World;
import org.bukkit.attribute.Attribute;
import org.bukkit.block.Block;
import org.bukkit.block.BlockFace;
import org.bukkit.block.CreatureSpawner;
import org.bukkit.block.TrialSpawner;
import org.bukkit.craftbukkit.CraftWorld;
import org.bukkit.craftbukkit.entity.CraftLivingEntity;
import org.bukkit.craftbukkit.entity.CraftPlayer;
import org.bukkit.craftbukkit.event.CraftEventFactory;
import org.bukkit.craftbukkit.inventory.CraftItemStack;
import org.bukkit.damage.DamageSource;
import org.bukkit.enchantments.Enchantment;
import org.bukkit.entity.AbstractArrow;
import org.bukkit.entity.AreaEffectCloud;
import org.bukkit.entity.Entity;
import org.bukkit.entity.ExperienceOrb;
import org.bukkit.entity.FishHook;
import org.bukkit.entity.Item;
import org.bukkit.entity.LightningStrike;
import org.bukkit.entity.LivingEntity;
import org.bukkit.entity.Player;
import org.bukkit.entity.Projectile;
import org.bukkit.entity.ThrownPotion;
import org.bukkit.entity.Vehicle;
import org.bukkit.event.Event;
import org.bukkit.event.entity.AreaEffectCloudApplyEvent;
import org.bukkit.event.entity.CreatureSpawnEvent;
import org.bukkit.event.entity.CreatureSpawnEvent.SpawnReason;
import org.bukkit.event.entity.EntityCombustByBlockEvent;
import org.bukkit.event.entity.EntityCombustByEntityEvent;
import org.bukkit.event.entity.EntityCombustEvent;
import org.bukkit.event.entity.EntityDamageEvent;
import org.bukkit.event.entity.EntityDamageEvent.DamageModifier;
import org.bukkit.event.entity.EntityDeathEvent;
import org.bukkit.event.entity.EntityDropItemEvent;
import org.bukkit.event.entity.EntityPickupItemEvent;
import org.bukkit.event.entity.EntityShootBowEvent;
import org.bukkit.event.entity.EntitySpawnEvent;
import org.bukkit.event.entity.EntityTargetEvent.TargetReason;
import org.bukkit.event.entity.EntityTargetLivingEntityEvent;
import org.bukkit.event.entity.ItemSpawnEvent;
import org.bukkit.event.entity.LingeringPotionSplashEvent;
import org.bukkit.event.entity.PlayerDeathEvent;
import org.bukkit.event.entity.PotionSplashEvent;
import org.bukkit.event.entity.ProjectileHitEvent;
import org.bukkit.event.entity.ProjectileLaunchEvent;
import org.bukkit.event.entity.SpawnerSpawnEvent;
import org.bukkit.event.entity.TrialSpawnerSpawnEvent;
import org.bukkit.event.player.PlayerDropItemEvent;
import org.bukkit.event.player.PlayerFishEvent;
import org.bukkit.event.player.PlayerItemMendEvent;
import org.bukkit.event.player.PlayerPickupArrowEvent;
import org.bukkit.event.weather.LightningStrikeEvent;
import org.bukkit.inventory.EquipmentSlot;
import org.bukkit.inventory.ItemStack;
import org.jetbrains.annotations.Nullable;
import org.patchbukkit.bootstrap.InventoryBridge;
import patchbukkit.common.BlockPosition;
import patchbukkit.events.BlockedDamage;
import patchbukkit.events.DamageModifiers;
import patchbukkit.events.DamageReductions;
import patchbukkit.events.DeathDetails;
import patchbukkit.events.DeathDrop;

/**
 * Makes the events about damage, death, projectiles and spawning like Paper's {@link CraftEventFactory}, and reads what
 * the plugins changed in them.
 */
final class EntityEvents {
    private static final Logger LOGGER = Logger.getLogger("PatchBukkit");
    private static final int KILLER_MEMORY_TICKS = 100;
    private static final double SOUND_RANGE = 16.0;
    private static final @Nullable Method SET_DEATH_DEFAULTS = resolveSetDeathDefaults();

    private static final Map<Event, Entity> SHOT_PROJECTILES = Collections.synchronizedMap(new WeakHashMap<>());

    private EntityEvents() {}

    private static @Nullable Method resolveSetDeathDefaults() {
        try {
            Method method = CraftEventFactory.class.getDeclaredMethod(
                "populateFields", net.minecraft.world.entity.LivingEntity.class, EntityDeathEvent.class);
            method.setAccessible(true);
            return method;
        } catch (ReflectiveOperationException e) {
            LOGGER.log(Level.WARNING, "Death events will have no sound", e);
            return null;
        }
    }

    /** Finds a constant by the name of Pumpkin, which may have no underscores. */
    private static <E extends Enum<E>> E enumValue(Class<E> type, String name, E fallback) {
        for (E constant : type.getEnumConstants()) {
            if (constant.name().replace("_", "").equalsIgnoreCase(name.replace("_", ""))) return constant;
        }
        return fallback;
    }

    // ---- Damage ----

    static Map<DamageModifier, Double> damageModifiers(patchbukkit.events.EntityDamageEvent ev) {
        Map<DamageModifier, Double> values = new EnumMap<>(DamageModifier.class);
        values.put(DamageModifier.BASE, (double) ev.getDamage());
        if (!ev.hasReductions()) return values;
        DamageModifiers sent = ev.getModifiers();
        DamageReductions reductions = ev.getReductions();
        values.put(DamageModifier.INVULNERABILITY_REDUCTION, (double) sent.getInvulnerabilityReduction());
        if (reductions.hasFreezingFactor()) values.put(DamageModifier.FREEZING, (double) sent.getFreezing());
        if (reductions.hasHelmetFactor()) values.put(DamageModifier.HARD_HAT, (double) sent.getHardHat());
        if (reductions.getCanBlock()) values.put(DamageModifier.BLOCKING, (double) sent.getBlocking());
        values.put(DamageModifier.ARMOR, (double) sent.getArmor());
        values.put(DamageModifier.RESISTANCE, (double) sent.getResistance());
        values.put(DamageModifier.MAGIC, (double) sent.getMagic());
        values.put(DamageModifier.ABSORPTION, (double) sent.getAbsorption());
        return values;
    }

    /** What {@link EntityDamageEvent#setDamage(double)} calculates the modifiers of the new damage with. */
    static Map<DamageModifier, Function<? super Double, Double>> damageFunctions(patchbukkit.events.EntityDamageEvent ev) {
        Map<DamageModifier, Function<? super Double, Double>> functions = new EnumMap<>(DamageModifier.class);
        functions.put(DamageModifier.BASE, damage -> -0.0);
        if (!ev.hasReductions()) return functions;
        DamageReductions reductions = ev.getReductions();
        functions.put(DamageModifier.INVULNERABILITY_REDUCTION, damage ->
            damage.floatValue() < reductions.getLastDamage() ? 0.0 : (double) -reductions.getLastDamage());
        if (reductions.hasFreezingFactor()) {
            functions.put(DamageModifier.FREEZING, damage -> -(damage - damage * reductions.getFreezingFactor()));
        }
        if (reductions.hasHelmetFactor()) {
            functions.put(DamageModifier.HARD_HAT, damage -> -(damage - damage * reductions.getHelmetFactor()));
        }
        if (reductions.getCanBlock()) {
            functions.put(DamageModifier.BLOCKING, damage -> (double) -blockedDamage(reductions, damage.floatValue()));
        }
        functions.put(DamageModifier.ARMOR, damage -> -(damage - afterArmor(reductions, damage.floatValue())));
        functions.put(DamageModifier.RESISTANCE, damage -> {
            if (reductions.getResistanceLevel() == 0) return -0.0;
            float kept = damage.floatValue() * (25 - reductions.getResistanceLevel() * 5);
            return -(damage - Math.max(kept / 25.0f, 0.0f));
        });
        functions.put(DamageModifier.MAGIC, damage -> -(damage - afterProtection(reductions, damage.floatValue())));
        functions.put(DamageModifier.ABSORPTION, damage ->
            -Math.max(damage - Math.max(damage - reductions.getAbsorption(), 0.0), 0.0));
        return functions;
    }

    private static float blockedDamage(DamageReductions reductions, float damage) {
        float blocked = 0.0f;
        for (BlockedDamage reduction : reductions.getBlockedList()) {
            blocked += Math.clamp(reduction.getBase() + reduction.getFactor() * damage, 0.0f, Math.max(damage, 0.0f));
        }
        return Math.clamp(blocked, 0.0f, Math.max(damage, 0.0f));
    }

    /** {@code CombatRules.getDamageAfterAbsorb} */
    private static float afterArmor(DamageReductions reductions, float damage) {
        float toughness = 2.0f + reductions.getArmorToughness() / 4.0f;
        float armor = Math.max(
            Math.min(reductions.getArmor() - damage / toughness, 20.0f), reductions.getArmor() * 0.2f);
        float effectiveness = Math.clamp(armor / 25.0f + reductions.getArmorEffectivenessChange(), 0.0f, 1.0f);
        return damage * (1.0f - effectiveness);
    }

    /** {@code LivingEntity.getDamageAfterMagicAbsorb} */
    private static float afterProtection(DamageReductions reductions, float damage) {
        if (reductions.getProtection() <= 0.0f) return damage;
        return damage <= 0.0f ? 0.0f : damage * (1.0f - Math.clamp(reductions.getProtection(), 0.0f, 20.0f) / 25.0f);
    }

    private static float damage(EntityDamageEvent event, DamageModifier modifier) {
        return event.isApplicable(modifier) ? (float) event.getDamage(modifier) : 0.0f;
    }

    private static patchbukkit.events.EntityDamageEvent changedDamage(EntityDamageEvent event) {
        return patchbukkit.events.EntityDamageEvent.newBuilder()
            .setDamage((float) event.getDamage())
            .setModifiers(DamageModifiers.newBuilder()
                .setInvulnerabilityReduction(damage(event, DamageModifier.INVULNERABILITY_REDUCTION))
                .setFreezing(damage(event, DamageModifier.FREEZING))
                .setHardHat(damage(event, DamageModifier.HARD_HAT))
                .setBlocking(damage(event, DamageModifier.BLOCKING))
                .setArmor(damage(event, DamageModifier.ARMOR))
                .setResistance(damage(event, DamageModifier.RESISTANCE))
                .setMagic(damage(event, DamageModifier.MAGIC))
                .setAbsorption(damage(event, DamageModifier.ABSORPTION)))
            .build();
    }

    // ---- Death ----

    /** The drops of a death event and what they and the sound were like before the plugins got them. */
    private static final class Drops extends ArrayList<ItemStack> {
        private final transient List<ItemStack> sent;
        private final transient List<ItemStack> copies;
        private transient Sound sound;
        private transient SoundCategory category;
        private float volume;
        private float pitch;

        private Drops(List<DeathDrop> drops) {
            for (DeathDrop drop : drops) {
                add(CraftItemStack.asBukkitMirror(InventoryBridge.protoToNms(drop.getItem())));
            }
            sent = List.copyOf(this);
            copies = sent.stream().map(ItemStack::clone).toList();
        }

        private void rememberSound(EntityDeathEvent event) {
            sound = event.getDeathSound();
            category = event.getDeathSoundCategory();
            volume = event.getDeathSoundVolume();
            pitch = event.getDeathSoundPitch();
        }

        private boolean hasSoundOf(EntityDeathEvent event) {
            return sound == event.getDeathSound()
                && category == event.getDeathSoundCategory()
                && volume == event.getDeathSoundVolume()
                && pitch == event.getDeathSoundPitch();
        }

        /** The untouched stacks go back by number, because not everything about a stack survives the way. */
        private List<DeathDrop> changed() {
            List<DeathDrop> result = new ArrayList<>(size());
            boolean[] returned = new boolean[sent.size()];
            for (ItemStack stack : this) {
                if (stack == null || stack.isEmpty()) continue;
                int index = 0;
                while (index < returned.length
                        && (returned[index] || sent.get(index) != stack || !copies.get(index).equals(stack))) {
                    index++;
                }
                if (index < returned.length) {
                    returned[index] = true;
                    result.add(DeathDrop.newBuilder().setSentIndex(index).build());
                } else {
                    result.add(drop(stack));
                }
            }
            return result;
        }
    }

    private static DeathDrop drop(ItemStack stack) {
        return DeathDrop.newBuilder().setItem(InventoryBridge.nmsToProto(CraftItemStack.asNMSCopy(stack))).build();
    }

    static @Nullable Event death(patchbukkit.events.EntityDeathEvent ev) {
        if (!(PatchBukkitEventFactory.getEntity(ev.getEntityId()) instanceof LivingEntity entity)) return null;
        DeathDetails details = ev.getDetails();
        Drops drops = new Drops(details.getDropsList());
        return completeDeath(
            new EntityDeathEvent(entity, deathSource(details), drops, ev.getDroppedExp()), drops, details);
    }

    static @Nullable Event death(Player player, patchbukkit.events.PlayerDeathEvent ev) {
        DeathDetails details = ev.getDetails();
        Drops drops = new Drops(details.getDropsList());
        var event = new PlayerDeathEvent(
            player,
            deathSource(details),
            drops,
            ev.getDroppedExp(),
            ev.getNewExp(),
            0,
            ev.getNewLevel(),
            PatchBukkitEventFactory.parseJsonOrPlain(ev.getDeathMessage()),
            ev.getShowDeathMessages(),
            true
        );
        event.setKeepInventory(ev.getKeepInventory());
        event.setKeepLevel(ev.getKeepLevel());
        if (ev.hasDeathScreenMessage()) {
            event.deathScreenMessageOverride(PatchBukkitEventFactory.parseJsonOrPlain(ev.getDeathScreenMessage()));
        }
        return completeDeath(event, drops, details);
    }

    private static DamageSource deathSource(DeathDetails details) {
        Entity causing = details.hasCausingEntityId()
            ? PatchBukkitEventFactory.getEntity(details.getCausingEntityId())
            : null;
        Entity damager = details.hasDamagerId() ? PatchBukkitEventFactory.getEntity(details.getDamagerId()) : causing;
        return PatchBukkitEventFactory.damageSource(
            PatchBukkitEventFactory.mapDamageType(details.getDamageType()), damager, causing);
    }

    private static Event completeDeath(EntityDeathEvent event, Drops drops, DeathDetails details) {
        var victim = ((CraftLivingEntity) event.getEntity()).getHandle();
        if (details.hasKillerId() && PatchBukkitEventFactory.getEntity(details.getKillerId()) instanceof CraftPlayer killer) {
            victim.setLastHurtByPlayer(killer.getHandle(), KILLER_MEMORY_TICKS);
        } else {
            victim.setLastHurtByPlayer((net.minecraft.world.entity.player.Player) null, 0);
        }
        // Asking brings the maximum health of the mirror up to date, which limits the revive health.
        event.getEntity().getAttribute(Attribute.MAX_HEALTH);
        try {
            if (SET_DEATH_DEFAULTS != null) SET_DEATH_DEFAULTS.invoke(null, victim, event);
        } catch (ReflectiveOperationException e) {
            LOGGER.log(Level.WARNING, "No death sound for " + event.getEntity().getType(), e);
        }
        event.setShouldPlayDeathSound(details.getPlayDeathSound());
        try {
            event.setReviveHealth(details.getReviveHealth());
        } catch (IllegalArgumentException ignored) {
            // The default stays if Paper considers the health of Pumpkin impossible.
        }
        drops.rememberSound(event);
        return event;
    }

    private static DeathDetails changedDeath(EntityDeathEvent event) {
        var details = DeathDetails.newBuilder()
            .setReviveHealth((float) event.getReviveHealth())
            .setPlayDeathSound(event.shouldPlayDeathSound());
        if (event.getDrops() instanceof Drops drops) {
            details.addAllDrops(drops.changed());
            if (event.shouldPlayDeathSound() && !drops.hasSoundOf(event)) {
                details.setPlayDeathSound(false);
                if (!event.isCancelled()) playDeathSound(event);
            }
        }
        return details.build();
    }

    private static void playDeathSound(EntityDeathEvent event) {
        if (event.getDeathSound() == null || event.getDeathSoundCategory() == null) return;
        Location location = event.getEntity().getLocation();
        double range = SOUND_RANGE * Math.max(event.getDeathSoundVolume(), 1.0f);
        for (Player player : location.getWorld().getPlayers()) {
            if (!player.equals(event.getEntity()) && player.getLocation().distanceSquared(location) < range * range) {
                player.playSound(
                    location,
                    event.getDeathSound(),
                    event.getDeathSoundCategory(),
                    event.getDeathSoundVolume(),
                    event.getDeathSoundPitch()
                );
            }
        }
    }

    private static patchbukkit.events.PlayerDeathEvent changedPlayerDeath(PlayerDeathEvent event) {
        var changed = patchbukkit.events.PlayerDeathEvent.newBuilder()
            .setDroppedExp(event.shouldDropExperience() ? event.getDroppedExp() : 0)
            .setKeepInventory(event.getKeepInventory())
            .setClearDeathMessage(event.deathMessage() == null)
            .setDetails(changedDeath(event))
            .setShowDeathMessages(event.getShowDeathMessages())
            .setKeepLevel(event.getKeepLevel())
            .setNewLevel(event.getNewLevel())
            .setNewExp(event.getNewExp());
        if (event.deathMessage() != null) {
            changed.setDeathMessage(GsonComponentSerializer.gson().serialize(event.deathMessage()));
        }
        if (event.deathScreenMessageOverride() != null) {
            changed.setDeathScreenMessage(GsonComponentSerializer.gson().serialize(event.deathScreenMessageOverride()));
        }
        for (ItemStack stack : event.getItemsToKeep()) {
            if (stack != null && !stack.isEmpty()) changed.addItemsToKeep(drop(stack));
        }
        return changed.build();
    }

    // ---- Spawning ----

    static @Nullable Event spawnerSpawn(patchbukkit.events.SpawnerSpawnEvent ev) {
        Entity entity = PatchBukkitEventFactory.getEntity(ev.getEntityId());
        if (entity == null) return null;
        Block block = entity.getWorld().getBlockAt(ev.getSpawnerPosX(), ev.getSpawnerPosY(), ev.getSpawnerPosZ());
        return new SpawnerSpawnEvent(entity, block.getState() instanceof CreatureSpawner spawner ? spawner : null);
    }

    static @Nullable Event trialSpawnerSpawn(patchbukkit.events.TrialSpawnerSpawnEvent ev) {
        Entity entity = PatchBukkitEventFactory.getEntity(ev.getEntityId());
        if (entity == null) return null;
        Block block = entity.getWorld().getBlockAt(ev.getSpawnerPosX(), ev.getSpawnerPosY(), ev.getSpawnerPosZ());
        return block.getState() instanceof TrialSpawner spawner ? new TrialSpawnerSpawnEvent(entity, spawner) : null;
    }

    /** Pumpkin sends this for every entity, Paper has an event of its own for most of them. */
    static @Nullable Event spawn(patchbukkit.events.EntitySpawnEvent ev) {
        Entity entity = PatchBukkitEventFactory.getEntity(ev.getEntityId());
        return switch (entity) {
            case null -> null;
            case LivingEntity living -> new CreatureSpawnEvent(
                living, enumValue(SpawnReason.class, ev.getSpawnReason(), SpawnReason.DEFAULT));
            case Item item -> null;
            case Projectile projectile -> null;
            case Vehicle vehicle -> new org.bukkit.event.vehicle.VehicleCreateEvent(vehicle);
            case LightningStrike lightning -> null;
            default -> new EntitySpawnEvent(entity);
        };
    }

    static @Nullable Event itemSpawn(patchbukkit.events.ItemSpawnEvent ev) {
        return PatchBukkitEventFactory.getEntity(ev.getEntityId()) instanceof Item item ? new ItemSpawnEvent(item) : null;
    }

    static @Nullable Event lightning(World world, patchbukkit.events.LightningStrikeEvent ev) {
        ServerLevel level = ((CraftWorld) world).getHandle();
        LightningBolt bolt = EntityTypes.LIGHTNING_BOLT.create(level, EntitySpawnReason.EVENT);
        if (bolt == null) return null;
        bolt.setPos(ev.getPosX(), ev.getPosY(), ev.getPosZ());
        bolt.setVisualOnly(ev.getIsEffect());
        return new LightningStrikeEvent(
            world, (LightningStrike) bolt.getBukkitEntity(), LightningStrikeEvent.Cause.WEATHER);
    }

    // ---- Projectiles ----

    private static @Nullable Entity entityOrNull(boolean known, int entityId) {
        return known ? PatchBukkitEventFactory.getEntity(entityId) : null;
    }

    private static @Nullable Block hitBlock(Entity projectile, boolean hit, BlockPosition pos) {
        return hit ? projectile.getWorld().getBlockAt(pos.getX(), pos.getY(), pos.getZ()) : null;
    }

    private static @Nullable BlockFace hitFace(String face) {
        return face.isEmpty() ? null : BlockFace.valueOf(face);
    }

    static @Nullable Event launch(patchbukkit.events.ProjectileLaunchEvent ev) {
        Entity entity = PatchBukkitEventFactory.getEntity(ev.getEntityId());
        return entity instanceof Projectile ? new ProjectileLaunchEvent(entity) : null;
    }

    static @Nullable Event hit(patchbukkit.events.ProjectileHitEvent ev) {
        if (!(PatchBukkitEventFactory.getEntity(ev.getEntityId()) instanceof Projectile projectile)) return null;
        return new ProjectileHitEvent(
            projectile,
            entityOrNull(ev.getHitEntityId() != -1, ev.getHitEntityId()),
            hitBlock(projectile, ev.hasHitBlock(), ev.getHitBlock()),
            hitFace(ev.getHitFace())
        );
    }

    static @Nullable Event shootBow(patchbukkit.events.EntityShootBowEvent ev) {
        Entity projectile = PatchBukkitEventFactory.getEntity(ev.getProjectileId());
        if (!(PatchBukkitEventFactory.getEntity(ev.getEntityId()) instanceof LivingEntity shooter) || projectile == null) {
            return null;
        }
        var event = new EntityShootBowEvent(
            shooter,
            CraftItemStack.asBukkitMirror(InventoryBridge.protoToNms(ev.getWeapon())),
            CraftItemStack.asBukkitMirror(InventoryBridge.protoToNms(ev.getConsumable())),
            projectile,
            ev.getOffHand() ? EquipmentSlot.OFF_HAND : EquipmentSlot.HAND,
            ev.getForce(),
            true
        );
        SHOT_PROJECTILES.put(event, projectile);
        return event;
    }

    static @Nullable Event splash(patchbukkit.events.PotionSplashEvent ev) {
        if (!(PatchBukkitEventFactory.getEntity(ev.getEntityId()) instanceof ThrownPotion potion)) return null;
        Map<LivingEntity, Double> affected = new LinkedHashMap<>();
        for (int i = 0; i < ev.getAffectedEntitiesCount(); i++) {
            if (PatchBukkitEventFactory.getEntity(ev.getAffectedEntities(i)) instanceof LivingEntity living) {
                affected.put(living, ev.getIntensities(i));
            }
        }
        return new PotionSplashEvent(
            potion,
            entityOrNull(ev.hasHitEntityId(), ev.getHitEntityId()),
            hitBlock(potion, ev.hasHitBlock(), ev.getHitBlock()),
            hitFace(ev.getHitFace()),
            affected
        );
    }

    static @Nullable Event lingeringSplash(patchbukkit.events.LingeringPotionSplashEvent ev) {
        if (!(PatchBukkitEventFactory.getEntity(ev.getEntityId()) instanceof ThrownPotion potion)
                || !(PatchBukkitEventFactory.getEntity(ev.getCloudId()) instanceof AreaEffectCloud cloud)) {
            return null;
        }
        var event = new LingeringPotionSplashEvent(
            potion,
            entityOrNull(ev.hasHitEntityId(), ev.getHitEntityId()),
            hitBlock(potion, ev.hasHitBlock(), ev.getHitBlock()),
            hitFace(ev.getHitFace()),
            cloud
        );
        event.allowsEmptyCreation(ev.getAllowEmptyCloud());
        return event;
    }

    static @Nullable Event cloudApply(patchbukkit.events.AreaEffectCloudApplyEvent ev) {
        if (!(PatchBukkitEventFactory.getEntity(ev.getEntityId()) instanceof AreaEffectCloud cloud)) return null;
        List<LivingEntity> affected = new ArrayList<>();
        for (int id : ev.getAffectedEntitiesList()) {
            if (PatchBukkitEventFactory.getEntity(id) instanceof LivingEntity living) affected.add(living);
        }
        return new AreaEffectCloudApplyEvent(cloud, affected);
    }

    static @Nullable Event fish(Player player, patchbukkit.events.PlayerFishEvent ev) {
        if (!(PatchBukkitEventFactory.getEntityByUuid(ev.getHookUuid().getValue()) instanceof FishHook hook)) return null;
        var state = PlayerFishEvent.State.valueOf(ev.getState());
        boolean byHand = switch (state) {
            case BITE, LURED, FAILED_ATTEMPT -> false;
            default -> true;
        };
        var event = new PlayerFishEvent(
            player,
            ev.hasCaughtUuid() ? PatchBukkitEventFactory.getEntityByUuid(ev.getCaughtUuid().getValue()) : null,
            hook,
            !byHand ? null : ev.getHand().equals("Left") ? EquipmentSlot.OFF_HAND : EquipmentSlot.HAND,
            state
        );
        event.setExpToDrop(ev.getExpToDrop());
        return event;
    }

    // ---- Fire ----

    static @Nullable Event combust(patchbukkit.events.EntityCombustEvent ev) {
        Entity entity = PatchBukkitEventFactory.getEntity(ev.getEntityId());
        return entity == null ? null : new EntityCombustEvent(entity, ev.getDurationSecs());
    }

    static @Nullable Event combust(patchbukkit.events.EntityCombustByBlockEvent ev) {
        Entity entity = PatchBukkitEventFactory.getEntity(ev.getEntityId());
        return entity == null ? null : new EntityCombustByBlockEvent(
            entity.getWorld().getBlockAt(ev.getCombusterX(), ev.getCombusterY(), ev.getCombusterZ()),
            entity,
            ev.getDuration()
        );
    }

    static @Nullable Event combust(patchbukkit.events.EntityCombustByEntityEvent ev) {
        Entity entity = PatchBukkitEventFactory.getEntity(ev.getEntityId());
        Entity combuster = PatchBukkitEventFactory.getEntity(ev.getCombusterId());
        if (entity == null) return null;
        return combuster == null
            ? new EntityCombustEvent(entity, ev.getDuration())
            : new EntityCombustByEntityEvent(combuster, entity, ev.getDuration());
    }

    // ---- Items and targets ----

    /** An item that is in no world, for events that Pumpkin fires before it makes the item. */
    private static Item unplacedItem(Location location, ItemStack stack) {
        ServerLevel level = ((CraftWorld) location.getWorld()).getHandle();
        return (Item) new ItemEntity(
            level, location.getX(), location.getY(), location.getZ(), CraftItemStack.asNMSCopy(stack)).getBukkitEntity();
    }

    private static @Nullable ItemStack stack(String name, int count) {
        Material material = Material.matchMaterial(name);
        return material == null || material.isAir() || count <= 0 ? null : new ItemStack(material, count);
    }

    static @Nullable Event drop(Player player, patchbukkit.events.PlayerDropItemEvent ev) {
        ItemStack stack = stack(ev.getItemName(), ev.getCount());
        return stack == null ? null : new PlayerDropItemEvent(player, unplacedItem(player.getEyeLocation(), stack));
    }

    static @Nullable Event drop(patchbukkit.events.EntityDropItemEvent ev) {
        Entity entity = PatchBukkitEventFactory.getEntity(ev.getEntityId());
        ItemStack stack = stack(ev.getItemName(), ev.getCount());
        return entity == null || stack == null
            ? null
            : new EntityDropItemEvent(entity, unplacedItem(entity.getLocation(), stack));
    }

    static @Nullable Event pickup(patchbukkit.events.EntityPickupItemEvent ev) {
        if (!(PatchBukkitEventFactory.getEntity(ev.getEntityId()) instanceof LivingEntity entity)
                || !(PatchBukkitEventFactory.getEntity(ev.getItemId()) instanceof Item item)) {
            return null;
        }
        ItemStack stack = item.getItemStack().isEmpty()
            ? stack(ev.getItemName(), ev.getCount())
            : item.getItemStack().asQuantity(ev.getCount());
        if (stack == null) return null;
        int picked = ev.getCount();
        if (entity instanceof CraftPlayer player) {
            // Reading the inventory brings it up to date.
            player.getInventory();
            picked = Math.max(player.getHandle().getInventory().canHold(CraftItemStack.asNMSCopy(stack)), 1);
        }
        ItemStack shown = stack.asQuantity(picked);
        org.patchbukkit.bootstrap.EntityBridge.setItemStackInPaperOnly(item, shown);
        EntityPickupItemEvent event = new EntityPickupItemEvent(entity, item, ev.getCount() - picked);
        PICKUPS.put(event, new Pickup(shown.clone(), ev.getCount()));
        return event;
    }

    /**
     * Paper {@code ItemEntity.playerTouch}: before a player's {@link EntityPickupItemEvent}, the
     * {@link org.bukkit.event.player.PlayerAttemptPickupItemEvent} (showing the whole ground stack)
     * and the {@link org.bukkit.event.player.PlayerPickupItemEvent} (showing the part that fits,
     * cancelled when the player cannot pick up items) fire; a cancel of either ends the pickup.
     *
     * @return whether one of them was cancelled
     */
    @SuppressWarnings("deprecation")
    static boolean playerPickupCancelled(EntityPickupItemEvent event, java.util.function.Consumer<Event> dispatch) {
        if (!(event.getEntity() instanceof Player player)) return false;
        Pickup pickup = PICKUPS.get(event);
        if (pickup == null) return false;
        Item item = event.getItem();
        int remaining = event.getRemaining();
        if (org.bukkit.event.player.PlayerAttemptPickupItemEvent.getHandlerList().getRegisteredListeners().length > 0) {
            ItemStack whole = pickup.shown().asQuantity(pickup.count());
            org.patchbukkit.bootstrap.EntityBridge.setItemStackInPaperOnly(item, whole);
            var attempt = new org.bukkit.event.player.PlayerAttemptPickupItemEvent(player, item, remaining);
            dispatch.accept(attempt);
            if (whole.equals(item.getItemStack())) {
                org.patchbukkit.bootstrap.EntityBridge.setItemStackInPaperOnly(item, pickup.shown());
            }
            if (attempt.isCancelled()) return true;
        }
        if (org.bukkit.event.player.PlayerPickupItemEvent.getHandlerList().getRegisteredListeners().length > 0) {
            var playerEvent = new org.bukkit.event.player.PlayerPickupItemEvent(player, item, remaining);
            playerEvent.setCancelled(!player.getCanPickupItems());
            dispatch.accept(playerEvent);
            if (playerEvent.isCancelled()) return true;
        } else if (!player.getCanPickupItems()) {
            // Paper cancels the event up front; with no listener it stays cancelled.
            return true;
        }
        return false;
    }

    /** The stack a pickup event shows and the count of the whole ground stack. */
    private record Pickup(ItemStack shown, int count) {}

    private static final java.util.Map<EntityPickupItemEvent, Pickup> PICKUPS =
        java.util.Collections.synchronizedMap(new java.util.WeakHashMap<>());

    /**
     * After the listeners: Paper puts the count of an unchanged stack back (ItemEntity.playerTouch,
     * {@code itemStack.setCount(canHold + remaining)}). A stack a listener set is Pumpkin's already.
     */
    static void afterPickup(EntityPickupItemEvent event) {
        Pickup pickup = PICKUPS.remove(event);
        if (pickup == null) return;
        Item item = event.getItem();
        if (pickup.shown().equals(item.getItemStack())) {
            org.patchbukkit.bootstrap.EntityBridge.setItemStackInPaperOnly(item, pickup.shown().asQuantity(pickup.count()));
        }
    }

    static @Nullable Event pickupArrow(Player player, patchbukkit.events.PlayerPickupArrowEvent ev) {
        return PatchBukkitEventFactory.getEntity(ev.getArrowId()) instanceof AbstractArrow arrow
            ? new PlayerPickupArrowEvent(player, unplacedItem(arrow.getLocation(), arrow.getItemStack()), arrow)
            : null;
    }

    static @Nullable Event mend(Player player, patchbukkit.events.PlayerItemMendEvent ev) {
        if (!(PatchBukkitEventFactory.getEntity(ev.getOrbId()) instanceof ExperienceOrb orb)) return null;
        Material material = Material.matchMaterial(ev.getItemName());
        for (EquipmentSlot slot : EquipmentSlot.values()) {
            if (!player.canUseEquipmentSlot(slot)) continue;
            ItemStack stack = player.getInventory().getItem(slot);
            if (stack.getType() == material && stack.containsEnchantment(Enchantment.MENDING)) {
                return new PlayerItemMendEvent(player, stack, slot, orb, ev.getRepairAmount(), ev.getExpConsumed());
            }
        }
        return null;
    }

    static @Nullable Event target(patchbukkit.events.EntityTargetEvent ev) {
        Entity entity = PatchBukkitEventFactory.getEntity(ev.getEntityId());
        Entity target = entityOrNull(ev.getTargetId() != -1, ev.getTargetId());
        TargetReason reason = enumValue(TargetReason.class, ev.getReason(), TargetReason.UNKNOWN);
        if (entity == null) return null;
        return target == null || target instanceof LivingEntity
            ? new EntityTargetLivingEntityEvent(entity, (LivingEntity) target, reason)
            : new org.bukkit.event.entity.EntityTargetEvent(entity, target, reason);
    }

    // ---- What plugins changed ----

    /** The changed event for Pumpkin, or null if this class does not know the event. */
    static patchbukkit.events.Event.@Nullable Builder changes(Event event) {
        var changed = patchbukkit.events.Event.newBuilder();
        return switch (event) {
            case EntityDamageEvent damage -> changed.setEntityDamage(changedDamage(damage));
            case PlayerDeathEvent death -> changed.setPlayerDeath(changedPlayerDeath(death));
            case EntityDeathEvent death -> changed.setEntityDeath(patchbukkit.events.EntityDeathEvent.newBuilder()
                .setDroppedExp(death.getDroppedExp())
                .setDetails(changedDeath(death)));
            case EntityCombustByBlockEvent combust -> changed.setEntityCombustByBlock(
                patchbukkit.events.EntityCombustByBlockEvent.newBuilder().setDuration(combust.getDuration()));
            case EntityCombustByEntityEvent combust -> changed.setEntityCombustByEntity(
                patchbukkit.events.EntityCombustByEntityEvent.newBuilder().setDuration(combust.getDuration()));
            case EntityCombustEvent combust -> changed.setEntityCombust(
                patchbukkit.events.EntityCombustEvent.newBuilder().setDurationSecs(combust.getDuration()));
            case EntityShootBowEvent shot -> changed.setEntityShootBow(
                patchbukkit.events.EntityShootBowEvent.newBuilder()
                    .setSpawnProjectile(shot.getProjectile().equals(SHOT_PROJECTILES.remove(shot))));
            case PotionSplashEvent splash -> {
                var affected = patchbukkit.events.PotionSplashEvent.newBuilder();
                for (LivingEntity entity : splash.getAffectedEntities()) {
                    affected.addAffectedEntities(entity.getEntityId()).addIntensities(splash.getIntensity(entity));
                }
                yield changed.setPotionSplash(affected);
            }
            case LingeringPotionSplashEvent splash -> changed.setLingeringPotionSplash(
                patchbukkit.events.LingeringPotionSplashEvent.newBuilder()
                    .setAllowEmptyCloud(splash.allowsEmptyCreation()));
            case AreaEffectCloudApplyEvent cloud -> changed.setAreaEffectCloudApply(
                patchbukkit.events.AreaEffectCloudApplyEvent.newBuilder().addAllAffectedEntities(
                    cloud.getAffectedEntities().stream().map(Entity::getEntityId).toList()));
            case PlayerFishEvent fish -> changed.setPlayerFish(
                patchbukkit.events.PlayerFishEvent.newBuilder().setExpToDrop(fish.getExpToDrop()));
            default -> null;
        };
    }
}
