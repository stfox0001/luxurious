package org.patchbukkit.events;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.WeakHashMap;
import java.util.function.Supplier;

import io.papermc.paper.event.inventory.PaperInventoryMoveItemEvent;
import net.minecraft.core.BlockPos;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.CompoundContainer;
import net.minecraft.world.Container;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.level.block.CrafterBlock;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.entity.CrafterBlockEntity;
import net.minecraft.world.level.block.entity.HopperBlockEntity;
import net.minecraft.world.level.block.state.properties.NoteBlockInstrument;
import org.bukkit.Bukkit;
import org.bukkit.Instrument;
import org.bukkit.Location;
import org.bukkit.Material;
import org.bukkit.NamespacedKey;
import org.bukkit.Note;
import org.bukkit.TreeType;
import org.bukkit.World;
import org.bukkit.block.Block;
import org.bukkit.block.BlockState;
import org.bukkit.craftbukkit.CraftWorld;
import org.bukkit.craftbukkit.block.CraftBlockState;
import org.bukkit.craftbukkit.block.CraftBlockStates;
import org.bukkit.craftbukkit.block.data.CraftBlockData;
import org.bukkit.craftbukkit.entity.CraftEntity;
import org.bukkit.craftbukkit.inventory.CraftInventory;
import org.bukkit.craftbukkit.inventory.CraftInventoryDoubleChest;
import org.bukkit.craftbukkit.inventory.CraftItemStack;
import org.bukkit.entity.Entity;
import org.bukkit.entity.Item;
import org.bukkit.entity.LivingEntity;
import org.bukkit.event.inventory.InventoryType;
import org.bukkit.inventory.BrewerInventory;
import org.bukkit.inventory.CampfireRecipe;
import org.bukkit.inventory.CookingRecipe;
import org.bukkit.inventory.CraftingRecipe;
import org.bukkit.inventory.Inventory;
import org.bukkit.inventory.InventoryHolder;
import org.bukkit.inventory.ItemStack;
import org.bukkit.util.Vector;
import org.jetbrains.annotations.NotNull;
import org.jetbrains.annotations.Nullable;
import org.patchbukkit.bootstrap.InventoryBridge;
import org.patchbukkit.bootstrap.WorldBridge;
import org.patchbukkit.bridge.BridgeUtils;
import patchbukkit.common.BlockChange;
import patchbukkit.common.BlockPosition;
import patchbukkit.common.UUID;
import patchbukkit.common.Vec3;
import patchbukkit.events.*;

/** Events of hoppers, furnaces, brewing stands, dispensers and other blocks that work by themselves, trees and portals. */
final class MachineEvents {
    /** The changeable items of the events, as they came. */
    private static final Map<org.bukkit.event.Event, List<patchbukkit.itemstack.ItemStack>> ITEMS =
        Collections.synchronizedMap(new WeakHashMap<>());

    private MachineEvents() {}

    /** Starts the block entities that the event may keep. */
    static WorldBridge.EventBlockEntities keepBlockEntities(Event event) {
        return switch (event.getDataCase()) {
            case INVENTORY_MOVE_ITEM -> {
                var ev = event.getInventoryMoveItem();
                yield keepNear(ev.getWorldUuid(), ev.getSourcePosX(), ev.getSourcePosY(), ev.getSourcePosZ());
            }
            case INVENTORY_PICKUP_ITEM -> {
                var ev = event.getInventoryPickupItem();
                yield keepNear(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
            }
            case HOPPER_INVENTORY_SEARCH -> {
                var ev = event.getHopperInventorySearch();
                yield keepNear(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
            }
            default -> WorldBridge.EventBlockEntities.begin();
        };
    }

    private static WorldBridge.EventBlockEntities keepNear(UUID world, int x, int y, int z) {
        return WorldBridge.EventBlockEntities.begin(BridgeUtils.convertUuid(world), new BlockPos(x, y, z));
    }

    @Nullable
    static org.bukkit.event.Event create(Event event) {
        var created = build(event);
        List<patchbukkit.itemstack.ItemStack> items = switch (event.getDataCase()) {
            case BREW -> event.getBrew().getResultsList();
            case FURNACE_SMELT -> List.of(event.getFurnaceSmelt().getResult());
            case BLOCK_COOK -> List.of(event.getBlockCook().getResult());
            case BLOCK_DISPENSE -> List.of(event.getBlockDispense().getItem());
            case BLOCK_DISPENSE_ARMOR -> List.of(event.getBlockDispenseArmor().getItem());
            case CRAFTER_CRAFT -> List.of(event.getCrafterCraft().getResult());
            default -> List.of();
        };
        if (created != null && !items.isEmpty()) ITEMS.put(created, items);
        return created;
    }

    @Nullable
    private static org.bukkit.event.Event build(Event event) {
        return switch (event.getDataCase()) {
            case BREW -> {
                var ev = event.getBrew();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                if (block == null || !(inventoryAt(block) instanceof BrewerInventory contents)) yield null;
                List<ItemStack> results = new ArrayList<>(ev.getResultsCount());
                for (var result : ev.getResultsList()) results.add(item(result));
                yield new org.bukkit.event.inventory.BrewEvent(block, contents, results, ev.getFuelLevel());
            }
            case BREWING_STAND_FUEL -> {
                var ev = event.getBrewingStandFuel();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield block == null ? null
                    : new org.bukkit.event.inventory.BrewingStandFuelEvent(block, item(ev.getFuel()), ev.getFuelPower());
            }
            case BREWING_START -> {
                var ev = event.getBrewingStart();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                if (block == null) yield null;
                var start = new org.bukkit.event.block.BrewingStartEvent(block, item(ev.getSource()), ev.getBrewingTime());
                start.setRecipeBrewTime(ev.getRecipeBrewTime());
                yield start;
            }
            case FURNACE_BURN -> {
                var ev = event.getFurnaceBurn();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield block == null ? null
                    : new org.bukkit.event.inventory.FurnaceBurnEvent(block, item(ev.getFuel()), ev.getBurnTime());
            }
            case FURNACE_EXTRACT -> {
                var ev = event.getFurnaceExtract();
                var player = PatchBukkitEventFactory.getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                yield new org.bukkit.event.inventory.FurnaceExtractEvent(
                    player, player.getWorld().getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()),
                    item(ev.getItem()), ev.getItemAmount(), (int) ev.getExpGained());
            }
            case FURNACE_SMELT -> {
                var ev = event.getFurnaceSmelt();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield block == null ? null : new org.bukkit.event.inventory.FurnaceSmeltEvent(
                    block, item(ev.getSource()), item(ev.getResult()), cookingRecipe(ev.getRecipeId()));
            }
            case FURNACE_START_SMELT -> {
                var ev = event.getFurnaceStartSmelt();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield block == null ? null : new org.bukkit.event.inventory.FurnaceStartSmeltEvent(
                    block, item(ev.getSource()), cookingRecipe(ev.getRecipeId()), ev.getCookingTime());
            }
            case BLOCK_COOK -> {
                var ev = event.getBlockCook();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield block == null ? null : new org.bukkit.event.block.BlockCookEvent(
                    block, item(ev.getSource()), item(ev.getResult()),
                    ev.hasRecipeId() ? cookingRecipe(ev.getRecipeId()) : null);
            }
            case CAMPFIRE_START -> {
                var ev = event.getCampfireStart();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                if (block == null) yield null;
                ItemStack source = item(ev.getItem());
                CampfireRecipe recipe = cookingRecipe(ev.getRecipeId()) instanceof CampfireRecipe known ? known
                    : new CampfireRecipe(
                        key(ev.getRecipeId()), source, source.getType(), 0.0f, Math.max(0, ev.getCookingTime()));
                var start = new org.bukkit.event.block.CampfireStartEvent(block, source, recipe);
                start.setTotalCookTime(ev.getCookingTime());
                yield start;
            }
            case HOPPER_INVENTORY_SEARCH -> {
                var ev = event.getHopperInventorySearch();
                Block hopper = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                if (hopper == null) yield null;
                Block searched = hopper.getWorld().getBlockAt(ev.getSearchPosX(), ev.getSearchPosY(), ev.getSearchPosZ());
                Inventory found = ev.getHasContainer()
                    ? inventory(searched, ev.hasContainerUuid() ? ev.getContainerUuid() : null, ev.getContainerItemsList())
                    : null;
                yield new org.bukkit.event.inventory.HopperInventorySearchEvent(
                    found,
                    ev.getSource()
                        ? org.bukkit.event.inventory.HopperInventorySearchEvent.ContainerType.SOURCE
                        : org.bukkit.event.inventory.HopperInventorySearchEvent.ContainerType.DESTINATION,
                    hopper, searched);
            }
            case INVENTORY_MOVE_ITEM -> {
                var ev = event.getInventoryMoveItem();
                Block source = block(ev.getWorldUuid(), ev.getSourcePosX(), ev.getSourcePosY(), ev.getSourcePosZ());
                if (source == null) yield null;
                Block target = source.getWorld().getBlockAt(ev.getTargetPosX(), ev.getTargetPosY(), ev.getTargetPosZ());
                yield new MoveItemEvent(
                    source, () -> inventory(source, ev.hasSourceUuid() ? ev.getSourceUuid() : null, ev.getSourceItemsList()),
                    ev.getItem(),
                    () -> inventory(target, ev.hasTargetUuid() ? ev.getTargetUuid() : null, ev.getTargetItemsList()),
                    ev.getSourceInitiated());
            }
            case INVENTORY_PICKUP_ITEM -> {
                var ev = event.getInventoryPickupItem();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                if (block == null) yield null;
                yield new org.bukkit.event.inventory.InventoryPickupItemEvent(
                    inventory(block, ev.hasContainerUuid() ? ev.getContainerUuid() : null, ev.getContainerItemsList()),
                    droppedItem(block, ev));
            }
            case BLOCK_DISPENSE -> {
                var ev = event.getBlockDispense();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield block == null ? null : new org.bukkit.event.block.BlockDispenseEvent(
                    block, item(ev.getItem()),
                    new Vector(ev.getVelocity().getX(), ev.getVelocity().getY(), ev.getVelocity().getZ()));
            }
            case BLOCK_DISPENSE_ARMOR -> {
                var ev = event.getBlockDispenseArmor();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                if (block == null || !(entity(ev.hasTargetUuid(), ev.getTargetUuid()) instanceof LivingEntity target)) yield null;
                yield new org.bukkit.event.block.BlockDispenseArmorEvent(block, item(ev.getItem()), target);
            }
            case CRAFTER_CRAFT -> {
                var ev = event.getCrafterCraft();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield block == null ? null
                    : new org.bukkit.event.block.CrafterCraftEvent(block, crafterRecipe(block), item(ev.getResult()));
            }
            case CAULDRON_LEVEL_CHANGE -> {
                var ev = event.getCauldronLevelChange();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield block == null ? null : new org.bukkit.event.block.CauldronLevelChangeEvent(
                    block, entity(ev.hasEntityUuid(), ev.getEntityUuid()),
                    org.bukkit.event.block.CauldronLevelChangeEvent.ChangeReason.valueOf(constantName(ev.getReason())),
                    changedState(block, ev.getNewStateId()));
            }
            case ENTITY_BLOCK_FORM -> {
                var ev = event.getEntityBlockForm();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                Entity entity = entity(ev.hasEntityUuid(), ev.getEntityUuid());
                yield block == null || entity == null ? null
                    : new org.bukkit.event.block.EntityBlockFormEvent(entity, block, changedState(block, ev.getNewStateId()));
            }
            case NOTE_PLAY -> {
                var ev = event.getNotePlay();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield block == null ? null : new org.bukkit.event.block.NotePlayEvent(
                    block,
                    Instrument.values()[NoteBlockInstrument.valueOf(constantName(ev.getInstrument())).ordinal()],
                    new Note(ev.getNote()));
            }
            case SPONGE_ABSORB -> {
                var ev = event.getSpongeAbsorb();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                if (block == null) yield null;
                List<BlockState> water = new ArrayList<>(ev.getBlocksCount());
                for (var pos : ev.getBlocksList()) {
                    water.add(changedState(block.getWorld().getBlockAt(pos.getX(), pos.getY(), pos.getZ()), 0));
                }
                yield new org.bukkit.event.block.SpongeAbsorbEvent(block, water);
            }
            case BLOCK_FERTILIZE -> {
                var ev = event.getBlockFertilize();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                if (block == null) yield null;
                var fertilize = new org.bukkit.event.block.BlockFertilizeEvent(
                    block,
                    ev.hasPlayerUuid() ? PatchBukkitEventFactory.getPlayer(ev.getPlayerUuid().getValue()) : null,
                    changedStates(block.getWorld(), ev.getBlocksList()));
                fertilize.setCancelled(ev.getCancelled());
                yield fertilize;
            }
            case STRUCTURE_GROW -> {
                var ev = event.getStructureGrow();
                Block block = block(ev.getWorldUuid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield block == null ? null : new org.bukkit.event.world.StructureGrowEvent(
                    block.getLocation(), treeType(ev.getSpecies()), ev.getBoneMeal(),
                    ev.hasPlayerUuid() ? PatchBukkitEventFactory.getPlayer(ev.getPlayerUuid().getValue()) : null,
                    changedStates(block.getWorld(), ev.getBlocksList()));
            }
            case PORTAL_CREATE -> {
                var ev = event.getPortalCreate();
                World world = PatchBukkitEventFactory.getWorld(ev.getWorldUuid().getValue());
                yield world == null ? null : new org.bukkit.event.world.PortalCreateEvent(
                    changedStates(world, ev.getBlocksList()), world, entity(ev.hasEntityUuid(), ev.getEntityUuid()),
                    org.bukkit.event.world.PortalCreateEvent.CreateReason.valueOf(constantName(ev.getReason())));
            }
            default -> null;
        };
    }

    /** What the server has to take over from {@code event}, or null if it is not one of the events made here. */
    @Nullable
    static Event.Builder result(org.bukkit.event.Event event) {
        return switch (event) {
            case org.bukkit.event.inventory.BrewEvent ev -> {
                var result = BrewEvent.newBuilder();
                for (ItemStack item : ev.getResults()) result.addResults(proto(ev, result.getResultsCount(), item));
                yield Event.newBuilder().setBrew(result);
            }
            case org.bukkit.event.inventory.BrewingStandFuelEvent ev -> Event.newBuilder().setBrewingStandFuel(
                BrewingStandFuelEvent.newBuilder()
                    .setFuelPower(Math.max(0, ev.getFuelPower()))
                    .setConsuming(ev.isConsuming()));
            case org.bukkit.event.block.BrewingStartEvent ev -> Event.newBuilder().setBrewingStart(
                BrewingStartEvent.newBuilder()
                    .setBrewingTime(ev.getBrewingTime())
                    .setRecipeBrewTime(ev.getRecipeBrewTime()));
            case org.bukkit.event.inventory.FurnaceBurnEvent ev -> Event.newBuilder().setFurnaceBurn(
                FurnaceBurnEvent.newBuilder()
                    .setBurnTime(Math.max(0, ev.getBurnTime()))
                    .setBurning(ev.isBurning())
                    .setConsumeFuel(ev.willConsumeFuel()));
            case org.bukkit.event.inventory.FurnaceExtractEvent ev -> Event.newBuilder().setFurnaceExtract(
                FurnaceExtractEvent.newBuilder().setExpGained(ev.getExpToDrop()));
            case org.bukkit.event.inventory.FurnaceSmeltEvent ev -> Event.newBuilder().setFurnaceSmelt(
                FurnaceSmeltEvent.newBuilder().setResult(proto(ev, 0, ev.getResult())));
            case org.bukkit.event.inventory.FurnaceStartSmeltEvent ev -> Event.newBuilder().setFurnaceStartSmelt(
                FurnaceStartSmeltEvent.newBuilder().setCookingTime(Math.max(0, ev.getTotalCookTime())));
            case org.bukkit.event.block.BlockCookEvent ev -> Event.newBuilder().setBlockCook(
                BlockCookEvent.newBuilder().setResult(proto(ev, 0, ev.getResult())));
            case org.bukkit.event.block.CampfireStartEvent ev -> Event.newBuilder().setCampfireStart(
                CampfireStartEvent.newBuilder().setCookingTime(ev.getTotalCookTime()));
            case MoveItemEvent ev -> {
                var result = InventoryMoveItemEvent.newBuilder().setItemUsed(ev.calledGetItem || ev.calledSetItem);
                if (ev.changedItem() instanceof ItemStack item) result.setItem(proto(item));
                yield Event.newBuilder().setInventoryMoveItem(result);
            }
            case org.bukkit.event.block.BlockDispenseArmorEvent ev -> Event.newBuilder().setBlockDispenseArmor(
                BlockDispenseArmorEvent.newBuilder().setItem(proto(ev, 0, ev.getItem())));
            case org.bukkit.event.block.BlockDispenseEvent ev -> Event.newBuilder().setBlockDispense(
                BlockDispenseEvent.newBuilder()
                    .setItem(proto(ev, 0, ev.getItem()))
                    .setVelocity(Vec3.newBuilder()
                        .setX(ev.getVelocity().getX())
                        .setY(ev.getVelocity().getY())
                        .setZ(ev.getVelocity().getZ())));
            case org.bukkit.event.block.CrafterCraftEvent ev -> Event.newBuilder().setCrafterCraft(
                CrafterCraftEvent.newBuilder().setResult(proto(ev, 0, ev.getResult())));
            case org.bukkit.event.block.CauldronLevelChangeEvent ev -> Event.newBuilder().setCauldronLevelChange(
                CauldronLevelChangeEvent.newBuilder().setNewStateId(stateId(ev.getNewState())));
            case org.bukkit.event.block.EntityBlockFormEvent ev -> Event.newBuilder().setEntityBlockForm(
                EntityBlockFormEvent.newBuilder().setNewStateId(stateId(ev.getNewState())));
            case org.bukkit.event.block.NotePlayEvent ev -> Event.newBuilder().setNotePlay(
                NotePlayEvent.newBuilder()
                    .setInstrument(camelCase(CraftBlockData.toVanilla(ev.getInstrument(), NoteBlockInstrument.class).name()))
                    .setNote(ev.getNote().getId()));
            case org.bukkit.event.block.SpongeAbsorbEvent ev -> {
                var result = SpongeAbsorbEvent.newBuilder();
                for (BlockState state : ev.getBlocks()) result.addBlocks(position(state));
                yield Event.newBuilder().setSpongeAbsorb(result);
            }
            case org.bukkit.event.block.BlockFertilizeEvent ev -> Event.newBuilder().setBlockFertilize(
                BlockFertilizeEvent.newBuilder().addAllBlocks(changes(ev.getBlocks())));
            case org.bukkit.event.world.StructureGrowEvent ev -> Event.newBuilder().setStructureGrow(
                StructureGrowEvent.newBuilder().addAllBlocks(changes(ev.getBlocks())));
            case org.bukkit.event.world.PortalCreateEvent ev -> Event.newBuilder().setPortalCreate(
                PortalCreateEvent.newBuilder().addAllBlocks(changes(ev.getBlocks())));
            default -> null;
        };
    }

    /**
     * Hoppers ask for every move, so the inventories are only read if a plugin looks at them.
     * Paper asks about the other slots of a move only if a plugin used the item.
     */
    private static final class MoveItemEvent extends PaperInventoryMoveItemEvent {
        private final Block sourceBlock;
        private final Supplier<Inventory> sourceSupplier;
        private final Supplier<Inventory> destinationSupplier;
        private final patchbukkit.itemstack.ItemStack movedItem;
        private final boolean sourceInitiated;
        @Nullable private Inventory source;
        @Nullable private Inventory destination;

        MoveItemEvent(
            Block sourceBlock, Supplier<Inventory> source, patchbukkit.itemstack.ItemStack item,
            Supplier<Inventory> destination, boolean sourceInitiated
        ) {
            super(null, item(item), null, sourceInitiated);
            this.sourceBlock = sourceBlock;
            this.movedItem = item;
            this.sourceSupplier = source;
            this.destinationSupplier = destination;
            this.sourceInitiated = sourceInitiated;
        }

        @Override
        public @NotNull Inventory getSource() {
            if (source == null) source = sourceSupplier.get();
            return source;
        }

        @Override
        public @NotNull Inventory getDestination() {
            if (destination == null) destination = destinationSupplier.get();
            return destination;
        }

        @Override
        public @NotNull Inventory getInitiator() {
            return sourceInitiated ? getSource() : getDestination();
        }

        /** Plugins can also change the item they got, it is the moved one. */
        @Nullable
        ItemStack changedItem() {
            if (!calledGetItem && !calledSetItem) return null;
            ItemStack item = getItem();
            return calledSetItem || !item.equals(item(movedItem)) ? item : null;
        }

        /** Droppers and crafters use the Bukkit class on Paper. */
        @Override
        public @NotNull String getEventName() {
            boolean hopper = !sourceInitiated || sourceBlock.getType() == Material.HOPPER;
            return (hopper ? PaperInventoryMoveItemEvent.class : org.bukkit.event.inventory.InventoryMoveItemEvent.class).getSimpleName();
        }
    }

    /** The inventory of the minecart {@code uuid} with the items it has now, or else of the block. */
    private static Inventory inventory(Block block, @Nullable UUID uuid, List<patchbukkit.itemstack.ItemStack> items) {
        if (uuid != null
                && PatchBukkitEventFactory.getEntityByUuid(uuid.getValue()) instanceof Entity entity
                && entity instanceof InventoryHolder holder) {
            if (((CraftEntity) entity).getHandle() instanceof Container container) {
                for (int slot = 0; slot < Math.min(items.size(), container.getContainerSize()); slot++) {
                    container.setItem(slot, InventoryBridge.protoToNms(items.get(slot)));
                }
            }
            return holder.getInventory();
        }
        return inventoryAt(block);
    }

    /** Like {@code HopperBlockEntity.getInventory}, with an empty inventory if the container is gone. */
    private static Inventory inventoryAt(Block block) {
        Container container = HopperBlockEntity.getContainerAt(level(block), position(block));
        return switch (container) {
            case null -> Bukkit.createInventory(null, InventoryType.HOPPER);
            case CompoundContainer chest -> new CraftInventoryDoubleChest(chest);
            case BlockEntity entity when entity.getOwner(false) instanceof InventoryHolder holder -> holder.getInventory();
            default -> container.getOwner() instanceof InventoryHolder holder
                ? holder.getInventory()
                : new CraftInventory(container);
        };
    }

    private static Item droppedItem(Block block, InventoryPickupItemEvent ev) {
        var stack = InventoryBridge.protoToNms(ev.getItem());
        if (entity(ev.hasItemUuid(), ev.getItemUuid()) instanceof Item item) {
            ((ItemEntity) ((CraftEntity) item).getHandle()).setItem(stack);
            return item;
        }
        return (Item) new ItemEntity(level(block), block.getX() + 0.5, block.getY() + 1, block.getZ() + 0.5, stack)
            .getBukkitEntity();
    }

    @Nullable
    private static CookingRecipe<?> cookingRecipe(String id) {
        return Bukkit.getRecipe(key(id)) instanceof CookingRecipe<?> recipe ? recipe : null;
    }

    private static NamespacedKey key(String id) {
        NamespacedKey key = NamespacedKey.fromString(id);
        return key != null ? key : NamespacedKey.minecraft("unknown");
    }

    /** The recipe of the items that are in the crafter now. */
    @Nullable
    private static CraftingRecipe crafterRecipe(Block block) {
        ServerLevel level = level(block);
        if (!(level.getBlockEntity(position(block)) instanceof CrafterBlockEntity crafter)) return null;
        return CrafterBlock.getPotentialResults(level, crafter.asCraftInput())
            .map(recipe -> recipe.toBukkitRecipe() instanceof CraftingRecipe crafting ? crafting : null)
            .orElse(null);
    }

    private static TreeType treeType(String species) {
        return switch (species) {
            case "Oak" -> TreeType.TREE;
            case "FancyOak" -> TreeType.BIG_TREE;
            case "Spruce" -> TreeType.REDWOOD;
            case "MegaSpruce" -> TreeType.MEGA_REDWOOD;
            case "Jungle" -> TreeType.SMALL_JUNGLE;
            case "MegaJungle" -> TreeType.JUNGLE;
            default -> TreeType.valueOf(constantName(species));
        };
    }

    /** {@code DarkOak} to {@code DARK_OAK}. */
    static String constantName(String camelCase) {
        return camelCase.replaceAll("(?<=[a-z])(?=[A-Z])", "_").toUpperCase(Locale.ROOT);
    }

    /** {@code DARK_OAK} to {@code DarkOak}. */
    static String camelCase(String constantName) {
        var name = new StringBuilder();
        for (String word : constantName.split("_")) {
            name.append(word.charAt(0)).append(word.substring(1).toLowerCase(Locale.ROOT));
        }
        return name.toString();
    }

    @Nullable
    private static Block block(UUID worldUuid, int x, int y, int z) {
        World world = PatchBukkitEventFactory.getWorld(worldUuid.getValue());
        return world == null ? null : world.getBlockAt(x, y, z);
    }

    @Nullable
    private static Entity entity(boolean known, UUID uuid) {
        return known ? PatchBukkitEventFactory.getEntityByUuid(uuid.getValue()) : null;
    }

    static ServerLevel level(Block block) {
        return ((CraftWorld) block.getWorld()).getHandle();
    }

    static BlockPos position(Block block) {
        return new BlockPos(block.getX(), block.getY(), block.getZ());
    }

    private static BlockPosition position(BlockState state) {
        return BlockPosition.newBuilder().setX(state.getX()).setY(state.getY()).setZ(state.getZ()).build();
    }

    /** A state that is not placed yet, as Paper hands it to plugins. */
    static BlockState changedState(Block block, int stateId) {
        CraftBlockState state = CraftBlockStates.getBlockState(level(block), position(block));
        state.setBlock(net.minecraft.world.level.block.Block.stateById(stateId));
        return state;
    }

    static List<BlockState> changedStates(World world, List<BlockChange> changes) {
        List<BlockState> states = new ArrayList<>(changes.size());
        for (BlockChange change : changes) {
            var pos = change.getPosition();
            states.add(changedState(world.getBlockAt(pos.getX(), pos.getY(), pos.getZ()), change.getStateId()));
        }
        return states;
    }

    static List<BlockChange> changes(List<BlockState> states) {
        return states.stream()
            .map(state -> BlockChange.newBuilder().setPosition(position(state)).setStateId(stateId(state)).build())
            .toList();
    }

    static int stateId(BlockState state) {
        return net.minecraft.world.level.block.Block.getId(((CraftBlockState) state).getHandle());
    }

    static ItemStack item(patchbukkit.itemstack.ItemStack item) {
        return CraftItemStack.asBukkitMirror(InventoryBridge.protoToNms(item));
    }

    /** An item no plugin changed goes back as it came, so it keeps what Paper could not read. */
    private static patchbukkit.itemstack.ItemStack proto(org.bukkit.event.Event event, int index, @Nullable ItemStack item) {
        List<patchbukkit.itemstack.ItemStack> items = ITEMS.getOrDefault(event, List.of());
        return index < items.size() && item(items.get(index)).equals(item) ? items.get(index) : proto(item);
    }

    private static patchbukkit.itemstack.ItemStack proto(@Nullable ItemStack item) {
        return InventoryBridge.nmsToProto(CraftItemStack.asNMSCopy(item));
    }
}
