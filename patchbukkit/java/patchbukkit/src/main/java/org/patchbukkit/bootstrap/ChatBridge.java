package org.patchbukkit.bootstrap;

import io.papermc.paper.adventure.PaperAdventure;
import it.unimi.dsi.fastutil.objects.Reference2IntMap;
import java.lang.reflect.Field;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.WeakHashMap;
import java.util.concurrent.CompletableFuture;
import java.util.logging.Level;
import java.util.logging.Logger;
import net.bytebuddy.asm.Advice;
import net.bytebuddy.matcher.ElementMatchers;
import net.kyori.adventure.text.serializer.legacy.LegacyComponentSerializer;
import net.minecraft.core.Holder;
import net.minecraft.core.MappedRegistry;
import net.minecraft.core.Registry;
import net.minecraft.core.registries.Registries;
import net.minecraft.network.chat.ChatType;
import net.minecraft.network.chat.Component;
import net.minecraft.network.chat.OutgoingChatMessage;
import net.minecraft.network.chat.PlayerChatMessage;
import net.minecraft.resources.Identifier;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.server.network.ServerGamePacketListenerImpl;
import org.bukkit.craftbukkit.conversations.ConversationTracker;
import org.bukkit.craftbukkit.entity.CraftPlayer;
import org.bukkit.entity.Player;
import org.patchbukkit.bridge.BridgeUtils;
import patchbukkit.bridge.NativeBridgeFfi;
import patchbukkit.message.SendMessageRequest;

/**
 * Lets Paper handle the chat as soon as a plugin can take part in it: its chat threads, events, formats, viewers and
 * conversations.
 */
public final class ChatBridge {

    private static final Logger LOGGER = Logger.getLogger("PatchBukkit");
    /** The last message of each player, because the messages of one player stay in order. */
    private static final Map<ServerPlayer, CompletableFuture<Void>> LAST =
        Collections.synchronizedMap(new WeakHashMap<>());

    private ChatBridge() {}

    public static void patch() {
        BridgePatcher.register(OutgoingChatMessage.class, "ChatBridge", builder -> builder.visit(
            Advice.to(OnCreateOutgoingAdvice.class).on(ElementMatchers.named("create"))
        ));
        BridgePatcher.register(ServerGamePacketListenerImpl.class, "ChatBridge", builder -> builder.visit(
            Advice.to(OnSendDisguisedChatAdvice.class).on(ElementMatchers.named("sendDisguisedChatMessage"))
        ));
        BridgePatcher.register(ConversationTracker.class, "ChatBridge", builder -> builder.visit(
            Advice.to(OnBeginConversationAdvice.class).on(ElementMatchers.named("beginConversation"))
        ));
    }

    /** The client numbers the chat types in the order of Pumpkin, where Paper's own one is the last. */
    static void orderChatTypes(MinecraftServer server) throws ReflectiveOperationException {
        Registry<ChatType> types = server.registryAccess().lookupOrThrow(Registries.CHAT_TYPE);
        ChatType raw = types.getValue(Identifier.fromNamespaceAndPath("paper", "raw"));
        if (raw == null) return;
        Field byId = MappedRegistry.class.getDeclaredField("byId");
        Field toId = MappedRegistry.class.getDeclaredField("toId");
        byId.setAccessible(true);
        toId.setAccessible(true);
        @SuppressWarnings("unchecked")
        List<Holder.Reference<ChatType>> holders = (List<Holder.Reference<ChatType>>) byId.get(types);
        @SuppressWarnings("unchecked")
        Reference2IntMap<ChatType> ids = (Reference2IntMap<ChatType>) toId.get(types);
        holders.add(holders.remove(types.getId(raw)));
        for (int id = 0; id < holders.size(); id++) ids.put(holders.get(id).value(), id);
    }

    /** Returns whether Paper takes care of the message. */
    public static boolean chat(Player sender, String message) {
        if (!(sender instanceof CraftPlayer player)) return false;
        ServerPlayer handle = player.getHandle();
        MinecraftServer server = MinecraftServer.getServer();
        if (handle.connection == null) return false;
        LAST.compute(handle, (key, last) -> (last == null ? CompletableFuture.<Void>completedFuture(null) : last)
            .thenRunAsync(() -> process(server, player, message), server.chatExecutor));
        return true;
    }

    private static void process(MinecraftServer server, CraftPlayer player, String message) {
        try {
            if (player.isConversing()) {
                server.processQueue.add(() -> player.acceptConversationInput(message));
                return;
            }
            PlayerChatMessage unsigned = PlayerChatMessage.unsigned(player.getUniqueId(), message);
            player.getHandle().connection.chat(message, unsigned, true);
        } catch (Throwable t) {
            LOGGER.log(Level.SEVERE, "Could not process the chat of " + player.getName(), t);
        }
    }

    public static void sendToBedrock(ServerPlayer player, Component content, ChatType.Bound type) {
        NativeBridgeFfi.sendMessage(SendMessageRequest.newBuilder()
            .setUuid(BridgeUtils.convertUuid(player.getUUID()))
            .setMessage(LegacyComponentSerializer.legacySection().serialize(
                PaperAdventure.asAdventure(type.decorate(content))))
            .setBedrockOnly(true)
            .build());
    }

    /** Player chat packets are numbered, and Pumpkin counts those it sends itself. */
    public static final class OnCreateOutgoingAdvice {
        @Advice.OnMethodExit
        public static void onExit(
            @Advice.Argument(0) PlayerChatMessage message, @Advice.Return(readOnly = false) OutgoingChatMessage outgoing
        ) {
            outgoing = new OutgoingChatMessage.Disguised(message.decoratedContent());
        }
    }

    public static final class OnSendDisguisedChatAdvice {
        @Advice.OnMethodExit
        public static void onExit(
            @Advice.This ServerGamePacketListenerImpl connection,
            @Advice.Argument(0) Component content,
            @Advice.Argument(1) ChatType.Bound type
        ) {
            ChatBridge.sendToBedrock(connection.player, content, type);
        }
    }

    public static final class OnBeginConversationAdvice {
        @Advice.OnMethodEnter
        public static void onEnter() {
            EventBridge.onEventRegistered("org.bukkit.event.player.AsyncPlayerChatEvent", "PatchBukkit", 0);
        }
    }
}
