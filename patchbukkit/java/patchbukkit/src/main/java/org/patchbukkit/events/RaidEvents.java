package org.patchbukkit.events;

import java.util.ArrayList;
import java.util.List;
import java.util.Locale;

import org.bukkit.Bukkit;
import org.bukkit.World;
import org.bukkit.entity.Player;
import org.bukkit.entity.Raider;
import org.bukkit.event.raid.RaidFinishEvent;
import org.bukkit.event.raid.RaidSpawnWaveEvent;
import org.bukkit.event.raid.RaidStopEvent;
import org.bukkit.event.raid.RaidTriggerEvent;
import org.jetbrains.annotations.Nullable;
import patchbukkit.events.RaidInfo;

/** Paper's raid events ({@code CraftEventFactory.callRaid*Event}) from what Pumpkin sent. */
final class RaidEvents {
    private RaidEvents() {}

    /** The event's world; null for a world that is not known (no default-world fallback). */
    private static @Nullable World world(patchbukkit.common.UUID uuid) {
        if (uuid == null || uuid.getValue().isEmpty()) {
            return Bukkit.getWorlds().isEmpty() ? null : Bukkit.getWorlds().get(0);
        }
        return PatchBukkitEventFactory.getWorld(uuid.getValue());
    }

    /** Pumpkin's raid, or for an event without one a raid with id -1 at {@code fallback}. */
    private static PatchBukkitRaid raid(World world, boolean hasRaid, RaidInfo info, int x, int y, int z) {
        if (hasRaid) return new PatchBukkitRaid(world, info);
        return new PatchBukkitRaid(world, RaidInfo.newBuilder().setId(-1).setCenterX(x).setCenterY(y).setCenterZ(z).build());
    }

    static @Nullable RaidTriggerEvent trigger(patchbukkit.events.RaidTriggerEvent ev) {
        World world = world(ev.getWorldUuid());
        if (world == null || !ev.hasPlayerUuid()) return null;
        Player player = PatchBukkitEventFactory.getPlayer(ev.getPlayerUuid().getValue());
        if (player == null) return null;
        return new RaidTriggerEvent(
            raid(world, ev.hasRaid(), ev.getRaid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()),
            world,
            player
        );
    }

    static @Nullable RaidSpawnWaveEvent spawnWave(patchbukkit.events.RaidSpawnWaveEvent ev) {
        World world = world(ev.getWorldUuid());
        if (world == null) return null;
        Raider leader = null;
        if (ev.hasLeaderUuid() && PatchBukkitEventFactory.getEntityByUuid(ev.getLeaderUuid().getValue()) instanceof Raider r) {
            leader = r;
        }
        List<Raider> raiders = new ArrayList<>();
        for (var u : ev.getRaidersList()) {
            if (PatchBukkitEventFactory.getEntityByUuid(u.getValue()) instanceof Raider r) raiders.add(r);
        }
        return new RaidSpawnWaveEvent(
            raid(world, ev.hasRaid(), ev.getRaid(), ev.getBlockX(), ev.getBlockY(), ev.getBlockZ()),
            world,
            leader,
            raiders
        );
    }

    static @Nullable RaidFinishEvent finish(patchbukkit.events.RaidFinishEvent ev) {
        World world = world(ev.getWorldUuid());
        if (world == null) return null;
        List<Player> winners = new ArrayList<>();
        for (var u : ev.getWinnersList()) {
            Player p = PatchBukkitEventFactory.getPlayer(u.getValue());
            if (p != null) winners.add(p);
        }
        return new RaidFinishEvent(raid(world, ev.hasRaid(), ev.getRaid(), 0, 0, 0), world, winners);
    }

    static @Nullable RaidStopEvent stop(patchbukkit.events.RaidStopEvent ev) {
        World world = world(ev.getWorldUuid());
        if (world == null) return null;
        return new RaidStopEvent(raid(world, ev.hasRaid(), ev.getRaid(), 0, 0, 0), world, reason(ev.getReason()));
    }

    /** Pumpkin's stop reason as Paper's; an unknown one is PEACE. */
    static RaidStopEvent.Reason reason(String raw) {
        if (raw == null || raw.isEmpty()) return RaidStopEvent.Reason.PEACE;
        String key = raw.trim().toUpperCase(Locale.ROOT).replace(' ', '_').replace('-', '_');
        try {
            return RaidStopEvent.Reason.valueOf(key);
        } catch (IllegalArgumentException e) {
            return RaidStopEvent.Reason.PEACE;
        }
    }
}
