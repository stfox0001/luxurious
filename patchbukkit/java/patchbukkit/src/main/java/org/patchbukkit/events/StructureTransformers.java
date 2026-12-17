package org.patchbukkit.events;

import com.google.protobuf.ByteString;
import java.io.ByteArrayInputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.HashMap;
import java.util.Map;
import java.util.Objects;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicLong;
import java.util.logging.Level;
import java.util.logging.Logger;
import net.minecraft.core.BlockPos;
import net.minecraft.core.RegistryAccess;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.NbtIo;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.ProblemReporter;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntitySpawnReason;
import net.minecraft.world.entity.EntitySpawnRequest;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.storage.TagValueInput;
import net.minecraft.world.level.storage.TagValueOutput;
import org.bukkit.Location;
import org.bukkit.World;
import org.bukkit.block.BlockState;
import org.bukkit.craftbukkit.CraftWorld;
import org.bukkit.craftbukkit.block.CraftBlockEntityState;
import org.bukkit.craftbukkit.block.CraftBlockState;
import org.bukkit.craftbukkit.block.CraftBlockStates;
import org.bukkit.craftbukkit.block.CraftBlockType;
import org.bukkit.event.world.AsyncStructureGenerateEvent;
import org.bukkit.generator.LimitedRegion;
import org.bukkit.util.BlockTransformer;
import org.bukkit.util.BoundingBox;
import org.bukkit.util.EntityTransformer;
import org.jetbrains.annotations.NotNull;
import org.jetbrains.annotations.Nullable;
import patchbukkit.events.Event;
import patchbukkit.events.FireEventResponse;
import patchbukkit.events.StructureTransformBlock;
import patchbukkit.events.StructureTransformEntity;
import patchbukkit.events.StructureTransformEvent;

/**
 * Paper {@code CraftStructureTransformer} for Pumpkin: the transformers listeners left on an
 * {@link AsyncStructureGenerateEvent} are kept under a token, and Pumpkin sends what the pieces of
 * that start placed in the chunk (in placement order) as one {@link StructureTransformEvent}.
 * Every block goes through every block transformer like {@code transformCraftState}, every entity
 * through every entity transformer like {@code transformEntity}.
 *
 * <p>The {@link LimitedRegion} the transformers get reads the center chunk as Paper's region
 * sees it at that write (the chunk before the start, plus the transformed writes before). It cannot
 * read the 16 block buffer around the chunk (Pumpkin does not send the neighbours), nor write.
 */
public final class StructureTransformers {
    private static final Logger LOGGER = Logger.getLogger("PatchBukkit");
    private static final Map<Long, Kept> KEPT = new ConcurrentHashMap<>();
    private static final AtomicLong NEXT_TOKEN = new AtomicLong();

    private record Kept(World world, BlockTransformer[] blocks, EntityTransformer[] entities) {}

    private StructureTransformers() {}

    /**
     * Paper's {@code CraftStructureTransformer} constructor: the transformers in the order of the
     * event's maps. 0 = none, nothing to run.
     */
    static long keep(@NotNull AsyncStructureGenerateEvent event) {
        BlockTransformer[] blocks = event.getBlockTransformers().values().toArray(BlockTransformer[]::new);
        EntityTransformer[] entities = event.getEntityTransformers().values().toArray(EntityTransformer[]::new);
        if (blocks.length == 0 && entities.length == 0) {
            return 0;
        }
        long token = NEXT_TOKEN.incrementAndGet();
        KEPT.put(token, new Kept(event.getWorld(), blocks, entities));
        return token;
    }

    /** Runs on the thread that places the pieces, like Paper: async for world generation. */
    static byte[] fire(@NotNull StructureTransformEvent event) {
        if (event.getIsAsync()) {
            Boolean previous = org.patchbukkit.bootstrap.HeadlessPaperServer.enterAsyncThread();
            try {
                return transform(event);
            } finally {
                org.patchbukkit.bootstrap.HeadlessPaperServer.restoreThreadState(previous);
            }
        }
        synchronized (org.patchbukkit.bootstrap.SchedulerBridge.class) {
            Boolean previous = org.patchbukkit.bootstrap.HeadlessPaperServer.enterPrimaryThread();
            try {
                return transform(event);
            } finally {
                org.patchbukkit.bootstrap.HeadlessPaperServer.restoreThreadState(previous);
            }
        }
    }

    /** The answer: the same lists, rewritten. No data = keep everything. */
    static byte[] transform(@NotNull StructureTransformEvent event) {
        FireEventResponse.Builder response = FireEventResponse.newBuilder().setCancelled(false);
        // Paper discard(): the transformers are used for this one placement.
        Kept kept = KEPT.remove(event.getToken());
        if (kept == null || !(kept.world() instanceof CraftWorld craftWorld)) {
            return response.build().toByteArray();
        }
        ServerLevel level = craftWorld.getHandle();
        Region region = new Region(kept.world(), level.registryAccess(), event);
        LimitedRegion limited = region.proxy();
        StructureTransformEvent.Builder answer = event.toBuilder().clearRegion();
        // TransformerLevelAccessor calls the transformers inline, in the order the pieces make
        // setBlock and addFreshEntity: an entity's come after the blocks written before it, and its
        // LimitedRegion holds only those.
        boolean blocks = kept.blocks().length != 0;
        int block = 0;
        for (int i = 0; i < answer.getEntitiesCount(); i++) {
            StructureTransformEntity placed = answer.getEntities(i);
            int before = (int) Math.min(Integer.toUnsignedLong(placed.getBlocksBefore()), answer.getBlocksCount());
            for (; blocks && block < before; block++) {
                answer.setBlocks(block, transformBlock(kept.blocks(), region, limited, answer.getBlocks(block)));
            }
            if (kept.entities().length != 0) {
                answer.setEntities(i, transformEntity(kept.entities(), level, limited, placed));
            }
        }
        for (; blocks && block < answer.getBlocksCount(); block++) {
            answer.setBlocks(block, transformBlock(kept.blocks(), region, limited, answer.getBlocks(block)));
        }
        return response.setData(Event.newBuilder().setStructureTransform(answer)).build().toByteArray();
    }

    /** Paper {@code CraftStructureTransformer.transformCraftState}. */
    private static StructureTransformBlock transformBlock(
        BlockTransformer[] transformers, Region region, LimitedRegion limited, StructureTransformBlock placed
    ) {
        int x = placed.getX();
        int y = placed.getY();
        int z = placed.getZ();
        CompoundTag nbt = placed.getHasBlockEntity() ? readNbt(placed.getBlockEntity()) : null;
        CraftBlockState original = region.state(x, y, z, Block.stateById(placed.getState()), nbt);
        BlockState blockState = original.copy();
        TransformationState state = new TransformationState(original, region.getBlockState(x, y, z));
        CraftBlockState result;
        try {
            for (BlockTransformer transformer : transformers) {
                blockState = Objects.requireNonNull(
                    transformer.transform(limited, x, y, z, blockState, state), "BlockState can't be null");
                state.destroyCopies();
            }
            result = (CraftBlockState) blockState;
        } catch (RuntimeException e) {
            // Paper lets it end the chunk's generation; here the piece's block stays.
            LOGGER.log(Level.WARNING, "A structure block transformer failed at " + x + " " + y + " " + z, e);
            result = original;
        }
        CompoundTag resultNbt = result instanceof CraftBlockEntityState<?> entityState ? entityState.getSnapshotNBT() : null;
        region.placed(x, y, z, result.getHandle(), resultNbt);
        StructureTransformBlock.Builder out = placed.toBuilder()
            .setState(Block.getId(result.getHandle()))
            .setHasBlockEntity(resultNbt != null)
            .setBlockEntity(resultNbt == null ? ByteString.EMPTY : writeNbt(resultNbt));
        return out.build();
    }

    /** Paper {@code CraftStructureTransformer.transformEntity}. */
    private static StructureTransformEntity transformEntity(
        EntityTransformer[] transformers, ServerLevel level, LimitedRegion limited, StructureTransformEntity placed
    ) {
        CompoundTag tag = readNbt(placed.getNbt());
        Entity entity = tag == null ? null : EntityType.create(
            TagValueInput.create(ProblemReporter.DISCARDING, level.registryAccess(), tag),
            level,
            new EntitySpawnRequest(EntitySpawnReason.STRUCTURE, false),
            true
        ).orElse(null);
        if (entity == null) {
            // Not a vanilla entity: Paper would not have one either; it is placed as it is.
            return placed.toBuilder().setNbt(ByteString.EMPTY).build();
        }
        entity.generation = true;
        CompoundTag before = save(entity);
        boolean allowedToSpawn = true;
        try {
            for (EntityTransformer transformer : transformers) {
                allowedToSpawn = transformer.transform(
                    limited, entity.getBlockX(), entity.getBlockY(), entity.getBlockZ(), entity.getBukkitEntity(), allowedToSpawn);
            }
        } catch (RuntimeException e) {
            LOGGER.log(Level.WARNING, "A structure entity transformer failed for " + entity, e);
            return placed.toBuilder().setNbt(ByteString.EMPTY).build();
        }
        CompoundTag after = save(entity);
        // Only what a transformer changed goes back: Pumpkin keeps its own data otherwise.
        ByteString changed = after.equals(before) ? ByteString.EMPTY : writeNbt(after);
        return StructureTransformEntity.newBuilder().setAllowed(allowedToSpawn).setNbt(changed).build();
    }

    private static CompoundTag save(Entity entity) {
        TagValueOutput output = TagValueOutput.createWithContext(ProblemReporter.DISCARDING, entity.registryAccess());
        entity.saveWithoutId(output);
        CompoundTag tag = output.buildResult();
        tag.putString("id", EntityType.getKey(entity.getType()).toString());
        tag.remove("UUID");
        return tag;
    }

    @Nullable
    private static CompoundTag readNbt(ByteString bytes) {
        if (bytes.isEmpty()) {
            return null;
        }
        try {
            return NbtIo.read(new DataInputStream(new ByteArrayInputStream(bytes.toByteArray())));
        } catch (IOException e) {
            LOGGER.log(Level.FINE, "Unreadable structure NBT", e);
            return null;
        }
    }

    private static ByteString writeNbt(CompoundTag tag) {
        ByteString.Output bytes = ByteString.newOutput();
        try {
            NbtIo.write(tag, new DataOutputStream(bytes));
        } catch (IOException e) {
            throw new IllegalStateException(e);
        }
        return bytes.toByteString();
    }

    /** Paper {@code CraftStructureTransformer.CraftTransformationState}. */
    private static final class TransformationState implements BlockTransformer.TransformationState {
        private final BlockState original;
        private final BlockState world;
        private BlockState originalCopy;
        private BlockState worldCopy;

        private TransformationState(BlockState original, BlockState world) {
            this.original = original;
            this.world = world;
        }

        @Override
        public BlockState getOriginal() {
            return this.originalCopy != null ? this.originalCopy : (this.originalCopy = this.original.copy());
        }

        @Override
        public BlockState getWorld() {
            return this.worldCopy != null ? this.worldCopy : (this.worldCopy = this.world.copy());
        }

        private void destroyCopies() {
            this.originalCopy = null;
            this.worldCopy = null;
        }
    }

    /**
     * The center chunk as Paper's {@code CraftLimitedRegion} reads it during the placement: the
     * chunk before the start, with the transformed writes placed so far.
     */
    static final class Region implements InvocationHandler {
        private final World world;
        private final RegistryAccess registry;
        private final int chunkX;
        private final int chunkZ;
        private final int minY;
        private final short[] states;
        private final BoundingBox box;
        private final Map<Long, net.minecraft.world.level.block.state.BlockState> placedStates = new HashMap<>();
        private final Map<Long, CompoundTag> placedNbt = new HashMap<>();

        Region(World world, RegistryAccess registry, StructureTransformEvent event) {
            this.world = world;
            this.registry = registry;
            this.chunkX = event.getChunkX();
            this.chunkZ = event.getChunkZ();
            this.minY = event.getMinY();
            byte[] raw = event.getRegion().toByteArray();
            this.states = new short[raw.length / 2];
            for (int i = 0; i < this.states.length; i++) {
                this.states[i] = (short) ((raw[2 * i] & 0xFF) | ((raw[2 * i + 1] & 0xFF) << 8));
            }
            // CraftLimitedRegion: the chunk with a 16 block buffer, the world's height.
            int x = this.chunkX << 4;
            int z = this.chunkZ << 4;
            this.box = new BoundingBox(x - 16, world.getMinHeight(), z - 16, x + 16 + 16, world.getMaxHeight(), z + 16 + 16);
        }

        LimitedRegion proxy() {
            return (LimitedRegion) Proxy.newProxyInstance(
                LimitedRegion.class.getClassLoader(), new Class<?>[] {LimitedRegion.class}, this);
        }

        CraftBlockState state(int x, int y, int z, net.minecraft.world.level.block.state.BlockState state, @Nullable CompoundTag nbt) {
            return (CraftBlockState) CraftBlockStates.getBlockState(this.registry, new BlockPos(x, y, z), state, nbt);
        }

        void placed(int x, int y, int z, net.minecraft.world.level.block.state.BlockState state, @Nullable CompoundTag nbt) {
            long key = BlockPos.asLong(x, y, z);
            this.placedStates.put(key, state);
            if (nbt == null) {
                this.placedNbt.remove(key);
            } else {
                this.placedNbt.put(key, nbt.copy());
            }
        }

        private net.minecraft.world.level.block.state.BlockState nms(int x, int y, int z) {
            if (!this.box.contains(x, y, z)) {
                throw new IllegalArgumentException("Coordinates " + x + ", " + y + ", " + z + " are not in the region");
            }
            var placed = this.placedStates.get(BlockPos.asLong(x, y, z));
            if (placed != null) {
                return placed;
            }
            int index = ((y - this.minY) * 16 + (z & 15)) * 16 + (x & 15);
            if (x >> 4 != this.chunkX || z >> 4 != this.chunkZ || index < 0 || index >= this.states.length) {
                throw new UnsupportedOperationException(
                    "PatchBukkit: a structure transformer's LimitedRegion only reads its center chunk");
            }
            return Block.stateById(Short.toUnsignedInt(this.states[index]));
        }

        BlockState getBlockState(int x, int y, int z) {
            CompoundTag nbt = this.placedNbt.get(BlockPos.asLong(x, y, z));
            return state(x, y, z, nms(x, y, z), nbt == null ? null : nbt.copy());
        }

        @Override
        public Object invoke(Object proxy, Method method, Object[] args) throws Throwable {
            String name = method.getName();
            int count = args == null ? 0 : args.length;
            switch (name) {
                case "getBuffer":
                    return 16;
                case "getWorld":
                    return this.world;
                case "getCenterChunkX":
                    return this.chunkX;
                case "getCenterChunkZ":
                    return this.chunkZ;
                case "getCenterBlockX":
                    return this.chunkX << 4;
                case "getCenterBlockZ":
                    return this.chunkZ << 4;
                case "toString":
                    return "PatchBukkitStructureRegion{" + this.chunkX + ", " + this.chunkZ + "}";
                case "hashCode":
                    return System.identityHashCode(proxy);
                case "equals":
                    return count == 1 && proxy == args[0];
                default:
                    break;
            }
            int[] pos = position(args);
            if (pos != null) {
                switch (name) {
                    case "isInRegion":
                        // CraftLimitedRegion.isInRegion(Location) uses the exact coordinates.
                        return args[0] instanceof Location location
                            ? this.box.contains(location.getX(), location.getY(), location.getZ())
                            : this.box.contains(pos[0], pos[1], pos[2]);
                    case "getBlockState":
                        return getBlockState(pos[0], pos[1], pos[2]);
                    case "getBlockData":
                        return nms(pos[0], pos[1], pos[2]).asBlockData();
                    case "getType":
                        return CraftBlockType.minecraftToBukkit(nms(pos[0], pos[1], pos[2]).getBlock());
                    default:
                        break;
                }
            }
            throw new UnsupportedOperationException(
                "PatchBukkit: LimitedRegion." + name + " is not available to structure transformers");
        }

        /** (x, y, z) or a Location, as the read methods take them. */
        @Nullable
        private static int[] position(Object[] args) {
            if (args == null) {
                return null;
            }
            if (args.length == 1 && args[0] instanceof Location location) {
                return new int[] {location.getBlockX(), location.getBlockY(), location.getBlockZ()};
            }
            if (args.length == 3 && args[0] instanceof Integer x && args[1] instanceof Integer y && args[2] instanceof Integer z) {
                return new int[] {x, y, z};
            }
            return null;
        }
    }
}
