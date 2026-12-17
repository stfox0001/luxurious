package org.patchbukkit.bootstrap;

import com.google.gson.JsonElement;
import com.google.gson.JsonParser;
import com.mojang.authlib.GameProfile;
import com.mojang.logging.LogUtils;
import java.io.IOException;
import java.io.Reader;
import java.lang.reflect.Field;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Instant;
import java.util.AbstractSet;
import java.util.Collection;
import java.util.Iterator;
import java.util.LinkedHashSet;
import java.util.Map;
import java.util.Optional;
import java.util.Set;
import java.util.UUID;
import java.util.logging.Level;
import java.util.logging.Logger;
import net.bytebuddy.asm.Advice;
import net.bytebuddy.implementation.MethodDelegation;
import net.bytebuddy.implementation.bind.annotation.Argument;
import net.bytebuddy.implementation.bind.annotation.RuntimeType;
import net.bytebuddy.implementation.bind.annotation.This;
import net.bytebuddy.matcher.ElementMatchers;
import net.minecraft.advancements.AdvancementHolder;
import net.minecraft.advancements.AdvancementProgress;
import net.minecraft.advancements.CriterionProgress;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.NbtAccounter;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.NbtUtils;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.PlayerAdvancements;
import net.minecraft.server.dedicated.DedicatedServer;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.server.players.NameAndId;
import net.minecraft.server.players.PlayerList;
import net.minecraft.stats.ServerRecipeBook;
import net.minecraft.stats.ServerStatsCounter;
import net.minecraft.stats.Stat;
import net.minecraft.stats.StatType;
import net.minecraft.util.ProblemReporter;
import net.minecraft.util.datafix.DataFixTypes;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.item.crafting.Recipe;
import net.minecraft.world.item.crafting.RecipeHolder;
import net.minecraft.world.level.storage.LevelStorageSource;
import net.minecraft.world.level.storage.PlayerDataStorage;
import net.minecraft.world.level.storage.TagValueInput;
import org.bukkit.craftbukkit.advancement.CraftAdvancement;
import org.bukkit.craftbukkit.advancement.CraftAdvancementProgress;
import org.patchbukkit.bridge.BridgeUtils;
import org.patchbukkit.bridge.NativeFastPathFfi;
import patchbukkit.bridge.NativeBridgeFfi;
import patchbukkit.common.EmptyRequest;
import patchbukkit.plugindata.AwardedCriteria;
import patchbukkit.plugindata.ChangeCriterionRequest;
import patchbukkit.plugindata.ChangeRecipesRequest;
import patchbukkit.plugindata.ChangeRecipesResponse;
import patchbukkit.plugindata.NamedStatistic;
import patchbukkit.plugindata.PlayerAdvancement;
import patchbukkit.plugindata.Recipes;
import patchbukkit.plugindata.SaveFolderResponse;
import patchbukkit.plugindata.StatisticResponse;
import patchbukkit.plugindata.SuccessResponse;

/**
 * Lets Paper read the saved players of Pumpkin, which has their files in the same place and form. What changes while
 * a player is online, statistics and recipes, comes from Pumpkin itself.
 */
public final class PlayerFiles {

    private static final Logger LOGGER = Logger.getLogger("PatchBukkit");
    private static volatile Path players;

    private PlayerFiles() {}

    public static void patch() {
        BridgePatcher.register(PlayerList.class, "PlayerFiles", builder -> builder
            .method(ElementMatchers.named("getPlayerStats").and(ElementMatchers.takesArguments(GameProfile.class)))
            .intercept(MethodDelegation.to(StatsInterceptor.class))
        );
        BridgePatcher.register(PlayerList.class, "PlayerFiles", builder -> builder.visit(
            Advice.to(OnGetPlayerAdvancementsAdvice.class).on(ElementMatchers.named("getPlayerAdvancements"))
        ));
        BridgePatcher.register(CraftAdvancementProgress.class, "PlayerFiles", builder -> builder.visit(
            Advice.to(OnReadProgressAdvice.class).on(ElementMatchers.namedOneOf(
                "isDone", "getDateAwarded", "getRemainingCriteria", "getAwardedCriteria"))
        ));
    }

    static PlayerDataStorage storage(DedicatedServer server, PlayerDataStorage fallback) {
        if (!NativeFastPathFfi.isInitialized()) return fallback;
        SaveFolderResponse folder = NativeBridgeFfi.getSaveFolder(EmptyRequest.getDefaultInstance());
        if (folder == null || folder.getPath().isEmpty()) return fallback;
        players = Path.of(folder.getPath()).resolve("players");
        rememberNames(server);
        try {
            Field access = MinecraftServer.class.getDeclaredField("storageSource");
            access.setAccessible(true);
            return new Storage((LevelStorageSource.LevelStorageAccess) access.get(server), server);
        } catch (ReflectiveOperationException e) {
            LOGGER.log(Level.WARNING, "Plugins cannot see players who are offline", e);
            return fallback;
        }
    }

    /** The names by which plugins find offline players, as Pumpkin saved them. */
    private static void rememberNames(DedicatedServer server) {
        Path file = Path.of("data", "usercache.json");
        if (!Files.isRegularFile(file)) return;
        try (Reader reader = Files.newBufferedReader(file)) {
            for (JsonElement entry : JsonParser.parseReader(reader).getAsJsonArray()) {
                var known = entry.getAsJsonObject();
                server.services().nameToIdCache().add(new NameAndId(
                    UUID.fromString(known.get("uuid").getAsString()), known.get("name").getAsString()));
            }
        } catch (IOException | RuntimeException e) {
            LOGGER.log(Level.WARNING, "Failed to read " + file, e);
        }
    }

    /** Gives a player who joins what Paper reads from the player's file then. */
    public static void load(DedicatedServer server, ServerPlayer player) {
        long now = System.currentTimeMillis();
        player.loginTime = now;
        NameAndId name = new NameAndId(player.getGameProfile());
        server.services().nameToIdCache().add(name);
        Optional<CompoundTag> data = server.getPlayerList().playerIo.load(name);
        if (data.isPresent()) {
            try (ProblemReporter.ScopedCollector problems =
                    new ProblemReporter.ScopedCollector(player.problemPath(), LogUtils.getLogger())) {
                player.getBukkitEntity().readExtraData(
                    TagValueInput.create(problems, server.registryAccess(), data.get()));
            }
        } else {
            player.getBukkitEntity().setFirstPlayed(now);
        }
        if (!NativeFastPathFfi.isInitialized()) return;
        replace(ServerPlayer.class, "stats", player, new LiveStatistics(server, player.getUUID()));
        replace(ServerPlayer.class, "recipeBook", player, new LiveRecipes(player.getUUID()));
    }

    static void replace(Class<?> owner, String name, Object target, Object value) {
        try {
            Field field = owner.getDeclaredField(name);
            field.setAccessible(true);
            field.set(target, value);
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException(e);
        }
    }

    /** Only reads. Pumpkin saves the players. */
    private static final class Storage extends PlayerDataStorage {

        Storage(LevelStorageSource.LevelStorageAccess access, DedicatedServer server) {
            super(access, server.getFixerUpper());
            replace(PlayerDataStorage.class, "playerDir", this, players.resolve("data").toFile());
        }

        @Override
        public void save(Player player) {}

        @Override
        public Optional<CompoundTag> load(NameAndId player) {
            return read(player.id() + ".dat").or(() -> read(player.id() + ".dat_old")).map(tag ->
                DataFixTypes.PLAYER.updateToCurrentVersion(fixerUpper, tag, NbtUtils.getDataVersion(tag)));
        }

        private Optional<CompoundTag> read(String name) {
            Path file = getPlayerDir().toPath().resolve(name);
            if (!Files.isRegularFile(file)) return Optional.empty();
            try {
                return Optional.of(NbtIo.readCompressed(file, NbtAccounter.unlimitedHeap()));
            } catch (IOException | RuntimeException e) {
                LOGGER.log(Level.WARNING, "Failed to read " + file, e);
                return Optional.empty();
            }
        }
    }

    /** The statistics of an online player. */
    private static final class LiveStatistics extends ServerStatsCounter {

        private final patchbukkit.common.UUID player;

        LiveStatistics(MinecraftServer server, UUID player) {
            super(server, Path.of(player + ".none"));
            this.player = BridgeUtils.convertUuid(player);
        }

        private <T> NamedStatistic.Builder name(Stat<T> stat) {
            StatType<T> type = stat.getType();
            return NamedStatistic.newBuilder()
                .setPlayer(player)
                .setKind(String.valueOf(BuiltInRegistries.STAT_TYPE.getKey(type)))
                .setName(String.valueOf(type.getRegistry().getKey(stat.getValue())));
        }

        @Override
        public int getValue(Stat<?> stat) {
            StatisticResponse response = NativeBridgeFfi.getNamedStatistic(name(stat).build());
            return response == null ? 0 : response.getValue();
        }

        @Override
        public void setValue(Player player, Stat<?> stat, int count) {
            NativeBridgeFfi.setNamedStatistic(name(stat).setValue(count).build());
        }

        @Override
        public void save() {}
    }

    /** The recipes that an online player has unlocked. */
    private static final class LiveRecipes extends ServerRecipeBook {

        private final patchbukkit.common.UUID player;

        LiveRecipes(UUID player) {
            super((recipe, output) -> {});
            this.player = BridgeUtils.convertUuid(player);
            replace(ServerRecipeBook.class, "known", this, new Known());
        }

        private Set<ResourceKey<Recipe<?>>> fetch() {
            Set<ResourceKey<Recipe<?>>> known = new LinkedHashSet<>();
            Recipes recipes = NativeBridgeFfi.getKnownRecipes(player);
            if (recipes == null) return known;
            for (String recipe : recipes.getRecipesList()) {
                Identifier key = Identifier.tryParse(recipe);
                if (key != null) known.add(ResourceKey.create(Registries.RECIPE, key));
            }
            return known;
        }

        private int change(Collection<RecipeHolder<?>> recipes, boolean remove) {
            ChangeRecipesRequest.Builder request =
                ChangeRecipesRequest.newBuilder().setPlayer(player).setRemove(remove);
            for (RecipeHolder<?> recipe : recipes) {
                request.addRecipes(recipe.id().identifier().toString());
            }
            ChangeRecipesResponse response = NativeBridgeFfi.changeKnownRecipes(request.build());
            return response == null ? 0 : response.getChanged();
        }

        @Override
        public int addRecipes(Collection<RecipeHolder<?>> recipes, ServerPlayer player) {
            return change(recipes, false);
        }

        @Override
        public int removeRecipes(Collection<RecipeHolder<?>> recipes, ServerPlayer player) {
            return change(recipes, true);
        }

        private final class Known extends AbstractSet<ResourceKey<Recipe<?>>> {
            @Override
            public Iterator<ResourceKey<Recipe<?>>> iterator() {
                return fetch().iterator();
            }

            @Override
            public boolean contains(Object recipe) {
                return fetch().contains(recipe);
            }

            @Override
            public int size() {
                return fetch().size();
            }
        }
    }

    /** The advancements of an online player. Those that only plugins have added stay with Paper. */
    public static final class LiveAdvancements extends PlayerAdvancements {

        private final patchbukkit.common.UUID player;
        private final boolean ready;

        public LiveAdvancements(MinecraftServer server, ServerPlayer player) {
            super(server.getFixerUpper(), server.getPlayerList(), server.getAdvancements(),
                Path.of(player.getUUID() + ".none"), player);
            this.player = BridgeUtils.convertUuid(player.getUUID());
            clearTriggers();
            this.ready = true;
        }

        private AwardedCriteria fetch(AdvancementHolder advancement) {
            if (!ready) return AwardedCriteria.getDefaultInstance();
            AwardedCriteria awarded = NativeBridgeFfi.getAwardedCriteria(PlayerAdvancement.newBuilder()
                .setPlayer(player).setAdvancement(advancement.id().toString()).build());
            return awarded == null ? AwardedCriteria.getDefaultInstance() : awarded;
        }

        @Override
        public AdvancementProgress getOrStartProgress(AdvancementHolder advancement) {
            AdvancementProgress progress = super.getOrStartProgress(advancement);
            AwardedCriteria awarded = fetch(advancement);
            if (!awarded.getFound()) return progress;
            Map<String, CriterionProgress> criteria = criteria(progress);
            Map<String, Long> times = awarded.getCriteriaMap();
            criteria.replaceAll((name, old) -> {
                Long time = times.get(name);
                return time == null ? new CriterionProgress() : new CriterionProgress(Instant.ofEpochMilli(time));
            });
            return progress;
        }

        private boolean change(AdvancementHolder advancement, String criterion, boolean revoke) {
            SuccessResponse response = NativeBridgeFfi.changeCriterion(ChangeCriterionRequest.newBuilder()
                .setPlayer(player).setAdvancement(advancement.id().toString())
                .setCriterion(criterion).setRevoke(revoke).build());
            return response != null && response.getSuccess();
        }

        @Override
        public boolean award(AdvancementHolder advancement, String criterion) {
            return fetch(advancement).getFound()
                ? change(advancement, criterion, false) : super.award(advancement, criterion);
        }

        @Override
        public boolean revoke(AdvancementHolder advancement, String criterion) {
            return fetch(advancement).getFound()
                ? change(advancement, criterion, true) : super.revoke(advancement, criterion);
        }

        @Override
        public void save() {}
    }

    private static final Field CRITERIA = criteriaField();

    private static Field criteriaField() {
        try {
            Field field = AdvancementProgress.class.getDeclaredField("criteria");
            field.setAccessible(true);
            return field;
        } catch (ReflectiveOperationException e) {
            throw new ExceptionInInitializerError(e);
        }
    }

    @SuppressWarnings("unchecked")
    private static Map<String, CriterionProgress> criteria(AdvancementProgress progress) {
        try {
            return (Map<String, CriterionProgress>) CRITERIA.get(progress);
        } catch (IllegalAccessException e) {
            throw new IllegalStateException(e);
        }
    }

    public static final class OnGetPlayerAdvancementsAdvice {
        @Advice.OnMethodEnter(skipOn = Advice.OnNonDefaultValue.class)
        public static PlayerAdvancements onEnter(
            @Advice.This PlayerList list, @Advice.Argument(0) ServerPlayer player
        ) {
            if (player.getAdvancements() != null || !NativeFastPathFfi.isInitialized()) return null;
            return new LiveAdvancements(list.getServer(), player);
        }

        @Advice.OnMethodExit
        public static void onExit(
            @Advice.Enter PlayerAdvancements live, @Advice.Return(readOnly = false) PlayerAdvancements result
        ) {
            if (live != null) result = live;
        }
    }

    /** Progress that a plugin keeps goes on showing the current state, as on Paper. */
    public static final class OnReadProgressAdvice {
        @Advice.OnMethodEnter
        public static void onEnter(
            @Advice.FieldValue("playerData") PlayerAdvancements data,
            @Advice.FieldValue("advancement") CraftAdvancement advancement
        ) {
            data.getOrStartProgress(advancement.getHandle());
        }
    }

    public static final class StatsInterceptor {
        @RuntimeType
        public static ServerStatsCounter getPlayerStats(@This PlayerList list, @Argument(0) GameProfile profile) {
            Path folder = players == null
                ? list.getServer().getWorldPath(net.minecraft.world.level.storage.LevelResource.PLAYER_STATS_DIR)
                : players.resolve("stats");
            return new ServerStatsCounter(list.getServer(), folder.resolve(profile.id() + ".json"));
        }
    }
}
