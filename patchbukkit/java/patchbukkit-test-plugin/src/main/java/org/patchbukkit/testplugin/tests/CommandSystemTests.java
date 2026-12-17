package org.patchbukkit.testplugin.tests;

import org.bukkit.Bukkit;
import org.bukkit.command.Command;
import org.bukkit.command.CommandMap;
import org.bukkit.command.CommandSender;
import org.bukkit.command.defaults.BukkitCommand;
import org.patchbukkit.testplugin.ConformanceTest;
import org.patchbukkit.testplugin.TestCategory;

import java.util.List;

import static org.patchbukkit.testplugin.TestAssertions.*;

public final class CommandSystemTests {

    /** A command of an earlier run keeps its name, as on Paper. */
    private static void unregister(CommandMap map, String prefix, String... labels) {
        for (String label : labels) {
            map.getKnownCommands().remove(label);
            map.getKnownCommands().remove(prefix + ":" + label);
        }
    }

    @ConformanceTest(name = "CommandMap.register() accepts a command", category = TestCategory.COMMAND_SYSTEM)
    public void testRegister() {
        CommandMap map = Bukkit.getServer().getCommandMap();
        Command testCmd = new BukkitCommand("pbtestdummy", "test", "/pbtestdummy", List.of()) {
            @Override
            public boolean execute(CommandSender sender, String label, String[] args) {
                return true;
            }
        };
        boolean registered = map.register("patchbukkittest", testCmd);
        // registered is true if direct label was available, false if only fallback was used
        // Either way it should not throw
    }

    @ConformanceTest(name = "CommandMap.getCommand() retrieves registered command", category = TestCategory.COMMAND_SYSTEM)
    public void testGetCommand() {
        CommandMap map = Bukkit.getServer().getCommandMap();
        // "pbtest" was registered by the plugin
        Command cmd = map.getCommand("pbtest");
        assertNotNull(cmd, "CommandMap.getCommand(\"pbtest\")");
    }

    @ConformanceTest(name = "CommandMap.getKnownCommands() returns map", category = TestCategory.COMMAND_SYSTEM)
    public void testGetKnownCommands() {
        CommandMap map = Bukkit.getServer().getCommandMap();
        var known = map.getKnownCommands();
        assertNotNull(known, "CommandMap.getKnownCommands()");
        assertTrue(!known.isEmpty(), "getKnownCommands() should not be empty");
    }

    @ConformanceTest(name = "CommandMap.dispatch() executes a command", category = TestCategory.COMMAND_SYSTEM)
    public void testDispatch() {
        CommandMap map = Bukkit.getServer().getCommandMap();

        // Register a command that sets a flag
        final boolean[] executed = {false};
        Command testCmd = new BukkitCommand("pbtestexec", "test", "/pbtestexec", List.of()) {
            @Override
            public boolean execute(CommandSender sender, String label, String[] args) {
                executed[0] = true;
                return true;
            }
        };
        unregister(map, "patchbukkittest", "pbtestexec");
        map.register("patchbukkittest", testCmd);

        CommandSender sender = Bukkit.getConsoleSender();
        boolean withSlash = map.dispatch(sender, "/pbtestexec");
        assertTrue(!withSlash && !executed[0], "dispatch() takes the name without the slash players type");
        boolean result = map.dispatch(sender, "pbtestexec");
        assertTrue(result, "dispatch() should return true");
        assertTrue(executed[0], "command should have been executed");
    }

    @ConformanceTest(name = "CommandMap.tabComplete() returns completions", category = TestCategory.COMMAND_SYSTEM)
    public void testTabComplete() {
        CommandMap map = Bukkit.getServer().getCommandMap();
        CommandSender sender = Bukkit.getConsoleSender();
        List<String> completions = map.tabComplete(sender, "pb");
        assertNotNull(completions, "CommandMap.tabComplete()");
        // Should include "pbtest" at minimum
    }

    @ConformanceTest(name = "CommandMap.register() with fallback prefix creates alias", category = TestCategory.COMMAND_SYSTEM)
    public void testFallbackAlias() {
        CommandMap map = Bukkit.getServer().getCommandMap();
        Command testCmd = new BukkitCommand("pbtestalias", "test", "/pbtestalias", List.of("pbta")) {
            @Override
            public boolean execute(CommandSender sender, String label, String[] args) {
                return true;
            }
        };
        map.register("myprefix", testCmd);

        // Should be accessible via fallback prefix
        Command found = map.getCommand("myprefix:pbtestalias");
        assertNotNull(found, "CommandMap.getCommand(\"myprefix:pbtestalias\")");
    }

    @ConformanceTest(name = "CommandMap supports WorldEdit double-slash commands", category = TestCategory.COMMAND_SYSTEM)
    public void testDoubleSlashCommands() {
        CommandMap map = Bukkit.getServer().getCommandMap();
        final String[] executed = {null};
        // WorldEdit's "//size" is named "/size" and is another command than "/size", named "size".
        for (String name : List.of("/pbsize", "pbsize")) {
            unregister(map, "pbworldedit", name, name + "alias");
            map.register("pbworldedit", new BukkitCommand(name, "size", "/" + name, List.of(name + "alias")) {
                @Override
                public boolean execute(CommandSender sender, String label, String[] args) {
                    executed[0] = name + " as " + label;
                    return true;
                }
            });
        }

        CommandSender sender = Bukkit.getConsoleSender();
        for (String name : List.of("/pbsize", "pbsize")) {
            for (String label : List.of(name, name + "alias")) {
                assertTrue(map.dispatch(sender, label), "dispatch(\"" + label + "\") should return true");
                assertTrue((name + " as " + label).equals(executed[0]), label + " ran " + executed[0]);
                assertNotNull(map.getCommand(label), "getCommand(\"" + label + "\")");
            }
        }
        assertTrue(!map.dispatch(sender, "//pbsize"), "dispatch(\"//pbsize\") should return false");
    }

}
