package org.patchbukkit.bootstrap;

import com.mojang.brigadier.ParseResults;
import com.mojang.brigadier.tree.LiteralCommandNode;
import io.papermc.paper.command.brigadier.PaperCommands;
import io.papermc.paper.command.brigadier.bukkit.BukkitCommandNode;
import io.papermc.paper.plugin.configuration.PluginMeta;
import java.util.ArrayList;
import java.util.Collection;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.logging.Level;
import java.util.logging.Logger;
import net.bytebuddy.ByteBuddy;
import net.bytebuddy.agent.ByteBuddyAgent;
import net.bytebuddy.asm.Advice;
import net.bytebuddy.dynamic.loading.ClassReloadingStrategy;
import net.bytebuddy.matcher.ElementMatchers;
import net.kyori.adventure.text.Component;
import net.kyori.adventure.text.event.HoverEvent;
import net.kyori.adventure.text.format.NamedTextColor;
import net.minecraft.commands.CommandSourceStack;
import org.bukkit.command.Command;
import org.bukkit.craftbukkit.CraftServer;
import org.patchbukkit.bridge.BridgeUtils;
import org.spigotmc.AsyncCatcher;
import patchbukkit.bridge.NativeBridgeFfi;
import patchbukkit.command.ExecuteBuiltinCommandRequest;
import patchbukkit.command.RegisterCommandRequest;

/**
 * Bridges commands registered in Paper's Brigadier dispatcher and CraftCommandMap
 * into Pumpkin's command tree over FFI.
 */
public final class CommandBridge {

    private static final Logger LOGGER = Logger.getLogger("PatchBukkit");
    private static final Set<String> REGISTERED_COMMANDS = ConcurrentHashMap.newKeySet();
    private static final Set<String> VANILLA_COMMANDS = ConcurrentHashMap.newKeySet();

    private CommandBridge() {}

    public static void patch() {
        BridgePatcher.register(
            PaperCommands.class,
            "CommandBridge",
            builder -> builder.visit(Advice.to(RegisterBrigadierAdvice.class).on(
                ElementMatchers.named("registerWithFlagsInternal")
            ))
        );

        BridgePatcher.register(
            org.bukkit.command.SimpleCommandMap.class,
            "CommandBridge",
            builder -> builder
                .visit(Advice.to(RegisterSimpleCommandAdvice.class).on(
                    ElementMatchers.named("register")
                        .and(ElementMatchers.takesArguments(String.class, String.class, Command.class))
                ))
                .visit(Advice.to(RegisterSimpleCommand2ArgAdvice.class).on(
                    ElementMatchers.named("register")
                        .and(ElementMatchers.takesArguments(String.class, Command.class))
                ))
                .visit(Advice.to(RegisterSimpleCommand4ArgAdvice.class).on(
                    ElementMatchers.named("register")
                        .and(ElementMatchers.takesArguments(String.class, Command.class, boolean.class, String.class))
                ))
        );

        BridgePatcher.register(
            net.minecraft.commands.Commands.class,
            "CommandBridge",
            builder -> builder.visit(Advice.to(PerformCommandAdvice.class).on(
                ElementMatchers.named("performCommand").and(ElementMatchers.takesArguments(3))
            ))
        );

        BridgePatcher.register(
            CraftServer.class,
            "CommandBridge",
            builder -> builder.visit(Advice.to(SyncCommandsAdvice.class).on(
                ElementMatchers.named("syncCommands")
                    .and(ElementMatchers.takesNoArguments())
            ))
        );

        BridgePatcher.registerByName(
            "io.papermc.paper.command.brigadier.bukkit.BukkitBrigForwardingMap",
            "CommandBridge",
            builder -> builder.visit(Advice.to(PutForwardingMapAdvice.class).on(
                ElementMatchers.named("put")
                    .and(ElementMatchers.takesArguments(String.class, Command.class))
            ))
        );
    }

    public static class RegisterBrigadierAdvice {
        @Advice.OnMethodExit(suppress = Throwable.class)
        public static void onExit(
            @Advice.Argument(0) PluginMeta pluginMeta,
            @Advice.Argument(3) LiteralCommandNode<?> node,
            @Advice.Argument(4) String description,
            @Advice.Argument(5) Collection<String> aliases
        ) {
            if (node != null) {
                CommandBridge.onBrigadierCommandRegistered(pluginMeta, node.getLiteral(), description, aliases);
            }
        }
    }

    public static class RegisterSimpleCommandAdvice {
        @Advice.OnMethodExit(suppress = Throwable.class)
        public static void onExit(
            @Advice.This org.bukkit.command.SimpleCommandMap map,
            @Advice.Argument(0) String label,
            @Advice.Argument(1) String fallbackPrefix,
            @Advice.Argument(2) Command command
        ) {
            CommandBridge.onSimpleCommandMapRegister(map, label, fallbackPrefix, command);
        }
    }

    public static class RegisterSimpleCommand2ArgAdvice {
        @Advice.OnMethodExit(suppress = Throwable.class)
        public static void onExit(
            @Advice.This org.bukkit.command.SimpleCommandMap map,
            @Advice.Argument(0) String fallbackPrefix,
            @Advice.Argument(1) Command command
        ) {
            if (command != null) {
                CommandBridge.onSimpleCommandMapRegister(map, command.getName(), fallbackPrefix, command);
            }
        }
    }

    public static class RegisterSimpleCommand4ArgAdvice {
        @Advice.OnMethodExit(suppress = Throwable.class)
        public static void onExit(
            @Advice.This org.bukkit.command.SimpleCommandMap map,
            @Advice.Argument(0) String label,
            @Advice.Argument(1) Command command,
            @Advice.Argument(2) boolean isAlias,
            @Advice.Argument(3) String fallbackPrefix
        ) {
            if (command != null && label != null) {
                CommandBridge.onSimpleCommandMapRegister(map, label, fallbackPrefix, command);
            }
        }
    }

    public static class SyncCommandsAdvice {
        @Advice.OnMethodExit(suppress = Throwable.class)
        public static void onExit() {
            if (HeadlessPaperServer.isBooted() && HeadlessPaperServer.get() != null) {
                CommandBridge.syncAll(HeadlessPaperServer.get());
            }
        }
    }

    public static class PutForwardingMapAdvice {
        @Advice.OnMethodExit(suppress = Throwable.class)
        public static void onExit(
            @Advice.Argument(0) String key,
            @Advice.Argument(1) Command command
        ) {
            if (key != null && command != null) {
                CommandBridge.onSimpleCommandMapRegister(null, key, null, command);
            }
        }
    }

    public static void onSimpleCommandMapRegister(
        org.bukkit.command.SimpleCommandMap map,
        String label,
        String fallbackPrefix,
        Command command
    ) {
        if (label == null || command == null) return;
        LOGGER.fine("[PatchBukkit] onSimpleCommandMapRegister: label='" + label + "' prefix='" + fallbackPrefix + "' cmd=" + command.getClass().getName() + " (" + command.getName() + ")");
        onBukkitCommandRegistered(label, fallbackPrefix, command);
    }

    public static class PerformCommandAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static boolean onEnter(
            @Advice.Argument(0) ParseResults<CommandSourceStack> results,
            @Advice.Argument(1) String command
        ) {
            return performInPumpkin(results, command);
        }
    }

    /**
     * Vanilla commands change the real world, so Pumpkin runs them. Scoreboards and teams are the exception:
     * the ones plugins see through the API are in this server.
     */
    public static boolean performInPumpkin(ParseResults<CommandSourceStack> results, String command) {
        AsyncCatcher.catchOp("Cannot perform command async");
        var nodes = results.getContext().getNodes();
        if (nodes.isEmpty()) return false;
        var root = nodes.getFirst().getNode();
        if (root.apiCommandMeta != null || (Object) root instanceof BukkitCommandNode) return false;
        // Commands of the Brigadier API, Paper's own included, are parsed with a copy that lacks this mark.
        var registered = PaperCommands.INSTANCE.getDispatcherInternal().getRoot().getChild(root.getName());
        if (registered != null && (registered.apiCommandMeta != null || (Object) registered instanceof BukkitCommandNode)) {
            return false;
        }
        String name = root.getName();
        if (name.startsWith("minecraft:")) name = name.substring("minecraft:".length());
        if (name.equals("scoreboard") || name.equals("team") || name.equals("trigger")) return false;

        int arguments = command.indexOf(' ');
        var request = ExecuteBuiltinCommandRequest.newBuilder()
            .setCommand(arguments < 0 ? name : name + command.substring(arguments));
        if (results.getContext().getSource().getBukkitSender() instanceof org.bukkit.entity.Player player) {
            request.setPlayerUuid(BridgeUtils.convertUuid(player.getUniqueId()));
        }
        var response = NativeBridgeFfi.executeBuiltinCommand(request.build());
        return response != null && response.getFound();
    }

    private static boolean isVanillaCommand(Command command) {
        if (command == null) return false;
        if (command instanceof org.bukkit.command.PluginIdentifiableCommand) return false;
        if (command instanceof org.bukkit.craftbukkit.command.VanillaCommandWrapper
            || command instanceof org.bukkit.command.defaults.BukkitCommand) {
            return true;
        }
        String className = command.getClass().getName();
        return className.startsWith("net.minecraft.")
            || className.startsWith("org.bukkit.craftbukkit.command.")
            || className.startsWith("org.bukkit.command.defaults.");
    }

    public static void captureVanillaCommands(net.minecraft.server.dedicated.DedicatedServer server) {
        if (server == null || server.server == null) return;
        CraftServer craftServer = server.server;
        try {
            for (Map.Entry<String, Command> entry : craftServer.getCommandMap().getKnownCommands().entrySet()) {
                if (entry.getKey() != null) {
                    VANILLA_COMMANDS.add(entry.getKey().trim().toLowerCase(java.util.Locale.ROOT));
                }
            }
        } catch (Throwable ignored) {}
        try {
            var dispatcher = PaperCommands.INSTANCE.getDispatcherInternal();
            if (dispatcher != null && dispatcher.getRoot() != null) {
                for (var child : dispatcher.getRoot().getChildren()) {
                    if (child instanceof LiteralCommandNode<?> lit && lit.getLiteral() != null) {
                        VANILLA_COMMANDS.add(lit.getLiteral().trim().toLowerCase(java.util.Locale.ROOT));
                    }
                }
            }
        } catch (Throwable ignored) {}
    }

    /**
     * Paper lets a player use a vanilla command who has its level or its Bukkit permission. Commands for everybody
     * only have the permission. {@code hasLevel} is what Pumpkin says about {@code node}.
     */
    public static boolean hasVanillaPermission(org.bukkit.entity.Player player, String node, boolean hasLevel) {
        String permission = switch (node) {
            case "minecraft:command.banip" -> "minecraft.command.ban-ip";
            case "minecraft:command.pardonip" -> "minecraft.command.pardon-ip";
            default -> node.replace(':', '.');
        };
        if (hasLevel) {
            var root = net.minecraft.server.MinecraftServer.getServer().getCommands().getDispatcher().getRoot();
            var command = root.getChild("minecraft:" + permission.substring(permission.lastIndexOf('.') + 1));
            boolean isForEverybody = permission.startsWith("minecraft.command.")
                && org.bukkit.Bukkit.getPluginManager().getPermission(permission) != null
                && command != null
                && !(command.getRequirement() instanceof net.minecraft.server.permissions.PermissionProviderCheck<?>);
            if (!isForEverybody) return true;
        }
        return player.hasPermission(permission);
    }

    public static void onBrigadierCommandRegistered(
        PluginMeta pluginMeta,
        String label,
        String description,
        Collection<String> aliases
    ) {
        if (label == null || label.isBlank()) return;
        String pluginName = pluginMeta != null ? pluginMeta.getName() : "paper";
        List<String> aliasList = aliases != null ? new ArrayList<>(aliases) : Collections.emptyList();
        registerCommand(label, description != null ? description : "", aliasList, pluginName);
    }

    public static void onBukkitCommandRegistered(String label, String fallbackPrefix, Command command) {
        if (label == null || label.isBlank() || command == null) return;
        if (isVanillaCommand(command)) return;
        if ("minecraft".equalsIgnoreCase(fallbackPrefix) || "bukkit".equalsIgnoreCase(fallbackPrefix) || "spigot".equalsIgnoreCase(fallbackPrefix)) {
            if (!(command instanceof org.bukkit.command.PluginIdentifiableCommand)) {
                String cls = command.getClass().getName();
                boolean isInternal = cls.startsWith("net.minecraft.")
                    || cls.startsWith("org.bukkit.craftbukkit.command.")
                    || cls.startsWith("org.bukkit.command.defaults.");
                if (isInternal) {
                    return;
                }
            }
        }
        List<String> aliases = command.getAliases() != null ? command.getAliases() : Collections.emptyList();
        String desc = command.getDescription() != null ? command.getDescription() : "";
        String pfx = (fallbackPrefix != null && !fallbackPrefix.isBlank()) ? fallbackPrefix : "plugin";
        registerCommand(label, desc, aliases, pfx);
    }

    public static void registerCommand(String name, String description, List<String> aliases, String pluginName) {
        if (name == null) return;
        // A leading slash is part of the name: WorldEdit's "/size" (typed "//size") and "size" differ.
        String targetName = name.trim().toLowerCase(java.util.Locale.ROOT);
        if (targetName.isEmpty() || targetName.contains(":") || !REGISTERED_COMMANDS.add(targetName)) return;
        List<String> newAliases = new ArrayList<>();
        if (aliases != null) {
            for (String alias : aliases) {
                if (alias == null) continue;
                String aliasName = alias.trim().toLowerCase(java.util.Locale.ROOT);
                if (!aliasName.isEmpty() && !aliasName.contains(":") && REGISTERED_COMMANDS.add(aliasName)) {
                    newAliases.add(aliasName);
                }
            }
        }

        try {
            var request = RegisterCommandRequest.newBuilder()
                .setCmdName(targetName)
                .addAllAliases(newAliases)
                .setDescription(description != null ? description : "")
                .setPluginName(pluginName != null ? pluginName : "")
                .build();
            NativeBridgeFfi.registerCommand(request);
            LOGGER.fine("[PatchBukkit] Mirrored command '" + targetName + "' to Luxurious (" + pluginName + ")");
        } catch (Throwable t) {
            REGISTERED_COMMANDS.remove(targetName);
            newAliases.forEach(REGISTERED_COMMANDS::remove);
            LOGGER.log(Level.WARNING, "Failed to register command to native bridge: " + targetName, t);
        }
    }

    private static volatile int lastKnownCommandCount = -1;

    public static void checkAndSyncIfNeeded() {
        if (!HeadlessPaperServer.isBooted()) return;
        net.minecraft.server.dedicated.DedicatedServer dedicatedServer = HeadlessPaperServer.get();
        if (dedicatedServer != null && dedicatedServer.server != null) {
            try {
                int count = dedicatedServer.server.getCommandMap().getKnownCommands().size();
                if (count != lastKnownCommandCount) {
                    lastKnownCommandCount = count;
                    syncAll(dedicatedServer);
                }
            } catch (Throwable ignored) {}
        }
    }

    public static void syncAll(net.minecraft.server.dedicated.DedicatedServer server) {
        if (server == null || server.server == null) return;
        CraftServer craftServer = server.server;
        try {
            LOGGER.fine("[PatchBukkit] syncAll running. knownCommands size=" 
                + craftServer.getCommandMap().getKnownCommands().size() 
                + " keys=" + craftServer.getCommandMap().getKnownCommands().keySet());
        } catch (Throwable ignored) {}
        for (Map.Entry<String, Command> entry : craftServer.getCommandMap().getKnownCommands().entrySet()) {
            Command cmd = entry.getValue();
            if (cmd == null || isVanillaCommand(cmd)) continue;
            String key = entry.getKey();
            if (key == null) continue;
            String cleanKey = key.trim().toLowerCase(java.util.Locale.ROOT);
            boolean isPluginCommand = cmd instanceof org.bukkit.command.PluginIdentifiableCommand;
            if (!isPluginCommand && VANILLA_COMMANDS.contains(cleanKey)) continue;

            String pluginName = "plugin";
            if (cmd instanceof org.bukkit.command.PluginIdentifiableCommand pic && pic.getPlugin() != null) {
                pluginName = pic.getPlugin().getName();
            }

            if (cleanKey.contains(":")) {
                String bare = cleanKey.substring(cleanKey.indexOf(':') + 1).trim();
                if (!bare.isEmpty() && (isPluginCommand || !VANILLA_COMMANDS.contains(bare))) {
                    onBukkitCommandRegistered(bare, pluginName, cmd);
                }
            }
            onBukkitCommandRegistered(cleanKey, pluginName, cmd);
        }

        try {
            var dispatcher = PaperCommands.INSTANCE.getDispatcherInternal();
            if (dispatcher != null && dispatcher.getRoot() != null) {
                for (var child : dispatcher.getRoot().getChildren()) {
                    if (child instanceof LiteralCommandNode<?> lit) {
                        String literal = lit.getLiteral();
                        if (literal == null) continue;
                        String lower = literal.trim().toLowerCase(java.util.Locale.ROOT);
                        if (VANILLA_COMMANDS.contains(lower)) continue;
                        registerCommand(literal, "", Collections.emptyList(), "paper");
                    }
                }
            }
        } catch (Throwable t) {
            LOGGER.log(Level.FINE, "PaperCommands dispatcher not available for sync", t);
        }

        try {
            if (server.getCommands() != null && server.getCommands().getDispatcher() != null) {
                var nmsDispatcher = server.getCommands().getDispatcher();
                if (nmsDispatcher.getRoot() != null) {
                    for (var child : nmsDispatcher.getRoot().getChildren()) {
                        if (child instanceof LiteralCommandNode<?> lit) {
                            String literal = lit.getLiteral();
                            if (literal == null) continue;
                            String lower = literal.trim().toLowerCase(java.util.Locale.ROOT);
                            if (VANILLA_COMMANDS.contains(lower)) continue;
                            registerCommand(literal, "", Collections.emptyList(), "minecraft");
                        }
                    }
                }
            }
        } catch (Throwable t) {
            LOGGER.log(Level.FINE, "NMS Commands dispatcher not available for sync", t);
        }
    }

    private static org.bukkit.command.CommandSender resolveSender(
        String senderUuid,
        String senderName,
        boolean isOp
    ) {
        if (senderUuid != null && !senderUuid.isBlank()) {
            java.util.UUID uuid = java.util.UUID.fromString(senderUuid);
            org.bukkit.command.CommandSender sender = org.bukkit.Bukkit.getPlayer(uuid);
            if (sender == null && HeadlessPaperServer.isBooted()) {
                var playerList = HeadlessPaperServer.get().getPlayerList();
                if (playerList != null) {
                    var nmsPlayer = playerList.getPlayer(uuid);
                    if (nmsPlayer != null) {
                        sender = nmsPlayer.getBukkitEntity();
                    }
                }
                if (sender == null) {
                    var sp = org.patchbukkit.network.VirtualChannelManager.getInstance()
                        .getOrCreateServerPlayer(uuid, senderName != null ? senderName : "Player", -1);
                    if (sp != null) {
                        sender = sp.getBukkitEntity();
                    }
                }
            }
            if (sender instanceof org.bukkit.craftbukkit.entity.CraftHumanEntity human) {
                try {
                    if (human.isOp() != isOp) {
                        PlayerBridge.applyOpFromPumpkin(human, isOp);
                    }
                } catch (Throwable ignored) {}
            } else if (sender != null && isOp) {
                try {
                    sender.setOp(true);
                } catch (Throwable ignored) {}
            }
            if (sender != null) {
                return sender;
            }
        }
        if (HeadlessPaperServer.isBooted()) {
            return HeadlessPaperServer.get().server.getConsoleSender();
        }
        return org.bukkit.Bukkit.getConsoleSender();
    }

    /** Command name only, for logs: arguments can hold secrets such as AuthMe's /login password. */
    static String commandLabel(String command) {
        String s = command == null ? "" : command.trim();
        if (s.startsWith("/")) s = s.substring(1);
        return "/" + s.split("(?U)\\s+", 2)[0];
    }

    /**
     * The throwable's class names and stack traces without its messages: Paper wraps command failures in a
     * CommandException whose message is the whole command line.
     */
    static Throwable redacted(Throwable t) {
        return redacted(t, 0);
    }

    private static Throwable redacted(Throwable t, int depth) {
        if (t == null || depth > 16) return null;
        Throwable r = new Throwable(t.getClass().getName(), redacted(t.getCause(), depth + 1));
        r.setStackTrace(t.getStackTrace());
        return r;
    }

    /**
     * Runs a command that Pumpkin received. Pumpkin has already fired PlayerCommandPreprocessEvent or
     * ServerCommandEvent for it.
     */
    public static boolean dispatchRaw(String senderUuid, String senderName, boolean isOp, String commandLine) {
        Boolean prevThreadState = HeadlessPaperServer.enterPrimaryThread();
        var blockEntities = WorldBridge.EventBlockEntities.begin();
        try {
            org.bukkit.command.CommandSender sender = resolveSender(senderUuid, senderName, isOp);
            String command = commandLine.startsWith("/") ? commandLine.substring(1) : commandLine;
            CommandSourceStack source = org.bukkit.craftbukkit.command.VanillaCommandWrapper.getListener(sender);
            net.minecraft.commands.Commands commands = HeadlessPaperServer.get().getCommands();
            ParseResults<CommandSourceStack> parsed = commands.getDispatcher().parse(command, source);
            try {
                commands.performCommand(parsed, command, true);
            } catch (Throwable t) {
                LOGGER.log(Level.SEVERE, "Command exception: " + commandLabel(command), redacted(t));
                String reason = t.getMessage() == null ? t.getClass().getName() : t.getMessage();
                sender.sendMessage(Component.translatable("command.failed", NamedTextColor.RED)
                    .hoverEvent(HoverEvent.showText(Component.text(reason))));
            }
            return true;
        } catch (Throwable t) {
            LOGGER.log(Level.SEVERE, "Error dispatching command: " + commandLabel(commandLine), redacted(t));
            return false;
        } finally {
            // What the command changed in an open screen (cursor, slots) reaches Pumpkin now, as after an event.
            NativeMenus.flushAfterCommand();
            blockEntities.end();
            HeadlessPaperServer.restoreThreadState(prevThreadState);
        }
    }

    public static String[] tabCompleteRaw(
        String senderUuid,
        String senderName,
        boolean isOp,
        String fullCommand,
        String worldName,
        double x,
        double y,
        double z
    ) {
        Boolean prevThreadState = HeadlessPaperServer.enterPrimaryThread();
        var blockEntities = WorldBridge.EventBlockEntities.begin();
        try {
            org.bukkit.command.CommandSender sender = resolveSender(senderUuid, senderName, isOp);
            org.bukkit.Location loc = null;
            if (worldName != null && !worldName.isBlank()) {
                org.bukkit.World world = org.bukkit.Bukkit.getWorld(worldName);
                if (world == null) {
                    try {
                        world = org.bukkit.Bukkit.getWorld(java.util.UUID.fromString(worldName));
                    } catch (IllegalArgumentException ignored) {}
                }
                if (world == null && !org.bukkit.Bukkit.getWorlds().isEmpty()) {
                    world = org.bukkit.Bukkit.getWorlds().get(0);
                }
                if (world != null) {
                    loc = new org.bukkit.Location(world, x, y, z);
                }
            }
            List<String> list = HeadlessPaperServer.isBooted()
                ? HeadlessPaperServer.get().server.getCommandMap().tabComplete(sender, fullCommand, loc)
                : org.bukkit.Bukkit.getServer().getCommandMap().tabComplete(sender, fullCommand, loc);
            if ((list == null || list.isEmpty()) && HeadlessPaperServer.isBooted()) {
                try {
                    String raw = fullCommand.startsWith("/") ? fullCommand.substring(1) : fullCommand;
                    var nmsCommands = HeadlessPaperServer.get().getCommands();
                    var nmsSource = org.bukkit.craftbukkit.command.VanillaCommandWrapper.getListener(sender);
                    var parseResults = nmsCommands.getDispatcher().parse(raw, nmsSource);
                    var suggestions = nmsCommands.getDispatcher()
                        .getCompletionSuggestions(parseResults)
                        .get(250, java.util.concurrent.TimeUnit.MILLISECONDS);
                    if (suggestions != null && !suggestions.isEmpty()) {
                        list = new ArrayList<>();
                        for (var s : suggestions.getList()) {
                            list.add(s.getText());
                        }
                    }
                } catch (Throwable ignored) {}
            }
            if (list == null || list.isEmpty()) {
                return new String[0];
            }
            return list.toArray(new String[0]);
        } catch (Throwable t) {
            LOGGER.log(Level.WARNING, "Error during tab completion: " + commandLabel(fullCommand), redacted(t));
            return new String[0];
        } finally {
            blockEntities.end();
            HeadlessPaperServer.restoreThreadState(prevThreadState);
        }
    }

    /**
     * The Bukkit sender of a command block or command block minecart, as Paper's
     * {@code BaseCommandBlock.getBukkitSender}: a {@link org.bukkit.craftbukkit.command.CraftBlockCommandSender}
     * of the command block, or the {@link org.bukkit.entity.minecart.CommandMinecart}. Never the
     * console. Null only when the cart or the world is unknown.
     */
    public static org.bukkit.command.CommandSender commandBlockSender(patchbukkit.common.CommandBlockSender sender) {
        if (sender.hasMinecartEntityId()) {
            var entity = org.patchbukkit.events.PatchBukkitEventFactory.getEntity(sender.getMinecartEntityId());
            return entity instanceof org.bukkit.entity.minecart.CommandMinecart cart ? cart : null;
        }
        if (!sender.hasWorldUuid() || !sender.hasPos()) {
            return null;
        }
        var world = org.patchbukkit.events.PatchBukkitEventFactory.getWorld(sender.getWorldUuid().getValue());
        if (!(world instanceof org.bukkit.craftbukkit.CraftWorld craftWorld)) {
            return null;
        }
        net.minecraft.server.level.ServerLevel level = craftWorld.getHandle();
        var pos = new net.minecraft.core.BlockPos(sender.getPos().getX(), sender.getPos().getY(), sender.getPos().getZ());
        net.minecraft.world.level.block.entity.CommandBlockEntity commandBlock = null;
        try {
            // The block entity of Pumpkin, with its custom name, as Paper's sender has.
            if (level.getBlockEntity(pos) instanceof net.minecraft.world.level.block.entity.CommandBlockEntity found) {
                commandBlock = found;
            }
        } catch (Throwable ignored) {}
        if (commandBlock == null) {
            net.minecraft.world.level.block.state.BlockState state = null;
            try {
                state = level.getBlockState(pos);
            } catch (Throwable ignored) {}
            if (state == null || !(state.getBlock() instanceof net.minecraft.world.level.block.CommandBlock)) {
                state = net.minecraft.world.level.block.Blocks.COMMAND_BLOCK.defaultBlockState();
            }
            commandBlock = new net.minecraft.world.level.block.entity.CommandBlockEntity(pos, state);
            commandBlock.setLevel(level);
        }
        // Paper BaseCommandBlock.performCommand: the stack's source is createSource(level), so
        // stack.getBukkitSender() (UnknownCommandEvent.getSender) is this command block, not NullCommandSender.
        net.minecraft.commands.CommandSource source = commandBlock.getCommandBlock().createSource(level);
        CommandSourceStack stack;
        try {
            stack = commandBlock.getCommandBlock().createCommandSourceStack(level, source);
        } catch (Throwable t) {
            // The source of BaseCommandBlock with Paper's default commandBlocks.permissionsLevel (2).
            var facing = commandBlock.getBlockState().getValue(net.minecraft.world.level.block.CommandBlock.FACING);
            stack = new CommandSourceStack(
                source,
                net.minecraft.world.phys.Vec3.atCenterOf(pos),
                new net.minecraft.world.phys.Vec2(0.0F, facing.toYRot()),
                level,
                net.minecraft.server.permissions.LevelBasedPermissionSet.forLevel(
                    net.minecraft.server.permissions.PermissionLevel.byId(2)),
                commandBlock.getCommandBlock().getName(),
                level.getServer()
            );
        }
        return new org.bukkit.craftbukkit.command.CraftBlockCommandSender(stack, commandBlock);
    }
}
