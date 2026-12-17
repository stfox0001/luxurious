package org.patchbukkit.bootstrap;

import io.papermc.paper.threadedregions.EntityScheduler;
import java.util.ArrayDeque;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.Consumer;
import java.util.logging.Level;
import java.util.logging.Logger;
import net.bytebuddy.asm.Advice;
import net.bytebuddy.matcher.ElementMatchers;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.world.entity.Entity;
import org.bukkit.Location;
import org.bukkit.World;
import org.bukkit.craftbukkit.CraftServer;
import org.bukkit.plugin.Plugin;
import patchbukkit.bridge.NativeBridgeFfi;
import patchbukkit.folia.EntityScheduleRequest;
import patchbukkit.folia.FoliaResponse;
import patchbukkit.folia.OwnedAreaRequest;
import patchbukkit.folia.OwnedEntityRequest;
import patchbukkit.folia.RegionScheduleRequest;

/**
 * Folia API phase 2 (Luxurious regions mode, impl_folia2.md). Pumpkin's regions run the tasks of
 * the region and entity schedulers: a task is kept here under an id, Pumpkin queues the id at the
 * region that owns the chunk or the entity and hands it back through the export {@code handle-task}
 * ({@link #runTask}) at that region's tick start, as a core root (the thread holds the main token
 * and Bukkit's primary lock). Pumpkin decides when an entity is gone: it then hands back the retired
 * task instead, so exactly one of the two runs, on the region that had the entity last.
 * {@code isOwnedByCurrentRegion} asks Pumpkin which region runs the current code. In {@code global}
 * mode (no regions) Pumpkin says so and everything stays as before: the region scheduler runs on the
 * global scheduler, entity tasks on Paper's entity schedulers.
 */
public final class FoliaBridge {

    private static final Logger LOGGER = Logger.getLogger("PatchBukkit");

    /** {@link #runTask} modes (the Rust side's {@code run_folia_task_direct}). */
    public static final int RUN = 0;
    /** The primary lock is not available now (plugins are being enabled or disabled): queue it again. */
    public static final int REQUEUE = 1;
    /** Pumpkin dropped the task without running it (its world went away): forget it. */
    public static final int RELEASE = 2;

    /** What Pumpkin answers. */
    public enum Answer {
        /** The bridge is not up (yet): use the fallback, learn nothing. */
        UNAVAILABLE,
        /**
         * Without regions. For a schedule: the server runs {@code global}, so the fallback is used from
         * now on. For an ownership question: Paper's own answer stands (a world without regions).
         */
        NO_REGIONS,
        /** Queued, or owned. */
        YES,
        /** Not owned; for a schedule: not queued (a world without regions, no such live entity). */
        NO
    }

    public interface Host {
        Answer regionSchedule(UUID world, int chunkX, int chunkZ, int taskId, long delayTicks);

        Answer entitySchedule(UUID entity, int taskId, int retiredTaskId, long delayTicks);

        Answer ownsArea(UUID world, int minChunkX, int minChunkZ, int maxChunkX, int maxChunkZ);

        Answer ownsEntity(UUID entity);
    }

    /** Pumpkin through the native bridge. */
    static final class NativeHost implements Host {
        private static Answer answer(FoliaResponse response) {
            if (response == null) return Answer.UNAVAILABLE;
            if (!response.getRegions()) return Answer.NO_REGIONS;
            return response.getAccepted() ? Answer.YES : Answer.NO;
        }

        @Override
        public Answer regionSchedule(UUID world, int chunkX, int chunkZ, int taskId, long delayTicks) {
            return answer(NativeBridgeFfi.regionSchedule(RegionScheduleRequest.newBuilder()
                .setWorldMost(world.getMostSignificantBits())
                .setWorldLeast(world.getLeastSignificantBits())
                .setChunkX(chunkX)
                .setChunkZ(chunkZ)
                .setTaskId(taskId)
                .setDelayTicks(delayTicks)
                .build()));
        }

        @Override
        public Answer entitySchedule(UUID entity, int taskId, int retiredTaskId, long delayTicks) {
            return answer(NativeBridgeFfi.entitySchedule(EntityScheduleRequest.newBuilder()
                .setEntityMost(entity.getMostSignificantBits())
                .setEntityLeast(entity.getLeastSignificantBits())
                .setTaskId(taskId)
                .setRetiredTaskId(retiredTaskId)
                .setDelayTicks(delayTicks)
                .build()));
        }

        @Override
        public Answer ownsArea(UUID world, int minChunkX, int minChunkZ, int maxChunkX, int maxChunkZ) {
            return answer(NativeBridgeFfi.isOwnedByCurrentRegion(OwnedAreaRequest.newBuilder()
                .setWorldMost(world.getMostSignificantBits())
                .setWorldLeast(world.getLeastSignificantBits())
                .setMinChunkX(minChunkX)
                .setMinChunkZ(minChunkZ)
                .setMaxChunkX(maxChunkX)
                .setMaxChunkZ(maxChunkZ)
                .build()));
        }

        @Override
        public Answer ownsEntity(UUID entity) {
            return answer(NativeBridgeFfi.isEntityOwnedByCurrentRegion(OwnedEntityRequest.newBuilder()
                .setEntityMost(entity.getMostSignificantBits())
                .setEntityLeast(entity.getLeastSignificantBits())
                .build()));
        }
    }

    private static final int MODE_UNKNOWN = 0;
    private static final int MODE_GLOBAL = 1;
    private static final int MODE_REGIONS = 2;

    private static volatile Host host = new NativeHost();
    /** Learned from Pumpkin's schedule answers (server-wide); it does not change while the server runs. */
    private static volatile int mode = MODE_UNKNOWN;
    private static final AtomicBoolean WARNED = new AtomicBoolean();

    /** Queues a task again with the host; false: it could not (the task is dropped). */
    @FunctionalInterface
    interface Requeue {
        boolean requeue(int id);
    }

    /** A task Pumpkin holds the id of. {@code plugin} may be null (entity tasks: Paper checks the plugin). */
    record Task(Plugin plugin, Runnable run, Requeue requeue) {}

    private static final AtomicInteger NEXT_ID = new AtomicInteger();
    private static final Map<Integer, Task> TASKS = new ConcurrentHashMap<>();
    private static final AtomicInteger REGISTERED = new AtomicInteger();
    /** Retired callbacks of players whose mirror is still in the world: they run when Paper retires it. */
    private static final Map<EntityScheduler, List<HeldTask>> PLAYER_RETIRED = new ConcurrentHashMap<>();
    /** Retired callbacks that came while the primary lock was not available: they run with the next task. */
    private static final ArrayDeque<HeldTask> DEFERRED_RETIRED = new ArrayDeque<>();

    private FoliaBridge() {}

    /** Tests: talk to {@code replacement} (null: Pumpkin again) and forget what was learned. */
    public static void useHost(Host replacement) {
        host = replacement == null ? new NativeHost() : replacement;
        mode = MODE_UNKNOWN;
        TASKS.clear();
        PLAYER_RETIRED.clear();
        synchronized (DEFERRED_RETIRED) {
            DEFERRED_RETIRED.clear();
        }
    }

    static Host host() {
        return host;
    }

    /** The server runs without regions: skip Pumpkin. */
    static boolean isGlobal() {
        return mode == MODE_GLOBAL;
    }

    /** A schedule answer tells whether the server runs regions at all. */
    static Answer learnSchedule(Answer answer) {
        switch (answer) {
            case NO_REGIONS -> mode = MODE_GLOBAL;
            case YES, NO -> mode = MODE_REGIONS;
            default -> {
                if (mode == MODE_REGIONS && WARNED.compareAndSet(false, true)) {
                    LOGGER.warning("[PatchBukkit] Luxurious' region scheduler did not answer; a Folia task fell back to the global scheduler");
                }
            }
        }
        return answer;
    }

    /** A new task id (1 .. 2^31-1; 0 means none). */
    static int register(Plugin plugin, Runnable run, Requeue requeue) {
        if ((REGISTERED.incrementAndGet() & 4095) == 0) {
            // Tasks of disabled plugins that Pumpkin dropped (it does not call a disabled plugin).
            TASKS.values().removeIf(task -> task.plugin() != null && !task.plugin().isEnabled());
        }
        Task task = new Task(plugin, run, requeue);
        int id;
        do {
            id = NEXT_ID.incrementAndGet() & Integer.MAX_VALUE;
        } while (id == 0 || TASKS.putIfAbsent(id, task) != null);
        return id;
    }

    static void forget(int id) {
        TASKS.remove(id);
    }

    /** How many tasks wait for Pumpkin (tests). */
    public static int pending() {
        return TASKS.size();
    }

    /** Tests: {@link #runTask(int, int)} with {@link #RUN}. */
    public static void runTask(int id) {
        runTask(id, RUN);
    }

    /** Pumpkin hands task {@code id} back (the export {@code handle-task}); unknown ids are ignored. */
    public static void runTask(int id, int mode) {
        switch (mode) {
            case RELEASE -> {
                Task task = TASKS.remove(id);
                if (task != null && task.run() instanceof HeldRun held) held.task().forgetBoth();
            }
            case REQUEUE -> {
                Task task = TASKS.get(id);
                if (task == null) return;
                boolean queued;
                try {
                    queued = task.requeue().requeue(id);
                } catch (Throwable throwable) {
                    queued = false;
                }
                if (!queued) {
                    TASKS.remove(id);
                    LOGGER.warning("[PatchBukkit] A Folia task was dropped: the plugins were not ready and it could not wait");
                }
            }
            default -> {
                Task task = TASKS.remove(id);
                Boolean prev = HeadlessPaperServer.enterPrimaryThread();
                try {
                    runDeferredRetired();
                    if (task != null) task.run().run();
                } catch (Throwable throwable) {
                    LOGGER.log(Level.WARNING, "[PatchBukkit] A region task failed", throwable);
                } finally {
                    HeadlessPaperServer.restoreThreadState(prev);
                }
            }
        }
    }

    private static void runDeferredRetired() {
        while (true) {
            HeldTask held;
            synchronized (DEFERRED_RETIRED) {
                held = DEFERRED_RETIRED.poll();
            }
            if (held == null) return;
            held.runRetiredNow(false);
        }
    }

    public static void patch() {
        BridgePatcher.register(
            CraftServer.class,
            "FoliaBridge",
            builder -> builder
                .visit(Advice.to(RegionSchedulerAdvice.class).on(
                    ElementMatchers.named("getRegionScheduler").and(ElementMatchers.takesNoArguments())
                ))
                .visit(Advice.to(OwnedAdvice.class).on(ElementMatchers.named("isOwnedByCurrentRegion")))
        );
        BridgePatcher.register(
            EntityScheduler.class,
            "FoliaBridge",
            builder -> builder
                .visit(Advice.to(EntityScheduleAdvice.class).on(
                    ElementMatchers.named("schedule").and(ElementMatchers.takesArguments(3))
                ))
                .visit(Advice.to(RetireAdvice.class).on(
                    ElementMatchers.named("retire").and(ElementMatchers.takesNoArguments())
                ))
        );
    }

    public static class RegionSchedulerAdvice {
        @Advice.OnMethodExit
        public static void onExit(
            @Advice.Return(readOnly = false, typing = net.bytebuddy.implementation.bytecode.assign.Assigner.Typing.DYNAMIC)
            Object scheduler
        ) {
            scheduler = LuxuriousRegionScheduler.INSTANCE;
        }
    }

    public static class OwnedAdvice {
        @Advice.OnMethodExit
        public static void onExit(
            @Advice.AllArguments Object[] args,
            @Advice.Return(readOnly = false) boolean owned
        ) {
            int answer = FoliaBridge.owned(args);
            if (answer != 0) {
                owned = answer == 1;
            }
        }
    }

    public static class EntityScheduleAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static int onEnter(
            @Advice.This EntityScheduler scheduler,
            @Advice.Argument(0) Consumer<?> run,
            @Advice.Argument(1) Consumer<?> retired,
            @Advice.Argument(2) long delay
        ) {
            return FoliaBridge.scheduleEntity(scheduler, run, retired, delay);
        }

        @Advice.OnMethodExit
        public static void onExit(@Advice.Enter int routed, @Advice.Return(readOnly = false) boolean scheduled) {
            if (routed != 0) {
                scheduled = routed == 1;
            }
        }
    }

    public static class RetireAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This EntityScheduler scheduler) {
            FoliaBridge.playerRetired(scheduler);
        }
    }

    /**
     * Folia's {@code isOwnedByCurrentRegion}: 0 keeps Paper's answer (no regions there), 1 owned, 2 not.
     * In regions mode a failed question counts as not owned: the plugin then schedules to the region,
     * which is always safe.
     */
    public static int owned(Object[] args) {
        if (isGlobal() || args == null || args.length == 0) return 0;
        Answer answer;
        try {
            answer = ownedAnswer(args);
        } catch (Throwable throwable) {
            LOGGER.log(Level.FINE, "[PatchBukkit] isOwnedByCurrentRegion failed", throwable);
            answer = Answer.UNAVAILABLE;
        }
        return switch (answer) {
            case YES -> 1;
            case NO -> 2;
            case NO_REGIONS -> 0;
            case UNAVAILABLE -> mode == MODE_REGIONS ? 2 : 0;
        };
    }

    private static Answer ownedAnswer(Object[] args) {
        Object first = args[0];
        if (first instanceof org.bukkit.entity.Entity entity) {
            return host.ownsEntity(entity.getUniqueId());
        }
        World world;
        int chunkX;
        int chunkZ;
        int radius = 0;
        if (first instanceof Location location) {
            world = location.getWorld();
            chunkX = location.getBlockX() >> 4;
            chunkZ = location.getBlockZ() >> 4;
            if (args.length == 2) radius = (Integer) args[1];
        } else if (first instanceof World w && args.length >= 2 && args[1] instanceof io.papermc.paper.math.Position position) {
            world = w;
            chunkX = position.blockX() >> 4;
            chunkZ = position.blockZ() >> 4;
            if (args.length == 3) radius = (Integer) args[2];
        } else if (first instanceof World w && args.length == 5) {
            return area(w, (Integer) args[1], (Integer) args[2], (Integer) args[3], (Integer) args[4]);
        } else if (first instanceof World w && args.length >= 3) {
            world = w;
            chunkX = (Integer) args[1];
            chunkZ = (Integer) args[2];
            if (args.length == 4) radius = (Integer) args[3];
        } else {
            return Answer.NO_REGIONS;
        }
        return area(world, chunkX - radius, chunkZ - radius, chunkX + radius, chunkZ + radius);
    }

    private static Answer area(World world, int minChunkX, int minChunkZ, int maxChunkX, int maxChunkZ) {
        if (world == null) return Answer.NO_REGIONS;
        return host.ownsArea(world.getUID(), minChunkX, minChunkZ, maxChunkX, maxChunkZ);
    }

    /** The run side of a {@link HeldTask} in {@link #TASKS}, so a release finds the pair. */
    record HeldRun(HeldTask task, boolean retired) implements Runnable {
        @Override
        public void run() {
            if (retired) {
                task.runRetired();
            } else {
                task.runTask();
            }
        }
    }

    /** An entity task that Pumpkin holds: the task or, if Pumpkin removes the entity first, its retired task. */
    static final class HeldTask {
        final EntityScheduler scheduler;
        final Consumer<?> run;
        final Consumer<?> retired;
        final AtomicBoolean claimed = new AtomicBoolean();
        int taskId;
        int retiredId;

        HeldTask(EntityScheduler scheduler, Consumer<?> run, Consumer<?> retired) {
            this.scheduler = scheduler;
            this.run = run;
            this.retired = retired;
        }

        void forgetBoth() {
            forget(taskId);
            if (retiredId != 0) forget(retiredId);
        }

        /** Exactly one of the two callbacks: the first claim wins. */
        private boolean claim() {
            if (!claimed.compareAndSet(false, true)) return false;
            forgetBoth();
            return true;
        }

        boolean requeueRun(int id) {
            if (host.entitySchedule(scheduler.entity.getUniqueId(), taskId, retiredId, 1L) == Answer.YES) {
                return true;
            }
            // Pumpkin has the entity no more: the retired task runs with the next task that runs.
            return requeueRetired(id);
        }

        boolean requeueRetired(int id) {
            // Pumpkin has the entity no more: the retired task runs with the next task that runs.
            synchronized (DEFERRED_RETIRED) {
                DEFERRED_RETIRED.add(this);
            }
            return true;
        }

        @SuppressWarnings("unchecked")
        void runTask() {
            if (!claim()) return;
            // Paper's FoliaEntityScheduler decides itself: a removed mirror runs the retired task.
            ((Consumer<Entity>) run).accept(scheduler.entity.getHandleRaw());
        }

        void runRetired() {
            if (claimed.get()) return;
            runRetiredNow(false);
        }

        /** {@code paperRetired}: Paper retired the mirror's scheduler (a player left), so it runs now. */
        @SuppressWarnings("unchecked")
        void runRetiredNow(boolean paperRetired) {
            Entity handle = scheduler.entity.getHandleRaw();
            if (!handle.isRemoved() && !paperRetired) {
                if (handle instanceof ServerPlayer) {
                    // The player's mirror leaves with Paper's quit handling, which retires its scheduler.
                    PLAYER_RETIRED.computeIfAbsent(scheduler, key -> new CopyOnWriteArrayList<>()).add(this);
                    return;
                }
                // Pumpkin removed the entity before this server's mirror heard of it: remove the
                // mirror (Paper retires its own scheduler; that runs Paper's own tasks of it).
                EntityBridge.removeMirror(handle, Entity.RemovalReason.DISCARDED);
            }
            if (claim() && retired != null) {
                ((Consumer<Entity>) retired).accept(handle);
            }
        }
    }

    /**
     * Paper's {@code EntityScheduler.schedule}: 0 lets Paper keep the task (no regions, an entity Pumpkin
     * does not have, a retired scheduler), 1 Pumpkin holds it.
     */
    public static int scheduleEntity(EntityScheduler scheduler, Consumer<?> run, Consumer<?> retired, long delay) {
        if (isGlobal() || run == null || scheduler.isRetired()) return 0;
        UUID id = scheduler.entity.getUniqueId();
        HeldTask held = new HeldTask(scheduler, run, retired);
        held.taskId = register(null, new HeldRun(held, false), held::requeueRun);
        held.retiredId = retired == null ? 0 : register(null, new HeldRun(held, true), held::requeueRetired);
        Answer answer;
        try {
            answer = learnSchedule(host.entitySchedule(id, held.taskId, held.retiredId, Math.max(1L, delay)));
        } catch (Throwable throwable) {
            LOGGER.log(Level.FINE, "[PatchBukkit] An entity task fell back to Paper's scheduler", throwable);
            answer = learnSchedule(Answer.UNAVAILABLE);
        }
        if (answer != Answer.YES) {
            held.forgetBoth();
            return 0;
        }
        return 1;
    }

    /** After Paper's {@code EntityScheduler.retire}: the retired callbacks of a leaving player that Pumpkin already retired. */
    public static void playerRetired(EntityScheduler scheduler) {
        List<HeldTask> held = PLAYER_RETIRED.remove(scheduler);
        if (held == null) return;
        for (HeldTask task : held) {
            task.runRetiredNow(true);
        }
    }
}
