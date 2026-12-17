package org.patchbukkit.bootstrap;

import com.google.common.collect.MapMaker;
import java.lang.ref.WeakReference;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.stream.IntStream;
import net.bytebuddy.asm.Advice;
import net.bytebuddy.matcher.ElementMatchers;
import net.minecraft.core.BlockPos;
import net.minecraft.server.MinecraftServer;
import net.minecraft.world.CompoundContainer;
import net.minecraft.world.Container;
import net.minecraft.world.RandomizableContainer;
import net.minecraft.world.entity.player.Inventory;
import net.minecraft.world.inventory.AbstractContainerMenu;
import net.minecraft.world.inventory.PlayerEnderChestContainer;
import net.minecraft.world.inventory.Slot;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.entity.LecternBlockEntity;
import org.bukkit.craftbukkit.inventory.CraftInventory;
import org.bukkit.craftbukkit.inventory.CraftInventoryPlayer;
import org.bukkit.craftbukkit.inventory.CraftInventoryView;
import org.bukkit.craftbukkit.inventory.CraftItemStack;

/**
 * Keeps the item stacks that plugins take from an inventory connected to it. On Paper they are the stacks in the slots,
 * so {@code inventory.getItem(0).setAmount(3)} changes the inventory.
 *
 * <p>A slot keeps its stack object as long as Pumpkin's slot holds the same item. A change to the object goes to Pumpkin
 * together with what the object was before, because Pumpkin may have used the stack in the meantime.
 */
public final class LiveStacks {

    private record Owner(Slots slots, int slot) {}

    /** Must not hold the stack objects of the slots: {@link #OWNERS} could never drop them. */
    private static final class Slots {
        final WeakReference<Container> container;
        final Owner[] owners;
        /** Copies of what the slots held when they last were the same on both sides. */
        final ItemStack[] synced;
        /** What Pumpkin sent for that, to skip reading the same item again. */
        final patchbukkit.itemstack.ItemStack[] received;
        volatile int tick = -1;
        volatile int blockWrites;
        /**
         * Shown in the menu of a Pumpkin screen (NativeMenus): a stack in it that is not the slot's own was put there by
         * a plugin, never by a sync, so it must reach Pumpkin before the slots are read again.
         */
        volatile boolean mirrored;

        Slots(Container container, int size) {
            this.container = new WeakReference<>(container);
            this.owners = new Owner[size];
            this.synced = new ItemStack[size];
            this.received = new patchbukkit.itemstack.ItemStack[size];
            for (int slot = 0; slot < size; slot++) {
                owners[slot] = new Owner(this, slot);
                synced[slot] = ItemStack.EMPTY;
            }
        }

        boolean isUnchanged(int slot, ItemStack shown) {
            return shown.isEmpty()
                ? synced[slot].isEmpty()
                : OWNERS.get(shown) == owners[slot] && ItemStack.matches(shown, synced[slot]);
        }

        void show(Container container, int slot, ItemStack now) {
            ItemStack shown = container.getItem(slot);
            if (shown.isEmpty() ? now.isEmpty() : OWNERS.get(shown) == owners[slot] && shown.is(now.getItem())) {
                if (!now.isEmpty()) {
                    shown.setCount(now.getCount());
                    if (!ItemStack.isSameItemSameComponents(shown, now)) {
                        shown.restorePatch(now.getComponentsPatch());
                    }
                }
            } else {
                // The slot of a lectern also changes its block.
                if (blockEntityOf(container) instanceof LecternBlockEntity lectern) {
                    lectern.setBook(now);
                } else {
                    container.setItem(slot, now);
                }
                shown = now;
            }
            keep(slot, shown);
        }

        void keep(int slot, ItemStack shown) {
            synced[slot] = shown.isEmpty() ? ItemStack.EMPTY : shown.copy();
            received[slot] = null;
            if (!shown.isEmpty()) {
                OWNERS.put(shown, owners[slot]);
            }
        }
    }

    /** The stacks that one API call has changed so far. */
    private static final class Change {
        int depth;
        final List<ItemStack> stacks = new ArrayList<>(1);
    }

    private static final Map<Container, Slots> SLOTS = new MapMaker().weakKeys().makeMap();
    private static final Map<ItemStack, Owner> OWNERS = new MapMaker().weakKeys().makeMap();
    private static final ThreadLocal<Change> CHANGE = ThreadLocal.withInitial(Change::new);
    /**
     * Counts what plugins put into blocks. On Paper all inventories of a block are the same one, here each has its own
     * stacks and must look again when another one may have changed the block.
     */
    private static final AtomicInteger BLOCK_WRITES = new AtomicInteger();
    private static volatile boolean active;

    private LiveStacks() {}

    static void patch() {
        BridgePatcher.register(ItemStack.class, "LiveStacks", builder -> builder
            .visit(Advice.to(OnStackChangeAdvice.class).on(
                ElementMatchers.<net.bytebuddy.description.method.MethodDescription>named("setCount")
                    .or(ElementMatchers.named("set"))
                    .or(ElementMatchers.named("remove"))
                    .or(ElementMatchers.named("restorePatch"))
                    .or(ElementMatchers.named("applyComponents"))
                    .or(ElementMatchers.named("applyComponentsAndValidate"))
                    .or(ElementMatchers.named("setItem"))
            ))
        );
        // These change a stack in several steps.
        BridgePatcher.register(CraftItemStack.class, "LiveStacks", builder -> builder
            .visit(Advice.to(OnCompoundChangeAdvice.class).on(
                ElementMatchers.<net.bytebuddy.description.method.MethodDescription>named("setType")
                    .or(ElementMatchers.named("copyDataFrom"))
                    .or(ElementMatchers.named("applyMetaToItem"))
                    .or(ElementMatchers.named("setItemMeta").and(ElementMatchers.isStatic()))
            ))
        );
        BridgePatcher.register(CraftInventory.class, "LiveStacks", builder -> builder
            .visit(Advice.to(OnReadAdvice.class).on(
                ElementMatchers.<net.bytebuddy.description.method.MethodDescription>named("getItem")
                    .or(ElementMatchers.named("getContents"))
                    .or(ElementMatchers.named("getStorageContents"))
                    .or(ElementMatchers.named("isEmpty"))
            ))
            .visit(Advice.to(OnWriteAdvice.class).on(
                ElementMatchers.<net.bytebuddy.description.method.MethodDescription>named("setItem")
                    .or(ElementMatchers.named("clear").and(ElementMatchers.takesNoArguments()))
            ))
        );
        // Slot.set puts the stack into the block entity, which no advice sees.
        BridgePatcher.register(CraftInventoryView.class, "LiveStacks", builder -> builder
            .visit(Advice.to(OnViewWriteAdvice.class).on(
                ElementMatchers.<net.bytebuddy.description.method.MethodDescription>named("setItem")
                    .and(ElementMatchers.takesArguments(2))
            ))
        );
        BridgePatcher.register(CraftInventoryPlayer.class, "LiveStacks", builder -> builder
            .visit(Advice.to(OnReadAdvice.class).on(
                ElementMatchers.<net.bytebuddy.description.method.MethodDescription>named("getItemInMainHand")
                    .or(ElementMatchers.named("getItemInOffHand"))
                    .or(ElementMatchers.named("getItem"))
                    .or(ElementMatchers.named("getStorageContents"))
                    .or(ElementMatchers.named("getArmorContents"))
                    .or(ElementMatchers.named("getExtraContents"))
                    .or(ElementMatchers.named("getHeldItemSlot"))
            ))
        );
    }

    /** Shows the items that Pumpkin sent for the first slots. */
    static void receive(Container container, int size, List<patchbukkit.itemstack.ItemStack> items) {
        Slots slots = SLOTS.computeIfAbsent(container, c -> new Slots(c, size));
        active = true;
        synchronized (slots) {
            for (int slot = 0; slot < Math.min(size, items.size()); slot++) {
                patchbukkit.itemstack.ItemStack item = items.get(slot);
                if (!item.equals(slots.received[slot]) || !slots.isUnchanged(slot, container.getItem(slot))) {
                    slots.show(container, slot, InventoryBridge.protoToNms(item));
                    slots.received[slot] = item;
                }
            }
            slots.tick = MinecraftServer.currentTick;
            if (blockEntityOf(container) != null) {
                // What Pumpkin has now, including what plugins wrote to the block before.
                slots.blockWrites = BLOCK_WRITES.get();
                slots.mirrored = true;
            }
        }
    }

    /** The items of a block entity. A lectern is no container itself. */
    private static Container containerOf(BlockEntity blockEntity) {
        return switch (blockEntity) {
            case Container container -> container;
            case LecternBlockEntity lectern -> lectern.bookAccess;
            case null, default -> null;
        };
    }

    static BlockEntity blockEntityOf(Container container) {
        return switch (container) {
            case BlockEntity blockEntity -> blockEntity;
            case LecternBlockEntity.LecternInventory lectern -> lectern.getLectern();
            default -> null;
        };
    }

    /** Connects the items of a block entity that was just read from Pumpkin. */
    static void track(BlockEntity blockEntity) {
        // Looking at the items of a container with a loot table fills it.
        if (!(containerOf(blockEntity) instanceof Container container)
                || blockEntity instanceof RandomizableContainer random && random.getLootTable() != null) {
            return;
        }
        Slots slots = new Slots(container, container.getContainerSize());
        for (int slot = 0; slot < slots.owners.length; slot++) {
            slots.keep(slot, container.getItem(slot));
        }
        slots.tick = MinecraftServer.currentTick;
        slots.blockWrites = BLOCK_WRITES.get();
        SLOTS.put(container, slots);
        active = true;
    }

    /** The slots whose content Pumpkin does not have yet. All of them if the inventory was never read. */
    static int[] changedSlots(Container container, int size) {
        Slots slots = SLOTS.get(container);
        return IntStream.range(0, size)
            .filter(slot -> slots == null || !slots.isUnchanged(slot, container.getItem(slot)))
            .toArray();
    }

    /** Pumpkin now has what this slot shows. */
    static void stored(Container container, int slot) {
        Slots slots = SLOTS.get(container);
        if (slots != null && slot >= 0 && slot < slots.owners.length) {
            synchronized (slots) {
                slots.keep(slot, container.getItem(slot));
            }
        }
    }

    /** Separates the stacks that plugins have from the inventory: what it holds from now on are other stacks. */
    public static void forget(Container container) {
        SLOTS.computeIfPresent(container, (c, slots) -> new Slots(c, slots.owners.length));
    }

    /** Brings an inventory that a plugin kept for longer up to date. */
    public static void refresh(Container container) {
        if (!active || InventoryBridge.SYNCING.get()) return;
        if (container instanceof CompoundContainer both) {
            refresh(both.container1);
            refresh(both.container2);
            return;
        }
        Slots slots = SLOTS.get(container);
        if (slots == null) return;
        if (blockEntityOf(container) instanceof BlockEntity blockEntity) {
            int blockWrites = BLOCK_WRITES.get();
            if (slots.tick == MinecraftServer.currentTick && slots.blockWrites == blockWrites) return;
            slots.tick = MinecraftServer.currentTick;
            slots.blockWrites = blockWrites;
            refreshBlock(blockEntity, slots);
        } else if (slots.tick != MinecraftServer.currentTick) {
            slots.tick = MinecraftServer.currentTick;
            if (container instanceof Inventory inventory) {
                InventoryBridge.syncFromPumpkin(inventory.player.getBukkitEntity());
            } else if (container instanceof PlayerEnderChestContainer enderChest) {
                InventoryBridge.syncEnderChestFromPumpkin(enderChest);
            }
        }
    }

    /** Reads a block entity from Pumpkin; tests replace it. */
    static java.util.function.BiFunction<Level, BlockPos, BlockEntity> BLOCK_READ = WorldBridge::readBlockEntityFromPumpkin;

    private static void refreshBlock(BlockEntity blockEntity, Slots slots) {
        Container container = containerOf(blockEntity);
        if (slots.mirrored) {
            // Reading would put Pumpkin's item back over a plugin's write that was not sent yet.
            pushReplaced(container);
        }
        BlockEntity now = BLOCK_READ.apply(blockEntity.getLevel(), blockEntity.getBlockPos());
        boolean exists = now != null && now.getClass() == blockEntity.getClass();
        InventoryBridge.SYNCING.set(true);
        try {
            synchronized (slots) {
                for (int slot = 0; slot < slots.owners.length; slot++) {
                    slots.show(container, slot, exists ? containerOf(now).getItem(slot) : ItemStack.EMPTY);
                }
            }
        } finally {
            InventoryBridge.SYNCING.set(false);
        }
        if (!exists) {
            SLOTS.remove(container);
        }
    }

    /** Sends the slots of a block that a plugin filled with other stacks. */
    public static void pushReplaced(Container container) {
        if (!active || InventoryBridge.SYNCING.get()) return;
        if (container instanceof CompoundContainer both) {
            pushReplaced(both.container1);
            pushReplaced(both.container2);
        } else if (blockEntityOf(container) instanceof BlockEntity blockEntity && SLOTS.get(container) instanceof Slots slots) {
            for (int slot : changedSlots(container, container.getContainerSize())) {
                pushBlockSlot(blockEntity, slots, slot, InventoryBridge.nmsToProto(container.getItem(slot)), null);
                stored(container, slot);
            }
        }
    }

    /** Sends one slot of a block (index {@code slot} of {@code container}) if a plugin put another stack there. */
    public static void pushReplaced(Container container, int slot) {
        if (!active || InventoryBridge.SYNCING.get()) return;
        if (container instanceof CompoundContainer both) {
            int first = both.container1.getContainerSize();
            if (slot < first) {
                pushReplaced(both.container1, slot);
            } else {
                pushReplaced(both.container2, slot - first);
            }
        } else if (blockEntityOf(container) instanceof BlockEntity blockEntity
            && SLOTS.get(container) instanceof Slots slots
            && slot >= 0 && slot < slots.owners.length
            && !slots.isUnchanged(slot, container.getItem(slot))) {
            pushBlockSlot(blockEntity, slots, slot, InventoryBridge.nmsToProto(container.getItem(slot)), null);
            stored(container, slot);
        }
    }

    /** A plugin wrote raw slot {@code raw} of a view, as Paper writes it: through the slot. */
    public static void viewWritten(AbstractContainerMenu menu, int raw) {
        if (!active || raw < 0 || raw >= menu.slots.size()) return;
        Slot slot = menu.getSlot(raw);
        pushReplaced(slot.container, slot.getContainerSlot());
    }

    private static patchbukkit.itemstack.ItemStack pushBlockSlot(
        BlockEntity blockEntity,
        Slots slots,
        int slot,
        patchbukkit.itemstack.ItemStack after,
        patchbukkit.itemstack.ItemStack before
    ) {
        patchbukkit.itemstack.ItemStack other = InventoryBridge.pushBlockSlotToPumpkin(blockEntity, slot, after, before);
        int blockWrites = BLOCK_WRITES.incrementAndGet();
        if (slots.blockWrites == blockWrites - 1) {
            slots.blockWrites = blockWrites;
        }
        return other;
    }

    public static void onStackChanged(ItemStack stack) {
        if (!active || InventoryBridge.SYNCING.get() || !OWNERS.containsKey(stack)) return;
        Change change = CHANGE.get();
        if (change.depth == 0) {
            push(stack);
        } else if (change.stacks.stream().noneMatch(other -> other == stack)) {
            change.stacks.add(stack);
        }
    }

    public static void beginChange() {
        CHANGE.get().depth++;
    }

    public static void endChange() {
        Change change = CHANGE.get();
        if (--change.depth > 0 || change.stacks.isEmpty()) return;
        List<ItemStack> stacks = List.copyOf(change.stacks);
        change.stacks.clear();
        stacks.forEach(LiveStacks::push);
    }

    private static void push(ItemStack stack) {
        Owner owner = OWNERS.get(stack);
        Container container = owner == null ? null : owner.slots().container.get();
        // A stack that has left its slot belongs to the plugin alone.
        if (container == null || SLOTS.get(container) != owner.slots() || container.getItem(owner.slot()) != stack) {
            return;
        }
        Slots slots = owner.slots();
        int slot = owner.slot();
        ItemStack synced;
        boolean onlyCount;
        patchbukkit.itemstack.ItemStack before;
        patchbukkit.itemstack.ItemStack after;
        synchronized (slots) {
            synced = slots.synced[slot];
            if (ItemStack.matches(stack, synced)) return;
            before = slots.received[slot] != null ? slots.received[slot] : InventoryBridge.nmsToProto(synced);
            onlyCount = stack.isEmpty() || ItemStack.isSameItemSameComponents(stack, synced);
            after = onlyCount
                ? before.toBuilder().setAmount(stack.getCount()).build()
                : InventoryBridge.nmsToProto(stack);
            slots.keep(slot, stack);
            if (!stack.isEmpty()) {
                slots.received[slot] = after;
            }
        }
        switch (container) {
            case Inventory inventory -> InventoryBridge.pushChangedSlotToPumpkin(inventory, slot, after, before);
            case PlayerEnderChestContainer enderChest ->
                InventoryBridge.pushChangedSlotToPumpkin(enderChest, slot, after, before);
            case Container other when blockEntityOf(other) instanceof BlockEntity blockEntity -> {
                patchbukkit.itemstack.ItemStack current = pushBlockSlot(blockEntity, slots, slot, after, before);
                // Pumpkin may write the same item differently, for example without the namespace of an id.
                if (current != null && ItemStack.isSameItemSameComponents(InventoryBridge.protoToNms(current), synced)) {
                    before = current.toBuilder().setAmount(before.getAmount()).build();
                    after = onlyCount ? current.toBuilder().setAmount(after.getAmount()).build() : after;
                    pushBlockSlot(blockEntity, slots, slot, after, before);
                }
            }
            default -> {}
        }
    }

    public static final class OnStackChangeAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This ItemStack stack) {
            LiveStacks.onStackChanged(stack);
        }
    }

    public static final class OnCompoundChangeAdvice {
        @Advice.OnMethodEnter
        public static void onEnter() {
            LiveStacks.beginChange();
        }

        @Advice.OnMethodExit(onThrowable = Throwable.class)
        public static void onExit() {
            LiveStacks.endChange();
        }
    }

    public static final class OnReadAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftInventory inventory) {
            LiveStacks.refresh(inventory.getInventory());
        }
    }

    public static final class OnViewWriteAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftInventoryView<?, ?> view, @Advice.Argument(0) int slot) {
            LiveStacks.viewWritten(view.getHandle(), slot);
        }
    }

    public static final class OnWriteAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftInventory inventory) {
            LiveStacks.pushReplaced(inventory.getInventory());
        }
    }
}
