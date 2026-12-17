package org.patchbukkit.bootstrap;

import java.io.File;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Set;
import net.bytebuddy.asm.Advice;
import net.bytebuddy.matcher.ElementMatchers;
import org.bukkit.craftbukkit.util.CraftMagicNumbers;
import org.objectweb.asm.ClassReader;
import org.objectweb.asm.ClassVisitor;
import org.objectweb.asm.ClassWriter;
import org.objectweb.asm.MethodVisitor;
import org.objectweb.asm.Opcodes;

/**
 * Plugins open files relative to the folder that a Paper server runs in, such as {@code plugins/Name/data.csv} or
 * {@code server.properties}. Here Pumpkin runs in that folder and the files of Paper are elsewhere, so the paths are
 * translated where plugin code opens a file.
 */
public final class PluginFiles {

    private static final String STRING = "Ljava/lang/String;";
    private static final String HELPER = "org/patchbukkit/bootstrap/PluginFiles";
    private static final boolean WINDOWS = File.separatorChar == '\\';

    /** Classes whose constructors take a path as their first argument. */
    private static final Set<String> OPENERS = Set.of(
        "java/io/File",
        "java/io/FileInputStream",
        "java/io/FileOutputStream",
        "java/io/FileReader",
        "java/io/FileWriter",
        "java/io/PrintStream",
        "java/io/PrintWriter",
        "java/io/RandomAccessFile",
        "java/util/jar/JarFile",
        "java/util/zip/ZipFile"
    );

    private static final Set<String> PAPER_FILES = Set.of(
        "server.properties", "bukkit.yml", "spigot.yml", "commands.yml", "permissions.yml", "help.yml", "config");

    private static final Set<String> PUMPKIN_DATA = Set.of(
        "ops.json", "whitelist.json", "banned-players.json", "banned-ips.json", "usercache.json");

    private static volatile Path root;
    private static volatile Path plugins;
    private static volatile Path runtime;

    private PluginFiles() {}

    static void patch() {
        BridgePatcher.register(CraftMagicNumbers.class, "PluginFiles", builder -> builder
            .visit(Advice.to(OnLoadClass.class).on(ElementMatchers.named("processClass"))));
        BridgePatcher.registerByName(
            "io.papermc.paper.plugin.entrypoint.classloader.PaperClassloaderBytecodeModifier",
            "PluginFiles",
            builder -> builder.visit(Advice.to(OnLoadClass.class).on(ElementMatchers.named("modify"))));
    }

    static void init(Path serverRoot, Path pluginsDir, Path runtimeDir) {
        root = serverRoot.toAbsolutePath().normalize();
        plugins = pluginsDir.toAbsolutePath().normalize();
        runtime = runtimeDir.toAbsolutePath().normalize();
    }

    /** Called by plugin code in place of the path it opens. */
    public static String path(String path) {
        if (path == null || path.isEmpty() || root == null) return path;
        String rest = WINDOWS ? path.replace('\\', '/') : path;
        if (new File(path).isAbsolute()) {
            String base = slashes(root) + '/';
            if (!rest.regionMatches(WINDOWS, 0, base, 0, base.length())) return path;
            rest = rest.substring(base.length());
        } else if (rest.startsWith("/")) {
            return path;
        }
        while (rest.startsWith("./")) rest = rest.substring(2);
        int slash = rest.indexOf('/');
        String first = slash < 0 ? rest : rest.substring(0, slash);
        String tail = slash < 0 ? "" : rest.substring(slash + 1);
        if (WINDOWS ? first.equalsIgnoreCase("plugins") : first.equals("plugins")) {
            return isInside(slashes(root.resolve(first)) + '/' + tail) ? path : plugins.resolve(tail).toString();
        }
        if (PAPER_FILES.contains(first) && !Files.exists(root.resolve(first))) {
            return runtime.resolve(rest).toString();
        }
        if (PUMPKIN_DATA.contains(rest)
                && !Files.exists(root.resolve(rest))
                && Files.exists(root.resolve("data").resolve(rest))) {
            return root.resolve("data").resolve(rest).toString();
        }
        return path;
    }

    public static String path(String parent, String child) {
        return path(new File(parent, child).getPath());
    }

    public static String path(File parent, String child) {
        return path(new File(parent, child).getPath());
    }

    /** The folder of the Java plugins is usually Pumpkin's plugins folder or lies inside it. */
    private static boolean isInside(String path) {
        for (Path folder : new Path[] {plugins, runtime}) {
            String real = slashes(folder);
            if (path.regionMatches(WINDOWS, 0, real, 0, real.length())) return true;
        }
        return false;
    }

    private static String slashes(Path path) {
        return WINDOWS ? path.toString().replace('\\', '/') : path.toString();
    }

    public static byte[] transform(byte[] bytes) {
        String text = new String(bytes, StandardCharsets.ISO_8859_1);
        if (OPENERS.stream().noneMatch(text::contains) && !text.contains("java/nio/file/Path")) return bytes;
        ClassReader reader = new ClassReader(bytes);
        ClassWriter writer = new ClassWriter(reader, 0);
        reader.accept(new ClassVisitor(Opcodes.ASM9, writer) {
            @Override
            public MethodVisitor visitMethod(int access, String name, String descriptor, String signature, String[] exceptions) {
                return new PathVisitor(super.visitMethod(access, name, descriptor, signature, exceptions));
            }
        }, 0);
        return writer.toByteArray();
    }

    private static final class PathVisitor extends MethodVisitor {

        PathVisitor(MethodVisitor next) {
            super(Opcodes.ASM9, next);
        }

        private void call(String arguments) {
            super.visitMethodInsn(Opcodes.INVOKESTATIC, HELPER, "path", arguments + STRING, false);
        }

        @Override
        public void visitMethodInsn(int opcode, String owner, String name, String descriptor, boolean isInterface) {
            boolean opens = opcode == Opcodes.INVOKESPECIAL && name.equals("<init>") && OPENERS.contains(owner);
            boolean isFile = opens && owner.equals("java/io/File");
            boolean isPath = opcode == Opcodes.INVOKESTATIC
                && (owner.equals("java/nio/file/Path") && name.equals("of")
                    || owner.equals("java/nio/file/Paths") && name.equals("get"));
            if (isFile && descriptor.equals('(' + STRING + STRING + ")V")) {
                call('(' + STRING + STRING + ')');
                descriptor = '(' + STRING + ")V";
            } else if (isFile && descriptor.equals("(Ljava/io/File;" + STRING + ")V")) {
                call("(Ljava/io/File;" + STRING + ')');
                descriptor = '(' + STRING + ")V";
            } else if (opens && descriptor.equals('(' + STRING + ")V")) {
                call('(' + STRING + ')');
            } else if (opens && hasOneMoreArgument(descriptor)
                    || isPath && descriptor.startsWith('(' + STRING + "[")) {
                super.visitInsn(Opcodes.SWAP);
                call('(' + STRING + ')');
                super.visitInsn(Opcodes.SWAP);
            }
            super.visitMethodInsn(opcode, owner, name, descriptor, isInterface);
        }

        private static boolean hasOneMoreArgument(String descriptor) {
            var arguments = org.objectweb.asm.Type.getArgumentTypes(descriptor);
            return arguments.length == 2 && arguments[0].getDescriptor().equals(STRING) && arguments[1].getSize() == 1;
        }
    }

    public static final class OnLoadClass {
        @Advice.OnMethodExit
        public static void onExit(@Advice.Return(readOnly = false) byte[] bytes) {
            bytes = PluginFiles.transform(bytes);
        }
    }
}
