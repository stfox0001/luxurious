package org.patchbukkit.bootstrap;

import net.bytebuddy.asm.Advice;
import net.bytebuddy.matcher.ElementMatchers;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.projectile.FishingHook;
import org.bukkit.craftbukkit.entity.CraftFishHook;
import org.bukkit.inventory.EquipmentSlot;
import org.patchbukkit.bridge.BridgeUtils;
import org.patchbukkit.bridge.NativeFastPathFfi;
import patchbukkit.bridge.NativeBridgeFfi;
import patchbukkit.plugindata.RetrieveHookRequest;
import patchbukkit.plugindata.RetrieveHookResponse;

/** Fishing hooks work in Pumpkin, so plugins read them from there and their changes go there. */
public final class FishHookBridge {

    private FishHookBridge() {}

    public static void patch() {
        BridgePatcher.register(CraftFishHook.class, "FishHookBridge", builder -> builder
            .visit(Advice.to(OnReadAdvice.class).on(
                ElementMatchers.isPublic().and(ElementMatchers.isDeclaredBy(CraftFishHook.class))
                    .and(ElementMatchers.not(ElementMatchers.isConstructor()))
                    .and(ElementMatchers.not(ElementMatchers.namedOneOf("getHandle", "toString", "retrieve")))
            ))
            .visit(Advice.to(OnChangeAdvice.class).on(
                ElementMatchers.nameStartsWith("set").or(ElementMatchers.named("resetFishingState"))
                    .and(ElementMatchers.isDeclaredBy(CraftFishHook.class))
            ))
            .visit(Advice.to(OnPullAdvice.class).on(ElementMatchers.named("pullHookedEntity")))
            .visit(Advice.to(OnRetrieveAdvice.class).on(ElementMatchers.named("retrieve")))
        );
    }

    public static void pull(CraftFishHook craft) {
        if (!NativeFastPathFfi.isInitialized()) return;
        FishingHook hook = craft.getHandle();
        patchbukkit.plugindata.FishingHook state =
            NativeBridgeFfi.getFishingHook(BridgeUtils.convertUuid(hook.getUUID()));
        if (state == null || !state.hasUuid()) return;
        hook.minWaitTime = state.getMinWaitTime();
        hook.maxWaitTime = state.getMaxWaitTime();
        hook.minLureTime = state.getMinLureTime();
        hook.maxLureTime = state.getMaxLureTime();
        hook.minLureAngle = state.getMinLureAngle();
        hook.maxLureAngle = state.getMaxLureAngle();
        hook.skyInfluenced = state.getSkyInfluenced();
        hook.rainInfluenced = state.getRainInfluenced();
        hook.applyLure = state.getApplyLure();
        hook.timeUntilLured = state.getWaitTime();
        hook.timeUntilHooked = state.getTimeUntilBite();
        hook.fishAngle = state.getFishAngle();
        PlayerFiles.replace(FishingHook.class, "lureSpeed", hook, state.getLureSpeed());
        hook.outOfWaterTime = state.getOutOfWaterTime();
        hook.currentState = FishingHook.FishHookState.values()[state.getState()];
        Entity hooked = null;
        if (state.hasHookedEntity() && hook.level() instanceof ServerLevel level) {
            java.util.UUID uuid = java.util.UUID.fromString(state.getHookedEntity().getValue());
            EntityBridge.mirrorBeforeLookup(uuid);
            hooked = level.getEntity(uuid);
        }
        if (hooked != hook.getHookedIn()) hook.setHookedEntity(hooked);
    }

    public static void push(CraftFishHook craft) {
        if (!NativeFastPathFfi.isInitialized()) return;
        FishingHook hook = craft.getHandle();
        patchbukkit.plugindata.FishingHook.Builder state = patchbukkit.plugindata.FishingHook.newBuilder()
            .setUuid(BridgeUtils.convertUuid(hook.getUUID()))
            .setMinWaitTime(hook.minWaitTime)
            .setMaxWaitTime(hook.maxWaitTime)
            .setMinLureTime(hook.minLureTime)
            .setMaxLureTime(hook.maxLureTime)
            .setMinLureAngle(hook.minLureAngle)
            .setMaxLureAngle(hook.maxLureAngle)
            .setSkyInfluenced(hook.skyInfluenced)
            .setRainInfluenced(hook.rainInfluenced)
            .setApplyLure(hook.applyLure)
            .setWaitTime(hook.timeUntilLured)
            .setTimeUntilBite(hook.timeUntilHooked)
            .setFishAngle(hook.fishAngle);
        if (hook.getHookedIn() != null) {
            state.setHookedEntity(BridgeUtils.convertUuid(hook.getHookedIn().getUUID()));
        }
        NativeBridgeFfi.setFishingHook(state.build());
    }

    public static Integer retrieve(CraftFishHook craft, EquipmentSlot slot) {
        if (!NativeFastPathFfi.isInitialized() || slot != EquipmentSlot.HAND && slot != EquipmentSlot.OFF_HAND) {
            return null;
        }
        RetrieveHookResponse response = NativeBridgeFfi.retrieveFishingHook(RetrieveHookRequest.newBuilder()
            .setUuid(BridgeUtils.convertUuid(craft.getUniqueId()))
            .setOffHand(slot == EquipmentSlot.OFF_HAND)
            .build());
        return response == null ? 0 : response.getDamage();
    }

    public static final class OnReadAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(@Advice.This CraftFishHook hook) {
            FishHookBridge.pull(hook);
        }
    }

    public static final class OnChangeAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftFishHook hook) {
            FishHookBridge.push(hook);
        }
    }

    public static final class OnPullAdvice {
        @Advice.OnMethodExit
        public static void onExit(@Advice.This CraftFishHook hook, @Advice.Return boolean pulled) {
            if (pulled) NativeBridgeFfi.pullHookedEntity(BridgeUtils.convertUuid(hook.getUniqueId()));
        }
    }

    public static final class OnRetrieveAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static Integer onEnter(@Advice.This CraftFishHook hook, @Advice.Argument(0) EquipmentSlot slot) {
            return FishHookBridge.retrieve(hook, slot);
        }

        @Advice.OnMethodExit
        public static void onExit(@Advice.Enter Integer damage, @Advice.Return(readOnly = false) int result) {
            if (damage != null) result = damage;
        }
    }
}
