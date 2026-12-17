package org.patchbukkit.events;

import io.papermc.paper.adventure.PaperAdventure;
import java.util.Objects;
import net.kyori.adventure.text.Component;
import net.minecraft.advancements.AdvancementHolder;
import net.minecraft.advancements.DisplayInfo;
import net.minecraft.resources.Identifier;
import net.minecraft.server.MinecraftServer;
import net.minecraft.world.level.gamerules.GameRules;
import org.bukkit.Bukkit;
import org.bukkit.craftbukkit.entity.CraftPlayer;
import org.bukkit.entity.Player;
import org.bukkit.event.player.PlayerAdvancementDoneEvent;
import org.jetbrains.annotations.Nullable;

final class AdvancementEvents {

    private AdvancementEvents() {}

    /** Builds the event as {@code PlayerAdvancements.award} does. */
    @Nullable
    static PlayerAdvancementDoneEvent done(Player player, String id) {
        Identifier key = Identifier.tryParse(id);
        AdvancementHolder holder = key == null ? null : MinecraftServer.getServer().getAdvancements().get(key);
        if (holder == null || !(player instanceof CraftPlayer craft)) return null;
        Component message = holder.value().display()
            .filter(DisplayInfo::announceToChat)
            .map(display -> PaperAdventure.asAdventure(display.type().createAnnouncement(holder, craft.getHandle())))
            .orElse(null);
        return new PlayerAdvancementDoneEvent(player, holder.toBukkit(), message);
    }

    /** Announces a message that a plugin changed. Returns whether Pumpkin must not announce the advancement itself. */
    static boolean announceChanged(PlayerAdvancementDoneEvent event, @Nullable Component original) {
        Component message = event.message();
        if (Objects.equals(message, original)) return false;
        if (message != null && event.getAdvancement().getDisplay() != null
                && ((CraftPlayer) event.getPlayer()).getHandle().level().getGameRules()
                    .get(GameRules.SHOW_ADVANCEMENT_MESSAGES)) {
            Bukkit.getServer().sendMessage(message);
        }
        return true;
    }
}
