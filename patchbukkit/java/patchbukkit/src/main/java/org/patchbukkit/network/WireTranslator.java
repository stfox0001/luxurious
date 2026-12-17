package org.patchbukkit.network;

import io.netty.buffer.ByteBuf;
import io.netty.channel.Channel;
import io.netty.channel.ChannelDuplexHandler;
import io.netty.channel.ChannelHandlerContext;
import io.netty.channel.ChannelInboundHandlerAdapter;
import io.netty.channel.ChannelOutboundHandlerAdapter;
import io.netty.channel.ChannelPromise;
import io.netty.channel.embedded.EmbeddedChannel;
import io.netty.util.ReferenceCountUtil;
import io.papermc.paper.network.ChannelInitializeListener;
import io.papermc.paper.network.ChannelInitializeListenerHolder;
import java.lang.foreign.MemorySegment;
import java.lang.foreign.ValueLayout;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.net.InetSocketAddress;
import java.net.SocketAddress;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.LongPredicate;
import java.util.logging.Level;
import java.util.logging.Logger;
import net.kyori.adventure.key.Key;
import org.patchbukkit.bridge.NativeFastPathFfi;

/**
 * Per-connection Netty pipeline for wire-level protocol translators (ViaVersion / ViaBackwards).
 *
 * <p>Each non-26.3 connection gets its own {@link WireChannel} with vanilla-named pass-through
 * handlers, an outbound capture at the head (to client) and an inbound capture at the tail
 * (to server). Only {@code viaversion}-namespaced {@link ChannelInitializeListener}s are attached.
 */
public final class WireTranslator {

    public static final int STATE_HANDSHAKE = 0;
    public static final int STATE_STATUS = 1;
    public static final int STATE_LOGIN = 2;
    public static final int STATE_CONFIG = 3;
    public static final int STATE_PLAY = 4;

    private static final int CURRENT_PROTOCOL_VERSION = 777;
    private static final int MAX_LOGGED_ERRORS = 20;

    private static final Logger LOGGER = Logger.getLogger("WireTranslator");
    private static final AtomicInteger LOGGED_ERRORS = new AtomicInteger();

    private static final ConcurrentHashMap<Long, WireChannel> CHANNELS = new ConcurrentHashMap<>();

    @FunctionalInterface
    interface EmitCallback {
        void emit(long connId, boolean toClient, ByteBuf buf);
    }

    private static volatile EmitCallback emitCallback = NativeFastPathFfi::wireEmit;
    private static volatile LongPredicate openChecker = NativeFastPathFfi::isWireConnectionOpen;

    private WireTranslator() {}

    static void setEmitCallbackForTests(EmitCallback callback) {
        emitCallback = callback != null ? callback : NativeFastPathFfi::wireEmit;
    }

    static void setOpenCheckerForTests(LongPredicate checker) {
        openChecker = checker != null ? checker : NativeFastPathFfi::isWireConnectionOpen;
    }

    static WireChannel getChannelForTests(long connId) {
        return CHANNELS.get(connId);
    }

    /**
     * Panama FFM upcall entrypoint invoked from Rust for every packet on a wire-translated
     * connection. Never lets a Java exception cross into Rust.
     *
     * @return {@code 1} on success, {@code 0} if the connection failed or was closed.
     */
    public static int translate(long connId, int protocol, int state, int toClient, long ptr, int len) {
        try {
            if (len < 0 || (len > 0 && ptr == 0L)) {
                return 0;
            }
            byte[] bytes = len > 0
                ? MemorySegment.ofAddress(ptr).reinterpret(len).toArray(ValueLayout.JAVA_BYTE)
                : new byte[0];
            return translateBytes(connId, protocol, state, toClient != 0, bytes) ? 1 : 0;
        } catch (Throwable t) {
            logError("Wire translation failed for connection " + connId, t);
            closeChannel(connId);
            return 0;
        }
    }

    /**
     * Feeds a copied packet buffer through the connection's wire channel.
     */
    public static boolean translateBytes(long connId, int protocol, int state, boolean toClient, byte[] bytes) {
        try {
            WireChannel channel = getOrCreateChannel(connId, protocol, state);
            if (channel == null) {
                return false;
            }
            synchronized (channel) {
                if (!channel.isOpen()) {
                    CHANNELS.remove(connId, channel);
                    return false;
                }
                channel.ensureHandshakeFed(protocol, state);
                ByteBuf buf = channel.alloc().buffer(bytes.length);
                buf.writeBytes(bytes);
                if (toClient) {
                    channel.writeAndFlush(buf);
                } else {
                    channel.fireInbound(buf);
                }
                channel.drainPendingTasks();
                return channel.isOpen();
            }
        } catch (Throwable t) {
            logError("Wire translation failed for connection " + connId, t);
            closeChannel(connId);
            return false;
        }
    }

    private static WireChannel getOrCreateChannel(long connId, int protocol, int state) {
        WireChannel existing = CHANNELS.get(connId);
        if (existing != null) {
            return existing;
        }
        return CHANNELS.computeIfAbsent(connId, id -> createChannel(id, protocol, state));
    }

    private static WireChannel createChannel(long connId, int protocol, int state) {
        WireChannel channel = new WireChannel(connId);
        synchronized (channel) {
            callViaVersionListeners(channel);
            channel.ensureHandshakeFed(protocol, state);
        }
        return channel;
    }

    private static void callViaVersionListeners(Channel channel) {
        Map<Key, ChannelInitializeListener> listeners = ChannelInitializeListenerHolder.getListeners();
        for (Map.Entry<Key, ChannelInitializeListener> entry : listeners.entrySet()) {
            Key key = entry.getKey();
            if (key != null && "viaversion".equals(key.namespace())) {
                entry.getValue().afterInitChannel(channel);
            }
        }
    }

    /**
     * Queries ViaVersion's supported protocol numbers by reflection using ViaVersion's class loader.
     * Returns an empty array if no {@code viaversion} listener is registered.
     */
    public static int[] getSupportedProtocolVersions() {
        try {
            ChannelInitializeListener viaListener = findViaVersionListener();
            if (viaListener == null) {
                return new int[0];
            }

            ClassLoader viaLoader = viaListener.getClass().getClassLoader();
            Class<?> viaClass = loadViaClass(viaLoader);
            if (viaClass == null) {
                return new int[0];
            }

            Object api = viaClass.getMethod("getAPI").invoke(null);
            if (api == null) {
                return new int[0];
            }

            Object versionsObj = api.getClass().getMethod("getSupportedProtocolVersions").invoke(api);
            if (!(versionsObj instanceof Iterable<?> iterable)) {
                return new int[0];
            }

            List<Integer> protocols = new ArrayList<>();
            for (Object protocolVersion : iterable) {
                if (protocolVersion == null) {
                    continue;
                }
                int version = extractProtocolNumber(protocolVersion);
                if (version > 0 && version != CURRENT_PROTOCOL_VERSION) {
                    protocols.add(version);
                }
            }

            // It looks for ViaVersion's handlers in the player's own pipeline, which has none here, and
            // warns on every join. The login packet already gave ViaVersion the player's id and name.
            for (var registered : org.bukkit.event.player.PlayerJoinEvent.getHandlerList().getRegisteredListeners()) {
                var listener = registered.getListener();
                if (listener.getClass().getName().equals("com.viaversion.viaversion.bukkit.listeners.JoinListener")) {
                    org.bukkit.event.player.PlayerJoinEvent.getHandlerList().unregister(listener);
                }
            }

            int[] result = new int[protocols.size()];
            for (int i = 0; i < protocols.size(); i++) {
                result[i] = protocols.get(i);
            }
            return result;
        } catch (Throwable t) {
            logError("Failed to query ViaVersion supported protocol versions", t);
            return new int[0];
        }
    }

    private static ChannelInitializeListener findViaVersionListener() {
        Map<Key, ChannelInitializeListener> listeners = ChannelInitializeListenerHolder.getListeners();
        for (Map.Entry<Key, ChannelInitializeListener> entry : listeners.entrySet()) {
            Key key = entry.getKey();
            if (key != null && "viaversion".equals(key.namespace())) {
                return entry.getValue();
            }
        }
        return null;
    }

    private static Class<?> loadViaClass(ClassLoader primaryLoader) {
        try {
            return Class.forName("com.viaversion.viaversion.api.Via", false, primaryLoader);
        } catch (Throwable ignored) {
            try {
                org.bukkit.plugin.Plugin viaPlugin = org.bukkit.Bukkit.getPluginManager().getPlugin("ViaVersion");
                if (viaPlugin != null) {
                    return Class.forName(
                        "com.viaversion.viaversion.api.Via",
                        false,
                        viaPlugin.getClass().getClassLoader()
                    );
                }
            } catch (Throwable ignored2) {
            }
            return null;
        }
    }

    private static int extractProtocolNumber(Object protocolVersion) throws Exception {
        if (protocolVersion instanceof Number n) {
            return n.intValue();
        }
        Method getVersion = protocolVersion.getClass().getMethod("getVersion");
        Object val = getVersion.invoke(protocolVersion);
        return val instanceof Number n ? n.intValue() : -1;
    }

    /**
     * Drops and closes channels whose Pumpkin connection is no longer open.
     */
    public static void pruneClosedChannels() {
        LongPredicate checker = openChecker;
        for (Long connId : new ArrayList<>(CHANNELS.keySet())) {
            try {
                if (!checker.test(connId)) {
                    closeChannel(connId);
                }
            } catch (Throwable t) {
                logError("Failed to prune closed wire channel " + connId, t);
            }
        }
    }

    /**
     * Closes and removes a single connection's channel.
     */
    public static void closeChannel(long connId) {
        WireChannel channel = CHANNELS.remove(connId);
        if (channel != null) {
            channel.closeSafely();
        }
    }

    /**
     * Closes all active wire channels, called at shutdown before plugins are disabled.
     */
    public static void closeAll() {
        for (Long connId : new ArrayList<>(CHANNELS.keySet())) {
            closeChannel(connId);
        }
    }

    public static void logError(String message, Throwable cause) {
        if (LOGGED_ERRORS.incrementAndGet() <= MAX_LOGGED_ERRORS) {
            LOGGER.log(Level.WARNING, "[WireTranslator] " + message, cause);
        }
    }

    private static void writeVarInt(ByteBuf buf, int value) {
        while ((value & ~0x7F) != 0) {
            buf.writeByte((value & 0x7F) | 0x80);
            value >>>= 7;
        }
        buf.writeByte(value);
    }

    private static void writeUtf(ByteBuf buf, String str) {
        byte[] bytes = str.getBytes(StandardCharsets.UTF_8);
        writeVarInt(buf, bytes.length);
        buf.writeBytes(bytes);
    }

    /**
     * Embedded Netty channel representing one wire-translated connection.
     */
    static final class WireChannel extends EmbeddedChannel {

        private final long connId;
        private final SocketAddress localAddress;
        private final SocketAddress remoteAddress;
        private final AtomicBoolean isDraining = new AtomicBoolean(false);
        private boolean handshakeFed = false;
        private boolean suppressEmit = false;

        WireChannel(long connId) {
            super();
            this.connId = connId;
            this.localAddress = new InetSocketAddress("127.0.0.1", 25565);
            this.remoteAddress = new InetSocketAddress(
                "127.0.0.1",
                50000 + (int) Math.floorMod(connId, 10000L)
            );
            makeEventLoopThreadSafe();
            setupPipeline();
        }

        private void makeEventLoopThreadSafe() {
            try {
                Object loop = eventLoop();
                Field tasks = loop.getClass().getDeclaredField("tasks");
                tasks.setAccessible(true);
                tasks.set(loop, new ConcurrentLinkedQueue<Runnable>() {
                    @Override
                    public boolean add(Runnable runnable) {
                        boolean added = super.add(runnable);
                        drainPendingTasks();
                        return added;
                    }

                    @Override
                    public boolean offer(Runnable runnable) {
                        boolean offered = super.offer(runnable);
                        drainPendingTasks();
                        return offered;
                    }
                });
            } catch (Throwable t) {
                logError("Could not make WireChannel event loop thread-safe for " + connId, t);
            }
        }

        private void setupPipeline() {
            // Head capture: outbound packets going to the client.
            pipeline().addLast("wire_capture_to_client", new ChannelOutboundHandlerAdapter() {
                @Override
                public void write(ChannelHandlerContext ctx, Object msg, ChannelPromise promise) {
                    try {
                        if (msg instanceof ByteBuf buf && !suppressEmit && buf.readableBytes() > 0) {
                            emitCallback.emit(connId, true, buf);
                        }
                    } catch (Throwable t) {
                        logError("Failed to emit clientbound packet for connection " + connId, t);
                        closeSafely();
                    } finally {
                        ReferenceCountUtil.release(msg);
                    }
                    promise.setSuccess();
                }
            });

            // Vanilla pass-through handlers in standard order.
            pipeline().addLast("timeout", new ChannelDuplexHandler());
            pipeline().addLast("splitter", new ChannelInboundHandlerAdapter() {
                @Override
                public void channelRead(ChannelHandlerContext ctx, Object msg) {
                    ctx.fireChannelRead(msg);
                }
            });
            pipeline().addLast("decoder", new ChannelInboundHandlerAdapter() {
                @Override
                public void channelRead(ChannelHandlerContext ctx, Object msg) {
                    ctx.fireChannelRead(msg);
                }
            });
            pipeline().addLast("prepender", new ChannelOutboundHandlerAdapter() {
                @Override
                public void write(ChannelHandlerContext ctx, Object msg, ChannelPromise promise) {
                    ctx.write(msg, promise);
                }
            });
            pipeline().addLast("encoder", new ChannelOutboundHandlerAdapter() {
                @Override
                public void write(ChannelHandlerContext ctx, Object msg, ChannelPromise promise) {
                    ctx.write(msg, promise);
                }
            });
            pipeline().addLast("packet_handler", new ChannelDuplexHandler() {
                @Override
                public void channelRead(ChannelHandlerContext ctx, Object msg) {
                    ctx.fireChannelRead(msg);
                }

                @Override
                public void write(ChannelHandlerContext ctx, Object msg, ChannelPromise promise) {
                    ctx.write(msg, promise);
                }
            });

            // Tail capture: inbound packets going to the server.
            pipeline().addLast("wire_capture_to_server", new ChannelInboundHandlerAdapter() {
                @Override
                public void channelRead(ChannelHandlerContext ctx, Object msg) {
                    try {
                        if (msg instanceof ByteBuf buf && !suppressEmit && buf.readableBytes() > 0) {
                            emitCallback.emit(connId, false, buf);
                        }
                    } catch (Throwable t) {
                        logError("Failed to emit serverbound packet for connection " + connId, t);
                        closeSafely();
                    } finally {
                        ReferenceCountUtil.release(msg);
                    }
                }

                @Override
                public void exceptionCaught(ChannelHandlerContext ctx, Throwable cause) {
                    logError("Unhandled pipeline exception for connection " + connId, cause);
                    closeChannel(connId);
                }
            });
        }

        synchronized void ensureHandshakeFed(int protocol, int state) {
            if (handshakeFed) {
                return;
            }
            handshakeFed = true;
            int nextState = (state == STATE_STATUS) ? 1 : 2;
            ByteBuf handshake = alloc().buffer(32);
            writeVarInt(handshake, 0);
            writeVarInt(handshake, protocol);
            writeUtf(handshake, "localhost");
            handshake.writeShort(25565);
            writeVarInt(handshake, nextState);

            suppressEmit = true;
            try {
                fireInbound(handshake);
                drainPendingTasks();
            } finally {
                suppressEmit = false;
            }
        }

        public synchronized void drainPendingTasks() {
            if (!isDraining.compareAndSet(false, true)) {
                return;
            }
            try {
                runPendingTasks();
                runScheduledPendingTasks();
            } catch (Throwable t) {
                logError("Exception running pending tasks for connection " + connId, t);
            } finally {
                isDraining.set(false);
                if (hasPendingTasks() && isDraining.compareAndSet(false, true)) {
                    try {
                        runPendingTasks();
                        runScheduledPendingTasks();
                    } catch (Throwable t) {
                        logError("Exception running pending tasks for connection " + connId, t);
                    } finally {
                        isDraining.set(false);
                    }
                }
            }
        }

        public synchronized void fireInbound(Object msg) {
            try {
                pipeline().fireChannelRead(msg);
            } finally {
                drainPendingTasks();
            }
        }

        @Override
        public synchronized io.netty.channel.ChannelFuture writeAndFlush(Object msg) {
            try {
                return super.writeAndFlush(msg);
            } finally {
                drainPendingTasks();
            }
        }

        @Override
        public synchronized io.netty.channel.ChannelFuture writeAndFlush(Object msg, ChannelPromise promise) {
            try {
                return super.writeAndFlush(msg, promise);
            } finally {
                drainPendingTasks();
            }
        }

        @Override
        public synchronized io.netty.channel.ChannelFuture write(Object msg) {
            try {
                return super.write(msg);
            } finally {
                drainPendingTasks();
            }
        }

        @Override
        public synchronized io.netty.channel.ChannelFuture write(Object msg, ChannelPromise promise) {
            try {
                return super.write(msg, promise);
            } finally {
                drainPendingTasks();
            }
        }

        @Override
        public synchronized io.netty.channel.Channel flush() {
            try {
                return super.flush();
            } finally {
                drainPendingTasks();
            }
        }

        synchronized void closeSafely() {
            try {
                if (isOpen()) {
                    super.close();
                }
            } catch (Throwable t) {
                logError("Failed to close wire channel " + connId, t);
            }
        }

        @Override
        public SocketAddress localAddress() {
            return localAddress;
        }

        @Override
        public SocketAddress remoteAddress() {
            return remoteAddress;
        }

        @Override
        public boolean isActive() {
            return isOpen();
        }
    }
}
