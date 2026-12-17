package org.patchbukkit.bootstrap;

import io.papermc.paper.threadedregions.scheduler.FallbackRegionScheduler;
import io.papermc.paper.threadedregions.scheduler.RegionScheduler;
import io.papermc.paper.threadedregions.scheduler.ScheduledTask;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.VarHandle;
import java.util.Objects;
import java.util.function.Consumer;
import java.util.logging.Level;
import org.bukkit.World;
import org.bukkit.plugin.IllegalPluginAccessException;
import org.bukkit.plugin.Plugin;

/**
 * Folia's {@code FoliaRegionScheduler} on Pumpkin's regions (impl_folia2.md): the region that owns
 * the chunk runs the task at its tick start; Pumpkin counts the delay in that region's ticks, as
 * Folia does (a task scheduled by the owning region before its location phase counts from the
 * current tick, one scheduled elsewhere waits for the owner's next drain). Without regions (global
 * mode, a world without regions) Paper's {@link FallbackRegionScheduler} runs it on the global
 * region scheduler, as before.
 */
public final class LuxuriousRegionScheduler implements RegionScheduler {

    public static final LuxuriousRegionScheduler INSTANCE = new LuxuriousRegionScheduler();

    private static final FallbackRegionScheduler FALLBACK = new FallbackRegionScheduler();

    private LuxuriousRegionScheduler() {}

    private static Runnable wrap(Plugin plugin, World world, int chunkX, int chunkZ, Runnable run) {
        return () -> {
            try {
                run.run();
            } catch (Throwable throwable) {
                plugin.getLogger().log(Level.WARNING, "Location task for " + plugin.getDescription().getFullName()
                    + " in world " + world + " at " + chunkX + ", " + chunkZ + " generated an exception", throwable);
            }
        };
    }

    /**
     * Hands {@code task} to the region of its chunk; {@code false}: no regions there (the server runs
     * {@code global}, the world has none, or the bridge did not answer), the caller falls back.
     */
    private static boolean queue(Plugin plugin, World world, int chunkX, int chunkZ, Runnable task, long delayTicks) {
        if (world == null || FoliaBridge.isGlobal()) return false;
        java.util.UUID worldId = world.getUID();
        // Not ready for it (plugins being enabled or disabled): the next drain (execute) or the
        // next location phase takes it.
        long again = delayTicks == 0 ? 0L : 1L;
        int id = FoliaBridge.register(plugin, task, taskId ->
            FoliaBridge.host().regionSchedule(worldId, chunkX, chunkZ, taskId, again) == FoliaBridge.Answer.YES);
        FoliaBridge.Answer answer;
        try {
            answer = FoliaBridge.learnSchedule(FoliaBridge.host().regionSchedule(worldId, chunkX, chunkZ, id, delayTicks));
        } catch (Throwable throwable) {
            answer = FoliaBridge.learnSchedule(FoliaBridge.Answer.UNAVAILABLE);
        }
        if (answer != FoliaBridge.Answer.YES) {
            FoliaBridge.forget(id);
            return false;
        }
        return true;
    }

    @Override
    public void execute(Plugin plugin, World world, int chunkX, int chunkZ, Runnable run) {
        Objects.requireNonNull(plugin, "Plugin may not be null");
        Objects.requireNonNull(world, "World may not be null");
        Objects.requireNonNull(run, "Runnable may not be null");
        if (!queue(plugin, world, chunkX, chunkZ, wrap(plugin, world, chunkX, chunkZ, run), 0L)) {
            FALLBACK.execute(plugin, world, chunkX, chunkZ, run);
        }
    }

    @Override
    public ScheduledTask run(Plugin plugin, World world, int chunkX, int chunkZ, Consumer<ScheduledTask> task) {
        return this.runDelayed(plugin, world, chunkX, chunkZ, task, 1);
    }

    @Override
    public ScheduledTask runDelayed(Plugin plugin, World world, int chunkX, int chunkZ,
                                    Consumer<ScheduledTask> task, long delayTicks) {
        Objects.requireNonNull(plugin, "Plugin may not be null");
        Objects.requireNonNull(world, "World may not be null");
        Objects.requireNonNull(task, "Task may not be null");
        if (delayTicks <= 0) {
            throw new IllegalArgumentException("Delay ticks may not be <= 0");
        }
        if (!plugin.isEnabled()) {
            throw new IllegalPluginAccessException("Plugin attempted to register task while disabled");
        }
        LocationScheduledTask ret = new LocationScheduledTask(plugin, world, chunkX, chunkZ, -1, task);
        if (!ret.queue(delayTicks)) {
            return FALLBACK.runDelayed(plugin, world, chunkX, chunkZ, task, delayTicks);
        }
        if (!plugin.isEnabled()) {
            ret.cancel();
        }
        return ret;
    }

    @Override
    public ScheduledTask runAtFixedRate(Plugin plugin, World world, int chunkX, int chunkZ,
                                        Consumer<ScheduledTask> task, long initialDelayTicks, long periodTicks) {
        Objects.requireNonNull(plugin, "Plugin may not be null");
        Objects.requireNonNull(world, "World may not be null");
        Objects.requireNonNull(task, "Task may not be null");
        if (initialDelayTicks <= 0) {
            throw new IllegalArgumentException("Initial delay ticks may not be <= 0");
        }
        if (periodTicks <= 0) {
            throw new IllegalArgumentException("Period ticks may not be <= 0");
        }
        if (!plugin.isEnabled()) {
            throw new IllegalPluginAccessException("Plugin attempted to register task while disabled");
        }
        LocationScheduledTask ret = new LocationScheduledTask(plugin, world, chunkX, chunkZ, periodTicks, task);
        if (!ret.queue(initialDelayTicks)) {
            return FALLBACK.runAtFixedRate(plugin, world, chunkX, chunkZ, task, initialDelayTicks, periodTicks);
        }
        if (!plugin.isEnabled()) {
            ret.cancel();
        }
        return ret;
    }

    /** Folia's {@code FoliaRegionScheduler.LocationScheduledTask}, queued at Pumpkin's region. */
    private static final class LocationScheduledTask implements ScheduledTask, Runnable {

        private static final int STATE_IDLE                = 0;
        private static final int STATE_EXECUTING           = 1;
        private static final int STATE_EXECUTING_CANCELLED = 2;
        private static final int STATE_FINISHED            = 3;
        private static final int STATE_CANCELLED           = 4;

        private static final VarHandle STATE_HANDLE;

        static {
            try {
                STATE_HANDLE = MethodHandles.lookup().findVarHandle(LocationScheduledTask.class, "state", int.class);
            } catch (ReflectiveOperationException exception) {
                throw new ExceptionInInitializerError(exception);
            }
        }

        private final Plugin plugin;
        private final int chunkX;
        private final int chunkZ;
        private final long repeatDelay;
        private World world;
        private Consumer<ScheduledTask> run;
        private volatile int state;

        private LocationScheduledTask(Plugin plugin, World world, int chunkX, int chunkZ,
                                      long repeatDelay, Consumer<ScheduledTask> run) {
            this.plugin = plugin;
            this.world = world;
            this.chunkX = chunkX;
            this.chunkZ = chunkZ;
            this.repeatDelay = repeatDelay;
            this.run = run;
        }

        private boolean queue(long delayTicks) {
            return LuxuriousRegionScheduler.queue(this.plugin, this.world, this.chunkX, this.chunkZ, this, delayTicks);
        }

        private int compareAndExchangeStateVolatile(int expect, int update) {
            return (int) STATE_HANDLE.compareAndExchange(this, expect, update);
        }

        @Override
        public void run() {
            if (!this.plugin.isEnabled()) {
                return;
            }
            boolean repeating = this.isRepeatingTask();
            if (STATE_IDLE != this.compareAndExchangeStateVolatile(STATE_IDLE, STATE_EXECUTING)) {
                return;
            }
            try {
                this.run.accept(this);
            } catch (Throwable throwable) {
                this.plugin.getLogger().log(Level.WARNING, "Location task for " + this.plugin.getDescription().getFullName()
                    + " in world " + world + " at " + chunkX + ", " + chunkZ + " generated an exception", throwable);
            } finally {
                boolean reschedule = false;
                if (!repeating) {
                    this.state = STATE_FINISHED;
                } else if (!this.plugin.isEnabled()) {
                    this.state = STATE_CANCELLED;
                } else if (STATE_EXECUTING == this.compareAndExchangeStateVolatile(STATE_EXECUTING, STATE_IDLE)) {
                    reschedule = true;
                }
                if (!reschedule) {
                    this.run = null;
                    this.world = null;
                } else if (!this.queue(this.repeatDelay)) {
                    // The world lost its regions or is gone (Folia: the task is dropped).
                    this.state = STATE_CANCELLED;
                    this.run = null;
                    this.world = null;
                }
            }
        }

        @Override
        public Plugin getOwningPlugin() {
            return this.plugin;
        }

        @Override
        public boolean isRepeatingTask() {
            return this.repeatDelay > 0;
        }

        @Override
        public CancelledState cancel() {
            for (int curr = this.state;;) {
                switch (curr) {
                    case STATE_IDLE: {
                        if (STATE_IDLE == (curr = this.compareAndExchangeStateVolatile(STATE_IDLE, STATE_CANCELLED))) {
                            this.run = null;
                            this.world = null;
                            return CancelledState.CANCELLED_BY_CALLER;
                        }
                        continue;
                    }
                    case STATE_EXECUTING: {
                        if (!this.isRepeatingTask()) {
                            return CancelledState.RUNNING;
                        }
                        if (STATE_EXECUTING == (curr = this.compareAndExchangeStateVolatile(STATE_EXECUTING, STATE_EXECUTING_CANCELLED))) {
                            return CancelledState.NEXT_RUNS_CANCELLED;
                        }
                        continue;
                    }
                    case STATE_EXECUTING_CANCELLED:
                        return CancelledState.NEXT_RUNS_CANCELLED_ALREADY;
                    case STATE_FINISHED:
                        return CancelledState.ALREADY_EXECUTED;
                    case STATE_CANCELLED:
                        return CancelledState.CANCELLED_ALREADY;
                    default:
                        throw new IllegalStateException("Unknown state: " + curr);
                }
            }
        }

        @Override
        public ExecutionState getExecutionState() {
            int current = this.state;
            return switch (current) {
                case STATE_IDLE -> ExecutionState.IDLE;
                case STATE_EXECUTING -> ExecutionState.RUNNING;
                case STATE_EXECUTING_CANCELLED -> ExecutionState.CANCELLED_RUNNING;
                case STATE_FINISHED -> ExecutionState.FINISHED;
                case STATE_CANCELLED -> ExecutionState.CANCELLED;
                default -> throw new IllegalStateException("Unknown state: " + current);
            };
        }
    }
}
