package org.patchbukkit.bootstrap;

import org.junit.jupiter.api.Test;

import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

class MainThreadIdentityTest {

    private static boolean askedFromAnotherThread(Thread thread) throws Exception {
        return CompletableFuture.supplyAsync(() -> HeadlessPaperServer.isMainThread(thread)).get(10, TimeUnit.SECONDS);
    }

    @Test
    void threadIsNotPrimaryAfterItLeft() throws Exception {
        CountDownLatch inside = new CountDownLatch(1);
        CountDownLatch leave = new CountDownLatch(1);
        CountDownLatch left = new CountDownLatch(1);
        boolean[] seenByItself = new boolean[3];
        Thread region = new Thread(() -> {
            Boolean prev = HeadlessPaperServer.enterPrimaryThread();
            seenByItself[0] = HeadlessPaperServer.isMainThread(Thread.currentThread());
            inside.countDown();
            try {
                leave.await(10, TimeUnit.SECONDS);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            HeadlessPaperServer.restoreThreadState(prev);
            seenByItself[1] = HeadlessPaperServer.isMainThread(Thread.currentThread());
            left.countDown();
            try {
                Thread.sleep(200);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }, "region-like-thread");
        region.start();
        assertTrue(inside.await(10, TimeUnit.SECONDS));
        assertTrue(seenByItself[0], "primary inside its section");
        assertTrue(askedFromAnotherThread(region), "others see it as primary inside its section");
        leave.countDown();
        assertTrue(left.await(10, TimeUnit.SECONDS));
        assertFalse(seenByItself[1], "not primary for itself after it left");
        assertFalse(askedFromAnotherThread(region), "not primary for others after it left");
        region.join(10_000);
    }

    @Test
    void nestedSectionsKeepThePrimaryThreadUntilTheOutermostEnds() throws Exception {
        Thread region = new Thread(() -> {}, "region-like-thread-2");
        boolean[] seen = new boolean[3];
        Thread worker = new Thread(() -> {
            Boolean outer = HeadlessPaperServer.enterPrimaryThread();
            Boolean inner = HeadlessPaperServer.enterPrimaryThread();
            HeadlessPaperServer.restoreThreadState(inner);
            try {
                seen[0] = askedFromAnotherThread(Thread.currentThread());
            } catch (Exception e) {
                throw new RuntimeException(e);
            }
            seen[1] = HeadlessPaperServer.isMainThread(Thread.currentThread());
            HeadlessPaperServer.restoreThreadState(outer);
            seen[2] = HeadlessPaperServer.isMainThread(Thread.currentThread());
        }, "region-like-thread-3");
        worker.start();
        worker.join(10_000);
        assertTrue(seen[0], "still primary for others inside the outer section");
        assertTrue(seen[1], "still primary for itself inside the outer section");
        assertFalse(seen[2], "not primary after the outer section");
        assertFalse(HeadlessPaperServer.isMainThread(region));
    }

    @Test
    void anAsyncSectionInsideAPrimaryOneKeepsTheThreadPrimaryForOthers() throws Exception {
        boolean[] seen = new boolean[4];
        Thread worker = new Thread(() -> {
            try {
                Boolean outer = HeadlessPaperServer.enterPrimaryThread();
                Boolean async = HeadlessPaperServer.enterAsyncThread();
                Boolean inner = HeadlessPaperServer.enterPrimaryThread();
                HeadlessPaperServer.restoreThreadState(inner);
                seen[0] = HeadlessPaperServer.isMainThread(Thread.currentThread());
                seen[1] = askedFromAnotherThread(Thread.currentThread());
                HeadlessPaperServer.restoreThreadState(async);
                seen[2] = askedFromAnotherThread(Thread.currentThread());
                HeadlessPaperServer.restoreThreadState(outer);
                seen[3] = askedFromAnotherThread(Thread.currentThread());
            } catch (Exception e) {
                throw new RuntimeException(e);
            }
        }, "region-like-thread-4");
        worker.start();
        worker.join(10_000);
        assertFalse(seen[0], "async for itself inside the async section");
        assertTrue(seen[1], "primary for others while the outer primary section runs");
        assertTrue(seen[2], "primary for others after the async section");
        assertFalse(seen[3], "not primary after the outer section");
    }

    @Test
    void twoThreadsInPrimarySectionsAreBothPrimaryUntilEachLeaves() throws Exception {
        CountDownLatch aInside = new CountDownLatch(1);
        CountDownLatch bLeft = new CountDownLatch(1);
        CountDownLatch aLeave = new CountDownLatch(1);
        Thread a = new Thread(() -> {
            Boolean prev = HeadlessPaperServer.enterPrimaryThread();
            aInside.countDown();
            try {
                aLeave.await(10, TimeUnit.SECONDS);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            HeadlessPaperServer.restoreThreadState(prev);
        }, "region-like-thread-a");
        a.start();
        assertTrue(aInside.await(10, TimeUnit.SECONDS));
        Thread b = new Thread(() -> {
            Boolean prev = HeadlessPaperServer.enterPrimaryThread();
            HeadlessPaperServer.restoreThreadState(prev);
            bLeft.countDown();
        }, "region-like-thread-b");
        b.start();
        assertTrue(bLeft.await(10, TimeUnit.SECONDS));
        b.join(10_000);
        assertTrue(askedFromAnotherThread(a), "a is still primary after b left");
        assertFalse(askedFromAnotherThread(b), "b is not primary after it left");
        aLeave.countDown();
        a.join(10_000);
        assertFalse(askedFromAnotherThread(a), "a is not primary after it left");
    }
}
