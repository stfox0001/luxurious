package org.patchbukkit.events;

import com.google.protobuf.InvalidProtocolBufferException;
import net.kyori.adventure.text.Component;
import net.kyori.adventure.text.serializer.gson.GsonComponentSerializer;
import org.bukkit.Bukkit;
import org.bukkit.Location;
import org.bukkit.World;
import org.bukkit.block.Block;
import org.bukkit.entity.Entity;
import org.bukkit.entity.Player;
import org.bukkit.inventory.ItemStack;
import org.jetbrains.annotations.NotNull;
import org.jetbrains.annotations.Nullable;
import patchbukkit.common.UUID;
import patchbukkit.events.*;

import java.lang.reflect.Constructor;
import java.util.logging.Level;
import java.util.logging.Logger;

public class PatchBukkitEventFactory {
    private static final Logger LOGGER = Logger.getLogger("PatchBukkit");
    private static final java.util.Map<java.util.UUID, String> PRELOGIN_PLAYER_NAMES =
        new java.util.concurrent.ConcurrentHashMap<>();

    @Nullable
    public static org.bukkit.event.Event createEventFromBytes(byte[] data) {
        try {
            Event event = Event.parseFrom(data);
            return createEvent(event);
        } catch (InvalidProtocolBufferException e) {
            LOGGER.log(Level.SEVERE, "Failed to parse Event", e);
            return null;
        }
    }

    public static byte[] fireEventFromBytes(byte[] data, String pluginName) {
        Event protoEvent;
        try {
            protoEvent = Event.parseFrom(data);
        } catch (InvalidProtocolBufferException e) {
            LOGGER.log(Level.SEVERE, "Failed to parse Event", e);
            return FireEventResponse.newBuilder().setCancelled(false).build().toByteArray();
        }

        if (protoEvent.getDataCase() == Event.DataCase.PLAYER_PERMISSION_CHECK) {
            return handlePlayerPermissionCheck(protoEvent.getPlayerPermissionCheck());
        }
        // Not a Bukkit event: the transformers a listener set on an AsyncStructureGenerateEvent.
        if (protoEvent.getDataCase() == Event.DataCase.STRUCTURE_TRANSFORM) {
            return StructureTransformers.fire(protoEvent.getStructureTransform());
        }
        if (protoEvent.getDataCase() == Event.DataCase.PLAYER_CHAT) {
            var chat = protoEvent.getPlayerChat();
            Player player = getPlayer(chat.getPlayerUuid().getValue());
            return FireEventResponse.newBuilder()
                .setCancelled(player != null && org.patchbukkit.bootstrap.ChatBridge.chat(player, chat.getMessage()))
                .build()
                .toByteArray();
        }

        boolean isAsyncEvent = switch (protoEvent.getDataCase()) {
            case ASYNC_PLAYER_PRE_LOGIN -> true;
            default -> false;
        };

        if (isAsyncEvent) {
            Boolean prevThreadState = org.patchbukkit.bootstrap.HeadlessPaperServer.enterAsyncThread();
            try {
                org.bukkit.event.Event event = createEvent(protoEvent);
                if (event == null) {
                    return FireEventResponse.newBuilder().setCancelled(false).build().toByteArray();
                }
                dispatchEventListeners(event, pluginName);
                return toFireEventResponse(event);
            } finally {
                org.patchbukkit.bootstrap.HeadlessPaperServer.restoreThreadState(prevThreadState);
            }
        }

        synchronized (org.patchbukkit.bootstrap.SchedulerBridge.class) {
            Boolean prevThreadState = org.patchbukkit.bootstrap.HeadlessPaperServer.enterPrimaryThread();
            var blockEntities = MachineEvents.keepBlockEntities(protoEvent);
            org.bukkit.event.Event created = null;
            try {
                org.bukkit.event.Event event = createEvent(protoEvent);
                created = event;
                if (event == null) {
                    return FireEventResponse.newBuilder().setCancelled(false).build().toByteArray();
                }
                if (event.isAsynchronous()) {
                    org.patchbukkit.bootstrap.HeadlessPaperServer.markAsync();
                }
                if (event instanceof org.bukkit.event.block.BlockPlaceEvent bpe && protoEvent.hasBlockPlace()) {
                    org.patchbukkit.bootstrap.WorldBridge.showPlacedBlock(
                        bpe.getBlock(), protoEvent.getBlockPlace().getPlacedState());
                }
                Object original = changeablePart(event);
                dispatchEventListeners(event, pluginName);
                var following = PlayEvents.following(event, protoEvent);
                if (following != null) {
                    event = following;
                    dispatchEventListeners(event, pluginName);
                }
                if (event instanceof org.bukkit.event.entity.EntityDamageEvent damage && !damage.isCancelled()) {
                    damage.getEntity().setLastDamageCause(damage);
                }
                org.patchbukkit.bootstrap.EntityBridge.pushRemovedUnplaced();
                if (event instanceof org.bukkit.event.entity.PlayerDeathEvent pde && !pde.getKeepInventory()) {
                    org.patchbukkit.bootstrap.InventoryBridge.separateStacks(pde.getPlayer());
                }
                org.patchbukkit.bootstrap.NativeMenus.finishDrag(event);
                return toFireEventResponse(event, original);
            } finally {
                org.patchbukkit.bootstrap.NativeMenus.endEvent(created);
                org.patchbukkit.bootstrap.NativeMenus.flush();
                blockEntities.end();
                if (protoEvent.hasBlockPlace()) {
                    org.patchbukkit.bootstrap.WorldBridge.hidePlacedBlock();
                }
                org.patchbukkit.bootstrap.HeadlessPaperServer.restoreThreadState(prevThreadState);
            }
        }
    }

    /** {@code pumpkin:command.x} and {@code luxurious:command.x} are one permission of the server. */
    private static String otherCommandNode(String node) {
        if (node.startsWith("pumpkin:command.")) {
            String command = node.substring("pumpkin:command.".length());
            return "luxurious:command." + (command.equals("pumpkin") ? "luxurious" : command);
        }
        if (node.startsWith("luxurious:command.")) {
            String command = node.substring("luxurious:command.".length());
            return "pumpkin:command." + (command.equals("luxurious") ? "pumpkin" : command);
        }
        return node;
    }

    private static byte[] handlePlayerPermissionCheck(PlayerPermissionCheckEvent ev) {
        boolean result = ev.getResult();
        try {
            if (ev.hasPlayerUuid() && !ev.getPermission().isEmpty() && org.patchbukkit.bootstrap.HeadlessPaperServer.isBooted()) {
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player != null) {
                    String perm = ev.getPermission();
                    if (perm.startsWith("minecraft:")) {
                        result = org.patchbukkit.bootstrap.CommandBridge.hasVanillaPermission(player, perm, result);
                    } else if (!player.isPermissionSet(perm) && player.isPermissionSet(otherCommandNode(perm))) {
                        result = player.hasPermission(otherCommandNode(perm));
                    } else if (player.isPermissionSet(perm)
                            || (Bukkit.getPluginManager() != null && Bukkit.getPluginManager().getPermission(perm) != null)) {
                        result = player.hasPermission(perm);
                    }
                }
            }
        } catch (Throwable ignored) {}
        return FireEventResponse.newBuilder()
            .setCancelled(false)
            .setData(
                Event.newBuilder().setPlayerPermissionCheck(
                    PlayerPermissionCheckEvent.newBuilder()
                        .setPermission(ev.getPermission())
                        .setResult(result)
                )
            )
            .build()
            .toByteArray();
    }

    private static void dispatchEventListeners(org.bukkit.event.Event event, String pluginName) {
        if (!org.patchbukkit.bootstrap.HeadlessPaperServer.isBooted()) {
            return;
        }
        if (event instanceof com.destroystokyo.paper.event.server.ServerTickStartEvent) {
            org.patchbukkit.bootstrap.SchedulerBridge.onServerTick();
        }
        if (event instanceof org.bukkit.event.player.AsyncPlayerPreLoginEvent apple) {
            dispatchPaperPlayerConnectionValidateLoginEvent(apple, pluginName);
        } else if (event instanceof org.bukkit.event.player.PlayerPreLoginEvent pple) {
            dispatchPaperPlayerConnectionValidateLoginEvent(pple, pluginName);
        }
        if (event instanceof org.bukkit.event.entity.EntityPickupItemEvent pickup
                && EntityEvents.playerPickupCancelled(pickup, before -> callListeners(before, pluginName))) {
            // Paper fires no EntityPickupItemEvent after a cancelled player pickup event.
            pickup.setCancelled(true);
            return;
        }
        Runnable unhide = event instanceof org.bukkit.event.player.PlayerLoginEvent ple
            ? org.patchbukkit.network.VirtualChannelManager.getInstance().hideFromPlayerList(ple.getPlayer().getUniqueId())
            : null;
        try {
            callListeners(event, pluginName);
        } finally {
            if (unhide != null) unhide.run();
        }
        if (event instanceof org.bukkit.event.entity.PlayerDeathEvent death && !death.isCancelled()) {
            org.patchbukkit.bootstrap.MenuBridge.die(death.getEntity());
        }
        if (event instanceof org.bukkit.event.player.PlayerQuitEvent pqe) {
            org.patchbukkit.network.VirtualChannelManager.getInstance().removePlayer(pqe.getPlayer().getUniqueId());
        } else if (event instanceof org.bukkit.event.player.PlayerLoginEvent
                || event instanceof org.bukkit.event.player.PlayerJoinEvent
                || event instanceof com.destroystokyo.paper.event.server.ServerTickStartEvent) {
            org.patchbukkit.network.VirtualChannelManager.getInstance().refreshPacketInterceptionState();
        } else if (event instanceof org.bukkit.event.inventory.InventoryClickEvent ice) {
            if (ice.getWhoClicked() instanceof org.bukkit.craftbukkit.entity.CraftPlayer cp) {
                var handle = cp.getHandle();
                if (handle.containerMenu != handle.inventoryMenu && ice.isCancelled()) {
                    try {
                        handle.containerMenu.sendAllDataToRemote();
                    } catch (Throwable ignored) {}
                }
            }
        } else if (event instanceof org.bukkit.event.inventory.InventoryCloseEvent iclose) {
            if (iclose.getPlayer() instanceof org.bukkit.craftbukkit.entity.CraftPlayer cp) {
                var handle = cp.getHandle();
                if (handle.containerMenu != handle.inventoryMenu) {
                    handle.containerMenu = handle.inventoryMenu;
                }
            }
        }
    }

    private static void callListeners(org.bukkit.event.Event event, String pluginName) {
        for (org.bukkit.plugin.RegisteredListener listener : event.getHandlers().getRegisteredListeners()) {
            if (pluginName != null && !pluginName.isEmpty() && !listener.getPlugin().getName().equals(pluginName)) {
                continue;
            }
            if (!listener.getPlugin().isEnabled()) continue;
            try {
                listener.callEvent(event);
            } catch (Throwable ex) {
                LOGGER.log(Level.SEVERE, "Could not pass event " + event.getEventName() + " to " + listener.getPlugin().getName(), ex);
            }
        }
    }

    private static void dispatchPaperPlayerConnectionValidateLoginEvent(
        org.bukkit.event.player.AsyncPlayerPreLoginEvent apple,
        String pluginName
    ) {
        try {
            org.bukkit.plugin.RegisteredListener[] paperListeners =
                io.papermc.paper.event.connection.PlayerConnectionValidateLoginEvent.getHandlerList().getRegisteredListeners();
            if (paperListeners.length == 0) return;

            final java.net.InetSocketAddress socketAddress = new java.net.InetSocketAddress(apple.getAddress(), 0);
            final com.destroystokyo.paper.profile.PlayerProfile profile =
                new com.destroystokyo.paper.profile.CraftPlayerProfile(apple.getUniqueId(), apple.getName());

            io.papermc.paper.connection.PlayerLoginConnection conn =
                (io.papermc.paper.connection.PlayerLoginConnection) java.lang.reflect.Proxy.newProxyInstance(
                    io.papermc.paper.connection.PlayerLoginConnection.class.getClassLoader(),
                    new Class<?>[] { io.papermc.paper.connection.PlayerLoginConnection.class },
                    (proxy, method, args) -> {
                        String mName = method.getName();
                        return switch (mName) {
                            case "getAuthenticatedProfile", "getUnsafeProfile" -> profile;
                            case "getAddress", "getClientAddress", "getVirtualHost" -> socketAddress;
                            case "isConnected" -> true;
                            case "isTransferred" -> false;
                            case "retrieveCookie" -> java.util.concurrent.CompletableFuture.completedFuture(null);
                            case "disconnect" -> {
                                if (args != null && args.length > 0 && args[0] instanceof net.kyori.adventure.text.Component kick) {
                                    apple.disallow(org.bukkit.event.player.AsyncPlayerPreLoginEvent.Result.KICK_OTHER, kick);
                                }
                                yield null;
                            }
                            case "equals" -> proxy == args[0];
                            case "hashCode" -> System.identityHashCode(proxy);
                            case "toString" -> "PatchBukkitPlayerLoginConnection[" + apple.getName() + "/" + apple.getAddress() + "]";
                            default -> null;
                        };
                    }
                );

            io.papermc.paper.event.connection.PlayerConnectionValidateLoginEvent validateEvent =
                new io.papermc.paper.event.connection.PlayerConnectionValidateLoginEvent(
                    conn,
                    null
                );

            for (org.bukkit.plugin.RegisteredListener listener : paperListeners) {
                if (pluginName != null && !pluginName.isEmpty() && !listener.getPlugin().getName().equals(pluginName)) {
                    continue;
                }
                if (!listener.getPlugin().isEnabled()) continue;
                try {
                    listener.callEvent(validateEvent);
                } catch (Throwable ex) {
                    LOGGER.log(Level.SEVERE, "Could not pass event PlayerConnectionValidateLoginEvent to " + listener.getPlugin().getName(), ex);
                }
            }

            if (!validateEvent.isAllowed()) {
                net.kyori.adventure.text.Component kick = validateEvent.getKickMessage();
                apple.disallow(
                    org.bukkit.event.player.AsyncPlayerPreLoginEvent.Result.KICK_OTHER,
                    kick != null ? kick : net.kyori.adventure.text.Component.text("Disconnected")
                );
            }
        } catch (Throwable t) {
            LOGGER.log(Level.FINE, "Failed to dispatch Paper PlayerConnectionValidateLoginEvent", t);
        }
    }

    private static void dispatchPaperPlayerConnectionValidateLoginEvent(
        org.bukkit.event.player.PlayerPreLoginEvent pple,
        String pluginName
    ) {
        try {
            org.bukkit.plugin.RegisteredListener[] paperListeners =
                io.papermc.paper.event.connection.PlayerConnectionValidateLoginEvent.getHandlerList().getRegisteredListeners();
            if (paperListeners.length == 0) return;

            final java.net.InetSocketAddress socketAddress = new java.net.InetSocketAddress(pple.getAddress(), 0);
            final com.destroystokyo.paper.profile.PlayerProfile profile =
                new com.destroystokyo.paper.profile.CraftPlayerProfile(pple.getUniqueId(), pple.getName());

            io.papermc.paper.connection.PlayerLoginConnection conn =
                (io.papermc.paper.connection.PlayerLoginConnection) java.lang.reflect.Proxy.newProxyInstance(
                    io.papermc.paper.connection.PlayerLoginConnection.class.getClassLoader(),
                    new Class<?>[] { io.papermc.paper.connection.PlayerLoginConnection.class },
                    (proxy, method, args) -> {
                        String mName = method.getName();
                        return switch (mName) {
                            case "getAuthenticatedProfile", "getUnsafeProfile" -> profile;
                            case "getAddress", "getClientAddress", "getVirtualHost" -> socketAddress;
                            case "isConnected" -> true;
                            case "isTransferred" -> false;
                            case "retrieveCookie" -> java.util.concurrent.CompletableFuture.completedFuture(null);
                            case "disconnect" -> {
                                if (args != null && args.length > 0 && args[0] instanceof net.kyori.adventure.text.Component kick) {
                                    pple.disallow(
                                        org.bukkit.event.player.PlayerPreLoginEvent.Result.KICK_OTHER,
                                        net.kyori.adventure.text.serializer.plain.PlainTextComponentSerializer.plainText().serialize(kick)
                                    );
                                }
                                yield null;
                            }
                            case "equals" -> proxy == args[0];
                            case "hashCode" -> System.identityHashCode(proxy);
                            case "toString" -> "PatchBukkitPlayerLoginConnection[" + pple.getName() + "/" + pple.getAddress() + "]";
                            default -> null;
                        };
                    }
                );

            io.papermc.paper.event.connection.PlayerConnectionValidateLoginEvent validateEvent =
                new io.papermc.paper.event.connection.PlayerConnectionValidateLoginEvent(
                    conn,
                    null
                );

            for (org.bukkit.plugin.RegisteredListener listener : paperListeners) {
                if (pluginName != null && !pluginName.isEmpty() && !listener.getPlugin().getName().equals(pluginName)) {
                    continue;
                }
                if (!listener.getPlugin().isEnabled()) continue;
                try {
                    listener.callEvent(validateEvent);
                } catch (Throwable ex) {
                    LOGGER.log(Level.SEVERE, "Could not pass event PlayerConnectionValidateLoginEvent to " + listener.getPlugin().getName(), ex);
                }
            }

            if (!validateEvent.isAllowed()) {
                net.kyori.adventure.text.Component kick = validateEvent.getKickMessage();
                String msg = kick != null
                    ? net.kyori.adventure.text.serializer.plain.PlainTextComponentSerializer.plainText().serialize(kick)
                    : "Login rejected by server";
                pple.disallow(org.bukkit.event.player.PlayerPreLoginEvent.Result.KICK_OTHER, msg);
            }
        } catch (Throwable t) {
            LOGGER.log(Level.FINE, "Failed to dispatch Paper PlayerConnectionValidateLoginEvent", t);
        }
    }

    @Nullable
    public static org.bukkit.event.Event createEvent(@NotNull Event event) {
        try {
            Event.DataCase dataCase = event.getDataCase();

            return switch (dataCase) {
            // Paper ChunkGenerator.tryGenerateStructure, on a generation thread: the start's bounding box and chunk.
            case ASYNC_STRUCTURE_SPAWN -> {
                var ev = event.getAsyncStructureSpawn();
                World w = ev.hasWorldUuid() ? getWorld(ev.getWorldUuid().getValue()) : null;
                org.bukkit.generator.structure.Structure structure = bukkitStructure(ev.getStructureName());
                if (w == null || structure == null) {
                    yield null;
                }
                var spawn = new org.bukkit.event.world.AsyncStructureSpawnEvent(
                    w, structure, bukkitBox(ev.getBoundingBox()), ev.getChunkX(), ev.getChunkZ());
                // One event object across priorities: a cancel of an earlier Pumpkin plugin is seen.
                spawn.setCancelled(ev.getCancelled());
                yield spawn;
            }
            // Paper CraftStructureTransformer (StructureStart.placeInChunk): the area the pieces are placed in. The
            // block and entity transformers plugins set are kept under a token (toFireEventResponse) and run by
            // StructureTransformers over what the pieces placed.
            case ASYNC_STRUCTURE_GENERATE -> {
                var ev = event.getAsyncStructureGenerate();
                World w = ev.hasWorldUuid() ? getWorld(ev.getWorldUuid().getValue()) : null;
                org.bukkit.generator.structure.Structure structure = bukkitStructure(ev.getStructureName());
                org.bukkit.event.world.AsyncStructureGenerateEvent.Cause cause;
                try {
                    cause = org.bukkit.event.world.AsyncStructureGenerateEvent.Cause.valueOf(ev.getCause());
                } catch (IllegalArgumentException unknown) {
                    cause = null;
                }
                yield w == null || structure == null || cause == null ? null
                    : new org.bukkit.event.world.AsyncStructureGenerateEvent(
                        w, ev.getIsAsync(), cause, structure, bukkitBox(ev.getBoundingBox()), ev.getChunkX(), ev.getChunkZ());
            }
            case CHUNK_POPULATE -> {
                var ev = event.getChunkPopulate();
                // Paper fires it for the chunk's own world; never fall back to the default world.
                World w = ev.hasWorldUuid() ? getWorld(ev.getWorldUuid().getValue()) : null;
                yield w == null ? null : new org.bukkit.event.world.ChunkPopulateEvent(w.getChunkAt(ev.getChunkX(), ev.getChunkZ()));
            }
            case GENERIC_GAME -> {
                var ev = event.getGenericGame();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                var key = org.bukkit.NamespacedKey.fromString(ev.getEventKey());
                org.bukkit.GameEvent gameEvent = key == null ? null : org.bukkit.Registry.GAME_EVENT.get(key);
                if (w == null || gameEvent == null) yield null;
                yield new org.bukkit.event.world.GenericGameEvent(
                    gameEvent,
                    new Location(w, Math.floor(ev.getPosX()), Math.floor(ev.getPosY()), Math.floor(ev.getPosZ())),
                    null, gameEvent.getRange(), !Bukkit.isPrimaryThread());
            }
            case LIGHTNING_STRIKE -> {
                var ev = event.getLightningStrike();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                yield w == null ? null : EntityEvents.lightning(w, ev);
            }
            case LOOT_GENERATE -> lootGenerate(event.getLootGenerate());
            case PORTAL_CREATE -> MachineEvents.create(event);
            case SPAWN_CHANGE -> {
                var ev = event.getSpawnChange();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                yield new org.bukkit.event.world.SpawnChangeEvent(w, new Location(
                    w, ev.getPreviousPositionX(), ev.getPreviousPositionY(), ev.getPreviousPositionZ(),
                    ev.getPreviousYaw(), ev.getPreviousPitch()));
            }
            case STRUCTURE_GROW -> MachineEvents.create(event);
            case TIME_SKIP -> {
                var ev = event.getTimeSkip();
                // Paper: CraftEventFactory.createTimeSkipEvent for /time, in the command source's world
                // (time.affects-all-worlds is false by default, so it is a TimeSkipEvent, not a ClockTimeSkipEvent).
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                yield w == null ? null : new org.bukkit.event.world.TimeSkipEvent(
                    w, org.bukkit.event.world.ClockTimeSkipEvent.SkipReason.COMMAND, ev.getSkipAmount());
            }
            case WEATHER_CHANGE -> {
                var ev = event.getWeatherChange();
                World w = ev.hasWorldUuid() ? getWorld(ev.getWorldUuid().getValue()) : (Bukkit.getWorlds().isEmpty() ? null : Bukkit.getWorlds().get(0));
                if (w == null) yield null;
                yield new org.bukkit.event.weather.WeatherChangeEvent(w, ev.getToWeatherState(), org.bukkit.event.weather.WeatherChangeEvent.Cause.PLUGIN);
            }
            case THUNDER_CHANGE -> {
                var ev = event.getThunderChange();
                World w = ev.hasWorldUuid() ? getWorld(ev.getWorldUuid().getValue()) : (Bukkit.getWorlds().isEmpty() ? null : Bukkit.getWorlds().get(0));
                if (w == null) yield null;
                yield new org.bukkit.event.weather.ThunderChangeEvent(w, ev.getToThunderState(), org.bukkit.event.weather.ThunderChangeEvent.Cause.PLUGIN);
            }
            case WORLD_INIT -> {
                var ev = event.getWorldInit();
                World w = ev.hasWorldUuid() ? getWorld(ev.getWorldUuid().getValue()) : (Bukkit.getWorlds().isEmpty() ? null : Bukkit.getWorlds().get(0));
                if (w == null) yield null;
                yield new org.bukkit.event.world.WorldInitEvent(w);
            }
            case WORLD_LOAD -> {
                var ev = event.getWorldLoad();
                World w = ev.hasWorldUuid() ? getWorld(ev.getWorldUuid().getValue()) : (Bukkit.getWorlds().isEmpty() ? null : Bukkit.getWorlds().get(0));
                if (w == null) yield null;
                yield new org.bukkit.event.world.WorldLoadEvent(w);
            }
            case WORLD_UNLOAD -> {
                var ev = event.getWorldUnload();
                World w = ev.hasWorldUuid() ? getWorld(ev.getWorldUuid().getValue()) : (Bukkit.getWorlds().isEmpty() ? null : Bukkit.getWorlds().get(0));
                if (w == null) yield null;
                yield new org.bukkit.event.world.WorldUnloadEvent(w);
            }
            case WORLD_SAVE -> {
                var ev = event.getWorldSave();
                World w = !ev.getWorldName().isEmpty() ? Bukkit.getWorld(ev.getWorldName()) : null;
                if (w == null && !Bukkit.getWorlds().isEmpty()) w = Bukkit.getWorlds().get(0);
                if (w == null) yield null;
                yield new org.bukkit.event.world.WorldSaveEvent(w);
            }
            case SERVER_LIST_PING -> {
                var ev = event.getServerListPing();
                Component motd = ev.getMotd().isEmpty() ? Component.empty() : parseJsonOrPlain(ev.getMotd());
                String version = "1.21.4";
                int protocolVersion = 0;
                try {
                    if (Bukkit.getServer() != null) {
                        version = Bukkit.getMinecraftVersion();
                        protocolVersion = Bukkit.getUnsafe().getProtocolVersion();
                    }
                } catch (Throwable ignored) {
                }
                yield new PatchBukkitServerListPingEvent(
                    new PatchBukkitStatusClient(
                        new java.net.InetSocketAddress(java.net.InetAddress.getLoopbackAddress(), 0),
                        protocolVersion
                    ),
                    motd,
                    ev.getNumPlayers(),
                    ev.getMaxPlayers(),
                    version,
                    protocolVersion,
                    null
                );
            }
            case MAP_INITIALIZE -> org.patchbukkit.bootstrap.MapBridge.initialize(event.getMapInitialize().getMapId());
            case PACKET_RECEIVED -> {
                var ev = event.getPacketReceived();
                if (ev.hasPlayerUuid()) {
                    java.util.UUID uuid = java.util.UUID.fromString(ev.getPlayerUuid().getValue());
                    org.patchbukkit.network.VirtualChannelManager.getInstance().handlePacketReceived(uuid, ev.getPacketId(), ev.getPayload().toByteArray());
                }
                yield null;
            }
            case PACKET_SENT -> {
                var ev = event.getPacketSent();
                if (ev.hasPlayerUuid()) {
                    java.util.UUID uuid = java.util.UUID.fromString(ev.getPlayerUuid().getValue());
                    org.patchbukkit.network.VirtualChannelManager.getInstance().handlePacketSent(uuid, ev.getPacketId(), ev.getPayload().toByteArray());
                }
                yield null;
            }
            case PLUGIN_DISABLE -> {
                var ev = event.getPluginDisable();
                var plugin = Bukkit.getPluginManager().getPlugin(ev.getPluginName());
                yield plugin != null ? new org.bukkit.event.server.PluginDisableEvent(plugin) : null;
            }
            case PLUGIN_ENABLE -> {
                var ev = event.getPluginEnable();
                var plugin = Bukkit.getPluginManager().getPlugin(ev.getPluginName());
                yield plugin != null ? new org.bukkit.event.server.PluginEnableEvent(plugin) : null;
            }
            case REMOTE_SERVER_COMMAND -> new org.bukkit.event.server.RemoteServerCommandEvent(
                Bukkit.getConsoleSender(), event.getRemoteServerCommand().getCommand());
            case SERVER_BROADCAST -> {
                var ev = event.getServerBroadcast();
                java.util.Set<org.bukkit.command.CommandSender> recipients = new java.util.HashSet<>(Bukkit.getOnlinePlayers());
                recipients.add(Bukkit.getConsoleSender());
                yield new org.bukkit.event.server.BroadcastMessageEvent(false, parseJsonOrPlain(ev.getMessage()), recipients);
            }
            case SERVER_COMMAND -> {
                var ev = event.getServerCommand();
                // Paper gives a command block or command block minecart as the sender, never the console.
                org.bukkit.command.CommandSender sender = ev.hasCommandBlock()
                    ? org.patchbukkit.bootstrap.CommandBridge.commandBlockSender(ev.getCommandBlock())
                    : Bukkit.getConsoleSender();
                yield sender == null ? null : new org.bukkit.event.server.ServerCommandEvent(sender, ev.getCommand());
            }
            case SERVER_LOAD -> {
                var ev = event.getServerLoad();
                org.bukkit.event.server.ServerLoadEvent.LoadType loadType =
                    ev.getLoadType().toUpperCase().contains("RELOAD")
                        ? org.bukkit.event.server.ServerLoadEvent.LoadType.RELOAD
                        : org.bukkit.event.server.ServerLoadEvent.LoadType.STARTUP;
                yield new org.bukkit.event.server.ServerLoadEvent(loadType);
            }
            case SERVER_TICK_END -> {
                var ev = event.getServerTickEnd();
                double durationMs = ev.getDurationNanos() / 1_000_000.0;
                yield new com.destroystokyo.paper.event.server.ServerTickEndEvent(
                    (int) ev.getTick(),
                    durationMs,
                    50_000_000L - ev.getDurationNanos()
                );
            }
            case SERVER_TICK_START -> {
                var ev = event.getServerTickStart();
                yield new com.destroystokyo.paper.event.server.ServerTickStartEvent((int) ev.getTick());
            }
            // Paper's SimpleServicesManager (the one this server runs) fires these itself when a Bukkit plugin
            // registers a service. A Pumpkin service has no RegisteredServiceProvider, so no second copy.
            case SERVICE_REGISTER, SERVICE_UNREGISTER -> null;
            case TAB_COMPLETE -> {
                var ev = event.getTabComplete();
                org.bukkit.command.CommandSender sender = ev.hasPlayerUuid()
                    ? getPlayer(ev.getPlayerUuid().getValue())
                    : null;
                if (sender == null) sender = Bukkit.getConsoleSender();
                yield new org.bukkit.event.server.TabCompleteEvent(
                    sender,
                    ev.getBuffer(),
                    new java.util.ArrayList<>(ev.getCompletionsList())
                );
            }
            case BREW -> MachineEvents.create(event);
            case BREWING_STAND_FUEL -> MachineEvents.create(event);
            case FURNACE_BURN -> MachineEvents.create(event);
            case FURNACE_EXTRACT -> MachineEvents.create(event);
            case FURNACE_SMELT -> MachineEvents.create(event);
            case FURNACE_START_SMELT -> MachineEvents.create(event);
            case HOPPER_INVENTORY_SEARCH -> MachineEvents.create(event);
            case INVENTORY_CREATIVE -> {
                var ev = event.getInventoryCreative();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                org.bukkit.inventory.InventoryView view = player.getOpenInventory();
                int slot = ev.getSlot();
                org.bukkit.event.inventory.InventoryType.SlotType slotType =
                    slot < 0 ? org.bukkit.event.inventory.InventoryType.SlotType.OUTSIDE : view.getSlotType(slot);
                org.bukkit.Material mat = org.bukkit.Material.matchMaterial(ev.getItemId());
                ItemStack cursor = (mat != null && ev.getItemCount() > 0)
                    ? new ItemStack(mat, ev.getItemCount())
                    : new ItemStack(org.bukkit.Material.AIR);
                yield new org.bukkit.event.inventory.InventoryCreativeEvent(view, slotType, slot, cursor);
            }
            case INVENTORY_MOVE_ITEM -> MachineEvents.create(event);
            case INVENTORY_OPEN -> {
                var ev = event.getInventoryOpen();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                org.patchbukkit.bootstrap.MenuBridge.close(player, org.bukkit.event.inventory.InventoryCloseEvent.Reason.OPEN_NEW);
                var open = new org.bukkit.event.inventory.InventoryOpenEvent(player.getOpenInventory());
                // Paper opens the new menu only after the event: until then getOpenInventory() is the player's own.
                org.patchbukkit.bootstrap.NativeMenus.beginOpening(player);
                yield open;
            }
            case INVENTORY_PICKUP_ITEM -> MachineEvents.create(event);
            case TRADE_SELECT -> {
                var ev = event.getTradeSelect();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                // Paper: CraftEventFactory.callTradeSelectEvent, only while a merchant menu is open.
                yield player != null && player.getOpenInventory() instanceof org.bukkit.inventory.view.MerchantView view
                    ? new org.bukkit.event.inventory.TradeSelectEvent(view, ev.getSlotIndex())
                    : null;
            }
            case BLOCK_BREAK -> {
                var ev = event.getBlockBreak();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                Block b = player.getWorld().getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                var bbe = new org.bukkit.event.block.BlockBreakEvent(b, player);
                bbe.setExpToDrop(ev.getExp());
                bbe.setDropItems(ev.getDrop());
                yield bbe;
            }
            case BLOCK_BRUSH -> null;
            case BLOCK_BURN -> {
                var ev = event.getBlockBurn();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                yield new org.bukkit.event.block.BlockBurnEvent(
                    w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()),
                    blockAt(w, ev.getIgnitingPos())
                );
            }
            case BLOCK_CAN_BUILD -> {
                var ev = event.getBlockCanBuild();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                org.bukkit.Material mat = org.bukkit.Material.matchMaterial(ev.getBlockToBuild());
                if (mat == null || !mat.isBlock()) mat = org.bukkit.Material.STONE;
                yield new org.bukkit.event.block.BlockCanBuildEvent(
                    blockAt(player.getWorld(), ev.getPosition()), player, Bukkit.createBlockData(mat), ev.getBuildable());
            }
            case BLOCK_COOK -> MachineEvents.create(event);
            case BLOCK_DAMAGE_ABORT -> {
                var ev = event.getBlockDamageAbort();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                yield new org.bukkit.event.block.BlockDamageAbortEvent(
                    player, player.getWorld().getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()),
                    player.getInventory().getItemInMainHand());
            }
            case BLOCK_DISPENSE -> MachineEvents.create(event);
            case BLOCK_DISPENSE_ARMOR -> MachineEvents.create(event);
            case BLOCK_EXP -> {
                var ev = event.getBlockExp();
                World w = ev.hasWorldUuid() ? getWorld(ev.getWorldUuid().getValue()) : defaultWorld();
                if (w == null) yield null;
                Block b = w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield new org.bukkit.event.block.BlockExpEvent(b, ev.getExp());
            }
            case BLOCK_EXPLODE -> {
                var ev = event.getBlockExplode();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                Block b = w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield new org.bukkit.event.block.BlockExplodeEvent(
                    b,
                    b.getState(),
                    blocksAt(w, ev.getBlocksList()),
                    ev.getYieldRate(),
                    explosionResult(ev.getTriggersBlocks(), ev.getDropDecay())
                );
            }
            case BLOCK_FADE -> {
                var ev = event.getBlockFade();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                Block b = w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield new org.bukkit.event.block.BlockFadeEvent(b, changedState(b, ev.getNewState()));
            }
            case BLOCK_FERTILIZE -> MachineEvents.create(event);
            case BLOCK_FORM -> {
                var ev = event.getBlockForm();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                Block b = w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield new org.bukkit.event.block.BlockFormEvent(b, changedState(b, ev.getNewState()));
            }
            case BLOCK_FROM_TO -> {
                var ev = event.getBlockFromTo();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                Block from = w.getBlockAt(ev.getFromPosX(), ev.getFromPosY(), ev.getFromPosZ());
                Block to = w.getBlockAt(ev.getToPosX(), ev.getToPosY(), ev.getToPosZ());
                org.bukkit.block.BlockFace face = from.getFace(to);
                yield face == null
                    ? new org.bukkit.event.block.BlockFromToEvent(from, to)
                    : new org.bukkit.event.block.BlockFromToEvent(from, face);
            }
            case BLOCK_GROW -> {
                var ev = event.getBlockGrow();
                World w = ev.hasWorldUuid() ? getWorld(ev.getWorldUuid().getValue()) : defaultWorld();
                if (w == null) yield null;
                Block b = w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield new org.bukkit.event.block.BlockGrowEvent(b, changedState(b, ev.getNewState()));
            }
            case BLOCK_IGNITE -> {
                var ev = event.getBlockIgnite();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                var cause = switch (ev.getCause()) {
                    case "Lava" -> org.bukkit.event.block.BlockIgniteEvent.IgniteCause.LAVA;
                    case "Spread" -> org.bukkit.event.block.BlockIgniteEvent.IgniteCause.SPREAD;
                    case "Lightning" -> org.bukkit.event.block.BlockIgniteEvent.IgniteCause.LIGHTNING;
                    case "Fireball" -> org.bukkit.event.block.BlockIgniteEvent.IgniteCause.FIREBALL;
                    case "Explosion" -> org.bukkit.event.block.BlockIgniteEvent.IgniteCause.EXPLOSION;
                    default -> org.bukkit.event.block.BlockIgniteEvent.IgniteCause.FLINT_AND_STEEL;
                };
                yield new org.bukkit.event.block.BlockIgniteEvent(
                    w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()),
                    cause,
                    ev.getEntityId() != 0 ? getEntity(ev.getEntityId()) : null,
                    ev.hasIgnitingPosition() ? blockAt(w, ev.getIgnitingPosition()) : null
                );
            }
            case BLOCK_PHYSICS -> {
                var ev = event.getBlockPhysics();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                yield new org.bukkit.event.block.BlockPhysicsEvent(
                    w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()),
                    net.minecraft.world.level.block.Block.stateById(ev.getState()).asBlockData(),
                    w.getBlockAt(ev.getChangedPosX(), ev.getChangedPosY(), ev.getChangedPosZ())
                );
            }
            case BLOCK_PISTON_EXTEND -> {
                var ev = event.getBlockPistonExtend();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                yield new org.bukkit.event.block.BlockPistonExtendEvent(
                    w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()),
                    java.util.Collections.unmodifiableList(blocksAt(w, ev.getBlocksList())),
                    blockFace(ev.getDirection())
                );
            }
            case BLOCK_PISTON_RETRACT -> {
                var ev = event.getBlockPistonRetract();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                yield new org.bukkit.event.block.BlockPistonRetractEvent(
                    w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()),
                    java.util.Collections.unmodifiableList(blocksAt(w, ev.getBlocksList())),
                    blockFace(ev.getDirection())
                );
            }
            case BLOCK_PLACE -> {
                var ev = event.getBlockPlace();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                Block b = player.getWorld().getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                var hand = hand(ev.getOffHand());
                Block second = PlayEvents.secondHalf(b, ev.getPlacedState());
                if (second != null) {
                    yield new org.bukkit.event.block.BlockMultiPlaceEvent(
                        java.util.List.of(b.getState(), second.getState()),
                        blockAt(player.getWorld(), ev.getAgainstPosition()),
                        player.getInventory().getItem(hand),
                        player,
                        ev.getCanBuild(),
                        hand
                    );
                }
                yield new org.bukkit.event.block.BlockPlaceEvent(
                    b,
                    b.getState(),
                    blockAt(player.getWorld(), ev.getAgainstPosition()),
                    player.getInventory().getItem(hand),
                    player,
                    ev.getCanBuild(),
                    hand
                );
            }
            case BLOCK_RECEIVE_GAME -> {
                var ev = event.getBlockReceiveGame();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                var gameEvent = org.bukkit.Registry.GAME_EVENT.get(org.bukkit.NamespacedKey.fromString(ev.getGameEvent()));
                if (w == null || gameEvent == null) yield null;
                var received = new org.bukkit.event.block.BlockReceiveGameEvent(
                    gameEvent, w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()),
                    ev.hasSourceEntityUuid() ? getEntityByUuid(ev.getSourceEntityUuid().getValue()) : null);
                received.setCancelled(ev.getRefused());
                yield received;
            }
            case BLOCK_REDSTONE -> {
                var ev = event.getBlockRedstone();
                World w = ev.hasWorldUuid() ? getWorld(ev.getWorldUuid().getValue()) : defaultWorld();
                if (w == null) yield null;
                Block b = w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield new org.bukkit.event.block.BlockRedstoneEvent(b, ev.getOldCurrent(), ev.getNewCurrent());
            }
            case BLOCK_SPREAD -> {
                var ev = event.getBlockSpread();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                Block target = w.getBlockAt(ev.getTargetPosX(), ev.getTargetPosY(), ev.getTargetPosZ());
                yield new org.bukkit.event.block.BlockSpreadEvent(
                    target,
                    w.getBlockAt(ev.getSourcePosX(), ev.getSourcePosY(), ev.getSourcePosZ()),
                    changedState(target, ev.getNewState())
                );
            }
            case BREWING_START -> MachineEvents.create(event);
            case CAMPFIRE_START -> MachineEvents.create(event);
            case CAULDRON_LEVEL_CHANGE -> MachineEvents.create(event);
            case CRAFTER_CRAFT -> MachineEvents.create(event);
            case ENTITY_BLOCK_FORM -> MachineEvents.create(event);
            // Paper never fires the base class itself, only FurnaceStartSmeltEvent, BrewingStartEvent and
            // CampfireStartEvent, which have their own cases.
            case INVENTORY_BLOCK_START -> null;
            case LEAVES_DECAY -> {
                var ev = event.getLeavesDecay();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                yield new org.bukkit.event.block.LeavesDecayEvent(
                    w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()));
            }
            case MOISTURE_CHANGE -> {
                var ev = event.getMoistureChange();
                World w = ev.hasWorldUuid() ? getWorld(ev.getWorldUuid().getValue()) : defaultWorld();
                if (w == null) yield null;
                Block b = w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                org.bukkit.block.BlockState newState = b.getState();
                if (newState.getBlockData() instanceof org.bukkit.block.data.type.Farmland farmland) {
                    farmland.setMoisture(Math.max(0, Math.min(farmland.getMaximumMoisture(), ev.getNewMoisture())));
                    newState.setBlockData(farmland);
                }
                yield new org.bukkit.event.block.MoistureChangeEvent(b, newState);
            }
            case NOTE_PLAY -> MachineEvents.create(event);
            case SCULK_BLOOM -> {
                var ev = event.getSculkBloom();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                yield new org.bukkit.event.block.SculkBloomEvent(w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()), ev.getCharge());
            }
            case SIGN_CHANGE -> {
                var ev = event.getSignChange();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                Block b = player.getWorld().getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield new org.bukkit.event.block.SignChangeEvent(b, player, ev.getLinesList().toArray(new String[0]));
            }
            case SPONGE_ABSORB -> MachineEvents.create(event);
            case TNT_PRIME -> {
                var ev = event.getTntPrime();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                var primer = ev.getPrimingEntityId() != 0 ? getEntity(ev.getPrimingEntityId()) : null;
                if (ev.getLegacyPaperEvent()) {
                    // Paper FireBlock.checkBurnOut fires this deprecated event after the Bukkit one.
                    yield new com.destroystokyo.paper.event.block.TNTPrimeEvent(
                        w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()),
                        com.destroystokyo.paper.event.block.TNTPrimeEvent.PrimeReason.valueOf(ev.getPrimeReason()),
                        primer
                    );
                }
                yield new org.bukkit.event.block.TNTPrimeEvent(
                    w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()),
                    org.bukkit.event.block.TNTPrimeEvent.PrimeCause.valueOf(ev.getPrimeReason()),
                    primer,
                    ev.hasPrimingBlock()
                        ? w.getBlockAt(ev.getPrimingBlock().getX(), ev.getPrimingBlock().getY(), ev.getPrimingBlock().getZ())
                        : null
                );
            }
            case DIALOG_CLEAR -> null;
            case DIALOG_CLICK_ACTION -> null;
            case DIALOG_SHOW -> null;
            case ASYNC_PLAYER_PRE_LOGIN -> {
                var ev = event.getAsyncPlayerPreLogin();
                java.util.UUID uuid = java.util.UUID.fromString(ev.getPlayerUuid().getValue());
                String name = ev.getPlayerName().isEmpty() ? "Player" : ev.getPlayerName();
                PRELOGIN_PLAYER_NAMES.put(uuid, name);
                java.net.InetAddress addr = org.patchbukkit.bridge.BridgeUtils.convertAddress(ev.getIpAddress());
                yield new org.bukkit.event.player.AsyncPlayerPreLoginEvent(name, addr, uuid);
            }
            case BEDROCK_FORM_RESPONSE -> null;
            case PLAYER_FISH -> {
                var ev = event.getPlayerFish();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                yield player == null ? null : EntityEvents.fish(player, ev);
            }
            case INVENTORY_CLOSE -> {
                var ev = event.getInventoryClose();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                var reason = org.patchbukkit.bootstrap.MenuBridge.closeReason(
                    player, org.bukkit.event.inventory.InventoryCloseEvent.Reason.valueOf(ev.getReason()));
                if (org.patchbukkit.bootstrap.MenuBridge.close(player, reason)) yield null;
                yield new org.bukkit.event.inventory.InventoryCloseEvent(player.getOpenInventory(), reason);
            }
            case INVENTORY_CLICK -> {
                var ev = event.getInventoryClick();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                if (ev.getPluginWindow()) {
                    org.patchbukkit.bootstrap.MenuBridge.click(player, ev);
                    yield null;
                }
                yield org.patchbukkit.bootstrap.NativeMenus.click(player, ev, () -> pumpkinClick(player, ev));
            }
            case PLAYER_ITEM_HELD -> {
                var ev = event.getPlayerItemHeld();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                yield new org.bukkit.event.player.PlayerItemHeldEvent(player, ev.getPreviousSlot(), ev.getNewSlot());
            }
            case PLAYER_ADVANCEMENT_DONE -> {
                var ev = event.getPlayerAdvancementDone();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                yield player == null ? null : AdvancementEvents.done(player, ev.getAdvancementId());
            }
            case PLAYER_ANIMATION -> {
                var ev = event.getPlayerAnimation();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                org.bukkit.inventory.EquipmentSlot hand =
                    ev.getAnimationType().toUpperCase().contains("OFF")
                        ? org.bukkit.inventory.EquipmentSlot.OFF_HAND
                        : org.bukkit.inventory.EquipmentSlot.HAND;
                // PlayerArmSwingEvent extends PlayerAnimationEvent and shares its HandlerList,
                // so dispatching it directly invokes both PlayerAnimationEvent and PlayerArmSwingEvent
                // listeners once without double-firing.
                yield new io.papermc.paper.event.player.PlayerArmSwingEvent(player, hand);
            }
            case PLAYER_ARMOR_STAND_MANIPULATE -> {
                var ev = event.getPlayerArmorStandManipulate();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null || !(getEntity(ev.getArmorStandId()) instanceof org.bukkit.entity.ArmorStand stand)) yield null;
                org.bukkit.inventory.EquipmentSlot slot = org.bukkit.craftbukkit.CraftEquipmentSlot.getSlot(
                    net.minecraft.world.entity.EquipmentSlot.VALUES.get(ev.getSlot()));
                org.bukkit.inventory.EquipmentSlot hand = hand(ev.getOffHand());
                yield new org.bukkit.event.player.PlayerArmorStandManipulateEvent(
                    player, stand, player.getInventory().getItem(hand), stand.getEquipment().getItem(slot), slot, hand);
            }
            case PLAYER_BUCKET_EMPTY -> {
                var ev = event.getPlayerBucketEmpty();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                yield new org.bukkit.event.player.PlayerBucketEmptyEvent(
                    player,
                    player.getWorld().getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()),
                    blockAt(player.getWorld(), ev.getClickedPosition()),
                    blockFace(ev.getFace()),
                    org.bukkit.Material.matchMaterial(ev.getBucket()),
                    itemStack(ev.getItemStack()),
                    hand(ev.getOffHand())
                );
            }
            case PLAYER_BUCKET_FILL -> {
                var ev = event.getPlayerBucketFill();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                Block b = player.getWorld().getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield new org.bukkit.event.player.PlayerBucketFillEvent(
                    player, b, b, blockFace(ev.getFace()), org.bukkit.Material.BUCKET, itemStack(ev.getItemStack()), hand(ev.getOffHand()));
            }
            case PLAYER_CHANGED_WORLD -> {
                var ev = event.getPlayerChangedWorld();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                World fromWorld = ev.hasFromWorldUuid() ? getWorld(ev.getFromWorldUuid().getValue()) : player.getWorld();
                World toWorld = ev.hasToWorldUuid() ? getWorld(ev.getToWorldUuid().getValue()) : player.getWorld();
                if (toWorld instanceof org.bukkit.craftbukkit.CraftWorld cw
                        && player instanceof org.bukkit.craftbukkit.entity.CraftPlayer cp) {
                    // Already there: a plugin's own teleport has fired this event
                    if (cp.getHandle().level() == cw.getHandle()) yield null;
                    org.patchbukkit.network.VirtualChannelManager.getInstance()
                        .movePlayerToWorld(cp.getHandle(), cw.getHandle());
                }
                yield new org.bukkit.event.player.PlayerChangedWorldEvent(player, fromWorld != null ? fromWorld : defaultWorld());
            }
            // PlayerChannelEvent is abstract: Paper only fires PlayerRegisterChannelEvent and PlayerUnregisterChannelEvent.
            case PLAYER_CHANNEL -> null;
            case PLAYER_CHAT -> {
                var ev = event.getPlayerChat();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                yield new org.bukkit.event.player.AsyncPlayerChatEvent(true, player, ev.getMessage(), new java.util.HashSet<>(Bukkit.getOnlinePlayers()));
            }
            case PLAYER_COMMAND_PREPROCESS -> {
                var ev = event.getPlayerCommandPreprocess();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                yield new org.bukkit.event.player.PlayerCommandPreprocessEvent(player, "/" + ev.getCommand());
            }
            case PLAYER_COMMAND_SEND -> {
                var ev = event.getPlayerCommandSend();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                // Paper: the root command names (WorldEdit's //wand is "/wand"), in a mutable
                // set the listeners may remove from.
                yield new org.bukkit.event.player.PlayerCommandSendEvent(
                    player, new java.util.LinkedHashSet<>(ev.getCommandsList()));
            }
            case PLAYER_CUSTOM_PAYLOAD -> {
                var ev = event.getPlayerCustomPayload();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                // Paper (ServerCommonPacketListenerImpl.handleCustomPayload): minecraft:register and
                // minecraft:unregister only change the player's channels (PLAYER_REGISTER_CHANNEL below), every
                // other payload goes to the messenger. The channel a payload came on is never registered.
                if (player != null && !ev.getChannel().isEmpty()
                        && !ev.getChannel().equals("minecraft:register") && !ev.getChannel().equals("minecraft:unregister")) {
                    try {
                        if (Bukkit.getServer() != null) {
                            Bukkit.getMessenger().dispatchIncomingMessage(player, ev.getChannel(), ev.getData().toByteArray());
                        }
                    } catch (Throwable ignored) {}
                }
                yield null;
            }
            case PLAYER_DROP_ITEM -> {
                var ev = event.getPlayerDropItem();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                yield player == null ? null : EntityEvents.drop(player, ev);
            }
            case PLAYER_GAMEMODE_CHANGE -> {
                var ev = event.getPlayerGamemodeChange();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                org.bukkit.GameMode gm;
                try {
                    gm = org.bukkit.GameMode.valueOf(ev.getNewGamemode().toUpperCase());
                } catch (Exception ex) {
                    gm = org.bukkit.GameMode.SURVIVAL;
                }
                yield new org.bukkit.event.player.PlayerGameModeChangeEvent(player, gm);
            }
            // Paper's CraftPlayer.hideEntity, which plugins call here too, fires it itself.
            case PLAYER_HIDE_ENTITY -> null;
            case PLAYER_INTERACT -> {
                var ev = event.getPlayerInteract();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                org.bukkit.event.block.Action act;
                try {
                    act = org.bukkit.event.block.Action.valueOf(ev.getAction());
                } catch (Exception ex) {
                    act = org.bukkit.event.block.Action.RIGHT_CLICK_AIR;
                }
                org.bukkit.block.Block b = (act == org.bukkit.event.block.Action.LEFT_CLICK_AIR
                        || act == org.bukkit.event.block.Action.RIGHT_CLICK_AIR)
                        ? null
                        : player.getWorld().getBlockAt(ev.getClickedPosX(), ev.getClickedPosY(), ev.getClickedPosZ());
                if (act == org.bukkit.event.block.Action.PHYSICAL) {
                    yield new org.bukkit.event.player.PlayerInteractEvent(
                        player, act, null, b, org.bukkit.block.BlockFace.SELF, null);
                }
                var hand = hand(ev.getOffHand());
                ItemStack item = player.getInventory().getItem(hand);
                yield new org.bukkit.event.player.PlayerInteractEvent(
                    player, act, item.isEmpty() ? null : item, b, blockFace(ev.getFace()), hand);
            }
            case PLAYER_ITEM_CONSUME -> {
                var ev = event.getPlayerItemConsume();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                var hand = hand(ev.getOffHand());
                yield new org.bukkit.event.player.PlayerItemConsumeEvent(
                    player, player.getInventory().getItem(hand).clone(), hand);
            }
            case PLAYER_ITEM_DAMAGE -> {
                var ev = event.getPlayerItemDamage();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                org.bukkit.Material mat = org.bukkit.Material.matchMaterial(ev.getItemName());
                if (mat == null || mat.isAir()) mat = org.bukkit.Material.DIAMOND_PICKAXE;
                yield new org.bukkit.event.player.PlayerItemDamageEvent(player, wornItem(player, mat), ev.getDamage());
            }
            case PLAYER_ITEM_MEND -> {
                var ev = event.getPlayerItemMend();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                yield player == null ? null : EntityEvents.mend(player, ev);
            }
            case PLAYER_JOIN -> {
                var ev = event.getPlayerJoin();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                if (org.patchbukkit.bootstrap.HeadlessPaperServer.isBooted()
                        && ev.getEntityId() > 0
                        && player instanceof org.bukkit.craftbukkit.entity.CraftPlayer cp) {
                    org.patchbukkit.network.VirtualChannelManager.updatePlayerEntityId(cp.getHandle(), ev.getEntityId());
                }
                Component msg = ev.getClearJoinMessage() ? null : parseJsonOrPlain(ev.getJoinMessage());
                yield new org.bukkit.event.player.PlayerJoinEvent(player, msg);
            }
            case PLAYER_KICK -> {
                var ev = event.getPlayerKick();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                yield new org.bukkit.event.player.PlayerKickEvent(
                    player,
                    Component.text(ev.getReason()),
                    Component.empty()
                );
            }
            case PLAYER_LEAVE -> {
                var ev = event.getPlayerLeave();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                Component msg = ev.getClearLeaveMessage() ? null : parseJsonOrPlain(ev.getLeaveMessage());
                yield org.patchbukkit.bootstrap.MenuBridge.quit(player, msg);
            }
            // Paper ServerConfigurationPacketListenerImpl.startConfiguration: once per join while the player is
            // configured (there is no Player yet), with the connection and a mutable copy of the server's links.
            case PLAYER_LINKS_SEND -> {
                var ev = event.getPlayerLinksSend();
                if (!ev.hasPlayerUuid()) yield null;
                java.util.UUID id;
                try {
                    id = java.util.UUID.fromString(ev.getPlayerUuid().getValue());
                } catch (IllegalArgumentException invalid) {
                    yield null;
                }
                // Paper: new CraftServerLinks(server.serverLinks()), the configured links plus the ones plugins
                // added globally with Bukkit.getServerLinks() (ServerConfigurationPacketListenerImpl.java:120-121).
                var entries = new java.util.ArrayList<>(vanillaLinks(ev.getLinksList()));
                if (Bukkit.getServerLinks() instanceof org.bukkit.craftbukkit.CraftServerLinks global) {
                    entries.addAll(global.getServerLinks().entries());
                }
                yield new org.bukkit.event.player.PlayerLinksSendEvent(
                    configurationConnection(id, ev.getPlayerName(), ev.getAddress()),
                    new org.bukkit.craftbukkit.CraftServerLinks(new net.minecraft.server.ServerLinks(entries)));
            }
            case PLAYER_LOGIN -> {
                var ev = event.getPlayerLogin();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                java.net.InetAddress addr = org.patchbukkit.bridge.BridgeUtils.convertAddress(ev.getIpAddress());
                String hostname = !ev.getHostname().isEmpty() ? ev.getHostname() : "localhost";
                yield new org.bukkit.event.player.PlayerLoginEvent(player, hostname, addr);
            }
            case PLAYER_MOVE -> {
                var ev = event.getPlayerMove();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                if (player instanceof org.bukkit.craftbukkit.entity.CraftPlayer cp) {
                    cp.getHandle().setPos(ev.getToX(), ev.getToY(), ev.getToZ());
                    cp.getHandle().setYRot(ev.getToYaw());
                    cp.getHandle().setXRot(ev.getToPitch());
                }
                Location from = new Location(player.getWorld(), ev.getFromX(), ev.getFromY(), ev.getFromZ(), ev.getFromYaw(), ev.getFromPitch());
                Location to = new Location(player.getWorld(), ev.getToX(), ev.getToY(), ev.getToZ(), ev.getToYaw(), ev.getToPitch());
                yield new org.bukkit.event.player.PlayerMoveEvent(player, from, to);
            }
            case PLAYER_NAME_ENTITY -> {
                var ev = event.getPlayerNameEntity();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                // Paper: NameTagItem.interactLivingEntity(player, target, the tag's name, persistent = true).
                yield player != null && getEntity(ev.getEntityId()) instanceof org.bukkit.entity.LivingEntity living
                    ? new io.papermc.paper.event.player.PlayerNameEntityEvent(
                        player, living, ev.hasName() ? parseJsonOrPlain(ev.getName()) : null, ev.getPersistent())
                    : null;
            }
            case PLAYER_PERMISSION_CHECK -> null;
            case PLAYER_PICKUP_ARROW -> {
                var ev = event.getPlayerPickupArrow();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                yield player == null ? null : EntityEvents.pickupArrow(player, ev);
            }
            case PLAYER_PRE_LOGIN -> {
                var ev = event.getPlayerPreLogin();
                java.util.UUID uuid = java.util.UUID.fromString(ev.getPlayerUuid().getValue());
                String name = ev.getPlayerName().isEmpty() ? "Player" : ev.getPlayerName();
                java.net.InetAddress addr = org.patchbukkit.bridge.BridgeUtils.convertAddress(ev.getIpAddress());
                yield new org.bukkit.event.player.PlayerPreLoginEvent(name, addr, uuid);
            }
            case PLAYER_RECIPE_BOOK_CLICK -> {
                var ev = event.getPlayerRecipeBookClick();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                org.bukkit.NamespacedKey key = org.bukkit.NamespacedKey.fromString(ev.getRecipeId());
                // Paper handlePlaceRecipe: first its own cancellable PlayerRecipeBookClickEvent with the recipe key;
                // the Bukkit one follows (PlayEvents.following) only if it has listeners.
                yield player == null || key == null
                    ? null
                    : new com.destroystokyo.paper.event.player.PlayerRecipeBookClickEvent(player, key, ev.getMakeAll());
            }
            case PLAYER_RECIPE_BOOK_SETTINGS_CHANGE -> {
                var ev = event.getPlayerRecipeBookSettingsChange();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                // Paper: CraftEventFactory.callRecipeBookSettingsEvent, the book type by its vanilla name.
                var type = enumNamed(
                    org.bukkit.event.player.PlayerRecipeBookSettingsChangeEvent.RecipeBookType.class, ev.getBookType());
                yield player == null || type == null
                    ? null
                    : new org.bukkit.event.player.PlayerRecipeBookSettingsChangeEvent(
                        player, type, ev.getIsOpen(), ev.getIsFiltering());
            }
            case PLAYER_RECIPE_DISCOVER -> {
                var ev = event.getPlayerRecipeDiscover();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                org.bukkit.NamespacedKey recipe = org.bukkit.NamespacedKey.fromString(ev.getRecipeId());
                yield player == null || recipe == null
                    ? null
                    : new org.bukkit.event.player.PlayerRecipeDiscoverEvent(
                        player, recipe, org.patchbukkit.bootstrap.PluginDataBridge.showsNotification(recipe));
            }
            case PLAYER_REGISTER_CHANNEL -> {
                var ev = event.getPlayerRegisterChannel();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player instanceof org.bukkit.craftbukkit.entity.CraftPlayer cp && !ev.getChannel().isEmpty()) {
                    try {
                        cp.addChannel(ev.getChannel());
                    } catch (Throwable ignored) {}
                }
                // Paper's CraftPlayer.addChannel (PluginMessageBridgeImpl) just fired PlayerRegisterChannelEvent, once,
                // and only for a channel that was new: no second copy.
                yield null;
            }
            case PLAYER_RESOURCE_PACK_STATUS -> {
                var ev = event.getPlayerResourcePackStatus();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                var status = resourcePackStatus(ev.getStatus());
                java.util.UUID id;
                try {
                    id = java.util.UUID.fromString(ev.getPackId());
                } catch (IllegalArgumentException e) {
                    id = null;
                }
                // Paper: ServerGamePacketListenerImpl.handleResourcePackResponse.
                yield player == null || status == null || id == null
                    ? null
                    : new org.bukkit.event.player.PlayerResourcePackStatusEvent(player, id, status);
            }
            case PLAYER_RESPAWN -> {
                var ev = event.getPlayerRespawn();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                World world = ev.hasRespawnedWorldUuid() ? getWorld(ev.getRespawnedWorldUuid().getValue()) : player.getWorld();
                yield new org.bukkit.event.player.PlayerRespawnEvent(
                    player,
                    new Location(world, ev.getPosX(), ev.getPosY(), ev.getPosZ(), ev.getYaw(), ev.getPitch()),
                    ev.getBedSpawn(),
                    ev.getAnchorSpawn(),
                    ev.getMissingRespawnBlock(),
                    ev.getAlive()
                        ? org.bukkit.event.player.PlayerRespawnEvent.RespawnReason.END_PORTAL
                        : org.bukkit.event.player.PlayerRespawnEvent.RespawnReason.DEATH
                );
            }
            // Paper's CraftPlayer.showEntity, which plugins call here too, fires it itself.
            case PLAYER_SHOW_ENTITY -> null;
            case PLAYER_STATISTIC_INCREMENT -> {
                var ev = event.getPlayerStatisticIncrement();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                yield player == null ? null : StatisticEvents.increment(player, ev);
            }
            case PLAYER_LECTERN_PAGE_CHANGE -> {
                var ev = event.getPlayerLecternPageChange();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                Block b = player.getWorld().getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield b.getState() instanceof org.bukkit.block.Lectern lectern
                    ? new io.papermc.paper.event.player.PlayerLecternPageChangeEvent(
                        player, lectern, lectern.getInventory().getItem(0),
                        ev.getForward()
                            ? io.papermc.paper.event.player.PlayerLecternPageChangeEvent.PageChangeDirection.RIGHT
                            : io.papermc.paper.event.player.PlayerLecternPageChangeEvent.PageChangeDirection.LEFT,
                        ev.getOldPage(), ev.getNewPage())
                    : null;
            }
            case PLAYER_TAKE_LECTERN_BOOK -> {
                var ev = event.getPlayerTakeLecternBook();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                Block b = player.getWorld().getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                yield b.getState() instanceof org.bukkit.block.Lectern lectern
                    ? new org.bukkit.event.player.PlayerTakeLecternBookEvent(player, lectern)
                    : null;
            }
            case PLAYER_TELEPORT -> {
                var ev = event.getPlayerTeleport();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                World fromWorld = ev.hasFromWorldUuid() ? getWorld(ev.getFromWorldUuid().getValue()) : player.getWorld();
                World toWorld = ev.hasToWorldUuid() ? getWorld(ev.getToWorldUuid().getValue()) : player.getWorld();
                Location from = new Location(fromWorld != null ? fromWorld : player.getWorld(), ev.getFromX(), ev.getFromY(), ev.getFromZ(), ev.getFromYaw(), ev.getFromPitch());
                Location to = new Location(toWorld != null ? toWorld : player.getWorld(), ev.getToX(), ev.getToY(), ev.getToZ(), ev.getToYaw(), ev.getToPitch());
                // ServerPlayer.teleport: a player whose portal is an end gateway (with its block entity) gets
                // PlayerTeleportEndGatewayEvent(player, enter, exit, CraftEndGateway(level, gateway, snapshot)).
                var gateway = ev.hasEndGateway() ? endGateway(from.getWorld(), ev.getEndGateway()) : null;
                yield gateway != null
                    ? new com.destroystokyo.paper.event.player.PlayerTeleportEndGatewayEvent(player, from, to, gateway)
                    : new org.bukkit.event.player.PlayerTeleportEvent(
                        player, from, to, org.bukkit.event.player.PlayerTeleportEvent.TeleportCause.valueOf(ev.getCause()));
            }
            case PLAYER_TOGGLE_FLIGHT -> {
                var ev = event.getPlayerToggleFlight();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                yield new org.bukkit.event.player.PlayerToggleFlightEvent(player, ev.getIsFlying());
            }
            case PLAYER_TOGGLE_SNEAK -> {
                var ev = event.getPlayerToggleSneak();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                yield new org.bukkit.event.player.PlayerToggleSneakEvent(player, ev.getIsSneaking());
            }
            case PLAYER_TOGGLE_SPRINT -> {
                var ev = event.getPlayerToggleSprint();
                Player player = getPlayer(ev.getPlayerUuid().getValue());
                if (player == null) yield null;
                yield new org.bukkit.event.player.PlayerToggleSprintEvent(player, ev.getIsSprinting());
            }
            case PLAYER_UNREGISTER_CHANNEL -> {
                var ev = event.getPlayerUnregisterChannel();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player instanceof org.bukkit.craftbukkit.entity.CraftPlayer cp && !ev.getChannel().isEmpty()) {
                    try {
                        cp.removeChannel(ev.getChannel());
                    } catch (Throwable ignored) {}
                }
                // CraftPlayer.removeChannel just fired PlayerUnregisterChannelEvent for a channel it had: no second copy.
                yield null;
            }
            case PLAYER_VELOCITY -> {
                var ev = event.getPlayerVelocity();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                yield new org.bukkit.event.player.PlayerVelocityEvent(
                    player,
                    new org.bukkit.util.Vector(ev.getVelocityX(), ev.getVelocityY(), ev.getVelocityZ())
                );
            }
            case HANGING_BREAK -> {
                var ev = event.getHangingBreak();
                if (!ev.hasEntityUuid()
                        || !(getEntityByUuid(ev.getEntityUuid().getValue()) instanceof org.bukkit.entity.Hanging hanging)) {
                    yield null;
                }
                var cause = org.bukkit.event.hanging.HangingBreakEvent.RemoveCause.valueOf(ev.getCause());
                Entity remover = ev.hasRemoverUuid() ? getEntityByUuid(ev.getRemoverUuid().getValue()) : null;
                if (remover == null) yield new org.bukkit.event.hanging.HangingBreakEvent(hanging, cause);
                boolean explosion = cause == org.bukkit.event.hanging.HangingBreakEvent.RemoveCause.EXPLOSION;
                org.bukkit.damage.DamageType type = explosion ? org.bukkit.damage.DamageType.EXPLOSION
                    : remover instanceof Player ? org.bukkit.damage.DamageType.PLAYER_ATTACK
                    : remover instanceof org.bukkit.entity.Projectile ? org.bukkit.damage.DamageType.ARROW
                    : org.bukkit.damage.DamageType.MOB_ATTACK;
                yield new org.bukkit.event.hanging.HangingBreakByEntityEvent(
                    hanging, remover, damageSource(type, remover, shooterOf(remover)), cause);
            }
            case HANGING_PLACE -> {
                var ev = event.getHangingPlace();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                if (player == null) yield null;
                org.bukkit.block.BlockFace face = blockFace(ev.getBlockFace());
                // Paper tells plugins the block the entity hangs in, not the clicked one.
                Block block = player.getWorld().getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ())
                    .getRelative(face);
                var hand = hand(ev.getOffHand());
                yield new org.bukkit.event.hanging.HangingPlaceEvent(
                    unplacedHanging(ev.getEntityType(), ev.hasPaintingVariant() ? ev.getPaintingVariant() : null, block, face),
                    player, block, face, hand, player.getInventory().getItem(hand));
            }
            case AREA_EFFECT_CLOUD_APPLY -> EntityEvents.cloudApply(event.getAreaEffectCloudApply());
            case ARROW_BODY_COUNT_CHANGE -> {
                var ev = event.getArrowBodyCountChange();
                // Paper: CraftEventFactory.callArrowBodyCountChangeEvent from LivingEntity.setArrowCount; the proto has
                // no reset flag, and Pumpkin only fires it for an arrow that hits or one that falls out, which are no reset.
                yield getEntity(ev.getEntityId()) instanceof org.bukkit.entity.LivingEntity living
                    ? new org.bukkit.event.entity.ArrowBodyCountChangeEvent(
                        living, ev.getOldAmount(), ev.getNewAmount(), false)
                    : null;
            }
            case ENDER_DRAGON_CHANGE_PHASE -> {
                var ev = event.getEnderDragonChangePhase();
                // Paper: EnderDragonPhaseManager.setPhase; no current phase before the first one.
                var next = enumNamed(org.bukkit.entity.EnderDragon.Phase.class, ev.getNewPhase());
                var current = enumNamed(org.bukkit.entity.EnderDragon.Phase.class, ev.getCurrentPhase());
                yield next != null && getEntity(ev.getEntityId()) instanceof org.bukkit.entity.EnderDragon dragon
                    ? new org.bukkit.event.entity.EnderDragonChangePhaseEvent(dragon, current, next)
                    : null;
            }
            case ENTITY_AIR_CHANGE -> {
                var ev = event.getEntityAirChange();
                Entity ent = getEntity(ev.getEntityId());
                yield ent == null ? null : new org.bukkit.event.entity.EntityAirChangeEvent(ent, ev.getAmount());
            }
            case ENTITY_CHANGE_BLOCK -> {
                var ev = event.getEntityChangeBlock();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                if (w == null) yield null;
                Block b = w.getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ());
                Entity entity = org.patchbukkit.bootstrap.EntityBridge.getOrMirrorEntityById(ev.getEntityId());
                yield new org.bukkit.event.entity.EntityChangeBlockEvent(
                    entity != null ? entity : blockAboutToFall(b), b, Bukkit.createBlockData(ev.getNewBlock()));
            }
            case ENTITY_COMBUST -> EntityEvents.combust(event.getEntityCombust());
            case ENTITY_COMBUST_BY_BLOCK -> EntityEvents.combust(event.getEntityCombustByBlock());
            case ENTITY_COMBUST_BY_ENTITY -> EntityEvents.combust(event.getEntityCombustByEntity());
            case ENTITY_DAMAGE -> {
                var ev = event.getEntityDamage();
                Entity ent = getEntity(ev.getEntityId());
                yield ent == null ? null : damageEvent(ent, ev);
            }
            case ENTITY_DEATH -> EntityEvents.death(event.getEntityDeath());
            case PLAYER_DEATH -> {
                var ev = event.getPlayerDeath();
                Player player = ev.hasPlayerUuid() ? getPlayer(ev.getPlayerUuid().getValue()) : null;
                yield player == null ? null : EntityEvents.death(player, ev);
            }
            case ENTITY_DROP_ITEM -> EntityEvents.drop(event.getEntityDropItem());
            case ENTITY_ENTER_BLOCK -> {
                var ev = event.getEntityEnterBlock();
                Entity entity = getEntity(ev.getEntityId());
                // Paper: BeehiveBlockEntity.addOccupant, the hive in the bee's world.
                yield entity == null ? null : new org.bukkit.event.entity.EntityEnterBlockEvent(
                    entity, entity.getWorld().getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()));
            }
            case ENTITY_EXPLODE -> {
                var ev = event.getEntityExplode();
                World w = eventWorld(ev.hasWorldUuid(), ev.getWorldUuid());
                Entity ent = getEntity(ev.getEntityId());
                if (w == null || ent == null) yield null;
                yield new org.bukkit.event.entity.EntityExplodeEvent(
                    ent,
                    new Location(w, ev.getPosX(), ev.getPosY(), ev.getPosZ()),
                    blocksAt(w, ev.getBlocksList()),
                    ev.getYieldRate(),
                    explosionResult(ev.getTriggersBlocks(), ev.getDropDecay())
                );
            }
            case ENTITY_INTERACT -> {
                var ev = event.getEntityInteract();
                Entity entity = getEntity(ev.getEntityId());
                yield entity == null ? null : new org.bukkit.event.entity.EntityInteractEvent(
                    entity, entity.getWorld().getBlockAt(ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()));
            }
            case ENTITY_PICKUP_ITEM -> EntityEvents.pickup(event.getEntityPickupItem());
            case ENTITY_PORTAL_EXIT -> {
                var ev = event.getEntityPortalExit();
                Entity entity = getEntity(ev.getEntityId());
                World fromWorld = ev.hasFromWorldUuid() ? getWorld(ev.getFromWorldUuid().getValue()) : null;
                World toWorld = ev.hasToWorldUuid() ? getWorld(ev.getToWorldUuid().getValue()) : null;
                // Paper Entity.teleport after a portal (players override teleport and never get it):
                // EntityPortalExitEvent(entity, entity.getLocation(), to.clone(), before, after).
                yield entity == null || entity instanceof Player || fromWorld == null || toWorld == null
                    ? null
                    : new org.bukkit.event.entity.EntityPortalExitEvent(
                        entity,
                        location(fromWorld, ev.getFromPosition(), ev.getFromYaw(), ev.getFromPitch()),
                        location(toWorld, ev.getToPosition(), ev.getToYaw(), ev.getToPitch()),
                        vector(ev.getBefore()),
                        vector(ev.getAfter()));
            }
            case ENTITY_REMOVE -> {
                var ev = event.getEntityRemove();
                Entity entity = getEntity(ev.getEntityId());
                var cause = enumNamed(org.bukkit.event.entity.EntityRemoveEvent.Cause.class, ev.getCause());
                // Paper: CraftEventFactory.callEntityRemoveEvent, never for players.
                yield entity == null || entity instanceof Player || cause == null
                    ? null
                    : new org.bukkit.event.entity.EntityRemoveEvent(entity, cause);
            }
            case ENTITY_SHOOT_BOW -> EntityEvents.shootBow(event.getEntityShootBow());
            case ENTITY_SPAWN -> EntityEvents.spawn(event.getEntitySpawn());
            case ENTITY_SPELL_CAST -> {
                var ev = event.getEntitySpellCast();
                // Paper: CraftEventFactory.handleEntitySpellCastEvent.
                var spell = enumNamed(org.bukkit.entity.Spellcaster.Spell.class, ev.getSpell());
                yield spell != null && getEntity(ev.getEntityId()) instanceof org.bukkit.entity.Spellcaster caster
                    ? new org.bukkit.event.entity.EntitySpellCastEvent(caster, spell)
                    : null;
            }
            case ENTITY_TARGET -> EntityEvents.target(event.getEntityTarget());
            // Paper has no event for a mob that targets a block (EntityTargetEvent's target is an entity), and no
            // Bukkit event maps to this one.
            case ENTITY_TARGET_BLOCK -> null;
            case ENTITY_TELEPORT -> {
                var ev = event.getEntityTeleport();
                Entity entity = org.patchbukkit.bootstrap.EntityBridge.getOrMirrorEntityById(ev.getEntityId());
                if (entity == null) yield null;
                Location from = entity.getLocation();
                Location to = new Location(
                    from.getWorld(), ev.getToPositionX(), ev.getToPositionY(), ev.getToPositionZ(),
                    ev.hasToYaw() ? ev.getToYaw() : from.getYaw(), ev.hasToPitch() ? ev.getToPitch() : from.getPitch());
                // Entity.teleport: an entity whose portal is an end gateway (with its block entity) gets
                // EntityTeleportEndGatewayEvent(entity, getLocation(), to, CraftEndGateway(to.getWorld(), gateway, snapshot)).
                var gateway = ev.hasEndGateway() ? endGateway(to.getWorld(), ev.getEndGateway()) : null;
                yield gateway != null
                    ? new com.destroystokyo.paper.event.entity.EntityTeleportEndGatewayEvent(entity, from, to, gateway)
                    : new org.bukkit.event.entity.EntityTeleportEvent(entity, from, to);
            }
            case ENTITY_TOGGLE_SIT -> {
                var ev = event.getEntityToggleSit();
                Entity ent = getEntity(ev.getEntityId());
                if (ent != null) {
                    yield new io.papermc.paper.event.entity.EntityToggleSitEvent(ent, ev.getSitting());
                }
                yield null;
            }
            case EXPLOSION_PRIME -> {
                var ev = event.getExplosionPrime();
                Entity ent = getEntity(ev.getEntityId());
                if (ent == null) yield null;
                yield new org.bukkit.event.entity.ExplosionPrimeEvent(ent, ev.getRadius(), ev.getFire());
            }
            case FOOD_LEVEL_CHANGE -> {
                var ev = event.getFoodLevelChange();
                yield getEntity(ev.getEntityId()) instanceof org.bukkit.entity.HumanEntity human
                    ? new org.bukkit.event.entity.FoodLevelChangeEvent(human, ev.getFoodLevel())
                    : null;
            }
            case ITEM_SPAWN -> EntityEvents.itemSpawn(event.getItemSpawn());
            case LINGERING_POTION_SPLASH -> EntityEvents.lingeringSplash(event.getLingeringPotionSplash());
            case POTION_SPLASH -> EntityEvents.splash(event.getPotionSplash());
            case PROJECTILE_HIT -> EntityEvents.hit(event.getProjectileHit());
            case PROJECTILE_LAUNCH -> EntityEvents.launch(event.getProjectileLaunch());
            case SPAWNER_SPAWN -> EntityEvents.spawnerSpawn(event.getSpawnerSpawn());
            case TRIAL_SPAWNER_SPAWN -> EntityEvents.trialSpawnerSpawn(event.getTrialSpawnerSpawn());
            case VILLAGER_ACQUIRE_TRADE -> {
                var ev = event.getVillagerAcquireTrade();
                // Paper: AbstractVillager.tryAcquireTrade, only for a villager in the world (villager.valid).
                yield ev.hasRecipe() && getEntity(ev.getEntityId()) instanceof org.bukkit.entity.AbstractVillager villager
                    ? new org.bukkit.event.entity.VillagerAcquireTradeEvent(villager, merchantRecipe(ev.getRecipe()))
                    : null;
            }
            case VILLAGER_REPLENISH_TRADE -> {
                var ev = event.getVillagerReplenishTrade();
                // Paper: Villager.restock / catchUpDemand, one event per offer.
                yield ev.hasRecipe() && getEntity(ev.getEntityId()) instanceof org.bukkit.entity.Villager villager
                    ? new org.bukkit.event.entity.VillagerReplenishTradeEvent(villager, merchantRecipe(ev.getRecipe()))
                    : null;
            }
            case VILLAGER_CAREER_CHANGE -> {
                var ev = event.getVillagerCareerChange();
                // Paper: CraftEventFactory.callVillagerCareerChangeEvent (AssignProfessionFromJobSite, ResetProfession).
                org.bukkit.NamespacedKey key = org.bukkit.NamespacedKey.fromString(ev.getProfession().toLowerCase(java.util.Locale.ROOT));
                org.bukkit.entity.Villager.Profession profession = key == null ? null : org.bukkit.Registry.VILLAGER_PROFESSION.get(key);
                var reason = enumNamed(org.bukkit.event.entity.VillagerCareerChangeEvent.ChangeReason.class, ev.getReason());
                yield profession != null && reason != null
                        && getEntity(ev.getEntityId()) instanceof org.bukkit.entity.Villager villager
                    ? new org.bukkit.event.entity.VillagerCareerChangeEvent(villager, profession, reason)
                    : null;
            }
            case VILLAGER_REPUTATION_CHANGE -> null;
            case WARDEN_ANGER_CHANGE -> {
                var ev = event.getWardenAngerChange();
                Entity target = getEntity(ev.getTargetId());
                // Paper: Warden.increaseAngerAt, always with the entity the warden gets angry at.
                yield target != null && getEntity(ev.getEntityId()) instanceof org.bukkit.entity.Warden warden
                    ? new io.papermc.paper.event.entity.WardenAngerChangeEvent(warden, target, ev.getOldAnger(), ev.getNewAnger())
                    : null;
            }
            case RAID_FINISH -> RaidEvents.finish(event.getRaidFinish());
            case RAID_SPAWN_WAVE -> RaidEvents.spawnWave(event.getRaidSpawnWave());
            case RAID_STOP -> RaidEvents.stop(event.getRaidStop());
            case RAID_TRIGGER -> RaidEvents.trigger(event.getRaidTrigger());
            case DATA_NOT_SET -> null;
            default -> PlayEvents.create(event);
        };
        } catch (Throwable t) {
            LOGGER.log(Level.SEVERE, "Exception in createEvent for " + event.getDataCase() + ": " + t.getMessage(), t);
            return null;
        }
    }

    /** The part of an event that the answer only has if a plugin changed it. */
    @Nullable
    private static Object changeablePart(org.bukkit.event.Event event) {
        return switch (event) {
            case org.bukkit.event.player.PlayerInteractEvent pie -> heldStack(pie);
            case org.bukkit.event.player.PlayerItemConsumeEvent pice -> pice.getItem();
            case org.bukkit.event.player.PlayerBucketEvent pbe -> itemStack(pbe.getItemStack());
            case org.bukkit.event.block.BlockGrowEvent bge -> bge.getNewState().getBlockData();
            case org.bukkit.event.player.PlayerAdvancementDoneEvent pade -> pade.message();
            // Villager.restock resets the offer whose live recipe the event got first, whatever setRecipe did.
            case org.bukkit.event.entity.VillagerReplenishTradeEvent vrte -> vrte.getRecipe();
            default -> null;
        };
    }

    private static net.minecraft.world.item.ItemStack heldStack(org.bukkit.event.player.PlayerInteractEvent event) {
        return org.patchbukkit.bootstrap.InventoryBridge.heldStack(
            event.getPlayer(), event.getHand() == org.bukkit.inventory.EquipmentSlot.OFF_HAND);
    }

    @NotNull
    public static byte[] toFireEventResponse(@NotNull org.bukkit.event.Event event) {
        return toFireEventResponse(event, null);
    }

    private static boolean isNoMessage(@Nullable Component message) {
        return message == null || message.equals(Component.empty());
    }

    /** @param original the {@link #changeablePart} before plugins got the event */
    @NotNull
    private static byte[] toFireEventResponse(@NotNull org.bukkit.event.Event event, @Nullable Object original) {
        try {
            if (event instanceof org.bukkit.event.entity.EntityPickupItemEvent pickup) {
                EntityEvents.afterPickup(pickup);
            }
            boolean cancelled = event instanceof org.bukkit.event.Cancellable c && c.isCancelled();
            if (event instanceof org.bukkit.event.player.PlayerInteractEvent pie) {
                if (pie.getClickedBlock() == null) {
                    // For RIGHT_CLICK_AIR / LEFT_CLICK_AIR, Paper initializes useInteractedBlock() = DENY.
                    // Only treat air clicks as cancelled if a listener explicitly denied useItemInHand().
                    cancelled = pie.useItemInHand() == org.bukkit.event.Event.Result.DENY;
                } else {
                    // A right click asks about the block and the item one after the other, and stepping on a block
                    // uses no item.
                    cancelled = pie.useInteractedBlock() == org.bukkit.event.Event.Result.DENY
                            || (pie.getAction() == org.bukkit.event.block.Action.LEFT_CLICK_BLOCK
                                && pie.useItemInHand() == org.bukkit.event.Event.Result.DENY);
                }
            }
            if (event instanceof org.bukkit.event.inventory.HopperInventorySearchEvent search) {
                cancelled = search.getInventory() == null;
            }
            if (event instanceof org.bukkit.event.player.PlayerAdvancementDoneEvent pade) {
                cancelled = AdvancementEvents.announceChanged(pade, (Component) original);
            }
            cancelled |= PlayEvents.leadsNowhere(event);
            FireEventResponse.Builder resp = FireEventResponse.newBuilder().setCancelled(cancelled);
            Event.Builder machineResult = MachineEvents.result(event);
            if (machineResult != null) {
                return resp.setData(machineResult).build().toByteArray();
            }

            Event.Builder playResult = PlayEvents.result(event);
            if (playResult != null) {
                return resp.setData(playResult).build().toByteArray();
            }

            switch (event) {
                case org.bukkit.event.block.BlockBreakEvent bbe -> resp.setData(
                    Event.newBuilder().setBlockBreak(
                        BlockBreakEvent.newBuilder()
                            .setExp(bbe.getExpToDrop())
                            .setDrop(bbe.isDropItems())
                    )
                );
                case org.bukkit.event.block.BlockPlaceEvent bpe -> resp.setData(
                    Event.newBuilder().setBlockPlace(
                        BlockPlaceEvent.newBuilder()
                            .setCanBuild(bpe.canBuild())
                            .setPlacedState(org.patchbukkit.bootstrap.WorldBridge.blockSetInstead(bpe.getBlock()))
                    )
                );
                case org.bukkit.event.block.BlockCanBuildEvent bcbe -> resp.setData(
                    Event.newBuilder().setBlockCanBuild(
                        BlockCanBuildEvent.newBuilder()
                            .setBuildable(bcbe.isBuildable())
                    )
                );
                case org.bukkit.event.block.BlockExplodeEvent bee -> resp.setData(
                    Event.newBuilder().setBlockExplode(
                        BlockExplodeEvent.newBuilder()
                            .addAllBlocks(positionsOf(bee.blockList()))
                            .setYieldRate(bee.getYield())
                    )
                );
                case org.bukkit.event.entity.EntityExplodeEvent eee -> resp.setData(
                    Event.newBuilder().setEntityExplode(
                        EntityExplodeEvent.newBuilder()
                            .addAllBlocks(positionsOf(eee.blockList()))
                            .setYieldRate(eee.getYield())
                    )
                );
                case org.bukkit.event.entity.ExplosionPrimeEvent epe -> resp.setData(
                    Event.newBuilder().setExplosionPrime(
                        ExplosionPrimeEvent.newBuilder()
                            .setRadius(epe.getRadius())
                            .setFire(epe.getFire())
                    )
                );
                case org.bukkit.event.block.BlockRedstoneEvent redstoneEvent -> resp.setData(
                    Event.newBuilder().setBlockRedstone(
                        BlockRedstoneEvent.newBuilder()
                            .setNewCurrent(redstoneEvent.getNewCurrent())
                    )
                );
                case org.bukkit.event.block.BlockExpEvent bee -> resp.setData(
                    Event.newBuilder().setBlockExp(
                        BlockExpEvent.newBuilder()
                            .setExp(bee.getExpToDrop())
                    )
                );
                case org.bukkit.event.block.MoistureChangeEvent mce -> {
                    int moisture = 0;
                    if (mce.getNewState().getBlockData() instanceof org.bukkit.block.data.type.Farmland fl) {
                        moisture = fl.getMoisture();
                    }
                    resp.setData(
                        Event.newBuilder().setMoistureChange(
                            MoistureChangeEvent.newBuilder()
                                .setNewMoisture(moisture)
                        )
                    );
                }
                case io.papermc.paper.event.player.PlayerLecternPageChangeEvent pce -> resp.setData(
                    Event.newBuilder().setPlayerLecternPageChange(
                        patchbukkit.events.PlayerLecternPageChangeEvent.newBuilder().setNewPage(pce.getNewPage()))
                );
                case org.bukkit.event.block.SculkBloomEvent sbe -> resp.setData(
                    Event.newBuilder().setSculkBloom(patchbukkit.events.SculkBloomEvent.newBuilder().setCharge(sbe.getCharge()))
                );
                case org.bukkit.event.block.BlockGrowEvent bge -> {
                    var newState = bge.getNewState().getBlockData();
                    if (!newState.equals(original)) {
                        resp.setData(
                            Event.newBuilder().setBlockGrow(
                                BlockGrowEvent.newBuilder()
                                    .setNewState(newState.getAsString())
                            )
                        );
                    }
                }
                case org.bukkit.event.block.SignChangeEvent sce -> resp.setData(
                    Event.newBuilder().setSignChange(
                        SignChangeEvent.newBuilder()
                            .addAllLines(java.util.Arrays.asList(sce.getLines()))
                    )
                );
                case org.bukkit.event.server.BroadcastMessageEvent bme -> resp.setData(
                    Event.newBuilder().setServerBroadcast(
                        ServerBroadcastEvent.newBuilder()
                            .setMessage(bme.message() != null
                                ? GsonComponentSerializer.gson().serialize(bme.message())
                                : "")
                    )
                );
                case org.bukkit.event.player.AsyncPlayerChatEvent apce -> resp.setData(
                    Event.newBuilder().setAsyncPlayerChat(
                        AsyncPlayerChatEvent.newBuilder()
                            .setMessage(apce.getMessage())
                    )
                );
                case org.bukkit.event.player.PlayerJoinEvent pje -> resp.setData(
                    Event.newBuilder().setPlayerJoin(
                        PlayerJoinEvent.newBuilder()
                            .setClearJoinMessage(isNoMessage(pje.joinMessage()))
                            .setJoinMessage(pje.joinMessage() != null
                                ? GsonComponentSerializer.gson().serialize(pje.joinMessage())
                                : "")
                    )
                );
                case org.bukkit.event.player.PlayerQuitEvent pqe -> resp.setData(
                    Event.newBuilder().setPlayerLeave(
                        PlayerLeaveEvent.newBuilder()
                            .setClearLeaveMessage(isNoMessage(pqe.quitMessage()))
                            .setLeaveMessage(pqe.quitMessage() != null
                                ? GsonComponentSerializer.gson().serialize(pqe.quitMessage())
                                : "")
                    )
                );
                case org.bukkit.event.player.AsyncPlayerPreLoginEvent apple -> {
                    if (apple.getLoginResult() != org.bukkit.event.player.AsyncPlayerPreLoginEvent.Result.ALLOWED) {
                        resp.setCancelled(true);
                    }
                    resp.setData(
                        Event.newBuilder().setAsyncPlayerPreLogin(
                            AsyncPlayerPreLoginEvent.newBuilder()
                                .setKickMessage(apple.kickMessage() != null
                                    ? GsonComponentSerializer.gson().serialize(apple.kickMessage())
                                    : "")
                        )
                    );
                }
                case org.bukkit.event.player.PlayerPreLoginEvent pple -> {
                    if (pple.getResult() != org.bukkit.event.player.PlayerPreLoginEvent.Result.ALLOWED) {
                        resp.setCancelled(true);
                    }
                    resp.setData(
                        Event.newBuilder().setPlayerPreLogin(
                            PlayerPreLoginEvent.newBuilder()
                                .setKickMessage(pple.getKickMessage() != null
                                    ? GsonComponentSerializer.gson().serialize(Component.text(pple.getKickMessage()))
                                    : "")
                        )
                    );
                }
                case org.bukkit.event.player.PlayerLoginEvent ple -> {
                    if (ple.getResult() != org.bukkit.event.player.PlayerLoginEvent.Result.ALLOWED) {
                        resp.setCancelled(true);
                    }
                    resp.setData(
                        Event.newBuilder().setPlayerLogin(
                            PlayerLoginEvent.newBuilder()
                                .setKickMessage(ple.kickMessage() != null
                                    ? GsonComponentSerializer.gson().serialize(ple.kickMessage())
                                    : "")
                        )
                    );
                }
                case org.bukkit.event.player.PlayerKickEvent pke -> resp.setData(
                    Event.newBuilder().setPlayerKick(
                        PlayerKickEvent.newBuilder()
                            .setReason(pke.reason() != null
                                ? net.kyori.adventure.text.serializer.plain.PlainTextComponentSerializer.plainText().serialize(pke.reason())
                                : "")
                    )
                );
                // Entity.teleport: a cancelled event or a null destination sends the entity to getFrom() in the
                // destination world with getBefore(); otherwise to getTo() with getAfter().
                case org.bukkit.event.entity.EntityPortalExitEvent epee -> {
                    Location from = epee.getFrom();
                    Location to = epee.getTo();
                    var answer = patchbukkit.events.EntityPortalExitEvent.newBuilder()
                        .setFromPosition(protoVec3(from.getX(), from.getY(), from.getZ()))
                        .setFromYaw(from.getYaw())
                        .setFromPitch(from.getPitch())
                        .setAfter(protoVec3(epee.getAfter().getX(), epee.getAfter().getY(), epee.getAfter().getZ()));
                    if (to == null) {
                        resp.setCancelled(true);
                    } else {
                        answer.setToPosition(protoVec3(to.getX(), to.getY(), to.getZ()))
                            .setToYaw(to.getYaw())
                            .setToPitch(to.getPitch());
                        if (to.getWorld() != null) {
                            answer.setToWorldUuid(org.patchbukkit.bridge.BridgeUtils.convertUuid(to.getWorld().getUID()));
                        }
                    }
                    resp.setData(Event.newBuilder().setEntityPortalExit(answer));
                }
                case org.bukkit.event.entity.EntityTeleportEvent ete -> {
                    Location to = ete.getTo();
                    if (to == null) {
                        resp.setCancelled(true);
                    } else {
                        resp.setData(
                            Event.newBuilder().setEntityTeleport(
                                patchbukkit.events.EntityTeleportEvent.newBuilder()
                                    .setToPositionX(to.getX())
                                    .setToPositionY(to.getY())
                                    .setToPositionZ(to.getZ())
                                    // Paper: any change of getTo() (rotation included) makes the
                                    // transition absolute (Entity.java:4064-4068).
                                    .setToYaw(to.getYaw())
                                    .setToPitch(to.getPitch())
                            )
                        );
                    }
                }
                case org.bukkit.event.player.PlayerTeleportEvent pte -> {
                    Location to = pte.getTo();
                    if (to != null) {
                        PlayerTeleportEvent.Builder ptb = PlayerTeleportEvent.newBuilder()
                            .setToX(to.getX())
                            .setToY(to.getY())
                            .setToZ(to.getZ())
                            .setToYaw(to.getYaw())
                            .setToPitch(to.getPitch());
                        if (to.getWorld() != null) {
                            ptb.setToWorldUuid(org.patchbukkit.bridge.BridgeUtils.convertUuid(to.getWorld().getUID()));
                        }
                        resp.setData(Event.newBuilder().setPlayerTeleport(ptb));
                    }
                }
                case org.bukkit.event.player.PlayerMoveEvent pme -> {
                    Location to = pme.getTo();
                    if (to != null) {
                        resp.setData(
                            Event.newBuilder().setPlayerMove(
                                PlayerMoveEvent.newBuilder()
                                    .setToX(to.getX())
                                    .setToY(to.getY())
                                    .setToZ(to.getZ())
                                    .setToYaw(to.getYaw())
                                    .setToPitch(to.getPitch())
                            )
                        );
                    }
                }
                case org.bukkit.event.player.PlayerVelocityEvent pve -> {
                    org.bukkit.util.Vector v = pve.getVelocity();
                    resp.setData(
                        Event.newBuilder().setPlayerVelocity(
                            PlayerVelocityEvent.newBuilder()
                                .setVelocityX(v.getX())
                                .setVelocityY(v.getY())
                                .setVelocityZ(v.getZ())
                        )
                    );
                }
                case org.bukkit.event.player.PlayerItemDamageEvent pide -> resp.setData(
                    Event.newBuilder().setPlayerItemDamage(
                        PlayerItemDamageEvent.newBuilder()
                            .setDamage(pide.getDamage())
                    )
                );
                case org.bukkit.event.player.PlayerRespawnEvent pre -> {
                    Location loc = pre.getRespawnLocation();
                    if (loc != null) {
                        resp.setData(
                            Event.newBuilder().setPlayerRespawn(
                                PlayerRespawnEvent.newBuilder()
                                    .setRespawnedWorldUuid(org.patchbukkit.bridge.BridgeUtils.convertUuid(loc.getWorld().getUID()))
                                    .setPosX(loc.getX())
                                    .setPosY(loc.getY())
                                    .setPosZ(loc.getZ())
                                    .setYaw(loc.getYaw())
                                    .setPitch(loc.getPitch())
                            )
                        );
                    }
                }
                case org.bukkit.event.player.PlayerCommandSendEvent pcse -> resp.setData(
                    Event.newBuilder().setPlayerCommandSend(
                        PlayerCommandSendEvent.newBuilder()
                            .addAllCommands(pcse.getCommands())
                    )
                );
                case org.bukkit.event.player.PlayerCommandPreprocessEvent pcpe -> resp.setData(
                    Event.newBuilder().setPlayerCommandPreprocess(
                        PlayerCommandPreprocessEvent.newBuilder()
                            .setCommand(pcpe.getMessage().substring(1))
                    )
                );
                case org.bukkit.event.server.ServerCommandEvent sce -> resp.setData(
                    Event.newBuilder().setServerCommand(
                        ServerCommandEvent.newBuilder()
                            .setCommand(sce.getCommand())
                    )
                );
                case org.bukkit.event.server.TabCompleteEvent tce -> resp.setData(
                    Event.newBuilder().setTabComplete(
                        TabCompleteEvent.newBuilder()
                            .setBuffer(tce.getBuffer())
                            .addAllCompletions(tce.getCompletions())
                    )
                );
                case org.bukkit.event.server.ServerListPingEvent slpe -> resp.setData(
                    Event.newBuilder().setServerListPing(
                        ServerListPingEvent.newBuilder()
                            .setMotd(slpe.motd() != null
                                ? GsonComponentSerializer.gson().serialize(slpe.motd())
                                : "")
                            .setMaxPlayers(slpe.getMaxPlayers())
                            .setNumPlayers(slpe.getNumPlayers())
                    )
                );
                case org.bukkit.event.entity.EntityRegainHealthEvent erhe -> resp.setData(
                    Event.newBuilder().setEntityRegainHealth(
                        EntityRegainHealthEvent.newBuilder()
                            .setAmount((float) erhe.getAmount())
                    )
                );
                case org.bukkit.event.player.PlayerInteractEvent pie -> resp.setData(
                    Event.newBuilder().setPlayerInteract(
                        PlayerInteractEvent.newBuilder()
                            .setItemCancelled(pie.useItemInHand() == org.bukkit.event.Event.Result.DENY)
                            .setItemReplaced(original != null && heldStack(pie) != original)
                    )
                );
                case org.bukkit.event.player.PlayerItemConsumeEvent pice -> {
                    var answer = PlayerItemConsumeEvent.newBuilder();
                    if (!pice.getItem().equals(original)) {
                        answer.setOtherItem(protoItem(pice.getItem()));
                    }
                    if (pice.getReplacement() != null) {
                        answer.setReplacement(protoItem(pice.getReplacement()));
                    }
                    resp.setData(Event.newBuilder().setPlayerItemConsume(answer));
                }
                case org.bukkit.event.player.PlayerBucketEmptyEvent pbee -> {
                    var answer = PlayerBucketEmptyEvent.newBuilder();
                    if (!itemStack(pbee.getItemStack()).equals(original)) {
                        answer.setItemStack(protoItem(pbee.getItemStack()));
                    }
                    resp.setData(Event.newBuilder().setPlayerBucketEmpty(answer));
                }
                case org.bukkit.event.player.PlayerBucketFillEvent pbfe -> {
                    var answer = PlayerBucketFillEvent.newBuilder();
                    if (!itemStack(pbfe.getItemStack()).equals(original)) {
                        answer.setItemStack(protoItem(pbfe.getItemStack()));
                    }
                    resp.setData(Event.newBuilder().setPlayerBucketFill(answer));
                }
                case org.bukkit.event.entity.EntityAirChangeEvent eace -> resp.setData(
                    Event.newBuilder().setEntityAirChange(
                        EntityAirChangeEvent.newBuilder()
                            .setAmount(eace.getAmount())
                    )
                );
                // NameTagItem.interactLivingEntity names getEntity() with getName() (null clears it) and makes a mob
                // persistent when isPersistent().
                case io.papermc.paper.event.player.PlayerNameEntityEvent pnee -> {
                    var answer = patchbukkit.events.PlayerNameEntityEvent.newBuilder()
                        .setEntityId(pnee.getEntity().getEntityId())
                        .setPersistent(pnee.isPersistent());
                    if (pnee.getName() != null) {
                        answer.setName(GsonComponentSerializer.gson().serialize(pnee.getName()));
                    }
                    resp.setData(Event.newBuilder().setPlayerNameEntity(answer));
                }
                // LivingEntity.setArrowCount sets the amount the listeners left.
                case org.bukkit.event.entity.ArrowBodyCountChangeEvent abcce -> resp.setData(
                    Event.newBuilder().setArrowBodyCountChange(ArrowBodyCountChangeEvent.newBuilder()
                        .setNewAmount(Math.max(0, abcce.getNewAmount()))));
                // EnderDragonPhaseManager.setPhase begins the phase the listeners left.
                case org.bukkit.event.entity.EnderDragonChangePhaseEvent edcpe -> resp.setData(
                    Event.newBuilder().setEnderDragonChangePhase(EnderDragonChangePhaseEvent.newBuilder()
                        .setNewPhase(edcpe.getNewPhase().name())));
                // VillagerCareerChangeEvent callers set the profession the listeners left.
                case org.bukkit.event.entity.VillagerCareerChangeEvent vcce -> {
                    if (vcce.getProfession() != null) {
                        resp.setData(Event.newBuilder().setVillagerCareerChange(VillagerCareerChangeEvent.newBuilder()
                            .setProfession(vcce.getProfession().getKey().toString())));
                    }
                }
                // AbstractVillager.tryAcquireTrade adds CraftMerchantRecipe.fromBukkit(getRecipe()).toMinecraft().
                case org.bukkit.event.entity.VillagerAcquireTradeEvent vate -> {
                    if (vate.getRecipe() != null) {
                        resp.setData(Event.newBuilder().setVillagerAcquireTrade(VillagerAcquireTradeEvent.newBuilder()
                            .setRecipe(protoMerchantRecipe(vate.getRecipe()))));
                    }
                }
                // Villager.restock: what the listeners set on the offer's own recipe is the offer's; a recipe given
                // to setRecipe is never used.
                case org.bukkit.event.entity.VillagerReplenishTradeEvent vrte -> {
                    var own = original instanceof org.bukkit.inventory.MerchantRecipe recipe ? recipe : vrte.getRecipe();
                    if (own != null) {
                        resp.setData(Event.newBuilder().setVillagerReplenishTrade(VillagerReplenishTradeEvent.newBuilder()
                            .setRecipe(protoMerchantRecipe(own))));
                    }
                }
                // Warden.increaseAngerAt adds getNewAnger() - oldAnger.
                case io.papermc.paper.event.entity.WardenAngerChangeEvent wace -> resp.setData(
                    Event.newBuilder().setWardenAngerChange(WardenAngerChangeEvent.newBuilder()
                        .setNewAnger(wace.getNewAnger())));
                // startConfiguration sends the links the listeners left (none when empty).
                case org.bukkit.event.player.PlayerLinksSendEvent plse -> resp.setData(
                    Event.newBuilder().setPlayerLinksSend(PlayerLinksSendEvent.newBuilder()
                        .addAllLinks(protoLinks(plse.getLinks()))));
                // TimeCommand adds the skip amount the listeners left.
                case org.bukkit.event.world.TimeSkipEvent tse -> resp.setData(
                    Event.newBuilder().setTimeSkip(TimeSkipEvent.newBuilder().setSkipAmount(tse.getSkipAmount())));
                // Paper CraftStructureTransformer constructor: the transformers as the listeners left them.
                case org.bukkit.event.world.AsyncStructureGenerateEvent generate -> {
                    long token = StructureTransformers.keep(generate);
                    if (token != 0) {
                        resp.setData(Event.newBuilder().setAsyncStructureGenerate(AsyncStructureGenerateEvent.newBuilder()
                            .setTransformToken(token)
                            .setTransformBlocks(!generate.getBlockTransformers().isEmpty())
                            .setTransformEntities(!generate.getEntityTransformers().isEmpty())));
                    }
                }
                // handlePlaceRecipe places the recipe and make-all the listeners left.
                case com.destroystokyo.paper.event.player.PlayerRecipeBookClickEvent paper -> resp.setData(
                    Event.newBuilder().setPlayerRecipeBookClick(PlayerRecipeBookClickEvent.newBuilder()
                        .setRecipeId(paper.getRecipe().toString())
                        .setMakeAll(paper.isMakeAll())));
                case org.bukkit.event.player.PlayerRecipeBookClickEvent prbce -> resp.setData(
                    Event.newBuilder().setPlayerRecipeBookClick(PlayerRecipeBookClickEvent.newBuilder()
                        .setRecipeId(prbce.getRecipe() instanceof org.bukkit.Keyed keyed ? keyed.getKey().toString() : "")
                        .setMakeAll(prbce.isShiftClick())));
                case org.bukkit.event.entity.EntityBreedEvent ebe -> resp.setData(
                    Event.newBuilder().setEntityBreed(
                        EntityBreedEvent.newBuilder()
                            .setExperience(ebe.getExperience())
                    )
                );
                case org.bukkit.event.entity.FoodLevelChangeEvent flce -> resp.setData(
                    Event.newBuilder().setFoodLevelChange(
                        FoodLevelChangeEvent.newBuilder()
                            .setFoodLevel(Math.max(0, flce.getFoodLevel()))
                    )
                );
                default -> {
                    Event.Builder changes = EntityEvents.changes(event);
                    if (changes != null) resp.setData(changes);
                }
            }

            return resp.build().toByteArray();
        } catch (Throwable t) {
            LOGGER.log(Level.SEVERE, "Exception serializing event response: " + t.getMessage(), t);
            return FireEventResponse.newBuilder().setCancelled(false).build().toByteArray();
        }
    }

    /** Paper's LootTable.fill -> CraftEventFactory.callLootGenerateEvent, for the container block being filled. */
    @Nullable
    private static org.bukkit.event.Event lootGenerate(@NotNull LootGenerateEvent ev) {
        World w = ev.hasWorldUuid() ? getWorld(ev.getWorldUuid().getValue()) : null;
        if (w == null || !ev.hasBlock()) return null;
        Block block = blockAt(w, ev.getBlock());
        Entity looter = ev.hasEntityId() ? getEntity(ev.getEntityId()) : null;
        org.bukkit.NamespacedKey key = org.bukkit.NamespacedKey.fromString(ev.getLootTable());
        org.bukkit.loot.LootTable table = key == null ? null : Bukkit.getLootTable(key);
        // CraftLootTable.convertContext: vanilla ORIGIN is the centre of the container, THIS_ENTITY the player, and
        // the luck the player's.
        var context = new org.bukkit.loot.LootContext.Builder(block.getLocation().add(0.5, 0.5, 0.5));
        if (looter != null) {
            context.lootedEntity(looter);
            if (looter instanceof org.bukkit.entity.LivingEntity living) {
                var luck = living.getAttribute(org.bukkit.attribute.Attribute.LUCK);
                if (luck != null) context.luck((float) luck.getValue());
            }
        }
        // TODO Pumpkin fires before it rolls the loot, so the list is empty and setLoot changes nothing.
        return new org.bukkit.event.world.LootGenerateEvent(
            w, looter, block.getState() instanceof org.bukkit.inventory.InventoryHolder holder ? holder : null,
            table, context.build(), new java.util.ArrayList<>(), false);
    }

    /** Pumpkin's PlayResourcePackResult names (and Paper's own) to Paper's status. */
    @Nullable
    public static org.bukkit.event.player.PlayerResourcePackStatusEvent.Status resourcePackStatus(@NotNull String raw) {
        return switch (raw) {
            case "DownloadSuccess" -> org.bukkit.event.player.PlayerResourcePackStatusEvent.Status.SUCCESSFULLY_LOADED;
            case "DownloadFail" -> org.bukkit.event.player.PlayerResourcePackStatusEvent.Status.FAILED_DOWNLOAD;
            case "ReloadFailed" -> org.bukkit.event.player.PlayerResourcePackStatusEvent.Status.FAILED_RELOAD;
            default -> enumNamed(org.bukkit.event.player.PlayerResourcePackStatusEvent.Status.class, raw);
        };
    }

    /** The constant of {@code type} named like {@code raw}, ignoring case and underscores ("SummonVex" is SUMMON_VEX). */
    @Nullable
    static <E extends Enum<E>> E enumNamed(@NotNull Class<E> type, @NotNull String raw) {
        String wanted = raw.replace("_", "");
        if (wanted.isEmpty()) return null;
        for (E constant : type.getEnumConstants()) {
            if (constant.name().replace("_", "").equalsIgnoreCase(wanted)) return constant;
        }
        return null;
    }

    @NotNull
    /** The Bukkit structure of a registry key such as {@code minecraft:village_plains}, or null. */
    @Nullable
    static org.bukkit.generator.structure.Structure bukkitStructure(@NotNull String key) {
        org.bukkit.NamespacedKey namespaced = org.bukkit.NamespacedKey.fromString(key);
        if (namespaced == null) return null;
        try {
            return org.bukkit.Registry.STRUCTURE.get(namespaced);
        } catch (RuntimeException unavailable) {
            return null;
        }
    }

    /** Paper: {@code new BoundingBox(box.minX(), box.minY(), box.minZ(), box.maxX(), box.maxY(), box.maxZ())}. */
    @NotNull
    static org.bukkit.util.BoundingBox bukkitBox(@NotNull StructureBox box) {
        return new org.bukkit.util.BoundingBox(
            box.getMinX(), box.getMinY(), box.getMinZ(), box.getMaxX(), box.getMaxY(), box.getMaxZ());
    }

    /** Pumpkin's links as vanilla entries; a link whose url is no URI is left out. */
    @NotNull
    static java.util.List<net.minecraft.server.ServerLinks.Entry> vanillaLinks(@NotNull java.util.List<ServerLink> links) {
        var known = net.minecraft.server.ServerLinks.KnownLinkType.values();
        java.util.List<net.minecraft.server.ServerLinks.Entry> entries = new java.util.ArrayList<>(links.size());
        for (ServerLink link : links) {
            java.net.URI url;
            try {
                url = new java.net.URI(link.getUrl());
            } catch (java.net.URISyntaxException invalid) {
                LOGGER.warning("Server link with an invalid url left out: " + link.getUrl());
                continue;
            }
            if (link.hasKnownType()) {
                int type = link.getKnownType();
                if (type < 0 || type >= known.length) continue;
                entries.add(net.minecraft.server.ServerLinks.Entry.knownType(known[type], url));
            } else {
                entries.add(net.minecraft.server.ServerLinks.Entry.custom(
                    io.papermc.paper.adventure.PaperAdventure.asVanilla(parseJsonOrPlain(link.getDisplayName())), url));
            }
        }
        return entries;
    }

    /** The links a {@link org.bukkit.ServerLinks} holds, in order, for Pumpkin. */
    @NotNull
    static java.util.List<ServerLink> protoLinks(@NotNull org.bukkit.ServerLinks links) {
        java.util.List<ServerLink> out = new java.util.ArrayList<>();
        for (org.bukkit.ServerLinks.ServerLink link : links.getLinks()) {
            ServerLink.Builder proto = ServerLink.newBuilder().setUrl(link.getUrl().toString());
            if (link.getType() != null) {
                proto.setKnownType(link.getType().ordinal());
            } else {
                proto.setDisplayName(GsonComponentSerializer.gson().serialize(link.displayName()));
            }
            out.add(proto.build());
        }
        return out;
    }

    /**
     * The configuring connection of {@code PlayerLinksSendEvent}, like Paper's PaperPlayerConfigurationConnection:
     * the profile and address. Pumpkin cannot act on it from here: disconnect, cookies, plugin messages, transfer,
     * links, report details and reconfiguration do nothing, the audience is empty and client options are unknown.
     */
    @NotNull
    static io.papermc.paper.connection.PlayerConfigurationConnection configurationConnection(
        @NotNull java.util.UUID id, @NotNull String name, @NotNull String address
    ) {
        final com.destroystokyo.paper.profile.PlayerProfile profile =
            new com.destroystokyo.paper.profile.CraftPlayerProfile(id, name);
        final java.net.InetSocketAddress socketAddress = socketAddress(address);
        return (io.papermc.paper.connection.PlayerConfigurationConnection) java.lang.reflect.Proxy.newProxyInstance(
            io.papermc.paper.connection.PlayerConfigurationConnection.class.getClassLoader(),
            new Class<?>[] { io.papermc.paper.connection.PlayerConfigurationConnection.class },
            (proxy, method, args) -> switch (method.getName()) {
                case "getProfile" -> profile;
                case "getAudience" -> net.kyori.adventure.audience.Audience.empty();
                case "getAddress", "getClientAddress" -> socketAddress;
                case "isConnected" -> true;
                case "isTransferred" -> false;
                case "retrieveCookie" -> java.util.concurrent.CompletableFuture.completedFuture(null);
                case "getListeningPluginChannels" -> java.util.Set.of();
                case "equals" -> proxy == args[0];
                case "hashCode" -> System.identityHashCode(proxy);
                case "toString" -> "PatchBukkitPlayerConfigurationConnection[" + name + "/" + address + "]";
                default -> null;
            }
        );
    }

    @Nullable
    private static java.net.InetSocketAddress socketAddress(@NotNull String address) {
        int colon = address.lastIndexOf(':');
        if (colon <= 0) return null;
        try {
            String host = address.substring(0, colon);
            if (host.startsWith("[") && host.endsWith("]")) host = host.substring(1, host.length() - 1);
            return new java.net.InetSocketAddress(
                java.net.InetAddress.ofLiteral(host), Integer.parseInt(address.substring(colon + 1)));
        } catch (RuntimeException invalid) {
            return null;
        }
    }

    static Component parseJsonOrPlain(@NotNull String raw) {
        if (raw.isEmpty()) return Component.empty();
        try {
            return GsonComponentSerializer.gson().deserialize(raw);
        } catch (Throwable ignored) {
            return Component.text(raw);
        }
    }

    /**
     * Reading a {@link org.bukkit.block.BlockState} loads its chunk, which blocks every plugin until the chunk is
     * generated. Only events whose constructor takes one pay for it.
     */
    private record LazyBlockState(Block block) {}

    /** Keeps the place of an entity that is gone or was never there, so that no other one takes it. */
    private enum MissingEntity { INSTANCE }

    @Nullable
    private static org.bukkit.event.Event createGenericBukkitEvent(String className, com.google.protobuf.Message protoMsg) {
        try {
            Class<?> clazz = Class.forName(className);
            java.util.List<Object> argsList = new java.util.ArrayList<>();
            World eventWorld = defaultWorld();

            // First pass: resolve world_uuid (if present) BEFORE constructing Blocks, Chunks, or Locations
            for (var desc : protoMsg.getDescriptorForType().getFields()) {
                if (desc.getName().contains("world")) {
                    Object val = protoMsg.getField(desc);
                    if (val instanceof patchbukkit.common.UUID u && !u.getValue().isEmpty()) {
                        World w = getWorld(u.getValue());
                        if (w != null) {
                            eventWorld = w;
                            break;
                        }
                    }
                }
            }

            for (var desc : protoMsg.getDescriptorForType().getFields()) {
                Object val = protoMsg.getField(desc);
                String name = desc.getName();
                if (val instanceof patchbukkit.common.UUID u) {
                    String uuidStr = u.getValue();
                    if (name.contains("world")) {
                        World w = uuidStr.isEmpty() ? eventWorld : getWorld(uuidStr);
                        if (w != null) argsList.add(w);
                    } else if ((name.contains("player") || name.contains("owner")) && !uuidStr.isEmpty()) {
                        Player p = getPlayer(uuidStr);
                        argsList.add(p != null ? p : MissingEntity.INSTANCE);
                    } else {
                        Entity ent = getEntityByUuid(uuidStr);
                        argsList.add(ent != null ? ent : MissingEntity.INSTANCE);
                    }
                } else if ((name.endsWith("_id") || name.equals("id"))
                        && val instanceof Integer eid
                        && !name.equals("map_id")
                        && !name.equals("packet_id")
                        && !name.equals("state_id")
                        && !name.endsWith("_state_id")) {
                    Entity ent = getEntity(eid);
                    argsList.add(ent != null ? ent : MissingEntity.INSTANCE);
                    argsList.add(val);
                } else if (name.equals("chunk_x") && val instanceof Number xNum) {
                    int cx = xNum.intValue();
                    int cz = 0;
                    var zDesc = protoMsg.getDescriptorForType().findFieldByName("chunk_z");
                    if (zDesc != null && protoMsg.getField(zDesc) instanceof Number zn) cz = zn.intValue();
                    if (eventWorld != null) {
                        argsList.add(eventWorld.getChunkAt(cx, cz));
                    }
                    argsList.add(val);
                } else if (name.endsWith("_x") && val instanceof Number xNum) {
                    double dx = xNum.doubleValue();
                    double dy = 64.0;
                    double dz = 0.0;
                    String prefix = name.substring(0, name.length() - 2);
                    var yDesc = protoMsg.getDescriptorForType().findFieldByName(prefix + "_y");
                    var zDesc = protoMsg.getDescriptorForType().findFieldByName(prefix + "_z");
                    if (yDesc != null && protoMsg.getField(yDesc) instanceof Number yn) dy = yn.doubleValue();
                    if (zDesc != null && protoMsg.getField(zDesc) instanceof Number zn) dz = zn.doubleValue();
                    if (eventWorld != null) {
                        Block b = eventWorld.getBlockAt((int) dx, (int) dy, (int) dz);
                        argsList.add(b);
                        argsList.add(new LazyBlockState(b));
                        argsList.add(new Location(eventWorld, dx, dy, dz));
                    }
                    argsList.add(new org.bukkit.util.Vector(dx, dy, dz));
                    argsList.add(val);
                } else if ((name.contains("item") || name.contains("book") || name.contains("weapon")) && val instanceof String itemName) {
                    org.bukkit.Material mat = org.bukkit.Material.matchMaterial(itemName);
                    if (mat == null || mat.isAir()) mat = org.bukkit.Material.STONE;
                    argsList.add(new ItemStack(mat, 1));
                    argsList.add(val);
                } else {
                    argsList.add(val);
                }
            }
            if (eventWorld != null) {
                argsList.add(eventWorld);
            }
            return instantiateBukkitEvent(clazz, argsList.toArray());
        } catch (Throwable t) {
            return null;
        }
    }

    @Nullable
    @SuppressWarnings({"unchecked", "rawtypes"})
    private static org.bukkit.event.Event instantiateBukkitEvent(Class<?> clazz, Object... args) {
        Constructor<?>[] ctors = clazz.getConstructors();
        nextConstructor:
        for (Constructor<?> ctor : ctors) {
            Class<?>[] paramTypes = ctor.getParameterTypes();
            Object[] matchedArgs = new Object[paramTypes.length];
            boolean[] used = new boolean[args.length];
            for (int i = 0; i < paramTypes.length; i++) {
                Class<?> pt = paramTypes[i];
                Object found = null;
                for (int j = 0; j < args.length; j++) {
                    if (used[j]) continue;
                    Object a = args[j];
                    if (a != null && isParamCompatible(pt, a)) {
                        found = convertArgument(pt, a);
                        used[j] = true;
                        break;
                    }
                }
                if (found == null && pt.isEnum()) {
                    Object[] constants = pt.getEnumConstants();
                    for (int j = 0; j < args.length; j++) {
                        if (args[j] instanceof String s && !s.isEmpty()) {
                            for (Object c : constants) {
                                if (((Enum<?>) c).name().equalsIgnoreCase(s)
                                        || ((Enum<?>) c).name().replace("_", "").equalsIgnoreCase(s.replace("_", ""))) {
                                    found = c;
                                    break;
                                }
                            }
                            if (found != null) break;
                        }
                    }
                    if (found == null && constants != null && constants.length > 0) {
                        found = constants[0];
                    }
                }
                boolean isEntity = org.bukkit.command.CommandSender.class.isAssignableFrom(pt);
                if (found == MissingEntity.INSTANCE) found = null;
                if (isEntity && found == null && i == 0) continue nextConstructor;
                if (found == null && !isEntity) {
                    for (Object a : args) {
                        if (a != null && isParamCompatible(pt, a)) {
                            found = convertArgument(pt, a);
                            break;
                        }
                    }
                }
                if (found != null) {
                    matchedArgs[i] = found;
                } else if (pt == boolean.class || pt == Boolean.class) {
                    matchedArgs[i] = false;
                } else if (pt == int.class || pt == Integer.class) {
                    matchedArgs[i] = 0;
                } else if (pt == double.class || pt == Double.class) {
                    matchedArgs[i] = 0.0;
                } else if (pt == float.class || pt == Float.class) {
                    matchedArgs[i] = 0.0f;
                } else if (pt == long.class || pt == Long.class) {
                    matchedArgs[i] = 0L;
                } else if (pt == short.class || pt == Short.class) {
                    matchedArgs[i] = (short) 0;
                } else if (pt == byte.class || pt == Byte.class) {
                    matchedArgs[i] = (byte) 0;
                } else if (pt == String.class || pt == CharSequence.class) {
                    matchedArgs[i] = "";
                } else if (pt == Component.class) {
                    matchedArgs[i] = Component.empty();
                } else if (pt == ItemStack.class) {
                    matchedArgs[i] = new ItemStack(org.bukkit.Material.STONE, 1);
                } else if (pt == org.bukkit.util.Vector.class) {
                    matchedArgs[i] = new org.bukkit.util.Vector(0, 0, 0);
                } else if (pt == org.bukkit.block.BlockFace.class) {
                    matchedArgs[i] = org.bukkit.block.BlockFace.NORTH;
                } else if (pt == org.bukkit.inventory.EquipmentSlot.class) {
                    matchedArgs[i] = org.bukkit.inventory.EquipmentSlot.HAND;
                } else if (pt == org.bukkit.damage.DamageSource.class) {
                    matchedArgs[i] = org.bukkit.damage.DamageSource.builder(org.bukkit.damage.DamageType.GENERIC).build();
                } else if (pt == java.util.List.class || pt == java.util.Collection.class || pt == Iterable.class) {
                    matchedArgs[i] = new java.util.ArrayList<>();
                } else if (pt == java.util.Set.class) {
                    matchedArgs[i] = new java.util.HashSet<>();
                } else if (pt == java.util.Map.class) {
                    matchedArgs[i] = new java.util.HashMap<>();
                } else if (pt == org.bukkit.NamespacedKey.class || pt == net.kyori.adventure.key.Key.class) {
                    matchedArgs[i] = org.bukkit.NamespacedKey.minecraft("default");
                } else if (World.class.isAssignableFrom(pt)) {
                    matchedArgs[i] = Bukkit.getWorlds().isEmpty() ? null : Bukkit.getWorlds().get(0);
                } else if (Location.class.isAssignableFrom(pt)) {
                    matchedArgs[i] = Bukkit.getWorlds().isEmpty() ? null : new Location(Bukkit.getWorlds().get(0), 0, 64, 0);
                } else if (Block.class.isAssignableFrom(pt)) {
                    matchedArgs[i] = Bukkit.getWorlds().isEmpty() ? null : Bukkit.getWorlds().get(0).getBlockAt(0, 64, 0);
                } else if (org.bukkit.block.BlockState.class.isAssignableFrom(pt)) {
                    matchedArgs[i] = Bukkit.getWorlds().isEmpty() ? null : Bukkit.getWorlds().get(0).getBlockAt(0, 64, 0).getState();
                } else if (org.bukkit.block.data.BlockData.class.isAssignableFrom(pt)) {
                    matchedArgs[i] = Bukkit.createBlockData(org.bukkit.Material.STONE);
                } else if (org.bukkit.Chunk.class.isAssignableFrom(pt)) {
                    matchedArgs[i] = Bukkit.getWorlds().isEmpty() ? null : Bukkit.getWorlds().get(0).getChunkAt(0, 0);
                } else {
                    matchedArgs[i] = null;
                }
            }
            try {
                return (org.bukkit.event.Event) ctor.newInstance(matchedArgs);
            } catch (Throwable ignored) {}
        }
        return null;
    }

    private static boolean isParamCompatible(Class<?> pt, Object arg) {
        if (arg instanceof LazyBlockState) return pt == org.bukkit.block.BlockState.class;
        if (arg == MissingEntity.INSTANCE) return org.bukkit.command.CommandSender.class.isAssignableFrom(pt);
        if (pt.isAssignableFrom(arg.getClass())) return true;
        if ((pt == boolean.class || pt == Boolean.class) && arg instanceof Boolean) return true;
        if ((pt == int.class || pt == Integer.class) && arg instanceof Number) return true;
        if ((pt == double.class || pt == Double.class) && arg instanceof Number) return true;
        if ((pt == float.class || pt == Float.class) && arg instanceof Number) return true;
        if ((pt == long.class || pt == Long.class) && arg instanceof Number) return true;
        if ((pt == short.class || pt == Short.class) && arg instanceof Number) return true;
        if ((pt == byte.class || pt == Byte.class) && arg instanceof Number) return true;
        return false;
    }

    private static Object convertArgument(Class<?> pt, Object arg) {
        if (arg instanceof LazyBlockState lazy) return lazy.block().getState();
        if (arg instanceof Number n) {
            if (pt == int.class || pt == Integer.class) return n.intValue();
            if (pt == double.class || pt == Double.class) return n.doubleValue();
            if (pt == float.class || pt == Float.class) return n.floatValue();
            if (pt == long.class || pt == Long.class) return n.longValue();
            if (pt == short.class || pt == Short.class) return n.shortValue();
            if (pt == byte.class || pt == Byte.class) return n.byteValue();
        }
        return arg;
    }

    @Nullable
    public static Player getPlayer(@NotNull String uuidStr) {
        try {
            java.util.UUID uuid = java.util.UUID.fromString(uuidStr);
            Player player = Bukkit.getServer() != null ? Bukkit.getServer().getPlayer(uuid) : null;
            if (player == null && org.patchbukkit.bootstrap.HeadlessPaperServer.isBooted()) {
                var playerList = org.patchbukkit.bootstrap.HeadlessPaperServer.get().getPlayerList();
                if (playerList != null) {
                    var serverPlayer = playerList.getPlayer(uuid);
                    if (serverPlayer != null) {
                        return serverPlayer.getBukkitEntity();
                    }
                }
                String fallbackName = PRELOGIN_PLAYER_NAMES.getOrDefault(uuid, "Player");
                var sp = org.patchbukkit.network.VirtualChannelManager.getInstance()
                    .getOrCreateServerPlayer(uuid, fallbackName, -1);
                if (sp != null) {
                    return sp.getBukkitEntity();
                }
            }
            return player;
        } catch (IllegalArgumentException e) {
            return null;
        }
    }

    @Nullable
    private static World eventWorld(boolean known, patchbukkit.common.UUID uuid) {
        return known ? getWorld(uuid.getValue()) : defaultWorld();
    }

    private static Location location(World world, patchbukkit.common.Vec3 pos, float yaw, float pitch) {
        return new Location(world, pos.getX(), pos.getY(), pos.getZ(), yaw, pitch);
    }

    /** The snapshot of the end gateway at {@code pos}, or null if there is none (Paper then fires the plain event). */
    @Nullable
    private static org.bukkit.block.EndGateway endGateway(@Nullable World world, patchbukkit.common.BlockPosition pos) {
        if (world == null) return null;
        return world.getBlockAt(pos.getX(), pos.getY(), pos.getZ()).getState() instanceof org.bukkit.block.EndGateway gateway
            ? gateway
            : null;
    }

    private static org.bukkit.util.Vector vector(patchbukkit.common.Vec3 v) {
        return new org.bukkit.util.Vector(v.getX(), v.getY(), v.getZ());
    }

    private static patchbukkit.common.Vec3 protoVec3(double x, double y, double z) {
        return patchbukkit.common.Vec3.newBuilder().setX(x).setY(y).setZ(z).build();
    }

    private static Block blockAt(World world, patchbukkit.common.BlockPosition pos) {
        return world.getBlockAt(pos.getX(), pos.getY(), pos.getZ());
    }

    private static java.util.List<Block> blocksAt(World world, java.util.List<patchbukkit.common.BlockPosition> positions) {
        java.util.List<Block> blocks = new java.util.ArrayList<>(positions.size());
        for (var pos : positions) blocks.add(blockAt(world, pos));
        return blocks;
    }

    private static java.util.List<patchbukkit.common.BlockPosition> positionsOf(java.util.List<Block> blocks) {
        return blocks.stream()
            .map(b -> patchbukkit.common.BlockPosition.newBuilder().setX(b.getX()).setY(b.getY()).setZ(b.getZ()).build())
            .toList();
    }

    /** The state the block will have after the event, as Paper hands it to plugins. */
    private static org.bukkit.block.BlockState changedState(Block block, String newState) {
        org.bukkit.block.BlockState state = block.getState();
        state.setBlockData(Bukkit.createBlockData(newState));
        return state;
    }

    private static ItemStack itemStack(patchbukkit.itemstack.ItemStack item) {
        return org.bukkit.craftbukkit.inventory.CraftItemStack.asBukkitCopy(
            org.patchbukkit.bootstrap.InventoryBridge.protoToNms(item));
    }

    private static ItemStack itemStack(@Nullable ItemStack item) {
        return item == null ? ItemStack.empty() : item.clone();
    }

    /** Paper's {@code MerchantOffer.asBukkit()}: a {@code CraftMerchantRecipe} of the offer. */
    private static org.bukkit.inventory.MerchantRecipe merchantRecipe(patchbukkit.events.MerchantRecipe recipe) {
        var craft = new org.bukkit.craftbukkit.inventory.CraftMerchantRecipe(
            itemStack(recipe.getResult()), recipe.getUses(), recipe.getMaxUses(), recipe.getExperienceReward(),
            recipe.getVillagerExperience(), recipe.getPriceMultiplier(), recipe.getDemand(), recipe.getSpecialPrice(),
            false);
        craft.setIngredients(recipe.getIngredientsList().stream().map(PatchBukkitEventFactory::itemStack).toList());
        return craft;
    }

    private static patchbukkit.events.MerchantRecipe protoMerchantRecipe(org.bukkit.inventory.MerchantRecipe recipe) {
        var out = patchbukkit.events.MerchantRecipe.newBuilder()
            .setResult(protoItem(recipe.getResult()))
            .setUses(recipe.getUses())
            .setMaxUses(recipe.getMaxUses())
            .setExperienceReward(recipe.hasExperienceReward())
            .setVillagerExperience(recipe.getVillagerExperience())
            .setPriceMultiplier(recipe.getPriceMultiplier())
            .setDemand(recipe.getDemand())
            .setSpecialPrice(recipe.getSpecialPrice());
        // CraftMerchantRecipe.toMinecraft uses the first two ingredients.
        recipe.getIngredients().stream().limit(2).forEach(item -> out.addIngredients(protoItem(item)));
        return out.build();
    }

    private static patchbukkit.itemstack.ItemStack protoItem(@Nullable ItemStack item) {
        return org.patchbukkit.bootstrap.InventoryBridge.nmsToProto(
            org.bukkit.craftbukkit.inventory.CraftItemStack.asNMSCopy(item));
    }

    /** The stack that is about to wear out. Pumpkin only tells its type. */
    private static ItemStack wornItem(Player player, org.bukkit.Material type) {
        var inventory = player.getInventory();
        for (var slot : org.bukkit.inventory.EquipmentSlot.values()) {
            if (player.canUseEquipmentSlot(slot)
                    && inventory.getItem(slot) instanceof ItemStack item && item.getType() == type) {
                return item;
            }
        }
        return new ItemStack(type);
    }

    static org.bukkit.block.BlockFace blockFace(String name) {
        return org.bukkit.block.BlockFace.valueOf(name.toUpperCase(java.util.Locale.ROOT));
    }

    static org.bukkit.inventory.EquipmentSlot hand(boolean offHand) {
        return offHand ? org.bukkit.inventory.EquipmentSlot.OFF_HAND : org.bukkit.inventory.EquipmentSlot.HAND;
    }

    /** The shooter of a projectile, or the entity itself. */
    private static Entity shooterOf(Entity entity) {
        return entity instanceof org.bukkit.entity.Projectile projectile
            && projectile.getShooter() instanceof Entity shooter ? shooter : entity;
    }

    static org.bukkit.damage.DamageSource damageSource(
        org.bukkit.damage.DamageType type, @Nullable Entity direct, @Nullable Entity causing
    ) {
        var source = org.bukkit.damage.DamageSource.builder(type);
        if (direct != null) source.withDirectEntity(direct);
        if (causing != null) source.withCausingEntity(causing);
        return source.build();
    }

    /** The item frame or painting a player is about to place, which is in no world yet. */
    private static org.bukkit.entity.Hanging unplacedHanging(
        String type, @Nullable String paintingVariant, Block block, org.bukkit.block.BlockFace face
    ) {
        var level = ((org.bukkit.craftbukkit.CraftWorld) block.getWorld()).getHandle();
        var direction = org.bukkit.craftbukkit.block.CraftBlock.blockFaceToNotch(face);
        var pos = new net.minecraft.core.BlockPos(block.getX(), block.getY(), block.getZ());
        var entity = switch (type) {
            case "painting" -> new net.minecraft.world.entity.decoration.painting.Painting(
                level, pos, direction,
                level.registryAccess().lookupOrThrow(net.minecraft.core.registries.Registries.PAINTING_VARIANT)
                    .listElements()
                    .filter(variant -> paintingVariant == null
                        || variant.key().identifier().equals(net.minecraft.resources.Identifier.parse(paintingVariant)))
                    .findFirst().orElseThrow());
            case "glow_item_frame" -> new net.minecraft.world.entity.decoration.GlowItemFrame(level, pos, direction);
            default -> new net.minecraft.world.entity.decoration.ItemFrame(level, pos, direction);
        };
        return (org.bukkit.entity.Hanging) entity.getBukkitEntity();
    }

    /** The falling block that is about to leave {@code block}, which is in no world yet. */
    private static Entity blockAboutToFall(Block block) {
        var craftBlock = (org.bukkit.craftbukkit.block.CraftBlock) block;
        return new net.minecraft.world.entity.item.FallingBlockEntity(
            ((org.bukkit.craftbukkit.CraftWorld) block.getWorld()).getHandle(),
            block.getX() + 0.5, block.getY(), block.getZ() + 0.5, craftBlock.getBlockState()
        ).getBukkitEntity();
    }

    /** Makes the most specific damage event, like Paper's {@code CraftEventFactory.handleEntityDamageEvent}. */
    private static org.bukkit.event.entity.EntityDamageEvent damageEvent(Entity entity, EntityDamageEvent ev) {
        String type = ev.getDamageType().toLowerCase(java.util.Locale.ROOT).replace("minecraft:", "");
        org.bukkit.damage.DamageType damageType = mapDamageType(type);
        Entity causing = ev.hasCausingEntityId() ? getEntity(ev.getCausingEntityId()) : null;
        Entity damager = ev.hasDamagerId() ? getEntity(ev.getDamagerId()) : causing;
        var source = damageSource(damageType, damager, causing);
        var modifiers = EntityEvents.damageModifiers(ev);
        var functions = EntityEvents.damageFunctions(ev);
        var knownCause = ev.getKnownCause().isEmpty()
            ? null
            : org.bukkit.event.entity.EntityDamageEvent.DamageCause.valueOf(ev.getKnownCause());
        if (damager != null) {
            return new org.bukkit.event.entity.EntityDamageByEntityEvent(
                damager, entity, knownCause != null ? knownCause : entityDamageCause(type, damager), source,
                modifiers, functions, ev.getCritical());
        }
        Block block = ev.hasDamagerPos() ? blockAt(entity.getWorld(), ev.getDamagerPos()) : touchedBlock(type, entity);
        if (block != null || type.equals("out_of_world") || type.equals("lava")) {
            boolean fixedCause = type.equals("out_of_world") || type.equals("lava");
            return new org.bukkit.event.entity.EntityDamageByBlockEvent(
                block, block == null ? null : block.getState(), entity,
                knownCause != null && !fixedCause ? knownCause : blockDamageCause(type), source, modifiers, functions);
        }
        return new org.bukkit.event.entity.EntityDamageEvent(
            entity,
            knownCause != null
                ? knownCause
                : mapDamageCause(type, org.bukkit.event.entity.EntityDamageEvent.DamageCause.CUSTOM),
            source, modifiers, functions);
    }

    private static org.bukkit.event.entity.EntityDamageEvent.DamageCause entityDamageCause(String type, Entity damager) {
        return switch (type) {
            case "fireworks", "explosion", "player_explosion" -> damager instanceof org.bukkit.entity.TNTPrimed
                ? org.bukkit.event.entity.EntityDamageEvent.DamageCause.BLOCK_EXPLOSION
                : org.bukkit.event.entity.EntityDamageEvent.DamageCause.ENTITY_EXPLOSION;
            default -> {
                if (damager instanceof org.bukkit.entity.ThrownPotion) {
                    yield org.bukkit.event.entity.EntityDamageEvent.DamageCause.MAGIC;
                }
                if (damager instanceof org.bukkit.entity.Projectile) {
                    yield org.bukkit.event.entity.EntityDamageEvent.DamageCause.PROJECTILE;
                }
                yield switch (type) {
                    case "thorns", "sonic_boom", "falling_stalactite", "falling_block", "falling_anvil",
                         "lightning_bolt", "dragon_breath", "magic" ->
                        mapDamageCause(type, org.bukkit.event.entity.EntityDamageEvent.DamageCause.ENTITY_ATTACK);
                    default -> org.bukkit.event.entity.EntityDamageEvent.DamageCause.ENTITY_ATTACK;
                };
            }
        };
    }

    private static org.bukkit.event.entity.EntityDamageEvent.DamageCause blockDamageCause(String type) {
        return switch (type) {
            case "out_of_world" -> org.bukkit.event.entity.EntityDamageEvent.DamageCause.VOID;
            case "lava" -> org.bukkit.event.entity.EntityDamageEvent.DamageCause.LAVA;
            case "cactus", "sweet_berry_bush", "stalagmite", "hot_floor", "campfire" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.CONTACT;
            case "magic" -> org.bukkit.event.entity.EntityDamageEvent.DamageCause.MAGIC;
            case "in_fire" -> org.bukkit.event.entity.EntityDamageEvent.DamageCause.FIRE;
            case "bad_respawn_point" -> org.bukkit.event.entity.EntityDamageEvent.DamageCause.BLOCK_EXPLOSION;
            default -> org.bukkit.event.entity.EntityDamageEvent.DamageCause.CUSTOM;
        };
    }

    /** The block that hurts by touching it. Pumpkin does not say where it is. */
    @Nullable
    private static Block touchedBlock(String type, Entity entity) {
        java.util.function.Predicate<org.bukkit.Material> hurts = switch (type) {
            case "cactus" -> material -> material == org.bukkit.Material.CACTUS;
            case "sweet_berry_bush" -> material -> material == org.bukkit.Material.SWEET_BERRY_BUSH;
            case "stalagmite" -> material -> material == org.bukkit.Material.POINTED_DRIPSTONE;
            case "hot_floor" -> material -> material == org.bukkit.Material.MAGMA_BLOCK;
            case "campfire" -> org.bukkit.Tag.CAMPFIRES::isTagged;
            case "lava" -> material -> material == org.bukkit.Material.LAVA;
            case "in_fire" -> org.bukkit.Tag.FIRE::isTagged;
            default -> null;
        };
        if (hurts == null) return null;
        var box = entity.getBoundingBox().expand(0.1);
        for (int x = (int) Math.floor(box.getMinX()); x <= Math.floor(box.getMaxX()); x++) {
            for (int y = (int) Math.floor(box.getMinY()); y <= Math.floor(box.getMaxY()); y++) {
                for (int z = (int) Math.floor(box.getMinZ()); z <= Math.floor(box.getMaxZ()); z++) {
                    Block block = entity.getWorld().getBlockAt(x, y, z);
                    if (hurts.test(block.getType())) return block;
                }
            }
        }
        return null;
    }

    private static org.bukkit.ExplosionResult explosionResult(boolean triggersBlocks, boolean dropDecay) {
        if (triggersBlocks) return org.bukkit.ExplosionResult.TRIGGER_BLOCK;
        return dropDecay ? org.bukkit.ExplosionResult.DESTROY_WITH_DECAY : org.bukkit.ExplosionResult.DESTROY;
    }

    /**
     * A click in a Pumpkin menu. Paper's view only shows the same slots when the player clicks in
     * their own inventory; otherwise its raw slot points at another item, so the clicked item comes
     * from Pumpkin and the view is never written.
     */
    /**
     * The click event built from what Pumpkin sent, for screens that cannot be shown in Paper.
     * It never writes into Paper's view while being built.
     */
    private static org.bukkit.event.Event pumpkinClick(Player player, InventoryClickEvent ev) {
        // Paper makes no InventoryClickEvent for a drag (QUICK_CRAFT); its end would be an
        // InventoryDragEvent, which needs the menu Paper could not show here.
        if (ev.getMode() == 5) return null;
        org.bukkit.inventory.InventoryView view = player.getOpenInventory();
        int rawSlot = ev.getRawSlot();
        org.bukkit.event.inventory.InventoryType.SlotType slotType;
        try {
            slotType = rawSlot < 0
                ? org.bukkit.event.inventory.InventoryType.SlotType.OUTSIDE
                : view.getSlotType(rawSlot);
        } catch (Throwable ignored) {
            slotType = org.bukkit.event.inventory.InventoryType.SlotType.CONTAINER;
        }
        String rawClick = ev.getClickType();
        org.bukkit.event.inventory.ClickType clickType = switch (rawClick) {
            case "Right" -> org.bukkit.event.inventory.ClickType.RIGHT;
            case "ShiftLeft" -> org.bukkit.event.inventory.ClickType.SHIFT_LEFT;
            case "ShiftRight" -> org.bukkit.event.inventory.ClickType.SHIFT_RIGHT;
            case "Middle" -> org.bukkit.event.inventory.ClickType.MIDDLE;
            case "Drop" -> org.bukkit.event.inventory.ClickType.DROP;
            case "ControlDrop" -> org.bukkit.event.inventory.ClickType.CONTROL_DROP;
            case "DoubleClick" -> org.bukkit.event.inventory.ClickType.DOUBLE_CLICK;
            case "SwapOffhand" -> org.bukkit.event.inventory.ClickType.SWAP_OFFHAND;
            default -> rawClick.startsWith("NumberKey")
                ? org.bukkit.event.inventory.ClickType.NUMBER_KEY
                : org.bukkit.event.inventory.ClickType.LEFT;
        };
        org.bukkit.event.inventory.InventoryAction action = switch (clickType) {
            case RIGHT -> org.bukkit.event.inventory.InventoryAction.PICKUP_HALF;
            case SHIFT_LEFT, SHIFT_RIGHT -> org.bukkit.event.inventory.InventoryAction.MOVE_TO_OTHER_INVENTORY;
            case NUMBER_KEY, SWAP_OFFHAND -> org.bukkit.event.inventory.InventoryAction.HOTBAR_SWAP;
            case MIDDLE -> org.bukkit.event.inventory.InventoryAction.CLONE_STACK;
            case DROP -> org.bukkit.event.inventory.InventoryAction.DROP_ONE_SLOT;
            case CONTROL_DROP -> org.bukkit.event.inventory.InventoryAction.DROP_ALL_SLOT;
            case DOUBLE_CLICK -> org.bukkit.event.inventory.InventoryAction.COLLECT_TO_CURSOR;
            default -> org.bukkit.event.inventory.InventoryAction.PICKUP_ALL;
        };
        ItemStack clicked = null;
        if (ev.hasClickedItem() && ev.getClickedItem().getAmount() > 0) {
            clicked = itemStack(ev.getClickedItem());
        } else if (!ev.getClickedItemName().isEmpty() && ev.getClickedItemCount() > 0) {
            org.bukkit.Material mat = org.bukkit.Material.matchMaterial(ev.getClickedItemName());
            if (mat != null) clicked = new ItemStack(mat, ev.getClickedItemCount());
        }
        ItemStack cursor = ev.hasCursorItem() && ev.getCursorItem().getAmount() > 0
            ? itemStack(ev.getCursorItem())
            : ItemStack.empty();
        boolean ownInventory = ev.getWindowId() == 0
            && view.getType() == org.bukkit.event.inventory.InventoryType.CRAFTING;
        PumpkinInventoryClickEvent click = new PumpkinInventoryClickEvent(
            view, slotType, rawSlot, clickType, action, ev.getHotbarButton(), ownInventory, clicked, cursor,
            player instanceof org.bukkit.craftbukkit.entity.CraftPlayer cp ? cp.getHandle() : null,
            ev.getWindowId()
        );
        // Like Paper's packet listener: a spectator's click starts cancelled.
        if (player.getGameMode() == org.bukkit.GameMode.SPECTATOR) click.setCancelled(true);
        return click;
    }

    /**
     * Setters write the Pumpkin screen at once, as Paper's write its live menu, so Pumpkin clicks
     * with them (or keeps them when the click is cancelled). Paper's own copies of a Pumpkin
     * screen, the cursor and the 2x2 grid are not written: nothing would bring them to Pumpkin
     * and they could come back as extra items later. Slots of the player's own inventory in the
     * 2x2 view are Paper's real inventory, which goes to Pumpkin itself.
     */
    static final class PumpkinInventoryClickEvent extends org.bukkit.event.inventory.InventoryClickEvent {
        private final boolean sameSlots;
        private ItemStack clicked;
        private ItemStack cursor;
        @Nullable
        private final net.minecraft.server.level.ServerPlayer owner;
        private final int windowId;
        private boolean changed;

        PumpkinInventoryClickEvent(
            org.bukkit.inventory.InventoryView view,
            org.bukkit.event.inventory.InventoryType.SlotType type,
            int rawSlot,
            org.bukkit.event.inventory.ClickType click,
            org.bukkit.event.inventory.InventoryAction action,
            int key,
            boolean sameSlots,
            ItemStack clicked,
            ItemStack cursor,
            @Nullable net.minecraft.server.level.ServerPlayer owner,
            int windowId
        ) {
            super(view, type, rawSlot, click, action, key);
            this.sameSlots = sameSlots;
            this.clicked = clicked;
            this.cursor = cursor;
            this.owner = owner;
            this.windowId = windowId;
        }

        /** A plugin's own menu in Paper is not the Pumpkin screen: then only this event changes. */
        private boolean pushes() {
            return owner != null && !org.patchbukkit.bootstrap.NativeMenus.hasPluginMenu(owner);
        }

        /** Puts the stack into the slot ({@code slot >= 0}) or on the cursor of the Pumpkin screen. */
        private void push(int slot, @Nullable ItemStack stack) {
            try {
                net.minecraft.world.item.ItemStack nms = stack == null
                    ? net.minecraft.world.item.ItemStack.EMPTY
                    : org.bukkit.craftbukkit.inventory.CraftItemStack.asNMSCopy(stack);
                org.patchbukkit.bootstrap.NativeMenus.setScreenSlot(owner.getUUID(), windowId, slot, nms);
            } catch (Throwable t) {
                LOGGER.log(Level.FINE, "[PatchBukkit] Failed to send a click event change to Luxurious", t);
            }
        }

        /** The cursor of the player in Pumpkin, where the click happens. */
        @Override
        public ItemStack getCursor() {
            return cursor;
        }

        @Override
        @SuppressWarnings("deprecation")
        public void setCursor(ItemStack stack) {
            if (pushes()) {
                cursor = stack == null ? ItemStack.empty() : stack;
                push(-1, cursor);
                return;
            }
            super.setCursor(stack);
            cursor = stack == null ? ItemStack.empty() : stack;
        }

        @Override
        public ItemStack getCurrentItem() {
            if (changed) return clicked;
            if (sameSlots) {
                ItemStack shown = super.getCurrentItem();
                if (shown != null && !shown.getType().isAir()) return shown;
            }
            return clicked;
        }

        @Override
        public void setCurrentItem(ItemStack stack) {
            if (getSlotType() != org.bukkit.event.inventory.InventoryType.SlotType.OUTSIDE
                && pushes() && (!sameSlots || getRawSlot() < 5)) {
                clicked = stack;
                changed = true;
                push(getRawSlot(), stack);
                return;
            }
            if (sameSlots) {
                super.setCurrentItem(stack);
            }
            clicked = stack;
        }

        @Override
        public String getEventName() {
            return "InventoryClickEvent";
        }
    }

    @Nullable
    private static World defaultWorld() {
        return Bukkit.getWorlds().isEmpty() ? null : Bukkit.getWorlds().get(0);
    }

    @NotNull
    public static org.bukkit.event.entity.EntityDamageEvent.DamageCause mapDamageCause(
        @Nullable String raw,
        @NotNull org.bukkit.event.entity.EntityDamageEvent.DamageCause fallback
    ) {
        if (raw == null || raw.isEmpty()) return fallback;
        String key = raw.trim().toLowerCase(java.util.Locale.ROOT);
        if (key.startsWith("minecraft:")) {
            key = key.substring("minecraft:".length());
        }
        return switch (key) {
            case "mob_attack", "mob_attack_no_aggro", "player_attack", "sting", "mace_smash", "spear" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.ENTITY_ATTACK;
            case "sweep_attack", "entity_sweep_attack" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.ENTITY_SWEEP_ATTACK;
            case "arrow", "trident", "mob_projectile", "spit", "wind_charge", "fireball", "unattributed_fireball", "wither_skull", "thrown" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.PROJECTILE;
            case "fall", "ender_pearl" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.FALL;
            case "stalagmite", "falling_block", "falling_anvil", "falling_stalactite" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.FALLING_BLOCK;
            case "in_fire", "infire", "campfire" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.FIRE;
            case "on_fire", "onfire" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.FIRE_TICK;
            case "lava" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.LAVA;
            case "hot_floor", "hotfloor" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.HOT_FLOOR;
            case "drown" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.DROWNING;
            case "cactus", "sweet_berry_bush", "sweetberrybush" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.CONTACT;
            case "explosion", "bad_respawn_point" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.BLOCK_EXPLOSION;
            case "player_explosion", "fireworks" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.ENTITY_EXPLOSION;
            case "magic", "indirect_magic" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.MAGIC;
            case "wither" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.WITHER;
            case "poison" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.POISON;
            case "outside_border" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.WORLD_BORDER;
            case "out_of_world", "void" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.VOID;
            case "starve" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.STARVATION;
            case "in_wall", "suffocation" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.SUFFOCATION;
            case "lightning_bolt", "lightningbolt", "lightning" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.LIGHTNING;
            case "freeze" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.FREEZE;
            case "sonic_boom" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.SONIC_BOOM;
            case "fly_into_wall", "flyintowall" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.FLY_INTO_WALL;
            case "cramming" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.CRAMMING;
            case "thorns" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.THORNS;
            case "dragon_breath", "dragonbreath" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.DRAGON_BREATH;
            case "dry_out", "dryout" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.DRYOUT;
            case "generic_kill", "kill" ->
                org.bukkit.event.entity.EntityDamageEvent.DamageCause.KILL;
            default -> {
                try {
                    yield org.bukkit.event.entity.EntityDamageEvent.DamageCause.valueOf(key.toUpperCase(java.util.Locale.ROOT));
                } catch (Throwable ignored) {
                    yield fallback;
                }
            }
        };
    }

    @NotNull
    public static org.bukkit.damage.DamageType mapDamageType(@Nullable String raw) {
        if (raw == null || raw.isEmpty()) return org.bukkit.damage.DamageType.GENERIC;
        String key = raw.trim().toLowerCase(java.util.Locale.ROOT);
        if (key.startsWith("minecraft:")) {
            key = key.substring("minecraft:".length());
        }
        org.bukkit.damage.DamageType type = io.papermc.paper.registry.RegistryAccess.registryAccess()
            .getRegistry(io.papermc.paper.registry.RegistryKey.DAMAGE_TYPE)
            .get(org.bukkit.NamespacedKey.minecraft(key));
        return type != null ? type : org.bukkit.damage.DamageType.GENERIC;
    }

    @Nullable
    public static Entity getEntityByUuid(@NotNull String uuidStr) {
        try {
            java.util.UUID uuid = java.util.UUID.fromString(uuidStr);
            return org.patchbukkit.bootstrap.EntityBridge.getOrMirrorEntityByUuid(uuid);
        } catch (IllegalArgumentException e) {
            return null;
        }
    }

    @Nullable
    public static Entity getEntity(int entityId) {
        return org.patchbukkit.bootstrap.HeadlessPaperServer.isBooted()
            ? org.patchbukkit.bootstrap.EntityBridge.getOrMirrorEntityById(entityId)
            : null;
    }

    @Nullable
    public static World getWorld(@NotNull String uuidStr) {
        try {
            java.util.UUID uuid = java.util.UUID.fromString(uuidStr);
            if (org.patchbukkit.bootstrap.HeadlessPaperServer.isBooted()) {
                World w = org.patchbukkit.bootstrap.HeadlessPaperServer.get().server.getWorld(uuid);
                if (w != null) return w;
            }
            return Bukkit.getWorld(uuid);
        } catch (Exception e) {
            return Bukkit.getWorlds().isEmpty() ? null : Bukkit.getWorlds().get(0);
        }
    }

    public static class PatchBukkitStatusClient implements com.destroystokyo.paper.network.StatusClient {
        private final java.net.InetSocketAddress address;
        private final int protocolVersion;

        public PatchBukkitStatusClient(java.net.InetSocketAddress address, int protocolVersion) {
            this.address = address;
            this.protocolVersion = protocolVersion;
        }

        @Override
        public java.net.SocketAddress getSocketAddress() {
            return address;
        }

        @Override
        public java.net.InetSocketAddress getAddress() {
            return address;
        }

        @Override
        public int getProtocolVersion() {
            return protocolVersion;
        }

        @Override
        public java.net.InetSocketAddress getVirtualHost() {
            return address;
        }

        @Override
        public boolean isLegacy() {
            return false;
        }
    }

    public static class PatchBukkitServerListPingEvent extends com.destroystokyo.paper.event.server.PaperServerListPingEvent {
        public PatchBukkitServerListPingEvent(
            com.destroystokyo.paper.network.StatusClient client,
            Component motd,
            int numPlayers,
            int maxPlayers,
            String version,
            int protocolVersion,
            org.bukkit.util.CachedServerIcon favicon
        ) {
            super(client, motd, numPlayers, maxPlayers, version, protocolVersion, favicon);
        }

        @Override
        protected Object[] getOnlinePlayers() {
            try {
                if (Bukkit.getServer() != null) {
                    return Bukkit.getOnlinePlayers().toArray();
                }
            } catch (Throwable ignored) {
            }
            return new Object[0];
        }
    }
}
