package org.patchbukkit.bootstrap;

import ca.spottedleaf.moonrise.common.util.TickThread;
import ca.spottedleaf.moonrise.patches.chunk_system.level.entity.ChunkEntitySlices;
import ca.spottedleaf.moonrise.patches.chunk_system.level.entity.EntityLookup;
import com.google.common.base.Preconditions;
import com.google.common.collect.Lists;
import com.google.protobuf.ByteString;
import io.papermc.paper.entity.TeleportFlag;
import java.io.DataOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.WeakHashMap;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentHashMap;
import java.util.function.Consumer;
import java.util.logging.Level;
import java.util.logging.Logger;
import net.bytebuddy.asm.Advice;
import net.bytebuddy.implementation.MethodDelegation;
import net.bytebuddy.implementation.bind.annotation.Argument;
import net.bytebuddy.implementation.bind.annotation.RuntimeType;
import net.bytebuddy.matcher.ElementMatchers;
import net.kyori.adventure.key.Key;
import net.kyori.adventure.text.Component;
import net.kyori.adventure.text.serializer.legacy.LegacyComponentSerializer;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.StringTag;
import net.minecraft.nbt.Tag;
import net.minecraft.resources.Identifier;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.level.FullChunkStatus;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.server.network.ServerGamePacketListenerImpl;
import net.minecraft.util.ProblemReporter;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.effect.MobEffect;
import net.minecraft.world.effect.MobEffectInstance;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntitySpawnReason;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.Leashable;
import net.minecraft.world.entity.LightningBolt;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.PositionMoveRotation;
import net.minecraft.world.entity.Relative;
import net.minecraft.world.entity.ai.attributes.AttributeInstance;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.entity.decoration.painting.Painting;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.entity.Visibility;
import net.minecraft.world.level.portal.TeleportTransition;
import net.minecraft.world.level.storage.TagValueInput;
import net.minecraft.world.level.storage.TagValueOutput;
import net.minecraft.world.phys.Vec3;
import org.bukkit.Bukkit;
import org.bukkit.Location;
import org.bukkit.NamespacedKey;
import org.bukkit.Registry;
import org.bukkit.World;
import org.bukkit.attribute.Attribute;
import org.bukkit.attribute.AttributeModifier;
import org.bukkit.craftbukkit.CraftChunk;
import org.bukkit.craftbukkit.CraftServer;
import org.bukkit.craftbukkit.CraftWorld;
import org.bukkit.craftbukkit.attribute.CraftAttributeInstance;
import org.bukkit.craftbukkit.entity.CraftEntity;
import org.bukkit.craftbukkit.entity.CraftHumanEntity;
import org.bukkit.craftbukkit.entity.CraftItem;
import org.bukkit.craftbukkit.entity.CraftLivingEntity;
import org.bukkit.craftbukkit.entity.CraftPlayer;
import org.bukkit.craftbukkit.util.CraftLocation;
import org.bukkit.entity.Player;
import org.bukkit.entity.Pose;
import org.bukkit.event.player.PlayerChangedWorldEvent;
import org.bukkit.event.player.PlayerTeleportEvent;
import org.bukkit.potion.PotionEffect;
import org.bukkit.potion.PotionEffectType;
import org.bukkit.util.Vector;
import org.patchbukkit.bridge.BridgeUtils;
import org.patchbukkit.bridge.NativeFastPathFfi;
import org.patchbukkit.network.VirtualChannelManager;
import org.spigotmc.AsyncCatcher;
import patchbukkit.bridge.NativeBridgeFfi;
import patchbukkit.entity.AddPotionEffectRequest;
import patchbukkit.entity.AttackEntityRequest;
import patchbukkit.entity.AttributeModifierProto;
import patchbukkit.entity.DamageEntityRequest;
import patchbukkit.entity.EntityHealthResponse;
import patchbukkit.entity.EntityHurtState;
import patchbukkit.entity.EntityInfoResponse;
import patchbukkit.entity.EntityMetadataResponse;
import patchbukkit.entity.EntityNbt;
import patchbukkit.entity.EntityPassengersResponse;
import patchbukkit.entity.EntityVelocityResponse;
import patchbukkit.entity.GetEntityAttributeRequest;
import patchbukkit.entity.GetEntityAttributeResponse;
import patchbukkit.entity.GetEntityIdResponse;
import patchbukkit.entity.GetEntityInfoRequest;
import patchbukkit.entity.GetEntityUuidRequest;
import patchbukkit.entity.GetEntityUuidResponse;
import patchbukkit.entity.GetPotionEffectsResponse;
import patchbukkit.entity.IsOnGroundResponse;
import patchbukkit.entity.ModifyEntityAttributeModifierRequest;
import patchbukkit.entity.ModifyEntityPassengerRequest;
import patchbukkit.entity.ModifyScoreboardTagRequest;
import patchbukkit.entity.PotionEffectProto;
import patchbukkit.entity.RemovePotionEffectRequest;
import patchbukkit.entity.SetEntityAbsorptionRequest;
import patchbukkit.entity.SetEntityAttributeBaseRequest;
import patchbukkit.entity.SetEntityHealthRequest;
import patchbukkit.entity.SetEntityMetadataRequest;
import patchbukkit.entity.SetEntityPoseRequest;
import patchbukkit.entity.SetEntityVelocityRequest;
import patchbukkit.entity.SwingHandRequest;
import patchbukkit.world.GetWorldEntitiesRequest;
import patchbukkit.world.GetWorldEntitiesResponse;
import patchbukkit.world.SpawnWorldEntityRequest;
import patchbukkit.world.SpawnWorldEntityResponse;

/**
 * Bridges Paper's NMS entity tracking, lifecycle, metadata, living health/damage/effects/attributes,
 * and passenger relationships between Bukkit/NMS and Pumpkin via FFI.
 */
public final class EntityBridge {

    private static final Logger LOGGER = Logger.getLogger("PatchBukkit");
    private static final String BUKKIT_VALUES = "BukkitValues";
    private static final Set<UUID> MIRRORED_FROM_PUMPKIN = ConcurrentHashMap.newKeySet();
    /** Entities an event is or was about before Pumpkin put them into the world. */
    private static final Map<UUID, Entity> UNPLACED = new ConcurrentHashMap<>();
    /** The mirrored entities that exist in Pumpkin, players excluded. */
    private static final Set<UUID> IN_PUMPKIN = ConcurrentHashMap.newKeySet();
    /** Tick of the last {@link #refreshEntities} of each level; primary thread only. */
    private static final Map<ServerLevel, Integer> REFRESHED = new WeakHashMap<>();
    private static final Map<ItemEntity, Integer> PULLED_ITEMS = new WeakHashMap<>();
    private static final ThreadLocal<Boolean> SYNCING = ThreadLocal.withInitial(() -> false);
    private static final Map<org.bukkit.attribute.AttributeInstance, UUID> ATTRIBUTE_OWNERS =
        Collections.synchronizedMap(new WeakHashMap<>());
    private static final java.lang.reflect.Method INTERNAL_SET_ABSORPTION_METHOD = resolveInternalSetAbsorptionMethod();

    private static java.lang.reflect.Method resolveInternalSetAbsorptionMethod() {
        try {
            java.lang.reflect.Method m = LivingEntity.class.getDeclaredMethod("internalSetAbsorptionAmount", float.class);
            m.setAccessible(true);
            return m;
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static void setAbsorptionBypassClamp(LivingEntity handle, float amount) {
        if (handle == null) return;
        float safe = Float.isFinite(amount) && amount >= 0.0f ? amount : 0.0f;
        if (INTERNAL_SET_ABSORPTION_METHOD != null) {
            try {
                INTERNAL_SET_ABSORPTION_METHOD.invoke(handle, safe);
                return;
            } catch (Throwable ignored) {}
        }
        handle.setAbsorptionAmount(safe);
    }

    private EntityBridge() {}

    public static void patch() {
        try {
            // 1. Intercept EntityLookup.getEntityStatus and new entities
            BridgePatcher.register(EntityLookup.class, "EntityBridge", builder -> builder
                .method(ElementMatchers.named("getEntityStatus").and(ElementMatchers.takesArguments(Entity.class)))
                .intercept(MethodDelegation.to(EntityLookupInterceptor.class))
                .visit(Advice.to(OnAddEntityAdvice.class).on(
                    ElementMatchers.named("addEntity").and(ElementMatchers.takesArguments(Entity.class, boolean.class, boolean.class))
                ))
            );

            BridgePatcher.register(ChunkEntitySlices.class, "EntityBridge", builder -> builder
                .visit(Advice.to(OnEntityChunkStatusAdvice.class).on(
                    ElementMatchers.isConstructor().or(ElementMatchers.named("updateStatus"))
                ))
            );

            // 2. Intercept ServerLevel$EntityCallbacks for tracking end
            BridgePatcher.registerByName(
                "net.minecraft.server.level.ServerLevel$EntityCallbacks",
                "EntityBridge",
                builder -> builder
                    .visit(Advice.to(OnTrackingEndAdvice.class).on(
                        ElementMatchers.named("onTrackingEnd").and(ElementMatchers.takesArguments(Entity.class))
                    ))
            );

            // 3. Intercept CraftEntity state, metadata, scoreboard tags, rotation, and passengers
            BridgePatcher.register(CraftEntity.class, "EntityBridge", builder -> builder
                .visit(Advice.to(OnTeleportAdvice.class).on(ElementMatchers.named("teleport0")))
                .visit(Advice.to(OnCheckValidityAdvice.class).on(
                    ElementMatchers.namedOneOf("isValid", "isDead", "isInWorld").and(ElementMatchers.takesNoArguments())
                ))
                .visit(Advice.to(OnEntityGetNearbyAdvice.class).on(
                    ElementMatchers.named("getNearbyEntities").and(ElementMatchers.takesArguments(3))
                ))
                .visit(Advice.to(OnTeleportAsyncAdvice.class).on(
                    ElementMatchers.named("teleportAsync").and(ElementMatchers.takesArguments(3))
                ))
                .visit(Advice.to(OnSetVelocityAdvice.class).on(
                    ElementMatchers.named("setVelocity").and(ElementMatchers.takesArguments(Vector.class))
                ))
                .visit(Advice.to(OnSyncStateAdvice.class).on(
                    ElementMatchers.named("getLocation")
                        .or(ElementMatchers.namedOneOf(
                            "getVelocity", "getBoundingBox", "getX", "getY", "getZ", "getYaw", "getPitch"
                        ).and(ElementMatchers.takesNoArguments()))
                ))
                .visit(Advice.to(OnGetLocationAdvice.class).on(ElementMatchers.named("getLocation")))
                .visit(Advice.to(OnIsOnGroundAdvice.class).on(
                    ElementMatchers.named("isOnGround").and(ElementMatchers.takesNoArguments())
                ))
                .visit(Advice.to(OnSetPoseAdvice.class).on(
                    ElementMatchers.named("setPose").and(ElementMatchers.takesArguments(Pose.class, boolean.class))
                ))
                .visit(Advice.to(OnGetEntityIdAdvice.class).on(
                    ElementMatchers.named("getEntityId").and(ElementMatchers.takesNoArguments())
                ))
                .visit(Advice.to(OnSetRotationAdvice.class).on(
                    ElementMatchers.named("setRotation").and(ElementMatchers.takesArguments(float.class, float.class))
                ))
                .visit(Advice.to(OnSyncMetadataAdvice.class).on(
                    ElementMatchers.named("customName").and(ElementMatchers.takesNoArguments())
                        .or(ElementMatchers.named("getCustomName").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("isCustomNameVisible").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("getFireTicks").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("isVisualFire").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("getVisualFire").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("getFreezeTicks").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("isGlowing").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("isInvisible").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("isSilent").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("hasGravity").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("isMarkedInvulnerable").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("getFallDistance").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("getScoreboardTags").and(ElementMatchers.takesNoArguments()))
                ))
                .visit(Advice.to(OnSetCustomNameComponentAdvice.class).on(
                    ElementMatchers.named("customName").and(ElementMatchers.takesArguments(Component.class))
                ))
                .visit(Advice.to(OnSetCustomNameStringAdvice.class).on(
                    ElementMatchers.named("setCustomName").and(ElementMatchers.takesArguments(String.class))
                ))
                .visit(Advice.to(OnSetCustomNameVisibleAdvice.class).on(
                    ElementMatchers.named("setCustomNameVisible").and(ElementMatchers.takesArguments(boolean.class))
                ))
                .visit(Advice.to(OnSetFireTicksAdvice.class).on(
                    ElementMatchers.named("setFireTicks").and(ElementMatchers.takesArguments(int.class))
                ))
                .visit(Advice.to(OnSetVisualFireAdvice.class).on(
                    ElementMatchers.named("setVisualFire").and(ElementMatchers.takesArguments(boolean.class))
                ))
                .visit(Advice.to(OnSetFreezeTicksAdvice.class).on(
                    ElementMatchers.named("setFreezeTicks").and(ElementMatchers.takesArguments(int.class))
                ))
                .visit(Advice.to(OnSetVisibleByDefaultAdvice.class).on(
                    ElementMatchers.named("setVisibleByDefault").and(ElementMatchers.takesArguments(boolean.class))
                ))
                .visit(Advice.to(OnSetGlowingAdvice.class).on(
                    ElementMatchers.named("setGlowing").and(ElementMatchers.takesArguments(boolean.class))
                ))
                .visit(Advice.to(OnSetInvisibleAdvice.class).on(
                    ElementMatchers.named("setInvisible").and(ElementMatchers.takesArguments(boolean.class))
                ))
                .visit(Advice.to(OnSetSilentAdvice.class).on(
                    ElementMatchers.named("setSilent").and(ElementMatchers.takesArguments(boolean.class))
                ))
                .visit(Advice.to(OnSetGravityAdvice.class).on(
                    ElementMatchers.named("setGravity").and(ElementMatchers.takesArguments(boolean.class))
                ))
                .visit(Advice.to(OnSetInvulnerableAdvice.class).on(
                    ElementMatchers.named("setInvulnerable").and(ElementMatchers.takesArguments(boolean.class))
                ))
                .visit(Advice.to(OnSetFallDistanceAdvice.class).on(
                    ElementMatchers.named("setFallDistance").and(ElementMatchers.takesArguments(float.class))
                ))
                .visit(Advice.to(OnAddScoreboardTagAdvice.class).on(
                    ElementMatchers.named("addScoreboardTag").and(ElementMatchers.takesArguments(String.class))
                ))
                .visit(Advice.to(OnRemoveScoreboardTagAdvice.class).on(
                    ElementMatchers.named("removeScoreboardTag").and(ElementMatchers.takesArguments(String.class))
                ))
                .visit(Advice.to(OnGetPassengersAdvice.class).on(
                    ElementMatchers.named("getPassengers").and(ElementMatchers.takesNoArguments())
                ))
                .visit(Advice.to(OnGetVehicleAdvice.class).on(
                    ElementMatchers.named("getVehicle").and(ElementMatchers.takesNoArguments())
                ))
                .visit(Advice.to(OnIsInsideVehicleAdvice.class).on(
                    ElementMatchers.named("isInsideVehicle").and(ElementMatchers.takesNoArguments())
                ))
                .visit(Advice.to(OnIsEmptyAdvice.class).on(
                    ElementMatchers.named("isEmpty").and(ElementMatchers.takesNoArguments())
                ))
                .visit(Advice.to(OnChangePassengerAdvice.class).on(
                    ElementMatchers.namedOneOf("addPassenger", "removePassenger")
                        .and(ElementMatchers.takesArguments(org.bukkit.entity.Entity.class))
                ))
                .visit(Advice.to(OnStopRidingAdvice.class).on(
                    ElementMatchers.namedOneOf("eject", "leaveVehicle", "remove").and(ElementMatchers.takesNoArguments())
                ))
            );

            BridgePatcher.register(CraftItem.class, "EntityBridge", builder -> builder
                .visit(Advice.to(OnPullItemAdvice.class).on(
                    ElementMatchers.namedOneOf(
                        "getItemStack", "setItemStack", "getPickupDelay", "setPickupDelay", "isUnlimitedLifetime",
                        "setUnlimitedLifetime", "setTicksLived", "canPlayerPickup", "setCanPlayerPickup", "willAge",
                        "setWillAge", "getHealth", "setHealth", "getOwner", "setOwner", "getThrower", "setThrower"
                    )
                ))
                .visit(Advice.to(OnPushItemAdvice.class).on(
                    ElementMatchers.namedOneOf(
                        "setPickupDelay", "setUnlimitedLifetime", "setTicksLived", "setCanPlayerPickup", "setWillAge",
                        "setHealth", "setOwner", "setThrower"
                    )
                ))
                .visit(Advice.to(OnPushItemStackAdvice.class).on(ElementMatchers.named("setItemStack")))
            );

            // Entity queries first take over what changed in Pumpkin
            BridgePatcher.register(CraftWorld.class, "EntityBridge", builder -> builder
                .visit(Advice.to(OnWorldQueryEntitiesAdvice.class).on(
                    ElementMatchers.namedOneOf("getNMSEntities", "getEntityCount")
                        .or(ElementMatchers.named("getNearbyEntities").and(ElementMatchers.takesArguments(2)))
                ))
                .visit(Advice.to(OnGetEntityByUuidAdvice.class).on(
                    ElementMatchers.named("getEntity").and(ElementMatchers.takesArguments(UUID.class))
                ))
            );
            BridgePatcher.register(CraftServer.class, "EntityBridge", builder -> builder
                .visit(Advice.to(OnGetEntityByUuidAdvice.class).on(
                    ElementMatchers.named("getEntity").and(ElementMatchers.takesArguments(UUID.class))
                ))
            );
            BridgePatcher.register(CraftChunk.class, "EntityBridge", builder -> builder
                .visit(Advice.to(OnChunkGetEntitiesAdvice.class).on(
                    ElementMatchers.named("getEntities").and(ElementMatchers.takesNoArguments())
                ))
            );

            BridgePatcher.register(Entity.class, "EntityBridge", builder -> builder
                .visit(Advice.to(OnTeleportCrossDimensionAdvice.class).on(ElementMatchers.named("teleportCrossDimension")))
            );

            // Players are moved by Pumpkin, which also sends the packets
            BridgePatcher.register(ServerPlayer.class, "EntityBridge", builder -> builder
                .visit(Advice.to(OnPlayerTeleportAdvice.class).on(
                    ElementMatchers.named("teleport")
                        .and(ElementMatchers.takesArguments(TeleportTransition.class))
                        .and(ElementMatchers.returns(ServerPlayer.class))
                ))
            );
            BridgePatcher.register(ServerGamePacketListenerImpl.class, "EntityBridge", builder -> builder
                .visit(Advice.to(OnInternalTeleportAdvice.class).on(
                    ElementMatchers.named("internalTeleport")
                        .and(ElementMatchers.takesArguments(PositionMoveRotation.class, Set.class))
                ))
            );

            // 4. Intercept CraftLivingEntity (sole owner for BOTH players and non-player living entities)
            BridgePatcher.register(CraftLivingEntity.class, "EntityBridge", builder -> builder
                .visit(Advice.to(OnLivingGetHealthAdvice.class).on(
                    ElementMatchers.named("getHealth").and(ElementMatchers.takesNoArguments())
                        .or(ElementMatchers.named("getMaxHealth").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("getAbsorptionAmount").and(ElementMatchers.takesNoArguments()))
                ))
                .visit(Advice.to(OnLivingSetHealthAdvice.class).on(
                    ElementMatchers.named("setHealth").and(ElementMatchers.takesArguments(double.class))
                ))
                .visit(Advice.to(OnLivingSetMaxHealthAdvice.class).on(
                    ElementMatchers.named("setMaxHealth").and(ElementMatchers.takesArguments(double.class))
                        .or(ElementMatchers.named("resetMaxHealth").and(ElementMatchers.takesNoArguments()))
                ))
                .visit(Advice.to(OnLivingSetAbsorptionAdvice.class).on(
                    ElementMatchers.named("setAbsorptionAmount").and(ElementMatchers.takesArguments(double.class))
                ))
                // Hook ONLY canonical private damage(double, net.minecraft.world.damagesource.DamageSource) to avoid double damage
                .visit(Advice.to(OnLivingDamageAdvice.class).on(
                    ElementMatchers.named("damage").and(ElementMatchers.takesArguments(double.class, DamageSource.class))
                ))
                .visit(Advice.to(OnLivingAttackAdvice.class).on(
                    ElementMatchers.named("attack").and(ElementMatchers.takesArguments(org.bukkit.entity.Entity.class))
                ))
                .visit(Advice.to(OnLivingGetHurtStateAdvice.class).on(
                    ElementMatchers.namedOneOf("getNoDamageTicks", "getLastDamage").and(ElementMatchers.takesNoArguments())
                ))
                .visit(Advice.to(OnLivingSetHurtStateAdvice.class).on(
                    ElementMatchers.named("setNoDamageTicks").and(ElementMatchers.takesArguments(int.class))
                        .or(ElementMatchers.named("setLastDamage").and(ElementMatchers.takesArguments(double.class)))
                ))
                .visit(Advice.to(OnLivingGetAirAdvice.class).on(
                    ElementMatchers.named("getRemainingAir").and(ElementMatchers.takesNoArguments())
                ))
                .visit(Advice.to(OnLivingSetAirAdvice.class).on(
                    ElementMatchers.named("setRemainingAir").and(ElementMatchers.takesArguments(int.class))
                ))
                .visit(Advice.to(OnLivingSyncPoseAdvice.class).on(
                    ElementMatchers.named("isSwimming").and(ElementMatchers.takesNoArguments())
                        .or(ElementMatchers.named("isGliding").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("isSleeping").and(ElementMatchers.takesNoArguments()))
                ))
                .visit(Advice.to(OnLivingSetSwimmingAdvice.class).on(
                    ElementMatchers.named("setSwimming").and(ElementMatchers.takesArguments(boolean.class))
                ))
                .visit(Advice.to(OnLivingSetGlidingAdvice.class).on(
                    ElementMatchers.named("setGliding").and(ElementMatchers.takesArguments(boolean.class))
                ))
                .visit(Advice.to(OnSwingMainHandAdvice.class).on(
                    ElementMatchers.named("swingMainHand").and(ElementMatchers.takesNoArguments())
                ))
                .visit(Advice.to(OnSwingOffHandAdvice.class).on(
                    ElementMatchers.named("swingOffHand").and(ElementMatchers.takesNoArguments())
                ))
                .visit(Advice.to(OnLivingSyncPotionEffectsAdvice.class).on(
                    ElementMatchers.named("getActivePotionEffects").and(ElementMatchers.takesNoArguments())
                        .or(ElementMatchers.named("hasPotionEffect").and(ElementMatchers.takesArguments(PotionEffectType.class)))
                        .or(ElementMatchers.named("getPotionEffect").and(ElementMatchers.takesArguments(PotionEffectType.class)))
                ))
                .visit(Advice.to(OnLivingKnockbackAdvice.class).on(
                    ElementMatchers.named("knockback").and(ElementMatchers.takesArguments(double.class, double.class, double.class))
                ))
                .visit(Advice.to(OnLivingAddPotionEffectAdvice.class).on(
                    ElementMatchers.named("addPotionEffect").and(ElementMatchers.takesArguments(PotionEffect.class))
                ))
                .visit(Advice.to(OnLivingRemovePotionEffectAdvice.class).on(
                    ElementMatchers.named("removePotionEffect").and(ElementMatchers.takesArguments(PotionEffectType.class))
                        .or(ElementMatchers.named("clearActivePotionEffects").and(ElementMatchers.takesNoArguments()))
                ))
                .visit(Advice.to(OnLivingGetAttributeAdvice.class).on(
                    ElementMatchers.named("getAttribute").and(ElementMatchers.takesArguments(Attribute.class))
                ))
                .visit(Advice.to(OnLivingDamageItemStackAdvice.class).on(
                    ElementMatchers.named("damageItemStack")
                ))
            );

            // 5. Intercept CraftAttributeInstance reads & writes
            BridgePatcher.register(CraftAttributeInstance.class, "EntityBridge", builder -> builder
                .visit(Advice.to(OnSyncAttributeAdvice.class).on(
                    ElementMatchers.named("getBaseValue").and(ElementMatchers.takesNoArguments())
                        .or(ElementMatchers.named("getValue").and(ElementMatchers.takesNoArguments()))
                        .or(ElementMatchers.named("getModifiers").and(ElementMatchers.takesNoArguments()))
                ))
                .visit(Advice.to(OnSetAttributeBaseAdvice.class).on(
                    ElementMatchers.named("setBaseValue").and(ElementMatchers.takesArguments(double.class))
                ))
                .visit(Advice.to(OnAddAttributeModifierAdvice.class).on(
                    ElementMatchers.named("addModifier").and(ElementMatchers.takesArguments(AttributeModifier.class))
                        .or(ElementMatchers.named("addTransientModifier").and(ElementMatchers.takesArguments(AttributeModifier.class)))
                ))
                .visit(Advice.to(OnRemoveAttributeModifierAdvice.class).on(
                    ElementMatchers.named("removeModifier").and(ElementMatchers.takesArguments(AttributeModifier.class))
                ))
                .visit(Advice.to(OnRemoveAttributeModifierKeyAdvice.class).on(
                    ElementMatchers.named("removeModifier").and(ElementMatchers.takesArguments(Key.class))
                ))
                .visit(Advice.to(OnRemoveAttributeModifierUuidAdvice.class).on(
                    ElementMatchers.named("removeModifier").and(ElementMatchers.takesArguments(UUID.class))
                ))
            );

            LOGGER.info("[PatchBukkit] Registered EntityBridge hooks with BridgePatcher");
        } catch (Throwable t) {
            LOGGER.log(Level.WARNING, "[PatchBukkit] Failed to register EntityBridge hooks", t);
        }
    }

    // ---- Entity mirroring & lookup helpers ----

    public static ServerLevel findServerLevelByUuid(UUID worldUuid) {
        MinecraftServer server = HeadlessPaperServer.get();
        if (server == null) {
            server = MinecraftServer.getServer();
        }
        if (server == null) return null;
        if (worldUuid != null) {
            for (ServerLevel level : server.getAllLevels()) {
                if (level.getWorld() != null && worldUuid.equals(level.getWorld().getUID())) {
                    return level;
                }
            }
            World bukkitWorld = Bukkit.getWorld(worldUuid);
            if (bukkitWorld instanceof CraftWorld cw) {
                return cw.getHandle();
            }
        }
        return server.overworld();
    }

    public static EntityType<?> resolveEntityType(String rawType) {
        if (rawType == null || rawType.isEmpty()) {
            return null;
        }
        String norm = rawType.toLowerCase(Locale.ROOT).trim();
        if (norm.startsWith("minecraft:")) {
            norm = norm.substring("minecraft:".length());
        }
        EntityType<?> exact = entityType(norm);
        return exact != null ? exact : entityType(switch (norm) {
            case "dropped_item" -> "item";
            case "minecart_chest" -> "chest_minecart";
            case "minecart_furnace" -> "furnace_minecart";
            case "minecart_tnt" -> "tnt_minecart";
            case "minecart_hopper" -> "hopper_minecart";
            case "minecart_mob_spawner" -> "spawner_minecart";
            case "minecart_command" -> "command_block_minecart";
            case "primed_tnt" -> "tnt";
            case "snowman" -> "snow_golem";
            case "mushroom_cow" -> "mooshroom";
            case "ender_crystal" -> "end_crystal";
            case "lightning" -> "lightning_bolt";
            case "thrown_exp_bottle" -> "experience_bottle";
            case "fishing_hook" -> "fishing_bobber";
            default -> norm;
        });
    }

    private static EntityType<?> entityType(String name) {
        Identifier key = Identifier.tryBuild("minecraft", name);
        return key != null && BuiltInRegistries.ENTITY_TYPE.containsKey(key)
            ? BuiltInRegistries.ENTITY_TYPE.getValue(key)
            : null;
    }

    /**
     * @param item the stack of an item, potion, arrow or trident, or null
     * @param ownerId who shot or threw the projectile, or 0
     * @param inWorld false while an event asks whether the entity may be put into the world
     * @param nbt the entity as Pumpkin would save it, or empty
     */
    private static org.bukkit.entity.Entity resolveOrMirrorEntity(
        UUID entityUuid,
        int entityId,
        String entityTypeStr,
        UUID worldUuid,
        double x,
        double y,
        double z,
        float yaw,
        float pitch,
        String customName,
        boolean isPlayer,
        patchbukkit.itemstack.ItemStack item,
        int ownerId,
        boolean inWorld,
        ByteString nbt
    ) {
        if (entityUuid == null) return null;
        Player online = Bukkit.getPlayer(entityUuid);
        if (online != null) {
            return online;
        }
        MinecraftServer server = HeadlessPaperServer.get();
        if (server == null) server = MinecraftServer.getServer();
        if (server != null) {
            for (ServerLevel level : server.getAllLevels()) {
                Entity existing = level.getEntity(entityUuid);
                if (existing != null) {
                    if (entityId != 0 && existing.getId() != entityId) {
                        existing.setId(entityId);
                    }
                    return existing.getBukkitEntity();
                }
            }
        }
        if (isPlayer) {
            return null;
        }
        Entity unplaced = UNPLACED.get(entityUuid);
        if (unplaced != null) {
            if (!(unplaced instanceof Painting)) unplaced.setPos(x, y, z);
            unplaced.setYRot(yaw);
            unplaced.setXRot(pitch);
            if (inWorld && TickThread.isTickThread()) placeMirror(unplaced);
            return unplaced.getBukkitEntity();
        }
        ServerLevel targetLevel = findServerLevelByUuid(worldUuid);
        if (targetLevel == null) return null;

        EntityType<?> entityType = resolveEntityType(entityTypeStr);
        if (entityType == null) return null;
        Entity entity = entityType.create(targetLevel, EntitySpawnReason.LOAD);
        if (entity == null) return null;
        if (entityId != 0) {
            entity.setId(entityId);
        }
        try {
            if (!nbt.isEmpty()) loadEntity(entity, PluginDataBridge.read(nbt.toByteArray()));
        } catch (Exception e) {
            LOGGER.log(Level.WARNING, "Could not read a " + entityTypeStr + " from Luxurious", e);
        }
        entity.setUUID(entityUuid);
        // A painting is placed by its block, which its center does not always lie in.
        if (nbt.isEmpty() || !(entity instanceof Painting)) entity.setPos(x, y, z);
        entity.setYRot(yaw);
        entity.setXRot(pitch);
        if (customName != null && !customName.isEmpty()) {
            entity.setCustomName(io.papermc.paper.adventure.PaperAdventure.asVanilla(
                LegacyComponentSerializer.legacySection().deserialize(customName)
            ));
        }
        if (item != null) {
            setMirroredItem(entity, InventoryBridge.protoToNms(item));
        }
        if (ownerId != 0 && entity instanceof net.minecraft.world.entity.projectile.Projectile projectile
                && getOrMirrorEntityById(ownerId) instanceof CraftEntity owner) {
            projectile.setOwner(owner.getHandle());
        }
        UNPLACED.put(entityUuid, entity);
        // Otherwise the next tick places it.
        if (inWorld && TickThread.isTickThread()) placeMirror(entity);
        return entity.getBukkitEntity();
    }

    private static void setMirroredItem(Entity entity, net.minecraft.world.item.ItemStack stack) {
        if (stack.isEmpty()) return;
        switch (entity) {
            case net.minecraft.world.entity.item.ItemEntity itemEntity -> itemEntity.setItem(stack);
            case net.minecraft.world.entity.projectile.throwableitemprojectile.ThrowableItemProjectile thrown ->
                thrown.setItem(stack);
            case net.minecraft.world.entity.projectile.arrow.AbstractArrow arrow -> arrow.setPickupItemStack(stack);
            default -> {}
        }
    }

    static void placeMirror(Entity entity) {
        UNPLACED.remove(entity.getUUID());
        if (entity.isRemoved() || !(entity.level() instanceof ServerLevel level)) return;
        MIRRORED_FROM_PUMPKIN.add(entity.getUUID());
        // Without a reason Paper fires no spawn event. Pumpkin has asked the plugins already.
        boolean added = level.addWithUUID(entity, null);
        MIRRORED_FROM_PUMPKIN.remove(entity.getUUID());
        if (added) IN_PUMPKIN.add(entity.getUUID());
    }

    /** Puts an entity that an event was about into Paper's world, now that it is in Pumpkin's. */
    static boolean placeUnplaced(UUID uuid) {
        Entity entity = UNPLACED.get(uuid);
        if (entity == null) return false;
        syncEntityStateFromPumpkin(entity.getBukkitEntity());
        placeMirror(entity);
        return true;
    }

    /** Takes an entity out of Paper's world that is no longer in Pumpkin's. */
    static void removeMirror(Entity entity, Entity.RemovalReason reason) {
        // Otherwise the removal would go back to Pumpkin.
        IN_PUMPKIN.remove(entity.getUUID());
        SYNCING.set(true);
        try {
            entity.remove(reason, null);
        } finally {
            SYNCING.set(false);
        }
    }

    /** Removes the entities in Pumpkin that a plugin removed during an event about them. */
    public static void pushRemovedUnplaced() {
        if (UNPLACED.isEmpty()) return;
        for (Entity entity : UNPLACED.values()) {
            if (entity.isRemoved() && UNPLACED.remove(entity.getUUID()) != null) {
                removeInPumpkin(entity);
            }
        }
    }

    /** Puts the entities that Pumpkin has spawned since the last tick into Paper's worlds and takes out the gone ones. */
    public static void tickMirrors() {
        if (!NativeFastPathFfi.isInitialized()) return;
        EntityMirrors.sync();
        for (Entity entity : UNPLACED.values()) {
            try {
                EntityInfoResponse info = NativeBridgeFfi.getEntityInfo(
                    GetEntityInfoRequest.newBuilder().setUuid(BridgeUtils.convertUuid(entity.getUUID())).build()
                );
                if (info == null || !info.getFound()) {
                    UNPLACED.remove(entity.getUUID());
                    entity.discard(null);
                } else if (info.getInWorld()) {
                    if (!(entity instanceof Painting)) entity.setPos(info.getX(), info.getY(), info.getZ());
                    placeMirror(entity);
                }
            } catch (Throwable t) {
                UNPLACED.remove(entity.getUUID());
                LOGGER.log(Level.WARNING, "Failed to place " + entity, t);
            }
        }
    }

    public static org.bukkit.entity.Entity getOrMirrorEntityByUuid(UUID uuid) {
        if (uuid == null) return null;
        Player online = Bukkit.getPlayer(uuid);
        if (online != null) return online;

        MinecraftServer server = HeadlessPaperServer.get();
        if (server == null) server = MinecraftServer.getServer();
        if (server != null) {
            for (ServerLevel level : server.getAllLevels()) {
                Entity existing = level.getEntity(uuid);
                if (existing != null) {
                    return existing.getBukkitEntity();
                }
            }
        }
        if (!NativeFastPathFfi.isInitialized()) return null;
        try {
            EntityInfoResponse info = NativeBridgeFfi.getEntityInfo(
                GetEntityInfoRequest.newBuilder().setUuid(BridgeUtils.convertUuid(uuid)).build()
            );
            if (info != null && info.getFound() && info.hasUuid()) {
                return resolveOrMirrorEntity(
                    BridgeUtils.convertUuid(info.getUuid()),
                    info.getEntityId(),
                    info.getEntityType(),
                    info.hasWorldUuid() ? BridgeUtils.convertUuid(info.getWorldUuid()) : null,
                    info.getX(),
                    info.getY(),
                    info.getZ(),
                    info.getYaw(),
                    info.getPitch(),
                    info.getCustomName(),
                    info.getIsPlayer(),
                    info.hasItem() ? info.getItem() : null,
                    info.getOwnerId(),
                    info.getInWorld(),
                    info.getNbt()
                );
            }
        } catch (Throwable ignored) {}
        return null;
    }

    public static org.bukkit.entity.Entity getOrMirrorEntityById(int entityId) {
        if (entityId == 0) return null;
        MinecraftServer server = HeadlessPaperServer.get();
        if (server == null) server = MinecraftServer.getServer();
        if (server != null) {
            for (ServerLevel level : server.getAllLevels()) {
                Entity existing = level.getEntity(entityId);
                if (existing != null) {
                    return existing.getBukkitEntity();
                }
            }
        }
        if (!NativeFastPathFfi.isInitialized()) return null;
        try {
            GetEntityUuidResponse res = NativeBridgeFfi.getEntityUuid(
                GetEntityUuidRequest.newBuilder().setEntityId(entityId).build()
            );
            if (res != null && res.hasUuid()) {
                return getOrMirrorEntityByUuid(BridgeUtils.convertUuid(res.getUuid()));
            }
        } catch (Throwable ignored) {}
        return null;
    }

    /**
     * Makes the level's entities match Pumpkin's: adds the missing ones, drops those that are gone and moves the rest.
     *
     * <p>Entities move once per tick. Additions and removals within a tick are only noticed with {@code exact}.
     */
    public static void refreshEntities(ServerLevel level, boolean exact) {
        if (!NativeFastPathFfi.isInitialized() || !TickThread.isTickThread() || SYNCING.get()) return;
        Integer last = REFRESHED.get(level);
        boolean sameTick = last != null && last == MinecraftServer.currentTick;
        if (sameTick && !exact) return;
        EntityMirrors.sync();
        if (sameTick) return;
        REFRESHED.put(level, MinecraftServer.currentTick);
        pullStates(level);
    }

    /** Forgets entities that Pumpkin no longer has, such as dead mobs that a plugin once saw in an event. */
    public static void dropGoneEntities(MinecraftServer server) {
        if (!NativeFastPathFfi.isInitialized()) return;
        for (ServerLevel level : server.getAllLevels()) {
            if (!(level.getEntities() instanceof EntityLookup lookup) || lookup.getEntityCount() <= level.players().size()) {
                continue;
            }
            Set<UUID> present = pullStates(level);
            if (present == null) continue;
            for (Entity entity : Lists.newArrayList(level.getEntities().getAll())) {
                if (IN_PUMPKIN.contains(entity.getUUID()) && !present.contains(entity.getUUID())) {
                    removeMirror(entity, Entity.RemovalReason.DISCARDED);
                }
            }
        }
    }

    /** Takes over where the entities are and whether they live. Returns all that Pumpkin has in the level. */
    private static Set<UUID> pullStates(ServerLevel level) {
        GetWorldEntitiesResponse res = NativeBridgeFfi.getWorldEntities(
            GetWorldEntitiesRequest.newBuilder().setWorldUuid(BridgeUtils.convertUuid(level.getWorld().getUID())).build()
        );
        if (res == null) return null;
        Set<UUID> present = new HashSet<>();
        ByteBuffer states = res.getStates().asReadOnlyByteBuffer().order(ByteOrder.LITTLE_ENDIAN);
        while (states.hasRemaining()) {
            UUID uuid = new UUID(states.getLong(), states.getLong());
            double x = states.getDouble();
            double y = states.getDouble();
            double z = states.getDouble();
            float yaw = states.getFloat();
            float pitch = states.getFloat();
            float health = states.getFloat();
            present.add(uuid);
            Entity entity = level.getEntity(uuid);
            if (entity == null) continue;
            if (!(entity instanceof Painting) && (entity.getX() != x || entity.getY() != y || entity.getZ() != z)) {
                entity.setPos(x, y, z);
            }
            entity.setYRot(yaw);
            entity.setXRot(pitch);
            if (entity instanceof LivingEntity living && !(entity instanceof ServerPlayer)
                && (living.getHealth() > 0.0F) != (health > 0.0F)) {
                living.setHealth(health);
            }
        }
        return present;
    }

    /** Before {@code getEntity(UUID)}, which only knows the mirrored entities. */
    public static void mirrorBeforeLookup(UUID uuid) {
        if (uuid == null || !NativeFastPathFfi.isInitialized() || !TickThread.isTickThread() || SYNCING.get()) return;
        org.bukkit.entity.Entity entity = getOrMirrorEntityByUuid(uuid);
        if (entity != null && !(entity instanceof Player)) refreshValidity((CraftEntity) entity);
    }

    /** Before {@code isValid} and {@code isDead}. */
    public static void refreshValidity(CraftEntity craftEntity) {
        if (IN_PUMPKIN.contains(craftEntity.getUniqueId()) && craftEntity.getHandle().level() instanceof ServerLevel level) {
            refreshEntities(level, false);
        }
    }

    private static ByteString saveEntity(Entity entity) throws IOException {
        TagValueOutput output = TagValueOutput.createWithContext(ProblemReporter.DISCARDING, entity.registryAccess());
        entity.saveWithoutId(output);
        return writeNbt(output.buildResult());
    }

    /** Pumpkin does not save the block that every kind of hanging entity is in. */
    static void addBlockPos(CompoundTag tag) {
        if (!tag.contains("block_pos")) {
            tag.read("Pos", net.minecraft.world.phys.Vec3.CODEC).ifPresent(
                pos -> tag.store("block_pos", net.minecraft.core.BlockPos.CODEC, net.minecraft.core.BlockPos.containing(pos))
            );
        }
    }

    private static void loadEntity(Entity entity, CompoundTag tag) {
        addBlockPos(tag);
        entity.load(TagValueInput.create(ProblemReporter.DISCARDING, entity.registryAccess(), tag));
    }

    private static ByteString writeNbt(CompoundTag tag) throws IOException {
        ByteString.Output bytes = ByteString.newOutput();
        NbtIo.write(tag, new DataOutputStream(bytes));
        return bytes.toByteString();
    }

    /** Dropped items merge and age in Pumpkin, so they are read again, but only once per tick. */
    public static void pullItemFromPumpkin(CraftItem craftItem) {
        ItemEntity item = craftItem.getHandle();
        if (!TickThread.isTickThread() || SYNCING.get() || !IN_PUMPKIN.contains(item.getUUID())) return;
        Integer pulled = PULLED_ITEMS.put(item, MinecraftServer.currentTick);
        if (pulled != null && pulled == MinecraftServer.currentTick) return;
        pullEntityFromPumpkin(item);
    }

    private static void pullEntityFromPumpkin(Entity entity) {
        boolean valid = entity.valid;
        SYNCING.set(true);
        try {
            EntityNbt res = NativeBridgeFfi.getEntityNbt(BridgeUtils.convertUuid(entity.getUUID()));
            // Only a valid entity fires events for the values that it reads.
            entity.valid = false;
            if (res != null && !res.getNbt().isEmpty()) {
                CompoundTag tag = PluginDataBridge.read(res.getNbt().toByteArray());
                // PluginDataBridge keeps these up to date.
                tag.remove(BUKKIT_VALUES);
                loadEntity(entity, tag);
            }
        } finally {
            entity.valid = valid;
            SYNCING.set(false);
        }
    }

    /**
     * Paper moves an entity to another world by spawning a copy of it there, and the mirror may be as old as the first
     * lookup of the entity. So its data, riders and leash are read again first.
     */
    public static void beforeWorldChange(Entity entity) {
        if (!IN_PUMPKIN.contains(entity.getUUID())) return;
        boolean leashedByPlugin = entity instanceof Leashable leashable && leashable.isLeashed();
        if (leashedByPlugin) {
            ((Leashable) entity).dropLeash();
        }
        pullEntityFromPumpkin(entity);
        pullRiding(entity.getBukkitEntity(), new HashSet<>());
        if (entity instanceof Leashable leashable && leashable.mayBeLeashed()) {
            leashable.setLeashData(null);
            CompoundTag changes = new CompoundTag();
            changes.putString("leash", "");
            mergeIntoPumpkin(entity, changes);
            if (!leashedByPlugin) {
                entity.spawnAtLocation((ServerLevel) entity.level(), Items.LEAD);
            }
        }
    }

    public static void afterWorldChange(Entity entity) {
        if (entity == null || !IN_PUMPKIN.contains(entity.getUUID())) return;
        for (Entity passenger : entity.getPassengers()) {
            pushPassengerToPumpkin(entity.getBukkitEntity(), passenger.getBukkitEntity(), true);
        }
    }

    private static void mergeIntoPumpkin(Entity entity, CompoundTag changes) {
        try {
            NativeBridgeFfi.mergeEntityNbt(
                EntityNbt.newBuilder().setUuid(BridgeUtils.convertUuid(entity.getUUID())).setNbt(writeNbt(changes)).build()
            );
        } catch (IOException e) {
            LOGGER.log(Level.WARNING, "Could not change " + entity + " in Luxurious", e);
        }
    }

    /**
     * Sets the stack of the Paper copy only. Paper shows a pickup event the part that fits and
     * puts the count back afterwards (ItemEntity.playerTouch): sent to Pumpkin, the rest of the
     * ground stack would be gone.
     */
    public static void setItemStackInPaperOnly(org.bukkit.entity.Item item, org.bukkit.inventory.ItemStack stack) {
        boolean syncing = SYNCING.get();
        SYNCING.set(true);
        try {
            item.setItemStack(stack);
        } finally {
            SYNCING.set(syncing);
        }
    }

    /** The stack is only sent when it was set: players may have picked up a part of it since the last read. */
    public static void pushItemToPumpkin(CraftItem craftItem, boolean stack) {
        ItemEntity item = craftItem.getHandle();
        if (SYNCING.get() || !IN_PUMPKIN.contains(item.getUUID())) return;
        TagValueOutput output = TagValueOutput.createWithContext(ProblemReporter.DISCARDING, item.registryAccess());
        item.saveWithoutId(output);
        CompoundTag saved = output.buildResult();
        CompoundTag changes = new CompoundTag();
        for (String key : stack ? List.of("Item") : List.of("Age", "PickupDelay", "Health", "Owner", "Thrower")) {
            Tag value = saved.get(key);
            // A missing key would keep the old owner; anything but a UUID clears it.
            changes.put(key, value != null ? value : StringTag.valueOf(""));
        }
        mergeIntoPumpkin(item, changes);
    }

    /**
     * Spawns a new Paper entity in Pumpkin. Runs before Paper registers the entity, because its
     * lookup tables use the entity id and Pumpkin chooses that.
     */
    public static boolean handleEntityAdding(Entity entity) {
        if (entity == null || entity instanceof ServerPlayer || entity instanceof LightningBolt) return false;
        UUID uuid = entity.getUUID();
        if (MIRRORED_FROM_PUMPKIN.remove(uuid)) return false;

        if (entity.level() instanceof ServerLevel serverLevel) {
            UUID worldUuid = serverLevel.getWorld() != null ? serverLevel.getWorld().getUID() : null;
            if (worldUuid != null) {
                try {
                    Identifier key = BuiltInRegistries.ENTITY_TYPE.getKey(entity.getType());
                    String typeName = (key != null) ? key.getPath().toUpperCase(Locale.ROOT) : "PIG";
                    SpawnWorldEntityRequest.Builder reqBuilder = SpawnWorldEntityRequest.newBuilder()
                        .setWorldUuid(BridgeUtils.convertUuid(worldUuid))
                        .setEntityType(typeName)
                        .setX(entity.getX())
                        .setY(entity.getY())
                        .setZ(entity.getZ())
                        .setYaw(entity.getYRot())
                        .setPitch(entity.getXRot())
                        .setEntityUuid(BridgeUtils.convertUuid(uuid))
                        .setEntityId(entity.getId());
                    if (entity instanceof net.minecraft.world.entity.ExperienceOrb expOrb) {
                        reqBuilder.setExperience(expOrb.getValue());
                    } else {
                        reqBuilder.setNbt(saveEntity(entity));
                        if (entity instanceof ItemEntity itemEntity) {
                            reqBuilder.setItemStack(InventoryBridge.nmsToProto(itemEntity.getItem()));
                        }
                    }
                    SpawnWorldEntityResponse resp = NativeBridgeFfi.spawnWorldEntity(reqBuilder.build());
                    if (resp != null && resp.getSuccess()) {
                        entity.setId(resp.getEntityId());
                        IN_PUMPKIN.add(uuid);
                        PluginDataBridge.entityAdded(entity);
                        return true;
                    }
                } catch (Throwable t) {
                    LOGGER.log(Level.WARNING, "Could not spawn " + entity + " in Luxurious", t);
                }
            }
        }
        return false;
    }

    public static void handleEntityRemoved(Entity entity) {
        if (entity == null || !IN_PUMPKIN.remove(entity.getUUID())) return;
        removeInPumpkin(entity);
    }

    private static void removeInPumpkin(Entity entity) {
        try {
            NativeBridgeFfi.removeEntity(BridgeUtils.convertUuid(entity.getUUID()));
        } catch (Throwable ignored) {}
    }

    /** Moves the entity in Pumpkin to where the handle is now; a listener may have changed the target. */
    public static void handleEntityTeleported(CraftEntity craftEntity) {
        if (craftEntity == null || craftEntity instanceof CraftPlayer || SYNCING.get()) return;
        Entity handle = craftEntity.getHandle();
        if (handle == null) return;
        pushPositionToPumpkin(handle);
    }

    private static boolean pushPositionToPumpkin(Entity handle) {
        return NativeFastPathFfi.teleportEntity(
            handle.getUUID(),
            handle.level().getWorld().getUID(),
            handle.getX(),
            handle.getY(),
            handle.getZ(),
            handle.getYRot(),
            handle.getXRot()
        );
    }

    /**
     * {@code ServerPlayer.teleport} with Pumpkin doing the move: the events in Paper's order, without the
     * packets, which Pumpkin sends itself.
     */
    public static ServerPlayer teleportPlayer(ServerPlayer player, TeleportTransition transition) {
        PlayerBridge.syncPoseFromPumpkin(player.getBukkitEntity());
        if (player.isSleeping() || player.isRemoved()) return null;
        ServerLevel oldLevel = player.level();
        Location from = player.getBukkitEntity().getLocation();
        PositionMoveRotation target = PositionMoveRotation.calculateAbsolute(
            PositionMoveRotation.of(player), PositionMoveRotation.of(transition), transition.relatives()
        );
        Location to = CraftLocation.toBukkit(target.position(), transition.newLevel(), target.yRot(), target.xRot());
        PlayerTeleportEvent event = new PlayerTeleportEvent(
            player.getBukkitEntity(), from, to.clone(), transition.cause()
        );
        Bukkit.getPluginManager().callEvent(event);
        if (event.isCancelled()) return null;
        if (!event.getTo().equals(to)) {
            to = event.getTo();
            transition = transition.withChangedLocation(to).withVelocity(Vec3.ZERO).withRelatives(Set.of());
        }
        if (!transition.asPassenger()) {
            player.removeVehicle();
        }

        ServerLevel newLevel = ((CraftWorld) to.getWorld()).getHandle();
        if (newLevel == oldLevel) {
            if (!movePlayer(player, PositionMoveRotation.of(transition), transition.relatives())) return null;
            player.connection.resetPosition();
            transition.postTeleportTransition().onTransition(player);
            return player;
        }

        VirtualChannelManager.removePlayerFromLevel(oldLevel, player, Entity.RemovalReason.CHANGED_DIMENSION);
        player.unsetRemoved();
        player.setServerLevel(newLevel);
        boolean moved = movePlayer(player, PositionMoveRotation.of(transition), transition.relatives());
        if (!moved) {
            player.setServerLevel(oldLevel);
        }
        player.connection.resetPosition();
        VirtualChannelManager.addPlayerToLevel(player.level(), player);
        if (!moved) return null;
        player.stopUsingItem();
        transition.postTeleportTransition().onTransition(player);
        Bukkit.getPluginManager().callEvent(new PlayerChangedWorldEvent(player.getBukkitEntity(), oldLevel.getWorld()));
        return player;
    }

    /** {@code ServerGamePacketListenerImpl.internalTeleport}; returns whether Pumpkin moved the player. */
    public static boolean movePlayer(ServerPlayer player, PositionMoveRotation destination, Set<Relative> relatives) {
        AsyncCatcher.catchOp("teleport");
        if (player.isRemoved()) return false;
        PositionMoveRotation before = PositionMoveRotation.of(player);
        player.teleportSetPosition(
            new PositionMoveRotation(
                destination.position(),
                destination.deltaMovement(),
                Float.isNaN(destination.yRot()) ? 0.0F : destination.yRot(),
                Float.isNaN(destination.xRot()) ? 0.0F : destination.xRot()
            ),
            relatives
        );
        if (pushPositionToPumpkin(player)) return true;
        player.teleportSetPosition(before, Set.of());
        return false;
    }

    /** {@code CraftEntity.teleportAsync} with the chunk loaded by Pumpkin. */
    public static CompletableFuture<Boolean> teleportAsync(
        CraftEntity entity,
        Location location,
        PlayerTeleportEvent.TeleportCause cause,
        TeleportFlag... flags
    ) {
        Preconditions.checkArgument(location != null, "location cannot be null");
        Preconditions.checkArgument(location.getWorld() != null, "Target world cannot be null");
        location.checkFinite();
        Location target = location.clone();
        CompletableFuture<Boolean> result = new CompletableFuture<>();
        target.getWorld().getChunkAtAsync(target, true).whenComplete((chunk, error) ->
            MinecraftServer.getServer().processQueue.add(() -> {
                try {
                    result.complete(entity.teleport(target, cause, flags));
                } catch (Throwable t) {
                    LOGGER.log(Level.SEVERE, "Failed to teleport entity " + entity, t);
                    result.completeExceptionally(t);
                }
            })
        );
        return result;
    }

    public static void handleEntityVelocitySet(CraftEntity craftEntity, Vector velocity) {
        if (craftEntity == null || velocity == null || SYNCING.get()) return;
        Entity handle = craftEntity.getHandle();
        if (handle == null) return;
        try {
            if (NativeFastPathFfi.isInitialized()) {
                NativeFastPathFfi.setEntityVelocity(
                    handle.getUUID(),
                    velocity.getX(),
                    velocity.getY(),
                    velocity.getZ()
                );
                return;
            }
            SetEntityVelocityRequest req = SetEntityVelocityRequest.newBuilder()
                .setUuid(BridgeUtils.convertUuid(handle.getUUID()))
                .setX(velocity.getX())
                .setY(velocity.getY())
                .setZ(velocity.getZ())
                .build();
            NativeBridgeFfi.setEntityVelocity(req);
        } catch (Throwable ignored) {}
    }

    /** A player's own client gets no velocity from knockback on Paper, only those who see the player. */
    public static void pushKnockbackToPumpkin(CraftLivingEntity living, net.minecraft.world.phys.Vec3 before) {
        net.minecraft.world.phys.Vec3 now = living.getHandle().getDeltaMovement();
        if (living instanceof CraftPlayer || now.equals(before)) return;
        handleEntityVelocitySet(living, new Vector(now.x, now.y, now.z));
    }

    public static void syncEntityStateFromPumpkin(CraftEntity craftEntity) {
        if (craftEntity == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        Entity handle = craftEntity.getHandle();
        if (handle == null) return;
        SYNCING.set(true);
        try {
            if (!NativeFastPathFfi.syncNmsEntityState(handle)) {
                patchbukkit.common.UUID protoUuid = BridgeUtils.convertUuid(handle.getUUID());
                patchbukkit.common.Location loc = NativeBridgeFfi.getLocation(protoUuid);
                if (loc != null && loc.hasPosition() && TickThread.isTickThread()) {
                    handle.setPos(loc.getPosition().getX(), loc.getPosition().getY(), loc.getPosition().getZ());
                    handle.setYRot(loc.getYaw());
                    handle.setXRot(loc.getPitch());
                }
                EntityVelocityResponse vel = NativeBridgeFfi.getEntityVelocity(protoUuid);
                if (vel != null) {
                    handle.setDeltaMovement(vel.getX(), vel.getY(), vel.getZ());
                }
            }
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    /**
     * Off the primary thread {@link #syncEntityStateFromPumpkin} leaves the NMS position alone,
     * so the live position goes into the returned location only.
     */
    public static void refreshLocationOffMain(CraftEntity craftEntity, Location location) {
        if (location == null || TickThread.isTickThread() || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        NativeFastPathFfi.readEntityPosition(craftEntity.getUniqueId(), location);
    }

    public static boolean isOnGroundFromPumpkin(CraftEntity craftEntity, boolean fallback) {
        if (craftEntity == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return fallback;
        Entity handle = craftEntity.getHandle();
        if (handle == null) return fallback;
        try {
            IsOnGroundResponse res = NativeBridgeFfi.isOnGround(BridgeUtils.convertUuid(handle.getUUID()));
            if (res != null) {
                return res.getOnGround();
            }
        } catch (Throwable ignored) {}
        return fallback;
    }

    public static void pushPoseToPumpkin(CraftEntity craftEntity, Pose pose) {
        if (craftEntity == null || pose == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        Entity handle = craftEntity.getHandle();
        if (handle == null) return;
        try {
            NativeBridgeFfi.setEntityPose(
                SetEntityPoseRequest.newBuilder()
                    .setUuid(BridgeUtils.convertUuid(handle.getUUID()))
                    .setPose(pose.name())
                    .build()
            );
        } catch (Throwable ignored) {}
    }

    public static int getEntityIdFromPumpkin(CraftEntity craftEntity, int fallback) {
        if (craftEntity == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return fallback;
        Entity handle = craftEntity.getHandle();
        if (handle == null) return fallback;
        try {
            GetEntityIdResponse res = NativeBridgeFfi.getEntityId(BridgeUtils.convertUuid(handle.getUUID()));
            if (res != null && res.getEntityId() != 0) {
                return res.getEntityId();
            }
        } catch (Throwable ignored) {}
        return fallback;
    }

    // ---- Entity Metadata & Scoreboard Tags ----

    public static void syncEntityMetadataFromPumpkin(CraftEntity craftEntity) {
        if (craftEntity == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        Entity handle = craftEntity.getHandle();
        if (handle == null) return;
        SYNCING.set(true);
        try {
            EntityMetadataResponse res = NativeBridgeFfi.getEntityMetadata(BridgeUtils.convertUuid(handle.getUUID()));
            if (res == null) return;
            if (!res.getCustomName().isEmpty()) {
                handle.setCustomName(io.papermc.paper.adventure.PaperAdventure.asVanilla(
                    LegacyComponentSerializer.legacySection().deserialize(res.getCustomName())
                ));
            } else {
                handle.setCustomName(null);
            }
            handle.setCustomNameVisible(res.getCustomNameVisible());
            handle.setRemainingFireTicks(res.getFireTicks());
            handle.visualFire = res.getVisualFire()
                ? net.kyori.adventure.util.TriState.TRUE
                : net.kyori.adventure.util.TriState.NOT_SET;
            handle.setTicksFrozen(res.getFreezeTicks());
            setAirSupplyWithoutEvent(handle, res.getAirSupply());
            handle.setGlowingTag(res.getGlowing());
            handle.setInvisible(res.getInvisible());
            handle.setSilent(res.getSilent());
            handle.setNoGravity(res.getNoGravity());
            handle.setPermanentlyInvulnerable(res.getInvulnerable());
            handle.fallDistance = res.getFallDistance();
            if (handle instanceof LivingEntity living) {
                living.setSwimming(res.getSwimming());
                living.setSharedFlag(7, res.getGliding());
            }
            Set<String> tags = handle.entityTags();
            tags.clear();
            tags.addAll(res.getScoreboardTagsList());
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    private static void setAirSupplyWithoutEvent(Entity handle, int air) {
        boolean valid = handle.valid;
        handle.valid = false;
        try {
            handle.setAirSupply(air);
        } finally {
            handle.valid = valid;
        }
    }

    private static void pushMetadataPatch(CraftEntity craftEntity, Consumer<SetEntityMetadataRequest.Builder> patcher) {
        if (craftEntity == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        Entity handle = craftEntity.getHandle();
        if (handle == null) return;
        SYNCING.set(true);
        try {
            SetEntityMetadataRequest.Builder b = SetEntityMetadataRequest.newBuilder()
                .setUuid(BridgeUtils.convertUuid(handle.getUUID()));
            patcher.accept(b);
            NativeBridgeFfi.setEntityMetadata(b.build());
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    public static void pushRotationToPumpkin(CraftEntity craftEntity, float yaw, float pitch) {
        pushMetadataPatch(craftEntity, b -> b.setYaw(yaw).setPitch(pitch));
    }

    public static void pushCustomNameComponentToPumpkin(CraftEntity craftEntity, Component name) {
        if (name == null) {
            pushMetadataPatch(craftEntity, b -> b.setClearCustomName(true));
        } else {
            String legacy = LegacyComponentSerializer.legacySection().serialize(name);
            pushMetadataPatch(craftEntity, b -> b.setCustomName(legacy));
        }
    }

    public static void pushCustomNameStringToPumpkin(CraftEntity craftEntity, String name) {
        if (name == null) {
            pushMetadataPatch(craftEntity, b -> b.setClearCustomName(true));
        } else {
            pushMetadataPatch(craftEntity, b -> b.setCustomName(name));
        }
    }

    public static void pushCustomNameVisibleToPumpkin(CraftEntity craftEntity, boolean visible) {
        pushMetadataPatch(craftEntity, b -> b.setCustomNameVisible(visible));
    }

    public static void pushFireTicksToPumpkin(CraftEntity craftEntity, int ticks) {
        pushMetadataPatch(craftEntity, b -> b.setFireTicks(ticks));
    }

    public static void pushVisualFireToPumpkin(CraftEntity craftEntity, boolean visualFire) {
        pushMetadataPatch(craftEntity, b -> b.setVisualFire(visualFire));
    }

    public static void pushFreezeTicksToPumpkin(CraftEntity craftEntity, int ticks) {
        pushMetadataPatch(craftEntity, b -> b.setFreezeTicks(ticks));
    }

    public static void pushAirSupplyToPumpkin(CraftEntity craftEntity, int air) {
        pushMetadataPatch(craftEntity, b -> b.setAirSupply(air));
    }

    public static void pushVisibleByDefaultToPumpkin(CraftEntity craftEntity, boolean visible) {
        if (craftEntity == null || !NativeFastPathFfi.isInitialized()) return;
        try {
            NativeBridgeFfi.setEntityVisibility(
                patchbukkit.entity.SetEntityVisibilityRequest.newBuilder()
                    .setEntity(BridgeUtils.convertUuid(craftEntity.getUniqueId()))
                    .setVisible(visible)
                    .build()
            );
        } catch (Throwable t) {
            LOGGER.log(Level.WARNING, "Could not change whether players see an entity", t);
        }
    }

    public static void pushGlowingToPumpkin(CraftEntity craftEntity, boolean glowing) {
        pushMetadataPatch(craftEntity, b -> b.setGlowing(glowing));
    }

    public static void pushInvisibleToPumpkin(CraftEntity craftEntity, boolean invisible) {
        pushMetadataPatch(craftEntity, b -> b.setInvisible(invisible));
    }

    public static void pushSilentToPumpkin(CraftEntity craftEntity, boolean silent) {
        pushMetadataPatch(craftEntity, b -> b.setSilent(silent));
    }

    public static void pushGravityToPumpkin(CraftEntity craftEntity, boolean gravity) {
        pushMetadataPatch(craftEntity, b -> b.setNoGravity(!gravity));
    }

    public static void pushInvulnerableToPumpkin(CraftEntity craftEntity, boolean invulnerable) {
        pushMetadataPatch(craftEntity, b -> b.setInvulnerable(invulnerable));
    }

    public static void pushFallDistanceToPumpkin(CraftEntity craftEntity, float fallDistance) {
        pushMetadataPatch(craftEntity, b -> b.setFallDistance(fallDistance));
    }

    public static void pushSwimmingToPumpkin(CraftEntity craftEntity, boolean swimming) {
        pushMetadataPatch(craftEntity, b -> b.setSwimming(swimming));
    }

    public static void pushGlidingToPumpkin(CraftEntity craftEntity, boolean gliding) {
        pushMetadataPatch(craftEntity, b -> b.setGliding(gliding));
    }

    public static void pushScoreboardTagToPumpkin(CraftEntity craftEntity, String tag, boolean add) {
        if (craftEntity == null || tag == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        Entity handle = craftEntity.getHandle();
        if (handle == null) return;
        SYNCING.set(true);
        try {
            NativeBridgeFfi.modifyScoreboardTag(
                ModifyScoreboardTagRequest.newBuilder()
                    .setUuid(BridgeUtils.convertUuid(handle.getUUID()))
                    .setTag(tag)
                    .setAdd(add)
                    .build()
            );
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    // ---- Passengers & Vehicles ----

    public static List<org.bukkit.entity.Entity> getPassengersFromPumpkin(
        CraftEntity vehicle,
        List<org.bukkit.entity.Entity> fallback
    ) {
        if (vehicle == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return fallback;
        Entity handle = vehicle.getHandle();
        if (handle == null || CHANGING_RIDING.get().contains(handle)) return fallback;
        SYNCING.set(true);
        try {
            EntityPassengersResponse res = NativeBridgeFfi.getEntityPassengers(BridgeUtils.convertUuid(handle.getUUID()));
            if (res != null) {
                List<org.bukkit.entity.Entity> list = new ArrayList<>(res.getPassengerUuidsCount());
                for (patchbukkit.common.UUID pUuid : res.getPassengerUuidsList()) {
                    UUID u = BridgeUtils.convertUuid(pUuid);
                    org.bukkit.entity.Entity resolved = getOrMirrorEntityByUuid(u);
                    if (resolved != null) {
                        list.add(resolved);
                    }
                }
                return Collections.unmodifiableList(list);
            }
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
        return fallback;
    }

    public static org.bukkit.entity.Entity getVehicleFromPumpkin(
        CraftEntity passenger,
        org.bukkit.entity.Entity fallback
    ) {
        if (passenger == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return fallback;
        Entity handle = passenger.getHandle();
        if (handle == null || CHANGING_RIDING.get().contains(handle)) return fallback;
        SYNCING.set(true);
        try {
            EntityPassengersResponse res = NativeBridgeFfi.getEntityPassengers(BridgeUtils.convertUuid(handle.getUUID()));
            if (res != null) {
                if (res.hasVehicleUuid()) {
                    return getOrMirrorEntityByUuid(BridgeUtils.convertUuid(res.getVehicleUuid()));
                }
                return null;
            }
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
        return fallback;
    }

    public static void pushPassengerToPumpkin(CraftEntity vehicle, org.bukkit.entity.Entity passenger, boolean add) {
        if (vehicle == null || passenger == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        SYNCING.set(true);
        try {
            NativeBridgeFfi.modifyEntityPassenger(
                ModifyEntityPassengerRequest.newBuilder()
                    .setVehicleUuid(BridgeUtils.convertUuid(vehicle.getUniqueId()))
                    .setPassengerUuid(BridgeUtils.convertUuid(passenger.getUniqueId()))
                    .setAdd(add)
                    .build()
            );
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    private static final java.lang.reflect.Field VEHICLE;

    static {
        try {
            VEHICLE = Entity.class.getDeclaredField("vehicle");
            VEHICLE.setAccessible(true);
        } catch (NoSuchFieldException e) {
            throw new ExceptionInInitializerError(e);
        }
    }

    /** The entities whose riding Paper is changing on this thread. For them the mirror is right, not Pumpkin. */
    private static final ThreadLocal<Set<Entity>> CHANGING_RIDING = ThreadLocal.withInitial(HashSet::new);

    /** The entities of one Paper call that changes riding, with the vehicle that each had before. */
    public record RidingChange(Map<Entity, Entity> before) {}

    public static RidingChange beginRidingChange(CraftEntity first, org.bukkit.entity.Entity second) {
        Set<Entity> involved = new java.util.LinkedHashSet<>();
        pullRiding(first, involved);
        if (second instanceof CraftEntity other) {
            pullRiding(other, involved);
        }
        Map<Entity, Entity> before = new java.util.LinkedHashMap<>();
        for (Entity entity : involved) {
            if (CHANGING_RIDING.get().add(entity)) {
                before.put(entity, entity.getVehicle());
            }
        }
        return new RidingChange(before);
    }

    public static void endRidingChange(RidingChange change) {
        CHANGING_RIDING.get().removeAll(change.before().keySet());
        change.before().forEach((rider, before) -> {
            Entity now = rider.getVehicle();
            if (now == before) return;
            Entity vehicle = now != null ? now : before;
            pushPassengerToPumpkin(vehicle.getBukkitEntity(), rider.getBukkitEntity(), now != null);
        });
    }

    /** Copies vehicle and passengers of the entity from Pumpkin to the mirror, without events. */
    public static void pullRiding(CraftEntity craftEntity, Set<Entity> involved) {
        if (craftEntity == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        Entity handle = craftEntity.getHandle();
        if (handle == null) return;
        involved.add(handle);
        if (CHANGING_RIDING.get().contains(handle)) return;
        SYNCING.set(true);
        try {
            EntityPassengersResponse res = NativeBridgeFfi.getEntityPassengers(BridgeUtils.convertUuid(handle.getUUID()));
            if (res == null) return;
            Entity vehicle = res.hasVehicleUuid()
                && getOrMirrorEntityByUuid(BridgeUtils.convertUuid(res.getVehicleUuid())) instanceof CraftEntity craftVehicle
                    ? craftVehicle.getHandle()
                    : null;
            Entity oldVehicle = handle.getVehicle();
            if (oldVehicle != null && oldVehicle != vehicle) {
                oldVehicle.passengers = oldVehicle.passengers.stream()
                    .filter(passenger -> passenger != handle)
                    .collect(com.google.common.collect.ImmutableList.toImmutableList());
                VEHICLE.set(handle, null);
            }
            if (vehicle != null) {
                EntityPassengersResponse riders = NativeBridgeFfi.getEntityPassengers(res.getVehicleUuid());
                if (riders != null) {
                    setMirroredPassengers(vehicle, riders);
                    involved.add(vehicle);
                }
            }
            setMirroredPassengers(handle, res);
            involved.addAll(handle.passengers);
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
        for (Entity entity : List.copyOf(involved)) {
            syncEntityStateFromPumpkin(entity.getBukkitEntity());
        }
    }

    private static void setMirroredPassengers(Entity vehicle, EntityPassengersResponse res) throws IllegalAccessException {
        List<Entity> passengers = new ArrayList<>(res.getPassengerUuidsCount());
        for (patchbukkit.common.UUID uuid : res.getPassengerUuidsList()) {
            if (getOrMirrorEntityByUuid(BridgeUtils.convertUuid(uuid)) instanceof CraftEntity passenger) {
                passengers.add(passenger.getHandle());
            }
        }
        for (Entity old : vehicle.passengers) {
            if (!passengers.contains(old) && old.getVehicle() == vehicle) {
                VEHICLE.set(old, null);
            }
        }
        for (Entity passenger : passengers) {
            VEHICLE.set(passenger, vehicle);
        }
        vehicle.passengers = com.google.common.collect.ImmutableList.copyOf(passengers);
    }

    // ---- LivingEntity Health, MaxHealth, Absorption, Damage, Hand Swing ----

    public static void syncLivingHealthFromPumpkin(CraftLivingEntity living) {
        if (living == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        LivingEntity handle = living.getHandle();
        if (handle == null) return;
        SYNCING.set(true);
        try {
            EntityHealthResponse res = NativeBridgeFfi.getEntityHealth(BridgeUtils.convertUuid(handle.getUUID()));
            if (res != null) {
                if (res.getMaxHealth() > 0.0) {
                    AttributeInstance maxHpAttr = handle.getAttribute(Attributes.MAX_HEALTH);
                    if (maxHpAttr != null && Math.abs(maxHpAttr.getBaseValue() - res.getMaxHealth()) > 1e-4) {
                        maxHpAttr.setBaseValue(res.getMaxHealth());
                    }
                }
                if (res.getHealth() >= 0.0) {
                    handle.setHealth((float) res.getHealth());
                }
                setAbsorptionBypassClamp(handle, (float) Math.max(0.0, res.getAbsorption()));
            }
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    public static void pushLivingHealthToPumpkin(CraftLivingEntity living, double health) {
        if (living == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        LivingEntity handle = living.getHandle();
        if (handle == null) return;
        SYNCING.set(true);
        try {
            NativeBridgeFfi.setEntityHealth(
                SetEntityHealthRequest.newBuilder()
                    .setUuid(BridgeUtils.convertUuid(handle.getUUID()))
                    .setHealth(health)
                    .build()
            );
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    public static void pushMaxHealthToPumpkin(CraftLivingEntity living) {
        if (living == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        LivingEntity handle = living.getHandle();
        if (handle == null) return;
        SYNCING.set(true);
        try {
            double maxHealth = handle.getMaxHealth();
            NativeBridgeFfi.setEntityAttributeBase(
                SetEntityAttributeBaseRequest.newBuilder()
                    .setUuid(BridgeUtils.convertUuid(handle.getUUID()))
                    .setAttribute("minecraft:max_health")
                    .setBaseValue(maxHealth)
                    .build()
            );
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    public static void pushAbsorptionToPumpkin(CraftLivingEntity living, double absorption) {
        if (living == null || SYNCING.get()) return;
        LivingEntity handle = living.getHandle();
        if (handle == null) return;
        setAbsorptionBypassClamp(handle, (float) Math.max(0.0, absorption));
        if (!NativeFastPathFfi.isInitialized()) return;
        SYNCING.set(true);
        try {
            NativeBridgeFfi.setEntityAbsorption(
                SetEntityAbsorptionRequest.newBuilder()
                    .setUuid(BridgeUtils.convertUuid(handle.getUUID()))
                    .setAbsorption(absorption)
                    .build()
            );
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    /**
     * Lets Pumpkin deal the damage instead of the handle. Listeners run inside this call, so SYNCING must
     * not be set: their own calls have to reach Pumpkin.
     */
    public static boolean damageInPumpkin(CraftLivingEntity living, double amount, DamageSource source) {
        if (!NativeFastPathFfi.isInitialized()) return false;
        Preconditions.checkState(!living.getHandle().generation, "Cannot damage entity during world generation");
        DamageEntityRequest.Builder req = DamageEntityRequest.newBuilder()
            .setUuid(BridgeUtils.convertUuid(living.getHandle().getUUID()))
            .setAmount(amount)
            .setDamageType(source.typeHolder().getRegisteredName());
        if (source.getEntity() != null) {
            req.setDamagerUuid(BridgeUtils.convertUuid(source.getEntity().getUUID()));
        }
        if (source.getDirectEntity() != null) {
            req.setDirectUuid(BridgeUtils.convertUuid(source.getDirectEntity().getUUID()));
        }
        Vec3 position = source.sourcePositionRaw();
        if (position != null) {
            req.setSourcePosition(
                patchbukkit.common.Vec3.newBuilder().setX(position.x).setY(position.y).setZ(position.z)
            );
        }
        NativeBridgeFfi.damageEntity(req.build());
        return true;
    }

    /** See {@link #damageInPumpkin} for SYNCING. */
    public static boolean attackInPumpkin(CraftLivingEntity living, org.bukkit.entity.Entity target) {
        if (!NativeFastPathFfi.isInitialized()) return false;
        Preconditions.checkArgument(target != null, "target == null");
        Preconditions.checkState(!living.getHandle().generation, "Cannot attack during world generation");
        NativeBridgeFfi.attackEntity(
            AttackEntityRequest.newBuilder()
                .setUuid(BridgeUtils.convertUuid(living.getHandle().getUUID()))
                .setTargetUuid(BridgeUtils.convertUuid(target.getUniqueId()))
                .build()
        );
        return true;
    }

    /** {@code setHealth(0)} kills: Pumpkin runs the whole death, the handle none of it. */
    public static boolean dieInPumpkin(CraftLivingEntity living, double health) {
        if ((float) health != 0.0F || living.getHandle().generation || SYNCING.get() || !NativeFastPathFfi.isInitialized()) {
            return false;
        }
        living.getHandle().setHealth(0.0F);
        NativeBridgeFfi.setEntityHealth(
            SetEntityHealthRequest.newBuilder()
                .setUuid(BridgeUtils.convertUuid(living.getHandle().getUUID()))
                .setHealth(0.0)
                .build()
        );
        return true;
    }

    public static void pullHurtStateFromPumpkin(CraftLivingEntity living) {
        if (!NativeFastPathFfi.isInitialized()) return;
        LivingEntity handle = living.getHandle();
        EntityHurtState state = NativeBridgeFfi.getEntityHurtState(BridgeUtils.convertUuid(handle.getUUID()));
        if (state == null || !state.hasUuid()) return;
        handle.damageCooldownTime = state.getNoDamageTicks();
        handle.lastHurt = state.getLastDamage();
    }

    public static void pushHurtStateToPumpkin(CraftLivingEntity living) {
        if (!NativeFastPathFfi.isInitialized()) return;
        LivingEntity handle = living.getHandle();
        NativeBridgeFfi.setEntityHurtState(
            EntityHurtState.newBuilder()
                .setUuid(BridgeUtils.convertUuid(handle.getUUID()))
                .setNoDamageTicks(handle.damageCooldownTime)
                .setLastDamage(handle.lastHurt)
                .build()
        );
    }

    public static void pushSwingHandToPumpkin(CraftLivingEntity living, boolean offHand) {
        if (living == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        LivingEntity handle = living.getHandle();
        if (handle == null) return;
        SYNCING.set(true);
        try {
            NativeBridgeFfi.swingEntityHand(
                SwingHandRequest.newBuilder()
                    .setUuid(BridgeUtils.convertUuid(handle.getUUID()))
                    .setOffHand(offHand)
                    .build()
            );
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    // ---- Potion Effects ----

    /** The entity whose effects Paper is changing on this thread. Event handlers must not replace them meanwhile. */
    private static final ThreadLocal<LivingEntity> CHANGING_EFFECTS = new ThreadLocal<>();

    public record EffectChange(LivingEntity outer, Set<Holder<MobEffect>> before) {}

    public static EffectChange beginEffectChange(CraftLivingEntity living) {
        syncPotionEffectsFromPumpkin(living);
        LivingEntity handle = living.getHandle();
        EffectChange change = new EffectChange(CHANGING_EFFECTS.get(), Set.copyOf(handle.getActiveEffectsMap().keySet()));
        CHANGING_EFFECTS.set(handle);
        return change;
    }

    public static void endEffectChange(EffectChange change) {
        CHANGING_EFFECTS.set(change.outer());
    }

    public static void syncPotionEffectsFromPumpkin(CraftLivingEntity living) {
        if (living == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        LivingEntity handle = living.getHandle();
        if (handle == null || handle == CHANGING_EFFECTS.get()) return;
        SYNCING.set(true);
        try {
            GetPotionEffectsResponse res = NativeBridgeFfi.getPotionEffects(BridgeUtils.convertUuid(handle.getUUID()));
            if (res == null) return;
            // Not addEffect: that fires EntityPotionEffectEvent.
            Map<Holder<MobEffect>, MobEffectInstance> effects = handle.getActiveEffectsMap();
            effects.clear();
            for (PotionEffectProto proto : res.getEffectsList()) {
                String keyStr = proto.getEffectType().contains(":")
                    ? proto.getEffectType()
                    : "minecraft:" + proto.getEffectType();
                var holderOpt = BuiltInRegistries.MOB_EFFECT.get(Identifier.parse(keyStr));
                if (holderOpt.isPresent()) {
                    Holder<MobEffect> holder = holderOpt.get();
                    effects.put(holder, new MobEffectInstance(
                        holder,
                        proto.getDuration(),
                        proto.getAmplifier(),
                        proto.getAmbient(),
                        proto.getShowParticles(),
                        proto.getShowIcon()
                    ));
                }
            }
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    public static void pushAddPotionEffectToPumpkin(CraftLivingEntity living, PotionEffect effect, boolean added) {
        if (!added || living == null || effect == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        LivingEntity handle = living.getHandle();
        if (handle == null) return;
        SYNCING.set(true);
        try {
            NativeBridgeFfi.addPotionEffect(
                AddPotionEffectRequest.newBuilder()
                    .setUuid(BridgeUtils.convertUuid(handle.getUUID()))
                    .setEffect(
                        PotionEffectProto.newBuilder()
                            .setEffectType(effect.getType().getKey().asString())
                            .setDuration(effect.getDuration())
                            .setAmplifier(effect.getAmplifier())
                            .setAmbient(effect.isAmbient())
                            .setShowParticles(effect.hasParticles())
                            .setShowIcon(effect.hasIcon())
                            .build()
                    )
                    .build()
            );
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    public static void pushRemovePotionEffectToPumpkin(CraftLivingEntity living, PotionEffectType type) {
        if (living == null || type == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        LivingEntity handle = living.getHandle();
        if (handle == null) return;
        SYNCING.set(true);
        try {
            NativeBridgeFfi.removePotionEffect(
                RemovePotionEffectRequest.newBuilder()
                    .setUuid(BridgeUtils.convertUuid(handle.getUUID()))
                    .setEffectType(type.getKey().asString())
                    .build()
            );
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    /** Removes the effects that Paper removed, which are not those whose event a plugin cancelled. */
    public static void pushRemovedPotionEffectsToPumpkin(CraftLivingEntity living, Set<Holder<MobEffect>> before) {
        Set<Holder<MobEffect>> left = living.getHandle().getActiveEffectsMap().keySet();
        for (Holder<MobEffect> effect : before) {
            if (!left.contains(effect)) {
                pushRemovePotionEffectToPumpkin(
                    living,
                    org.bukkit.craftbukkit.potion.CraftPotionEffectType.minecraftHolderToBukkit(effect)
                );
            }
        }
    }

    // ---- Attributes & Modifiers ----

    public static void registerAttributeOwner(CraftLivingEntity living, org.bukkit.attribute.AttributeInstance inst) {
        if (living == null || inst == null) return;
        ATTRIBUTE_OWNERS.put(inst, living.getUniqueId());
        if (inst instanceof CraftAttributeInstance craftInst) {
            syncAttributeFromPumpkin(craftInst);
        }
    }

    private static int operationToProto(AttributeModifier.Operation op) {
        if (op == null) return 0;
        return switch (op) {
            case ADD_NUMBER -> 0;
            case ADD_SCALAR -> 1;
            case MULTIPLY_SCALAR_1 -> 2;
        };
    }

    private static AttributeModifier.Operation protoToOperation(int op) {
        return switch (op) {
            case 1 -> AttributeModifier.Operation.ADD_SCALAR;
            case 2 -> AttributeModifier.Operation.MULTIPLY_SCALAR_1;
            default -> AttributeModifier.Operation.ADD_NUMBER;
        };
    }

    public static void syncAttributeFromPumpkin(CraftAttributeInstance inst) {
        if (inst == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        UUID ownerUuid = ATTRIBUTE_OWNERS.get(inst);
        if (ownerUuid == null) return;
        Attribute attr = inst.getAttribute();
        if (attr == null) return;
        SYNCING.set(true);
        try {
            GetEntityAttributeResponse res = NativeBridgeFfi.getEntityAttribute(
                GetEntityAttributeRequest.newBuilder()
                    .setUuid(BridgeUtils.convertUuid(ownerUuid))
                    .setAttribute(attr.getKey().asString())
                    .build()
            );
            if (res == null || !res.getFound()) return;
            inst.setBaseValue(res.getBaseValue());
            for (AttributeModifier existing : new ArrayList<>(inst.getModifiers())) {
                inst.removeModifier(existing);
            }
            for (AttributeModifierProto mod : res.getModifiersList()) {
                NamespacedKey key = NamespacedKey.fromString(mod.getId());
                if (key == null) {
                    key = new NamespacedKey("patchbukkit", mod.getId().replaceAll("[^a-z0-9/._-]", "_"));
                }
                inst.addTransientModifier(new AttributeModifier(key, mod.getAmount(), protoToOperation(mod.getOperation())));
            }
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    public static void pushAttributeBaseToPumpkin(CraftAttributeInstance inst, double baseValue) {
        if (inst == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        UUID ownerUuid = ATTRIBUTE_OWNERS.get(inst);
        if (ownerUuid == null) return;
        Attribute attr = inst.getAttribute();
        if (attr == null) return;
        SYNCING.set(true);
        try {
            NativeBridgeFfi.setEntityAttributeBase(
                SetEntityAttributeBaseRequest.newBuilder()
                    .setUuid(BridgeUtils.convertUuid(ownerUuid))
                    .setAttribute(attr.getKey().asString())
                    .setBaseValue(baseValue)
                    .build()
            );
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    public static void pushAttributeModifierToPumpkin(
        CraftAttributeInstance inst,
        AttributeModifier modifier,
        boolean remove
    ) {
        if (inst == null || modifier == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        UUID ownerUuid = ATTRIBUTE_OWNERS.get(inst);
        if (ownerUuid == null) return;
        Attribute attr = inst.getAttribute();
        if (attr == null) return;
        SYNCING.set(true);
        try {
            NativeBridgeFfi.modifyEntityAttributeModifier(
                ModifyEntityAttributeModifierRequest.newBuilder()
                    .setUuid(BridgeUtils.convertUuid(ownerUuid))
                    .setAttribute(attr.getKey().asString())
                    .setModifier(
                        AttributeModifierProto.newBuilder()
                            .setId(modifier.getKey().asString())
                            .setAmount(modifier.getAmount())
                            .setOperation(operationToProto(modifier.getOperation()))
                            .build()
                    )
                    .setRemove(remove)
                    .build()
            );
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    public static void pushRemoveAttributeModifierIdToPumpkin(CraftAttributeInstance inst, String id) {
        if (inst == null || id == null || !NativeFastPathFfi.isInitialized() || SYNCING.get()) return;
        UUID ownerUuid = ATTRIBUTE_OWNERS.get(inst);
        if (ownerUuid == null) return;
        Attribute attr = inst.getAttribute();
        if (attr == null) return;
        SYNCING.set(true);
        try {
            NativeBridgeFfi.modifyEntityAttributeModifier(
                ModifyEntityAttributeModifierRequest.newBuilder()
                    .setUuid(BridgeUtils.convertUuid(ownerUuid))
                    .setAttribute(attr.getKey().asString())
                    .setModifier(AttributeModifierProto.newBuilder().setId(id).build())
                    .setRemove(true)
                    .build()
            );
        } catch (Throwable ignored) {
        } finally {
            SYNCING.set(false);
        }
    }

    // ---- Interceptors & Advice classes ----

    public static final class EntityLookupInterceptor {
        @RuntimeType
        public static Visibility getEntityStatus(@Argument(0) Entity entity) {
            return Visibility.TICKING;
        }
    }

    /** The shadow world loads no chunks, and Paper searches an area for entities only in loaded ones. */
    public static final class OnEntityChunkStatusAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.FieldValue(value = "status", readOnly = false) FullChunkStatus status) {
            status = FullChunkStatus.ENTITY_TICKING;
        }
    }

    public static final class OnAddEntityAdvice {
        @Advice.OnMethodEnter
        public static boolean onEnter(@Advice.Argument(0) Entity entity) {
            return EntityBridge.handleEntityAdding(entity);
        }

        @Advice.OnMethodExit
        public static void onExit(@Advice.Argument(0) Entity entity, @Advice.Enter boolean spawned, @Advice.Return boolean added) {
            if (spawned && !added) {
                EntityBridge.handleEntityRemoved(entity);
            }
        }
    }

    public static final class OnWorldQueryEntitiesAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftWorld world) {
            EntityBridge.refreshEntities(world.getHandle(), true);
        }
    }

    public static final class OnChunkGetEntitiesAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftChunk chunk) {
            EntityBridge.refreshEntities(((CraftWorld) chunk.getWorld()).getHandle(), true);
        }
    }

    public static final class OnEntityGetNearbyAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftEntity entity) {
            EntityBridge.refreshEntities(((CraftWorld) entity.getWorld()).getHandle(), true);
        }
    }

    public static final class OnGetEntityByUuidAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.Argument(0) UUID uuid) {
            EntityBridge.mirrorBeforeLookup(uuid);
        }
    }

    public static final class OnCheckValidityAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftEntity entity) {
            EntityBridge.refreshValidity(entity);
        }
    }

    public static final class OnPullItemAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftItem item) {
            EntityBridge.pullItemFromPumpkin(item);
        }
    }

    public static final class OnPushItemAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftItem item) {
            EntityBridge.pushItemToPumpkin(item, false);
        }
    }

    public static final class OnPushItemStackAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftItem item) {
            EntityBridge.pushItemToPumpkin(item, true);
        }
    }

    public static final class OnTrackingEndAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.Argument(0) Entity entity) {
            EntityBridge.handleEntityRemoved(entity);
        }
    }

    public static final class OnTeleportCrossDimensionAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This Entity entity) {
            EntityBridge.beforeWorldChange(entity);
        }

        @Advice.OnMethodExit
        public static void onExit(@Advice.Return Entity copy) {
            EntityBridge.afterWorldChange(copy);
        }
    }

    public static final class OnTeleportAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity craftEntity, @Advice.Return boolean success) {
            if (success) {
                EntityBridge.handleEntityTeleported(craftEntity);
            }
        }
    }

    public static final class OnTeleportAsyncAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static CompletableFuture<Boolean> onEnter(
            @Advice.This CraftEntity craftEntity,
            @Advice.Argument(0) Location location,
            @Advice.Argument(1) PlayerTeleportEvent.TeleportCause cause,
            @Advice.Argument(2) TeleportFlag[] flags
        ) {
            return EntityBridge.teleportAsync(craftEntity, location, cause, flags);
        }

        @Advice.OnMethodExit
        public static void onExit(
            @Advice.Enter CompletableFuture<Boolean> result,
            @Advice.Return(readOnly = false) CompletableFuture<Boolean> returned
        ) {
            returned = result;
        }
    }

    public static final class OnPlayerTeleportAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter() {
            return NativeFastPathFfi.isInitialized();
        }

        @Advice.OnMethodExit
        public static void onExit(
            @Advice.Enter boolean skipped,
            @Advice.This ServerPlayer player,
            @Advice.Argument(0) TeleportTransition transition,
            @Advice.Return(readOnly = false) ServerPlayer returned
        ) {
            if (skipped) {
                returned = EntityBridge.teleportPlayer(player, transition);
            }
        }
    }

    public static final class OnInternalTeleportAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter(
            @Advice.This ServerGamePacketListenerImpl listener,
            @Advice.Argument(0) PositionMoveRotation destination,
            @Advice.Argument(1) Set<Relative> relatives
        ) {
            if (!NativeFastPathFfi.isInitialized()) return false;
            EntityBridge.movePlayer(listener.player, destination, relatives);
            return true;
        }
    }

    public static final class OnSetVelocityAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity craftEntity, @Advice.Argument(0) Vector velocity) {
            EntityBridge.handleEntityVelocitySet(craftEntity, velocity);
        }
    }

    public static final class OnSyncStateAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftEntity craftEntity) {
            EntityBridge.syncEntityStateFromPumpkin(craftEntity);
        }
    }

    public static final class OnGetLocationAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity craftEntity, @Advice.Return Location location) {
            EntityBridge.refreshLocationOffMain(craftEntity, location);
        }
    }

    public static final class OnIsOnGroundAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity craftEntity, @Advice.Return(readOnly = false) boolean onGround) {
            onGround = EntityBridge.isOnGroundFromPumpkin(craftEntity, onGround);
        }
    }

    public static final class OnSetPoseAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity craftEntity, @Advice.Argument(0) Pose pose) {
            EntityBridge.pushPoseToPumpkin(craftEntity, pose);
        }
    }

    public static final class OnGetEntityIdAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity craftEntity, @Advice.Return(readOnly = false) int id) {
            id = EntityBridge.getEntityIdFromPumpkin(craftEntity, id);
        }
    }

    public static final class OnSetRotationAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) float yaw, @Advice.Argument(1) float pitch) {
            EntityBridge.pushRotationToPumpkin(entity, yaw, pitch);
        }
    }

    public static final class OnSyncMetadataAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftEntity entity) {
            EntityBridge.syncEntityMetadataFromPumpkin(entity);
        }
    }

    public static final class OnSetCustomNameComponentAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) Component name) {
            EntityBridge.pushCustomNameComponentToPumpkin(entity, name);
        }
    }

    public static final class OnSetCustomNameStringAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) String name) {
            EntityBridge.pushCustomNameStringToPumpkin(entity, name);
        }
    }

    public static final class OnSetCustomNameVisibleAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) boolean visible) {
            EntityBridge.pushCustomNameVisibleToPumpkin(entity, visible);
        }
    }

    public static final class OnSetFireTicksAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) int ticks) {
            EntityBridge.pushFireTicksToPumpkin(entity, ticks);
        }
    }

    public static final class OnSetVisualFireAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) boolean visualFire) {
            EntityBridge.pushVisualFireToPumpkin(entity, visualFire);
        }
    }

    public static final class OnSetFreezeTicksAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) int ticks) {
            EntityBridge.pushFreezeTicksToPumpkin(entity, ticks);
        }
    }

    public static final class OnSetVisibleByDefaultAdvice {
        // Before Paper's method, which then shows the entity to each player or hides it.
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftEntity entity, @Advice.Argument(0) boolean visible) {
            if (entity.isVisibleByDefault() != visible) EntityBridge.pushVisibleByDefaultToPumpkin(entity, visible);
        }
    }

    public static final class OnSetGlowingAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) boolean glowing) {
            EntityBridge.pushGlowingToPumpkin(entity, glowing);
        }
    }

    public static final class OnSetInvisibleAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) boolean invisible) {
            EntityBridge.pushInvisibleToPumpkin(entity, invisible);
        }
    }

    public static final class OnSetSilentAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) boolean silent) {
            EntityBridge.pushSilentToPumpkin(entity, silent);
        }
    }

    public static final class OnSetGravityAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) boolean gravity) {
            EntityBridge.pushGravityToPumpkin(entity, gravity);
        }
    }

    public static final class OnSetInvulnerableAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) boolean invulnerable) {
            EntityBridge.pushInvulnerableToPumpkin(entity, invulnerable);
        }
    }

    public static final class OnSetFallDistanceAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) float fallDistance) {
            EntityBridge.pushFallDistanceToPumpkin(entity, fallDistance);
        }
    }

    public static final class OnAddScoreboardTagAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) String tag, @Advice.Return boolean added) {
            if (added) {
                EntityBridge.pushScoreboardTagToPumpkin(entity, tag, true);
            }
        }
    }

    public static final class OnRemoveScoreboardTagAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity entity, @Advice.Argument(0) String tag, @Advice.Return boolean removed) {
            if (removed) {
                EntityBridge.pushScoreboardTagToPumpkin(entity, tag, false);
            }
        }
    }

    public static final class OnGetPassengersAdvice {
        @Advice.OnMethodExit
        public static void onExit(
            @Advice.This CraftEntity vehicle,
            @Advice.Return(readOnly = false) List<org.bukkit.entity.Entity> passengers
        ) {
            passengers = EntityBridge.getPassengersFromPumpkin(vehicle, passengers);
        }
    }

    public static final class OnGetVehicleAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter() {
            return true;
        }

        @Advice.OnMethodExit
        public static void onExit(
            @Advice.This CraftEntity passenger,
            @Advice.Return(readOnly = false) org.bukkit.entity.Entity vehicle
        ) {
            Entity mirrored = passenger.getHandle().getVehicle();
            vehicle = EntityBridge.getVehicleFromPumpkin(passenger, mirrored == null ? null : mirrored.getBukkitEntity());
        }
    }

    public static final class OnIsInsideVehicleAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity passenger, @Advice.Return(readOnly = false) boolean inside) {
            inside = EntityBridge.getVehicleFromPumpkin(passenger, inside ? passenger : null) != null;
        }
    }

    public static final class OnIsEmptyAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftEntity vehicle, @Advice.Return(readOnly = false) boolean empty) {
            empty = EntityBridge.getPassengersFromPumpkin(vehicle, empty ? List.of() : List.of(vehicle)).isEmpty();
        }
    }

    public static final class OnChangePassengerAdvice {
        @Advice.OnMethodEnter
        public static RidingChange onEnter(
            @Advice.This CraftEntity vehicle,
            @Advice.Argument(0) org.bukkit.entity.Entity passenger
        ) {
            return EntityBridge.beginRidingChange(vehicle, passenger);
        }

        @Advice.OnMethodExit(onThrowable = Throwable.class)
        public static void onExit(@Advice.Enter RidingChange change) {
            EntityBridge.endRidingChange(change);
        }
    }

    public static final class OnStopRidingAdvice {
        @Advice.OnMethodEnter
        public static RidingChange onEnter(@Advice.This CraftEntity entity) {
            return EntityBridge.beginRidingChange(entity, null);
        }

        @Advice.OnMethodExit(onThrowable = Throwable.class)
        public static void onExit(@Advice.Enter RidingChange change) {
            EntityBridge.endRidingChange(change);
        }
    }

    public static final class OnPullRidingAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftEntity entity) {
            EntityBridge.pullRiding(entity, new HashSet<>());
        }
    }

    public static final class OnLivingGetHealthAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftLivingEntity living) {
            EntityBridge.syncLivingHealthFromPumpkin(living);
        }
    }

    public static final class OnLivingSetHealthAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter(@Advice.This CraftLivingEntity living, @Advice.Argument(0) double health) {
            return EntityBridge.dieInPumpkin(living, health);
        }

        @Advice.OnMethodExit
        public static void onExit(
            @Advice.Enter boolean died,
            @Advice.This CraftLivingEntity living,
            @Advice.Argument(0) double health
        ) {
            if (!died) {
                EntityBridge.pushLivingHealthToPumpkin(living, health);
            }
        }
    }

    public static final class OnLivingSetMaxHealthAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftLivingEntity living) {
            EntityBridge.pushMaxHealthToPumpkin(living);
        }
    }

    public static final class OnLivingSetAbsorptionAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftLivingEntity living, @Advice.Argument(0) double absorption) {
            EntityBridge.pushAbsorptionToPumpkin(living, absorption);
        }
    }

    public static final class OnLivingDamageAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter(
            @Advice.This CraftLivingEntity living,
            @Advice.Argument(0) double amount,
            @Advice.Argument(1) DamageSource source
        ) {
            return EntityBridge.damageInPumpkin(living, amount, source);
        }
    }

    public static final class OnLivingAttackAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter(
            @Advice.This CraftLivingEntity living,
            @Advice.Argument(0) org.bukkit.entity.Entity target
        ) {
            return EntityBridge.attackInPumpkin(living, target);
        }
    }

    public static final class OnLivingGetHurtStateAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftLivingEntity living) {
            EntityBridge.pullHurtStateFromPumpkin(living);
        }
    }

    public static final class OnLivingSetHurtStateAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftLivingEntity living) {
            EntityBridge.pullHurtStateFromPumpkin(living);
        }

        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftLivingEntity living) {
            EntityBridge.pushHurtStateToPumpkin(living);
        }
    }

    public static final class OnLivingGetAirAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftLivingEntity living) {
            EntityBridge.syncEntityMetadataFromPumpkin(living);
        }
    }

    public static final class OnLivingSetAirAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftLivingEntity living, @Advice.Argument(0) int air) {
            EntityBridge.pushAirSupplyToPumpkin(living, air);
        }
    }

    public static final class OnLivingSyncPoseAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftLivingEntity living) {
            if (living instanceof CraftPlayer cp) {
                PlayerBridge.syncPoseFromPumpkin(cp);
            } else {
                EntityBridge.syncEntityMetadataFromPumpkin(living);
            }
        }
    }

    public static final class OnLivingSetSwimmingAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftLivingEntity living, @Advice.Argument(0) boolean swimming) {
            EntityBridge.pushSwimmingToPumpkin(living, swimming);
        }
    }

    public static final class OnLivingSetGlidingAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftLivingEntity living, @Advice.Argument(0) boolean gliding) {
            EntityBridge.pushGlidingToPumpkin(living, gliding);
        }
    }

    public static final class OnSwingMainHandAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftLivingEntity living) {
            EntityBridge.pushSwingHandToPumpkin(living, false);
        }
    }

    public static final class OnSwingOffHandAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftLivingEntity living) {
            EntityBridge.pushSwingHandToPumpkin(living, true);
        }
    }

    public static final class OnLivingSyncPotionEffectsAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftLivingEntity living) {
            EntityBridge.syncPotionEffectsFromPumpkin(living);
        }
    }

    public static final class OnLivingKnockbackAdvice {
        @Advice.OnMethodEnter
        public static net.minecraft.world.phys.Vec3 onEnter(@Advice.This CraftLivingEntity living) {
            EntityBridge.syncEntityStateFromPumpkin(living);
            return living.getHandle().getDeltaMovement();
        }

        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftLivingEntity living, @Advice.Enter net.minecraft.world.phys.Vec3 before) {
            EntityBridge.pushKnockbackToPumpkin(living, before);
        }
    }

    public static final class OnLivingAddPotionEffectAdvice {
        @Advice.OnMethodEnter
        public static EffectChange onEnter(@Advice.This CraftLivingEntity living) {
            return EntityBridge.beginEffectChange(living);
        }

        @Advice.OnMethodExit(onThrowable = Throwable.class)
        public static void onExit(
            @Advice.This CraftLivingEntity living,
            @Advice.Argument(0) PotionEffect effect,
            @Advice.Return boolean added,
            @Advice.Enter EffectChange change
        ) {
            EntityBridge.endEffectChange(change);
            EntityBridge.pushAddPotionEffectToPumpkin(living, effect, added);
        }
    }

    public static final class OnLivingRemovePotionEffectAdvice {
        @Advice.OnMethodEnter
        public static EffectChange onEnter(@Advice.This CraftLivingEntity living) {
            return EntityBridge.beginEffectChange(living);
        }

        @Advice.OnMethodExit(onThrowable = Throwable.class)
        public static void onExit(@Advice.This CraftLivingEntity living, @Advice.Enter EffectChange change) {
            EntityBridge.endEffectChange(change);
            EntityBridge.pushRemovedPotionEffectsToPumpkin(living, change.before());
        }
    }

    public static final class OnLivingGetAttributeAdvice {
        @Advice.OnMethodExit
        public static void onExit(
            @Advice.This CraftLivingEntity living,
            @Advice.Return org.bukkit.attribute.AttributeInstance inst
        ) {
            EntityBridge.registerAttributeOwner(living, inst);
        }
    }

    public static final class OnSyncAttributeAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftAttributeInstance inst) {
            EntityBridge.syncAttributeFromPumpkin(inst);
        }
    }

    public static final class OnSetAttributeBaseAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftAttributeInstance inst, @Advice.Argument(0) double baseValue) {
            EntityBridge.pushAttributeBaseToPumpkin(inst, baseValue);
        }
    }

    public static final class OnAddAttributeModifierAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftAttributeInstance inst, @Advice.Argument(0) AttributeModifier modifier) {
            EntityBridge.pushAttributeModifierToPumpkin(inst, modifier, false);
        }
    }

    public static final class OnRemoveAttributeModifierAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftAttributeInstance inst, @Advice.Argument(0) AttributeModifier modifier) {
            EntityBridge.pushAttributeModifierToPumpkin(inst, modifier, true);
        }
    }

    public static final class OnRemoveAttributeModifierKeyAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftAttributeInstance inst, @Advice.Argument(0) Key key) {
            if (key != null) {
                EntityBridge.pushRemoveAttributeModifierIdToPumpkin(inst, key.asString());
            }
        }
    }

    public static final class OnRemoveAttributeModifierUuidAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftAttributeInstance inst, @Advice.Argument(0) UUID uuid) {
            if (uuid != null) {
                EntityBridge.pushRemoveAttributeModifierIdToPumpkin(inst, uuid.toString());
            }
        }
    }

    public static final class OnLivingDamageItemStackAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftLivingEntity living) {
            if (living instanceof CraftHumanEntity human && human.getHandle() != null) {
                InventoryBridge.pushAllToPumpkin(human.getHandle().getInventory());
            }
        }
    }
}
