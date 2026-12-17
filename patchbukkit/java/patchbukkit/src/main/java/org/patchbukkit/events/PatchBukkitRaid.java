package org.patchbukkit.events;

import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.UUID;

import com.google.common.base.Preconditions;
import org.bukkit.Location;
import org.bukkit.Raid;
import org.bukkit.World;
import org.bukkit.boss.BossBar;
import org.bukkit.entity.Entity;
import org.bukkit.entity.Raider;
import org.bukkit.persistence.PersistentDataContainer;
import org.jetbrains.annotations.NotNull;
import org.jetbrains.annotations.Nullable;
import patchbukkit.events.RaidInfo;

/**
 * Bukkit's {@link Raid} for a raid event, filled from what Pumpkin sent when the event fired
 * (Paper's {@code CraftRaid} reads the live raid). The setters check their arguments like
 * Paper's and change only this object: Pumpkin's raid does not see them.
 */
public final class PatchBukkitRaid implements Raid {
    /** Vanilla {@code Raid.getMaxRaidOmenLevel()}. */
    private static final int MAX_RAID_OMEN_LEVEL = 5;

    private final World world;
    private final int id;
    private final int x;
    private final int y;
    private final int z;
    private final boolean started;
    private final long activeTicks;
    private int badOmenLevel;
    private final RaidStatus status;
    private final int spawnedGroups;
    private int totalWaves;
    private final float totalHealth;
    private final Set<UUID> heroes;
    private final List<UUID> raiders;
    private @Nullable BossBar bossBar;
    private @Nullable PersistentDataContainer pdc;

    public PatchBukkitRaid(@Nullable World world, @NotNull RaidInfo info) {
        this.world = world;
        this.id = info.getId();
        this.x = info.getCenterX();
        this.y = info.getCenterY();
        this.z = info.getCenterZ();
        this.started = info.getStarted();
        this.activeTicks = info.getActiveTicks();
        this.badOmenLevel = info.getBadOmenLevel();
        this.status = parseStatus(info.getStatus());
        this.spawnedGroups = info.getSpawnedGroups();
        this.totalWaves = info.getTotalWaves();
        this.totalHealth = info.getTotalHealth();
        Set<UUID> heroSet = new LinkedHashSet<>();
        for (var u : info.getHeroesList()) {
            UUID parsed = parseUuid(u.getValue());
            if (parsed != null) heroSet.add(parsed);
        }
        this.heroes = Collections.unmodifiableSet(heroSet);
        List<UUID> raiderList = new ArrayList<>();
        for (var u : info.getRaidersList()) {
            UUID parsed = parseUuid(u.getValue());
            if (parsed != null) raiderList.add(parsed);
        }
        this.raiders = List.copyOf(raiderList);
    }

    private static RaidStatus parseStatus(String raw) {
        try {
            return raw == null || raw.isEmpty() ? RaidStatus.ONGOING : RaidStatus.valueOf(raw.toUpperCase(Locale.ROOT));
        } catch (IllegalArgumentException e) {
            return RaidStatus.ONGOING;
        }
    }

    private static @Nullable UUID parseUuid(String raw) {
        try {
            return UUID.fromString(raw);
        } catch (IllegalArgumentException e) {
            return null;
        }
    }

    @Override
    public boolean isStarted() {
        return this.started;
    }

    @Override
    public long getActiveTicks() {
        return this.activeTicks;
    }

    @Override
    public int getBadOmenLevel() {
        return this.badOmenLevel;
    }

    @Override
    public void setBadOmenLevel(int badOmenLevel) {
        Preconditions.checkArgument(
            0 <= badOmenLevel && badOmenLevel <= MAX_RAID_OMEN_LEVEL,
            "Bad Omen level must be between 0 and %s", MAX_RAID_OMEN_LEVEL
        );
        this.badOmenLevel = badOmenLevel;
    }

    /** Like {@code CraftLocation.toBukkit(BlockPos, level)}: the block corner, no yaw/pitch. */
    @Override
    public @NotNull Location getLocation() {
        return new Location(this.world, this.x, this.y, this.z);
    }

    @Override
    public @NotNull RaidStatus getStatus() {
        return this.status;
    }

    @Override
    public int getSpawnedGroups() {
        return this.spawnedGroups;
    }

    @Override
    public int getTotalGroups() {
        return this.totalWaves + (this.badOmenLevel > 1 ? 1 : 0);
    }

    @Override
    public int getTotalWaves() {
        return this.totalWaves;
    }

    @Override
    public void setTotalWaves(int waves) {
        Preconditions.checkArgument(waves > 0, "Total waves must be greater than 0");
        Preconditions.checkArgument(waves <= 7, "Total waves must not be greater than 7");
        Preconditions.checkArgument(
            waves >= this.getSpawnedGroups(),
            "Total waves must be greater than or equal to the current spawned groups (%s)", this.getSpawnedGroups()
        );
        this.totalWaves = waves;
    }

    @Override
    public float getTotalHealth() {
        return this.totalHealth;
    }

    @Override
    public @NotNull Set<UUID> getHeroes() {
        return this.heroes;
    }

    @Override
    public @NotNull List<Raider> getRaiders() {
        List<Raider> out = new ArrayList<>();
        for (UUID uuid : this.raiders) {
            Entity entity = PatchBukkitEventFactory.getEntityByUuid(uuid.toString());
            if (entity instanceof Raider raider) out.add(raider);
        }
        return List.copyOf(out);
    }

    @Override
    public int getId() {
        return this.id;
    }

    /** A bar like the raid's (red, ten notches); it shows to no one. */
    @Override
    public @NotNull BossBar getBossBar() {
        if (this.bossBar == null) {
            this.bossBar = new org.bukkit.craftbukkit.boss.CraftBossBar(new net.minecraft.server.level.ServerBossEvent(
                UUID.randomUUID(),
                net.minecraft.network.chat.Component.translatable("event.minecraft.raid"),
                net.minecraft.world.BossEvent.BossBarColor.RED,
                net.minecraft.world.BossEvent.BossBarOverlay.NOTCHED_10
            ));
        }
        return this.bossBar;
    }

    @Override
    public @NotNull PersistentDataContainer getPersistentDataContainer() {
        if (this.pdc == null) {
            this.pdc = new org.bukkit.craftbukkit.persistence.CraftPersistentDataContainer(
                new org.bukkit.craftbukkit.persistence.CraftPersistentDataTypeRegistry()
            );
        }
        return this.pdc;
    }
}
