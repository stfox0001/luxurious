package org.patchbukkit.network;

import io.netty.buffer.ByteBuf;
import io.netty.channel.Channel;
import io.netty.channel.ChannelHandlerContext;
import io.netty.channel.ChannelInboundHandlerAdapter;
import io.netty.channel.ChannelOutboundHandlerAdapter;
import io.netty.channel.ChannelPromise;
import io.netty.util.ReferenceCountUtil;
import io.papermc.paper.network.ChannelInitializeListener;
import io.papermc.paper.network.ChannelInitializeListenerHolder;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import net.kyori.adventure.key.Key;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

import static org.junit.jupiter.api.Assertions.*;

public class WireTranslatorTest {

    private static final Key FAKE_VIA_KEY = Key.key("viaversion", "fake_wire_test");
    private static final Key OTHER_PLUGIN_KEY = Key.key("otherplugin", "listener_test");

    private record EmittedPacket(long connId, boolean toClient, byte[] bytes) {}

    @AfterEach
    public void tearDown() {
        WireTranslator.closeAll();
        WireTranslator.setEmitCallbackForTests(null);
        WireTranslator.setOpenCheckerForTests(null);
        ChannelInitializeListenerHolder.removeListener(FAKE_VIA_KEY);
        ChannelInitializeListenerHolder.removeListener(OTHER_PLUGIN_KEY);
    }

    @Test
    public void testFakeViaVersionListenerRewriteCancelExtraAndAsyncEmit() throws Exception {
        List<EmittedPacket> emitted = new CopyOnWriteArrayList<>();
        AtomicBoolean handshakeSeen = new AtomicBoolean(false);
        AtomicInteger handshakeProtocol = new AtomicInteger(-1);
        AtomicInteger handshakeNextState = new AtomicInteger(-1);
        AtomicBoolean otherListenerCalled = new AtomicBoolean(false);

        WireTranslator.setEmitCallbackForTests((connId, toClient, buf) -> {
            byte[] copy = new byte[buf.readableBytes()];
            buf.getBytes(buf.readerIndex(), copy);
            emitted.add(new EmittedPacket(connId, toClient, copy));
        });

        // Non-viaversion listener must NOT be called by WireTranslator.
        ChannelInitializeListenerHolder.addListener(OTHER_PLUGIN_KEY, channel -> otherListenerCalled.set(true));

        // Fake ViaVersion listener adds via-decoder before decoder and via-encoder before encoder.
        ChannelInitializeListener fakeVia = new ChannelInitializeListener() {
            @Override
            public void afterInitChannel(Channel channel) {
                channel.pipeline().addBefore("decoder", "via-decoder", new ChannelInboundHandlerAdapter() {
                    private boolean first = true;

                    @Override
                    public void channelRead(ChannelHandlerContext ctx, Object msg) {
                        if (!(msg instanceof ByteBuf buf)) {
                            ctx.fireChannelRead(msg);
                            return;
                        }
                        if (first) {
                            first = false;
                            int idx = buf.readerIndex();
                            int id = readVarInt(buf);
                            int proto = readVarInt(buf);
                            int hostLen = readVarInt(buf);
                            byte[] hostBytes = new byte[hostLen];
                            buf.readBytes(hostBytes);
                            int port = buf.readUnsignedShort();
                            int nextState = readVarInt(buf);
                            if (id == 0 && "localhost".equals(new String(hostBytes, StandardCharsets.UTF_8)) && port == 25565) {
                                handshakeSeen.set(true);
                                handshakeProtocol.set(proto);
                                handshakeNextState.set(nextState);
                            }
                            buf.readerIndex(idx);
                            ctx.fireChannelRead(buf);
                            return;
                        }

                        int id = buf.readByte() & 0xFF;
                        if (id == 0x11) {
                            // Cancel inbound packet.
                            ReferenceCountUtil.release(buf);
                            return;
                        }
                        if (id == 0x10) {
                            // Rewrite 0x10 -> 0x20, emit extra serverbound 0x21 and clientbound 0x31.
                            ByteBuf rewritten = ctx.alloc().buffer();
                            rewritten.writeByte(0x20);
                            rewritten.writeBytes(buf);
                            ReferenceCountUtil.release(buf);
                            ctx.fireChannelRead(rewritten);

                            ByteBuf extraToServer = ctx.alloc().buffer();
                            extraToServer.writeByte(0x21);
                            extraToServer.writeByte(0xAA);
                            ctx.fireChannelRead(extraToServer);

                            ByteBuf extraToClient = ctx.alloc().buffer();
                            extraToClient.writeByte(0x31);
                            extraToClient.writeByte(0xBB);
                            ctx.writeAndFlush(extraToClient);
                            return;
                        }
                        if (id == 0x7F) {
                            ReferenceCountUtil.release(buf);
                            throw new RuntimeException("boom in decoder");
                        }
                        buf.readerIndex(0);
                        ctx.fireChannelRead(buf);
                    }
                });

                channel.pipeline().addBefore("encoder", "via-encoder", new ChannelOutboundHandlerAdapter() {
                    @Override
                    public void write(ChannelHandlerContext ctx, Object msg, ChannelPromise promise) {
                        if (!(msg instanceof ByteBuf buf)) {
                            ctx.write(msg, promise);
                            return;
                        }
                        int id = buf.readByte() & 0xFF;
                        if (id == 0x41) {
                            // Cancel outbound packet.
                            ReferenceCountUtil.release(buf);
                            promise.setSuccess();
                            return;
                        }
                        if (id == 0x40) {
                            // Rewrite 0x40 -> 0x50, emit extra clientbound 0x51 and serverbound 0x61.
                            ByteBuf rewritten = ctx.alloc().buffer();
                            rewritten.writeByte(0x50);
                            rewritten.writeBytes(buf);
                            ReferenceCountUtil.release(buf);
                            ctx.write(rewritten, promise);

                            ByteBuf extraToClient = ctx.alloc().buffer();
                            extraToClient.writeByte(0x51);
                            extraToClient.writeByte(0xCC);
                            ctx.write(extraToClient, ctx.voidPromise());

                            ByteBuf extraToServer = ctx.alloc().buffer();
                            extraToServer.writeByte(0x61);
                            extraToServer.writeByte(0xDD);
                            ctx.fireChannelRead(extraToServer);
                            return;
                        }
                        buf.readerIndex(0);
                        ctx.write(buf, promise);
                    }
                });
            }
        };
        ChannelInitializeListenerHolder.addListener(FAKE_VIA_KEY, fakeVia);

        long connId = 1001L;

        // 1. Inbound rewrite + extra packets in both directions; synthetic handshake is fed and dropped.
        assertTrue(WireTranslator.translateBytes(connId, 765, WireTranslator.STATE_LOGIN, false, new byte[]{0x10, 0x01}));
        assertTrue(handshakeSeen.get(), "Synthetic handshake must be fed on first packet");
        assertEquals(765, handshakeProtocol.get());
        assertEquals(2, handshakeNextState.get());
        assertFalse(otherListenerCalled.get(), "Non-viaversion listener must not be called");

        // Handshake output must have been dropped; only rewritten 0x20, extra 0x21 (to server), and 0x31 (to client).
        assertEquals(3, emitted.size());
        assertFalse(emitted.get(0).toClient());
        assertArrayEquals(new byte[]{0x20, 0x01}, emitted.get(0).bytes());
        assertFalse(emitted.get(1).toClient());
        assertArrayEquals(new byte[]{0x21, (byte) 0xAA}, emitted.get(1).bytes());
        assertTrue(emitted.get(2).toClient());
        assertArrayEquals(new byte[]{0x31, (byte) 0xBB}, emitted.get(2).bytes());

        WireTranslator.WireChannel ch = WireTranslator.getChannelForTests(connId);
        assertNotNull(ch);
        assertTrue(ch.isOpen());
        assertTrue(ch.isActive());
        assertInstanceOf(InetSocketAddress.class, ch.remoteAddress());

        // 2. Inbound cancel emits nothing.
        emitted.clear();
        assertTrue(WireTranslator.translateBytes(connId, 765, WireTranslator.STATE_LOGIN, false, new byte[]{0x11}));
        assertTrue(emitted.isEmpty());

        // 3. Outbound rewrite + extra packets in both directions.
        emitted.clear();
        assertTrue(WireTranslator.translateBytes(connId, 765, WireTranslator.STATE_PLAY, true, new byte[]{0x40, 0x02}));
        assertEquals(3, emitted.size());
        assertTrue(emitted.get(0).toClient());
        assertArrayEquals(new byte[]{0x50, 0x02}, emitted.get(0).bytes());
        assertTrue(emitted.get(1).toClient());
        assertArrayEquals(new byte[]{0x51, (byte) 0xCC}, emitted.get(1).bytes());
        assertFalse(emitted.get(2).toClient());
        assertArrayEquals(new byte[]{0x61, (byte) 0xDD}, emitted.get(2).bytes());

        // 4. Outbound cancel emits nothing.
        emitted.clear();
        assertTrue(WireTranslator.translateBytes(connId, 765, WireTranslator.STATE_PLAY, true, new byte[]{0x41}));
        assertTrue(emitted.isEmpty());

        // 5. Emit packets both ways from OUTSIDE a translate call (another thread via eventLoop().execute).
        emitted.clear();
        CountDownLatch latch = new CountDownLatch(1);
        Thread external = new Thread(() -> {
            ch.eventLoop().execute(() -> {
                ByteBuf outBuf = ch.alloc().buffer();
                outBuf.writeByte(0x70);
                ch.writeAndFlush(outBuf);

                ByteBuf inBuf = ch.alloc().buffer();
                inBuf.writeByte(0x71);
                ch.fireInbound(inBuf);
                latch.countDown();
            });
        });
        external.start();
        assertTrue(latch.await(5, TimeUnit.SECONDS));
        external.join(5000);
        assertEquals(2, emitted.size());
        assertTrue(emitted.get(0).toClient());
        assertArrayEquals(new byte[]{0x70}, emitted.get(0).bytes());
        assertFalse(emitted.get(1).toClient());
        assertArrayEquals(new byte[]{0x71}, emitted.get(1).bytes());

        // 6. Prune drops closed connections.
        WireTranslator.setOpenCheckerForTests(id -> id != connId);
        WireTranslator.pruneClosedChannels();
        assertNull(WireTranslator.getChannelForTests(connId));
        assertFalse(ch.isOpen());
        assertFalse(ch.isActive());

        // 7. Handler exception does not escape and closes the connection.
        long errConn = 2002L;
        assertFalse(WireTranslator.translateBytes(errConn, 765, WireTranslator.STATE_LOGIN, false, new byte[]{0x7F}));
        assertNull(WireTranslator.getChannelForTests(errConn));
    }

    private static int readVarInt(ByteBuf buf) {
        int numRead = 0;
        int result = 0;
        byte read;
        do {
            read = buf.readByte();
            int value = (read & 0x7F);
            result |= (value << (7 * numRead));
            numRead++;
        } while ((read & 0x80) != 0);
        return result;
    }
}
