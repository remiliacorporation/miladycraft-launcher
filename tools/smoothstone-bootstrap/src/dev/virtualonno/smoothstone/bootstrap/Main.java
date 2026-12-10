package dev.virtualonno.smoothstone.bootstrap;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.nio.file.AtomicMoveNotSupportedException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.nio.file.StandardOpenOption;
import java.nio.file.attribute.PosixFilePermission;
import java.security.KeyFactory;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.security.PublicKey;
import java.security.Signature;
import java.security.spec.X509EncodedKeySpec;
import java.time.Duration;
import java.util.ArrayList;
import java.util.EnumSet;
import java.util.HexFormat;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;

/**
 * Zero-dependency cross-platform bootstrapper for {@code smoothstone-pack}.
 *
 * <p>Designed for MultiMC/Prism/ATLauncher {@code PreLaunchCommand}: uses the launcher's
 * existing {@code $INST_JAVA} only to fetch and SHA-256-verify the native {@code smoothstone-pack}
 * binary for the current OS/architecture, then executes {@code smoothstone-pack sync} (including
 * automatic {@code mmc-pack.json} Minecraft/loader version updates).
 */
public final class Main {
    public static final String DEFAULT_RELEASE_BASE_URL =
            "https://github.com/remiliacorporation/miladycraft-launcher/releases/latest/download";
    private static final String USER_AGENT = "smoothstone-bootstrap/0.1";
    private static final Duration CONNECT_TIMEOUT = Duration.ofSeconds(15);
    private static final Duration REQUEST_TIMEOUT = Duration.ofSeconds(45);
    private static final long BODY_DEADLINE_NANOS = Duration.ofSeconds(120).toNanos();
    private static final long MAX_BINARY_BYTES = 128L * 1024L * 1024L;
    private static final long MAX_SUMS_BYTES = 1024L * 1024L;
    // DER SubjectPublicKeyInfo prefix for raw 32-byte Ed25519 public keys (RFC 8410).
    private static final byte[] ED25519_SPKI_PREFIX = new byte[] {
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00
    };

    private Main() {
    }

    public static void main(String[] args) {
        try {
            int exitCode = run(args);
            if (exitCode != 0) {
                System.exit(exitCode);
            }
        } catch (Exception e) {
            System.err.println("[smoothstone-bootstrap] ERROR: " + formatException(e));
            System.exit(1);
        }
    }

    static int run(String[] args) throws Exception {
        String pointerUrl = null;
        String channel = null;
        String fallbackUrl = null;
        String publicKey = null;
        String releasePublicKey = null;
        String mmcPackPath = null;
        String dir = ".";
        String binDir = null;
        String side = "client";
        String releaseBaseUrl = DEFAULT_RELEASE_BASE_URL;
        boolean repair = false;

        for (int i = 0; i < args.length; i++) {
            String arg = args[i];
            switch (arg) {
                case "--pointer", "--pointer-url" -> pointerUrl = nextArg(args, ++i, arg);
                case "--channel" -> channel = nextArg(args, ++i, arg);
                case "--fallback", "--legacy-packwiz-url" -> fallbackUrl = nextArg(args, ++i, arg);
                case "--public-key" -> publicKey = nextArg(args, ++i, arg);
                case "--release-public-key" -> releasePublicKey = nextArg(args, ++i, arg);
                case "--mmc-pack", "--update-mmc-pack" -> mmcPackPath = nextArg(args, ++i, arg);
                case "--dir" -> dir = nextArg(args, ++i, arg);
                case "--bin-dir" -> binDir = nextArg(args, ++i, arg);
                case "--side" -> side = nextArg(args, ++i, arg);
                case "--release-base-url" -> releaseBaseUrl = nextArg(args, ++i, arg);
                case "--repair" -> repair = true;
                case "-h", "--help" -> {
                    printHelp();
                    return 0;
                }
                default -> throw new IllegalArgumentException("Unknown argument: " + arg);
            }
        }

        if (pointerUrl == null || pointerUrl.isBlank()) {
            throw new IllegalArgumentException("Missing required --pointer <url>");
        }
        validateRemoteBaseUrl(releaseBaseUrl);

        Path gameDir = Path.of(dir).toAbsolutePath().normalize();
        Path cacheBinDir;
        if (binDir != null && !binDir.isBlank()) {
            cacheBinDir = Path.of(binDir).toAbsolutePath().normalize();
        } else if (mmcPackPath != null && mmcPackPath.startsWith("..")) {
            cacheBinDir = gameDir.resolve("../smoothstone-bin").normalize();
        } else {
            cacheBinDir = gameDir.resolve(".smoothstone-bin").normalize();
        }
        Files.createDirectories(cacheBinDir);

        PlatformTarget target = detectPlatform(
                System.getProperty("os.name", ""),
                System.getProperty("os.arch", ""));
        Path binaryPath = ensureBinary(releaseBaseUrl, releasePublicKey, cacheBinDir, target);

        List<String> cmd = new ArrayList<>();
        cmd.add(binaryPath.toString());
        cmd.add("sync");
        cmd.add("--pointer-url");
        cmd.add(pointerUrl);
        if (channel != null && !channel.isBlank()) {
            cmd.add("--channel");
            cmd.add(channel);
        }
        if (fallbackUrl != null && !fallbackUrl.isBlank()) {
            cmd.add("--legacy-packwiz-url");
            cmd.add(fallbackUrl);
        }
        if (publicKey != null && !publicKey.isBlank()) {
            cmd.add("--public-key");
            cmd.add(publicKey);
        }
        cmd.add("--dir");
        cmd.add(gameDir.toString());
        cmd.add("--side");
        cmd.add(side);
        if (mmcPackPath != null && !mmcPackPath.isBlank()) {
            Path resolvedMmc = Path.of(mmcPackPath);
            if (!resolvedMmc.isAbsolute()) {
                resolvedMmc = gameDir.resolve(resolvedMmc).normalize();
            }
            cmd.add("--update-mmc-pack");
            cmd.add(resolvedMmc.toString());
        }
        if (repair) {
            cmd.add("--repair");
        }

        Process proc = startBinaryProcess(cmd, gameDir, binaryPath, target);
        return proc.waitFor();
    }

    private static Process startBinaryProcess(
            List<String> cmd, Path gameDir, Path binaryPath, PlatformTarget target)
            throws IOException {
        try {
            return buildProcess(cmd, gameDir, target).start();
        } catch (IOException firstErr) {
            if (target.windows()) {
                throw firstErr;
            }
            // Retry from an executable runtime directory when the instance folder resides on a
            // `noexec` mount (e.g., NTFS/exFAT/FAT32 external drives or hardened /home).
            IOException lastErr = firstErr;
            String expectedSha = sha256File(binaryPath);
            for (Path fallbackDir : unixFallbackBinDirs(binaryPath.getParent())) {
                try {
                    Path fallbackBin = stageExecutableCopy(binaryPath, fallbackDir, expectedSha);
                    List<String> fallbackCmd = new ArrayList<>(cmd);
                    fallbackCmd.set(0, fallbackBin.toString());
                    Process proc = buildProcess(fallbackCmd, gameDir, target).start();
                    System.err.println("[smoothstone-bootstrap] Notice: instance path is not executable ("
                            + formatException(firstErr) + "); running verified binary from " + fallbackBin);
                    return proc;
                } catch (IOException fallbackErr) {
                    lastErr = fallbackErr;
                }
            }
            String hint = buildUnixExecHint(firstErr, target);
            throw new IOException("Failed to execute " + binaryPath + ": " + formatException(firstErr)
                    + (hint.isEmpty() ? "" : " (" + hint + ")"), lastErr);
        }
    }

    private static ProcessBuilder buildProcess(List<String> cmd, Path gameDir, PlatformTarget target) {
        ProcessBuilder pb = new ProcessBuilder(cmd);
        pb.directory(gameDir.toFile());
        pb.inheritIO();
        if (target.platformId().startsWith("linux-")) {
            sanitizeLinuxEnv(pb.environment());
        }
        return pb;
    }

    static void sanitizeLinuxEnv(Map<String, String> env) {
        String restoredLd = env.get("SYSTEM_LD_LIBRARY_PATH");
        if (restoredLd == null || restoredLd.isBlank()) {
            restoredLd = env.get("ORIG_LD_LIBRARY_PATH");
        }
        for (String key : new String[] {
            "APPIMAGE",
            "APPDIR",
            "ARGV0",
            "OWD",
            "LD_LIBRARY_PATH",
            "LD_PRELOAD",
            "QT_PLUGIN_PATH",
            "QT_QPA_PLATFORM_PLUGIN_PATH",
            "GTK_PATH",
            "GIO_EXTRA_MODULES"
        }) {
            env.remove(key);
        }
        if (restoredLd != null && !restoredLd.isBlank()) {
            env.put("LD_LIBRARY_PATH", restoredLd.trim());
        }
    }

    static List<Path> unixFallbackBinDirs(Path primaryDir) {
        Set<Path> dirs = new LinkedHashSet<>();
        String xdgRuntime = System.getenv("XDG_RUNTIME_DIR");
        if (xdgRuntime != null && !xdgRuntime.isBlank()) {
            dirs.add(Path.of(xdgRuntime).toAbsolutePath().normalize().resolve("smoothstone-bin"));
        }
        String rawUser = System.getProperty("user.name", "user");
        String safeUser = rawUser.replaceAll("[^A-Za-z0-9._-]", "_");
        if (safeUser.isBlank()) {
            safeUser = "user";
        }
        dirs.add(Path.of("/tmp").resolve("smoothstone-bin-" + safeUser));
        String tmpProp = System.getProperty("java.io.tmpdir", "");
        if (!tmpProp.isBlank()) {
            dirs.add(Path.of(tmpProp).toAbsolutePath().normalize().resolve("smoothstone-bin-" + safeUser));
        }
        if (primaryDir != null) {
            Path normPrimary = primaryDir.toAbsolutePath().normalize();
            dirs.remove(normPrimary);
        }
        return new ArrayList<>(dirs);
    }

    private static Path stageExecutableCopy(Path sourceBin, Path fallbackDir, String expectedSha)
            throws IOException {
        Files.createDirectories(fallbackDir);
        restrictDirectoryOwnerOnly(fallbackDir);
        Path dest = fallbackDir.resolve(sourceBin.getFileName());
        if (Files.isRegularFile(dest) && sha256File(dest).equalsIgnoreCase(expectedSha)) {
            makeExecutable(dest);
            return dest;
        }
        Path staging = fallbackDir.resolve(sourceBin.getFileName() + ".tmp." + ProcessHandle.current().pid());
        try {
            Files.copy(sourceBin, staging, StandardCopyOption.REPLACE_EXISTING);
            if (!sha256File(staging).equalsIgnoreCase(expectedSha)) {
                throw new IOException("SHA-256 verification failed while staging executable copy in " + fallbackDir);
            }
            makeExecutable(staging);
            try {
                Files.move(staging, dest, StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE);
            } catch (AtomicMoveNotSupportedException ignored) {
                Files.move(staging, dest, StandardCopyOption.REPLACE_EXISTING);
            }
            makeExecutable(dest);
            return dest;
        } finally {
            Files.deleteIfExists(staging);
        }
    }

    private static void restrictDirectoryOwnerOnly(Path dir) {
        try {
            Set<PosixFilePermission> perms = EnumSet.of(
                    PosixFilePermission.OWNER_READ,
                    PosixFilePermission.OWNER_WRITE,
                    PosixFilePermission.OWNER_EXECUTE);
            Files.setPosixFilePermissions(dir, perms);
        } catch (UnsupportedOperationException | IOException ignored) {
            // Non-POSIX filesystem or directory owned by another user.
        }
    }

    private static String buildUnixExecHint(IOException err, PlatformTarget target) {
        String msg = formatException(err).toLowerCase(Locale.ROOT);
        if (msg.contains("error=13") || msg.contains("permission denied")) {
            return "filesystem may be mounted noexec or missing execute permission";
        }
        if (target.platformId().startsWith("linux-")
                && (msg.contains("error=2") || msg.contains("no such file"))) {
            return "missing ELF interpreter/dynamic loader or incompatible architecture; update to the latest smoothstone-pack release";
        }
        return "";
    }

    static String formatException(Throwable e) {
        if (e == null) {
            return "unknown error";
        }
        String msg = e.getMessage();
        String base = (msg == null || msg.isBlank())
                ? e.getClass().getSimpleName()
                : msg;
        Throwable cause = e.getCause();
        if (cause != null && cause != e) {
            String causeMsg = cause.getMessage();
            String causeText = (causeMsg == null || causeMsg.isBlank())
                    ? cause.getClass().getSimpleName()
                    : cause.getClass().getSimpleName() + ": " + causeMsg;
            if (!base.contains(causeText)) {
                return base + " (caused by " + causeText + ")";
            }
        }
        return base;
    }

    static void validateRemoteBaseUrl(String rawUrl) {
        URI uri = URI.create(rawUrl.trim());
        String scheme = uri.getScheme() == null ? "" : uri.getScheme().toLowerCase(Locale.ROOT);
        String host = uri.getHost() == null ? "" : uri.getHost().toLowerCase(Locale.ROOT);
        if ("https".equals(scheme) && !host.isEmpty()) {
            return;
        }
        boolean isLoopback = "localhost".equals(host) || "127.0.0.1".equals(host) || "[::1]".equals(host);
        if ("http".equals(scheme) && isLoopback) {
            return;
        }
        throw new IllegalArgumentException(
                "Refusing non-HTTPS --release-base-url (only https:// or loopback http:// allowed): " + rawUrl);
    }

    record PlatformTarget(String platformId, String flatAssetName, String nestedAssetPath, boolean windows) {
    }

    static PlatformTarget detectPlatform(String osNameRaw, String osArchRaw) {
        String os = osNameRaw.toLowerCase(Locale.ROOT);
        String arch = osArchRaw.toLowerCase(Locale.ROOT);
        boolean isArm64 = arch.contains("aarch64") || arch.contains("arm64");
        boolean isX64 = arch.contains("amd64") || arch.contains("x86_64") || arch.contains("x86-64") || arch.contains("x64");

        // Check macOS/Darwin BEFORE Windows because "darwin" contains "win"!
        if (os.contains("mac") || os.contains("darwin")) {
            String plat = isArm64 ? "macos-arm64" : "macos-x86_64";
            return new PlatformTarget(
                    plat,
                    "smoothstone-pack-" + plat,
                    plat + "/smoothstone-pack",
                    false);
        }
        if (os.contains("win")) {
            // Windows ARM64 runs x86_64 executables seamlessly under emulation.
            return new PlatformTarget(
                    "windows-x86_64",
                    "smoothstone-pack-windows-x86_64.exe",
                    "windows-x86_64/smoothstone-pack.exe",
                    true);
        }
        if (os.contains("linux")) {
            if (isArm64) {
                return new PlatformTarget(
                        "linux-arm64",
                        "smoothstone-pack-linux-arm64",
                        "linux-arm64/smoothstone-pack",
                        false);
            }
            if (isX64) {
                return new PlatformTarget(
                        "linux-x86_64",
                        "smoothstone-pack-linux-x86_64",
                        "linux-x86_64/smoothstone-pack",
                        false);
            }
        }
        throw new IllegalStateException("Unsupported platform for smoothstone-pack: "
                + osNameRaw + " (" + osArchRaw + ")");
    }

    record ChecksumEntry(String sha256, String remotePath) {
    }

    static ChecksumEntry findChecksum(String sumsText, PlatformTarget target) {
        for (String rawLine : sumsText.split("\\R")) {
            String line = rawLine.trim();
            if (line.isEmpty() || line.startsWith("#")) {
                continue;
            }
            int split = -1;
            for (int i = 0; i < line.length(); i++) {
                if (Character.isWhitespace(line.charAt(i))) {
                    split = i;
                    break;
                }
            }
            if (split <= 0) {
                continue;
            }
            String hash = line.substring(0, split).trim().toLowerCase(Locale.ROOT);
            String name = line.substring(split).trim();
            if (name.startsWith("*")) {
                name = name.substring(1);
            }
            if (name.startsWith("./")) {
                name = name.substring(2);
            }
            if (hash.length() != 64) {
                continue;
            }
            if (name.equals(target.flatAssetName()) || name.equals(target.nestedAssetPath())) {
                return new ChecksumEntry(hash, name);
            }
        }
        return null;
    }

    private static Path ensureBinary(
            String releaseBaseUrl, String releasePublicKeyHex, Path binDir, PlatformTarget target)
            throws IOException, InterruptedException {
        Path dest = binDir.resolve(target.flatAssetName());
        String base = releaseBaseUrl.endsWith("/")
                ? releaseBaseUrl.substring(0, releaseBaseUrl.length() - 1)
                : releaseBaseUrl;

        HttpClient client = HttpClient.newBuilder()
                .connectTimeout(CONNECT_TIMEOUT)
                .followRedirects(HttpClient.Redirect.NORMAL)
                .build();

        ChecksumEntry expected;
        try {
            byte[] sumsBytes = fetchBoundedBytes(client, URI.create(base + "/SHA256SUMS.txt"), MAX_SUMS_BYTES);
            if (releasePublicKeyHex != null && !releasePublicKeyHex.isBlank()) {
                String sigText = new String(
                        fetchBoundedBytes(client, URI.create(base + "/SHA256SUMS.txt.sig"), 4096),
                        StandardCharsets.UTF_8).trim();
                verifyEd25519(sumsBytes, sigText, releasePublicKeyHex.trim());
            }
            String sums = new String(sumsBytes, StandardCharsets.UTF_8);
            expected = findChecksum(sums, target);
        } catch (IOException | RuntimeException e) {
            if (Files.isRegularFile(dest)) {
                System.err.println("[smoothstone-bootstrap] Update check skipped (" + formatException(e)
                        + "); reusing cached " + dest.getFileName());
                return ensureExecutable(dest, target);
            }
            throw new IOException("Unable to fetch verified smoothstone-pack checksums from "
                    + base + "/SHA256SUMS.txt: " + formatException(e), e);
        }

        if (expected == null) {
            if (Files.isRegularFile(dest)) {
                System.err.println("[smoothstone-bootstrap] Checksum for " + target.platformId()
                        + " absent in SHA256SUMS.txt; reusing cached binary.");
                return ensureExecutable(dest, target);
            }
            throw new IOException("Release SHA256SUMS.txt did not list an entry for "
                    + target.flatAssetName() + " or " + target.nestedAssetPath());
        }

        if (Files.isRegularFile(dest) && sha256File(dest).equalsIgnoreCase(expected.sha256())) {
            return ensureExecutable(dest, target);
        }

        System.err.println("[smoothstone-bootstrap] Downloading " + expected.remotePath() + "...");
        Path staging = binDir.resolve(target.flatAssetName() + ".tmp");
        try {
            downloadFileBounded(client, URI.create(base + "/" + expected.remotePath()), staging);
            String observed = sha256File(staging);
            if (!observed.equalsIgnoreCase(expected.sha256())) {
                throw new IOException("SHA-256 verification failed for " + expected.remotePath()
                        + ": expected " + expected.sha256() + ", got " + observed);
            }
            ensureExecutable(staging, target);
            try {
                Files.move(staging, dest, StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE);
            } catch (AtomicMoveNotSupportedException ignored) {
                Files.move(staging, dest, StandardCopyOption.REPLACE_EXISTING);
            }
            return ensureExecutable(dest, target);
        } catch (IOException e) {
            if (Files.isRegularFile(dest)) {
                System.err.println("[smoothstone-bootstrap] Binary update failed (" + formatException(e)
                        + "); reusing cached " + dest.getFileName());
                return ensureExecutable(dest, target);
            }
            throw e;
        } finally {
            Files.deleteIfExists(staging);
        }
    }

    static void verifyEd25519(byte[] payload, String sigHex, String pubKeyHex) throws IOException {
        try {
            byte[] pubRaw = HexFormat.of().parseHex(pubKeyHex);
            byte[] sigRaw = HexFormat.of().parseHex(sigHex);
            if (pubRaw.length != 32 || sigRaw.length != 64) {
                throw new IOException("Invalid Ed25519 key or signature length");
            }
            byte[] spki = new byte[ED25519_SPKI_PREFIX.length + pubRaw.length];
            System.arraycopy(ED25519_SPKI_PREFIX, 0, spki, 0, ED25519_SPKI_PREFIX.length);
            System.arraycopy(pubRaw, 0, spki, ED25519_SPKI_PREFIX.length, pubRaw.length);
            PublicKey pub = KeyFactory.getInstance("Ed25519").generatePublic(new X509EncodedKeySpec(spki));
            Signature sig = Signature.getInstance("Ed25519");
            sig.initVerify(pub);
            sig.update(payload);
            if (!sig.verify(sigRaw)) {
                throw new IOException("Ed25519 signature verification failed for SHA256SUMS.txt");
            }
        } catch (IOException e) {
            throw e;
        } catch (Exception e) {
            throw new IOException("Ed25519 verification error: " + e.getMessage(), e);
        }
    }

    private static byte[] fetchBoundedBytes(HttpClient client, URI uri, long maxBytes)
            throws IOException, InterruptedException {
        HttpRequest req = HttpRequest.newBuilder(uri)
                .timeout(REQUEST_TIMEOUT)
                .header("User-Agent", USER_AGENT)
                .GET()
                .build();
        HttpResponse<InputStream> resp = client.send(req, HttpResponse.BodyHandlers.ofInputStream());
        if (resp.statusCode() < 200 || resp.statusCode() >= 300) {
            try (InputStream ignored = resp.body()) {
                throw new IOException("HTTP " + resp.statusCode() + " from " + uri);
            }
        }
        long deadline = System.nanoTime() + BODY_DEADLINE_NANOS;
        try (InputStream in = resp.body()) {
            java.io.ByteArrayOutputStream out = new java.io.ByteArrayOutputStream();
            byte[] buf = new byte[16384];
            long total = 0;
            int n;
            while ((n = in.read(buf)) >= 0) {
                if (System.nanoTime() > deadline) {
                    throw new IOException("Timed out reading response body from " + uri);
                }
                if (n > 0) {
                    total += n;
                    if (total > maxBytes) {
                        throw new IOException("Response from " + uri + " exceeded " + maxBytes + " bytes");
                    }
                    out.write(buf, 0, n);
                }
            }
            return out.toByteArray();
        }
    }

    private static void downloadFileBounded(HttpClient client, URI uri, Path dest)
            throws IOException, InterruptedException {
        HttpRequest req = HttpRequest.newBuilder(uri)
                .timeout(REQUEST_TIMEOUT)
                .header("User-Agent", USER_AGENT)
                .GET()
                .build();
        HttpResponse<InputStream> resp = client.send(req, HttpResponse.BodyHandlers.ofInputStream());
        if (resp.statusCode() < 200 || resp.statusCode() >= 300) {
            try (InputStream ignored = resp.body()) {
                throw new IOException("HTTP " + resp.statusCode() + " downloading " + uri);
            }
        }
        long deadline = System.nanoTime() + BODY_DEADLINE_NANOS;
        try (InputStream in = resp.body();
                OutputStream out = Files.newOutputStream(
                        dest,
                        StandardOpenOption.CREATE,
                        StandardOpenOption.TRUNCATE_EXISTING,
                        StandardOpenOption.WRITE)) {
            byte[] buf = new byte[65536];
            long total = 0;
            int n;
            while ((n = in.read(buf)) >= 0) {
                if (System.nanoTime() > deadline) {
                    throw new IOException("Timed out downloading " + uri);
                }
                if (n > 0) {
                    total += n;
                    if (total > MAX_BINARY_BYTES) {
                        throw new IOException("Downloaded binary exceeded " + MAX_BINARY_BYTES + " bytes");
                    }
                    out.write(buf, 0, n);
                }
            }
        }
    }

    private static Path ensureExecutable(Path path, PlatformTarget target) {
        if (!target.windows()) {
            makeExecutable(path);
        }
        return path;
    }

    private static void makeExecutable(Path path) {
        try {
            Set<PosixFilePermission> perms = EnumSet.of(
                    PosixFilePermission.OWNER_READ,
                    PosixFilePermission.OWNER_WRITE,
                    PosixFilePermission.OWNER_EXECUTE,
                    PosixFilePermission.GROUP_READ,
                    PosixFilePermission.GROUP_EXECUTE,
                    PosixFilePermission.OTHERS_READ,
                    PosixFilePermission.OTHERS_EXECUTE);
            Files.setPosixFilePermissions(path, perms);
        } catch (UnsupportedOperationException | IOException ignored) {
            // Non-POSIX filesystem or restricted ACL; fall back to java.io.File helper.
            path.toFile().setExecutable(true, false);
        }
    }

    static String sha256File(Path path) throws IOException {
        try {
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            byte[] buf = new byte[65536];
            try (InputStream in = Files.newInputStream(path)) {
                int n;
                while ((n = in.read(buf)) >= 0) {
                    if (n > 0) {
                        md.update(buf, 0, n);
                    }
                }
            }
            return HexFormat.of().formatHex(md.digest());
        } catch (NoSuchAlgorithmException e) {
            throw new IllegalStateException("JVM missing SHA-256", e);
        }
    }

    private static String nextArg(String[] args, int index, String flag) {
        if (index >= args.length) {
            throw new IllegalArgumentException("Missing value after " + flag);
        }
        return args[index];
    }

    private static void printHelp() {
        System.out.println("""
                smoothstone-bootstrap - cross-platform updater shim for smoothstone-pack
                Usage:
                  java -jar smoothstone-bootstrap.jar --pointer <url> [options]

                Options:
                  --pointer <url>             Smoothstone Pack channel pointer URL (required)
                  --fallback <url>            Optional legacy Packwiz pack.toml URL
                  --public-key <hex>          Optional Ed25519 channel public key (hex)
                  --release-public-key <hex>  Optional Ed25519 key to verify SHA256SUMS.txt.sig
                  --mmc-pack <path>           Optional MultiMC/Prism mmc-pack.json to keep updated
                  --dir <path>                Target Minecraft game directory (default: .)
                  --bin-dir <path>            Cache directory for smoothstone-pack binary
                  --side <client|server>      Pack side (default: client)
                  --release-base-url <url>    HTTPS release download base URL (default: GitHub latest)
                  --repair                    Force cryptographic pack verification & repair
                """);
    }
}
