package org.patchbukkit.bootstrap;

import it.unimi.dsi.fastutil.ints.Int2ObjectMaps;
import java.util.IdentityHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.ConcurrentHashMap;
import java.util.logging.Level;
import java.util.logging.Logger;
import net.bytebuddy.asm.Advice;
import net.bytebuddy.matcher.ElementMatchers;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.MinecraftServer;
import net.minecraft.network.HashedStack;
import net.minecraft.network.chat.Component;
import net.minecraft.network.protocol.Packet;
import net.minecraft.network.protocol.game.ClientboundContainerSetSlotPacket;
import net.minecraft.network.protocol.game.ServerboundContainerClickPacket;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.server.network.ServerCommonPacketListenerImpl;
import net.minecraft.world.CompoundContainer;
import net.minecraft.world.Container;
import net.minecraft.world.MenuProvider;
import net.minecraft.world.SimpleContainer;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.animal.equine.AbstractHorse;
import net.minecraft.world.entity.animal.nautilus.AbstractNautilus;
import net.minecraft.world.entity.player.Inventory;
import net.minecraft.world.inventory.AbstractContainerMenu;
import net.minecraft.world.inventory.AbstractCraftingMenu;
import net.minecraft.world.inventory.AnvilMenu;
import net.minecraft.world.inventory.CartographyTableMenu;
import net.minecraft.world.inventory.ChestMenu;
import net.minecraft.world.inventory.ContainerInput;
import net.minecraft.world.inventory.EnchantmentMenu;
import net.minecraft.world.inventory.GrindstoneMenu;
import net.minecraft.world.inventory.HorseInventoryMenu;
import net.minecraft.world.inventory.LoomMenu;
import net.minecraft.world.inventory.MenuType;
import net.minecraft.world.inventory.MerchantMenu;
import net.minecraft.world.inventory.NautilusInventoryMenu;
import net.minecraft.world.inventory.PlayerEnderChestContainer;
import net.minecraft.world.inventory.Slot;
import net.minecraft.world.inventory.SmithingMenu;
import net.minecraft.world.inventory.StonecutterMenu;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.crafting.RecipeType;
import net.minecraft.world.item.trading.Merchant;
import net.minecraft.world.level.block.ChestBlock;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.entity.ContainerOpenersCounter;
import net.minecraft.world.level.block.entity.EnderChestBlockEntity;
import net.minecraft.world.level.block.entity.LecternBlockEntity;
import net.minecraft.world.level.block.entity.ShulkerBoxBlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.ChestType;
import org.bukkit.craftbukkit.entity.CraftEntity;
import org.bukkit.craftbukkit.entity.CraftHumanEntity;
import org.bukkit.craftbukkit.entity.CraftPlayer;
import org.bukkit.craftbukkit.inventory.CraftInventory;
import org.bukkit.craftbukkit.inventory.CraftInventoryView;
import org.bukkit.craftbukkit.inventory.CraftItemStack;
import org.bukkit.event.Event;
import org.bukkit.entity.HumanEntity;
import org.bukkit.event.inventory.InventoryDragEvent;
import org.bukkit.event.inventory.InventoryEvent;
import org.bukkit.event.inventory.InventoryInteractEvent;
import org.bukkit.event.inventory.InventoryOpenEvent;
import org.bukkit.event.inventory.PrepareInventoryResultEvent;
import org.bukkit.event.inventory.PrepareItemCraftEvent;
import org.bukkit.inventory.InventoryView;
import org.patchbukkit.bridge.BridgeUtils;
import org.patchbukkit.bridge.NativeFastPathFfi;
import org.patchbukkit.events.PlayEvents;
import patchbukkit.bridge.NativeBridgeFfi;
import patchbukkit.events.InventoryClickEvent;
import patchbukkit.itemstack.OpenScreen;
import patchbukkit.itemstack.SetOpenScreenRequest;

/**
 * The screens that players opened in Pumpkin, as plugins know them: for each there is the menu that Paper would have
 * opened, filled with what is in Pumpkin's slots. Pumpkin moves the items. What plugins change here is sent to it after
 * every event and every tick.
 */
public final class NativeMenus {

    private static final Logger LOGGER = Logger.getLogger("PatchBukkit");
    private static final Map<UUID, Mirror> MIRRORS = new ConcurrentHashMap<>();
    /** Those that plugins may have changed since the last event. */
    private static final Set<Mirror> SEEN = ConcurrentHashMap.newKeySet();
    private static final ThreadLocal<Work> WORK = new ThreadLocal<>();
    /**
     * The player whose InventoryOpenEvent this thread fires. Paper makes the new menu the open one only after the
     * event, so until then getOpenInventory() is the player's own (CRAFTING) view, also for a close inside the event.
     */
    private static final ThreadLocal<ServerPlayer> OPENING = new ThreadLocal<>();
    /** The menus made here for Pumpkin's screens; Paper must not send packets for them. */
    private static final Map<AbstractContainerMenu, Boolean> CREATED =
        new com.google.common.collect.MapMaker().weakKeys().makeMap();

    private static final class Mirror {
        final ServerPlayer player;
        final AbstractContainerMenu menu;
        final OpenScreen opened;
        /** What Pumpkin has in the slots that are tracked here. {@code null} for those of {@link LiveStacks}. */
        final ItemStack[] synced;
        final patchbukkit.itemstack.ItemStack[] received;
        ItemStack syncedCursor = ItemStack.EMPTY;
        int syncedCost;
        /**
         * A plugin set the anvil cost: it goes to Pumpkin even when Pumpkin has the same cost, because only a cost a
         * plugin set makes 0 free there (Paper's AnvilMenu.mayPickup allows cost > -1, vanilla cost > 0).
         */
        boolean pluginCost;
        /**
         * The block inventories of the top slots ({@link LiveStacks}). What plugins write through a view lands in
         * them with no advice seeing it.
         */
        final Container[] blocks;
        /** While plugins see an InventoryDragEvent, the cursor is Paper's remaining stack and is not synced. */
        boolean inDrag;
        org.bukkit.inventory.ItemStack dragCursor;
        /** Paper's own copies of the dragged stacks (its draggedSlots), taken before plugins see the event. */
        Map<Integer, org.bukkit.inventory.ItemStack> dragItems;

        Mirror(ServerPlayer player, AbstractContainerMenu menu, OpenScreen opened) {
            this.player = player;
            this.menu = menu;
            this.opened = opened;
            this.synced = new ItemStack[menu.slots.size()];
            this.received = new patchbukkit.itemstack.ItemStack[synced.length];
            Set<Container> blocks = java.util.Collections.newSetFromMap(new IdentityHashMap<>());
            for (int i = 0; i < synced.length; i++) {
                Container container = menu.getSlot(i).container;
                if (tracksItself(container)) {
                    synced[i] = ItemStack.EMPTY;
                } else if (!(container instanceof Inventory || container instanceof PlayerEnderChestContainer)) {
                    blocks.add(container);
                }
            }
            this.blocks = blocks.toArray(new Container[0]);
        }

        boolean shows(OpenScreen screen) {
            return opened.getWindowId() == screen.getWindowId()
                && opened.getWindowType() == screen.getWindowType()
                && opened.getEntityId() == screen.getEntityId()
                && opened.getBlockPos().equals(screen.getBlockPos());
        }
    }

    /** What this thread does with a menu. */
    private static final class Work {
        final Mirror mirror;
        /** Stops at the first event and takes it. */
        final boolean takesEvent;
        Event event;
        ItemStack result;
        int cost;

        Work(Mirror mirror, boolean takesEvent) {
            this.mirror = mirror;
            this.takesEvent = takesEvent;
        }
    }

    /** An error, because menus catch exceptions. */
    private static final class EventTaken extends Error {
        static final EventTaken INSTANCE = new EventTaken();

        private EventTaken() {
            super(null, null, false, false);
        }
    }

    private NativeMenus() {}

    static void patch() {
        BridgePatcher.register(CraftHumanEntity.class, "NativeMenus", builder -> builder
            .visit(Advice.to(OnGetOpenInventoryAdvice.class).on(
                ElementMatchers.named("getOpenInventory").and(ElementMatchers.takesNoArguments())
            ))
            .visit(Advice.to(OnCursorAdvice.class).on(
                ElementMatchers.<net.bytebuddy.description.method.MethodDescription>named("getItemOnCursor")
                    .or(ElementMatchers.named("setItemOnCursor"))
            ))
        );
        BridgePatcher.register(CraftInventoryView.class, "NativeMenus", builder -> builder
            .visit(Advice.to(OnTitleChangeAdvice.class).on(
                ElementMatchers.named("sendInventoryTitleChange").and(ElementMatchers.isStatic())
            ))
        );
        BridgePatcher.register(CraftInventory.class, "NativeMenus", builder -> builder
            .visit(Advice.to(OnGetViewersAdvice.class).on(
                ElementMatchers.named("getViewers").and(ElementMatchers.takesNoArguments())
            ))
            .visit(Advice.to(OnCloseViewersAdvice.class).on(
                ElementMatchers.named("close").and(ElementMatchers.takesNoArguments())
            ))
        );
        BridgePatcher.register(ServerCommonPacketListenerImpl.class, "NativeMenus", builder -> builder
            .visit(Advice.to(OnSendAdvice.class).on(
                ElementMatchers.named("send").and(ElementMatchers.takesArguments(2))
            ))
        );
        BridgePatcher.register(ContainerOpenersCounter.class, "NativeMenus", builder -> builder
            .visit(Advice.to(OnStartOpenAdvice.class).on(ElementMatchers.named("incrementOpeners")))
        );
        BridgePatcher.register(ShulkerBoxBlockEntity.class, "NativeMenus", builder -> builder
            .visit(Advice.to(OnStartOpenAdvice.class).on(ElementMatchers.named("startOpen")))
        );
    }

    static boolean isBuilding(ServerPlayer player) {
        Work work = WORK.get();
        return work != null && work.mirror.player == player;
    }

    // ---- The view ----

    public static InventoryView view(CraftHumanEntity human) {
        Mirror mirror = human.getHandle() instanceof ServerPlayer player ? pull(player) : null;
        return mirror == null ? null : mirror.menu.getBukkitView();
    }

    /** What getOpenInventory() returns instead of Paper's menu, or {@code null} for Paper's. */
    public static InventoryView openView(CraftHumanEntity human) {
        ServerPlayer opening = OPENING.get();
        if (opening != null && opening == human.getHandle()) {
            return null;
        }
        return view(human);
    }

    /** From now until {@link #endEvent} the InventoryOpenEvent of {@code player} is being fired on this thread. */
    public static void beginOpening(org.bukkit.entity.Player player) {
        if (player instanceof CraftPlayer craftPlayer) {
            OPENING.set(craftPlayer.getHandle());
        }
    }

    /** Ends what {@code event} (the one an event firing created, may be null) started here, even if a listener threw. */
    public static void endEvent(Event event) {
        // The window may be another one now (an opened or closed window, or a plugin's close in the event).
        if (event instanceof InventoryEvent inventory && inventory.getView().getPlayer() instanceof CraftPlayer viewer) {
            forgetScreenKey(viewer.getUniqueId());
        }
        if (event instanceof InventoryOpenEvent open) {
            ServerPlayer opening = OPENING.get();
            if (opening != null && open.getPlayer() instanceof CraftPlayer player && player.getHandle() == opening) {
                OPENING.remove();
            }
        } else if (event instanceof InventoryDragEvent drag
            && drag.getWhoClicked() instanceof CraftPlayer player
            && MIRRORS.get(player.getUniqueId()) instanceof Mirror mirror) {
            endDrag(mirror);
        }
    }

    /** Pumpkin's screen of a player; tests replace it. */
    static java.util.function.Function<UUID, OpenScreen> SCREEN_READ = uuid ->
        NativeFastPathFfi.isInitialized() ? NativeBridgeFfi.getOpenScreen(BridgeUtils.convertUuid(uuid)) : null;

    private static Mirror pull(ServerPlayer player) {
        Work work = WORK.get();
        if (work != null && work.mirror.player == player) {
            return work.mirror;
        }
        Mirror mirror = MIRRORS.get(player.getUUID());
        boolean own = mirror != null && mirror.player == player;
        // Pumpkin has not dragged yet: what it has is not what Paper shows during the event.
        if (own && mirror.inDrag) {
            return mirror;
        }
        if (MenuBridge.hasMenu(player) || InventoryBridge.SYNCING.get()) {
            return null;
        }
        if (own) {
            flush(mirror);
        }
        return read(player);
    }

    /** Shows what Pumpkin has now. */
    private static Mirror read(ServerPlayer player) {
        OpenScreen screen = SCREEN_READ.apply(player.getUUID());
        if (screen == null) return null;
        SCREEN_KEYS.put(player.getUUID(), keyOf(screen));
        Mirror mirror = MIRRORS.get(player.getUUID());
        if (mirror == null || mirror.player != player || !mirror.shows(screen)) {
            AbstractContainerMenu menu;
            try {
                menu = create(player, screen);
            } catch (Throwable t) {
                LOGGER.log(Level.WARNING, "[PatchBukkit] Failed to show the open screen of " + player.getScoreboardName(), t);
                return null;
            }
            if (menu == null) return null;
            mirror = new Mirror(player, menu, screen);
            MIRRORS.put(player.getUUID(), mirror);
        }
        InventoryBridge.hold(true);
        try {
            synchronized (mirror) {
                show(mirror, screen);
            }
        } finally {
            InventoryBridge.hold(false);
        }
        SEEN.add(mirror);
        return mirror;
    }

    private static AbstractContainerMenu create(ServerPlayer player, OpenScreen screen) {
        int id = screen.getWindowId();
        if (id == 0) return player.inventoryMenu;
        Inventory inventory = player.getInventory();
        ServerLevel level = player.level();
        AbstractContainerMenu menu = null;
        Component title = Component.empty();
        WORK.set(new Work(new Mirror(player, player.inventoryMenu, screen), false));
        try {
            MenuProvider provider = null;
            if (screen.hasEntityId()) {
                Entity entity = PlayEvents.entity(screen.getEntityId()) instanceof CraftEntity found ? found.getHandle() : null;
                if (entity != null) {
                    title = entity.getDisplayName();
                }
                switch (entity) {
                    case AbstractHorse horse ->
                        menu = new HorseInventoryMenu(id, inventory, horse.inventory, horse, horse.getInventoryColumns());
                    case AbstractNautilus nautilus -> menu = new NautilusInventoryMenu(
                        id, inventory, nautilus.inventory, nautilus, nautilus.getInventoryColumns());
                    case Merchant merchant -> menu = new MerchantMenu(id, inventory, merchant);
                    case MenuProvider found -> provider = found;
                    case null, default -> {}
                }
            } else if (screen.hasBlockPos()) {
                var at = screen.getBlockPos();
                BlockPos pos = new BlockPos(at.getX(), at.getY(), at.getZ());
                BlockState state = level.getBlockState(pos);
                if (level.getBlockEntity(pos) instanceof EnderChestBlockEntity chest) {
                    PlayerEnderChestContainer items = player.getEnderChestInventory();
                    items.setActiveChest(chest);
                    menu = ChestMenu.threeRows(id, inventory, items);
                    title = Component.translatable("container.enderchest");
                } else {
                    provider = state.getMenuProvider(level, pos);
                }
            }
            if (provider != null) {
                menu = provider.createMenu(id, inventory, player);
                title = provider.getDisplayName();
            }
            if (screen.hasWindowType()) {
                MenuType<?> type = BuiltInRegistries.MENU.byId(screen.getWindowType());
                if (type != null && (menu == null || menu.slots.size() != screen.getSlotsCount())) {
                    menu = type.create(id, inventory);
                }
            }
        } finally {
            WORK.remove();
        }
        if (menu != null) {
            menu.setTitle(title);
            menu.checkReachable = false;
            CREATED.put(menu, Boolean.TRUE);
            listOpener(player, menu);
        }
        return menu;
    }

    /**
     * Paper (AbstractContainerMenu.transferTo, before InventoryOpenEvent) adds the opener to the viewers of the top
     * inventory. That is done here for the inventories that this menu made itself (crafting, anvil, merchant...);
     * the viewers of blocks and entities come from Pumpkin's screens ({@link #viewersOf}).
     */
    private static void listOpener(ServerPlayer player, AbstractContainerMenu menu) {
        try {
            if (menu.getBukkitView().getTopInventory() instanceof CraftInventory top && isTransient(top.getInventory())) {
                top.getInventory().onOpen(player.getBukkitEntity());
            }
        } catch (Throwable t) {
            LOGGER.log(Level.FINE, "[PatchBukkit] No viewer for the menu of " + player.getScoreboardName(), t);
        }
    }

    private static boolean isTransient(Container container) {
        return !(container instanceof Inventory
            || container instanceof PlayerEnderChestContainer
            || container instanceof CompoundContainer)
            && LiveStacks.blockEntityOf(container) == null
            && entityIdOf(container) == NO_ENTITY;
    }

    private static boolean tracksItself(Container container) {
        return !(container instanceof Inventory
            || container instanceof CompoundContainer
            || container instanceof PlayerEnderChestContainer
            || container instanceof LecternBlockEntity.LecternInventory
            || container instanceof BlockEntity);
    }

    private static void show(Mirror mirror, OpenScreen screen) {
        List<Slot> slots = mirror.menu.slots;
        Map<Container, patchbukkit.itemstack.ItemStack[]> blocks = new IdentityHashMap<>(2);
        for (int i = 0; i < Math.min(slots.size(), screen.getSlotsCount()); i++) {
            Container container = slots.get(i).container;
            int index = slots.get(i).getContainerSlot();
            patchbukkit.itemstack.ItemStack item = screen.getSlots(i);
            if (mirror.synced[i] != null) {
                ItemStack shown = container.getItem(index);
                if (!item.equals(mirror.received[i]) || !ItemStack.matches(shown, mirror.synced[i])) {
                    ItemStack now = InventoryBridge.protoToNms(item);
                    if (!ItemStack.matches(shown, now)) {
                        set(container, index, now);
                    }
                    mirror.synced[i] = now.copy();
                    mirror.received[i] = item;
                }
            } else if (!(container instanceof Inventory)) {
                if (container instanceof CompoundContainer both) {
                    int first = both.container1.getContainerSize();
                    container = index < first ? both.container1 : both.container2;
                    index = index < first ? index : index - first;
                }
                int size = container.getContainerSize();
                blocks.computeIfAbsent(container, c -> new patchbukkit.itemstack.ItemStack[size])[index] = item;
            }
        }
        blocks.forEach((container, items) -> {
            List<patchbukkit.itemstack.ItemStack> list = java.util.Arrays.asList(items);
            if (!list.contains(null)) {
                LiveStacks.receive(container, items.length, list);
            }
        });
        ItemStack cursor = InventoryBridge.protoToNms(screen.getCursor());
        if (!ItemStack.matches(cursor, mirror.player.inventoryMenu.getCarried())) {
            mirror.player.inventoryMenu.setCarried(cursor);
        }
        mirror.menu.setCarried(mirror.player.inventoryMenu.getCarried());
        mirror.syncedCursor = cursor.copy();
        if (mirror.menu instanceof AnvilMenu anvil && screen.getPropertiesCount() == 1) {
            mirror.syncedCost = screen.getProperties(0);
            anvil.cost.set(mirror.syncedCost);
            anvil.itemName = screen.hasItemName() ? screen.getItemName() : null;
        } else if (mirror.menu instanceof EnchantmentMenu table && screen.getPropertiesCount() == 10) {
            for (int i = 0; i < 3; i++) {
                table.costs[i] = screen.getProperties(i);
                table.enchantClue[i] = screen.getProperties(4 + i);
                table.levelClue[i] = screen.getProperties(7 + i);
            }
        }
    }

    /** Does not tell the menu, which would look for a new result. */
    private static void set(Container container, int slot, ItemStack stack) {
        try {
            container.getContents().set(slot, stack);
        } catch (UnsupportedOperationException | IndexOutOfBoundsException e) {
            container.setItem(slot, stack);
        }
    }

    // ---- Changes by plugins ----

    /** Sends what the last event changed. */
    public static void flush() {
        if (SEEN.isEmpty() || WORK.get() != null) return;
        for (Mirror mirror : SEEN) {
            SEEN.remove(mirror);
            flush(mirror);
        }
    }

    /** Sends what a command changed, as after an event (under the lock that events and ticks flush under). */
    public static void flushAfterCommand() {
        if (SEEN.isEmpty() || WORK.get() != null) return;
        synchronized (SchedulerBridge.class) {
            flush();
        }
    }

    /** Sends what plugins changed in the screen of {@code player}. */
    public static void flush(ServerPlayer player) {
        if (WORK.get() != null) return;
        Mirror mirror = MIRRORS.get(player.getUUID());
        if (mirror != null && mirror.player == player) {
            flush(mirror);
        }
    }

    /** Plugins may keep an inventory for longer. */
    static void tick() {
        for (Mirror mirror : MIRRORS.values()) {
            if (mirror.player.level().getServer().getPlayerList().getPlayer(mirror.player.getUUID()) != mirror.player) {
                MIRRORS.remove(mirror.player.getUUID(), mirror);
                SEEN.remove(mirror);
                SCREEN_KEYS.remove(mirror.player.getUUID());
            } else {
                flush(mirror);
            }
        }
    }

    private static void flush(Mirror mirror) {
        if (MenuBridge.hasMenu(mirror.player)) return;
        synchronized (mirror) {
            // A crafting result goes last: Pumpkin keeps a plugin's result only for the grid it
            // has when the result arrives, and each grid slot sent after it would drop it again.
            int last = mirror.menu instanceof AbstractCraftingMenu ? 0 : -1;
            for (int i = 0; i < mirror.synced.length; i++) {
                if (i != last) flushSlot(mirror, i);
            }
            if (last >= 0) flushSlot(mirror, last);
            // Writes through the view (setCurrentItem, view.setItem) went into these with Slot.set; the advice on
            // CraftInventoryView.setItem has sent them already, this catches what came another way.
            for (Container block : mirror.blocks) {
                LiveStacks.pushReplaced(block);
            }
            ItemStack cursor = mirror.player.inventoryMenu.getCarried();
            if (!mirror.inDrag && !ItemStack.matches(cursor, mirror.syncedCursor)) {
                mirror.syncedCursor = cursor.copy();
                send(mirror, request -> {}, -1, cursor);
            }
            if (mirror.menu instanceof AnvilMenu anvil && (anvil.cost.get() != mirror.syncedCost || mirror.pluginCost)) {
                mirror.pluginCost = false;
                mirror.syncedCost = anvil.cost.get();
                send(mirror, request -> request.setAnvilCost(mirror.syncedCost), -1, ItemStack.EMPTY);
            }
        }
    }

    private static void flushSlot(Mirror mirror, int i) {
        if (mirror.synced[i] == null) return;
        ItemStack now = mirror.menu.getSlot(i).getItem();
        if (!ItemStack.matches(now, mirror.synced[i])) {
            mirror.synced[i] = now.copy();
            mirror.received[i] = null;
            send(mirror, request -> {}, i, now);
        }
    }

    private static void send(
        Mirror mirror,
        java.util.function.Consumer<SetOpenScreenRequest.Builder> more,
        int slot,
        ItemStack stack
    ) {
        SetOpenScreenRequest.Builder request = screenRequest(mirror.player.getUUID(), mirror.opened.getWindowId(), slot, stack);
        more.accept(request);
        SCREEN_PUSH.accept(request.build());
    }

    /** Where {@link #setScreenSlot} sends; tests replace it. */
    static java.util.function.Consumer<SetOpenScreenRequest> SCREEN_PUSH = NativeBridgeFfi::setOpenScreen;

    /** Puts {@code stack} into a slot ({@code slot >= 0}) or on the cursor of the Pumpkin screen with this id. */
    public static void setScreenSlot(java.util.UUID player, int windowId, int slot, ItemStack stack) {
        SCREEN_PUSH.accept(screenRequest(player, windowId, slot, stack).build());
    }

    private static SetOpenScreenRequest.Builder screenRequest(java.util.UUID player, int windowId, int slot, ItemStack stack) {
        SetOpenScreenRequest.Builder request = SetOpenScreenRequest.newBuilder()
            .setUuid(BridgeUtils.convertUuid(player))
            .setWindowId(windowId)
            .setItem(InventoryBridge.nmsToProto(stack));
        if (slot >= 0) {
            request.setSlot(slot);
        }
        return request;
    }

    /** Whether Paper shows a plugin's own menu to the player, rather than one of Pumpkin. */
    public static boolean hasPluginMenu(ServerPlayer player) {
        return MenuBridge.hasMenu(player);
    }

    // ---- Clicks ----

    /**
     * Lets Paper make its event for a click, which Pumpkin then does if no plugin cancels it.
     * If the screen cannot be shown in Paper, plugins still get the event of {@code withoutMirror}.
     */
    /**
     * Empties the copies of Pumpkin's 2x2 grid and cursor in the player's Paper inventory menu.
     * Clicks copy them there and nothing takes them out again; Pumpkin returns its own grid and
     * cursor, so when Paper removes the player (world change, quit, stop: Player.remove ->
     * InventoryMenu.removed) the copies must not be placed in the inventory or dropped as well.
     */
    public static void forgetCopiedStacks(ServerPlayer player) {
        if (player == null) return;
        // Its mirror would send the emptied copies to Pumpkin as plugin changes (flush): the
        // next click makes a new one.
        Mirror mirror = MIRRORS.remove(player.getUUID());
        if (mirror != null) {
            SEEN.remove(mirror);
        }
        InventoryBridge.hold(true);
        try {
            player.inventoryMenu.setCarried(ItemStack.EMPTY);
            player.inventoryMenu.resultSlots.clearContent();
            player.inventoryMenu.craftSlots.clearContent();
        } catch (Throwable t) {
            LOGGER.log(Level.WARNING, "[PatchBukkit] Failed to clear the menu copies of " + player.getScoreboardName(), t);
        } finally {
            InventoryBridge.hold(false);
        }
    }

    /**
     * Pumpkin closed the player's own inventory and returned its grid and cursor itself. Paper's copies go. During the
     * InventoryOpenEvent of another window (a close inside it) that window's mirror stays: only its cursor is empty now.
     */
    static void ownInventoryClosed(ServerPlayer player) {
        Mirror mirror = MIRRORS.get(player.getUUID());
        if (mirror == null || mirror.player != player || mirror.menu == player.inventoryMenu) {
            forgetCopiedStacks(player);
            return;
        }
        InventoryBridge.hold(true);
        try {
            synchronized (mirror) {
                player.inventoryMenu.setCarried(ItemStack.EMPTY);
                player.inventoryMenu.resultSlots.clearContent();
                player.inventoryMenu.craftSlots.clearContent();
                mirror.menu.setCarried(ItemStack.EMPTY);
                mirror.syncedCursor = ItemStack.EMPTY;
            }
        } finally {
            InventoryBridge.hold(false);
        }
    }

    public static Event click(
        org.bukkit.entity.Player bukkitPlayer,
        InventoryClickEvent click,
        java.util.function.Supplier<Event> withoutMirror
    ) {
        if (!(bukkitPlayer instanceof CraftPlayer craftPlayer)) return withoutMirror.get();
        ServerPlayer player = craftPlayer.getHandle();
        PlayerBridge.syncGameModeFromPumpkin(craftPlayer);
        EntityBridge.syncLivingHealthFromPumpkin(craftPlayer);
        InventoryBridge.syncFromPumpkin(craftPlayer);
        if (MIRRORS.get(player.getUUID()) instanceof Mirror dragging && dragging.inDrag) {
            endDrag(dragging);
        }
        Mirror mirror = pull(player);
        if (mirror == null) return withoutMirror.get();
        // A click on a window that is closed already: vanilla ignores it, without an event.
        if (mirror.opened.getWindowId() != click.getWindowId()) return null;
        AbstractContainerMenu menu = mirror.menu;
        if (click.getSlot() == 0 && menu instanceof AbstractCraftingMenu crafting) {
            ServerLevel level = player.level();
            crafting.craftSlots.setCurrentRecipe(level.getServer().getRecipeManager().getRecipeFor(
                RecipeType.CRAFTING, crafting.craftSlots.asCraftInput(), level, crafting.craftSlots.getCurrentRecipe()
            ).orElse(null));
        }
        ContainerInput input = ContainerInput.values()[click.getMode()];
        ItemStack carried = menu.getCarried();
        Work work = new Work(mirror, true);
        WORK.set(work);
        InventoryBridge.hold(true);
        player.containerMenu = menu;
        try {
            player.connection.handleContainerClick(new ServerboundContainerClickPacket(
                menu.containerId,
                menu.getStateId(),
                (short) click.getSlot(),
                (byte) click.getButton(),
                input,
                Int2ObjectMaps.emptyMap(),
                HashedStack.EMPTY
            ));
        } catch (EventTaken taken) {
            menu.resumeRemoteUpdates();
        } finally {
            player.containerMenu = player.inventoryMenu;
            InventoryBridge.hold(false);
            WORK.remove();
            menu.setCarried(carried);
            player.inventoryMenu.setCarried(carried);
        }
        mirror.dragCursor = null;
        mirror.dragItems = null;
        if (work.event instanceof InventoryDragEvent drag) {
            menu.resetQuickCraft();
            rememberDrag(mirror, drag);
            beginDrag(mirror, drag);
        } else if (work.event == null && input == ContainerInput.QUICK_CRAFT
            && AbstractContainerMenu.getQuickcraftHeader(click.getButton()) == 2) {
            // Dragging over one slot is a click without an event, which the menu has done now.
            read(player);
            InventoryBridge.syncFromPumpkin(craftPlayer);
        }
        return work.event;
    }

    /** What the drag is before plugins see it, for {@link #finishDrag}. */
    private static void rememberDrag(Mirror mirror, InventoryDragEvent drag) {
        mirror.dragCursor = drag.getCursor() == null ? null : drag.getCursor().clone();
        Map<Integer, org.bukkit.inventory.ItemStack> items = new java.util.HashMap<>();
        drag.getNewItems().forEach((raw, item) -> items.put(raw, item.clone()));
        mirror.dragItems = items;
    }

    /**
     * Paper (AbstractContainerMenu, QUICK_CRAFT) puts the remaining stack on the cursor before the event and sets the
     * cursor to event.getCursor() (or back, on DENY) after it, so listeners read the remaining stack and what they put
     * on the cursor themselves is dropped.
     */
    private static void beginDrag(Mirror mirror, InventoryDragEvent drag) {
        ItemStack remaining = CraftItemStack.asNMSCopy(drag.getCursor());
        mirror.inDrag = true;
        mirror.player.inventoryMenu.setCarried(remaining);
        mirror.menu.setCarried(remaining);
    }

    /** Back to Pumpkin's cursor, which it drags from. */
    private static void endDrag(Mirror mirror) {
        if (!mirror.inDrag) return;
        mirror.inDrag = false;
        ItemStack cursor = mirror.syncedCursor.copy();
        mirror.player.inventoryMenu.setCarried(cursor);
        mirror.menu.setCarried(cursor);
    }

    /** Tests: shows {@code menu} as the player's Pumpkin screen {@code screen}. */
    static void mirrorForTest(ServerPlayer player, AbstractContainerMenu menu, OpenScreen screen) {
        Mirror mirror = new Mirror(player, menu, screen);
        MIRRORS.put(player.getUUID(), mirror);
        SEEN.add(mirror);
        CREATED.put(menu, Boolean.TRUE);
    }

    /** Tests: the menu that shows Pumpkin's screen {@code screen} of the player. */
    static AbstractContainerMenu createForTest(ServerPlayer player, OpenScreen screen) {
        return create(player, screen);
    }

    /** Tests: shows {@code menu} as the player's Pumpkin screen and remembers {@code drag} as {@link #click} does. */
    static void mirrorDragForTest(ServerPlayer player, AbstractContainerMenu menu, InventoryDragEvent drag) {
        Mirror mirror = new Mirror(player, menu, OpenScreen.getDefaultInstance());
        MIRRORS.put(player.getUUID(), mirror);
        rememberDrag(mirror, drag);
    }

    /** Tests: {@code drag} came from {@link #click}, for the mirror of {@link #mirrorForTest}. */
    static void beginDragForTest(ServerPlayer player, InventoryDragEvent drag) {
        Mirror mirror = MIRRORS.get(player.getUUID());
        rememberDrag(mirror, drag);
        beginDrag(mirror, drag);
    }

    /** Pumpkin leaves what it did not put down on the cursor. If a plugin wants something else there, it is done here. */
    public static void finishDrag(Event event) {
        if (!(event instanceof InventoryDragEvent drag)
            || !(drag.getWhoClicked() instanceof CraftPlayer player)
            || !(MIRRORS.get(player.getUniqueId()) instanceof Mirror mirror)) {
            return;
        }
        // First, whatever happens below: a cursor that a listener set with setItemOnCursor does not count.
        endDrag(mirror);
        org.bukkit.inventory.ItemStack dragCursor = mirror.dragCursor;
        Map<Integer, org.bukkit.inventory.ItemStack> dragItems = mirror.dragItems;
        mirror.dragCursor = null;
        mirror.dragItems = null;
        if (dragItems == null || drag.getResult() == Event.Result.DENY
            || mirror.menu.getBukkitView() != drag.getView()
            || Objects.equals(dragCursor, drag.getCursor())) {
            return;
        }
        // Paper (AbstractContainerMenu, end of QUICK_CRAFT) places its own copies, not getNewItems(),
        // so a plugin that changes those stacks does not change what is placed.
        Set<Container> touched = java.util.Collections.newSetFromMap(new IdentityHashMap<>());
        dragItems.forEach((raw, item) -> {
            drag.getView().setItem(raw, item.clone());
            if (raw >= 0 && raw < mirror.menu.slots.size()) {
                touched.add(mirror.menu.getSlot(raw).container);
            }
        });
        // The view advice has sent these block slots; this sends what it may have missed.
        touched.forEach(LiveStacks::pushReplaced);
        player.getHandle().inventoryMenu.setCarried(CraftItemStack.asNMSCopy(drag.getCursor()));
        SEEN.add(mirror);
        drag.setCancelled(true);
    }

    // ---- Viewers ----

    private static final int NO_ENTITY = Integer.MIN_VALUE;

    /** Which window a player has open in Pumpkin, without its items. Read at most once a tick, or after a change. */
    private record ScreenKey(int windowId, BlockPos pos, int entityId, int tick) {}

    private static final Map<UUID, ScreenKey> SCREEN_KEYS = new ConcurrentHashMap<>();

    private static ScreenKey keyOf(OpenScreen screen) {
        var at = screen.getBlockPos();
        return new ScreenKey(
            screen.getWindowId(),
            screen.hasBlockPos() ? new BlockPos(at.getX(), at.getY(), at.getZ()) : null,
            screen.hasEntityId() ? screen.getEntityId() : NO_ENTITY,
            MinecraftServer.currentTick
        );
    }

    /** The player's window changed, or may have: the next lookup reads it from Pumpkin. */
    static void forgetScreenKey(UUID player) {
        SCREEN_KEYS.remove(player);
    }

    private static ScreenKey screenKey(ServerPlayer player) {
        ScreenKey key = SCREEN_KEYS.get(player.getUUID());
        if (key != null && key.tick() == MinecraftServer.currentTick) return key;
        OpenScreen screen = SCREEN_READ.apply(player.getUUID());
        if (screen == null) {
            SCREEN_KEYS.remove(player.getUUID());
            return null;
        }
        key = keyOf(screen);
        SCREEN_KEYS.put(player.getUUID(), key);
        return key;
    }

    /** The block positions (a chest with its other half) or the entity that a window must show to show an inventory. */
    private record Target(net.minecraft.world.level.Level level, Set<BlockPos> positions, int entityId) {
        boolean meets(Target other) {
            if (level != null && other.level != null && level != other.level) return false;
            if (entityId != NO_ENTITY && entityId == other.entityId) return true;
            for (BlockPos pos : other.positions) {
                if (positions.contains(pos)) return true;
            }
            return false;
        }
    }

    private static int entityIdOf(Container container) {
        if (container instanceof Entity entity) return entity.getId();
        if (container instanceof SimpleContainer simple
            && simple.getOwner() instanceof CraftEntity owner
            && (owner.getHandle() instanceof AbstractHorse || owner.getHandle() instanceof AbstractNautilus)) {
            return owner.getHandle().getId();
        }
        return NO_ENTITY;
    }

    /** {@code null} for the inventories that no Pumpkin window shows (plugins' own, the player's). */
    private static Target targetOf(Container container) {
        if (container instanceof CompoundContainer both) {
            Target first = targetOf(both.container1);
            Target second = targetOf(both.container2);
            if (first == null || second == null) return first == null ? second : first;
            Set<BlockPos> positions = new java.util.HashSet<>(first.positions());
            positions.addAll(second.positions());
            return new Target(first.level() != null ? first.level() : second.level(), positions, NO_ENTITY);
        }
        if (container instanceof Inventory || container instanceof PlayerEnderChestContainer) return null;
        BlockEntity blockEntity = LiveStacks.blockEntityOf(container);
        if (blockEntity != null) {
            BlockPos pos = blockEntity.getBlockPos();
            BlockState state = blockEntity.getBlockState();
            if (state.getBlock() instanceof ChestBlock
                && state.hasProperty(ChestBlock.TYPE)
                && state.getValue(ChestBlock.TYPE) != ChestType.SINGLE) {
                return new Target(blockEntity.getLevel(), Set.of(pos, pos.relative(ChestBlock.getConnectedDirection(state))), NO_ENTITY);
            }
            return new Target(blockEntity.getLevel(), Set.of(pos), NO_ENTITY);
        }
        int entityId = entityIdOf(container);
        if (entityId == NO_ENTITY) return null;
        net.minecraft.world.level.Level level = container instanceof Entity entity ? entity.level()
            : container instanceof SimpleContainer simple && simple.getOwner() instanceof CraftEntity owner
                ? owner.getHandle().level() : null;
        return new Target(level, Set.of(), entityId);
    }

    /**
     * The players who have {@code container} open where Paper does not know it: in a window of Pumpkin (Paper's
     * viewer lists are those of its own menus, and every lookup of a block makes a new block entity here), or in a
     * plugin's menu of another copy of the same block or entity. Paper lists them from transferTo until the close.
     */
    static List<HumanEntity> viewersOf(Container container) {
        if (WORK.get() != null || InventoryBridge.SYNCING.get()) return List.of();
        Target target = targetOf(container);
        if (target == null) return List.of();
        MinecraftServer server = target.level() != null ? target.level().getServer() : HeadlessPaperServer.get();
        if (server == null) return List.of();
        List<HumanEntity> viewers = new java.util.ArrayList<>(1);
        for (ServerPlayer player : server.getPlayerList().getPlayers()) {
            if (target.level() != null && player.level() != target.level()) continue;
            if (MenuBridge.hasMenu(player) ? showsInMenu(player.containerMenu, target) : showsInPumpkin(player, target)) {
                viewers.add(player.getBukkitEntity());
            }
        }
        return viewers;
    }

    private static boolean showsInPumpkin(ServerPlayer player, Target target) {
        ScreenKey key = screenKey(player);
        if (key == null || key.windowId() == 0) return false;
        return key.entityId() != NO_ENTITY && key.entityId() == target.entityId()
            || key.pos() != null && target.positions().contains(key.pos());
    }

    private static boolean showsInMenu(AbstractContainerMenu menu, Target target) {
        Set<Container> seen = java.util.Collections.newSetFromMap(new IdentityHashMap<>());
        for (Slot slot : menu.slots) {
            if (seen.add(slot.container) && targetOf(slot.container) instanceof Target shown && shown.meets(target)) {
                return true;
            }
        }
        return false;
    }

    /** CraftInventory.getViewers: Paper's list and those of {@link #viewersOf}. */
    public static List<HumanEntity> viewers(CraftInventory inventory, List<HumanEntity> paper) {
        List<HumanEntity> more = viewersOf(inventory.getInventory());
        if (more.isEmpty()) return paper;
        List<HumanEntity> all = new java.util.ArrayList<>(paper);
        for (HumanEntity viewer : more) {
            if (!all.contains(viewer)) all.add(viewer);
        }
        return all;
    }

    /**
     * CraftInventory.close, as Paper: counts the viewers, then closes the inventory of each. Returns the count plus
     * one, or 0 if Paper's own close sees them all.
     */
    public static int closeViewers(CraftInventory inventory) {
        List<HumanEntity> more = viewersOf(inventory.getInventory());
        if (more.isEmpty()) return 0;
        List<HumanEntity> all = new java.util.ArrayList<>(inventory.getInventory().getViewers());
        for (HumanEntity viewer : more) {
            if (!all.contains(viewer)) all.add(viewer);
        }
        all.forEach(HumanEntity::closeInventory);
        return all.size() + 1;
    }

    // ---- Results ----

    /** Lets Paper look for the result again, with its events. Pumpkin gets the result if a plugin changed it. */
    public static void prepareResult(org.bukkit.entity.Player bukkitPlayer) {
        if (!(bukkitPlayer instanceof CraftPlayer craftPlayer)) return;
        InventoryBridge.syncFromPumpkin(craftPlayer);
        Mirror mirror = pull(craftPlayer.getHandle());
        if (mirror == null) return;
        AbstractContainerMenu menu = mirror.menu;
        int resultSlot;
        int inputSlot = 0;
        switch (menu) {
            case AbstractCraftingMenu crafting -> {
                resultSlot = 0;
                inputSlot = 1;
            }
            case AnvilMenu anvil -> resultSlot = 2;
            case GrindstoneMenu grindstone -> resultSlot = 2;
            case CartographyTableMenu table -> resultSlot = 2;
            case SmithingMenu smithing -> resultSlot = 3;
            case LoomMenu loom -> resultSlot = 3;
            case StonecutterMenu stonecutter -> resultSlot = 1;
            default -> {
                return;
            }
        }
        Work work = new Work(mirror, false);
        WORK.set(work);
        try {
            if (menu instanceof LoomMenu || menu instanceof StonecutterMenu) {
                // Paper fires PrepareResultEvent from LoomMenu.slotsChanged (only with a banner and a dye) and from
                // StonecutterMenu.slotsChanged. Their result is not looked for here: the mirror does not know the
                // pattern or recipe selected in Pumpkin, so the event starts from Pumpkin's result.
                if (menu instanceof StonecutterMenu
                    || !menu.getSlot(0).getItem().isEmpty() && !menu.getSlot(1).getItem().isEmpty()) {
                    org.bukkit.craftbukkit.event.CraftEventFactory.callPrepareResultEvent(menu, resultSlot);
                }
            } else {
                menu.slotsChanged(menu.getSlot(inputSlot).container);
            }
        } finally {
            WORK.remove();
        }
        Slot result = menu.getSlot(resultSlot);
        boolean pluginResult = work.result != null && !ItemStack.matches(work.result, result.getItem());
        if (!pluginResult) {
            set(result.container, result.getContainerSlot(), mirror.synced[resultSlot].copy());
        }
        if (menu instanceof AnvilMenu anvil) {
            boolean pluginCost = work.result != null && work.cost != anvil.cost.get();
            // Paper's own cost of 0 (nothing to pay, no result) makes a plugin's result free too.
            if (pluginCost || pluginResult && anvil.cost.get() == 0) {
                mirror.pluginCost = true;
            } else {
                anvil.cost.set(mirror.syncedCost);
            }
        }
        flush(mirror);
    }

    static void onEvent(Event event) {
        Work work = WORK.get();
        if (work == null) return;
        if (work.takesEvent) {
            if (event instanceof InventoryInteractEvent) {
                work.event = event;
                throw EventTaken.INSTANCE;
            }
        } else if (work.result == null) {
            if (event instanceof PrepareItemCraftEvent craft) {
                work.result = CraftItemStack.asNMSCopy(craft.getInventory().getResult());
            } else if (event instanceof PrepareInventoryResultEvent prepare) {
                work.result = CraftItemStack.asNMSCopy(prepare.getResult());
                work.cost = work.mirror.menu instanceof AnvilMenu anvil ? anvil.cost.get() : 0;
            }
        }
    }

    /** Pumpkin tells the client about its screens. */
    public static boolean isQuiet(ServerCommonPacketListenerImpl listener, Packet<?> packet) {
        Work work = WORK.get();
        return work != null && work.mirror.player.connection == listener
            && (work.takesEvent || packet instanceof ClientboundContainerSetSlotPacket);
    }

    /**
     * Whether Paper must not send a new title for {@code view}. For the menus here Paper would send it with the id of
     * the player's inventory menu (its containerMenu outside clicks) and that menu's items, which the client then shows
     * as a chest over Pumpkin's window. Paper's checks still throw first; the title is still stored by setTitle.
     */
    public static boolean skipsTitleSend(InventoryView view, String title) {
        if (!(view instanceof CraftInventoryView<?, ?> craft) || !CREATED.containsKey(craft.getHandle())) {
            return false;
        }
        com.google.common.base.Preconditions.checkArgument(title != null, "Title cannot be null");
        com.google.common.base.Preconditions.checkArgument(
            view.getPlayer() instanceof org.bukkit.entity.Player, "NPCs are not currently supported for this function");
        com.google.common.base.Preconditions.checkArgument(
            view.getTopInventory().getType().isCreatable(), "Only creatable inventories can have their title changed");
        ServerPlayer player = (ServerPlayer) ((CraftHumanEntity) view.getPlayer()).getHandle();
        return player.containerMenu == player.inventoryMenu && !MenuBridge.hasMenu(player);
    }

    // ---- Advice classes ----

    public static final class OnTitleChangeAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter(@Advice.Argument(0) InventoryView view, @Advice.Argument(1) String title) {
            return NativeMenus.skipsTitleSend(view, title);
        }
    }

    public static final class OnGetViewersAdvice {
        @Advice.OnMethodExit
        public static void onExit(
            @Advice.This CraftInventory inventory,
            @Advice.Return(readOnly = false) List<HumanEntity> viewers
        ) {
            viewers = NativeMenus.viewers(inventory, viewers);
        }
    }

    public static final class OnCloseViewersAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static int onEnter(@Advice.This CraftInventory inventory) {
            return NativeMenus.closeViewers(inventory);
        }

        @Advice.OnMethodExit
        public static void onExit(@Advice.Enter int closed, @Advice.Return(readOnly = false) int count) {
            if (closed != 0) {
                count = closed - 1;
            }
        }
    }

    public static final class OnGetOpenInventoryAdvice {
        @Advice.OnMethodExit
        public static void onExit(
            @Advice.This CraftHumanEntity human,
            @Advice.Return(readOnly = false) InventoryView view
        ) {
            InventoryView open = NativeMenus.openView(human);
            if (open != null) {
                view = open;
            }
        }
    }

    public static final class OnCursorAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftHumanEntity human) {
            NativeMenus.view(human);
        }
    }

    public static final class OnSendAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter(
            @Advice.This ServerCommonPacketListenerImpl listener,
            @Advice.Argument(0) Packet<?> packet
        ) {
            return NativeMenus.isQuiet(listener, packet);
        }
    }

    /** No lid opens for the menus here. */
    public static final class OnStartOpenAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter() {
            return NativeMenus.isCreating();
        }
    }

    public static boolean isCreating() {
        return WORK.get() != null;
    }
}
