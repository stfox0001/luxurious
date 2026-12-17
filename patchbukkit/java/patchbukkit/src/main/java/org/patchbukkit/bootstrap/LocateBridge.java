package org.patchbukkit.bootstrap;

import com.mojang.datafixers.util.Pair;
import io.papermc.paper.event.world.StructuresLocateEvent;
import io.papermc.paper.util.MCUtil;
import java.util.List;
import java.util.function.Predicate;
import net.bytebuddy.asm.Advice;
import net.bytebuddy.matcher.ElementMatchers;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.HolderSet;
import net.minecraft.core.Registry;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.level.LevelReader;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.biome.BiomeSource;
import net.minecraft.world.level.chunk.ChunkGenerator;
import net.minecraft.world.level.levelgen.structure.Structure;
import org.bukkit.craftbukkit.generator.structure.CraftStructure;
import org.bukkit.craftbukkit.util.CraftLocation;
import org.patchbukkit.bridge.BridgeUtils;
import org.patchbukkit.bridge.NativeFastPathFfi;
import patchbukkit.bridge.NativeBridgeFfi;
import patchbukkit.plugindata.LocateRequest;
import patchbukkit.plugindata.LocateResponse;

/** Structures and biomes are where Pumpkin generates them, so it also looks for them. */
public final class LocateBridge {

    private LocateBridge() {}

    public static void patch() {
        BridgePatcher.register(ChunkGenerator.class, "LocateBridge", builder -> builder
            .visit(Advice.to(StructureAdvice.class).on(ElementMatchers.named("findNearestMapStructure"))));
        BridgePatcher.register(BiomeSource.class, "LocateBridge", builder -> builder
            .visit(Advice.to(BiomeAdvice.class).on(ElementMatchers.named("findClosestBiome3d"))));
    }

    public static Pair<BlockPos, Holder<Structure>> locateStructure(
        ServerLevel level, HolderSet<Structure> wanted, BlockPos origin, int radius, boolean unexplored
    ) {
        List<org.bukkit.generator.structure.Structure> structures =
            wanted.stream().map(CraftStructure::minecraftHolderToBukkit).toList();
        if (structures.isEmpty()) return null;
        StructuresLocateEvent event = new StructuresLocateEvent(
            level.getWorld(), CraftLocation.toBukkit(origin, level), structures, radius, unexplored
        );
        if (!event.callEvent()) return null;
        if (event.getResult() != null) {
            return Pair.of(
                MCUtil.toBlockPos(event.getResult().pos()),
                CraftStructure.bukkitToMinecraftHolder(event.getResult().structure())
            );
        }
        LocateResponse found = NativeBridgeFfi.locateStructure(request(level, CraftLocation.toBlockPos(event.getOrigin()))
            .addAllIds(event.getStructures().stream().map(structure -> structure.getKey().toString()).toList())
            .setRadius(event.getRadius())
            .build());
        return result(level, Registries.STRUCTURE, found);
    }

    public static Pair<BlockPos, Holder<Biome>> locateBiome(
        ServerLevel level, BlockPos origin, int radius, int horizontal, int vertical, Predicate<Holder<Biome>> allowed
    ) {
        LocateRequest.Builder request = request(level, origin)
            .setRadius(radius).setHorizontalStep(horizontal).setVerticalStep(vertical);
        level.registryAccess().lookupOrThrow(Registries.BIOME).listElements()
            .filter(allowed)
            .forEach(biome -> request.addIds(biome.key().identifier().toString()));
        if (request.getIdsCount() == 0) return null;
        return result(level, Registries.BIOME, NativeBridgeFfi.locateBiome(request.build()));
    }

    private static LocateRequest.Builder request(ServerLevel level, BlockPos origin) {
        return LocateRequest.newBuilder()
            .setWorld(BridgeUtils.convertUuid(level.getWorld().getUID()))
            .setX(origin.getX()).setY(origin.getY()).setZ(origin.getZ());
    }

    private static <T> Pair<BlockPos, Holder<T>> result(
        ServerLevel level, ResourceKey<? extends Registry<T>> registry, LocateResponse found
    ) {
        if (found == null || found.getId().isEmpty()) return null;
        return level.registryAccess().lookupOrThrow(registry).get(Identifier.parse(found.getId()))
            .<Pair<BlockPos, Holder<T>>>map(holder -> Pair.of(new BlockPos(found.getX(), found.getY(), found.getZ()), holder))
            .orElse(null);
    }

    public static final class StructureAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter() {
            return NativeFastPathFfi.isInitialized();
        }

        @Advice.OnMethodExit
        public static void onExit(
            @Advice.Enter boolean inPumpkin,
            @Advice.Argument(0) ServerLevel level, @Advice.Argument(1) HolderSet<Structure> wanted,
            @Advice.Argument(2) BlockPos origin, @Advice.Argument(3) int radius, @Advice.Argument(4) boolean unexplored,
            @Advice.Return(readOnly = false) Pair<BlockPos, Holder<Structure>> result
        ) {
            if (inPumpkin) result = LocateBridge.locateStructure(level, wanted, origin, radius, unexplored);
        }
    }

    public static final class BiomeAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter(@Advice.Argument(6) LevelReader level) {
            return level instanceof ServerLevel && NativeFastPathFfi.isInitialized();
        }

        @Advice.OnMethodExit
        public static void onExit(
            @Advice.Enter boolean inPumpkin,
            @Advice.Argument(0) BlockPos origin, @Advice.Argument(1) int radius,
            @Advice.Argument(2) int horizontal, @Advice.Argument(3) int vertical,
            @Advice.Argument(4) Predicate<Holder<Biome>> allowed, @Advice.Argument(6) LevelReader level,
            @Advice.Return(readOnly = false) Pair<BlockPos, Holder<Biome>> result
        ) {
            if (inPumpkin) {
                result = LocateBridge.locateBiome((ServerLevel) level, origin, radius, horizontal, vertical, allowed);
            }
        }
    }
}
