package org.patchbukkit.bootstrap;

import static org.junit.jupiter.api.Assertions.*;

import io.netty.buffer.Unpooled;
import io.papermc.paper.adventure.PaperAdventure;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import net.kyori.adventure.text.Component;
import net.minecraft.core.registries.Registries;
import net.minecraft.network.RegistryFriendlyByteBuf;
import net.minecraft.network.protocol.game.ClientboundSystemChatPacket;
import net.minecraft.server.dedicated.DedicatedServer;
import org.bukkit.Bukkit;
import org.bukkit.Material;
import org.bukkit.NamespacedKey;
import org.bukkit.Registry;
import org.bukkit.craftbukkit.CraftRegistry;
import org.bukkit.craftbukkit.CraftServer;
import org.bukkit.craftbukkit.inventory.CraftItemStack;
import org.bukkit.enchantments.Enchantment;
import org.bukkit.inventory.ItemStack;
import org.bukkit.inventory.meta.ItemMeta;
import org.bukkit.persistence.PersistentDataType;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;
import org.patchbukkit.network.VirtualChannelManager;

/**
 * Phase 1 exit criteria: the real Paper server boots headlessly and the real
 * CraftBukkit / NMS data layer works without a running server.
 *
 * <p>Runs in its own JVM (see build.gradle.kts, forkEvery = 1) because the boot must
 * happen before anything initializes the fallback registries.
 */
public class HeadlessPaperServerTest {

    @TempDir
    static Path root;

    static DedicatedServer server;
    static Object bukkitServerAfterBoot;
    public static final java.util.List<String> PLUGIN_LIFECYCLE_LOG =
        new java.util.concurrent.CopyOnWriteArrayList<>();

    public static class StartupWorldAndServerListener implements org.bukkit.event.Listener {
        @org.bukkit.event.EventHandler
        public void onWorldInit(org.bukkit.event.world.WorldInitEvent event) {
            PLUGIN_LIFECYCLE_LOG.add("worldInit:" + event.getWorld().getName());
        }

        @org.bukkit.event.EventHandler
        public void onWorldLoad(org.bukkit.event.world.WorldLoadEvent event) {
            PLUGIN_LIFECYCLE_LOG.add("worldLoad:" + event.getWorld().getName());
        }

        @org.bukkit.event.EventHandler
        public void onServerLoad(org.bukkit.event.server.ServerLoadEvent event) {
            PLUGIN_LIFECYCLE_LOG.add("serverLoad:" + event.getType().name());
        }
    }

    public static void recordPluginOnLoad(org.bukkit.plugin.java.JavaPlugin plugin) {
        PLUGIN_LIFECYCLE_LOG.add("load:" + plugin.getName());
    }

    public static void recordPluginOnEnable(org.bukkit.plugin.java.JavaPlugin plugin) {
        PLUGIN_LIFECYCLE_LOG.add("enable:" + plugin.getName() + ":worlds=" + Bukkit.getWorlds().size());
        if ("ZzCore".equals(plugin.getName())) {
            Bukkit.getPluginManager().registerEvents(new StartupWorldAndServerListener(), plugin);
        }
    }

    public static void recordPluginOnDisable(org.bukkit.plugin.java.JavaPlugin plugin) {
        PLUGIN_LIFECYCLE_LOG.add("disable:" + plugin.getName() + ":stopping=" + Bukkit.isStopping());
    }

    private static void writePluginJar(
        Path jarPath,
        String descriptorName,
        String descriptorContent,
        String mainClassName
    ) throws Exception {
        String classEntryName = mainClassName.replace('.', '/') + ".class";
        byte[] classBytes = new net.bytebuddy.ByteBuddy()
            .subclass(org.bukkit.plugin.java.JavaPlugin.class)
            .name(mainClassName)
            .method(net.bytebuddy.matcher.ElementMatchers.named("onLoad"))
            .intercept(net.bytebuddy.implementation.MethodCall.invoke(
                HeadlessPaperServerTest.class.getMethod("recordPluginOnLoad", org.bukkit.plugin.java.JavaPlugin.class)
            ).withThis())
            .method(net.bytebuddy.matcher.ElementMatchers.named("onEnable"))
            .intercept(net.bytebuddy.implementation.MethodCall.invoke(
                HeadlessPaperServerTest.class.getMethod("recordPluginOnEnable", org.bukkit.plugin.java.JavaPlugin.class)
            ).withThis())
            .method(net.bytebuddy.matcher.ElementMatchers.named("onDisable"))
            .intercept(net.bytebuddy.implementation.MethodCall.invoke(
                HeadlessPaperServerTest.class.getMethod("recordPluginOnDisable", org.bukkit.plugin.java.JavaPlugin.class)
            ).withThis())
            .make()
            .getBytes();

        try (var jos = new java.util.jar.JarOutputStream(Files.newOutputStream(jarPath))) {
            jos.putNextEntry(new java.util.jar.JarEntry(descriptorName));
            jos.write(descriptorContent.getBytes(java.nio.charset.StandardCharsets.UTF_8));
            jos.closeEntry();

            jos.putNextEntry(new java.util.jar.JarEntry(classEntryName));
            jos.write(classBytes);
            jos.closeEntry();
        }
    }

    // Runs last: disabling the plugins ends the shared server's plugin lifecycle.
    @AfterAll
    static void pluginsSeeServerStoppingWhenDisabled() {
        assertTrue(HeadlessPaperServer.disablePlugins(), "disablePlugins()");
        assertTrue(PLUGIN_LIFECYCLE_LOG.contains("disable:ZzCore:stopping=true"),
            "Bukkit.isStopping() must be true in onDisable during shutdown: " + PLUGIN_LIFECYCLE_LOG);
    }

    @BeforeAll
    static void boot() throws Exception {
        Path pluginsDir = root.resolve("plugins");
        Files.createDirectories(pluginsDir);

        // Intentionally name the JARs in reverse alphabetical order relative to their dependency graph:
        // AaLeaf -> depends on MmMiddle & ZzCore (POSTWORLD)
        // MmMiddle -> depends on ZzCore, loads BEFORE AaLeaf (POSTWORLD, paper-plugin.yml)
        // ZzCore -> root dependency (STARTUP, plugin.yml)
        writePluginJar(
            pluginsDir.resolve("aa-leaf.jar"),
            "plugin.yml",
            String.join("\n",
                "name: AaLeaf",
                "version: '1.0.0'",
                "main: testplugins.AaLeafPlugin",
                "api-version: '1.21'",
                "load: POSTWORLD",
                "depend:",
                "  - ZzCore",
                "softdepend:",
                "  - MmMiddle"
            ),
            "testplugins.AaLeafPlugin"
        );
        writePluginJar(
            pluginsDir.resolve("mm-middle.jar"),
            "paper-plugin.yml",
            String.join("\n",
                "name: MmMiddle",
                "version: '1.0.0'",
                "main: testplugins.MmMiddlePlugin",
                "api-version: '1.21'",
                "load: POSTWORLD",
                "dependencies:",
                "  server:",
                "    ZzCore:",
                "      load: BEFORE",
                "      required: true",
                "    AaLeaf:",
                "      load: AFTER",
                "      required: false"
            ),
            "testplugins.MmMiddlePlugin"
        );
        writePluginJar(
            pluginsDir.resolve("zz-core.jar"),
            "plugin.yml",
            String.join("\n",
                "name: ZzCore",
                "version: '1.0.0'",
                "main: testplugins.ZzCorePlugin",
                "api-version: '1.21'",
                "load: STARTUP"
            ),
            "testplugins.ZzCorePlugin"
        );

        server = HeadlessPaperServer.boot(root);
        bukkitServerAfterBoot = Bukkit.getServer();
    }

    @Test
    void bootCreatesRealCraftServer() {
        assertNotNull(server);
        assertInstanceOf(CraftServer.class, server.server);
        assertSame(server.server, bukkitServerAfterBoot, "CraftServer registers itself with Bukkit");
        assertSame(server, server.server.getServer());
        assertNotNull(server.getPlayerList());
        assertEquals("Luxurious", Bukkit.getName());
        assertEquals("26.3-R0.1-SNAPSHOT", Bukkit.getBukkitVersion());
        assertEquals("26.3", Bukkit.getMinecraftVersion());
        assertEquals("26.3", server.getServerVersion());
        assertTrue(Bukkit.getVersion().contains("26.3"), "Version string must contain 26.3");
    }

    /** Paper's own answer asks papermc.io how far the server is behind and links its downloads. */
    @Test
    void versionNamesThisServerAndAsksNobody() {
        java.util.List<String> shown = new java.util.ArrayList<>();
        var plain = net.kyori.adventure.text.serializer.plain.PlainTextComponentSerializer.plainText();
        var sender = Bukkit.createCommandSender(message -> shown.add(plain.serialize(message)));
        assertTrue(Bukkit.dispatchCommand(sender, "version"));
        var fetcher = new com.destroystokyo.paper.PaperVersionFetcher();
        shown.add(plain.serialize(fetcher.getVersionMessage()));

        assertEquals(2, shown.size(), () -> "one message each: " + shown);
        for (String text : shown) {
            assertTrue(text.startsWith("This server is running Luxurious (Minecraft 26.3)"), text);
            assertTrue(text.contains("GPL-3.0, see NOTICE.md"), text);
            assertFalse(text.contains("behind") || text.contains("papermc.io"), text);
        }
    }

    @Test
    void allPaperFilesStayInsideRoot() {
        for (String file : new String[] {"server.properties", "bukkit.yml", "commands.yml", "spigot.yml", "config"}) {
            assertTrue(Files.exists(root.resolve(file)), file + " should be created under the PatchBukkit root");
        }
    }

    @Test
    void datapackRegistriesAreLoaded() {
        // Enchantments are a datapack (dynamic) registry: only present with a full WorldLoader boot.
        assertTrue(CraftRegistry.getMinecraftRegistry().lookupOrThrow(Registries.ENCHANTMENT).size() > 0);
        assertNotNull(Registry.ENCHANTMENT.get(NamespacedKey.minecraft("sharpness")));
        assertNotNull(Registry.BIOME.get(NamespacedKey.minecraft("plains")));
    }

    @Test
    void itemStacksRoundTripThroughNms() {
        ItemStack sword = new ItemStack(Material.DIAMOND_SWORD);
        sword.addEnchantment(Enchantment.SHARPNESS, 3);

        net.minecraft.world.item.ItemStack nms = CraftItemStack.asNMSCopy(sword);
        assertEquals(net.minecraft.world.item.Items.DIAMOND_SWORD, nms.getItem());
        assertTrue(nms.isEnchanted());

        ItemStack back = CraftItemStack.asBukkitCopy(nms);
        assertEquals(3, back.getEnchantmentLevel(Enchantment.SHARPNESS));
    }

    @Test
    void adventureComponentsConvertToVanilla() {
        assertEquals("hello pumpkin", PaperAdventure.asVanilla(Component.text("hello pumpkin")).getString());
    }

    @Test
    void packetsEncodeWithRealCodecs() {
        RegistryFriendlyByteBuf buf = new RegistryFriendlyByteBuf(Unpooled.buffer(), server.registryAccess());
        ClientboundSystemChatPacket packet =
            new ClientboundSystemChatPacket(net.minecraft.network.chat.Component.literal("hi"), false);
        ClientboundSystemChatPacket.STREAM_CODEC.encode(buf, packet);
        assertTrue(buf.readableBytes() > 0);

        ClientboundSystemChatPacket decoded = ClientboundSystemChatPacket.STREAM_CODEC.decode(buf);
        assertEquals("hi", decoded.content().getString());
    }

    @Test
    void craftServerAndRegistriesWork() {
        assertSame(server.server, Bukkit.getServer(), "Bukkit.getServer() should be the real CraftServer");
        assertSame(server, HeadlessPaperServer.get());
        assertNotNull(Bukkit.createBlockData("minecraft:chest[facing=north]"));
        assertNotNull(org.bukkit.Sound.ENTITY_EXPERIENCE_ORB_PICKUP);
        assertNotNull(org.bukkit.damage.DamageType.ARROW);
    }

    @Test
    void shadowOverworldIsLoaded() {
        assertNotNull(server.getLevel(net.minecraft.world.level.Level.OVERWORLD), "Shadow overworld must exist in MinecraftServer");
        assertNotNull(server.server.getWorld("world"), "Shadow overworld must be registered in CraftServer");
        assertNotNull(server.server.getScoreboardManager(), "CraftServer scoreboard manager must be initialized");
    }

    @Test
    void worldBlockAndChunkAccessWorksWithoutBlocking() {
        org.bukkit.World world = server.server.getWorld("world");
        assertNotNull(world, "Overworld must be found");

        // Chunk access
        assertTrue(world.isChunkLoaded(0, 0), "Chunk (0, 0) should be considered loaded");
        org.bukkit.Chunk chunk = world.getChunkAt(0, 0);
        assertNotNull(chunk, "Chunk (0, 0) should be returned non-blocking");
        assertEquals(0, chunk.getX());
        assertEquals(0, chunk.getZ());

        // Block access via CraftBlock
        org.bukkit.block.Block block = world.getBlockAt(0, 64, 0);
        assertNotNull(block, "Block should be returned");
        assertEquals(org.bukkit.Material.AIR, block.getType(), "Default block state should be air without FFI");
        assertNotNull(block.getBlockData(), "BlockData should not be null");

        // NMS Level block queries
        net.minecraft.server.level.ServerLevel level = server.getLevel(net.minecraft.world.level.Level.OVERWORLD);
        assertNotNull(level);
        net.minecraft.world.level.block.state.BlockState state = level.getBlockState(new net.minecraft.core.BlockPos(0, 64, 0));
        assertNotNull(state);
        assertTrue(state.isAir());

        // Paper's non-blocking chunk lookups (used by plugins that read NMS chunks) see the same bridged chunk
        net.minecraft.server.level.ServerChunkCache chunkSource = level.getChunkSource();
        assertNotNull(chunkSource.getChunkAtIfLoadedImmediately(0, 0), "getChunkAtIfLoadedImmediately");
        assertNotNull(chunkSource.getChunkAtIfCachedImmediately(0, 0), "getChunkAtIfCachedImmediately");
        assertNotNull(chunkSource.getChunkAtImmediately(0, 0), "getChunkAtImmediately");
        // ...without marking an untouched chunk as loaded
        assertNotNull(chunkSource.getChunkAtIfLoadedImmediately(4000, 4000));
        assertFalse(world.isChunkLoaded(4000, 4000), "an immediate lookup must not mark the chunk loaded");

        // Test setBlock does not throw
        assertDoesNotThrow(() -> level.setBlock(new net.minecraft.core.BlockPos(0, 64, 0), net.minecraft.world.level.block.Blocks.STONE.defaultBlockState(), 3, 512));
    }

    @Test
    void entitySpawnAndLookupWorks() {
        org.bukkit.World world = server.server.getWorld("world");
        assertNotNull(world, "Overworld must exist");

        org.bukkit.Location loc = new org.bukkit.Location(world, 10.5, 64.0, 10.5);
        org.bukkit.entity.Entity pig = world.spawnEntity(loc, org.bukkit.entity.EntityType.PIG);
        assertNotNull(pig, "Spawned entity must not be null");
        assertEquals(org.bukkit.entity.EntityType.PIG, pig.getType());
        assertTrue(pig.isValid(), "Spawned entity must be valid");

        // Lookup by UUID
        org.bukkit.entity.Entity foundByUuid = world.getEntity(pig.getUniqueId());
        assertNotNull(foundByUuid, "Entity must be found by UUID");
        assertEquals(pig.getUniqueId(), foundByUuid.getUniqueId());

        // CraftWorld.getEntities()
        java.util.Collection<org.bukkit.entity.Entity> entities = world.getEntities();
        assertTrue(entities.stream().anyMatch(e -> e.getUniqueId().equals(pig.getUniqueId())), "Entity list must contain spawned entity");

        // Real CraftBukkit / NMS cast verification
        assertInstanceOf(org.bukkit.craftbukkit.entity.CraftEntity.class, pig);
        org.bukkit.craftbukkit.entity.CraftEntity craftEntity = (org.bukkit.craftbukkit.entity.CraftEntity) pig;
        net.minecraft.world.entity.Entity nms = craftEntity.getHandle();
        assertNotNull(nms);
        assertInstanceOf(net.minecraft.world.entity.animal.pig.Pig.class, nms);

        // NMS ServerLevel entity lookup
        net.minecraft.server.level.ServerLevel level = server.getLevel(net.minecraft.world.level.Level.OVERWORLD);
        assertNotNull(level);
        net.minecraft.world.entity.Entity nmsFound = level.getEntity(pig.getUniqueId());
        assertNotNull(nmsFound, "NMS entity must be found in ServerLevel");
        assertSame(nms, nmsFound);
    }

    private static org.bukkit.plugin.Plugin createMockPlugin(String name) {
        return (org.bukkit.plugin.Plugin) java.lang.reflect.Proxy.newProxyInstance(
            org.bukkit.plugin.Plugin.class.getClassLoader(),
            new Class<?>[]{org.bukkit.plugin.Plugin.class},
            (proxy, method, args) -> {
                if (method.getName().equals("getName")) return name;
                if (method.getName().equals("isEnabled")) return true;
                if (method.getName().equals("getPluginMeta")) {
                    return (io.papermc.paper.plugin.configuration.PluginMeta) java.lang.reflect.Proxy.newProxyInstance(
                        io.papermc.paper.plugin.configuration.PluginMeta.class.getClassLoader(),
                        new Class<?>[]{io.papermc.paper.plugin.configuration.PluginMeta.class},
                        (p, m, a) -> {
                            if (m.getName().equals("getName")) return name;
                            if (m.getName().equals("getDisplayName")) return name;
                            if (m.getName().equals("getVersion")) return "1.0";
                            if (m.getName().equals("getMainClass")) return name;
                            if (m.getName().equals("getAPIVersion")) return "1.21";
                            if (m.getReturnType().equals(String.class)) return "";
                            if (m.getReturnType().equals(java.util.List.class)) return java.util.List.of();
                            if (m.getReturnType().equals(java.util.Set.class)) return java.util.Set.of();
                            if (m.getReturnType().equals(java.util.Map.class)) return java.util.Map.of();
                            if (m.getReturnType().equals(boolean.class)) return false;
                            if (m.getReturnType().equals(int.class)) return 0;
                            return null;
                        }
                    );
                }
                if (method.getName().equals("getLogger")) return java.util.logging.Logger.getLogger(name);
                if (method.getName().equals("getServer")) return server.server;
                if (method.getReturnType().equals(boolean.class)) return false;
                if (method.getReturnType().equals(int.class)) return 0;
                return null;
            }
        );
    }

    @Test
    void schedulerBridgeExecutesTasks() throws Exception {
        org.bukkit.plugin.Plugin plugin = createMockPlugin("SchedulerTestPlugin");
        org.bukkit.craftbukkit.scheduler.CraftScheduler scheduler =
            (org.bukkit.craftbukkit.scheduler.CraftScheduler) server.server.getScheduler();
        assertNotNull(scheduler);

        // 1. Sync task execution on heartbeat
        java.util.concurrent.atomic.AtomicBoolean taskRan = new java.util.concurrent.atomic.AtomicBoolean(false);
        scheduler.runTask(plugin, () -> taskRan.set(true));
        assertFalse(taskRan.get(), "Task should not run before heartbeat");
        SchedulerBridge.heartbeat();
        assertTrue(taskRan.get(), "Task must run after heartbeat");

        // 2. Delayed task execution
        java.util.concurrent.atomic.AtomicInteger delayedRuns = new java.util.concurrent.atomic.AtomicInteger(0);
        scheduler.runTaskLater(plugin, delayedRuns::incrementAndGet, 2);
        SchedulerBridge.heartbeat(); // tick 1
        assertEquals(0, delayedRuns.get(), "Task should not run at delay - 1");
        SchedulerBridge.heartbeat(); // tick 2
        assertEquals(1, delayedRuns.get(), "Task should run at scheduled tick");

        // 3. Repeating task
        java.util.concurrent.atomic.AtomicInteger repeatingRuns = new java.util.concurrent.atomic.AtomicInteger(0);
        org.bukkit.scheduler.BukkitTask repeatingTask = scheduler.runTaskTimer(plugin, repeatingRuns::incrementAndGet, 0, 1);
        SchedulerBridge.heartbeat();
        assertEquals(1, repeatingRuns.get());
        SchedulerBridge.heartbeat();
        assertEquals(2, repeatingRuns.get());
        repeatingTask.cancel();
        SchedulerBridge.heartbeat();
        assertEquals(2, repeatingRuns.get(), "Task should not run after cancellation");

        // 4. Async task execution
        java.util.concurrent.CountDownLatch latch = new java.util.concurrent.CountDownLatch(1);
        java.util.concurrent.atomic.AtomicReference<Thread> asyncThread = new java.util.concurrent.atomic.AtomicReference<>();
        scheduler.runTaskAsynchronously(plugin, () -> {
            asyncThread.set(Thread.currentThread());
            latch.countDown();
        });
        SchedulerBridge.heartbeat();
        assertTrue(latch.await(2, java.util.concurrent.TimeUnit.SECONDS), "Async task must execute");
        assertNotEquals(Thread.currentThread(), asyncThread.get(), "Async task must execute on separate worker thread");
    }

    @Test
    void heartbeatTicksPaperGlobalRegionScheduler() {
        // Stops the fallback ticker (waiting out a running heartbeat), so only the heartbeats below run.
        SchedulerBridge.onServerTick();
        org.bukkit.plugin.Plugin plugin = createMockPlugin("GlobalSchedulerTestPlugin");
        java.util.concurrent.atomic.AtomicInteger runs = new java.util.concurrent.atomic.AtomicInteger();
        org.bukkit.Bukkit.getGlobalRegionScheduler().run(plugin, task -> runs.incrementAndGet());
        org.bukkit.Bukkit.getGlobalRegionScheduler().runDelayed(plugin, task -> runs.incrementAndGet(), 2);
        SchedulerBridge.heartbeat();
        assertEquals(1, runs.get(), "GlobalRegionScheduler.run() task must run on the next heartbeat");
        SchedulerBridge.heartbeat();
        SchedulerBridge.heartbeat();
        assertEquals(2, runs.get(), "GlobalRegionScheduler.runDelayed() task must run after its delay");
    }

    /**
     * Luxurious S11 (FINAL §3.10, Folia API phase 1): the Folia scheduler API works on the one Bukkit main thread.
     * RegionScheduler tasks run on the next heartbeat on the main thread, AsyncScheduler tasks off it, and
     * isOwnedByCurrentRegion / isGlobalTickThread are true exactly on the main thread (the holder of the main token in
     * Pumpkin's regions mode), so Folia-aware plugins run unchanged. Phase 2 (region tasks run by Pumpkin's region
     * loops) is planned in impl_S11.md.
     */
    @Test
    void foliaSchedulerApiRunsOnTheMainThread() throws Exception {
        // Stops the fallback ticker (waiting out a running heartbeat), so only the heartbeats below run.
        SchedulerBridge.onServerTick();
        org.bukkit.plugin.Plugin plugin = createMockPlugin("FoliaApiTestPlugin");
        org.bukkit.World world = Bukkit.getWorld("world");
        assertNotNull(world);
        Thread main = Thread.currentThread();
        java.util.concurrent.atomic.AtomicReference<Thread> regionThread = new java.util.concurrent.atomic.AtomicReference<>();
        java.util.concurrent.atomic.AtomicBoolean ownedInTask = new java.util.concurrent.atomic.AtomicBoolean();
        Bukkit.getRegionScheduler().run(plugin, world, 0, 0, task -> {
            regionThread.set(Thread.currentThread());
            ownedInTask.set(Bukkit.isOwnedByCurrentRegion(world, 0, 0));
        });
        SchedulerBridge.heartbeat();
        assertEquals(main, regionThread.get(), "RegionScheduler.run() task must run on the main thread's heartbeat");
        assertTrue(ownedInTask.get(), "a region task owns its region");

        assertTrue(Bukkit.isOwnedByCurrentRegion(world, 0, 0));
        assertTrue(Bukkit.isOwnedByCurrentRegion(new org.bukkit.Location(world, 1_000_000, 64, 1_000_000)));
        assertTrue(Bukkit.isGlobalTickThread());

        java.util.concurrent.atomic.AtomicBoolean ownedOffMain = new java.util.concurrent.atomic.AtomicBoolean(true);
        java.util.concurrent.atomic.AtomicBoolean globalOffMain = new java.util.concurrent.atomic.AtomicBoolean(true);
        Thread other = new Thread(() -> {
            ownedOffMain.set(Bukkit.isOwnedByCurrentRegion(world, 0, 0));
            globalOffMain.set(Bukkit.isGlobalTickThread());
        }, "folia-api-test-other");
        other.start();
        other.join(5_000);
        assertFalse(ownedOffMain.get(), "another thread does not own a region");
        assertFalse(globalOffMain.get(), "another thread is not the global tick thread");

        java.util.concurrent.CountDownLatch latch = new java.util.concurrent.CountDownLatch(1);
        java.util.concurrent.atomic.AtomicReference<Thread> asyncThread = new java.util.concurrent.atomic.AtomicReference<>();
        Bukkit.getAsyncScheduler().runNow(plugin, task -> {
            asyncThread.set(Thread.currentThread());
            latch.countDown();
        });
        assertTrue(latch.await(5, java.util.concurrent.TimeUnit.SECONDS), "AsyncScheduler.runNow() task must run");
        assertNotEquals(main, asyncThread.get(), "AsyncScheduler tasks run off the main thread");
    }

    /** A Pumpkin with regions for {@link FoliaBridge}: it records what it is asked to queue. */
    private static final class FakeRegions implements FoliaBridge.Host {
        record Queued(String kind, java.util.UUID id, int chunkX, int chunkZ, int taskId, int retiredId, long delay) {}

        final java.util.List<Queued> queued = new java.util.concurrent.CopyOnWriteArrayList<>();
        final java.util.List<int[]> areas = new java.util.concurrent.CopyOnWriteArrayList<>();
        /** What the next schedules answer. */
        volatile FoliaBridge.Answer scheduleAnswer = FoliaBridge.Answer.YES;
        /** Non-null: the area questions answer this. */
        volatile FoliaBridge.Answer areaAnswer;
        /** True: the area questions throw. */
        volatile boolean areaFails;

        @Override
        public FoliaBridge.Answer regionSchedule(java.util.UUID world, int chunkX, int chunkZ, int taskId, long delayTicks) {
            queued.add(new Queued("region", world, chunkX, chunkZ, taskId, 0, delayTicks));
            return scheduleAnswer;
        }

        @Override
        public FoliaBridge.Answer entitySchedule(java.util.UUID entity, int taskId, int retiredTaskId, long delayTicks) {
            queued.add(new Queued("entity", entity, 0, 0, taskId, retiredTaskId, delayTicks));
            return scheduleAnswer;
        }

        @Override
        public FoliaBridge.Answer ownsArea(java.util.UUID world, int minChunkX, int minChunkZ, int maxChunkX, int maxChunkZ) {
            if (areaFails) throw new IllegalStateException("bridge down");
            areas.add(new int[]{minChunkX, minChunkZ, maxChunkX, maxChunkZ});
            if (areaAnswer != null) return areaAnswer;
            // The current region owns the chunks from (-1, -1) to (1, 1).
            boolean owned = minChunkX >= -1 && minChunkZ >= -1 && maxChunkX <= 1 && maxChunkZ <= 1;
            return owned ? FoliaBridge.Answer.YES : FoliaBridge.Answer.NO;
        }

        @Override
        public FoliaBridge.Answer ownsEntity(java.util.UUID entity) {
            return FoliaBridge.Answer.NO;
        }

        Queued last() {
            return queued.get(queued.size() - 1);
        }
    }

    /**
     * Folia API phase 2 in regions mode: the region scheduler and the entity schedulers hand their
     * tasks to Pumpkin (here a fake), with Folia's delays; a task Pumpkin hands back runs on the
     * primary thread once; a repeating task queues itself again and stops when cancelled; an entity
     * removed in Pumpkin runs its retired task once and never the task; isOwnedByCurrentRegion asks
     * Pumpkin with Folia's chunk box. Without regions everything stays as before (see
     * foliaSchedulerApiRunsOnTheMainThread).
     */
    @Test
    void foliaTasksGoToPumpkinsRegions() {
        FakeRegions regions = new FakeRegions();
        FoliaBridge.useHost(regions);
        try {
            org.bukkit.plugin.Plugin plugin = createMockPlugin("FoliaRegionsTestPlugin");
            org.bukkit.World world = Bukkit.getWorld("world");
            assertNotNull(world);
            java.util.List<String> log = new java.util.concurrent.CopyOnWriteArrayList<>();

            // Region scheduler: execute (0), runDelayed (3), runAtFixedRate (1, then every 2).
            Bukkit.getRegionScheduler().execute(plugin, world, 4, -2, () -> log.add("x"));
            FakeRegions.Queued x = regions.last();
            assertEquals(new FakeRegions.Queued("region", world.getUID(), 4, -2, x.taskId(), 0, 0L), x);
            Bukkit.getRegionScheduler().runDelayed(plugin, world, 1, 1, task -> log.add("d3"), 3);
            FakeRegions.Queued d3 = regions.last();
            assertEquals(3L, d3.delay());
            io.papermc.paper.threadedregions.scheduler.ScheduledTask repeating =
                Bukkit.getRegionScheduler().runAtFixedRate(plugin, world, 0, 0, task -> {
                    log.add("r");
                    log.add(Bukkit.isPrimaryThread() ? "primary" : "not primary");
                }, 1, 2);
            FakeRegions.Queued r1 = regions.last();
            assertEquals(1L, r1.delay());
            assertTrue(log.isEmpty(), "nothing runs before Pumpkin hands a task back");

            FoliaBridge.runTask(x.taskId());
            FoliaBridge.runTask(x.taskId());
            // Plugins not ready: the task asks for its next turn (same id, delay 1) and stays.
            int before = regions.queued.size();
            FoliaBridge.runTask(d3.taskId(), FoliaBridge.REQUEUE);
            assertEquals(new FakeRegions.Queued("region", world.getUID(), 1, 1, d3.taskId(), 0, 1L), regions.last());
            assertEquals(before + 1, regions.queued.size());
            assertEquals(java.util.List.of("x"), log, "a requeued task does not run");
            FoliaBridge.runTask(d3.taskId());
            FoliaBridge.runTask(r1.taskId());
            assertEquals(java.util.List.of("x", "d3", "r", "primary"), log, "each task once, on the primary thread");
            FakeRegions.Queued r2 = regions.last();
            assertNotEquals(r1.taskId(), r2.taskId());
            assertEquals(2L, r2.delay(), "a repeating task queues itself with its period");
            assertEquals(
                io.papermc.paper.threadedregions.scheduler.ScheduledTask.CancelledState.CANCELLED_BY_CALLER,
                repeating.cancel()
            );
            FoliaBridge.runTask(r2.taskId());
            assertEquals(4, log.size(), "a cancelled task does not run");
            assertThrows(IllegalArgumentException.class,
                () -> Bukkit.getRegionScheduler().runDelayed(plugin, world, 0, 0, task -> {}, 0));

            // isOwnedByCurrentRegion: Folia's chunk box, Pumpkin's answer.
            assertTrue(Bukkit.isOwnedByCurrentRegion(world, 0, 0));
            assertFalse(Bukkit.isOwnedByCurrentRegion(world, 5, 5));
            assertTrue(Bukkit.isOwnedByCurrentRegion(world, 0, 0, 1));
            assertFalse(Bukkit.isOwnedByCurrentRegion(world, 0, 0, 2));
            assertTrue(Bukkit.isOwnedByCurrentRegion(new org.bukkit.Location(world, 31, 64, -16)));
            assertFalse(Bukkit.isOwnedByCurrentRegion(new org.bukkit.Location(world, 32, 64, 0)));
            assertTrue(Bukkit.isOwnedByCurrentRegion(world, -1, -1, 1, 1));
            assertArrayEquals(new int[]{-2, -2, 2, 2}, regions.areas.get(3), "radius 2 around (0, 0)");
            assertArrayEquals(new int[]{1, -1, 1, -1}, regions.areas.get(4), "block (31, -16) is chunk (1, -1)");
            // A failed question in regions mode counts as not owned (the plugin then schedules).
            regions.areaFails = true;
            assertFalse(Bukkit.isOwnedByCurrentRegion(world, 0, 0));
            regions.areaFails = false;

            // Entity scheduler: the task, then (entity removed in Pumpkin) the retired task, once.
            net.minecraft.server.level.ServerLevel level = ((org.bukkit.craftbukkit.CraftWorld) world).getHandle();
            net.minecraft.world.entity.item.ItemEntity item = new net.minecraft.world.entity.item.ItemEntity(
                level, 0.5, 64, 0.5, new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.DIAMOND, 10)
            );
            org.bukkit.entity.Entity mirror = item.getBukkitEntity();
            assertNotNull(mirror.getScheduler().run(plugin, task -> log.add("e1"), () -> log.add("e1 retired")));
            FakeRegions.Queued e1 = regions.last();
            assertEquals("entity", e1.kind());
            assertEquals(mirror.getUniqueId(), e1.id());
            assertEquals(1L, e1.delay());
            assertNotNull(mirror.getScheduler().runDelayed(plugin, task -> log.add("e2"), () -> log.add("e2 retired"), 5));
            FakeRegions.Queued e2 = regions.last();
            assertEquals(5L, e2.delay());
            assertNotNull(mirror.getScheduler().run(plugin, task -> log.add("e3"), () -> log.add("e3 retired")));
            FakeRegions.Queued e3 = regions.last();

            // Plugins not ready for the task: it asks Pumpkin again with both ids.
            FoliaBridge.runTask(e1.taskId(), FoliaBridge.REQUEUE);
            assertEquals(new FakeRegions.Queued("entity", mirror.getUniqueId(), 0, 0, e1.taskId(), e1.retiredId(), 1L),
                regions.last());
            FoliaBridge.runTask(e1.taskId());
            FoliaBridge.runTask(e1.retiredId());
            // Pumpkin dropped e3 (its world went away): both ids are released, nothing runs.
            int pendingBefore = FoliaBridge.pending();
            FoliaBridge.runTask(e3.taskId(), FoliaBridge.RELEASE);
            assertEquals(pendingBefore - 2, FoliaBridge.pending(), "a release forgets the task and its retired task");
            FoliaBridge.runTask(e2.retiredId());
            FoliaBridge.runTask(e2.taskId());
            FoliaBridge.runTask(e2.retiredId());
            assertEquals(java.util.List.of("x", "d3", "r", "primary", "e1", "e2 retired"), log);
            assertTrue(item.isRemoved(), "the mirror of an entity Pumpkin removed is removed");
            int asked = regions.queued.size();
            assertNull(mirror.getScheduler().run(plugin, task -> log.add("late"), null), "a retired entity takes no tasks");
            assertEquals(asked, regions.queued.size(), "a retired entity's task is not sent to Pumpkin");
            assertEquals(0, FoliaBridge.pending(), "no task is left behind");
        } finally {
            FoliaBridge.useHost(null);
        }
    }

    /**
     * Folia API phase 2: only a schedule answer "no regions" switches the bridge to the global
     * fallback for good. An ownership answer without regions (a world without regions) keeps Paper's
     * answer and learns nothing; a schedule refused for one world falls back for that task only.
     */
    @Test
    void foliaBridgeLearnsGlobalModeOnlyFromTheServer() {
        FakeRegions regions = new FakeRegions();
        FoliaBridge.useHost(regions);
        try {
            org.bukkit.plugin.Plugin plugin = createMockPlugin("FoliaModeTestPlugin");
            org.bukkit.World world = Bukkit.getWorld("world");
            assertNotNull(world);
            // A world without regions: Paper's answer (true on the main thread), nothing learned.
            regions.areaAnswer = FoliaBridge.Answer.NO_REGIONS;
            assertTrue(Bukkit.isOwnedByCurrentRegion(world, 0, 0));
            regions.areaAnswer = null;
            // A schedule refused for this world: the global scheduler takes this task.
            regions.scheduleAnswer = FoliaBridge.Answer.NO;
            io.papermc.paper.threadedregions.scheduler.ScheduledTask refused =
                Bukkit.getRegionScheduler().runDelayed(plugin, world, 0, 0, task -> {}, 1);
            assertNotNull(refused);
            assertEquals(0, FoliaBridge.pending(), "a refused task is not kept");
            refused.cancel();
            // Regions answer again: the next task goes to Pumpkin.
            regions.scheduleAnswer = FoliaBridge.Answer.YES;
            int asked = regions.queued.size();
            Bukkit.getRegionScheduler().execute(plugin, world, 0, 0, () -> {});
            assertEquals(asked + 1, regions.queued.size(), "still asking Pumpkin after a refusal");
            assertEquals(1, FoliaBridge.pending());
            // The server runs global: learned, Pumpkin is not asked again.
            regions.scheduleAnswer = FoliaBridge.Answer.NO_REGIONS;
            Bukkit.getRegionScheduler().execute(plugin, world, 0, 0, () -> {});
            asked = regions.queued.size();
            Bukkit.getRegionScheduler().execute(plugin, world, 0, 0, () -> {});
            assertEquals(asked, regions.queued.size(), "global mode skips Pumpkin");
            assertEquals(0, FoliaBridge.owned(new Object[]{world, 0, 0}), "global mode keeps Paper's answer");
        } finally {
            FoliaBridge.useHost(null);
        }
    }

    @Test
    void commandBridgeAndDispatchWorks() {
        java.util.concurrent.atomic.AtomicBoolean cmdExecuted = new java.util.concurrent.atomic.AtomicBoolean(false);
        org.bukkit.command.Command testCmd = new org.bukkit.command.Command("phase5test") {
            @Override
            public boolean execute(org.bukkit.command.CommandSender sender, String commandLabel, String[] args) {
                cmdExecuted.set(true);
                return true;
            }

            @Override
            public java.util.List<String> tabComplete(org.bukkit.command.CommandSender sender, String alias, String[] args) {
                return java.util.List.of("candidate1", "candidate2");
            }
        };

        server.server.getCommandMap().register("phase5plugin", testCmd);

        // Direct CommandMap dispatch without leading slash
        assertTrue(
            server.server.getCommandMap().dispatch(server.server.getConsoleSender(), "phase5test"),
            "CommandMap.dispatch without leading slash must succeed"
        );
        cmdExecuted.set(false);

        // Dispatch via CommandBridge.dispatchRaw
        boolean executed = CommandBridge.dispatchRaw(null, "Console", true, "phase5test");
        assertTrue(executed, "Command dispatch must succeed");
        assertTrue(cmdExecuted.get(), "Command execute callback must be invoked");

        // Tab completion via CommandBridge.tabCompleteRaw
        String[] completions = CommandBridge.tabCompleteRaw(
            null, "Console", true, "phase5test can", "world", 0, 64, 0
        );
        assertNotNull(completions);
        assertTrue(completions.length > 0, "Tab completion must return candidates");
        assertEquals("candidate1", completions[0]);
    }

    @Test
    void directCommandRegistrationWorks() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "PolarTester", true, 789);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);

        // Direct registration into knownCommands (how dynamic command plugins / Polar subcommands register)
        java.util.concurrent.atomic.AtomicBoolean directExecuted = new java.util.concurrent.atomic.AtomicBoolean(false);
        org.bukkit.command.Command directCmd = new org.bukkit.command.Command("polargui") {
            @Override
            public boolean execute(org.bukkit.command.CommandSender sender, String label, String[] args) {
                directExecuted.set(true);
                return true;
            }
        };
        server.server.getCommandMap().getKnownCommands().put("polargui", directCmd);
        assertTrue(server.server.getCommandMap().getKnownCommands().containsKey("polargui"));

        boolean directHandled = CommandBridge.dispatchRaw(uuid.toString(), "PolarTester", true, "polargui");
        assertTrue(directHandled, "Directly registered command must dispatch successfully");
        assertTrue(directExecuted.get(), "Directly registered command execute callback must be invoked");

        java.util.concurrent.atomic.AtomicInteger runs = new java.util.concurrent.atomic.AtomicInteger();
        org.bukkit.command.Command failing = new org.bukkit.command.Command("polarfails") {
            @Override
            public boolean execute(org.bukkit.command.CommandSender sender, String label, String[] args) {
                runs.incrementAndGet();
                throw new IllegalStateException("expected by the test");
            }
        };
        server.server.getCommandMap().getKnownCommands().put("polarfails", failing);
        assertTrue(CommandBridge.dispatchRaw(uuid.toString(), "PolarTester", true, "/polarfails a"));
        assertEquals(1, runs.get(), "A command that throws must not run again");
    }

    public static class TestEventListener implements org.bukkit.event.Listener {
        final java.util.concurrent.atomic.AtomicBoolean tickReceived = new java.util.concurrent.atomic.AtomicBoolean(false);

        @org.bukkit.event.EventHandler
        public void onTick(com.destroystokyo.paper.event.server.ServerTickStartEvent event) {
            tickReceived.set(true);
        }
    }

    @Test
    void eventBridgeAndDispatchWorks() {
        org.bukkit.plugin.Plugin plugin = createMockPlugin("EventTestPlugin");
        TestEventListener listener = new TestEventListener();
        server.server.getPluginManager().registerEvents(listener, plugin);

        patchbukkit.events.Event protoEvent = patchbukkit.events.Event.newBuilder()
            .setServerTickStart(patchbukkit.events.ServerTickStartEvent.newBuilder().setTick(42).build())
            .build();

        byte[] resp = org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(
            protoEvent.toByteArray(), "EventTestPlugin"
        );
        assertNotNull(resp);
        assertTrue(listener.tickReceived.get(), "Registered listener must receive ServerTickStartEvent");
    }

    @Test
    void playerJoinEventUsesAuthenticCraftPlayer() {
        java.util.UUID uuid = java.util.UUID.randomUUID();

        // 1. AsyncPlayerPreLoginEvent fires first and must not prematurely create a "Player" ServerPlayer
        //    or throw "may only be triggered asynchronously" when dispatched via PluginManager.callEvent.
        patchbukkit.events.Event protoPreLogin = patchbukkit.events.Event.newBuilder()
            .setAsyncPlayerPreLogin(
                patchbukkit.events.AsyncPlayerPreLoginEvent.newBuilder()
                    .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()).build())
                    .setPlayerName("TestGrimPlayer")
                    .setIpAddress("127.0.0.1")
                    .build()
            )
            .build();
        org.bukkit.event.Event preLoginEvent = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(protoPreLogin);
        assertInstanceOf(org.bukkit.event.player.AsyncPlayerPreLoginEvent.class, preLoginEvent);
        assertDoesNotThrow(() -> Bukkit.getPluginManager().callEvent(preLoginEvent));

        // 2. PlayerLogin / PlayerJoin registers the player with their real username and entity ID
        VirtualChannelManager.registerPlayer(uuid.toString(), "TestGrimPlayer", true, 123);

        patchbukkit.events.Event protoJoin = patchbukkit.events.Event.newBuilder()
            .setPlayerJoin(
                patchbukkit.events.PlayerJoinEvent.newBuilder()
                    .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()).build())
                    .setEntityId(123)
                    .setJoinMessage("")
                    .build()
            )
            .build();

        org.bukkit.event.Event created = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(protoJoin);
        assertInstanceOf(org.bukkit.event.player.PlayerJoinEvent.class, created);
        org.bukkit.event.player.PlayerJoinEvent joinEvent = (org.bukkit.event.player.PlayerJoinEvent) created;
        assertInstanceOf(
            org.bukkit.craftbukkit.entity.CraftPlayer.class,
            joinEvent.getPlayer(),
            "PlayerJoinEvent player must be org.bukkit.craftbukkit.entity.CraftPlayer"
        );
        org.bukkit.craftbukkit.entity.CraftPlayer cp = (org.bukkit.craftbukkit.entity.CraftPlayer) joinEvent.getPlayer();
        assertEquals("TestGrimPlayer", cp.getName());
        assertEquals(123, cp.getEntityId());
        assertNotNull(cp.getHandle().connection);
        assertNotNull(cp.getHandle().connection.connection);
        assertNotNull(cp.getHandle().connection.connection.channel);
    }

    public static class PaperChatTestListener implements org.bukkit.event.Listener {
        final java.util.concurrent.atomic.AtomicReference<String> receivedMsg =
            new java.util.concurrent.atomic.AtomicReference<>();

        @org.bukkit.event.EventHandler
        public void onPaperChat(io.papermc.paper.event.player.AsyncChatEvent event) {
            receivedMsg.set(
                net.kyori.adventure.text.serializer.plain.PlainTextComponentSerializer.plainText()
                    .serialize(event.message())
            );
            event.message(Component.text("ModifiedByPaperChat"));
        }
    }

    @Test
    void playerInventoryWorldBridgeAndPaperChatWork() throws Exception {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "BridgeTestPlayer", false, 456);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player, "Registered player must be found via Bukkit.getPlayer");

        // 1. PlayerBridge state operations
        player.setHealth(15.0);
        assertEquals(15.0, player.getHealth(), 0.01);
        player.setFoodLevel(14);
        assertEquals(14, player.getFoodLevel());
        player.setSaturation(3.5f);
        assertEquals(3.5f, player.getSaturation(), 0.01f);
        player.setLevel(7);
        assertEquals(7, player.getLevel());
        player.setAllowFlight(true);
        assertTrue(player.getAllowFlight());
        player.setFlying(true);
        assertTrue(player.isFlying());
        player.setSneaking(true);
        assertTrue(player.isSneaking());
        player.setSprinting(true);
        assertTrue(player.isSprinting());
        player.setGameMode(org.bukkit.GameMode.CREATIVE);
        assertEquals(org.bukkit.GameMode.CREATIVE, player.getGameMode());

        // 2. InventoryBridge operations
        org.bukkit.inventory.PlayerInventory inv = player.getInventory();
        assertNotNull(inv);
        inv.clear();
        inv.setHeldItemSlot(2);
        assertEquals(2, inv.getHeldItemSlot());
        inv.setItemInMainHand(new ItemStack(Material.DIAMOND_PICKAXE, 1));
        assertEquals(Material.DIAMOND_PICKAXE, inv.getItemInMainHand().getType());
        assertEquals(Material.DIAMOND_PICKAXE, inv.getItem(2).getType());
        inv.setItemInOffHand(new ItemStack(Material.SHIELD, 1));
        assertEquals(Material.SHIELD, inv.getItemInOffHand().getType());
        inv.setHelmet(new ItemStack(Material.DIAMOND_HELMET, 1));
        assertEquals(Material.DIAMOND_HELMET, inv.getHelmet().getType());

        // 3. WorldBridge metadata, gamerules, PvP & WorldBorder operations
        org.bukkit.World world = server.server.getWorld("world");
        assertNotNull(world);
        world.setTime(6000L);
        assertEquals(6000L, world.getTime());
        world.setStorm(true);
        assertTrue(world.hasStorm());
        world.setStorm(false);
        assertFalse(world.hasStorm());
        world.setDifficulty(org.bukkit.Difficulty.HARD);
        assertEquals(org.bukkit.Difficulty.HARD, world.getDifficulty());
        world.setPVP(true);
        assertTrue(world.getPVP());
        world.setGameRule(org.bukkit.GameRule.KEEP_INVENTORY, true);
        assertEquals(Boolean.TRUE, world.getGameRuleValue(org.bukkit.GameRule.KEEP_INVENTORY));
        org.bukkit.WorldBorder border = world.getWorldBorder();
        assertNotNull(border);
        border.setCenter(10.0, 20.0);
        border.setSize(500.0);
        assertEquals(500.0, border.getSize(), 0.01);

        // 4. ServerBridge operations
        server.server.setMotd("PatchBukkit Test MOTD");
        assertEquals("PatchBukkit Test MOTD", server.server.getMotd());
        server.server.setMaxPlayers(42);
        assertEquals(42, server.server.getMaxPlayers());
        server.server.setIdleTimeout(15);
        assertEquals(15, server.server.getIdleTimeout());
        org.bukkit.ServerTickManager tickManager = server.server.getServerTickManager();
        assertNotNull(tickManager);
        tickManager.setTickRate(20.0f);
        assertEquals(20.0f, tickManager.getTickRate(), 0.01f);

        // 5. PlayerBridge UI / cooldown / sound / particle helpers
        player.setDisplayName("CustomBridgeName");
        assertEquals("CustomBridgeName", player.getDisplayName());
        player.setPlayerListName("CustomTabName");
        assertEquals("CustomTabName", player.getPlayerListName());
        player.setPlayerListHeaderFooter("Header", "Footer");
        player.sendTitle("Title", "Subtitle", 10, 40, 10);
        player.sendActionBar(Component.text("ActionBar"));
        player.setCooldown(Material.ENDER_PEARL, 20);
        assertTrue(player.getCooldown(Material.ENDER_PEARL) >= 0);

        // 6. Rich ItemStack metadata round-trip (damage, customName, lore, enchantments, unbreakable, customData/PDC, components)
        ItemStack richSword = new ItemStack(Material.DIAMOND_SWORD, 1);
        ItemMeta swordMeta = richSword.getItemMeta();
        assertNotNull(swordMeta);
        ((org.bukkit.inventory.meta.Damageable) swordMeta).setDamage(42);
        swordMeta.setDisplayName("Excalibur");
        swordMeta.setLore(List.of("Line 1", "Line 2"));
        swordMeta.setUnbreakable(true);
        swordMeta.addEnchant(Enchantment.SHARPNESS, 5, true);
        swordMeta.setCustomModelData(4242);
        swordMeta.setEnchantmentGlintOverride(true);
        NamespacedKey pdcKey = new NamespacedKey("testplugin", "custom_id");
        swordMeta.getPersistentDataContainer().set(pdcKey, PersistentDataType.STRING, "sword_tag_123");
        richSword.setItemMeta(swordMeta);

        net.minecraft.world.item.ItemStack nmsSword = org.bukkit.craftbukkit.inventory.CraftItemStack.asNMSCopy(richSword);
        patchbukkit.itemstack.ItemStack protoSword = InventoryBridge.nmsToProto(nmsSword);
        assertEquals(42, protoSword.getDamage());
        assertEquals("Excalibur", protoSword.getCustomName());
        assertEquals(List.of("Line 1", "Line 2"), protoSword.getLoreList());
        assertTrue(protoSword.getUnbreakable());
        assertEquals(5, protoSword.getEnchantmentsOrDefault("minecraft:sharpness", 0));
        assertFalse(protoSword.getCustomData().isEmpty());
        assertFalse(protoSword.getItemNbt().isEmpty());

        net.minecraft.world.item.ItemStack restoredNms = InventoryBridge.protoToNms(protoSword);
        ItemStack restoredBukkit = org.bukkit.craftbukkit.inventory.CraftItemStack.asBukkitMirror(restoredNms);
        ItemMeta restoredMeta = restoredBukkit.getItemMeta();
        assertNotNull(restoredMeta);
        assertEquals(42, ((org.bukkit.inventory.meta.Damageable) restoredMeta).getDamage());
        assertEquals("Excalibur", restoredMeta.getDisplayName());
        assertEquals(List.of("Line 1", "Line 2"), restoredMeta.getLore());
        assertTrue(restoredMeta.isUnbreakable());
        assertEquals(5, restoredMeta.getEnchantLevel(Enchantment.SHARPNESS));
        assertEquals(4242, restoredMeta.getCustomModelData());
        assertEquals(Boolean.TRUE, restoredMeta.getEnchantmentGlintOverride());
        assertEquals("sword_tag_123", restoredMeta.getPersistentDataContainer().get(pdcKey, PersistentDataType.STRING));

        // 7. (Chat no longer goes through a hand-made AsyncChatEvent: PLAYER_CHAT runs Paper's own
        // chat in ChatBridge.chat, and the AsyncPlayerChat proto is never sent.)
        org.bukkit.plugin.Plugin plugin = createMockPlugin("PaperChatPlugin");

        // 8. CraftLivingEntity & extended event round-trip verification
        org.bukkit.entity.Pig pig = world.spawn(new org.bukkit.Location(world, 0, 64, 0), org.bukkit.entity.Pig.class);
        assertNotNull(pig);
        pig.setHealth(7.5);
        assertEquals(7.5, pig.getHealth(), 0.01);
        pig.setPose(org.bukkit.entity.Pose.SITTING, false);
        assertEquals(org.bukkit.entity.Pose.SITTING, pig.getPose());
        pig.remove();

        // Verify TabCompleteEvent & ServerCommandEvent creation + serialization
        patchbukkit.events.Event protoTab = patchbukkit.events.Event.newBuilder()
            .setTabComplete(
                patchbukkit.events.TabCompleteEvent.newBuilder()
                    .setBuffer("/gamemode ")
                    .addCompletions("survival")
                    .addCompletions("creative")
                    .build()
            )
            .build();
        org.bukkit.event.Event tabEvent = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(protoTab);
        assertInstanceOf(org.bukkit.event.server.TabCompleteEvent.class, tabEvent);
        org.bukkit.event.server.TabCompleteEvent tce = (org.bukkit.event.server.TabCompleteEvent) tabEvent;
        assertEquals(List.of("survival", "creative"), tce.getCompletions());
        tce.setCompletions(List.of("spectator"));
        patchbukkit.events.FireEventResponse tabResp = patchbukkit.events.FireEventResponse.parseFrom(
            org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(tce)
        );
        assertEquals(List.of("spectator"), tabResp.getData().getTabComplete().getCompletionsList());

        // 9. Verify comprehensive event instantiation across World, Server, Entity, Vehicle & Hanging events
        org.bukkit.event.Event weatherEv = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
            patchbukkit.events.Event.newBuilder()
                .setWeatherChange(patchbukkit.events.WeatherChangeEvent.newBuilder().setToWeatherState(true))
                .build()
        );
        assertInstanceOf(org.bukkit.event.weather.WeatherChangeEvent.class, weatherEv);

        org.bukkit.event.Event pingEv = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
            patchbukkit.events.Event.newBuilder()
                .setServerListPing(
                    patchbukkit.events.ServerListPingEvent.newBuilder()
                        .setMotd("Test Ping")
                        .setNumPlayers(5)
                        .setMaxPlayers(20)
                )
                .build()
        );
        assertInstanceOf(org.bukkit.event.server.ServerListPingEvent.class, pingEv);
        assertInstanceOf(com.destroystokyo.paper.event.server.PaperServerListPingEvent.class, pingEv);
        assertDoesNotThrow(() -> {
            for (org.bukkit.entity.Player p : (org.bukkit.event.server.ServerListPingEvent) pingEv) {
                // Must be iterable without throwing UnsupportedOperationException
            }
        });

        // An event about an entity that nobody knows is not made up.
        assertNull(org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
            patchbukkit.events.Event.newBuilder()
                .setEntityDamageByEntity(
                    patchbukkit.events.EntityDamageByEntityEvent.newBuilder()
                        .setEntityId(101)
                        .setDamagerId(102)
                        .setDamage(6.0f)
                        .setCause("ENTITY_ATTACK")
                )
                .build()
        ));
        assertNull(org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
            patchbukkit.events.Event.newBuilder()
                .setVehicleCreate(patchbukkit.events.VehicleCreateEvent.newBuilder().setVehicleId(201))
                .build()
        ));
        assertNull(org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
            patchbukkit.events.Event.newBuilder()
                .setSlimeSplit(patchbukkit.events.SlimeSplitEvent.newBuilder().setEntityId(202).setCount(3))
                .build()
        ));

        // 10. Verify Plugin Messaging Channel registration and incoming payload dispatch
        java.util.concurrent.atomic.AtomicReference<byte[]> receivedPayload = new java.util.concurrent.atomic.AtomicReference<>();
        server.server.getMessenger().registerIncomingPluginChannel(
            plugin,
            "patchbukkit:test",
            (ch, p, msg) -> receivedPayload.set(msg)
        );
        org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
            patchbukkit.events.Event.newBuilder()
                .setPlayerCustomPayload(
                    patchbukkit.events.PlayerCustomPayloadEvent.newBuilder()
                        .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()))
                        .setChannel("patchbukkit:test")
                        .setData(com.google.protobuf.ByteString.copyFromUtf8("hello-channel"))
                )
                .build()
        );
        assertNotNull(receivedPayload.get());
        assertEquals("hello-channel", new String(receivedPayload.get(), java.nio.charset.StandardCharsets.UTF_8));
        // Paper registers a channel only through minecraft:register, never the channel a payload came on.
        assertFalse(player.getListeningPluginChannels().contains("patchbukkit:test"));
        assertNull(org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
            patchbukkit.events.Event.newBuilder()
                .setPlayerRegisterChannel(patchbukkit.events.PlayerRegisterChannelEvent.newBuilder()
                    .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()))
                    .setChannel("patchbukkit:test"))
                .build()));
        assertTrue(player.getListeningPluginChannels().contains("patchbukkit:test"));

        // 11. Verify Custom GUI Inventory open, click (slot/clickType/action/item), and close lifecycle
        org.bukkit.inventory.Inventory customGui = Bukkit.createInventory(
            null,
            27,
            net.kyori.adventure.text.Component.text("Test Menu")
        );
        org.bukkit.inventory.ItemStack guiButton = new org.bukkit.inventory.ItemStack(Material.DIAMOND, 3);
        customGui.setItem(13, guiButton);
        player.openInventory(customGui);
        assertEquals(27, player.getOpenInventory().getTopInventory().getSize());

        org.bukkit.event.Event clickEvRaw = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
            patchbukkit.events.Event.newBuilder()
                .setInventoryClick(
                    patchbukkit.events.InventoryClickEvent.newBuilder()
                        .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()))
                        .setClickType("Right")
                        .setSlot(13)
                        .setRawSlot(13)
                        .setHotbarButton(-1)
                        // Pumpkin always sends the clicked item; without a native screen mirror
                        // (no NativeFastPathFfi here) the event is built from it.
                        .setClickedItemName("minecraft:diamond")
                        .setClickedItemCount(3)
                )
                .build()
        );
        assertInstanceOf(org.bukkit.event.inventory.InventoryClickEvent.class, clickEvRaw);
        org.bukkit.event.inventory.InventoryClickEvent clickEv =
            (org.bukkit.event.inventory.InventoryClickEvent) clickEvRaw;
        assertEquals(13, clickEv.getRawSlot());
        assertEquals(13, clickEv.getSlot());
        assertEquals(org.bukkit.event.inventory.ClickType.RIGHT, clickEv.getClick());
        assertEquals(org.bukkit.event.inventory.InventoryAction.PICKUP_HALF, clickEv.getAction());
        assertNotNull(clickEv.getCurrentItem());
        assertEquals(Material.DIAMOND, clickEv.getCurrentItem().getType());
        assertEquals(3, clickEv.getCurrentItem().getAmount());

        // Closing the inventory resets player's open container back to player inventory
        byte[] closeBytes = patchbukkit.events.Event.newBuilder()
            .setInventoryClose(
                patchbukkit.events.InventoryCloseEvent.newBuilder()
                    .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()))
                    .setReason("PLAYER")
            )
            .build()
            .toByteArray();
        org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(closeBytes, "");
        assertEquals(
            org.bukkit.event.inventory.InventoryType.CRAFTING,
            player.getOpenInventory().getTopInventory().getType()
        );
    }

    @Test
    void nativePaperPluginDependencyOrderAndStartupPostworldPhasesWork() {
        assertNotNull(Bukkit.getPluginManager().getPlugin("ZzCore"));
        assertNotNull(Bukkit.getPluginManager().getPlugin("MmMiddle"));
        assertNotNull(Bukkit.getPluginManager().getPlugin("AaLeaf"));
        assertTrue(Bukkit.getPluginManager().isPluginEnabled("ZzCore"));
        assertTrue(Bukkit.getPluginManager().isPluginEnabled("MmMiddle"));
        assertTrue(Bukkit.getPluginManager().isPluginEnabled("AaLeaf"));

        int loadZz = PLUGIN_LIFECYCLE_LOG.indexOf("load:ZzCore");
        int loadMm = PLUGIN_LIFECYCLE_LOG.indexOf("load:MmMiddle");
        int loadAa = PLUGIN_LIFECYCLE_LOG.indexOf("load:AaLeaf");
        assertTrue(loadZz >= 0 && loadMm >= 0 && loadAa >= 0, "All 3 plugins must run onLoad: " + PLUGIN_LIFECYCLE_LOG);
        assertTrue(loadZz < loadMm, "ZzCore must load before MmMiddle: " + PLUGIN_LIFECYCLE_LOG);
        assertTrue(loadMm < loadAa, "MmMiddle must load before AaLeaf: " + PLUGIN_LIFECYCLE_LOG);

        int enableZz = PLUGIN_LIFECYCLE_LOG.indexOf("enable:ZzCore:worlds=0");
        int worldInit = PLUGIN_LIFECYCLE_LOG.indexOf("worldInit:world");
        int worldLoad = PLUGIN_LIFECYCLE_LOG.indexOf("worldLoad:world");
        int enableMm = PLUGIN_LIFECYCLE_LOG.indexOf("enable:MmMiddle:worlds=1");
        int enableAa = PLUGIN_LIFECYCLE_LOG.indexOf("enable:AaLeaf:worlds=1");
        int serverLoad = PLUGIN_LIFECYCLE_LOG.indexOf("serverLoad:STARTUP");

        assertTrue(enableZz >= 0, "STARTUP plugin ZzCore must enable before worlds exist: " + PLUGIN_LIFECYCLE_LOG);
        assertTrue(worldInit > enableZz, "WorldInitEvent must fire after STARTUP plugins enable: " + PLUGIN_LIFECYCLE_LOG);
        assertTrue(worldLoad > worldInit, "WorldLoadEvent must fire after WorldInitEvent: " + PLUGIN_LIFECYCLE_LOG);
        assertTrue(enableMm > worldLoad, "POSTWORLD plugin MmMiddle must enable after worlds load: " + PLUGIN_LIFECYCLE_LOG);
        assertTrue(enableAa > enableMm, "POSTWORLD plugin AaLeaf must enable after MmMiddle: " + PLUGIN_LIFECYCLE_LOG);
        assertTrue(serverLoad > enableAa, "ServerLoadEvent(STARTUP) must fire after POSTWORLD plugins enable: " + PLUGIN_LIFECYCLE_LOG);
    }

    @Test
    void bridgePatcherComposesMultiBridgeTargetsWithoutClobbering() {
        List<String> craftServerSources = BridgePatcher.getAppliedSources(CraftServer.class);
        assertTrue(craftServerSources.contains("ServerBridge"), "CraftServer must have ServerBridge: " + craftServerSources);
        assertTrue(craftServerSources.contains("CommandBridge"), "CraftServer must have CommandBridge: " + craftServerSources);

        List<String> humanSources = BridgePatcher.getAppliedSources(org.bukkit.craftbukkit.entity.CraftHumanEntity.class);
        assertTrue(humanSources.contains("PlayerBridge"), "CraftHumanEntity must have PlayerBridge: " + humanSources);
        assertTrue(humanSources.contains("InventoryBridge"), "CraftHumanEntity must have InventoryBridge: " + humanSources);

        List<String> livingSources = BridgePatcher.getAppliedSources(org.bukkit.craftbukkit.entity.CraftLivingEntity.class);
        assertEquals(List.of("EntityBridge"), livingSources, "CraftLivingEntity must be owned by EntityBridge");

        List<String> emptyChunkSources = BridgePatcher.getAppliedSources(net.minecraft.world.level.chunk.EmptyLevelChunk.class);
        assertEquals(List.of("WorldBridge"), emptyChunkSources, "EmptyLevelChunk must be patched cleanly by WorldBridge");
    }

    @Test
    void virtualPlayersAreVisibleInWorldGetPlayersAndBundlePacketsUnpack() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        net.minecraft.server.level.ServerPlayer sp =
            VirtualChannelManager.getInstance().getOrCreateServerPlayer(uuid, "WorldPlayer", 4242);
        assertNotNull(sp);

        org.bukkit.World overworld = Bukkit.getWorld("world");
        assertNotNull(overworld);
        assertTrue(
            overworld.getPlayers().stream().anyMatch(p -> p.getUniqueId().equals(uuid)),
            "world.getPlayers() must include virtual player"
        );

        // Verify ClientboundBundlePacket unpacks cleanly in bundle_packer without throwing
        org.patchbukkit.network.PatchBukkitVirtualChannel channel =
            (org.patchbukkit.network.PatchBukkitVirtualChannel) sp.connection.connection.channel;
        assertNotNull(channel);
        channel.setSuppressOutboundBridge(true);
        java.util.List<net.minecraft.network.protocol.Packet<? super net.minecraft.network.protocol.game.ClientGamePacketListener>> sub =
            java.util.List.of(
                new ClientboundSystemChatPacket(net.minecraft.network.chat.Component.literal("one"), false),
                new ClientboundSystemChatPacket(net.minecraft.network.chat.Component.literal("two"), false)
            );
        net.minecraft.network.protocol.game.ClientboundBundlePacket bundle =
            new net.minecraft.network.protocol.game.ClientboundBundlePacket(sub);
        assertDoesNotThrow(() -> {
            channel.writeOutbound(bundle);
            channel.flushOutbound();
        });

        VirtualChannelManager.getInstance().removePlayer(uuid);
        assertFalse(
            overworld.getPlayers().stream().anyMatch(p -> p.getUniqueId().equals(uuid)),
            "world.getPlayers() must no longer include removed player"
        );
    }

    @Test
    void eventFactoryHandlesAirClicksDoubleSlashesNullMessagesPermissionsAndDamageCauses() throws Exception {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        net.minecraft.server.level.ServerPlayer sp =
            VirtualChannelManager.getInstance().getOrCreateServerPlayer(uuid, "EventTester", 7777);
        assertNotNull(sp);
        org.bukkit.entity.Player player = sp.getBukkitEntity();
        org.bukkit.plugin.Plugin plugin = Bukkit.getPluginManager().getPlugin("ZzCore");
        assertNotNull(plugin);

        try {
            // 1. Air click PlayerInteractEvent must NOT be auto-cancelled
            byte[] airClickRespBytes = org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(
                patchbukkit.events.Event.newBuilder()
                    .setPlayerInteract(
                        patchbukkit.events.PlayerInteractEvent.newBuilder()
                            .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()))
                            .setAction("RIGHT_CLICK_AIR")
                    )
                    .build()
                    .toByteArray(),
                ""
            );
            patchbukkit.events.FireEventResponse airClickResp = patchbukkit.events.FireEventResponse.parseFrom(airClickRespBytes);
            assertFalse(airClickResp.getCancelled(), "RIGHT_CLICK_AIR must not be auto-cancelled when no listener denies item use");

            // 2. PlayerCommandSendEvent is Paper's event: the root names (//wand is "/wand"),
            //    removable by listeners, and what is left goes back to Pumpkin.
            org.bukkit.event.Event sendEvRaw = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
                patchbukkit.events.Event.newBuilder()
                    .setPlayerCommandSend(
                        patchbukkit.events.PlayerCommandSendEvent.newBuilder()
                            .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()))
                            .addCommands("/wand")
                            .addCommands("help")
                            .addCommands("tell")
                    )
                    .build()
            );
            assertInstanceOf(org.bukkit.event.player.PlayerCommandSendEvent.class, sendEvRaw);
            org.bukkit.event.player.PlayerCommandSendEvent sendEv = (org.bukkit.event.player.PlayerCommandSendEvent) sendEvRaw;
            assertEquals(java.util.List.of("/wand", "help", "tell"), java.util.List.copyOf(sendEv.getCommands()));
            sendEv.getCommands().remove("help");
            patchbukkit.events.FireEventResponse sendResp =
                patchbukkit.events.FireEventResponse.parseFrom(org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(sendEv));
            assertEquals(java.util.List.of("/wand", "tell"), sendResp.getData().getPlayerCommandSend().getCommandsList());

            // 3. PlayerDeathEvent preserves keepInventory=true and null deathMessage sets clearDeathMessage
            org.bukkit.event.Event deathEvRaw = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
                patchbukkit.events.Event.newBuilder()
                    .setPlayerDeath(
                        patchbukkit.events.PlayerDeathEvent.newBuilder()
                            .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()))
                            .setKeepInventory(true)
                            .setDroppedExp(12)
                            .setDeathMessage("EventTester fell")
                    )
                    .build()
            );
            assertInstanceOf(org.bukkit.event.entity.PlayerDeathEvent.class, deathEvRaw);
            org.bukkit.event.entity.PlayerDeathEvent deathEv = (org.bukkit.event.entity.PlayerDeathEvent) deathEvRaw;
            assertTrue(deathEv.getKeepInventory(), "keepInventory from Pumpkin must be preserved on PlayerDeathEvent");
            deathEv.deathMessage(null);
            patchbukkit.events.FireEventResponse deathResp =
                patchbukkit.events.FireEventResponse.parseFrom(org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(deathEv));
            assertTrue(deathResp.getData().getPlayerDeath().getClearDeathMessage(), "Setting deathMessage(null) must set clearDeathMessage");

            // 4. PlayerJoinEvent(null) & PlayerQuitEvent(null) set clear_*_message
            org.bukkit.event.player.PlayerJoinEvent joinEv = new org.bukkit.event.player.PlayerJoinEvent(player, (Component) null);
            patchbukkit.events.FireEventResponse joinResp =
                patchbukkit.events.FireEventResponse.parseFrom(org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(joinEv));
            assertTrue(joinResp.getData().getPlayerJoin().getClearJoinMessage());

            org.bukkit.event.player.PlayerQuitEvent quitEv = new org.bukkit.event.player.PlayerQuitEvent(player, (Component) null);
            patchbukkit.events.FireEventResponse quitResp =
                patchbukkit.events.FireEventResponse.parseFrom(org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(quitEv));
            assertTrue(quitResp.getData().getPlayerLeave().getClearLeaveMessage());

            // 5. PlayerPermissionCheckEvent evaluates Bukkit PermissionAttachment
            org.bukkit.permissions.PermissionAttachment att = player.addAttachment(plugin);
            att.setPermission("patchbukkit.custom.perm", true);
            byte[] permRespBytes = org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(
                patchbukkit.events.Event.newBuilder()
                    .setPlayerPermissionCheck(
                        patchbukkit.events.PlayerPermissionCheckEvent.newBuilder()
                            .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()))
                            .setPermission("patchbukkit.custom.perm")
                            .setResult(false)
                    )
                    .build()
                    .toByteArray(),
                ""
            );
            patchbukkit.events.FireEventResponse permResp = patchbukkit.events.FireEventResponse.parseFrom(permRespBytes);
            assertTrue(permResp.getData().getPlayerPermissionCheck().getResult(), "PermissionAttachment must grant permission in PlayerPermissionCheckEvent");
            att.remove();

            // 6. EntityDamageEvent with a damager is Paper's EntityDamageByEntityEvent and serializes mutated damage
            org.bukkit.event.Event dmgEvRaw = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
                patchbukkit.events.Event.newBuilder()
                    .setEntityDamage(
                        patchbukkit.events.EntityDamageEvent.newBuilder()
                            .setEntityId(sp.getId())
                            .setDamagerId(sp.getId())
                            .setDamage(6.0f)
                            .setDamageType("minecraft:player_attack")
                    )
                    .build()
            );
            assertInstanceOf(org.bukkit.event.entity.EntityDamageByEntityEvent.class, dmgEvRaw);
            org.bukkit.event.entity.EntityDamageByEntityEvent dmgEv =
                (org.bukkit.event.entity.EntityDamageByEntityEvent) dmgEvRaw;
            assertEquals(org.bukkit.event.entity.EntityDamageEvent.DamageCause.ENTITY_ATTACK, dmgEv.getCause());
            dmgEv.setDamage(9.5);
            patchbukkit.events.FireEventResponse dmgResp =
                patchbukkit.events.FireEventResponse.parseFrom(org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(dmgEv));
            assertEquals(patchbukkit.events.Event.DataCase.ENTITY_DAMAGE, dmgResp.getData().getDataCase());
            assertEquals(9.5f, dmgResp.getData().getEntityDamage().getDamage(), 0.01f);

            // 7. PlayerAnimationEvent fires ONCE (not twice via PlayerArmSwingEvent + PlayerAnimationEvent)
            java.util.concurrent.atomic.AtomicInteger animCount = new java.util.concurrent.atomic.AtomicInteger(0);
            org.bukkit.event.Listener animListener = new org.bukkit.event.Listener() {
                @org.bukkit.event.EventHandler
                public void onAnim(org.bukkit.event.player.PlayerAnimationEvent e) {
                    animCount.incrementAndGet();
                }
            };
            Bukkit.getPluginManager().registerEvents(animListener, plugin);
            try {
                org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(
                    patchbukkit.events.Event.newBuilder()
                        .setPlayerAnimation(
                            patchbukkit.events.PlayerAnimationEvent.newBuilder()
                                .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()))
                                .setAnimationType("ARM_SWING")
                        )
                        .build()
                        .toByteArray(),
                    ""
                );
                assertEquals(1, animCount.get(), "PlayerAnimationEvent must fire exactly once per swing");
            } finally {
                org.bukkit.event.HandlerList.unregisterAll(animListener);
            }
        } finally {
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    /**
     * Clicks copy Pumpkin's 2x2 grid and cursor into the Paper inventory menu. Pumpkin returns
     * its own stacks, so a world change (Player.remove with CHANGED_DIMENSION) must not put the
     * copies into the inventory as well (it doubled them).
     */
    @Test
    void aWorldChangeDoesNotReturnTheCopiedGridAndCursor() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        net.minecraft.server.level.ServerPlayer sp =
            VirtualChannelManager.getInstance().getOrCreateServerPlayer(uuid, "GhostGrid", 7781);
        assertNotNull(sp);
        try {
            sp.inventoryMenu.craftSlots.setItem(0, new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.DIRT, 7));
            sp.inventoryMenu.setCarried(new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.OAK_LOG, 5));
            VirtualChannelManager.removePlayerFromLevel(
                (net.minecraft.server.level.ServerLevel) sp.level(), sp,
                net.minecraft.world.entity.Entity.RemovalReason.CHANGED_DIMENSION
            );
            assertEquals(0, sp.getInventory().countItem(net.minecraft.world.item.Items.DIRT), "grid copy returned");
            assertEquals(0, sp.getInventory().countItem(net.minecraft.world.item.Items.OAK_LOG), "cursor copy returned");
            assertTrue(sp.inventoryMenu.getCarried().isEmpty());
        } finally {
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    private static org.bukkit.event.inventory.InventoryClickEvent pumpkinClick(
        java.util.UUID uuid, int windowId, int rawSlot, String item, int count
    ) {
        org.bukkit.event.Event created = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
            patchbukkit.events.Event.newBuilder()
                .setInventoryClick(
                    patchbukkit.events.InventoryClickEvent.newBuilder()
                        .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()))
                        .setClickType("Left")
                        .setSlot(rawSlot)
                        .setRawSlot(rawSlot)
                        .setHotbarButton(-1)
                        .setWindowId(windowId)
                        .setClickedItemName(item)
                        .setClickedItemCount(count)
                )
                .build()
        );
        assertInstanceOf(org.bukkit.event.inventory.InventoryClickEvent.class, created);
        return (org.bukkit.event.inventory.InventoryClickEvent) created;
    }

    /**
     * Without a Paper mirror of the Pumpkin screen (here: no FFI) the click event is built from
     * what Pumpkin sent. Its setters must reach Pumpkin's screen at once, as Paper's write the
     * live menu, and must not write Paper's copies of the cursor and the 2x2 grid (those were
     * lost changes and could come back as extra items). Player-inventory slots of the 2x2 view
     * stay Paper's real inventory. Paper makes no click event for a drag (QUICK_CRAFT).
     */
    @Test
    @SuppressWarnings("deprecation")
    void fallbackClickSettersReachPumpkinAndNotPaperCopies() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "ClickSetters", false, 7782);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        List<patchbukkit.itemstack.SetOpenScreenRequest> pushed = new java.util.concurrent.CopyOnWriteArrayList<>();
        var previous = NativeMenus.SCREEN_PUSH;
        NativeMenus.SCREEN_PUSH = pushed::add;
        try {
            assertEquals(org.bukkit.event.inventory.InventoryType.CRAFTING, player.getOpenInventory().getType());
            player.getInventory().clear();

            // A slot of a Pumpkin chest (window 5).
            org.bukkit.event.inventory.InventoryClickEvent chest = pumpkinClick(uuid, 5, 3, "minecraft:apple", 5);
            assertEquals(Material.APPLE, chest.getCurrentItem().getType());
            chest.setCurrentItem(new ItemStack(Material.DIAMOND, 7));
            assertEquals(1, pushed.size(), "setCurrentItem must reach Pumpkin");
            patchbukkit.itemstack.SetOpenScreenRequest slotSet = pushed.get(0);
            assertEquals(uuid.toString(), slotSet.getUuid().getValue());
            assertEquals(5, slotSet.getWindowId());
            assertTrue(slotSet.hasSlot());
            assertEquals(3, slotSet.getSlot());
            assertEquals("minecraft:diamond", slotSet.getItem().getType());
            assertEquals(7, slotSet.getItem().getAmount());
            assertEquals(Material.DIAMOND, chest.getCurrentItem().getType());
            assertEquals(7, chest.getCurrentItem().getAmount());

            chest.setCursor(new ItemStack(Material.STICK, 1));
            assertEquals(2, pushed.size(), "setCursor must reach Pumpkin");
            patchbukkit.itemstack.SetOpenScreenRequest cursorSet = pushed.get(1);
            assertEquals(5, cursorSet.getWindowId());
            assertFalse(cursorSet.hasSlot(), "the cursor has no slot");
            assertEquals("minecraft:stick", cursorSet.getItem().getType());
            assertEquals(Material.STICK, chest.getCursor().getType());
            assertTrue(sp.inventoryMenu.getCarried().isEmpty(), "no cursor copy in Paper");
            assertTrue(sp.containerMenu.getCarried().isEmpty(), "no cursor copy in Paper");

            // The 2x2 grid and its result: Paper only has copies of them.
            pushed.clear();
            org.bukkit.event.inventory.InventoryClickEvent grid = pumpkinClick(uuid, 0, 1, "minecraft:oak_log", 2);
            grid.setCurrentItem(new ItemStack(Material.DIAMOND, 1));
            org.bukkit.event.inventory.InventoryClickEvent result = pumpkinClick(uuid, 0, 0, "minecraft:oak_planks", 4);
            result.setCurrentItem(new ItemStack(Material.GOLD_INGOT, 2));
            assertEquals(2, pushed.size(), "grid and result changes must reach Pumpkin");
            assertEquals(0, pushed.get(0).getWindowId());
            assertEquals(1, pushed.get(0).getSlot());
            assertEquals(0, pushed.get(1).getSlot());
            assertEquals("minecraft:gold_ingot", pushed.get(1).getItem().getType());
            assertEquals(Material.DIAMOND, grid.getCurrentItem().getType());
            assertEquals(Material.GOLD_INGOT, result.getCurrentItem().getType());
            assertTrue(sp.inventoryMenu.craftSlots.isEmpty(), "no grid copy in Paper");
            assertTrue(sp.inventoryMenu.resultSlots.isEmpty(), "no result copy in Paper");

            // A slot of the player's own inventory is Paper's real one, which goes to Pumpkin itself.
            pushed.clear();
            org.bukkit.event.inventory.InventoryClickEvent own = pumpkinClick(uuid, 0, 9, "", 0);
            own.setCurrentItem(new ItemStack(Material.EMERALD, 2));
            assertTrue(pushed.isEmpty());
            assertEquals(Material.EMERALD, player.getInventory().getItem(9).getType());
            assertEquals(Material.EMERALD, own.getCurrentItem().getType());

            // Outside the window there is no slot to write.
            org.bukkit.event.inventory.InventoryClickEvent outside = pumpkinClick(uuid, 0, -999, "", 0);
            outside.setCurrentItem(new ItemStack(Material.GOLD_INGOT, 1));
            assertTrue(pushed.isEmpty());
            assertEquals(Material.GOLD_INGOT, outside.getCurrentItem().getType());

            // A drag (mode 5) has no InventoryClickEvent on Paper.
            assertNull(org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
                patchbukkit.events.Event.newBuilder()
                    .setInventoryClick(
                        patchbukkit.events.InventoryClickEvent.newBuilder()
                            .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()))
                            .setClickType("Left")
                            .setSlot(3)
                            .setRawSlot(3)
                            .setHotbarButton(-1)
                            .setWindowId(5)
                            .setMode(5)
                            .setButton(1)
                    )
                    .build()
            ));

            // With a plugin's own menu open in Paper, the Pumpkin screen is not the target.
            player.openInventory(Bukkit.createInventory(null, 9));
            org.bukkit.event.inventory.InventoryClickEvent inMenu = pumpkinClick(uuid, 5, 3, "minecraft:apple", 5);
            inMenu.setCurrentItem(new ItemStack(Material.DIAMOND, 1));
            assertTrue(pushed.isEmpty());
            assertEquals(Material.DIAMOND, inMenu.getCurrentItem().getType());
        } finally {
            NativeMenus.SCREEN_PUSH = previous;
            player.closeInventory();
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    /**
     * Paper (AbstractContainerMenu, end of QUICK_CRAFT): after an InventoryDragEvent whose cursor
     * a plugin changed, the dragged stacks are its own copies (later changes to getNewItems() do
     * not count) and the cursor is the plugin's. Here the drag is done in Paper and cancelled for
     * Pumpkin, so the chest slots written through the view must reach Pumpkin's chest (they were
     * lost: only CraftInventory.setItem was sent).
     */
    @Test
    void aDragWithAPluginCursorPutsTheDraggedStacksIntoPumpkinsChest() throws Exception {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "DragCursor", false, 7783);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        java.lang.reflect.Field activeField = LiveStacks.class.getDeclaredField("active");
        activeField.setAccessible(true);
        boolean wasActive = activeField.getBoolean(null);
        List<patchbukkit.itemstack.SetBlockInventorySlotRequest> pushed = new java.util.concurrent.CopyOnWriteArrayList<>();
        var previous = InventoryBridge.BLOCK_PUSH;
        InventoryBridge.BLOCK_PUSH = request -> {
            pushed.add(request);
            return null;
        };
        try {
            net.minecraft.core.BlockPos pos = new net.minecraft.core.BlockPos(4, 100, 4);
            net.minecraft.world.level.block.entity.ChestBlockEntity chest = new net.minecraft.world.level.block.entity.ChestBlockEntity(
                pos, net.minecraft.world.level.block.Blocks.CHEST.defaultBlockState());
            chest.setLevel(sp.level());
            LiveStacks.track(chest);
            net.minecraft.world.inventory.ChestMenu menu = net.minecraft.world.inventory.ChestMenu.threeRows(7, sp.getInventory(), chest);
            org.bukkit.inventory.InventoryView view = menu.getBukkitView();
            java.util.Map<Integer, ItemStack> slots = new java.util.HashMap<>();
            slots.put(20, new ItemStack(Material.DIAMOND, 2));
            slots.put(21, new ItemStack(Material.DIAMOND, 2));
            org.bukkit.event.inventory.InventoryDragEvent drag = new org.bukkit.event.inventory.InventoryDragEvent(
                view, null, new ItemStack(Material.DIAMOND, 4), false, slots);
            NativeMenus.mirrorDragForTest(sp, menu, drag);

            // The plugin.
            drag.setCursor(new ItemStack(Material.EMERALD, 2));
            drag.getNewItems().get(20).setAmount(1);

            NativeMenus.finishDrag(drag);

            assertTrue(drag.isCancelled(), "Pumpkin must not place the drag a second time");
            for (int slot : new int[] {20, 21}) {
                assertEquals(net.minecraft.world.item.Items.DIAMOND, chest.getItem(slot).getItem());
                assertEquals(2, chest.getItem(slot).getCount(), "Paper places its own copy, slot " + slot);
            }
            assertEquals(net.minecraft.world.item.Items.EMERALD, sp.inventoryMenu.getCarried().getItem());
            assertEquals(2, sp.inventoryMenu.getCarried().getCount());
            assertEquals(2, pushed.size(), "both chest slots must reach Pumpkin");
            java.util.Set<Integer> pushedSlots = new java.util.HashSet<>();
            for (patchbukkit.itemstack.SetBlockInventorySlotRequest request : pushed) {
                pushedSlots.add(request.getSlot());
                assertEquals(4, request.getPosition().getX());
                assertEquals(100, request.getPosition().getY());
                assertEquals(4, request.getPosition().getZ());
                assertEquals("minecraft:diamond", request.getItem().getType());
                assertEquals(2, request.getItem().getAmount());
            }
            assertEquals(java.util.Set.of(20, 21), pushedSlots);

            // The remembered drag is used once.
            pushed.clear();
            chest.setItem(20, net.minecraft.world.item.ItemStack.EMPTY);
            NativeMenus.finishDrag(drag);
            assertTrue(pushed.isEmpty());
            assertTrue(chest.getItem(20).isEmpty());
        } finally {
            InventoryBridge.BLOCK_PUSH = previous;
            NativeMenus.forgetCopiedStacks(sp);
            activeField.setBoolean(null, wasActive);
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    private static boolean activateLiveStacks() throws Exception {
        java.lang.reflect.Field activeField = LiveStacks.class.getDeclaredField("active");
        activeField.setAccessible(true);
        boolean wasActive = activeField.getBoolean(null);
        activeField.setBoolean(null, true);
        return wasActive;
    }

    private static void restoreLiveStacks(boolean wasActive) throws Exception {
        java.lang.reflect.Field activeField = LiveStacks.class.getDeclaredField("active");
        activeField.setAccessible(true);
        activeField.setBoolean(null, wasActive);
    }

    private static net.minecraft.world.level.block.entity.ChestBlockEntity chestAt(
        net.minecraft.server.level.ServerPlayer sp, int x, int y, int z
    ) {
        net.minecraft.world.level.block.entity.ChestBlockEntity chest = new net.minecraft.world.level.block.entity.ChestBlockEntity(
            new net.minecraft.core.BlockPos(x, y, z), net.minecraft.world.level.block.Blocks.CHEST.defaultBlockState());
        chest.setLevel(sp.level());
        return chest;
    }

    private static patchbukkit.itemstack.SetBlockInventorySlotRequest onlyPush(
        List<patchbukkit.itemstack.SetBlockInventorySlotRequest> pushed, int x, int slot
    ) {
        List<patchbukkit.itemstack.SetBlockInventorySlotRequest> found = pushed.stream()
            .filter(request -> request.getPosition().getX() == x && request.getSlot() == slot)
            .toList();
        assertEquals(1, found.size(), "one push of slot " + slot + " at x=" + x + ": " + pushed);
        return found.get(0);
    }

    /**
     * Paper: InventoryView.setItem (and InventoryClickEvent.setCurrentItem, which uses it) writes
     * the slot, which for a chest is the block entity. Here that is Paper's copy of Pumpkin's
     * chest; the write must reach Pumpkin (it never did: Slot.set is seen by no advice, and the
     * next read put Pumpkin's old item back), at once, and from the flush for writes that came
     * another way. Double chests write the half that holds the slot.
     */
    @Test
    void viewWritesToChestSlotsReachPumpkin() throws Exception {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "ViewWrite", false, 7784);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        boolean wasActive = activateLiveStacks();
        List<patchbukkit.itemstack.SetBlockInventorySlotRequest> pushed = new java.util.concurrent.CopyOnWriteArrayList<>();
        var previous = InventoryBridge.BLOCK_PUSH;
        InventoryBridge.BLOCK_PUSH = request -> {
            pushed.add(request);
            return null;
        };
        try {
            net.minecraft.world.level.block.entity.ChestBlockEntity chest = chestAt(sp, 4, 100, 4);
            chest.setItem(4, new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.APPLE, 5));
            LiveStacks.track(chest);
            net.minecraft.world.inventory.ChestMenu menu = net.minecraft.world.inventory.ChestMenu.threeRows(7, sp.getInventory(), chest);
            NativeMenus.mirrorForTest(sp, menu, patchbukkit.itemstack.OpenScreen.newBuilder().setWindowId(7).build());
            org.bukkit.inventory.InventoryView view = menu.getBukkitView();

            view.setItem(3, new ItemStack(Material.DIAMOND, 7));
            assertEquals(1, pushed.size(), "view.setItem must reach Pumpkin at once");
            org.bukkit.event.inventory.InventoryClickEvent click = new org.bukkit.event.inventory.InventoryClickEvent(
                view, org.bukkit.event.inventory.InventoryType.SlotType.CONTAINER, 4,
                org.bukkit.event.inventory.ClickType.LEFT, org.bukkit.event.inventory.InventoryAction.PICKUP_ALL);
            click.setCurrentItem(null);
            NativeMenus.flush();
            assertEquals(2, pushed.size(), "the writes are sent once: " + pushed);
            patchbukkit.itemstack.SetBlockInventorySlotRequest diamonds = onlyPush(pushed, 4, 3);
            assertEquals("minecraft:diamond", diamonds.getItem().getType());
            assertEquals(7, diamonds.getItem().getAmount());
            assertEquals(100, diamonds.getPosition().getY());
            assertEquals(4, diamonds.getPosition().getZ());
            assertTrue(InventoryBridge.protoToNms(onlyPush(pushed, 4, 4).getItem()).isEmpty(), "setCurrentItem(null) empties the slot");
            assertTrue(chest.getItem(4).isEmpty());

            pushed.clear();
            NativeMenus.tick();
            assertTrue(pushed.isEmpty(), "nothing is sent twice");

            // A write through the slot itself, which no advice sees, goes with the next flush.
            menu.getSlot(5).set(new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.EMERALD, 2));
            NativeMenus.tick();
            assertEquals("minecraft:emerald", onlyPush(pushed, 4, 5).getItem().getType());
            assertEquals(1, pushed.size());

            // A double chest: raw 40 is slot 13 of the second half.
            pushed.clear();
            net.minecraft.world.level.block.entity.ChestBlockEntity left = chestAt(sp, 6, 100, 4);
            net.minecraft.world.level.block.entity.ChestBlockEntity right = chestAt(sp, 7, 100, 4);
            LiveStacks.track(left);
            LiveStacks.track(right);
            net.minecraft.world.inventory.ChestMenu big = net.minecraft.world.inventory.ChestMenu.sixRows(
                8, sp.getInventory(), new net.minecraft.world.CompoundContainer(left, right));
            NativeMenus.mirrorForTest(sp, big, patchbukkit.itemstack.OpenScreen.newBuilder().setWindowId(8).build());
            big.getBukkitView().setItem(40, new ItemStack(Material.GOLD_INGOT, 1));
            NativeMenus.flush();
            assertEquals(1, pushed.size(), "one push: " + pushed);
            assertEquals("minecraft:gold_ingot", onlyPush(pushed, 7, 13).getItem().getType());
            assertEquals(net.minecraft.world.item.Items.GOLD_INGOT, right.getItem(13).getItem());
        } finally {
            InventoryBridge.BLOCK_PUSH = previous;
            NativeMenus.forgetCopiedStacks(sp);
            restoreLiveStacks(wasActive);
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    /**
     * A read of a chest that a plugin wrote through the view must return the plugin's item, as on
     * Paper. Any block write anywhere makes the next read look at Pumpkin again; that read must
     * not put Pumpkin's old item back over a write that was not sent yet.
     */
    @Test
    void aReadDoesNotRevertAViewWriteToAChest() throws Exception {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "ReadRevert", false, 7785);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        boolean wasActive = activateLiveStacks();
        // Pumpkin's chests.
        java.util.Map<net.minecraft.core.BlockPos, net.minecraft.world.level.block.entity.ChestBlockEntity> pumpkin =
            new java.util.concurrent.ConcurrentHashMap<>();
        List<patchbukkit.itemstack.SetBlockInventorySlotRequest> pushed = new java.util.concurrent.CopyOnWriteArrayList<>();
        var previousPush = InventoryBridge.BLOCK_PUSH;
        var previousRead = LiveStacks.BLOCK_READ;
        InventoryBridge.BLOCK_PUSH = request -> {
            pushed.add(request);
            var at = request.getPosition();
            var target = pumpkin.get(new net.minecraft.core.BlockPos(at.getX(), at.getY(), at.getZ()));
            if (target != null) {
                target.setItem(request.getSlot(), InventoryBridge.protoToNms(request.getItem()));
            }
            return null;
        };
        LiveStacks.BLOCK_READ = (level, pos) -> {
            var source = pumpkin.get(pos);
            if (source == null) return null;
            net.minecraft.world.level.block.entity.ChestBlockEntity copy = chestAt(sp, pos.getX(), pos.getY(), pos.getZ());
            for (int i = 0; i < source.getContainerSize(); i++) {
                copy.setItem(i, source.getItem(i).copy());
            }
            return copy;
        };
        try {
            net.minecraft.world.level.block.entity.ChestBlockEntity pumpkinChest = chestAt(sp, 4, 100, 4);
            pumpkinChest.setItem(3, new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.APPLE, 5));
            pumpkin.put(pumpkinChest.getBlockPos(), pumpkinChest);
            pumpkin.put(new net.minecraft.core.BlockPos(6, 100, 4), chestAt(sp, 6, 100, 4));

            // The mirror's chest, filled from Pumpkin's screen as NativeMenus.show does.
            net.minecraft.world.level.block.entity.ChestBlockEntity chest = chestAt(sp, 4, 100, 4);
            List<patchbukkit.itemstack.ItemStack> screen = new java.util.ArrayList<>();
            for (int i = 0; i < 27; i++) {
                screen.add(InventoryBridge.nmsToProto(pumpkinChest.getItem(i)));
            }
            LiveStacks.receive(chest, 27, screen);
            net.minecraft.world.inventory.ChestMenu menu = net.minecraft.world.inventory.ChestMenu.threeRows(7, sp.getInventory(), chest);
            NativeMenus.mirrorForTest(sp, menu, patchbukkit.itemstack.OpenScreen.newBuilder().setWindowId(7).build());
            net.minecraft.world.level.block.entity.ChestBlockEntity other = chestAt(sp, 6, 100, 4);
            LiveStacks.track(other);

            menu.getBukkitView().setItem(3, new ItemStack(Material.DIAMOND, 7));
            new org.bukkit.craftbukkit.inventory.CraftInventory(other).setItem(0, new ItemStack(Material.STONE, 1));
            ItemStack read = new org.bukkit.craftbukkit.inventory.CraftInventory(chest).getItem(3);
            assertNotNull(read);
            assertEquals(Material.DIAMOND, read.getType(), "the read put Pumpkin's item back");
            assertEquals(7, read.getAmount());
            assertEquals(net.minecraft.world.item.Items.DIAMOND, pumpkinChest.getItem(3).getItem());
            assertEquals(1, pushed.stream().filter(r -> r.getPosition().getX() == 4).count(), "slot 3 is sent once: " + pushed);

            // A write that no advice saw is sent before the slots are read again.
            menu.getSlot(5).set(new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.EMERALD, 2));
            new org.bukkit.craftbukkit.inventory.CraftInventory(other).setItem(1, new ItemStack(Material.STONE, 1));
            ItemStack emeralds = new org.bukkit.craftbukkit.inventory.CraftInventory(chest).getItem(5);
            assertNotNull(emeralds);
            assertEquals(Material.EMERALD, emeralds.getType(), "the read put Pumpkin's empty slot back");
            assertEquals(net.minecraft.world.item.Items.EMERALD, pumpkinChest.getItem(5).getItem());
            assertEquals(Material.DIAMOND, new org.bukkit.craftbukkit.inventory.CraftInventory(chest).getItem(3).getType());
        } finally {
            InventoryBridge.BLOCK_PUSH = previousPush;
            LiveStacks.BLOCK_READ = previousRead;
            NativeMenus.forgetCopiedStacks(sp);
            restoreLiveStacks(wasActive);
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    /**
     * Paper (AbstractContainerMenu, QUICK_CRAFT): during an InventoryDragEvent the cursor is the
     * remaining stack, and after it the cursor is event.getCursor(), so a listener's
     * player.setItemOnCursor is dropped. Pumpkin drags from its own cursor afterwards, so the
     * plugin's stack must not be sent to it (it was, and Pumpkin dragged from that).
     */
    @Test
    void dragListenerSeesRemainingCursorAndCannotSetIt() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "DragRemaining", false, 7786);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        List<patchbukkit.itemstack.SetOpenScreenRequest> pushed = new java.util.concurrent.CopyOnWriteArrayList<>();
        var previousPush = NativeMenus.SCREEN_PUSH;
        var previousRead = NativeMenus.SCREEN_READ;
        patchbukkit.itemstack.OpenScreen screen = patchbukkit.itemstack.OpenScreen.newBuilder()
            .setWindowId(7)
            .setCursor(InventoryBridge.nmsToProto(new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.DIAMOND, 7)))
            .build();
        NativeMenus.SCREEN_PUSH = pushed::add;
        NativeMenus.SCREEN_READ = id -> id.equals(uuid) ? screen : null;
        try {
            net.minecraft.world.inventory.ChestMenu menu = net.minecraft.world.inventory.ChestMenu.threeRows(
                7, sp.getInventory(), chestAt(sp, 4, 100, 4));
            NativeMenus.mirrorForTest(sp, menu, screen);
            org.bukkit.inventory.InventoryView view = menu.getBukkitView();
            assertEquals(7, player.getItemOnCursor().getAmount(), "Pumpkin's cursor before the drag");

            for (boolean listenerThrows : new boolean[] {false, true}) {
                java.util.Map<Integer, ItemStack> slots = new java.util.HashMap<>();
                slots.put(20, new ItemStack(Material.DIAMOND, 3));
                slots.put(21, new ItemStack(Material.DIAMOND, 3));
                org.bukkit.event.inventory.InventoryDragEvent drag = new org.bukkit.event.inventory.InventoryDragEvent(
                    view, new ItemStack(Material.DIAMOND, 1), new ItemStack(Material.DIAMOND, 7), false, slots);
                NativeMenus.beginDragForTest(sp, drag);

                // The listener.
                assertEquals(Material.DIAMOND, player.getItemOnCursor().getType());
                assertEquals(1, player.getItemOnCursor().getAmount(), "the remaining stack, as on Paper");
                assertEquals(1, view.getCursor().getAmount());
                player.setItemOnCursor(new ItemStack(Material.EMERALD, 64));
                NativeMenus.tick();
                assertTrue(pushed.stream().noneMatch(r -> !r.hasSlot()), "no cursor is sent during the drag: " + pushed);

                if (listenerThrows) {
                    NativeMenus.endEvent(drag);
                } else {
                    NativeMenus.finishDrag(drag);
                }
                assertEquals(net.minecraft.world.item.Items.DIAMOND, sp.inventoryMenu.getCarried().getItem());
                assertEquals(7, sp.inventoryMenu.getCarried().getCount(), "Pumpkin drags from its own cursor");
                NativeMenus.tick();
                assertTrue(pushed.stream().noneMatch(r -> !r.hasSlot()), "the listener's cursor must not reach Pumpkin: " + pushed);
                assertFalse(drag.isCancelled(), "Pumpkin does the drag");
                assertEquals(7, player.getItemOnCursor().getAmount());
            }
        } finally {
            NativeMenus.SCREEN_PUSH = previousPush;
            NativeMenus.SCREEN_READ = previousRead;
            NativeMenus.forgetCopiedStacks(sp);
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    /**
     * Paper (CraftEventFactory.callInventoryOpenEvent): the new menu becomes the open one only
     * after InventoryOpenEvent, so inside it getOpenInventory() is the player's own CRAFTING view
     * and only event.getView() is the new window. A close inside the event closes that view too.
     */
    @Test
    void getOpenInventoryDuringOpenEventIsOwnView() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "OpenView", false, 7787);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        org.bukkit.plugin.Plugin plugin = createMockPlugin("OpenViewPlugin");
        var previousPush = NativeMenus.SCREEN_PUSH;
        var previousRead = NativeMenus.SCREEN_READ;
        patchbukkit.itemstack.OpenScreen screen = patchbukkit.itemstack.OpenScreen.newBuilder().setWindowId(9).build();
        NativeMenus.SCREEN_PUSH = request -> {};
        NativeMenus.SCREEN_READ = id -> id.equals(uuid) ? screen : null;
        List<String> seen = new java.util.concurrent.CopyOnWriteArrayList<>();
        byte[] close = patchbukkit.events.Event.newBuilder()
            .setInventoryClose(patchbukkit.events.InventoryCloseEvent.newBuilder()
                .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()))
                .setReason("PLUGIN"))
            .build()
            .toByteArray();
        org.bukkit.event.Listener listener = new org.bukkit.event.Listener() {
            @org.bukkit.event.EventHandler
            public void onOpen(org.bukkit.event.inventory.InventoryOpenEvent e) {
                if (!e.getPlayer().getUniqueId().equals(uuid)) return;
                seen.add("open view=" + e.getView().getType());
                seen.add("open getOpenInventory=" + player.getOpenInventory().getType());
                org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(close, "");
                seen.add("after close=" + player.getOpenInventory().getType());
            }

            @org.bukkit.event.EventHandler
            public void onClose(org.bukkit.event.inventory.InventoryCloseEvent e) {
                if (!e.getPlayer().getUniqueId().equals(uuid)) return;
                seen.add("close view=" + e.getView().getType());
            }
        };
        Bukkit.getPluginManager().registerEvents(listener, plugin);
        try {
            net.minecraft.world.inventory.ChestMenu menu = net.minecraft.world.inventory.ChestMenu.threeRows(
                9, sp.getInventory(), chestAt(sp, 4, 100, 4));
            NativeMenus.mirrorForTest(sp, menu, screen);
            org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(
                patchbukkit.events.Event.newBuilder()
                    .setInventoryOpen(patchbukkit.events.InventoryOpenEvent.newBuilder()
                        .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString())))
                    .build()
                    .toByteArray(),
                ""
            );
            assertEquals(List.of(
                "open view=CHEST",
                "open getOpenInventory=CRAFTING",
                "close view=CRAFTING",
                "after close=CRAFTING"
            ), seen);
            assertEquals(org.bukkit.event.inventory.InventoryType.CHEST, player.getOpenInventory().getType(),
                "after the event the window is the open one");
        } finally {
            org.bukkit.event.HandlerList.unregisterAll(listener);
            NativeMenus.SCREEN_PUSH = previousPush;
            NativeMenus.SCREEN_READ = previousRead;
            NativeMenus.forgetCopiedStacks(sp);
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    /**
     * InventoryView.setTitle on the view of a Pumpkin window: Paper would send OpenScreen with the
     * id of the player's inventory menu (its containerMenu outside clicks) and that menu's items,
     * which the client shows as a chest of player items over Pumpkin's window. No packet is sent;
     * Paper's checks and the stored title stay.
     */
    @Test
    void setTitleOnMirrorViewSendsNoPacket() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "TitleView", false, 7788);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        org.patchbukkit.network.PatchBukkitVirtualChannel channel =
            (org.patchbukkit.network.PatchBukkitVirtualChannel) sp.connection.connection.channel;
        List<Object> sent = new java.util.concurrent.CopyOnWriteArrayList<>();
        channel.pipeline().addLast("pb_test_capture", new io.netty.channel.ChannelOutboundHandlerAdapter() {
            @Override
            public void write(io.netty.channel.ChannelHandlerContext ctx, Object msg, io.netty.channel.ChannelPromise promise) {
                sent.add(msg);
                ctx.write(msg, promise);
            }
        });
        try {
            sp.connection.send(new ClientboundSystemChatPacket(net.minecraft.network.chat.Component.literal("probe"), false));
            assertTrue(sent.stream().anyMatch(ClientboundSystemChatPacket.class::isInstance), "the capture sees packets");

            net.minecraft.world.inventory.ChestMenu menu = net.minecraft.world.inventory.ChestMenu.threeRows(
                7, sp.getInventory(), chestAt(sp, 4, 100, 4));
            NativeMenus.mirrorForTest(sp, menu, patchbukkit.itemstack.OpenScreen.newBuilder().setWindowId(7).build());
            org.bukkit.inventory.InventoryView view = menu.getBukkitView();
            sent.clear();
            view.setTitle("Renamed");
            assertTrue(sent.stream().noneMatch(net.minecraft.network.protocol.game.ClientboundOpenScreenPacket.class::isInstance),
                "no OpenScreen for the inventory menu: " + sent);
            assertTrue(sent.isEmpty(), "nothing is sent: " + sent);
            assertEquals("Renamed", view.getTitle());
            assertThrows(IllegalArgumentException.class, () -> view.setTitle(null), "Paper's check stays");
        } finally {
            channel.pipeline().remove("pb_test_capture");
            NativeMenus.forgetCopiedStacks(sp);
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    /** What a command changes in an open Pumpkin screen reaches Pumpkin when the command ends, as after an event. */
    @Test
    void aCommandsCursorChangeReachesPumpkinWhenItEnds() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "CmdFlush", true, 7789);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        List<patchbukkit.itemstack.SetOpenScreenRequest> pushed = new java.util.concurrent.CopyOnWriteArrayList<>();
        var previousPush = NativeMenus.SCREEN_PUSH;
        var previousRead = NativeMenus.SCREEN_READ;
        patchbukkit.itemstack.OpenScreen screen = patchbukkit.itemstack.OpenScreen.newBuilder().setWindowId(11).build();
        NativeMenus.SCREEN_PUSH = pushed::add;
        NativeMenus.SCREEN_READ = id -> id.equals(uuid) ? screen : null;
        org.bukkit.command.Command command = new org.bukkit.command.Command("pbcursorcmd") {
            @Override
            public boolean execute(org.bukkit.command.CommandSender sender, String label, String[] args) {
                Bukkit.getPlayer(uuid).setItemOnCursor(new ItemStack(Material.EMERALD, 3));
                return true;
            }
        };
        server.server.getCommandMap().getKnownCommands().put("pbcursorcmd", command);
        try {
            net.minecraft.world.inventory.ChestMenu menu = net.minecraft.world.inventory.ChestMenu.threeRows(
                11, sp.getInventory(), chestAt(sp, 4, 100, 4));
            NativeMenus.mirrorForTest(sp, menu, screen);
            assertTrue(CommandBridge.dispatchRaw(uuid.toString(), "CmdFlush", true, "pbcursorcmd"));
            List<patchbukkit.itemstack.SetOpenScreenRequest> cursors = pushed.stream().filter(r -> !r.hasSlot()).toList();
            assertEquals(1, cursors.size(), "the cursor reaches Pumpkin: " + pushed);
            assertEquals(11, cursors.get(0).getWindowId());
            assertEquals("minecraft:emerald", cursors.get(0).getItem().getType());
            assertEquals(3, cursors.get(0).getItem().getAmount());
        } finally {
            server.server.getCommandMap().getKnownCommands().remove("pbcursorcmd");
            NativeMenus.SCREEN_PUSH = previousPush;
            NativeMenus.SCREEN_READ = previousRead;
            NativeMenus.forgetCopiedStacks(sp);
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    /** Pumpkin's close for the tests: closes what is asked, and fires Pumpkin's event from inside as Pumpkin does. */
    private static java.util.function.Function<patchbukkit.itemstack.CloseContainerRequest, patchbukkit.itemstack.CloseContainerResponse>
        pumpkinClose(List<patchbukkit.itemstack.CloseContainerRequest> requests, java.util.UUID firesEventFor) {
        return request -> {
            requests.add(request);
            boolean own = request.getOwnInventory();
            if (own && firesEventFor != null && request.getUuid().getValue().equals(firesEventFor.toString())) {
                // Pumpkin's close of the own inventory always fires the event with PLUGIN.
                org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(
                    patchbukkit.events.Event.newBuilder()
                        .setInventoryClose(patchbukkit.events.InventoryCloseEvent.newBuilder()
                            .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(firesEventFor.toString()))
                            .setReason("PLUGIN"))
                        .build()
                        .toByteArray(),
                    ""
                );
            }
            return patchbukkit.itemstack.CloseContainerResponse.newBuilder()
                .setClosed(own)
                .setOwnInventoryClosed(own)
                .build();
        };
    }

    /**
     * Paper: player.closeInventory() with only the own inventory open fires the close event of the
     * CRAFTING view, sends the close packet and returns the 2x2 grid and the cursor. Here those are
     * Pumpkin's: it must close its window 0, and Paper's copies of the grid and cursor must never
     * go into the inventory as well (they did: duplicates). The event keeps the requested reason.
     */
    @Test
    void closingOwnInventoryReturnsNoPaperCopies() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "OwnClose", false, 7790);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        org.bukkit.plugin.Plugin plugin = createMockPlugin("OwnClosePlugin");
        List<patchbukkit.itemstack.CloseContainerRequest> requests = new java.util.concurrent.CopyOnWriteArrayList<>();
        List<String> events = new java.util.concurrent.CopyOnWriteArrayList<>();
        org.bukkit.event.Listener listener = new org.bukkit.event.Listener() {
            @org.bukkit.event.EventHandler
            public void onClose(org.bukkit.event.inventory.InventoryCloseEvent e) {
                if (e.getPlayer().getUniqueId().equals(uuid)) events.add(e.getReason() + " " + e.getView().getType());
            }
        };
        Bukkit.getPluginManager().registerEvents(listener, plugin);
        var previousClose = MenuBridge.CLOSE;
        MenuBridge.CLOSE = pumpkinClose(requests, uuid);
        try {
            for (org.bukkit.event.inventory.InventoryCloseEvent.Reason reason : new org.bukkit.event.inventory.InventoryCloseEvent.Reason[] {
                org.bukkit.event.inventory.InventoryCloseEvent.Reason.PLUGIN,
                org.bukkit.event.inventory.InventoryCloseEvent.Reason.TELEPORT
            }) {
                requests.clear();
                events.clear();
                // Paper's copies of what Pumpkin has in the grid and on the cursor.
                InventoryBridge.hold(true);
                try {
                    sp.inventoryMenu.craftSlots.setItem(0, new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.DIRT, 7));
                    sp.inventoryMenu.setCarried(new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.OAK_LOG, 5));
                } finally {
                    InventoryBridge.hold(false);
                }

                if (reason == org.bukkit.event.inventory.InventoryCloseEvent.Reason.PLUGIN) {
                    player.closeInventory();
                } else {
                    player.getOpenInventory().close();
                    requests.clear();
                    events.clear();
                    InventoryBridge.hold(true);
                    try {
                        sp.inventoryMenu.craftSlots.setItem(0, new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.DIRT, 7));
                        sp.inventoryMenu.setCarried(new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.OAK_LOG, 5));
                    } finally {
                        InventoryBridge.hold(false);
                    }
                    player.closeInventory(reason);
                }

                assertEquals(1, requests.size(), "one close in Pumpkin: " + requests);
                assertTrue(requests.get(0).getOwnInventory(), "the own inventory is closed in Pumpkin");
                assertEquals(reason.name(), requests.get(0).getReason());
                assertEquals(List.of(reason + " CRAFTING"), events, "Pumpkin's event, with the requested reason");
                assertEquals(0, sp.getInventory().countItem(net.minecraft.world.item.Items.DIRT), "Paper's grid copy must not be returned");
                assertEquals(0, sp.getInventory().countItem(net.minecraft.world.item.Items.OAK_LOG), "Paper's cursor copy must not be returned");
                assertTrue(sp.inventoryMenu.craftSlots.isEmpty());
                assertTrue(sp.inventoryMenu.getCarried().isEmpty());
                assertSame(sp.inventoryMenu, sp.containerMenu);
            }
            assertEquals(org.bukkit.event.inventory.InventoryCloseEvent.Reason.UNKNOWN,
                MenuBridge.closeReason(player, org.bukkit.event.inventory.InventoryCloseEvent.Reason.UNKNOWN));
            assertEquals(org.bukkit.event.inventory.InventoryCloseEvent.Reason.PLUGIN,
                MenuBridge.closeReason(player, org.bukkit.event.inventory.InventoryCloseEvent.Reason.PLUGIN),
                "the reason is only taken while the close runs");
        } finally {
            MenuBridge.CLOSE = previousClose;
            org.bukkit.event.HandlerList.unregisterAll(listener);
            NativeMenus.forgetCopiedStacks(sp);
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    /** Paper's openMenu closes only a container menu: a plugin's menu must not close the own inventory in Pumpkin. */
    @Test
    void openingAPluginMenuDoesNotCloseOwnInventory() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "OwnKeep", false, 7791);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        List<patchbukkit.itemstack.CloseContainerRequest> requests = new java.util.concurrent.CopyOnWriteArrayList<>();
        var previousClose = MenuBridge.CLOSE;
        MenuBridge.CLOSE = pumpkinClose(requests, null);
        try {
            InventoryBridge.hold(true);
            try {
                sp.inventoryMenu.craftSlots.setItem(0, new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.DIRT, 7));
            } finally {
                InventoryBridge.hold(false);
            }
            player.openInventory(Bukkit.createInventory(null, 9));
            assertNotSame(sp.inventoryMenu, sp.containerMenu, "the plugin's menu is open");
            assertTrue(requests.stream().noneMatch(patchbukkit.itemstack.CloseContainerRequest::getOwnInventory),
                "opening a plugin's menu closes no own inventory: " + requests);
            assertEquals(7, sp.inventoryMenu.craftSlots.getItem(0).getCount());
            requests.clear();
            player.closeInventory();
            assertSame(sp.inventoryMenu, sp.containerMenu);
            assertTrue(requests.isEmpty(), "Paper closes its own menu: " + requests);
        } finally {
            MenuBridge.CLOSE = previousClose;
            if (sp.containerMenu != sp.inventoryMenu) sp.closeContainer();
            NativeMenus.forgetCopiedStacks(sp);
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    /**
     * Paper's Player.updateInventory sends containerMenu with all its data. Without a plugin's menu
     * that menu's 2x2 grid and cursor are stale copies, so Pumpkin must send its own screen instead
     * (all of it: slots, grid and cursor) and Paper's packet must not be sent. With a plugin's menu
     * Paper's own body stays.
     */
    @Test
    void updateInventoryResendsPumpkinsScreen() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "UpdateInv", false, 7792);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        org.patchbukkit.network.PatchBukkitVirtualChannel channel =
            (org.patchbukkit.network.PatchBukkitVirtualChannel) sp.connection.connection.channel;
        List<Object> sent = new java.util.concurrent.CopyOnWriteArrayList<>();
        channel.pipeline().addLast("pb_test_capture", new io.netty.channel.ChannelOutboundHandlerAdapter() {
            @Override
            public void write(io.netty.channel.ChannelHandlerContext ctx, Object msg, io.netty.channel.ChannelPromise promise) {
                sent.add(msg);
                ctx.write(msg, promise);
            }
        });
        List<java.util.UUID> resent = new java.util.concurrent.CopyOnWriteArrayList<>();
        var previousResend = PlayerBridge.RESEND_SCREEN;
        PlayerBridge.RESEND_SCREEN = resent::add;
        java.util.function.Predicate<Object> content =
            net.minecraft.network.protocol.game.ClientboundContainerSetContentPacket.class::isInstance;
        try {
            InventoryBridge.hold(true);
            try {
                sp.inventoryMenu.craftSlots.setItem(0, new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.DIRT, 7));
            } finally {
                InventoryBridge.hold(false);
            }
            sp.connection.send(new ClientboundSystemChatPacket(net.minecraft.network.chat.Component.literal("probe"), false));
            assertTrue(sent.stream().anyMatch(ClientboundSystemChatPacket.class::isInstance), "the capture sees packets");
            sent.clear();

            player.updateInventory();
            assertEquals(List.of(uuid), resent, "Pumpkin sends its screen");
            assertTrue(sent.stream().noneMatch(content), "Paper's stale copies are not sent: " + sent);

            resent.clear();
            player.openInventory(Bukkit.createInventory(null, 9));
            sent.clear();
            player.updateInventory();
            assertTrue(resent.isEmpty(), "a plugin's menu is Paper's own");
            assertTrue(sent.stream().anyMatch(content), "Paper sends its menu: " + sent);
        } finally {
            PlayerBridge.RESEND_SCREEN = previousResend;
            channel.pipeline().remove("pb_test_capture");
            if (sp.containerMenu != sp.inventoryMenu) sp.closeContainer();
            NativeMenus.forgetCopiedStacks(sp);
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    /**
     * Paper lists the players who have a chest, double chest, chest minecart, chest boat or horse
     * open in its getViewers(), and close() closes each of them. Those windows are Pumpkin's here,
     * and every lookup of a block makes a new block entity: the viewers come from Pumpkin's screens,
     * read at most once a tick per player (no copy of every screen for every call). A plugin's
     * menu of another copy of the same chest counts as well.
     */
    @Test
    void vanillaContainerViewersComeFromPumpkinScreens() {
        java.util.UUID a = java.util.UUID.randomUUID();
        java.util.UUID b = java.util.UUID.randomUUID();
        java.util.UUID c = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(a.toString(), "ViewerA", false, 7793);
        VirtualChannelManager.registerPlayer(b.toString(), "ViewerB", false, 7794);
        VirtualChannelManager.registerPlayer(c.toString(), "ViewerC", false, 7795);
        org.bukkit.entity.Player playerA = Bukkit.getPlayer(a);
        org.bukkit.entity.Player playerB = Bukkit.getPlayer(b);
        org.bukkit.entity.Player playerC = Bukkit.getPlayer(c);
        assertNotNull(playerA);
        assertNotNull(playerB);
        assertNotNull(playerC);
        net.minecraft.server.level.ServerPlayer spA = ((org.bukkit.craftbukkit.entity.CraftPlayer) playerA).getHandle();
        net.minecraft.server.level.ServerPlayer spC = ((org.bukkit.craftbukkit.entity.CraftPlayer) playerC).getHandle();
        java.util.Map<java.util.UUID, patchbukkit.itemstack.OpenScreen> screens = new java.util.concurrent.ConcurrentHashMap<>();
        java.util.Map<java.util.UUID, Integer> reads = new java.util.concurrent.ConcurrentHashMap<>();
        var previousRead = NativeMenus.SCREEN_READ;
        var previousClose = MenuBridge.CLOSE;
        List<patchbukkit.itemstack.CloseContainerRequest> requests = new java.util.concurrent.CopyOnWriteArrayList<>();
        NativeMenus.SCREEN_READ = id -> {
            reads.merge(id, 1, Integer::sum);
            return screens.getOrDefault(id, patchbukkit.itemstack.OpenScreen.getDefaultInstance());
        };
        MenuBridge.CLOSE = request -> {
            requests.add(request);
            screens.remove(java.util.UUID.fromString(request.getUuid().getValue()));
            return patchbukkit.itemstack.CloseContainerResponse.newBuilder().setClosed(true).build();
        };
        java.util.function.BiFunction<Integer, net.minecraft.core.BlockPos, patchbukkit.itemstack.OpenScreen> at = (window, pos) ->
            patchbukkit.itemstack.OpenScreen.newBuilder()
                .setWindowId(window)
                .setBlockPos(patchbukkit.common.BlockPosition.newBuilder().setX(pos.getX()).setY(pos.getY()).setZ(pos.getZ()))
                .build();
        java.util.function.BiFunction<Integer, Integer, patchbukkit.itemstack.OpenScreen> riding = (window, entity) ->
            patchbukkit.itemstack.OpenScreen.newBuilder().setWindowId(window).setEntityId(entity).build();
        java.util.function.Consumer<java.util.UUID[]> changed = ids -> {
            for (java.util.UUID id : ids) NativeMenus.forgetScreenKey(id);
        };
        try {
            // Where the players are: Paper opens a menu of a block only within reach.
            net.minecraft.core.BlockPos home = spC.blockPosition();
            net.minecraft.world.level.block.entity.ChestBlockEntity chest = chestAt(spA, home.getX(), home.getY(), home.getZ());
            screens.put(a, at.apply(7, chest.getBlockPos()));
            screens.put(b, at.apply(8, chest.getBlockPos()));
            changed.accept(new java.util.UUID[] {a, b, c});
            org.bukkit.inventory.Inventory inventory = new org.bukkit.craftbukkit.inventory.CraftInventory(chest);
            assertEquals(java.util.Set.of(playerA, playerB), java.util.Set.copyOf(inventory.getViewers()));
            assertEquals(2, inventory.getViewers().size());
            // Another lookup of the same chest is another block entity.
            assertEquals(2, new org.bukkit.craftbukkit.inventory.CraftInventory(chestAt(spA, home.getX(), home.getY(), home.getZ())).getViewers().size());
            assertTrue(new org.bukkit.craftbukkit.inventory.CraftInventory(chestAt(spA, home.getX() + 5, home.getY(), home.getZ() + 5)).getViewers().isEmpty());

            // At most one read of each screen a tick, however often plugins ask.
            reads.clear();
            int tick = net.minecraft.server.MinecraftServer.currentTick;
            for (int i = 0; i < 20; i++) inventory.getViewers();
            if (tick == net.minecraft.server.MinecraftServer.currentTick) {
                assertTrue(reads.isEmpty(), "screens read in the same tick again: " + reads);
            }
            assertTrue(reads.values().stream().allMatch(n -> n <= 2), "one read a tick: " + reads);
            screens.put(b, patchbukkit.itemstack.OpenScreen.getDefaultInstance());
            changed.accept(new java.util.UUID[] {b});
            assertEquals(List.of(playerA), inventory.getViewers(), "B closed the chest");

            // A double chest: the window may be of either half.
            net.minecraft.world.level.block.state.BlockState left = net.minecraft.world.level.block.Blocks.CHEST.defaultBlockState()
                .setValue(net.minecraft.world.level.block.ChestBlock.TYPE, net.minecraft.world.level.block.state.properties.ChestType.LEFT);
            net.minecraft.core.BlockPos leftPos = new net.minecraft.core.BlockPos(20, 100, 20);
            net.minecraft.core.BlockPos rightPos = leftPos.relative(net.minecraft.world.level.block.ChestBlock.getConnectedDirection(left));
            net.minecraft.world.level.block.entity.ChestBlockEntity leftChest =
                new net.minecraft.world.level.block.entity.ChestBlockEntity(leftPos, left);
            leftChest.setLevel(spA.level());
            net.minecraft.world.level.block.entity.ChestBlockEntity rightChest = chestAt(spA, rightPos.getX(), rightPos.getY(), rightPos.getZ());
            screens.put(b, at.apply(9, rightPos));
            changed.accept(new java.util.UUID[] {b});
            assertEquals(List.of(playerB), new org.bukkit.craftbukkit.inventory.CraftInventory(leftChest).getViewers(),
                "the other half of the double chest");
            assertEquals(List.of(playerB), new org.bukkit.craftbukkit.inventory.CraftInventory(
                new net.minecraft.world.CompoundContainer(leftChest, rightChest)).getViewers());

            // Entities: a chest minecart, a chest boat and a horse.
            net.minecraft.world.entity.vehicle.minecart.MinecartChest minecart =
                net.minecraft.world.entity.EntityTypes.CHEST_MINECART.create(spA.level(), net.minecraft.world.entity.EntitySpawnReason.COMMAND);
            var boat = net.minecraft.world.entity.EntityTypes.DARK_OAK_CHEST_BOAT.create(spA.level(), net.minecraft.world.entity.EntitySpawnReason.COMMAND);
            var horse = net.minecraft.world.entity.EntityTypes.HORSE.create(spA.level(), net.minecraft.world.entity.EntitySpawnReason.COMMAND);
            assertNotNull(minecart);
            assertNotNull(boat);
            assertNotNull(horse);
            for (net.minecraft.world.entity.Entity entity : List.<net.minecraft.world.entity.Entity>of(minecart, boat, horse)) {
                screens.put(b, riding.apply(10, entity.getId()));
                changed.accept(new java.util.UUID[] {b});
                net.minecraft.world.Container items = entity == horse ? horse.inventory : (net.minecraft.world.Container) entity;
                assertEquals(List.of(playerB), new org.bukkit.craftbukkit.inventory.CraftInventory(items).getViewers(),
                    "the viewers of " + entity.getType());
            }
            screens.remove(b);
            changed.accept(new java.util.UUID[] {b});

            // A plugin opened another copy of the chest for C, in Paper's own menu.
            net.minecraft.world.level.block.entity.ChestBlockEntity copyC = chestAt(spC, home.getX(), home.getY(), home.getZ());
            // As Paper's openMenu leaves it (no event here: other tests' listeners may cancel it).
            net.minecraft.world.inventory.ChestMenu menuC = net.minecraft.world.inventory.ChestMenu.threeRows(
                spC.nextContainerCounter(), spC.getInventory(), copyC);
            menuC.checkReachable = false;
            spC.containerMenu = menuC;
            copyC.onOpen((org.bukkit.craftbukkit.entity.CraftPlayer) playerC);
            assertNotSame(spC.inventoryMenu, spC.containerMenu, "C has Paper's menu open");
            assertEquals(java.util.Set.of(playerA, playerC), java.util.Set.copyOf(inventory.getViewers()));

            // close() closes each viewer and counts them, as Paper.
            requests.clear();
            assertEquals(2, inventory.close());
            assertEquals(1, requests.size(), "A's window is closed in Pumpkin: " + requests);
            assertEquals(a.toString(), requests.get(0).getUuid().getValue());
            assertEquals("PLUGIN", requests.get(0).getReason());
            assertSame(spC.inventoryMenu, spC.containerMenu, "C's menu is closed by Paper");
            assertTrue(inventory.getViewers().isEmpty());
        } finally {
            NativeMenus.SCREEN_READ = previousRead;
            MenuBridge.CLOSE = previousClose;
            if (spC.containerMenu != spC.inventoryMenu) spC.closeContainer();
            for (java.util.UUID id : new java.util.UUID[] {a, b, c}) {
                NativeMenus.forgetScreenKey(id);
                VirtualChannelManager.getInstance().removePlayer(id);
            }
        }
    }

    /** Paper adds the opener to the viewers of a menu's own inventories (a workbench's grid) when it opens. */
    @Test
    void mirrorWorkbenchListsItsOpener() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "Workbench", false, 7796);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        try {
            int crafting = net.minecraft.core.registries.BuiltInRegistries.MENU.getId(net.minecraft.world.inventory.MenuType.CRAFTING);
            net.minecraft.world.inventory.AbstractContainerMenu menu = NativeMenus.createForTest(sp,
                patchbukkit.itemstack.OpenScreen.newBuilder().setWindowId(5).setWindowType(crafting).build());
            assertNotNull(menu);
            assertEquals(org.bukkit.event.inventory.InventoryType.WORKBENCH, menu.getBukkitView().getType());
            assertEquals(List.of(player), menu.getBukkitView().getTopInventory().getViewers());
        } finally {
            NativeMenus.forgetCopiedStacks(sp);
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    private static patchbukkit.itemstack.OpenScreen screenOf(int windowId, net.minecraft.world.item.ItemStack... slots) {
        patchbukkit.itemstack.OpenScreen.Builder screen = patchbukkit.itemstack.OpenScreen.newBuilder().setWindowId(windowId);
        for (net.minecraft.world.item.ItemStack slot : slots) {
            screen.addSlots(InventoryBridge.nmsToProto(slot));
        }
        return screen.build();
    }

    /**
     * Paper fires PrepareResultEvent from LoomMenu.slotsChanged (only with a banner and a dye) and
     * from StonecutterMenu.slotsChanged, starting from the result that is there, and puts
     * event.getResult() into the result slot. Pumpkin gets the plugin's result; its own result
     * stays when the plugin changes nothing.
     */
    @Test
    void loomAndStonecutterFirePrepareResultEventAndPushThePluginsResult() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "LoomCutter", false, 7797);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        org.bukkit.plugin.Plugin plugin = createMockPlugin("LoomCutterPlugin");
        List<patchbukkit.itemstack.SetOpenScreenRequest> pushed = new java.util.concurrent.CopyOnWriteArrayList<>();
        var previousPush = NativeMenus.SCREEN_PUSH;
        var previousRead = NativeMenus.SCREEN_READ;
        patchbukkit.itemstack.OpenScreen[] screen = new patchbukkit.itemstack.OpenScreen[1];
        NativeMenus.SCREEN_PUSH = pushed::add;
        NativeMenus.SCREEN_READ = id -> id.equals(uuid) ? screen[0] : null;
        List<String> seen = new java.util.concurrent.CopyOnWriteArrayList<>();
        ItemStack[] pluginResult = new ItemStack[1];
        org.bukkit.event.Listener listener = new org.bukkit.event.Listener() {
            @org.bukkit.event.EventHandler
            public void onPrepare(com.destroystokyo.paper.event.inventory.PrepareResultEvent e) {
                if (!e.getView().getPlayer().getUniqueId().equals(uuid)) return;
                ItemStack before = e.getResult();
                seen.add(e.getInventory().getType() + " " + (before == null ? "null" : before.getType() + "x" + before.getAmount()));
                if (pluginResult[0] != null) e.setResult(pluginResult[0]);
            }
        };
        Bukkit.getPluginManager().registerEvents(listener, plugin);
        net.minecraft.world.item.ItemStack none = net.minecraft.world.item.ItemStack.EMPTY;
        try {
            // Loom: banner, dye, no pattern item, Pumpkin's result.
            net.minecraft.world.item.ItemStack patterned = new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.BANNER.white());
            screen[0] = screenOf(12,
                new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.BANNER.white()),
                new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.DYE.red()),
                none, patterned);
            NativeMenus.mirrorForTest(sp, new net.minecraft.world.inventory.LoomMenu(12, sp.getInventory()), screen[0]);
            pluginResult[0] = new ItemStack(Material.DIAMOND);
            NativeMenus.prepareResult(player);
            assertEquals(List.of("LOOM WHITE_BANNERx1"), seen, "one event, from Pumpkin's result");
            assertEquals(1, pushed.size(), "only the plugin's result goes to Pumpkin: " + pushed);
            assertEquals(12, pushed.get(0).getWindowId());
            assertEquals(3, pushed.get(0).getSlot());
            assertEquals("minecraft:diamond", pushed.get(0).getItem().getType());

            // A plugin that changes nothing: Pumpkin's result stays and nothing is sent.
            seen.clear();
            pushed.clear();
            pluginResult[0] = null;
            screen[0] = screenOf(12,
                new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.BANNER.white()),
                new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.DYE.red(), 2),
                none, patterned);
            NativeMenus.prepareResult(player);
            assertEquals(List.of("LOOM WHITE_BANNERx1"), seen);
            assertEquals(List.of(), pushed);

            // No dye: Paper's LoomMenu fires no event.
            seen.clear();
            pluginResult[0] = new ItemStack(Material.DIAMOND);
            screen[0] = screenOf(12,
                new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.BANNER.white()), none, none, none);
            NativeMenus.prepareResult(player);
            assertEquals(List.of(), seen, "no event without a dye, as on Paper");
            assertEquals(List.of(), pushed);

            // Stonecutter: every input change.
            NativeMenus.forgetCopiedStacks(sp);
            screen[0] = screenOf(13,
                new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.STONE, 4),
                new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.STONE_BRICKS));
            NativeMenus.mirrorForTest(sp, new net.minecraft.world.inventory.StonecutterMenu(13, sp.getInventory()), screen[0]);
            NativeMenus.prepareResult(player);
            assertEquals(List.of("STONECUTTER STONE_BRICKSx1"), seen);
            assertEquals(1, pushed.size(), "only the plugin's result goes to Pumpkin: " + pushed);
            assertEquals(13, pushed.get(0).getWindowId());
            assertEquals(1, pushed.get(0).getSlot());
            assertEquals("minecraft:diamond", pushed.get(0).getItem().getType());
        } finally {
            org.bukkit.event.HandlerList.unregisterAll(listener);
            NativeMenus.SCREEN_PUSH = previousPush;
            NativeMenus.SCREEN_READ = previousRead;
            NativeMenus.forgetCopiedStacks(sp);
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    /**
     * Paper's AnvilMenu.mayPickup takes a cost > -1, and its cost is -1 whenever there is no result
     * (incompatible items) and 0 when there is nothing to pay. A plugin's setResult plus
     * setRepairCost(0) makes the result free, so that cost goes to Pumpkin (which only then lets
     * cost 0 be taken) even though Pumpkin's cost is 0 already. setResult alone stays denied.
     */
    @Test
    void aPluginsAnvilCostOfZeroReachesPumpkinEvenWhenItsCostIsZero() {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "FreeAnvil", false, 7798);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        net.minecraft.server.level.ServerPlayer sp = ((org.bukkit.craftbukkit.entity.CraftPlayer) player).getHandle();
        org.bukkit.plugin.Plugin plugin = createMockPlugin("FreeAnvilPlugin");
        List<patchbukkit.itemstack.SetOpenScreenRequest> pushed = new java.util.concurrent.CopyOnWriteArrayList<>();
        var previousPush = NativeMenus.SCREEN_PUSH;
        var previousRead = NativeMenus.SCREEN_READ;
        net.minecraft.world.item.ItemStack none = net.minecraft.world.item.ItemStack.EMPTY;
        patchbukkit.itemstack.OpenScreen[] screen = {screenOf(14,
            new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.DIAMOND_SWORD),
            new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.DIRT), none)
            .toBuilder().addProperties(0).build()};
        NativeMenus.SCREEN_PUSH = pushed::add;
        NativeMenus.SCREEN_READ = id -> id.equals(uuid) ? screen[0] : null;
        List<Integer> costs = new java.util.concurrent.CopyOnWriteArrayList<>();
        boolean[] setsCost = new boolean[1];
        org.bukkit.event.Listener listener = new org.bukkit.event.Listener() {
            @org.bukkit.event.EventHandler
            public void onPrepare(org.bukkit.event.inventory.PrepareAnvilEvent e) {
                if (!e.getView().getPlayer().getUniqueId().equals(uuid)) return;
                costs.add(e.getView().getRepairCost());
                e.setResult(new ItemStack(Material.NETHERITE_SWORD));
                if (setsCost[0]) e.getView().setRepairCost(0);
            }
        };
        Bukkit.getPluginManager().registerEvents(listener, plugin);
        try {
            NativeMenus.mirrorForTest(sp, new net.minecraft.world.inventory.AnvilMenu(14, sp.getInventory()), screen[0]);
            java.util.function.Supplier<List<Integer>> costPushes = () -> pushed.stream()
                .filter(patchbukkit.itemstack.SetOpenScreenRequest::hasAnvilCost)
                .map(patchbukkit.itemstack.SetOpenScreenRequest::getAnvilCost)
                .toList();

            // Incompatible items: Paper's cost is -1. setResult + setRepairCost(0).
            setsCost[0] = true;
            NativeMenus.prepareResult(player);
            assertEquals(List.of(-1), costs, "Paper denies incompatible items with -1");
            assertTrue(pushed.stream().anyMatch(r -> r.hasSlot() && r.getSlot() == 2
                && r.getItem().getType().equals("minecraft:netherite_sword")), "the result: " + pushed);
            assertEquals(List.of(0), costPushes.get(), "the plugin's cost 0 is sent although Pumpkin has 0: " + pushed);

            // setResult alone: denied as on Paper (-1), so Pumpkin's own 0 stays and nothing is sent.
            costs.clear();
            pushed.clear();
            setsCost[0] = false;
            screen[0] = screen[0].toBuilder().setSlots(1, InventoryBridge.nmsToProto(
                new net.minecraft.world.item.ItemStack(net.minecraft.world.item.Items.DIRT, 2))).build();
            NativeMenus.prepareResult(player);
            assertEquals(List.of(-1), costs);
            assertEquals(List.of(), costPushes.get(), "no plugin cost: " + pushed);

            // Nothing to pay (the sword alone): Paper's cost is 0, so a plugin's result is free there.
            costs.clear();
            pushed.clear();
            screen[0] = screen[0].toBuilder().setSlots(1, InventoryBridge.nmsToProto(none)).build();
            NativeMenus.prepareResult(player);
            assertEquals(List.of(0), costs);
            assertEquals(List.of(0), costPushes.get(), "Paper's free result: " + pushed);
        } finally {
            org.bukkit.event.HandlerList.unregisterAll(listener);
            NativeMenus.SCREEN_PUSH = previousPush;
            NativeMenus.SCREEN_READ = previousRead;
            NativeMenus.forgetCopiedStacks(sp);
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    @Test
    void schedulerHeartbeatAdvancesServerTickCountAndDrainsProcessQueue() {
        int tickBefore = server.getTickCount();
        java.util.concurrent.atomic.AtomicBoolean queueRan = new java.util.concurrent.atomic.AtomicBoolean(false);
        server.processQueue.add(() -> queueRan.set(true));

        SchedulerBridge.heartbeat();

        assertTrue(server.getTickCount() > tickBefore, "MinecraftServer.tickCount must advance on heartbeat");
        assertTrue(queueRan.get(), "MinecraftServer.processQueue must drain on heartbeat");
    }

    /**
     * Paper: {@code new RaidTriggerEvent(new CraftRaid(raid, level), level.getWorld(), player)}.
     * GriefPrevention-style handlers read getPlayer(), getWorld() and getRaid(); none may be null.
     */
    @Test
    void raidTriggerCarriesThePlayerTheWorldAndTheRaid() {
        org.bukkit.World overworld = Bukkit.getWorld("world");
        assertNotNull(overworld);
        org.bukkit.World target = Bukkit.getWorlds().stream()
            .filter(w -> !w.getUID().equals(overworld.getUID()))
            .findFirst()
            .orElse(overworld);
        java.util.UUID uuid = java.util.UUID.randomUUID();
        java.util.UUID hero = java.util.UUID.randomUUID();
        net.minecraft.server.level.ServerPlayer sp =
            VirtualChannelManager.getInstance().getOrCreateServerPlayer(uuid, "RaidOmen", 7790);
        assertNotNull(sp);
        try {
            org.bukkit.event.Event created = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
                patchbukkit.events.Event.newBuilder()
                    .setRaidTrigger(patchbukkit.events.RaidTriggerEvent.newBuilder()
                        .setWorldUuid(patchbukkit.common.UUID.newBuilder().setValue(target.getUID().toString()))
                        .setPlayerUuid(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()))
                        .setBlockX(10).setBlockY(64).setBlockZ(-20)
                        .setRaid(patchbukkit.events.RaidInfo.newBuilder()
                            .setId(3).setCenterX(10).setCenterY(64).setCenterZ(-20)
                            .setStarted(true).setActiveTicks(120).setBadOmenLevel(2)
                            .setStatus("ONGOING").setSpawnedGroups(1).setTotalWaves(5)
                            .setTotalHealth(48.5f)
                            .addHeroes(patchbukkit.common.UUID.newBuilder().setValue(hero.toString()))))
                    .build());
            assertInstanceOf(org.bukkit.event.raid.RaidTriggerEvent.class, created);
            var trigger = (org.bukkit.event.raid.RaidTriggerEvent) created;
            assertNotNull(trigger.getPlayer(), "RaidTriggerEvent.getPlayer() must be the triggering player");
            assertEquals(uuid, trigger.getPlayer().getUniqueId());
            assertEquals(target.getUID(), trigger.getWorld().getUID());
            org.bukkit.Raid raid = trigger.getRaid();
            assertNotNull(raid);
            assertEquals(3, raid.getId());
            assertEquals(new org.bukkit.Location(target, 10, 64, -20), raid.getLocation());
            assertTrue(raid.isStarted());
            assertEquals(120L, raid.getActiveTicks());
            assertEquals(2, raid.getBadOmenLevel());
            assertEquals(org.bukkit.Raid.RaidStatus.ONGOING, raid.getStatus());
            assertEquals(1, raid.getSpawnedGroups());
            assertEquals(5, raid.getTotalWaves());
            assertEquals(6, raid.getTotalGroups(), "Paper adds the bonus wave above omen level 1");
            assertEquals(48.5f, raid.getTotalHealth());
            assertEquals(java.util.Set.of(hero), raid.getHeroes());
            assertTrue(raid.getRaiders().isEmpty());
            assertNotNull(raid.getBossBar());
            assertNotNull(raid.getPersistentDataContainer());
            assertThrows(IllegalArgumentException.class, () -> raid.setBadOmenLevel(6));
            assertFalse(trigger.isCancelled());
            trigger.setCancelled(true);
            assertTrue(trigger.isCancelled());

            // The other raid events are real Paper events too, with the data Pumpkin has today.
            org.bukkit.event.Event stop = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
                patchbukkit.events.Event.newBuilder()
                    .setRaidStop(patchbukkit.events.RaidStopEvent.newBuilder().setReason("timeout"))
                    .build());
            assertInstanceOf(org.bukkit.event.raid.RaidStopEvent.class, stop);
            assertEquals(org.bukkit.event.raid.RaidStopEvent.Reason.TIMEOUT,
                ((org.bukkit.event.raid.RaidStopEvent) stop).getReason());
            assertNotNull(((org.bukkit.event.raid.RaidStopEvent) stop).getRaid());
            org.bukkit.event.Event finish = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
                patchbukkit.events.Event.newBuilder()
                    .setRaidFinish(patchbukkit.events.RaidFinishEvent.newBuilder().setVictory(true)
                        .addWinners(patchbukkit.common.UUID.newBuilder().setValue(uuid.toString())))
                    .build());
            assertInstanceOf(org.bukkit.event.raid.RaidFinishEvent.class, finish);
            assertEquals(java.util.List.of(uuid), ((org.bukkit.event.raid.RaidFinishEvent) finish).getWinners()
                .stream().map(org.bukkit.entity.Player::getUniqueId).toList());
            org.bukkit.event.Event wave = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
                patchbukkit.events.Event.newBuilder()
                    .setRaidSpawnWave(patchbukkit.events.RaidSpawnWaveEvent.newBuilder()
                        .setWorldUuid(patchbukkit.common.UUID.newBuilder().setValue(target.getUID().toString()))
                        .setWave(2).setBlockX(1).setBlockY(70).setBlockZ(2))
                    .build());
            assertInstanceOf(org.bukkit.event.raid.RaidSpawnWaveEvent.class, wave);
            assertEquals(target.getUID(), ((org.bukkit.event.raid.RaidSpawnWaveEvent) wave).getWorld().getUID());
            assertTrue(((org.bukkit.event.raid.RaidSpawnWaveEvent) wave).getRaiders().isEmpty());
        } finally {
            VirtualChannelManager.getInstance().removePlayer(uuid);
        }
    }

    @Test
    void chunkPopulateUsesItsOwnWorldAndChunkLoadCarriesIsNewChunk() {
        org.bukkit.World overworld = Bukkit.getWorld("world");
        assertNotNull(overworld);
        // Prefer a world other than the default one, so a default-world fallback would show.
        org.bukkit.World target = Bukkit.getWorlds().stream()
            .filter(w -> !w.getUID().equals(overworld.getUID()))
            .findFirst()
            .orElse(overworld);
        patchbukkit.common.UUID targetUuid =
            patchbukkit.common.UUID.newBuilder().setValue(target.getUID().toString()).build();

        org.bukkit.event.Event populate = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
            patchbukkit.events.Event.newBuilder()
                .setChunkPopulate(patchbukkit.events.ChunkPopulateEvent.newBuilder()
                    .setWorldUuid(targetUuid).setChunkX(3).setChunkZ(-2))
                .build());
        assertInstanceOf(org.bukkit.event.world.ChunkPopulateEvent.class, populate);
        org.bukkit.Chunk populated = ((org.bukkit.event.world.ChunkPopulateEvent) populate).getChunk();
        assertEquals(target.getUID(), populated.getWorld().getUID(), "ChunkPopulateEvent must use the chunk's own world");
        assertEquals(3, populated.getX());
        assertEquals(-2, populated.getZ());

        // An unknown world never falls back to the default world.
        assertNull(org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
            patchbukkit.events.Event.newBuilder()
                .setChunkPopulate(patchbukkit.events.ChunkPopulateEvent.newBuilder()
                    .setWorldUuid(patchbukkit.common.UUID.newBuilder()
                        .setValue(java.util.UUID.randomUUID().toString()))
                    .setChunkX(3).setChunkZ(-2))
                .build()));

        for (boolean isNew : new boolean[] {true, false}) {
            org.bukkit.event.Event load = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
                patchbukkit.events.Event.newBuilder()
                    .setChunkLoad(patchbukkit.events.ChunkLoad.newBuilder()
                        .setWorldUuid(targetUuid).setChunkX(3).setChunkZ(-2).setIsNewChunk(isNew))
                    .build());
            assertInstanceOf(org.bukkit.event.world.ChunkLoadEvent.class, load);
            assertEquals(isNew, ((org.bukkit.event.world.ChunkLoadEvent) load).isNewChunk());
            assertEquals(target.getUID(), ((org.bukkit.event.world.ChunkLoadEvent) load).getWorld().getUID());
        }
    }

    /**
     * Paper fires ServerCommandEvent and UnknownCommandEvent for command blocks and command block
     * minecarts with the block (a CraftBlockCommandSender) or the cart (CommandMinecart) as the
     * sender, never the console.
     */
    @Test
    void commandBlocksAndMinecartsAreTheSendersOfCommandEvents() throws Exception {
        org.bukkit.World world = server.server.getWorld("world");
        assertNotNull(world);
        patchbukkit.common.CommandBlockSender block = patchbukkit.common.CommandBlockSender.newBuilder()
            .setWorldUuid(patchbukkit.common.UUID.newBuilder().setValue(world.getUID().toString()))
            .setPos(patchbukkit.common.BlockPosition.newBuilder().setX(3).setY(70).setZ(-4))
            .build();

        org.bukkit.event.Event raw = org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
            patchbukkit.events.Event.newBuilder()
                .setServerCommand(patchbukkit.events.ServerCommandEvent.newBuilder()
                    .setCommand("say hi")
                    .setCommandBlock(block))
                .build()
        );
        var command = assertInstanceOf(org.bukkit.event.server.ServerCommandEvent.class, raw);
        assertEquals("say hi", command.getCommand());
        assertFalse(command.getSender() instanceof org.bukkit.command.ConsoleCommandSender);
        var blockSender = assertInstanceOf(org.bukkit.command.BlockCommandSender.class, command.getSender());
        assertInstanceOf(org.bukkit.craftbukkit.command.CraftBlockCommandSender.class, blockSender);
        assertEquals(world, blockSender.getBlock().getWorld());
        assertEquals(3, blockSender.getBlock().getX());
        assertEquals(70, blockSender.getBlock().getY());
        assertEquals(-4, blockSender.getBlock().getZ());
        assertEquals("@", blockSender.getName());
        assertTrue(blockSender.isOp());
        // VanillaCommandWrapper casts every BlockCommandSender to CraftBlockCommandSender.
        assertNotNull(org.bukkit.craftbukkit.command.VanillaCommandWrapper.getListener(blockSender));

        command.setCommand("say changed");
        command.setCancelled(true);
        patchbukkit.events.FireEventResponse response = patchbukkit.events.FireEventResponse.parseFrom(
            org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(command));
        assertTrue(response.getCancelled());
        assertEquals("say changed", response.getData().getServerCommand().getCommand());

        var unknown = assertInstanceOf(org.bukkit.event.command.UnknownCommandEvent.class,
            org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
                patchbukkit.events.Event.newBuilder()
                    .setUnknownCommand(patchbukkit.events.UnknownCommandEvent.newBuilder()
                        .setCommand("nonexistentcmd")
                        .setCommandBlock(block))
                    .build()
            ));
        assertEquals("nonexistentcmd", unknown.getCommandLine());
        assertInstanceOf(org.bukkit.command.BlockCommandSender.class, unknown.getSender());

        org.bukkit.entity.minecart.CommandMinecart cart =
            world.spawn(new org.bukkit.Location(world, 0.5, 64, 0.5), org.bukkit.entity.minecart.CommandMinecart.class);
        try {
            patchbukkit.common.CommandBlockSender minecart = patchbukkit.common.CommandBlockSender.newBuilder()
                .setMinecartEntityId(cart.getEntityId())
                .build();
            var cartCommand = assertInstanceOf(org.bukkit.event.server.ServerCommandEvent.class,
                org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
                    patchbukkit.events.Event.newBuilder()
                        .setServerCommand(patchbukkit.events.ServerCommandEvent.newBuilder()
                            .setCommand("say cart")
                            .setCommandBlock(minecart))
                        .build()
                ));
            var cartSender = assertInstanceOf(org.bukkit.entity.minecart.CommandMinecart.class, cartCommand.getSender());
            assertEquals(cart.getEntityId(), cartSender.getEntityId());

            var cartUnknown = assertInstanceOf(org.bukkit.event.command.UnknownCommandEvent.class,
                org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
                    patchbukkit.events.Event.newBuilder()
                        .setUnknownCommand(patchbukkit.events.UnknownCommandEvent.newBuilder()
                            .setCommand("nonexistentcmd")
                            .setCommandBlock(minecart))
                        .build()
                ));
            assertInstanceOf(org.bukkit.entity.minecart.CommandMinecart.class, cartUnknown.getSender());
        } finally {
            cart.remove();
        }

        // A cart that nobody knows is never turned into the console.
        assertNull(org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
            patchbukkit.events.Event.newBuilder()
                .setServerCommand(patchbukkit.events.ServerCommandEvent.newBuilder()
                    .setCommand("say ghost")
                    .setCommandBlock(patchbukkit.common.CommandBlockSender.newBuilder().setMinecartEntityId(987654)))
                .build()
        ));
        // The console stays the console.
        var console = assertInstanceOf(org.bukkit.event.server.ServerCommandEvent.class,
            org.patchbukkit.events.PatchBukkitEventFactory.createEvent(
                patchbukkit.events.Event.newBuilder()
                    .setServerCommand(patchbukkit.events.ServerCommandEvent.newBuilder().setCommand("say console"))
                    .build()
            ));
        assertInstanceOf(org.bukkit.command.ConsoleCommandSender.class, console.getSender());
    }

    // ===== Events that used the generic builder, now built like Paper (fix-events, generic_events.md) =====

    private static patchbukkit.common.UUID protoUuid(java.util.UUID uuid) {
        return patchbukkit.common.UUID.newBuilder().setValue(uuid.toString()).build();
    }

    private static org.bukkit.event.Event createGenericFixEvent(patchbukkit.events.Event.Builder event) {
        return org.patchbukkit.events.PatchBukkitEventFactory.createEvent(event.build());
    }

    public static class RecipeClickListener implements org.bukkit.event.Listener {
        final java.util.List<String> seen = new java.util.ArrayList<>();
        volatile boolean cancelPaper;
        volatile NamespacedKey paperRecipe;

        java.util.List<String> take() {
            var out = java.util.List.copyOf(seen);
            seen.clear();
            return out;
        }

        @org.bukkit.event.EventHandler
        public void onPaper(com.destroystokyo.paper.event.player.PlayerRecipeBookClickEvent event) {
            seen.add("paper " + event.getRecipe());
            event.setCancelled(cancelPaper);
            if (paperRecipe != null) {
                event.setRecipe(paperRecipe);
            }
        }

        @org.bukkit.event.EventHandler
        public void onBukkit(org.bukkit.event.player.PlayerRecipeBookClickEvent event) {
            seen.add("bukkit " + ((org.bukkit.Keyed) event.getRecipe()).getKey() + " " + event.isShiftClick());
            event.setRecipe(Bukkit.getRecipe(NamespacedKey.minecraft("crafting_table")));
            event.setShiftClick(false);
        }

        public static class PaperOnly implements org.bukkit.event.Listener {
            @org.bukkit.event.EventHandler
            public void onPaper(com.destroystokyo.paper.event.player.PlayerRecipeBookClickEvent event) {
                event.setRecipe(NamespacedKey.minecraft("stick"));
                event.setMakeAll(false);
            }
        }
    }

    public static class ChannelEventCounter implements org.bukkit.event.Listener {
        final java.util.concurrent.atomic.AtomicInteger registered = new java.util.concurrent.atomic.AtomicInteger();
        final java.util.concurrent.atomic.AtomicInteger unregistered = new java.util.concurrent.atomic.AtomicInteger();

        @org.bukkit.event.EventHandler
        public void onRegister(org.bukkit.event.player.PlayerRegisterChannelEvent event) {
            registered.incrementAndGet();
        }

        @org.bukkit.event.EventHandler
        public void onUnregister(org.bukkit.event.player.PlayerUnregisterChannelEvent event) {
            unregistered.incrementAndGet();
        }
    }

    private static patchbukkit.itemstack.ItemStack protoStack(String type, int amount) {
        return patchbukkit.itemstack.ItemStack.newBuilder().setType(type).setAmount(amount).build();
    }

    private static patchbukkit.events.MerchantRecipe protoWheatOffer(int uses) {
        return patchbukkit.events.MerchantRecipe.newBuilder()
            .setResult(protoStack("minecraft:emerald", 1))
            .addIngredients(protoStack("minecraft:wheat", 20))
            .setUses(uses).setMaxUses(16).setExperienceReward(true).setVillagerExperience(2)
            .setPriceMultiplier(0.05f).setDemand(4).setSpecialPrice(-1)
            .build();
    }

    public static class ReplenishListener implements org.bukkit.event.Listener {
        @org.bukkit.event.EventHandler
        public void onReplenish(org.bukkit.event.entity.VillagerReplenishTradeEvent event) {
            // Paper's recipe is the live offer: this sticks; the replacement below is never used.
            event.getRecipe().setMaxUses(40);
            event.setRecipe(new org.bukkit.inventory.MerchantRecipe(
                new org.bukkit.inventory.ItemStack(org.bukkit.Material.DIAMOND), 0, 1, false, 0, 0f));
            event.setCancelled(true);
        }
    }

    @Test
    void genericFixVillagerTradeAndCareerEventsCarryPaperValues() throws Exception {
        org.bukkit.World world = Bukkit.getWorld("world");
        assertNotNull(world);
        org.bukkit.entity.Villager villager = world.spawn(new org.bukkit.Location(world, 0.5, 64, 0.5),
            org.bukkit.entity.Villager.class);
        var listener = new ReplenishListener();
        try {
            // AbstractVillager.tryAcquireTrade: the event has offer.asBukkit(); the answer is the recipe left.
            var acquire = assertInstanceOf(org.bukkit.event.entity.VillagerAcquireTradeEvent.class, createGenericFixEvent(
                patchbukkit.events.Event.newBuilder()
                    .setVillagerAcquireTrade(patchbukkit.events.VillagerAcquireTradeEvent.newBuilder()
                        .setEntityId(villager.getEntityId()).setRecipeIndex(0).setRecipe(protoWheatOffer(0)))));
            assertSame(villager, acquire.getEntity());
            var recipe = acquire.getRecipe();
            assertInstanceOf(org.bukkit.craftbukkit.inventory.CraftMerchantRecipe.class, recipe);
            assertEquals(org.bukkit.Material.EMERALD, recipe.getResult().getType());
            assertEquals(1, recipe.getIngredients().size());
            assertEquals(org.bukkit.Material.WHEAT, recipe.getIngredients().get(0).getType());
            assertEquals(20, recipe.getIngredients().get(0).getAmount());
            assertEquals(16, recipe.getMaxUses());
            assertEquals(2, recipe.getVillagerExperience());
            assertEquals(4, recipe.getDemand());
            assertEquals(-1, recipe.getSpecialPrice());
            assertEquals(0.05f, recipe.getPriceMultiplier());
            assertTrue(recipe.hasExperienceReward());
            var replacement = new org.bukkit.inventory.MerchantRecipe(
                new org.bukkit.inventory.ItemStack(org.bukkit.Material.DIAMOND, 2), 0, 9, false, 3, 0.2f);
            replacement.addIngredient(new org.bukkit.inventory.ItemStack(org.bukkit.Material.DIRT, 5));
            acquire.setRecipe(replacement);
            var acquired = patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(acquire))
                .getData().getVillagerAcquireTrade().getRecipe();
            assertEquals("minecraft:diamond", acquired.getResult().getType());
            assertEquals(2, acquired.getResult().getAmount());
            assertEquals(1, acquired.getIngredientsCount());
            assertEquals("minecraft:dirt", acquired.getIngredients(0).getType());
            assertEquals(9, acquired.getMaxUses());
            assertEquals(3, acquired.getVillagerExperience());
            assertFalse(acquired.getExperienceReward());
            // Only a villager in the world (Paper: villager.valid) gets the event.
            assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
                .setVillagerAcquireTrade(patchbukkit.events.VillagerAcquireTradeEvent.newBuilder()
                    .setEntityId(987656).setRecipe(protoWheatOffer(0)))));

            // Villager.restock: what is set on the offer's own recipe counts, setRecipe does not.
            server.server.getPluginManager().registerEvents(listener, createMockPlugin("GenericFixReplenish"));
            var replenish = patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(patchbukkit.events.Event.newBuilder()
                    .setVillagerReplenishTrade(patchbukkit.events.VillagerReplenishTradeEvent.newBuilder()
                        .setEntityId(villager.getEntityId()).setRestockQuantity(5).setRecipe(protoWheatOffer(5)))
                    .build().toByteArray(), "GenericFixReplenish"));
            assertTrue(replenish.getCancelled());
            var restocked = replenish.getData().getVillagerReplenishTrade().getRecipe();
            assertEquals(40, restocked.getMaxUses());
            assertEquals(5, restocked.getUses());
            assertEquals("minecraft:emerald", restocked.getResult().getType());

            // VillagerCareerChangeEvent: the profession the listeners left is the villager's.
            var career = assertInstanceOf(org.bukkit.event.entity.VillagerCareerChangeEvent.class, createGenericFixEvent(
                patchbukkit.events.Event.newBuilder()
                    .setVillagerCareerChange(patchbukkit.events.VillagerCareerChangeEvent.newBuilder()
                        .setEntityId(villager.getEntityId()).setProfession("minecraft:none").setReason("LOSING_JOB"))));
            assertEquals(org.bukkit.entity.Villager.Profession.NONE, career.getProfession());
            assertEquals(org.bukkit.event.entity.VillagerCareerChangeEvent.ChangeReason.LOSING_JOB, career.getReason());
            career.setProfession(org.bukkit.entity.Villager.Profession.LIBRARIAN);
            assertEquals("minecraft:librarian", patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(career))
                .getData().getVillagerCareerChange().getProfession());
        } finally {
            org.bukkit.event.HandlerList.unregisterAll(listener);
            villager.remove();
        }
    }

    @Test
    void structureEventsCarryTheBoxChunkAndCauseLikePaper() throws Exception {
        org.bukkit.World world = Bukkit.getWorld("world");
        assertNotNull(world);
        patchbukkit.common.UUID worldUuid = protoUuid(world.getUID());
        patchbukkit.events.StructureBox box = patchbukkit.events.StructureBox.newBuilder()
            .setMinX(-1528).setMinY(90).setMinZ(-1013).setMaxX(-1501).setMaxY(98).setMaxZ(-1005).build();

        // ChunkGenerator.tryGenerateStructure: new BoundingBox(minX, minY, minZ, maxX, maxY, maxZ) of the start.
        var spawn = assertInstanceOf(org.bukkit.event.world.AsyncStructureSpawnEvent.class, createGenericFixEvent(
            patchbukkit.events.Event.newBuilder().setAsyncStructureSpawn(patchbukkit.events.AsyncStructureSpawnEvent.newBuilder()
                .setWorldUuid(worldUuid).setStructureName("minecraft:shipwreck").setBoundingBox(box)
                .setChunkX(-95).setChunkZ(-64))));
        assertSame(world, spawn.getWorld());
        assertTrue(spawn.isAsynchronous());
        assertEquals(org.bukkit.generator.structure.Structure.SHIPWRECK, spawn.getStructure());
        assertEquals(new org.bukkit.util.BoundingBox(-1528, 90, -1013, -1501, 98, -1005), spawn.getBoundingBox());
        assertEquals(-95, spawn.getChunkX());
        assertEquals(-64, spawn.getChunkZ());
        assertFalse(patchbukkit.events.FireEventResponse.parseFrom(
            org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(spawn)).getCancelled());
        spawn.setCancelled(true);
        assertTrue(patchbukkit.events.FireEventResponse.parseFrom(
            org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(spawn)).getCancelled());
        // A cancel of an earlier Pumpkin plugin is part of the shared event.
        var alreadyCancelled = assertInstanceOf(org.bukkit.event.world.AsyncStructureSpawnEvent.class, createGenericFixEvent(
            patchbukkit.events.Event.newBuilder().setAsyncStructureSpawn(patchbukkit.events.AsyncStructureSpawnEvent.newBuilder()
                .setWorldUuid(worldUuid).setStructureName("minecraft:shipwreck").setBoundingBox(box)
                .setChunkX(-95).setChunkZ(-64).setCancelled(true))));
        assertTrue(alreadyCancelled.isCancelled());

        // CraftStructureTransformer: the cause and Paper's !isPrimaryThread come from Pumpkin.
        var generate = assertInstanceOf(org.bukkit.event.world.AsyncStructureGenerateEvent.class, createGenericFixEvent(
            patchbukkit.events.Event.newBuilder().setAsyncStructureGenerate(patchbukkit.events.AsyncStructureGenerateEvent.newBuilder()
                .setWorldUuid(worldUuid).setStructureName("minecraft:village_plains").setIsAsync(true)
                .setCause("WORLD_GENERATION").setBoundingBox(box).setChunkX(-95).setChunkZ(-64))));
        assertSame(world, generate.getWorld());
        assertTrue(generate.isAsynchronous());
        assertEquals(org.bukkit.event.world.AsyncStructureGenerateEvent.Cause.WORLD_GENERATION, generate.getCause());
        assertEquals(org.bukkit.generator.structure.Structure.VILLAGE_PLAINS, generate.getStructure());
        assertEquals(new org.bukkit.util.BoundingBox(-1528, 90, -1013, -1501, 98, -1005), generate.getBoundingBox());
        assertEquals(-95, generate.getChunkX());
        var command = assertInstanceOf(org.bukkit.event.world.AsyncStructureGenerateEvent.class, createGenericFixEvent(
            patchbukkit.events.Event.newBuilder().setAsyncStructureGenerate(patchbukkit.events.AsyncStructureGenerateEvent.newBuilder()
                .setWorldUuid(worldUuid).setStructureName("minecraft:shipwreck").setIsAsync(false)
                .setCause("COMMAND").setBoundingBox(box))));
        assertFalse(command.isAsynchronous());
        assertEquals(org.bukkit.event.world.AsyncStructureGenerateEvent.Cause.COMMAND, command.getCause());

        // No made-up values: an unknown world or structure gives no event.
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setAsyncStructureSpawn(patchbukkit.events.AsyncStructureSpawnEvent.newBuilder()
                .setStructureName("minecraft:shipwreck").setBoundingBox(box))));
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setAsyncStructureSpawn(patchbukkit.events.AsyncStructureSpawnEvent.newBuilder()
                .setWorldUuid(worldUuid).setStructureName("minecraft:no_such_structure").setBoundingBox(box))));
    }

    /** Paper CraftStructureTransformer: the transformers a listener sets, in the order of their keys. */
    public static final class StructureTransformerListener implements org.bukkit.event.Listener {
        final List<String> calls = new java.util.ArrayList<>();

        @org.bukkit.event.EventHandler
        public void onGenerate(org.bukkit.event.world.AsyncStructureGenerateEvent event) {
            event.setBlockTransformer(NamespacedKey.fromString("test:gild"), (region, x, y, z, current, state) -> {
                calls.add("gild " + x + "," + y + "," + z + " " + current.getType() + " world=" + state.getWorld().getType()
                    + " original=" + state.getOriginal().getType() + " below=" + region.getType(x, y - 1, z));
                if (current.getType() == Material.STONE) {
                    return Material.GOLD_BLOCK.createBlockData().createBlockState();
                }
                if (current instanceof org.bukkit.block.Chest chest) {
                    chest.setLootTable(Bukkit.getLootTable(NamespacedKey.minecraft("chests/simple_dungeon")));
                }
                return current;
            });
            // A second transformer gets what the first returned.
            event.setBlockTransformer(NamespacedKey.fromString("test:see"), (region, x, y, z, current, state) -> {
                calls.add("see " + current.getType());
                return current;
            });
            event.setEntityTransformer(NamespacedKey.fromString("test:no_witch"), (region, x, y, z, entity, allowed) -> {
                // The region holds only the writes the piece made before adding the entity.
                calls.add("entity " + entity.getType() + " " + x + "," + y + "," + z + " " + allowed
                    + " chestSpot=" + region.getType(1, 70, 1));
                if (entity.getType() == org.bukkit.entity.EntityType.VILLAGER) {
                    entity.customName(Component.text("Bob"));
                }
                return allowed && entity.getType() != org.bukkit.entity.EntityType.WITCH;
            });
        }
    }

    private static com.google.protobuf.ByteString structureNbt(net.minecraft.nbt.CompoundTag tag) throws Exception {
        var bytes = com.google.protobuf.ByteString.newOutput();
        net.minecraft.nbt.NbtIo.write(tag, new java.io.DataOutputStream(bytes));
        return bytes.toByteString();
    }

    private static net.minecraft.nbt.CompoundTag structureEntity(String id, double x) {
        var tag = new net.minecraft.nbt.CompoundTag();
        tag.putString("id", id);
        var pos = new net.minecraft.nbt.ListTag();
        pos.add(net.minecraft.nbt.DoubleTag.valueOf(x));
        pos.add(net.minecraft.nbt.DoubleTag.valueOf(70.0));
        pos.add(net.minecraft.nbt.DoubleTag.valueOf(1.5));
        tag.put("Pos", pos);
        return tag;
    }

    @Test
    void structureTransformersReplaceBlocksAndRemoveEntitiesLikePaper() throws Exception {
        org.bukkit.World world = Bukkit.getWorld("world");
        assertNotNull(world);
        var listener = new StructureTransformerListener();
        server.server.getPluginManager().registerEvents(listener, createMockPlugin("StructureTransformers"));
        try {
            patchbukkit.common.UUID worldUuid = protoUuid(world.getUID());
            var generated = patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(patchbukkit.events.Event.newBuilder()
                    .setAsyncStructureGenerate(patchbukkit.events.AsyncStructureGenerateEvent.newBuilder()
                        .setWorldUuid(worldUuid).setStructureName("minecraft:igloo").setIsAsync(true)
                        .setCause("WORLD_GENERATION").setChunkX(0).setChunkZ(0)
                        .setBoundingBox(patchbukkit.events.StructureBox.newBuilder()
                            .setMinX(0).setMinY(-63).setMinZ(0).setMaxX(15).setMaxY(319).setMaxZ(15)))
                    .build().toByteArray(), "StructureTransformers")).getData().getAsyncStructureGenerate();
            long token = generated.getTransformToken();
            assertNotEquals(0, token);
            assertTrue(generated.getTransformBlocks());
            assertTrue(generated.getTransformEntities());

            int stone = net.minecraft.world.level.block.Block.getId(net.minecraft.world.level.block.Blocks.STONE.defaultBlockState());
            int dirt = net.minecraft.world.level.block.Block.getId(net.minecraft.world.level.block.Blocks.DIRT.defaultBlockState());
            int chest = net.minecraft.world.level.block.Block.getId(net.minecraft.world.level.block.Blocks.CHEST.defaultBlockState());
            int gold = net.minecraft.world.level.block.Block.getId(net.minecraft.world.level.block.Blocks.GOLD_BLOCK.defaultBlockState());
            // The chunk before the placement: dirt under (0, 70, 1), air elsewhere.
            int minY = world.getMinHeight();
            byte[] region = new byte[(world.getMaxHeight() - minY) * 256 * 2];
            int dirtIndex = ((69 - minY) * 16 + 1) * 16;
            region[2 * dirtIndex] = (byte) dirt;
            region[2 * dirtIndex + 1] = (byte) (dirt >> 8);
            var chestNbt = new net.minecraft.nbt.CompoundTag();
            chestNbt.putString("id", "minecraft:chest");
            chestNbt.putInt("x", 1);
            chestNbt.putInt("y", 70);
            chestNbt.putInt("z", 1);
            chestNbt.putString("LootTable", "minecraft:chests/igloo_chest");
            var request = patchbukkit.events.StructureTransformEvent.newBuilder()
                .setWorldUuid(worldUuid).setIsAsync(true).setToken(token).setStructureName("minecraft:igloo")
                .setChunkX(0).setChunkZ(0).setMinY(minY).setRegion(com.google.protobuf.ByteString.copyFrom(region))
                .addBlocks(patchbukkit.events.StructureTransformBlock.newBuilder().setX(0).setY(70).setZ(1).setState(stone))
                .addBlocks(patchbukkit.events.StructureTransformBlock.newBuilder().setX(1).setY(70).setZ(1).setState(chest)
                    .setHasBlockEntity(true).setBlockEntity(structureNbt(chestNbt)))
                .addBlocks(patchbukkit.events.StructureTransformBlock.newBuilder().setX(0).setY(70).setZ(1).setState(stone))
                // TransformerLevelAccessor calls the transformers inline: the villager comes after the first
                // write, the witch after all three.
                .addEntities(patchbukkit.events.StructureTransformEntity.newBuilder()
                    .setNbt(structureNbt(structureEntity("minecraft:villager", 0.5))).setAllowed(true).setBlocksBefore(1))
                .addEntities(patchbukkit.events.StructureTransformEntity.newBuilder()
                    .setNbt(structureNbt(structureEntity("minecraft:witch", 2.5))).setAllowed(true).setBlocksBefore(3))
                .build();
            byte[] requestBytes = patchbukkit.events.Event.newBuilder().setStructureTransform(request).build().toByteArray();
            var answer = patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(requestBytes, ""))
                .getData().getStructureTransform();

            // Every write in order through both transformers; the world state of a write is what the
            // transformed writes before it left (the second stone sees the gold of the first).
            assertEquals(List.of(
                "gild 0,70,1 STONE world=AIR original=STONE below=DIRT", "see GOLD_BLOCK",
                "entity VILLAGER 0,70,1 true chestSpot=AIR",
                "gild 1,70,1 CHEST world=AIR original=CHEST below=AIR", "see CHEST",
                "gild 0,70,1 STONE world=GOLD_BLOCK original=STONE below=DIRT", "see GOLD_BLOCK",
                "entity WITCH 2,70,1 true chestSpot=CHEST"), listener.calls);
            assertEquals(3, answer.getBlocksCount());
            assertEquals(gold, answer.getBlocks(0).getState());
            assertFalse(answer.getBlocks(0).getHasBlockEntity());
            assertEquals(chest, answer.getBlocks(1).getState());
            assertTrue(answer.getBlocks(1).getHasBlockEntity());
            var placedChest = net.minecraft.nbt.NbtIo.read(new java.io.DataInputStream(
                new java.io.ByteArrayInputStream(answer.getBlocks(1).getBlockEntity().toByteArray())));
            assertEquals("minecraft:chests/simple_dungeon", placedChest.getStringOr("LootTable", ""));
            assertEquals("minecraft:chest", placedChest.getStringOr("id", ""));
            assertEquals(gold, answer.getBlocks(2).getState());
            assertEquals(0, answer.getRegion().size());

            // The witch is removed; the renamed villager comes back as NBT, the witch is not touched.
            assertTrue(answer.getEntities(0).getAllowed());
            var villager = net.minecraft.nbt.NbtIo.read(new java.io.DataInputStream(
                new java.io.ByteArrayInputStream(answer.getEntities(0).getNbt().toByteArray())));
            assertEquals("minecraft:villager", villager.getStringOr("id", ""));
            assertTrue(villager.contains("CustomName"));
            assertFalse(villager.contains("UUID"));
            assertFalse(answer.getEntities(1).getAllowed());
            assertTrue(answer.getEntities(1).getNbt().isEmpty());

            // Paper discard(): the transformers are gone after the placement.
            listener.calls.clear();
            var again = patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(requestBytes, ""));
            assertFalse(again.hasData());
            assertTrue(listener.calls.isEmpty());
        } finally {
            org.bukkit.event.HandlerList.unregisterAll(listener);
        }

        // Without transformers no token: Pumpkin places the start as it is.
        var plain = patchbukkit.events.FireEventResponse.parseFrom(
            org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(patchbukkit.events.Event.newBuilder()
                .setAsyncStructureGenerate(patchbukkit.events.AsyncStructureGenerateEvent.newBuilder()
                    .setWorldUuid(protoUuid(world.getUID())).setStructureName("minecraft:igloo").setIsAsync(true)
                    .setCause("WORLD_GENERATION"))
                .build().toByteArray(), ""));
        assertEquals(0, plain.getData().getAsyncStructureGenerate().getTransformToken());
    }

    @Test
    void playerLinksSendHasTheConnectionAndWritesTheLinksBack() throws Exception {
        java.util.UUID id = java.util.UUID.randomUUID();
        // A link a plugin added globally is part of the initial links, after the configured ones.
        var global = Bukkit.getServerLinks().addLink(org.bukkit.ServerLinks.Type.SUPPORT, java.net.URI.create("https://support.test/"));
        var withGlobal = assertInstanceOf(org.bukkit.event.player.PlayerLinksSendEvent.class, createGenericFixEvent(
            patchbukkit.events.Event.newBuilder().setPlayerLinksSend(patchbukkit.events.PlayerLinksSendEvent.newBuilder()
                .setPlayerUuid(protoUuid(id)).setPlayerName("Configuring").setAddress("127.0.0.1:52000")
                .addLinks(patchbukkit.events.ServerLink.newBuilder().setKnownType(0).setUrl("https://bugs.test/")))));
        Bukkit.getServerLinks().removeLink(global);
        var withGlobalLinks = withGlobal.getLinks().getLinks();
        assertEquals(2, withGlobalLinks.size());
        assertEquals(org.bukkit.ServerLinks.Type.REPORT_BUG, withGlobalLinks.get(0).getType());
        assertEquals(org.bukkit.ServerLinks.Type.SUPPORT, withGlobalLinks.get(1).getType());
        assertEquals(java.net.URI.create("https://support.test/"), withGlobalLinks.get(1).getUrl());

        var links = assertInstanceOf(org.bukkit.event.player.PlayerLinksSendEvent.class, createGenericFixEvent(
            patchbukkit.events.Event.newBuilder().setPlayerLinksSend(patchbukkit.events.PlayerLinksSendEvent.newBuilder()
                .setPlayerUuid(protoUuid(id)).setPlayerName("Configuring").setAddress("127.0.0.1:52000")
                .addLinks(patchbukkit.events.ServerLink.newBuilder().setKnownType(0).setUrl("https://bugs.test/"))
                .addLinks(patchbukkit.events.ServerLink.newBuilder()
                    .setDisplayName("{\"text\":\"Wiki\"}").setUrl("https://wiki.test/")))));
        // There is no Player yet: the event has the configuring connection with its profile.
        var connection = assertInstanceOf(io.papermc.paper.connection.PlayerConfigurationConnection.class, links.getConnection());
        assertEquals(id, connection.getProfile().getId());
        assertEquals("Configuring", connection.getProfile().getName());
        assertEquals(new java.net.InetSocketAddress(java.net.InetAddress.ofLiteral("127.0.0.1"), 52000), connection.getAddress());
        assertTrue(connection.isConnected());

        var initial = links.getLinks().getLinks();
        assertEquals(2, initial.size());
        assertEquals(org.bukkit.ServerLinks.Type.REPORT_BUG, initial.get(0).getType());
        assertEquals(java.net.URI.create("https://bugs.test/"), initial.get(0).getUrl());
        assertNull(initial.get(1).getType());
        assertEquals(net.kyori.adventure.text.Component.text("Wiki"), initial.get(1).displayName());

        // The links the listeners leave are sent, in order: Paper sends links.getServerLinks().
        links.getLinks().removeLink(initial.get(0));
        links.getLinks().addLink(org.bukkit.ServerLinks.Type.NEWS, java.net.URI.create("https://news.test/"));
        links.getLinks().addLink(net.kyori.adventure.text.Component.text("Shop"), java.net.URI.create("https://shop.test/"));
        var back = patchbukkit.events.FireEventResponse.parseFrom(
            org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(links)).getData().getPlayerLinksSend().getLinksList();
        assertEquals(3, back.size());
        assertFalse(back.get(0).hasKnownType());
        assertEquals("https://wiki.test/", back.get(0).getUrl());
        assertEquals(net.kyori.adventure.text.Component.text("Wiki"),
            net.kyori.adventure.text.serializer.gson.GsonComponentSerializer.gson().deserialize(back.get(0).getDisplayName()));
        // KnownLinkType id of NEWS
        assertEquals(8, back.get(1).getKnownType());
        assertEquals("https://news.test/", back.get(1).getUrl());
        assertFalse(back.get(2).hasKnownType());
        assertEquals("https://shop.test/", back.get(2).getUrl());

        // All links removed: Pumpkin sends no packet (Paper: only when not empty).
        for (var link : links.getLinks().getLinks()) links.getLinks().removeLink(link);
        assertEquals(0, patchbukkit.events.FireEventResponse.parseFrom(
            org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(links)).getData().getPlayerLinksSend().getLinksCount());
    }

    @Test
    void genericFixEventsWithoutPaperCounterpartAreNotCreated() {
        org.bukkit.World world = Bukkit.getWorld("world");
        assertNotNull(world);
        patchbukkit.common.UUID worldUuid = protoUuid(world.getUID());
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setServiceRegister(patchbukkit.events.ServiceRegisterEvent.newBuilder().setServiceName("svc"))));
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setServiceUnregister(patchbukkit.events.ServiceUnregisterEvent.newBuilder().setServiceName("svc"))));
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setInventoryBlockStart(patchbukkit.events.InventoryBlockStartEvent.newBuilder().setWorldUuid(worldUuid))));
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setEntityPortalExit(patchbukkit.events.EntityPortalExitEvent.newBuilder().setEntityId(1))));
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setEntityTargetBlock(patchbukkit.events.EntityTargetBlockEvent.newBuilder().setEntityId(1))));
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setVillagerAcquireTrade(patchbukkit.events.VillagerAcquireTradeEvent.newBuilder().setEntityId(1))));
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setVillagerReplenishTrade(patchbukkit.events.VillagerReplenishTradeEvent.newBuilder().setEntityId(1))));
        // An entity that is not there gives no event, instead of one for a made-up entity.
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setEntityAirChange(patchbukkit.events.EntityAirChangeEvent.newBuilder().setEntityId(987655).setAmount(5))));
    }

    @Test
    void genericFixTimeSkipAndLootGenerateUseTheirWorld() throws Exception {
        org.bukkit.World overworld = Bukkit.getWorld("world");
        assertNotNull(overworld);
        org.bukkit.World target = Bukkit.getWorlds().stream()
            .filter(w -> !w.getUID().equals(overworld.getUID()))
            .findFirst()
            .orElse(overworld);

        var skip = assertInstanceOf(org.bukkit.event.world.TimeSkipEvent.class, createGenericFixEvent(
            patchbukkit.events.Event.newBuilder()
                .setTimeSkip(patchbukkit.events.TimeSkipEvent.newBuilder()
                    .setSkipAmount(1200).setWorldUuid(protoUuid(target.getUID())))));
        assertEquals(target.getUID(), skip.getWorld().getUID());
        assertEquals(org.bukkit.event.world.ClockTimeSkipEvent.SkipReason.COMMAND, skip.getSkipReason());
        assertEquals(1200L, skip.getSkipAmount());
        skip.setSkipAmount(300);
        var skipResp = patchbukkit.events.FireEventResponse.parseFrom(
            org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(skip));
        assertEquals(300L, skipResp.getData().getTimeSkip().getSkipAmount());

        var loot = assertInstanceOf(org.bukkit.event.world.LootGenerateEvent.class, createGenericFixEvent(
            patchbukkit.events.Event.newBuilder()
                .setLootGenerate(patchbukkit.events.LootGenerateEvent.newBuilder()
                    .setLootTable("minecraft:chests/simple_dungeon")
                    .setWorldUuid(protoUuid(target.getUID()))
                    .setBlock(patchbukkit.common.BlockPosition.newBuilder().setX(4).setY(60).setZ(-7)))));
        assertEquals(target.getUID(), loot.getWorld().getUID());
        assertNotNull(loot.getLootTable());
        assertEquals("minecraft:chests/simple_dungeon", loot.getLootTable().getKey().toString());
        assertEquals(new org.bukkit.Location(target, 4.5, 60.5, -6.5), loot.getLootContext().getLocation());
        assertNull(loot.getEntity());
        assertFalse(loot.isPlugin());
        assertFalse(loot.isCancelled());
        // Without the container's world there is no event.
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setLootGenerate(patchbukkit.events.LootGenerateEvent.newBuilder()
                .setLootTable("minecraft:chests/simple_dungeon"))));
    }

    @Test
    void genericFixPlayerEventsAreBuiltLikePaper() throws Exception {
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "GenericFixPlayer", false, 4711);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        patchbukkit.common.UUID playerUuid = protoUuid(uuid);

        java.util.UUID packId = java.util.UUID.randomUUID();
        var pack = assertInstanceOf(org.bukkit.event.player.PlayerResourcePackStatusEvent.class, createGenericFixEvent(
            patchbukkit.events.Event.newBuilder()
                .setPlayerResourcePackStatus(patchbukkit.events.PlayerResourcePackStatusEvent.newBuilder()
                    .setPlayerUuid(playerUuid).setPackId(packId.toString()).setStatus("DownloadSuccess"))));
        assertSame(player, pack.getPlayer());
        assertEquals(packId, pack.getID());
        assertEquals(org.bukkit.event.player.PlayerResourcePackStatusEvent.Status.SUCCESSFULLY_LOADED, pack.getStatus());
        for (String[] names : new String[][] {
            {"Declined", "DECLINED"}, {"DownloadFail", "FAILED_DOWNLOAD"}, {"Accepted", "ACCEPTED"},
            {"Downloaded", "DOWNLOADED"}, {"InvalidUrl", "INVALID_URL"}, {"ReloadFailed", "FAILED_RELOAD"},
            {"Discarded", "DISCARDED"}}) {
            assertEquals(names[1], org.patchbukkit.events.PatchBukkitEventFactory.resourcePackStatus(names[0]).name());
        }
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setPlayerResourcePackStatus(patchbukkit.events.PlayerResourcePackStatusEvent.newBuilder()
                .setPlayerUuid(playerUuid).setPackId(packId.toString()).setStatus("Unknown(9)"))));

        var settings = assertInstanceOf(org.bukkit.event.player.PlayerRecipeBookSettingsChangeEvent.class,
            createGenericFixEvent(patchbukkit.events.Event.newBuilder()
                .setPlayerRecipeBookSettingsChange(patchbukkit.events.PlayerRecipeBookSettingsChangeEvent.newBuilder()
                    .setPlayerUuid(playerUuid).setBookType("BLAST_FURNACE").setIsOpen(true).setIsFiltering(false))));
        assertEquals(org.bukkit.event.player.PlayerRecipeBookSettingsChangeEvent.RecipeBookType.BLAST_FURNACE,
            settings.getRecipeBookType());
        assertTrue(settings.isOpen());
        assertFalse(settings.isFiltering());

        // Paper handlePlaceRecipe: its own cancellable PlayerRecipeBookClickEvent first, the Bukkit one after it.
        var click = assertInstanceOf(com.destroystokyo.paper.event.player.PlayerRecipeBookClickEvent.class, createGenericFixEvent(
            patchbukkit.events.Event.newBuilder()
                .setPlayerRecipeBookClick(patchbukkit.events.PlayerRecipeBookClickEvent.newBuilder()
                    .setPlayerUuid(playerUuid).setRecipeId("minecraft:oak_planks").setMakeAll(true))));
        assertEquals("minecraft:oak_planks", click.getRecipe().toString());
        assertTrue(click.isMakeAll());
        RecipeClickListener clicks = new RecipeClickListener();
        server.server.getPluginManager().registerEvents(clicks, createMockPlugin("GenericFixRecipePlugin"));
        java.util.function.Function<String, patchbukkit.events.FireEventResponse> fire = id -> {
            try {
                return patchbukkit.events.FireEventResponse.parseFrom(
                    org.patchbukkit.events.PatchBukkitEventFactory.fireEventFromBytes(patchbukkit.events.Event.newBuilder()
                        .setPlayerRecipeBookClick(patchbukkit.events.PlayerRecipeBookClickEvent.newBuilder()
                            .setPlayerUuid(playerUuid).setRecipeId(id).setMakeAll(true)).build().toByteArray(), ""));
            } catch (com.google.protobuf.InvalidProtocolBufferException e) {
                throw new AssertionError(e);
            }
        };
        try {
            // A cancel of Paper's event places nothing, and the Bukkit event does not come.
            clicks.cancelPaper = true;
            assertTrue(fire.apply("minecraft:oak_planks").getCancelled());
            assertEquals(java.util.List.of("paper minecraft:oak_planks"), clicks.take());
            // Paper's listeners change the recipe, the Bukkit event gets it, and its change goes back.
            clicks.cancelPaper = false;
            clicks.paperRecipe = NamespacedKey.minecraft("stick");
            var resp = fire.apply("minecraft:oak_planks");
            assertFalse(resp.getCancelled());
            assertEquals(java.util.List.of("paper minecraft:oak_planks", "bukkit minecraft:stick true"), clicks.take());
            assertEquals("minecraft:crafting_table", resp.getData().getPlayerRecipeBookClick().getRecipeId());
            assertFalse(resp.getData().getPlayerRecipeBookClick().getMakeAll());
            // A recipe the Bukkit server does not know places nothing (Paper returns before placing).
            clicks.paperRecipe = NamespacedKey.minecraft("no_such_recipe");
            assertTrue(fire.apply("minecraft:oak_planks").getCancelled());
            assertEquals(java.util.List.of("paper minecraft:oak_planks"), clicks.take());
        } finally {
            org.bukkit.event.HandlerList.unregisterAll(clicks);
        }
        // Without Bukkit listeners Paper does not build the Bukkit event: Paper's recipe and make-all go back.
        RecipeClickListener.PaperOnly paperOnly = new RecipeClickListener.PaperOnly();
        server.server.getPluginManager().registerEvents(paperOnly, createMockPlugin("GenericFixRecipePaperOnly"));
        try {
            var resp = fire.apply("minecraft:oak_planks");
            assertFalse(resp.getCancelled());
            assertEquals("minecraft:stick", resp.getData().getPlayerRecipeBookClick().getRecipeId());
            assertFalse(resp.getData().getPlayerRecipeBookClick().getMakeAll());
        } finally {
            org.bukkit.event.HandlerList.unregisterAll(paperOnly);
        }

        // No merchant menu is open: Paper fires no TradeSelectEvent.
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setTradeSelect(patchbukkit.events.TradeSelectEvent.newBuilder().setPlayerUuid(playerUuid).setSlotIndex(1))));

        // Fired by Paper's own code here, so the Pumpkin copy is never created.
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setPlayerChannel(patchbukkit.events.PlayerChannelEvent.newBuilder().setPlayerUuid(playerUuid).setChannel("a:b"))));
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setPlayerHideEntity(patchbukkit.events.PlayerHideEntityEvent.newBuilder().setPlayerUuid(playerUuid))));
        assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
            .setPlayerShowEntity(patchbukkit.events.PlayerShowEntityEvent.newBuilder().setPlayerUuid(playerUuid))));

        ChannelEventCounter counter = new ChannelEventCounter();
        org.bukkit.plugin.Plugin plugin = createMockPlugin("GenericFixChannelPlugin");
        server.server.getPluginManager().registerEvents(counter, plugin);
        try {
            // minecraft:register itself is no channel of the player and fires nothing.
            createGenericFixEvent(patchbukkit.events.Event.newBuilder()
                .setPlayerCustomPayload(patchbukkit.events.PlayerCustomPayloadEvent.newBuilder()
                    .setPlayerUuid(playerUuid).setChannel("minecraft:register")
                    .setData(com.google.protobuf.ByteString.copyFromUtf8("genericfix:one"))));
            assertFalse(player.getListeningPluginChannels().contains("minecraft:register"));
            assertEquals(0, counter.registered.get());
            for (int i = 0; i < 2; i++) {
                assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
                    .setPlayerRegisterChannel(patchbukkit.events.PlayerRegisterChannelEvent.newBuilder()
                        .setPlayerUuid(playerUuid).setChannel("genericfix:one"))));
            }
            assertTrue(player.getListeningPluginChannels().contains("genericfix:one"));
            assertEquals(1, counter.registered.get(), "PlayerRegisterChannelEvent once, from CraftPlayer.addChannel");
            for (int i = 0; i < 2; i++) {
                assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
                    .setPlayerUnregisterChannel(patchbukkit.events.PlayerUnregisterChannelEvent.newBuilder()
                        .setPlayerUuid(playerUuid).setChannel("genericfix:one"))));
            }
            assertFalse(player.getListeningPluginChannels().contains("genericfix:one"));
            assertEquals(1, counter.unregistered.get(), "PlayerUnregisterChannelEvent once, from CraftPlayer.removeChannel");
        } finally {
            org.bukkit.event.HandlerList.unregisterAll(counter);
        }
    }

    @Test
    void enderDragonChangePhaseEventIsBuiltAndWrittenBackLikePaper() {
        org.bukkit.World world = Bukkit.getWorld("world");
        assertNotNull(world);
        org.bukkit.entity.EnderDragon dragon = world.spawn(
            new org.bukkit.Location(world, 0.5, 100, 0.5), org.bukkit.entity.EnderDragon.class);
        try {
            var change = assertInstanceOf(org.bukkit.event.entity.EnderDragonChangePhaseEvent.class, createGenericFixEvent(
                patchbukkit.events.Event.newBuilder()
                    .setEnderDragonChangePhase(patchbukkit.events.EnderDragonChangePhaseEvent.newBuilder()
                        .setEntityId(dragon.getEntityId()).setCurrentPhase("STRAFING").setNewPhase("CHARGE_PLAYER"))));
            assertSame(dragon, change.getEntity());
            assertEquals(org.bukkit.entity.EnderDragon.Phase.STRAFING, change.getCurrentPhase());
            assertEquals(org.bukkit.entity.EnderDragon.Phase.CHARGE_PLAYER, change.getNewPhase());
            // Paper's first phase has no current phase.
            var first = assertInstanceOf(org.bukkit.event.entity.EnderDragonChangePhaseEvent.class, createGenericFixEvent(
                patchbukkit.events.Event.newBuilder()
                    .setEnderDragonChangePhase(patchbukkit.events.EnderDragonChangePhaseEvent.newBuilder()
                        .setEntityId(dragon.getEntityId()).setCurrentPhase("").setNewPhase("HOVER"))));
            assertNull(first.getCurrentPhase());
            // EnderDragonPhaseManager.setPhase begins the phase the listeners left.
            change.setNewPhase(org.bukkit.entity.EnderDragon.Phase.HOVER);
            assertEquals("HOVER", assertDoesNotThrow(() -> patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(change)))
                .getData().getEnderDragonChangePhase().getNewPhase());
        } finally {
            dragon.remove();
        }
    }

    @Test
    void genericFixEntityEventsAreBuiltLikePaper() {
        org.bukkit.World world = Bukkit.getWorld("world");
        assertNotNull(world);
        org.bukkit.Location at = new org.bukkit.Location(world, 0.5, 64, 0.5);
        org.bukkit.entity.Pig pig = world.spawn(at, org.bukkit.entity.Pig.class);
        org.bukkit.entity.Villager villager = world.spawn(at, org.bukkit.entity.Villager.class);
        org.bukkit.entity.Warden warden = world.spawn(at, org.bukkit.entity.Warden.class);
        org.bukkit.entity.Evoker evoker = world.spawn(at, org.bukkit.entity.Evoker.class);
        try {
            var arrows = assertInstanceOf(org.bukkit.event.entity.ArrowBodyCountChangeEvent.class, createGenericFixEvent(
                patchbukkit.events.Event.newBuilder()
                    .setArrowBodyCountChange(patchbukkit.events.ArrowBodyCountChangeEvent.newBuilder()
                        .setEntityId(pig.getEntityId()).setOldAmount(3).setNewAmount(2))));
            assertSame(pig, arrows.getEntity());
            assertEquals(3, arrows.getOldAmount());
            assertEquals(2, arrows.getNewAmount());
            assertFalse(arrows.isReset());
            arrows.setNewAmount(7);
            assertEquals(7, assertDoesNotThrow(() -> patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(arrows)))
                .getData().getArrowBodyCountChange().getNewAmount());

            var enter = assertInstanceOf(org.bukkit.event.entity.EntityEnterBlockEvent.class, createGenericFixEvent(
                patchbukkit.events.Event.newBuilder()
                    .setEntityEnterBlock(patchbukkit.events.EntityEnterBlockEvent.newBuilder()
                        .setEntityId(pig.getEntityId()).setBlockX(2).setBlockY(63).setBlockZ(-3))));
            assertEquals(world.getBlockAt(2, 63, -3), enter.getBlock());

            var remove = assertInstanceOf(org.bukkit.event.entity.EntityRemoveEvent.class, createGenericFixEvent(
                patchbukkit.events.Event.newBuilder()
                    .setEntityRemove(patchbukkit.events.EntityRemoveEvent.newBuilder()
                        .setEntityId(pig.getEntityId()).setCause("OUT_OF_WORLD"))));
            assertEquals(org.bukkit.event.entity.EntityRemoveEvent.Cause.OUT_OF_WORLD, remove.getCause());
            assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
                .setEntityRemove(patchbukkit.events.EntityRemoveEvent.newBuilder()
                    .setEntityId(pig.getEntityId()).setCause("NO_SUCH_CAUSE"))));

            var spell = assertInstanceOf(org.bukkit.event.entity.EntitySpellCastEvent.class, createGenericFixEvent(
                patchbukkit.events.Event.newBuilder()
                    .setEntitySpellCast(patchbukkit.events.EntitySpellCastEvent.newBuilder()
                        .setEntityId(evoker.getEntityId()).setSpell("SummonVex"))));
            assertSame(evoker, spell.getEntity());
            assertEquals(org.bukkit.entity.Spellcaster.Spell.SUMMON_VEX, spell.getSpell());
            // A pig casts no spells.
            assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
                .setEntitySpellCast(patchbukkit.events.EntitySpellCastEvent.newBuilder()
                    .setEntityId(pig.getEntityId()).setSpell("Fangs"))));

            var career = assertInstanceOf(org.bukkit.event.entity.VillagerCareerChangeEvent.class, createGenericFixEvent(
                patchbukkit.events.Event.newBuilder()
                    .setVillagerCareerChange(patchbukkit.events.VillagerCareerChangeEvent.newBuilder()
                        .setEntityId(villager.getEntityId()).setProfession("minecraft:farmer").setReason("EMPLOYED"))));
            assertSame(villager, career.getEntity());
            assertEquals(org.bukkit.entity.Villager.Profession.FARMER, career.getProfession());
            assertEquals(org.bukkit.event.entity.VillagerCareerChangeEvent.ChangeReason.EMPLOYED, career.getReason());

            var anger = assertInstanceOf(io.papermc.paper.event.entity.WardenAngerChangeEvent.class, createGenericFixEvent(
                patchbukkit.events.Event.newBuilder()
                    .setWardenAngerChange(patchbukkit.events.WardenAngerChangeEvent.newBuilder()
                        .setEntityId(warden.getEntityId()).setTargetId(pig.getEntityId()).setOldAnger(10).setNewAnger(45))));
            assertSame(warden, anger.getEntity());
            assertSame(pig, anger.getTarget());
            assertEquals(10, anger.getOldAnger());
            assertEquals(45, anger.getNewAnger());
            // Warden.increaseAngerAt uses the anger the listeners left.
            anger.setNewAnger(120);
            assertEquals(120, assertDoesNotThrow(() -> patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(anger)))
                .getData().getWardenAngerChange().getNewAnger());

            java.util.UUID uuid = java.util.UUID.randomUUID();
            VirtualChannelManager.registerPlayer(uuid.toString(), "GenericFixNamer", false, 4712);
            org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
            assertNotNull(player);
            var named = assertInstanceOf(io.papermc.paper.event.player.PlayerNameEntityEvent.class, createGenericFixEvent(
                patchbukkit.events.Event.newBuilder()
                    .setPlayerNameEntity(patchbukkit.events.PlayerNameEntityEvent.newBuilder()
                        .setPlayerUuid(protoUuid(uuid)).setEntityId(pig.getEntityId()).setName("{\"text\":\"Dinner\"}")
                        .setPersistent(true))));
            assertSame(pig, named.getEntity());
            assertEquals(Component.text("Dinner"), named.getName());
            assertTrue(named.isPersistent());
            // NameTagItem.interactLivingEntity applies getEntity(), getName() and isPersistent() afterwards.
            var namedAnswer = assertDoesNotThrow(() -> patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(named)));
            assertFalse(namedAnswer.getCancelled());
            assertEquals(pig.getEntityId(), namedAnswer.getData().getPlayerNameEntity().getEntityId());
            assertEquals(Component.text("Dinner"), net.kyori.adventure.text.serializer.gson.GsonComponentSerializer.gson()
                .deserialize(namedAnswer.getData().getPlayerNameEntity().getName()));
            assertTrue(namedAnswer.getData().getPlayerNameEntity().getPersistent());
            named.setEntity(villager);
            named.setName(null);
            named.setPersistent(false);
            named.setCancelled(true);
            namedAnswer = assertDoesNotThrow(() -> patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(named)));
            assertTrue(namedAnswer.getCancelled());
            assertEquals(villager.getEntityId(), namedAnswer.getData().getPlayerNameEntity().getEntityId());
            assertFalse(namedAnswer.getData().getPlayerNameEntity().hasName(), "a null name clears it");
            assertFalse(namedAnswer.getData().getPlayerNameEntity().getPersistent());

            // Entity.teleport after a portal: EntityPortalExitEvent(entity, from, to, before, after).
            patchbukkit.common.UUID worldUuid = protoUuid(world.getUID());
            var exit = assertInstanceOf(org.bukkit.event.entity.EntityPortalExitEvent.class, createGenericFixEvent(
                patchbukkit.events.Event.newBuilder()
                    .setEntityPortalExit(patchbukkit.events.EntityPortalExitEvent.newBuilder()
                        .setEntityId(pig.getEntityId())
                        .setFromWorldUuid(worldUuid)
                        .setFromPosition(patchbukkit.common.Vec3.newBuilder().setX(0.5).setY(64).setZ(0.5))
                        .setFromYaw(30).setFromPitch(10)
                        .setToWorldUuid(worldUuid)
                        .setToPosition(patchbukkit.common.Vec3.newBuilder().setX(8.5).setY(65).setZ(8.5))
                        .setToYaw(90).setToPitch(10)
                        .setBefore(patchbukkit.common.Vec3.newBuilder().setX(0.25).setZ(-0.5))
                        .setAfter(patchbukkit.common.Vec3.newBuilder().setX(0.25).setZ(-0.5)))));
            assertSame(pig, exit.getEntity());
            assertEquals(new org.bukkit.Location(world, 0.5, 64, 0.5, 30, 10), exit.getFrom());
            assertEquals(new org.bukkit.Location(world, 8.5, 65, 8.5, 90, 10), exit.getTo());
            assertEquals(new org.bukkit.util.Vector(0.25, 0, -0.5), exit.getBefore());
            assertEquals(new org.bukkit.util.Vector(0.25, 0, -0.5), exit.getAfter());
            exit.setTo(new org.bukkit.Location(world, 20.5, 70, 20.5, 45, 0));
            exit.setAfter(new org.bukkit.util.Vector(0, 1, 0));
            var exitAnswer = assertDoesNotThrow(() -> patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(exit)));
            assertFalse(exitAnswer.getCancelled());
            var exitData = exitAnswer.getData().getEntityPortalExit();
            assertEquals(20.5, exitData.getToPosition().getX());
            assertEquals(70, exitData.getToPosition().getY());
            assertEquals(45, exitData.getToYaw());
            assertEquals(world.getUID().toString(), exitData.getToWorldUuid().getValue());
            assertEquals(1, exitData.getAfter().getY());
            assertEquals(0.5, exitData.getFromPosition().getX());
            // A null destination is the cancelled branch of Entity.teleport.
            exit.setTo(null);
            assertTrue(assertDoesNotThrow(() -> patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(exit))).getCancelled());
            // Players override Entity.teleport and never get it.
            assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
                .setEntityPortalExit(patchbukkit.events.EntityPortalExitEvent.newBuilder()
                    .setEntityId(player.getEntityId()).setFromWorldUuid(worldUuid).setToWorldUuid(worldUuid))));
            // Paper never fires EntityRemoveEvent for players.
            assertNull(createGenericFixEvent(patchbukkit.events.Event.newBuilder()
                .setEntityRemove(patchbukkit.events.EntityRemoveEvent.newBuilder()
                    .setEntityId(player.getEntityId()).setCause("PLUGIN"))));
        } finally {
            pig.remove();
            villager.remove();
            warden.remove();
            evoker.remove();
        }
    }

    // ---- fix-events R4-spells: EntitySpellCastEvent of the illusioner (the only other SpellcasterIllager) ----
    @Test
    void illusionerSpellCastEventsAreBuiltLikePaper() throws Exception {
        org.bukkit.World world = Bukkit.getWorld("world");
        assertNotNull(world);
        org.bukkit.Location at = new org.bukkit.Location(world, 0.5, 64, 0.5);
        org.bukkit.entity.Illusioner illusioner = world.spawn(at, org.bukkit.entity.Illusioner.class);
        try {
            // Pumpkin sends Spellcaster.Spell names (CraftSpellcaster.toBukkitSpell keeps the vanilla names).
            for (var spell : new org.bukkit.entity.Spellcaster.Spell[] {
                org.bukkit.entity.Spellcaster.Spell.DISAPPEAR, org.bukkit.entity.Spellcaster.Spell.BLINDNESS }) {
                var event = assertInstanceOf(org.bukkit.event.entity.EntitySpellCastEvent.class, createGenericFixEvent(
                    patchbukkit.events.Event.newBuilder()
                        .setEntitySpellCast(patchbukkit.events.EntitySpellCastEvent.newBuilder()
                            .setEntityId(illusioner.getEntityId()).setSpell(spell.name()))));
                assertSame(illusioner, event.getEntity());
                assertEquals(spell, event.getSpell());
                assertFalse(event.isCancelled());
                assertFalse(patchbukkit.events.FireEventResponse.parseFrom(
                    org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(event)).getCancelled());
                // Paper: a cancel casts nothing (SpellcasterIllager.SpellcasterUseSpellGoal.tick).
                event.setCancelled(true);
                assertTrue(patchbukkit.events.FireEventResponse.parseFrom(
                    org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(event)).getCancelled());
            }
        } finally {
            illusioner.remove();
        }
    }

    // ---- fix-events R2-gateway: Entity.teleport / ServerPlayer.teleport through an end gateway ----
    // The headless server has no Pumpkin world, so no block there has a block entity: the factory's lookup of the
    // gateway (Block.getState() instanceof EndGateway) is checked for its fallback here, and the gateway events
    // themselves are built from a real TheEndGatewayBlockEntity like CraftEndGateway(world, gateway, true).
    @Test
    void endGatewayTeleportsAreThePaperGatewayEvents() {
        org.bukkit.World world = Bukkit.getWorld("world");
        assertNotNull(world);
        org.bukkit.entity.Pig pig = world.spawn(new org.bukkit.Location(world, 3.5, 90, 3.5), org.bukkit.entity.Pig.class);
        java.util.UUID uuid = java.util.UUID.randomUUID();
        VirtualChannelManager.registerPlayer(uuid.toString(), "GatewayTraveller", false, 4713);
        org.bukkit.entity.Player player = Bukkit.getPlayer(uuid);
        assertNotNull(player);
        var gatewayPos = patchbukkit.common.BlockPosition.newBuilder().setX(3).setY(90).setZ(3);
        var blockEntity = new net.minecraft.world.level.block.entity.TheEndGatewayBlockEntity(
            new net.minecraft.core.BlockPos(3, 90, 3), net.minecraft.world.level.block.Blocks.END_GATEWAY.defaultBlockState());
        blockEntity.setExitPosition(new net.minecraft.core.BlockPos(10, 80, 12), true);
        var gateway = new org.bukkit.craftbukkit.block.CraftEndGateway(world, blockEntity, true);
        assertTrue(gateway.isExactTeleport());
        try {
            // No gateway block entity at the position (as when it is gone): Paper's plain events.
            var stale = createGenericFixEvent(patchbukkit.events.Event.newBuilder()
                .setEntityTeleport(patchbukkit.events.EntityTeleportEvent.newBuilder()
                    .setEntityId(pig.getEntityId()).setToPositionX(10.5).setToPositionY(80).setToPositionZ(12.5)
                    .setEndGateway(gatewayPos)));
            assertEquals(org.bukkit.event.entity.EntityTeleportEvent.class, stale.getClass());
            // Without to_yaw/to_pitch getTo() has the entity's own rotation; with them, the transition's
            // (an ender pearl's 0/0, EndGatewayBlock.java:105-128).
            var plain = (org.bukkit.event.entity.EntityTeleportEvent) stale;
            assertEquals(pig.getLocation().getYaw(), plain.getTo().getYaw());
            var turned = (org.bukkit.event.entity.EntityTeleportEvent) createGenericFixEvent(patchbukkit.events.Event.newBuilder()
                .setEntityTeleport(patchbukkit.events.EntityTeleportEvent.newBuilder()
                    .setEntityId(pig.getEntityId()).setToPositionX(10.5).setToPositionY(80).setToPositionZ(12.5)
                    .setToYaw(0).setToPitch(0)));
            assertEquals(0f, turned.getTo().getYaw());
            assertEquals(0f, turned.getTo().getPitch());
            // Entity.java:4064-4068: a listener that only turns getTo() changes the transition; the rotation
            // is written back so Pumpkin can see it.
            org.bukkit.Location turnedTo = turned.getTo().clone();
            turnedTo.setYaw(135);
            turnedTo.setPitch(-20);
            turned.setTo(turnedTo);
            var turnedAnswer = assertDoesNotThrow(() -> patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(turned))).getData().getEntityTeleport();
            assertTrue(turnedAnswer.hasToYaw() && turnedAnswer.hasToPitch());
            assertEquals(135f, turnedAnswer.getToYaw());
            assertEquals(-20f, turnedAnswer.getToPitch());
            assertEquals(10.5, turnedAnswer.getToPositionX());
            patchbukkit.common.UUID worldUuid = protoUuid(world.getUID());
            var staleRide = createGenericFixEvent(patchbukkit.events.Event.newBuilder()
                .setPlayerTeleport(patchbukkit.events.PlayerTeleportEvent.newBuilder()
                    .setPlayerUuid(protoUuid(uuid)).setFromWorldUuid(worldUuid).setToWorldUuid(worldUuid)
                    .setCause("END_GATEWAY").setEndGateway(gatewayPos)));
            assertEquals(org.bukkit.event.player.PlayerTeleportEvent.class, staleRide.getClass());
            assertEquals(org.bukkit.event.player.PlayerTeleportEvent.TeleportCause.END_GATEWAY,
                ((org.bukkit.event.player.PlayerTeleportEvent) staleRide).getCause());

            // Entity.java:4055-4060: EntityTeleportEndGatewayEvent is an EntityTeleportEvent, with its write-back.
            org.bukkit.Location from = pig.getLocation();
            var teleport = new com.destroystokyo.paper.event.entity.EntityTeleportEndGatewayEvent(
                pig, from, new org.bukkit.Location(world, 10.5, 80, 12.5, from.getYaw(), from.getPitch()), gateway);
            assertEquals(10, teleport.getGateway().getExitLocation().getBlockX());
            teleport.setTo(new org.bukkit.Location(world, 1.5, 70, 1.5));
            var answer = assertDoesNotThrow(() -> patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(teleport)));
            assertFalse(answer.getCancelled());
            assertEquals(1.5, answer.getData().getEntityTeleport().getToPositionX());
            assertEquals(70, answer.getData().getEntityTeleport().getToPositionY());
            teleport.setCancelled(true);
            assertTrue(assertDoesNotThrow(() -> patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(teleport))).getCancelled());

            // ServerPlayer.java:1552-1557: PlayerTeleportEndGatewayEvent, cause END_GATEWAY, PlayerTeleportEvent's write-back.
            var playerTeleport = new com.destroystokyo.paper.event.player.PlayerTeleportEndGatewayEvent(player,
                new org.bukkit.Location(world, 3.5, 90, 3.5, 30, 10), new org.bukkit.Location(world, 10.5, 80, 12.5, 30, 10), gateway);
            assertEquals(org.bukkit.event.player.PlayerTeleportEvent.TeleportCause.END_GATEWAY, playerTeleport.getCause());
            playerTeleport.setTo(new org.bukkit.Location(world, 0.5, 100, 0.5, 90, 0));
            var playerAnswer = assertDoesNotThrow(() -> patchbukkit.events.FireEventResponse.parseFrom(
                org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(playerTeleport)));
            assertEquals(100, playerAnswer.getData().getPlayerTeleport().getToY());
            assertEquals(90, playerAnswer.getData().getPlayerTeleport().getToYaw());
            assertEquals(world.getUID().toString(), playerAnswer.getData().getPlayerTeleport().getToWorldUuid().getValue());
        } finally {
            pig.remove();
        }
    }

    // ---- fix-events: TNTPrimeEvent like Paper FireBlock.checkBurnOut ----
    @Test
    @SuppressWarnings("deprecation")
    void tntPrimeCarriesThePrimingBlockAndTheSecondFireEventIsPapersDeprecatedOne() {
        org.bukkit.World world = Bukkit.getWorld("world");
        assertNotNull(world);
        patchbukkit.common.UUID uuid = patchbukkit.common.UUID.newBuilder().setValue(world.getUID().toString()).build();
        var first = assertInstanceOf(org.bukkit.event.block.TNTPrimeEvent.class,
            org.patchbukkit.events.PatchBukkitEventFactory.createEvent(patchbukkit.events.Event.newBuilder()
                .setTntPrime(patchbukkit.events.TNTPrimeEvent.newBuilder().setWorldUuid(uuid)
                    .setBlockX(1).setBlockY(70).setBlockZ(0).setPrimeReason("FIRE")
                    .setPrimingBlock(patchbukkit.common.BlockPosition.newBuilder().setX(0).setY(70).setZ(0)))
                .build()));
        assertEquals(org.bukkit.event.block.TNTPrimeEvent.PrimeCause.FIRE, first.getCause());
        assertNotNull(first.getPrimingBlock());
        assertEquals(0, first.getPrimingBlock().getX());
        assertEquals(70, first.getPrimingBlock().getY());
        assertEquals(1, first.getBlock().getX());
        assertNull(first.getPrimingEntity());

        var second = assertInstanceOf(com.destroystokyo.paper.event.block.TNTPrimeEvent.class,
            org.patchbukkit.events.PatchBukkitEventFactory.createEvent(patchbukkit.events.Event.newBuilder()
                .setTntPrime(patchbukkit.events.TNTPrimeEvent.newBuilder().setWorldUuid(uuid)
                    .setBlockX(1).setBlockY(70).setBlockZ(0).setPrimeReason("FIRE").setLegacyPaperEvent(true))
                .build()));
        assertEquals(com.destroystokyo.paper.event.block.TNTPrimeEvent.PrimeReason.FIRE, second.getReason());
        assertEquals(1, second.getBlock().getX());
        second.setCancelled(true);
        assertTrue(assertDoesNotThrow(() -> patchbukkit.events.FireEventResponse.parseFrom(
            org.patchbukkit.events.PatchBukkitEventFactory.toFireEventResponse(second))).getCancelled());

        var noBlock = assertInstanceOf(org.bukkit.event.block.TNTPrimeEvent.class,
            org.patchbukkit.events.PatchBukkitEventFactory.createEvent(patchbukkit.events.Event.newBuilder()
                .setTntPrime(patchbukkit.events.TNTPrimeEvent.newBuilder().setWorldUuid(uuid)
                    .setBlockX(1).setBlockY(70).setBlockZ(0).setPrimeReason("REDSTONE"))
                .build()));
        assertNull(noBlock.getPrimingBlock());
    }
}
