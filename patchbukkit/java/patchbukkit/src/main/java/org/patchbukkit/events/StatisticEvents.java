package org.patchbukkit.events;

import java.util.Locale;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.stats.Stat;
import net.minecraft.stats.StatType;
import net.minecraft.world.entity.EntityType;
import org.bukkit.Statistic;
import org.bukkit.craftbukkit.CraftStatistic;
import org.bukkit.craftbukkit.entity.CraftPlayer;
import org.bukkit.entity.Player;
import org.bukkit.event.player.PlayerStatisticIncrementEvent;
import org.jetbrains.annotations.Nullable;

final class StatisticEvents {

    private StatisticEvents() {}

    /** Builds the event as {@code CraftEventFactory.handleStatisticsIncrease} does, or null where Paper fires none. */
    @SuppressWarnings("unchecked")
    @Nullable
    static PlayerStatisticIncrementEvent increment(
        Player player, patchbukkit.events.PlayerStatisticIncrementEvent event
    ) {
        Stat<?> stat = find(event.getStatisticId());
        Statistic statistic = stat == null ? null : CraftStatistic.getBukkitStatistic(stat);
        if (statistic == null || !(player instanceof CraftPlayer craft)) return null;
        switch (statistic) {
            case FALL_ONE_CM, BOAT_ONE_CM, CLIMB_ONE_CM, WALK_ON_WATER_ONE_CM, WALK_UNDER_WATER_ONE_CM, FLY_ONE_CM,
                HORSE_ONE_CM, MINECART_ONE_CM, PIG_ONE_CM, PLAY_ONE_MINUTE, SWIM_ONE_CM, WALK_ONE_CM, SPRINT_ONE_CM,
                CROUCH_ONE_CM, TIME_SINCE_DEATH, SNEAK_TIME, TOTAL_WORLD_TIME, TIME_SINCE_REST, AVIATE_ONE_CM,
                STRIDER_ONE_CM, HAPPY_GHAST_ONE_CM, NAUTILUS_ONE_CM -> {
                return null;
            }
            default -> {}
        }
        int current = craft.getHandle().getStats().getValue(stat);
        int next = (int) Math.min((long) current + event.getAmount(), Integer.MAX_VALUE);
        return switch (statistic.getType()) {
            case UNTYPED -> new PlayerStatisticIncrementEvent(player, statistic, current, next);
            case ENTITY -> new PlayerStatisticIncrementEvent(player, statistic, current, next,
                CraftStatistic.getEntityTypeFromStatistic((Stat<EntityType<?>>) stat));
            default -> new PlayerStatisticIncrementEvent(player, statistic, current, next,
                CraftStatistic.getMaterialFromStatistic(stat));
        };
    }

    /** Pumpkin names a statistic by the name of its type and the id of the block, item, entity or custom statistic. */
    @Nullable
    private static Stat<?> find(String name) {
        int separator = name.indexOf(':');
        if (separator < 0) return null;
        String type = name.substring(0, separator).replaceAll("(?<!^)([A-Z])", "_$1").toLowerCase(Locale.ROOT);
        StatType<?> statType = BuiltInRegistries.STAT_TYPE.getValue(Identifier.withDefaultNamespace(type));
        return statType == null ? null : byId(statType, Integer.parseInt(name.substring(separator + 1)));
    }

    @Nullable
    private static <T> Stat<T> byId(StatType<T> type, int id) {
        T value = type.getRegistry().byId(id);
        return value == null ? null : type.get(value);
    }
}
