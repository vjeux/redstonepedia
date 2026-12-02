package dev.vjeux.mctas.worldgen26;

import java.io.BufferedOutputStream;
import java.io.DataOutputStream;
import java.io.FileOutputStream;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.lang.reflect.RecordComponent;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Supplier;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.HolderGetter;
import net.minecraft.core.HolderLookup;
import net.minecraft.core.LayeredRegistryAccess;
import net.minecraft.core.Registry;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.RegistryDataLoader;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.RegistryLayer;
import net.minecraft.server.packs.PackType;
import net.minecraft.server.packs.repository.PackRepository;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.server.packs.resources.CloseableResourceManager;
import net.minecraft.server.packs.resources.MultiPackResourceManager;
import net.minecraft.tags.TagLoader;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LevelHeightAccessor;
import net.minecraft.world.level.biome.Biome;
import net.minecraft.world.level.biome.Biomes;
import net.minecraft.world.level.biome.FixedBiomeSource;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.PalettedContainerFactory;
import net.minecraft.world.level.chunk.ProtoChunk;
import net.minecraft.world.level.chunk.UpgradeData;
import net.minecraft.world.level.levelgen.Aquifer;
import net.minecraft.world.level.levelgen.NoiseBasedChunkGenerator;
import net.minecraft.world.level.levelgen.NoiseChunk;
import net.minecraft.world.level.levelgen.NoiseGeneratorSettings;
import net.minecraft.world.level.levelgen.RandomState;
import net.minecraft.world.level.levelgen.blending.Blender;
import net.minecraft.world.level.levelgen.densityfunction.DensityFunction;
import net.minecraft.world.level.levelgen.densityfunction.DensityFunctions;
import net.minecraft.world.level.levelgen.densityfunction.DensitySampler;
import net.minecraft.world.level.levelgen.densityfunction.DensityVolume;
import net.minecraft.world.level.levelgen.densityfunction.ScopedDensityBuffer;
import net.minecraft.world.level.levelgen.synth.GradientNoise;
import net.minecraft.world.level.levelgen.synth.Noise;
import net.minecraft.world.level.levelgen.synth.NoiseStack;
import net.minecraft.world.level.levelgen.synth.NormalNoise;

/**
 * The game's own terrain fill, for crates/worldgen26's validation (driven by `worldgen26 validate`).
 *
 * <p>The overworld's worldgen registries are loaded from the vanilla data pack the way the server
 * loads them ({@code RegistryDataLoader} over the pack's resources), {@code RandomState.create}
 * builds a seed's world, and each chunk is filled by the generator's own private {@code doFill} on a
 * fresh {@code ProtoChunk} with a fresh {@code NoiseChunk} (no structures: beardifier null; no
 * blending: {@code Blender.empty()}), as {@code buildTerrain} does before surface rules and carvers.
 *
 * <ul>
 *   <li>{@code fill <jobs> <out>}: jobs = lines {@code seed cx cz ymin ymax}; out (big-endian), per
 *       job: seed (long), cx, cz, ymin, ymax (ints), then per block of y in [ymin, ymax], z, x in 0..16
 *       the block (byte: 0 air, 1 other, 2 water, 3 lava), then the same blocks' final density
 *       (float bits, from a second fresh NoiseChunk sampling the final density over the chunk's
 *       full volume, as doFill does).
 *   <li>{@code noise <seed> <noise id>...}: per noise its layers (frequency, amplitude bits, the
 *       perlin offsets and first permutation bytes).
 *   <li>{@code probe <seed> <density function id> x,y,z...}: the function's value at points, uncached
 *       (the point path).
 * </ul>
 */
public final class FillHarness {
    private FillHarness() {}

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        RegistryAccess.Frozen registries = loadWorldgen();
        switch (args[0]) {
            case "fill" -> fill(registries, Path.of(args[1]), Path.of(args[2]));
            case "noise" -> noise(registries, Long.parseLong(args[1]), List.of(args).subList(2, args.length));
            case "probe" -> probe(registries, Long.parseLong(args[1]), args[2], List.of(args).subList(3, args.length));
            default -> throw new IllegalArgumentException("unknown mode " + args[0]);
        }
        System.out.flush();
        System.exit(0);
    }

    static RegistryAccess.Frozen loadWorldgen() throws Exception {
        PackRepository repo = ServerPacksSource.createVanillaTrustedRepository();
        repo.reload();
        repo.setSelected(List.of("vanilla"));
        CloseableResourceManager resources = new MultiPackResourceManager(PackType.SERVER_DATA, repo.openAllSelected());
        LayeredRegistryAccess<RegistryLayer> initialLayers = RegistryLayer.createRegistryAccess();
        List<Registry.PendingTags<?>> staticTags = TagLoader.loadTagsForExistingRegistries(resources, initialLayers.getLayer(RegistryLayer.STATIC));
        RegistryAccess.Frozen worldLoadContext = initialLayers.getAccessForLoading(RegistryLayer.WORLD);
        List<HolderLookup.RegistryLookup<?>> context = TagLoader.buildUpdatedLookups(worldLoadContext, staticTags);
        return RegistryDataLoader.load(resources, context, RegistryDataLoader.WORLD_REGISTRIES, Runnable::run).get();
    }

    static RandomState randomState(RegistryAccess.Frozen registries, long seed) {
        Holder<NoiseGeneratorSettings> settings = registries.lookupOrThrow(Registries.NOISE_SETTINGS).getOrThrow(NoiseGeneratorSettings.OVERWORLD);
        HolderGetter<NormalNoise> noises = registries.lookupOrThrow(Registries.NOISE);
        return RandomState.create(noises, seed, settings.value());
    }

    static int classify(BlockState state) {
        if (state.isAir()) {
            return 0;
        } else if (state.is(Blocks.WATER)) {
            return 2;
        } else if (state.is(Blocks.LAVA)) {
            return 3;
        } else {
            return 1;
        }
    }

    record Job(long seed, int cx, int cz, int ymin, int ymax) {}

    static void fill(RegistryAccess.Frozen registries, Path jobsFile, Path out) throws Exception {
        List<Job> jobs = new ArrayList<>();
        for (String line : Files.readAllLines(jobsFile)) {
            String[] f = line.trim().split("\\s+");
            if (f.length == 5) {
                jobs.add(new Job(Long.parseLong(f[0]), Integer.parseInt(f[1]), Integer.parseInt(f[2]), Integer.parseInt(f[3]), Integer.parseInt(f[4])));
            }
        }
        Holder<NoiseGeneratorSettings> settings = registries.lookupOrThrow(Registries.NOISE_SETTINGS).getOrThrow(NoiseGeneratorSettings.OVERWORLD);
        Holder<Biome> plains = registries.lookupOrThrow(Registries.BIOME).getOrThrow(Biomes.PLAINS);
        NoiseBasedChunkGenerator generator = new NoiseBasedChunkGenerator(new FixedBiomeSource(plains), settings);
        Field pickerField = NoiseBasedChunkGenerator.class.getDeclaredField("globalFluidPicker");
        pickerField.setAccessible(true);
        @SuppressWarnings("unchecked")
        Aquifer.FluidPicker picker = ((Supplier<Aquifer.FluidPicker>) pickerField.get(generator)).get();
        Method doFill = NoiseBasedChunkGenerator.class.getDeclaredMethod("doFill", NoiseChunk.class, ChunkAccess.class);
        doFill.setAccessible(true);
        PalettedContainerFactory containers = PalettedContainerFactory.create(registries);
        int minY = settings.value().noiseSettings().minY();
        int height = settings.value().noiseSettings().height();
        LevelHeightAccessor heightAccessor = LevelHeightAccessor.create(minY, height);
        DensityFunction finalDensity = settings.value().noiseRouter().finalDensity();
        Map<Long, RandomState> states = new LinkedHashMap<>();
        try (DataOutputStream o = new DataOutputStream(new BufferedOutputStream(new FileOutputStream(out.toFile()), 1 << 20))) {
            for (Job job : jobs) {
                RandomState rs = states.computeIfAbsent(job.seed(), s -> randomState(registries, s));
                ChunkPos pos = new ChunkPos(job.cx(), job.cz());
                ProtoChunk chunk = new ProtoChunk(pos, UpgradeData.EMPTY, heightAccessor, containers, null);
                DensityVolume volume = new DensityVolume(16, height, 16, pos.getMinBlockX(), minY, pos.getMinBlockZ());
                try (NoiseChunk noiseChunk = new NoiseChunk(rs, null, settings.value(), picker, Blender.empty(), volume)) {
                    doFill.invoke(generator, noiseChunk, chunk);
                }
                o.writeLong(job.seed());
                o.writeInt(job.cx());
                o.writeInt(job.cz());
                o.writeInt(job.ymin());
                o.writeInt(job.ymax());
                BlockPos.MutableBlockPos p = new BlockPos.MutableBlockPos();
                for (int y = job.ymin(); y <= job.ymax(); y++) {
                    for (int z = 0; z < 16; z++) {
                        for (int x = 0; x < 16; x++) {
                            p.set(pos.getMinBlockX() + x, y, pos.getMinBlockZ() + z);
                            o.writeByte(classify(chunk.getBlockState(p)));
                        }
                    }
                }
                try (NoiseChunk densityChunk = new NoiseChunk(rs, null, settings.value(), picker, Blender.empty(), volume)) {
                    DensitySampler.Bound sampler = densityChunk.cachingSamplers().get(finalDensity);
                    try (ScopedDensityBuffer buffer = sampler.sampleVolume(volume)) {
                        for (int y = job.ymin(); y <= job.ymax(); y++) {
                            for (int z = 0; z < 16; z++) {
                                for (int x = 0; x < 16; x++) {
                                    o.writeInt(Float.floatToRawIntBits(buffer.get(volume.indexUnchecked(x, y - minY, z))));
                                }
                            }
                        }
                    }
                }
            }
        }
        System.out.println("filled " + jobs.size() + " chunks");
    }

    static Object component(Object record, String name) throws Exception {
        for (RecordComponent c : record.getClass().getRecordComponents()) {
            if (c.getName().equals(name)) {
                Method m = c.getAccessor();
                m.setAccessible(true);
                return m.invoke(record);
            }
        }
        throw new IllegalArgumentException(name);
    }

    static void noise(RegistryAccess.Frozen registries, long seed, List<String> ids) throws Exception {
        RandomState rs = randomState(registries, seed);
        Field layersField = NoiseStack.class.getDeclaredField("layers");
        layersField.setAccessible(true);
        Field perms = GradientNoise.class.getDeclaredField("perms");
        perms.setAccessible(true);
        Field ox = GradientNoise.class.getDeclaredField("offsetX");
        ox.setAccessible(true);
        Field oy = GradientNoise.class.getDeclaredField("offsetY");
        oy.setAccessible(true);
        Field oz = GradientNoise.class.getDeclaredField("offsetZ");
        oz.setAccessible(true);
        for (String id : ids) {
            Noise noise = rs.getOrCreateNoise(ResourceKey.create(Registries.NOISE, Identifier.parse(id)));
            Object[] layers = (Object[]) layersField.get(noise);
            System.out.println("noise " + id + " layers " + layers.length);
            for (Object layer : layers) {
                Object n = component(layer, "noise");
                double frequency = (double) component(layer, "frequency");
                float amplitude = (float) component(layer, "amplitude");
                byte[] p = (byte[]) perms.get(n);
                System.out.println("  layer freq " + Long.toHexString(Double.doubleToRawLongBits(frequency)) + " amp " + Integer.toHexString(Float.floatToRawIntBits(amplitude))
                    + " offsets " + Long.toHexString(Double.doubleToRawLongBits(ox.getDouble(n))) + " " + Long.toHexString(Double.doubleToRawLongBits(oy.getDouble(n))) + " "
                    + Long.toHexString(Double.doubleToRawLongBits(oz.getDouble(n))) + " perms " + (p[0] & 255) + " " + (p[1] & 255) + " " + (p[255] & 255));
            }
        }
    }

    static void probe(RegistryAccess.Frozen registries, long seed, String id, List<String> points) {
        RandomState rs = randomState(registries, seed);
        Holder<DensityFunction> holder = registries.lookupOrThrow(Registries.DENSITY_FUNCTION).getOrThrow(ResourceKey.create(Registries.DENSITY_FUNCTION, Identifier.parse(id)));
        DensityFunction function = new DensityFunctions.HolderHolder(holder);
        for (String point : points) {
            String[] f = point.split(",");
            int x = Integer.parseInt(f[0]);
            int y = Integer.parseInt(f[1]);
            int z = Integer.parseInt(f[2]);
            float v = rs.sampleBlockValueUncached(function, x, y, z);
            System.out.println("probe " + x + " " + y + " " + z + " " + Integer.toHexString(Float.floatToRawIntBits(v)) + " " + v);
        }
    }
}
