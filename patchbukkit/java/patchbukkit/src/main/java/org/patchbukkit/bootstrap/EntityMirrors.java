package org.patchbukkit.bootstrap;

import ca.spottedleaf.moonrise.common.util.TickThread;
import com.mojang.logging.LogUtils;
import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import java.util.logging.Level;
import java.util.logging.Logger;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.util.ProblemReporter;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntitySpawnReason;
import net.minecraft.world.entity.EntitySpawnRequest;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.storage.TagValueInput;
import org.bukkit.Bukkit;
import org.bukkit.World;
import org.bukkit.craftbukkit.CraftWorld;
import org.bukkit.craftbukkit.entity.CraftEntity;
import org.bukkit.craftbukkit.event.CraftEventFactory;
import org.patchbukkit.bridge.BridgeUtils;
import org.patchbukkit.bridge.NativeFastPathFfi;
import patchbukkit.bridge.NativeBridgeFfi;
import patchbukkit.plugindata.AddedEntity;
import patchbukkit.plugindata.ChunkEntities;
import patchbukkit.plugindata.EntityChange;
import patchbukkit.plugindata.EntityChangesRequest;
import patchbukkit.plugindata.EntityChangesResponse;
import patchbukkit.plugindata.WorldEntityChanges;

/**
 * Keeps Paper's worlds filled with the entities of Pumpkin's: puts in what was spawned or loaded, with its saved
 * data, and takes out what was removed or unloaded.
 */
public final class EntityMirrors {

    private static final Logger LOGGER = Logger.getLogger("PatchBukkit");
    private static final Field BUKKIT_ENTITY = bukkitEntityField();
    private static boolean syncing;

    private EntityMirrors() {}

    private static Field bukkitEntityField() {
        try {
            Field field = Entity.class.getDeclaredField("bukkitEntity");
            field.setAccessible(true);
            return field;
        } catch (ReflectiveOperationException e) {
            throw new ExceptionInInitializerError(e);
        }
    }

    /** Takes over the entities that came and went in Pumpkin since the last call. */
    static void sync() {
        if (syncing || !TickThread.isTickThread() || !NativeFastPathFfi.isInitialized()) return;
        EntityChangesRequest.Builder request = EntityChangesRequest.newBuilder();
        for (World world : Bukkit.getWorlds()) {
            request.addWorlds(BridgeUtils.convertUuid(world.getUID()));
        }
        syncing = true;
        try {
            EntityChangesResponse response = NativeBridgeFfi.getEntityChanges(request.build());
            if (response != null && response.getWorldsCount() > 0) apply(response);
        } finally {
            syncing = false;
        }
    }

    private static void apply(EntityChangesResponse response) {
        Map<String, String> worldByAdded = new HashMap<>();
        if (response.getWorldsCount() > 1) {
            for (WorldEntityChanges world : response.getWorldsList()) {
                for (EntityChange change : world.getChangesList()) {
                    if (change.hasAdded()) {
                        worldByAdded.put(change.getAdded().getUuid().getValue(), world.getWorldUuid().getValue());
                    }
                }
            }
        }
        for (WorldEntityChanges changes : response.getWorldsList()) {
            String worldUuid = changes.getWorldUuid().getValue();
            if (!(Bukkit.getWorld(UUID.fromString(worldUuid)) instanceof CraftWorld world)) continue;
            ServerLevel level = world.getHandle();
            for (EntityChange change : changes.getChangesList()) {
                try {
                    switch (change.getChangeCase()) {
                        case ADDED -> add(level, change.getAdded());
                        case REMOVED -> {
                            String uuid = change.getRemoved().getValue();
                            // An entity that went to another world stays the same for plugins.
                            if (worldUuid.equals(worldByAdded.getOrDefault(uuid, worldUuid))) {
                                remove(level.getEntity(UUID.fromString(uuid)), Entity.RemovalReason.DISCARDED);
                            }
                        }
                        case LOADED -> CraftEventFactory.callEntitiesLoadEvent(
                            level, position(change.getLoaded()), mirrors(level, change.getLoaded()));
                        case UNLOADED -> {
                            List<Entity> entities = mirrors(level, change.getUnloaded());
                            ChunkPos chunk = position(change.getUnloaded());
                            CraftEventFactory.callEntitiesUnloadEvent(level, chunk, entities);
                            for (Entity entity : entities) {
                                PluginDataBridge.entityUnloaded(entity, level, chunk);
                                remove(entity, Entity.RemovalReason.UNLOADED_TO_CHUNK);
                            }
                        }
                        default -> {}
                    }
                } catch (RuntimeException e) {
                    LOGGER.log(Level.WARNING, "Failed to show plugins " + change.getChangeCase() + " entities", e);
                }
            }
        }
    }

    private static ChunkPos position(ChunkEntities chunk) {
        return new ChunkPos(chunk.getX(), chunk.getZ());
    }

    private static List<Entity> mirrors(ServerLevel level, ChunkEntities chunk) {
        List<Entity> entities = new ArrayList<>(chunk.getEntitiesCount());
        for (patchbukkit.common.UUID uuid : chunk.getEntitiesList()) {
            Entity entity = level.getEntity(UUID.fromString(uuid.getValue()));
            if (entity != null) entities.add(entity);
        }
        return entities;
    }

    private static void add(ServerLevel level, AddedEntity added) {
        UUID uuid = UUID.fromString(added.getUuid().getValue());
        if (level.getEntity(uuid) != null || EntityBridge.placeUnplaced(uuid)) return;
        CraftEntity known = null;
        for (ServerLevel other : level.getServer().getAllLevels()) {
            Entity entity = other.getEntity(uuid);
            if (entity instanceof ServerPlayer) return;
            if (entity != null) {
                known = entity.getBukkitEntityRaw();
                remove(entity, Entity.RemovalReason.CHANGED_DIMENSION);
            }
        }

        CompoundTag nbt = PluginDataBridge.read(added.getNbt().toByteArray());
        // Pumpkin has the teams and passengers.
        nbt.remove("Team");
        nbt.remove("Passengers");
        EntityBridge.addBlockPos(nbt);
        Entity entity;
        try (ProblemReporter.ScopedCollector problems = new ProblemReporter.ScopedCollector(
                () -> "entity " + uuid, LogUtils.getLogger())) {
            entity = EntityType.create(
                TagValueInput.create(problems, level.registryAccess(), nbt),
                level,
                new EntitySpawnRequest(EntitySpawnReason.LOAD, false)
            ).orElse(null);
        }
        if (entity == null) return;
        entity.setUUID(uuid);
        entity.setId(added.getId());
        if (known != null) {
            known.setHandle(entity);
            try {
                BUKKIT_ENTITY.set(entity, known);
            } catch (IllegalAccessException e) {
                throw new IllegalStateException(e);
            }
        }
        EntityBridge.placeMirror(entity);
    }

    private static void remove(Entity entity, Entity.RemovalReason reason) {
        if (entity != null && !(entity instanceof ServerPlayer)) EntityBridge.removeMirror(entity, reason);
    }
}
