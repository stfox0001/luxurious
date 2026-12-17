package org.patchbukkit.bootstrap;

import net.bytebuddy.implementation.MethodDelegation;
import net.bytebuddy.implementation.StubMethod;
import net.bytebuddy.implementation.bind.annotation.Argument;
import net.bytebuddy.matcher.ElementMatchers;
import net.kyori.adventure.text.Component;
import net.kyori.adventure.text.event.ClickEvent;
import net.kyori.adventure.text.format.NamedTextColor;
import net.kyori.adventure.text.serializer.plain.PlainTextComponentSerializer;
import org.bukkit.Bukkit;
import org.bukkit.command.CommandSender;
import org.patchbukkit.bridge.NativeFastPathFfi;
import patchbukkit.bridge.NativeBridgeFfi;
import patchbukkit.common.EmptyRequest;

/**
 * Paper's {@code /version} asks papermc.io how many builds the server is behind and links Paper's
 * download page. Paper is only the plugin API here, so the command names this server instead and
 * asks nobody. {@code /version <plugin>} stays Paper's.
 */
public final class VersionBridge {

    private VersionBridge() {}

    static void patch() {
        BridgePatcher.registerByName(
            "io.papermc.paper.command.PaperVersionCommand",
            "VersionBridge",
            builder -> builder
                .method(ElementMatchers.named("sendVersion").and(ElementMatchers.takesArguments(CommandSender.class)))
                .intercept(MethodDelegation.to(VersionCommandInterceptor.class))
        );
        // Plugins can ask the fetcher too.
        BridgePatcher.registerByName(
            "com.destroystokyo.paper.PaperVersionFetcher",
            "VersionBridge",
            builder -> builder
                .method(ElementMatchers.named("getVersionMessage").and(ElementMatchers.takesNoArguments()))
                .intercept(MethodDelegation.to(VersionFetcherInterceptor.class))
                .method(ElementMatchers.named("getUpdateStatusStartupMessage"))
                .intercept(StubMethod.INSTANCE)
        );
    }

    public static final class VersionCommandInterceptor {
        private VersionCommandInterceptor() {}

        public static void sendVersion(@Argument(0) CommandSender sender) {
            sender.sendMessage(versionMessage());
        }
    }

    public static final class VersionFetcherInterceptor {
        private VersionFetcherInterceptor() {}

        public static Component getVersionMessage() {
            return versionMessage();
        }
    }

    static Component versionMessage() {
        Component message = Component.textOfChildren(
            Component.text("This server is running " + HeadlessPaperServer.SERVER_BRAND + serverVersion()
                + " (Minecraft " + Bukkit.getMinecraftVersion() + ")", NamedTextColor.WHITE),
            Component.newline(),
            Component.text("Plugin API: Paper " + Bukkit.getBukkitVersion(), NamedTextColor.GRAY),
            Component.newline(),
            Component.text("GPL-3.0, see NOTICE.md", NamedTextColor.GRAY)
        );
        return message
            .hoverEvent(Component.translatable("chat.copy.click", NamedTextColor.WHITE))
            .clickEvent(ClickEvent.copyToClipboard(PlainTextComponentSerializer.plainText().serialize(message)));
    }

    /** With a leading space; empty without the native side (Java tests). */
    private static String serverVersion() {
        if (!NativeFastPathFfi.isInitialized()) return "";
        var info = NativeBridgeFfi.getServerInfo(EmptyRequest.getDefaultInstance());
        return info == null || info.getVersion().isEmpty() ? "" : " " + info.getVersion();
    }
}
