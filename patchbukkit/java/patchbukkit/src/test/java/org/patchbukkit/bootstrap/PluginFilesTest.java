package org.patchbukkit.bootstrap;

import static org.junit.jupiter.api.Assertions.assertEquals;

import java.nio.file.Files;
import java.nio.file.Path;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

class PluginFilesTest {

    @Test
    void translatesThePathsOfAPaperServer(@TempDir Path root) throws Exception {
        Path plugins = root.resolve("plugins");
        Path runtime = root.resolve("plugins/data/patchbukkit/paper-runtime");
        PluginFiles.init(root, plugins, runtime);

        assertEquals("plugins/Skript/variables.csv", PluginFiles.path("plugins/Skript/variables.csv"));
        assertEquals("./plugins/Skript", PluginFiles.path("./plugins/Skript"));
        String absPlugin = root.resolve("plugins/A").toString();
        assertEquals(absPlugin, PluginFiles.path(absPlugin));
        assertEquals(runtime.resolve("server.properties").toString(), PluginFiles.path("server.properties"));
        assertEquals(runtime.resolve("config/paper-global.yml").toString(), PluginFiles.path("config/paper-global.yml"));
        assertEquals("ops.json", PluginFiles.path("ops.json"));

        // Legacy fallback only when data/ops.json exists and root ops.json does not
        Files.createDirectories(root.resolve("data"));
        Files.createFile(root.resolve("data/ops.json"));
        assertEquals(root.resolve("data/ops.json").toString(), PluginFiles.path("ops.json"));
        Files.createFile(root.resolve("ops.json"));
        assertEquals("ops.json", PluginFiles.path("ops.json"));

        String real = plugins.resolve("A/config.yml").toString();
        assertEquals(real, PluginFiles.path(real));
        assertEquals("world/level.dat", PluginFiles.path("world/level.dat"));
        assertEquals("", PluginFiles.path(""));

        Files.createFile(root.resolve("server.properties"));
        assertEquals("server.properties", PluginFiles.path("server.properties"));
    }

    @Test
    void translatesCustomPluginsDirectory(@TempDir Path root) {
        Path customPlugins = root.resolve("plugins/data/bukkit");
        Path runtime = root.resolve("plugins/data/patchbukkit/paper-runtime");
        PluginFiles.init(root, customPlugins, runtime);

        assertEquals(customPlugins.resolve("Skript/variables.csv").toString(), PluginFiles.path("plugins/Skript/variables.csv"));
        assertEquals(customPlugins.resolve("Skript").toString(), PluginFiles.path("./plugins/Skript"));
        assertEquals(customPlugins.resolve("A").toString(), PluginFiles.path(root.resolve("plugins/A").toString()));
        String real = customPlugins.resolve("A/config.yml").toString();
        assertEquals(real, PluginFiles.path(real));
    }
}
