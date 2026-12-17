package org.patchbukkit.bootstrap;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.lang.reflect.Field;
import java.util.AbstractMap;
import java.util.AbstractSet;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Iterator;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.logging.Level;
import java.util.logging.Logger;
import net.bytebuddy.asm.Advice;
import net.bytebuddy.matcher.ElementMatchers;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.Tag;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.level.ChunkPos;
import org.bukkit.craftbukkit.CraftChunk;
import org.bukkit.craftbukkit.CraftWorld;
import org.bukkit.craftbukkit.entity.CraftEntity;
import org.bukkit.craftbukkit.persistence.CraftPersistentDataContainer;
import org.bukkit.persistence.PersistentDataContainer;
import org.jetbrains.annotations.Nullable;
import org.patchbukkit.bridge.BridgeUtils;
import org.patchbukkit.bridge.NativeFastPathFfi;
import patchbukkit.bridge.NativeBridgeFfi;
import patchbukkit.plugindata.ChunkHolder;
import patchbukkit.plugindata.DataHolder;
import patchbukkit.plugindata.NbtResponse;
import patchbukkit.plugindata.SuccessResponse;
import patchbukkit.plugindata.UpdatePluginDataRequest;

/**
 * Keeps the persistent data containers of entities, players, chunks and worlds in Pumpkin, which saves them with
 * their holder. A container is read once, when a plugin first asks for it; after that only changes cross the bridge.
 * Block entities need none of this: their container is part of the block entity data.
 */
public final class PluginDataBridge {

    private static final Logger LOGGER = Logger.getLogger("PatchBukkit");
    private static final Field TAGS = tagsField();

    private PluginDataBridge() {}

    private static Field tagsField() {
        try {
            Field field = CraftPersistentDataContainer.class.getDeclaredField("customDataTags");
            field.setAccessible(true);
            return field;
        } catch (ReflectiveOperationException e) {
            throw new ExceptionInInitializerError(e);
        }
    }

    public static void patch() {
        BridgePatcher.register(CraftEntity.class, "PluginDataBridge", builder -> builder
            .visit(Advice.to(OfEntity.class).on(
                ElementMatchers.named("getPersistentDataContainer")
                    .and(ElementMatchers.returns(CraftPersistentDataContainer.class))
            ))
        );
        BridgePatcher.register(CraftChunk.class, "PluginDataBridge", builder -> builder
            .visit(Advice.to(OfChunk.class).on(ElementMatchers.named("getPersistentDataContainer")))
        );
        BridgePatcher.register(CraftWorld.class, "PluginDataBridge", builder -> builder
            .visit(Advice.to(OfWorld.class).on(ElementMatchers.named("getPersistentDataContainer")))
        );
    }

    public static void attachEntity(CraftEntity entity, CraftPersistentDataContainer container) {
        if (container == null || isAttached(container)) return;
        attach(container, DataHolder.newBuilder().setEntity(BridgeUtils.convertUuid(entity.getUniqueId())).build());
    }

    public static void attachChunk(CraftChunk chunk, PersistentDataContainer container) {
        if (!(container instanceof CraftPersistentDataContainer craft) || isAttached(craft)) return;
        ChunkHolder.Builder holder = ChunkHolder.newBuilder()
            .setWorldUuid(BridgeUtils.convertUuid(chunk.getWorld().getUID()))
            .setX(chunk.getX())
            .setZ(chunk.getZ());
        attach(craft, DataHolder.newBuilder().setChunk(holder).build());
    }

    public static void attachWorld(CraftWorld world, PersistentDataContainer container) {
        if (!(container instanceof CraftPersistentDataContainer craft) || isAttached(craft)) return;
        attach(craft, DataHolder.newBuilder().setWorld(BridgeUtils.convertUuid(world.getUID())).build());
    }

    /** Saves what plugins set before Pumpkin knew the entity. */
    static void entityAdded(Entity entity) {
        CraftEntity craft = entity.getBukkitEntityRaw();
        if (craft != null && craft.getPersistentDataContainer().getRaw() instanceof LiveTags tags) tags.push();
    }

    /** Saves what plugins set after Pumpkin had unloaded the entity with a chunk. */
    static void entityUnloaded(Entity entity, ServerLevel level, ChunkPos chunk) {
        CraftEntity craft = entity.getBukkitEntityRaw();
        if (craft != null && craft.getPersistentDataContainer().getRaw() instanceof LiveTags tags) {
            tags.push(ChunkHolder.newBuilder()
                .setWorldUuid(BridgeUtils.convertUuid(level.getWorld().getUID()))
                .setX(chunk.x())
                .setZ(chunk.z())
                .build());
        }
    }

    private static boolean isAttached(CraftPersistentDataContainer container) {
        return container.getRaw() instanceof LiveTags;
    }

    private static void attach(CraftPersistentDataContainer container, DataHolder holder) {
        if (!NativeFastPathFfi.isInitialized()) return;
        synchronized (container) {
            if (isAttached(container)) return;
            LiveTags tags = new LiveTags(holder);
            NbtResponse saved = NativeBridgeFfi.getPluginData(holder);
            if (saved != null && saved.getFound()) {
                CompoundTag values = read(saved.getNbt().toByteArray());
                for (String key : values.keySet()) {
                    tags.values.put(key, values.get(key));
                }
            } else {
                // Pumpkin gets the entity later, with all that it has by then.
                Map<String, Tag> own = container.getRaw();
                tags.values.putAll(own);
                tags.changed.addAll(own.keySet());
            }
            try {
                TAGS.set(container, tags);
            } catch (IllegalAccessException e) {
                throw new IllegalStateException(e);
            }
        }
    }

    public static CompoundTag read(byte[] nbt) {
        try (DataInputStream input = new DataInputStream(new ByteArrayInputStream(nbt))) {
            return NbtIo.read(input);
        } catch (IOException e) {
            throw new IllegalStateException("Luxurious sent broken data", e);
        }
    }

    private static com.google.protobuf.ByteString write(CompoundTag tag) {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (DataOutputStream output = new DataOutputStream(bytes)) {
            NbtIo.write(tag, output);
        } catch (IOException e) {
            throw new IllegalArgumentException("The persistent data cannot be saved", e);
        }
        return com.google.protobuf.ByteString.copyFrom(bytes.toByteArray());
    }

    /** The tags of a container. Every change goes to Pumpkin at once, or when Pumpkin has the holder. */
    private static final class LiveTags extends AbstractMap<String, Tag> {

        private final DataHolder holder;
        private final Map<String, Tag> values = new HashMap<>();
        /** Keys whose value Pumpkin does not have yet. */
        private final Set<String> changed = new HashSet<>();
        private boolean cleared;

        LiveTags(DataHolder holder) {
            this.holder = holder;
        }

        void push() {
            push(null);
        }

        synchronized void push(@Nullable ChunkHolder unloadedWith) {
            if (changed.isEmpty() && !cleared) return;
            UpdatePluginDataRequest.Builder request =
                UpdatePluginDataRequest.newBuilder().setHolder(holder).setClear(cleared);
            if (unloadedWith != null) request.setUnloadedWith(unloadedWith);
            CompoundTag entries = new CompoundTag();
            for (String key : changed) {
                Tag value = values.get(key);
                if (value == null) {
                    request.addRemoved(key);
                } else {
                    entries.put(key, value);
                }
            }
            if (!entries.isEmpty()) request.setEntries(write(entries));
            try {
                SuccessResponse response = NativeBridgeFfi.updatePluginData(request.build());
                if (response != null && response.getSuccess()) {
                    changed.clear();
                    cleared = false;
                }
            } catch (RuntimeException e) {
                LOGGER.log(Level.WARNING, "Failed to save persistent data", e);
            }
        }

        @Override
        public synchronized Tag get(Object key) {
            return values.get(key);
        }

        @Override
        public synchronized boolean containsKey(Object key) {
            return values.containsKey(key);
        }

        @Override
        public synchronized int size() {
            return values.size();
        }

        @Override
        public synchronized Tag put(String key, Tag value) {
            Tag previous = values.put(key, value);
            changed.add(key);
            push();
            return previous;
        }

        @Override
        public synchronized void putAll(Map<? extends String, ? extends Tag> other) {
            values.putAll(other);
            changed.addAll(other.keySet());
            push();
        }

        @Override
        public synchronized Tag remove(Object key) {
            Tag previous = values.remove(key);
            if (previous != null) {
                changed.add((String) key);
                push();
            }
            return previous;
        }

        @Override
        public synchronized void clear() {
            if (values.isEmpty()) return;
            values.clear();
            changed.clear();
            cleared = true;
            push();
        }

        @Override
        public Set<Entry<String, Tag>> entrySet() {
            List<Entry<String, Tag>> entries;
            synchronized (this) {
                entries = new ArrayList<>(values.size());
                values.forEach((key, value) -> entries.add(new SimpleEntry<>(key, value) {
                    @Override
                    public Tag setValue(Tag changedValue) {
                        LiveTags.this.put(key, changedValue);
                        return super.setValue(changedValue);
                    }
                }));
            }
            return new AbstractSet<>() {
                @Override
                public Iterator<Entry<String, Tag>> iterator() {
                    Iterator<Entry<String, Tag>> iterator = entries.iterator();
                    return new Iterator<>() {
                        private String last;

                        @Override
                        public boolean hasNext() {
                            return iterator.hasNext();
                        }

                        @Override
                        public Entry<String, Tag> next() {
                            Entry<String, Tag> entry = iterator.next();
                            last = entry.getKey();
                            return entry;
                        }

                        @Override
                        public void remove() {
                            iterator.remove();
                            LiveTags.this.remove(last);
                        }
                    };
                }

                @Override
                public int size() {
                    return entries.size();
                }
            };
        }
    }

    public static final class OfEntity {
        @Advice.OnMethodExit
        public static void onExit(
            @Advice.This CraftEntity entity, @Advice.Return CraftPersistentDataContainer container
        ) {
            PluginDataBridge.attachEntity(entity, container);
        }
    }

    public static final class OfChunk {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftChunk chunk, @Advice.Return PersistentDataContainer container) {
            PluginDataBridge.attachChunk(chunk, container);
        }
    }

    public static final class OfWorld {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftWorld world, @Advice.Return PersistentDataContainer container) {
            PluginDataBridge.attachWorld(world, container);
        }
    }

    /** Whether the client shows a toast when the player learns the recipe. */
    public static boolean showsNotification(org.bukkit.NamespacedKey recipe) {
        var key = net.minecraft.resources.ResourceKey.create(
            net.minecraft.core.registries.Registries.RECIPE,
            org.bukkit.craftbukkit.util.CraftNamespacedKey.toMinecraft(recipe)
        );
        return net.minecraft.server.MinecraftServer.getServer().getRecipeManager().byKey(key)
            .map(holder -> holder.value().showNotification())
            .orElse(true);
    }
}
