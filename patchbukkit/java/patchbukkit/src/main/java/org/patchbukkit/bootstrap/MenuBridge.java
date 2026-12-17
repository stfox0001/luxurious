package org.patchbukkit.bootstrap;

import it.unimi.dsi.fastutil.ints.Int2ObjectMaps;
import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.ConcurrentHashMap;
import java.util.logging.Level;
import java.util.logging.Logger;
import net.bytebuddy.asm.Advice;
import net.bytebuddy.matcher.ElementMatchers;
import net.kyori.adventure.text.Component;
import net.kyori.adventure.text.serializer.gson.GsonComponentSerializer;
import net.minecraft.core.BlockPos;
import net.minecraft.network.DisconnectionDetails;
import net.minecraft.network.HashedStack;
import net.minecraft.network.protocol.game.ServerboundContainerClickPacket;
import net.minecraft.network.protocol.game.ServerboundContainerClosePacket;
import net.minecraft.network.protocol.game.ServerboundRenameItemPacket;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.server.network.ServerCommonPacketListenerImpl;
import net.minecraft.server.network.ServerGamePacketListenerImpl;
import net.minecraft.world.CompoundContainer;
import net.minecraft.world.Container;
import net.minecraft.world.entity.player.Inventory;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.inventory.AbstractContainerMenu;
import net.minecraft.world.inventory.AnvilMenu;
import net.minecraft.world.inventory.ContainerInput;
import net.minecraft.world.inventory.PlayerEnderChestContainer;
import net.minecraft.world.inventory.Slot;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.level.block.entity.BaseContainerBlockEntity;
import net.minecraft.world.level.block.entity.BlockEntity;
import org.bukkit.craftbukkit.entity.CraftPlayer;
import org.bukkit.craftbukkit.event.CraftEventFactory;
import org.bukkit.event.inventory.InventoryCloseEvent.Reason;
import org.bukkit.event.player.PlayerQuitEvent;
import org.patchbukkit.bridge.BridgeUtils;
import org.patchbukkit.bridge.NativeFastPathFfi;
import patchbukkit.bridge.NativeBridgeFfi;
import patchbukkit.entity.KickPlayerRequest;
import patchbukkit.events.InventoryClickEvent;
import patchbukkit.itemstack.CloseContainerRequest;
import patchbukkit.itemstack.CloseContainerResponse;
import patchbukkit.itemstack.SetContainerSlotRequest;

/**
 * Menus that plugins open exist only in the headless server, which also sends their packets. So Paper itself handles the
 * clicks in them and closes them. The inventories behind a menu belong to Pumpkin: they are read before Paper moves items
 * and the changed slots are written back afterwards. A player has either such a menu or a container of Pumpkin open.
 */
public final class MenuBridge {

    private static final Logger LOGGER = Logger.getLogger("PatchBukkit");
    private static final ThreadLocal<MenuCall> CURRENT = new ThreadLocal<>();
    private static final Map<UUID, Component> KICK_LEAVE_MESSAGES = new ConcurrentHashMap<>();
    private static final Field DISCONNECTED;

    static {
        try {
            DISCONNECTED = ServerPlayer.class.getDeclaredField("disconnected");
            DISCONNECTED.setAccessible(true);
        } catch (NoSuchFieldException e) {
            throw new ExceptionInInitializerError(e);
        }
    }

    private MenuBridge() {}

    public static void patch() {
        try {
            BridgePatcher.register(AbstractContainerMenu.class, "MenuBridge", builder -> builder
                .visit(Advice.to(OnMenuClickedAdvice.class).on(
                    ElementMatchers.named("clicked").and(ElementMatchers.takesArguments(4))
                ))
            );
            BridgePatcher.register(ServerPlayer.class, "MenuBridge", builder -> builder
                .visit(Advice.to(OnDoCloseContainerAdvice.class).on(
                    ElementMatchers.named("doCloseContainer").and(ElementMatchers.takesNoArguments())
                ))
                .visit(Advice.to(OnCloseContainerAdvice.class).on(
                    ElementMatchers.named("closeContainer").and(ElementMatchers.takesArguments(Reason.class))
                ))
            );
            BridgePatcher.register(CraftEventFactory.class, "MenuBridge", builder -> builder
                .visit(Advice.to(OnOpenMenuAdvice.class).on(
                    ElementMatchers.named("callInventoryOpenEventWithTitle").and(ElementMatchers.takesArguments(3))
                ))
            );
            BridgePatcher.register(Container.class, "MenuBridge", builder -> builder
                .visit(Advice.to(OnStillValidBlockEntityAdvice.class).on(
                    ElementMatchers.named("stillValidBlockEntity").and(ElementMatchers.takesArguments(3))
                ))
            );
            BridgePatcher.register(ServerCommonPacketListenerImpl.class, "MenuBridge", builder -> builder
                .visit(Advice.to(OnDisconnectAdvice.class).on(ElementMatchers.named("disconnect0")))
            );
        } catch (Throwable t) {
            LOGGER.log(Level.WARNING, "[PatchBukkit] Failed to register MenuBridge hooks", t);
        }
    }

    static boolean hasMenu(ServerPlayer player) {
        return player.containerMenu != player.inventoryMenu && !NativeMenus.isBuilding(player);
    }

    public static void click(org.bukkit.entity.Player bukkitPlayer, InventoryClickEvent click) {
        if (!(bukkitPlayer instanceof CraftPlayer player)) return;
        ServerPlayer handle = player.getHandle();
        AbstractContainerMenu menu = handle.containerMenu;
        if (!hasMenu(handle) || menu.containerId != click.getWindowId()) return;
        PlayerBridge.syncGameModeFromPumpkin(player);
        EntityBridge.syncLivingHealthFromPumpkin(player);
        EntityBridge.syncEntityStateFromPumpkin(player);
        pull(player, menu);
        handle.connection.handleContainerClick(new ServerboundContainerClickPacket(
            menu.containerId,
            // Never the current state: the changes that the client expects are not known here, so Paper sends everything.
            -1,
            (short) click.getSlot(),
            (byte) click.getButton(),
            ContainerInput.values()[click.getMode()],
            Int2ObjectMaps.emptyMap(),
            HashedStack.EMPTY
        ));
    }

    /** What Paper does with an open menu in every tick of a player. */
    public static void tick(MinecraftServer server) {
        for (ServerPlayer handle : List.copyOf(server.getPlayerList().getPlayers())) {
            if (!hasMenu(handle)) continue;
            try {
                tick(handle, handle.containerMenu);
            } catch (Throwable t) {
                LOGGER.log(Level.WARNING, "[PatchBukkit] Failed to tick the menu of " + handle.getScoreboardName(), t);
            }
        }
    }

    private static void tick(ServerPlayer player, AbstractContainerMenu menu) {
        EntityBridge.syncEntityStateFromPumpkin(player.getBukkitEntity());
        for (Container container : containers(player, menu)) {
            pullBlockEntity(container);
        }
        if (menu.stillValid(player)) {
            menu.broadcastChanges();
        } else {
            player.closeContainer(Reason.CANT_USE);
        }
    }

    /** Closes the menu that a plugin opened, if there is one, as when the client asks for it. */
    public static boolean close(org.bukkit.entity.Player bukkitPlayer, Reason reason) {
        if (!(bukkitPlayer instanceof CraftPlayer player) || !hasMenu(player.getHandle())) return false;
        ServerPlayer handle = player.getHandle();
        handle.connection.handleContainerClose(new ServerboundContainerClosePacket(handle.containerMenu.containerId), reason);
        return true;
    }

    public static void die(org.bukkit.entity.Player bukkitPlayer) {
        if (!(bukkitPlayer instanceof CraftPlayer player) || !hasMenu(player.getHandle())) return;
        // Paper drops the items of a dead player, at the place where the player is.
        EntityBridge.syncLivingHealthFromPumpkin(player);
        EntityBridge.syncEntityStateFromPumpkin(player);
        player.getHandle().closeContainer(Reason.DEATH);
    }

    public static PlayerQuitEvent quit(org.bukkit.entity.Player bukkitPlayer, Component leaveMessage) {
        ServerPlayer handle = ((CraftPlayer) bukkitPlayer).getHandle();
        if (hasMenu(handle)) {
            try {
                DISCONNECTED.set(handle, true);
                EntityBridge.syncEntityStateFromPumpkin(handle.getBukkitEntity());
                handle.closeContainer(Reason.DISCONNECT);
            } catch (Throwable t) {
                LOGGER.log(Level.WARNING, "[PatchBukkit] Failed to close the menu of " + bukkitPlayer.getName(), t);
            }
        }
        Component kicked = KICK_LEAVE_MESSAGES.remove(handle.getUUID());
        return new PlayerQuitEvent(
            bukkitPlayer,
            kicked != null ? kicked : leaveMessage,
            handle.quitReason != null ? handle.quitReason : PlayerQuitEvent.QuitReason.DISCONNECTED
        );
    }

    public static boolean rename(org.bukkit.entity.Player bukkitPlayer, String name) {
        if (!(bukkitPlayer instanceof CraftPlayer player) || !(player.getHandle().containerMenu instanceof AnvilMenu)) {
            return false;
        }
        player.getHandle().connection.handleRenameItem(new ServerboundRenameItemPacket(name));
        return true;
    }

    /** Pumpkin's close; tests replace it. */
    static java.util.function.Function<CloseContainerRequest, CloseContainerResponse> CLOSE = request ->
        NativeFastPathFfi.isInitialized() ? NativeBridgeFfi.closeContainer(request) : null;

    /** The reasons of the own inventories being closed in Pumpkin now, whose event Pumpkin fires with PLUGIN. */
    private static final Map<UUID, Reason> OWN_CLOSE_REASONS = new ConcurrentHashMap<>();

    /** Closes the container that the player opened in Pumpkin, which also fires the event for it. */
    public static boolean closeInPumpkin(ServerPlayer player, Reason reason) {
        return closeInPumpkin(player, reason, false);
    }

    /**
     * Closes the container that the player opened in Pumpkin, which also fires the event for it. With
     * {@code ownInventory}, as Paper's closeContainer, the player's own inventory (window 0) is closed if no container
     * is open: Pumpkin returns its 2x2 grid and cursor, so Paper's copies of them must never be returned as well.
     */
    public static boolean closeInPumpkin(ServerPlayer player, Reason reason, boolean ownInventory) {
        if (hasMenu(player)) return false;
        UUID id = player.getUUID();
        CloseContainerRequest request = CloseContainerRequest.newBuilder()
            .setUuid(BridgeUtils.convertUuid(id))
            .setReason(reason.name())
            .setOwnInventory(ownInventory)
            .build();
        Reason outer = ownInventory ? OWN_CLOSE_REASONS.put(id, reason) : null;
        CloseContainerResponse res;
        try {
            res = CLOSE.apply(request);
        } finally {
            if (ownInventory) {
                if (outer != null) {
                    OWN_CLOSE_REASONS.put(id, outer);
                } else {
                    OWN_CLOSE_REASONS.remove(id);
                }
            }
            NativeMenus.forgetScreenKey(id);
        }
        if (res == null) return false;
        if (res.getOwnInventoryClosed()) {
            NativeMenus.ownInventoryClosed(player);
        }
        return res.getClosed();
    }

    /** The reason of an InventoryCloseEvent from Pumpkin: its close of an own inventory always says PLUGIN. */
    public static Reason closeReason(org.bukkit.entity.Player player, Reason reason) {
        Reason requested = reason == Reason.PLUGIN ? OWN_CLOSE_REASONS.get(player.getUniqueId()) : null;
        return requested != null ? requested : reason;
    }

    public static boolean kickInPumpkin(ServerCommonPacketListenerImpl listener, DisconnectionDetails details) {
        if (!(listener instanceof ServerGamePacketListenerImpl game) || !NativeFastPathFfi.isInitialized()) return false;
        details.quitMessage().ifPresent(message -> KICK_LEAVE_MESSAGES.put(
            game.player.getUUID(), io.papermc.paper.adventure.PaperAdventure.asAdventure(message)
        ));
        NativeBridgeFfi.kickPlayer(
            KickPlayerRequest.newBuilder()
                .setUuid(BridgeUtils.convertUuid(game.player.getUUID()))
                .setMessage(GsonComponentSerializer.gson().serialize(
                    io.papermc.paper.adventure.PaperAdventure.asAdventure(details.reason())
                ))
                .build()
        );
        return true;
    }

    // ---- Items ----

    /** What was in the inventories of a menu before Paper moved items. */
    public record MenuCall(CraftPlayer player, Map<Container, List<ItemStack>> before, int totalExperience, int level) {}

    /** The inventories of a menu that exist in Pumpkin. Others, such as those that plugins create, live only here. */
    private static Set<Container> containers(Player player, AbstractContainerMenu menu) {
        Set<Container> found = new LinkedHashSet<>();
        found.add(player.getInventory());
        for (Slot slot : menu.slots) {
            addContainer(slot.container, found);
        }
        return found;
    }

    private static void addContainer(Container container, Set<Container> found) {
        if (container instanceof CompoundContainer both) {
            addContainer(both.container1, found);
            addContainer(both.container2, found);
        } else if (container instanceof Inventory
            || container instanceof PlayerEnderChestContainer
            || container instanceof BaseContainerBlockEntity blockEntity && blockEntity.getLevel() != null) {
            found.add(container);
        }
    }

    private static void pull(CraftPlayer player, AbstractContainerMenu menu) {
        for (Container container : containers(player.getHandle(), menu)) {
            if (container instanceof Inventory inventory) {
                InventoryBridge.syncFromPumpkin(inventory.player.getBukkitEntity());
            } else if (container == player.getHandle().getEnderChestInventory()) {
                InventoryBridge.syncEnderChestFromPumpkin(player);
            } else {
                pullBlockEntity(container);
            }
        }
        PlayerBridge.syncExpFromPumpkin(player);
    }

    private static void pullBlockEntity(Container container) {
        if (!(container instanceof BaseContainerBlockEntity blockEntity)
            || !(blockEntity.getLevel().getBlockEntity(blockEntity.getBlockPos()) instanceof Container current)
            || current.getContainerSize() != blockEntity.getContainerSize()) {
            return;
        }
        InventoryBridge.hold(true);
        try {
            for (int i = 0; i < current.getContainerSize(); i++) {
                blockEntity.setItem(i, current.getItem(i));
            }
        } finally {
            InventoryBridge.hold(false);
        }
    }

    public static MenuCall begin(Player player, AbstractContainerMenu menu) {
        if (!(player instanceof ServerPlayer handle) || menu == handle.inventoryMenu
            || CURRENT.get() != null || NativeMenus.isBuilding(handle) || !NativeFastPathFfi.isInitialized()) {
            return null;
        }
        CraftPlayer craftPlayer = handle.getBukkitEntity();
        pull(craftPlayer, menu);
        Map<Container, List<ItemStack>> before = new LinkedHashMap<>();
        for (Container container : containers(handle, menu)) {
            List<ItemStack> items = new ArrayList<>(container.getContainerSize());
            for (int i = 0; i < container.getContainerSize(); i++) {
                items.add(container.getItem(i).copy());
            }
            before.put(container, items);
        }
        MenuCall call = new MenuCall(craftPlayer, before, handle.totalExperience, handle.experienceLevel);
        CURRENT.set(call);
        InventoryBridge.hold(true);
        return call;
    }

    public static void end(MenuCall call) {
        if (call == null) return;
        InventoryBridge.hold(false);
        CURRENT.remove();
        call.before().forEach((container, before) -> {
            for (int i = 0; i < before.size(); i++) {
                ItemStack now = container.getItem(i);
                if (!ItemStack.matches(before.get(i), now)) {
                    push(container, i, now);
                }
            }
        });
        ServerPlayer handle = call.player().getHandle();
        if (handle.experienceLevel != call.level() || handle.totalExperience != call.totalExperience()) {
            PlayerBridge.pushExpToPumpkin(call.player());
        }
    }

    private static void push(Container container, int slot, ItemStack stack) {
        if (container instanceof Inventory inventory) {
            InventoryBridge.pushSlotToPumpkin(inventory, slot, stack);
        } else if (container instanceof PlayerEnderChestContainer enderChest) {
            InventoryBridge.pushEnderChestSlotToPumpkin(enderChest, slot, stack);
        } else if (container instanceof BlockEntity blockEntity) {
            BlockPos pos = blockEntity.getBlockPos();
            NativeBridgeFfi.setContainerSlot(
                SetContainerSlotRequest.newBuilder()
                    .setWorldUuid(BridgeUtils.convertUuid(blockEntity.getLevel().getWorld().getUID()))
                    .setX(pos.getX())
                    .setY(pos.getY())
                    .setZ(pos.getZ())
                    .setSlot(slot)
                    .setItem(InventoryBridge.nmsToProto(stack))
                    .build()
            );
        }
    }

    // ---- Advice classes ----

    public static final class OnMenuClickedAdvice {
        @Advice.OnMethodEnter
        public static MenuCall onEnter(@Advice.This AbstractContainerMenu menu, @Advice.Argument(3) Player player) {
            return MenuBridge.begin(player, menu);
        }

        @Advice.OnMethodExit(onThrowable = Throwable.class)
        public static void onExit(@Advice.Enter MenuCall call) {
            MenuBridge.end(call);
        }
    }

    public static final class OnDoCloseContainerAdvice {
        @Advice.OnMethodEnter
        public static MenuCall onEnter(@Advice.This ServerPlayer player) {
            return MenuBridge.begin(player, player.containerMenu);
        }

        @Advice.OnMethodExit(onThrowable = Throwable.class)
        public static void onExit(@Advice.Enter MenuCall call) {
            MenuBridge.end(call);
        }
    }

    public static final class OnCloseContainerAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter(@Advice.This ServerPlayer player, @Advice.Argument(0) Reason reason) {
            return MenuBridge.closeInPumpkin(player, reason, true);
        }
    }

    public static final class OnOpenMenuAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.Argument(0) ServerPlayer player) {
            // Paper closes the old menu only for a player who is awake.
            PlayerBridge.syncPoseFromPumpkin(player.getBukkitEntity());
            MenuBridge.closeInPumpkin(player, Reason.OPEN_NEW);
        }
    }

    /** The headless server makes a new block entity for every lookup, so the one of the menu is never the current one. */
    public static final class OnStillValidBlockEntityAdvice {
        @Advice.OnMethodExit
        public static void onExit(
            @Advice.Argument(0) BlockEntity blockEntity,
            @Advice.Argument(1) Player player,
            @Advice.Argument(2) float distanceBuffer,
            @Advice.Return(readOnly = false) boolean valid
        ) {
            valid = blockEntity.getLevel() != null
                && blockEntity.getType().isValid(blockEntity.getLevel().getBlockState(blockEntity.getBlockPos()))
                && player.isWithinBlockInteractionRange(blockEntity.getBlockPos(), distanceBuffer);
        }
    }

    public static final class OnDisconnectAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter(
            @Advice.This ServerCommonPacketListenerImpl listener,
            @Advice.Argument(0) DisconnectionDetails details
        ) {
            return MenuBridge.kickInPumpkin(listener, details);
        }
    }
}
