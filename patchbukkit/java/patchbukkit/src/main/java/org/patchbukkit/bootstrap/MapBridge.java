package org.patchbukkit.bootstrap;

import com.google.protobuf.ByteString;
import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.ConcurrentHashMap;
import java.util.logging.Level;
import java.util.logging.Logger;
import net.bytebuddy.asm.Advice;
import net.bytebuddy.implementation.bytecode.assign.Assigner;
import net.bytebuddy.matcher.ElementMatchers;
import net.minecraft.core.BlockPos;
import net.minecraft.core.component.DataComponents;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.NbtOps;
import net.minecraft.network.protocol.Packet;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.MapItem;
import net.minecraft.world.level.saveddata.maps.MapId;
import net.minecraft.world.level.saveddata.maps.MapItemSavedData;
import org.bukkit.Bukkit;
import org.bukkit.World;
import org.bukkit.craftbukkit.CraftServer;
import org.bukkit.craftbukkit.CraftWorld;
import org.bukkit.craftbukkit.entity.CraftPlayer;
import org.bukkit.craftbukkit.map.CraftMapRenderer;
import org.bukkit.craftbukkit.map.CraftMapView;
import org.bukkit.event.server.MapInitializeEvent;
import org.patchbukkit.bridge.BridgeUtils;
import patchbukkit.bridge.NativeBridgeFfi;
import patchbukkit.server.MapNbt;
import patchbukkit.server.MapRequest;
import patchbukkit.server.MapViewer;
import patchbukkit.server.SetMapSettingsRequest;

/**
 * Maps live in Pumpkin. A plugin gets a copy, whose settings are sent back when they change. Pumpkin does not draw a
 * map that has renderers of plugins: it says who looks at it, and the packets come from Paper's own code.
 */
public final class MapBridge {

    private static final Logger LOGGER = Logger.getLogger("PatchBukkit");
    private static final Map<Integer, Shown> MAPS = new ConcurrentHashMap<>();

    private record Settings(
        int scale, int centerX, int centerZ, String dimension, boolean locked, boolean tracking, boolean unlimited,
        boolean renderedByPlugin
    ) {
        static Settings of(MapItemSavedData map) {
            var renderers = map.mapView.getRenderers();
            boolean vanilla = renderers.size() == 1 && renderers.getFirst().getClass() == CraftMapRenderer.class;
            return new Settings(
                map.scale, map.centerX, map.centerZ, map.dimension.identifier().toString(), map.locked,
                map.trackingPosition, map.unlimitedTracking, !vanilla
            );
        }
    }

    private static final class Shown {
        final MapItemSavedData map;
        Settings sent;

        Shown(MapItemSavedData map) {
            this.map = map;
            this.sent = Settings.of(map);
        }
    }

    private MapBridge() {}

    public static void patch() {
        BridgePatcher.register(CraftServer.class, "MapBridge", builder -> builder
            .visit(Advice.to(GetMapAdvice.class).on(
                ElementMatchers.named("getMap").and(ElementMatchers.takesArguments(int.class))
                    .and(ElementMatchers.returns(CraftMapView.class))))
            .visit(Advice.to(CreateMapAdvice.class).on(
                ElementMatchers.named("createMap").and(ElementMatchers.takesArguments(World.class))
                    .and(ElementMatchers.returns(CraftMapView.class)))));
        BridgePatcher.register(MapItem.class, "MapBridge", builder -> builder
            .visit(Advice.to(NewDataAdvice.class).on(ElementMatchers.named("createNewSavedData")))
            .visit(Advice.to(PreviewAdvice.class).on(ElementMatchers.named("renderBiomePreviewMap"))));
        BridgePatcher.register(ServerLevel.class, "MapBridge", builder -> builder
            .visit(Advice.to(GetDataAdvice.class).on(ElementMatchers.named("getMapData"))));
    }

    /** The view of a map of Pumpkin, {@code null} if there is none with the id. */
    public static CraftMapView getMap(int id) {
        Shown shown = MAPS.get(id);
        if (shown != null) return shown.map.mapView;
        MapInitializeEvent event = initialize(id);
        if (event == null) return null;
        event.callEvent();
        return (CraftMapView) event.getMap();
    }

    /** Returns the event for a map that no plugin has seen yet, otherwise {@code null}. */
    public static MapInitializeEvent initialize(int id) {
        if (MAPS.containsKey(id)) return null;
        MapItemSavedData map = read(id);
        if (map == null) return null;
        map.id = new MapId(id);
        return MAPS.putIfAbsent(id, new Shown(map)) == null ? new MapInitializeEvent(map.mapView) : null;
    }

    public static CraftMapView createMap(World world) {
        ServerLevel level = ((CraftWorld) world).getHandle();
        BlockPos spawn = level.serverLevelData.getRespawnData().pos();
        return add(MapItemSavedData.createFresh(spawn.getX(), spawn.getZ(), (byte) 3, false, false, level.dimension()));
    }

    /** Gives a new map to Pumpkin. */
    public static CraftMapView add(MapItemSavedData map) {
        MapRequest created = NativeBridgeFfi.createMap(MapNbt.newBuilder().setNbt(write(map)).build());
        if (created == null) throw new IllegalStateException("Luxurious could not create a map");
        map.id = new MapId(created.getId());
        MAPS.put(created.getId(), new Shown(map));
        new MapInitializeEvent(map.mapView).callEvent();
        return map.mapView;
    }

    public static MapItemSavedData getData(MapId id) {
        return getMap(id.id()) == null ? null : MAPS.get(id.id()).map;
    }

    public static void renderBiomePreview(MapId id) {
        if (id == null) return;
        NativeBridgeFfi.renderBiomePreview(MapRequest.newBuilder().setId(id.id()).build());
        Shown shown = MAPS.get(id.id());
        MapItemSavedData now = shown == null ? null : read(id.id());
        if (now != null) System.arraycopy(now.colors, 0, shown.map.colors, 0, now.colors.length);
    }

    /** Sends what plugins changed, and what they draw to the players that look at it. */
    static void tick() {
        boolean renderedByPlugin = false;
        for (Map.Entry<Integer, Shown> entry : MAPS.entrySet()) {
            Shown shown = entry.getValue();
            Settings now = Settings.of(shown.map);
            renderedByPlugin |= now.renderedByPlugin();
            if (now.equals(shown.sent)) continue;
            shown.sent = now;
            NativeBridgeFfi.setMapSettings(SetMapSettingsRequest.newBuilder()
                .setId(entry.getKey()).setNbt(write(shown.map)).setRenderedByPlugin(now.renderedByPlugin()).build());
        }
        if (!renderedByPlugin) return;
        var viewers = NativeBridgeFfi.takeMapViewers(patchbukkit.common.EmptyRequest.getDefaultInstance());
        if (viewers == null) return;
        for (MapViewer viewer : viewers.getViewersList()) {
            Shown shown = MAPS.get(viewer.getId());
            if (shown == null || !(Bukkit.getPlayer(UUID.fromString(viewer.getPlayer().getValue())) instanceof CraftPlayer player)) continue;
            try {
                draw(shown.map, player.getHandle());
            } catch (Throwable t) {
                LOGGER.log(Level.WARNING, "[PatchBukkit] Could not draw the map " + viewer.getId(), t);
            }
        }
    }

    private static void draw(MapItemSavedData map, ServerPlayer player) {
        boolean first = !map.carriedByPlayers.containsKey(player);
        if (first) {
            map.carriedByPlayers.keySet().removeIf(other -> ((ServerPlayer) other).hasDisconnected());
            map.carriedBy.removeIf(holder -> ((ServerPlayer) holder.player).hasDisconnected());
        }
        map.getHoldingPlayer(player);
        if (map.mapView.getRenderers().stream().anyMatch(CraftMapRenderer.class::isInstance)
                && net.minecraft.server.MinecraftServer.currentTick % 20 == 0) {
            MapItemSavedData now = read(map.id.id());
            if (now != null) System.arraycopy(now.colors, 0, map.colors, 0, map.colors.length);
        }
        Packet<?> packet = map.getUpdatePacket(map.id, player);
        if (packet != null) player.connection.send(packet);
    }

    private static MapItemSavedData read(int id) {
        MapNbt saved = NativeBridgeFfi.getMap(MapRequest.newBuilder().setId(id).build());
        if (saved == null || saved.getNbt().isEmpty()) return null;
        try (DataInputStream in = new DataInputStream(new ByteArrayInputStream(saved.getNbt().toByteArray()))) {
            return MapItemSavedData.CODEC.parse(NbtOps.INSTANCE, NbtIo.read(in))
                .resultOrPartial(error -> LOGGER.warning("[PatchBukkit] Could not read the map " + id + ": " + error))
                .orElse(null);
        } catch (IOException e) {
            LOGGER.log(Level.WARNING, "[PatchBukkit] Could not read the map " + id, e);
            return null;
        }
    }

    private static ByteString write(MapItemSavedData map) {
        CompoundTag nbt = (CompoundTag) MapItemSavedData.CODEC.encodeStart(NbtOps.INSTANCE, map).getOrThrow();
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (DataOutputStream out = new DataOutputStream(bytes)) {
            NbtIo.write(nbt, out);
        } catch (IOException e) {
            throw new IllegalStateException(e);
        }
        return ByteString.copyFrom(bytes.toByteArray());
    }

    public static final class GetMapAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter() {
            return true;
        }

        @Advice.OnMethodExit
        public static void onExit(@Advice.Argument(0) int id, @Advice.Return(readOnly = false, typing = Assigner.Typing.DYNAMIC) Object result) {
            result = MapBridge.getMap(id);
        }
    }

    public static final class GetDataAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter() {
            return true;
        }

        @Advice.OnMethodExit
        public static void onExit(@Advice.Argument(0) MapId id, @Advice.Return(readOnly = false) MapItemSavedData result) {
            result = MapBridge.getData(id);
        }
    }

    public static final class NewDataAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter() {
            return true;
        }

        @Advice.OnMethodExit
        public static void onExit(
            @Advice.Argument(1) int x, @Advice.Argument(2) int z, @Advice.Argument(3) int scale,
            @Advice.Argument(4) boolean tracking, @Advice.Argument(5) boolean unlimited,
            @Advice.Argument(6) ResourceKey<net.minecraft.world.level.Level> dimension,
            @Advice.Return(readOnly = false) MapId result
        ) {
            result = new MapId(MapBridge.add(MapItemSavedData.createFresh(x, z, (byte) scale, tracking, unlimited, dimension)).getId());
        }
    }

    public static final class PreviewAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter(@Advice.Argument(1) ItemStack map) {
            MapBridge.renderBiomePreview(map.get(DataComponents.MAP_ID));
            return true;
        }
    }

    public static final class CreateMapAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter(@Advice.Argument(0) World world) {
            return world != null;
        }

        @Advice.OnMethodExit
        public static void onExit(@Advice.Argument(0) World world, @Advice.Return(readOnly = false, typing = Assigner.Typing.DYNAMIC) Object result) {
            result = MapBridge.createMap(world);
        }
    }
}
