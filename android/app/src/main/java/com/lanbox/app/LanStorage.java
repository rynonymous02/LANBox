package com.lanbox.app;

import android.content.Context;
import android.os.Build;
import android.os.Environment;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.text.SimpleDateFormat;
import java.util.Date;
import java.util.Locale;
import java.util.UUID;

public final class LanStorage {
    public static final String INTERNAL_DIR = ".lanbox";
    public static final String ARCHIVE_DIR = "archive";
    public static final String STAGING_DIR = "staging";
    public static final String CONFIG_FILE = "config.json";
    public static final String MANIFEST_FILE = "manifest.json";

    private static final Object LOCK = new Object();

    private LanStorage() {}

    public static File getSyncDir(Context ctx) {
        File docs = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOCUMENTS);
        File dir = new File(docs, "LANBox");
        if (!dir.exists() && !dir.mkdirs()) {
            File fallback = new File(ctx.getExternalFilesDir(null), "LANBox");
            if (!fallback.exists()) fallback.mkdirs();
            dir = fallback;
        }
        ensureSubdirs(dir);
        return dir;
    }

    public static void ensureSubdirs(File syncDir) {
        File internal = new File(syncDir, INTERNAL_DIR);
        new File(internal, ARCHIVE_DIR).mkdirs();
        new File(internal, STAGING_DIR).mkdirs();
    }

    public static JSONObject loadConfig(Context ctx) {
        File syncDir = getSyncDir(ctx);
        File cfgFile = new File(new File(syncDir, INTERNAL_DIR), CONFIG_FILE);
        if (cfgFile.exists()) {
            try {
                return new JSONObject(readText(cfgFile));
            } catch (Exception ignored) {}
        }
        JSONObject cfg = new JSONObject();
        try {
            String model = sanitizeLabel(Build.MODEL != null ? Build.MODEL : "Android");
            cfg.put("device_id", UUID.randomUUID().toString());
            cfg.put("device_name", model);
            cfg.put("role", "both");
            writeText(cfgFile, cfg.toString(2));
        } catch (Exception ignored) {}
        return cfg;
    }

    public static void saveConfig(Context ctx, JSONObject cfg) {
        File syncDir = getSyncDir(ctx);
        File cfgFile = new File(new File(syncDir, INTERNAL_DIR), CONFIG_FILE);
        try {
            writeText(cfgFile, cfg.toString(2));
        } catch (Exception ignored) {}
    }

    public static JSONObject loadManifest(File syncDir) {
        File mf = new File(new File(syncDir, INTERNAL_DIR), MANIFEST_FILE);
        if (mf.exists()) {
            try {
                JSONObject obj = new JSONObject(readText(mf));
                if (!obj.has("files")) obj.put("files", new JSONObject());
                if (!obj.has("archive")) obj.put("archive", new JSONArray());
                return obj;
            } catch (Exception ignored) {}
        }
        JSONObject empty = new JSONObject();
        try {
            empty.put("files", new JSONObject());
            empty.put("archive", new JSONArray());
        } catch (Exception ignored) {}
        return empty;
    }

    public static void saveManifest(File syncDir, JSONObject manifest) {
        File internal = new File(syncDir, INTERNAL_DIR);
        internal.mkdirs();
        File tmp = new File(internal, "manifest.json.tmp");
        File dst = new File(internal, MANIFEST_FILE);
        try {
            writeText(tmp, manifest.toString(2));
            if (dst.exists()) dst.delete();
            tmp.renameTo(dst);
        } catch (Exception ignored) {}
    }

    public static File createStagingFile(File syncDir) {
        File staging = new File(new File(syncDir, INTERNAL_DIR), STAGING_DIR);
        staging.mkdirs();
        return new File(staging, UUID.randomUUID().toString() + ".part");
    }

    public static final class CommitResult {
        public final String status;
        public final String savedAs;

        public CommitResult(String status, String savedAs) {
            this.status = status;
            this.savedAs = savedAs;
        }
    }

    public static CommitResult commitStagedFile(
            File syncDir,
            File stagedFile,
            String requestedRel,
            long expectedSize,
            String expectedSha,
            String senderName
    ) throws Exception {
        String cleanRel = sanitizeRelPath(requestedRel);
        if (cleanRel.isEmpty()) {
            stagedFile.delete();
            throw new IllegalArgumentException("Nama file tidak valid");
        }

        synchronized (LOCK) {
            if (stagedFile.length() != expectedSize) {
                stagedFile.delete();
                throw new IllegalStateException("Ukuran file tidak sesuai");
            }
            String actualSha = computeSha256(stagedFile);
            if (!actualSha.equalsIgnoreCase(expectedSha)) {
                stagedFile.delete();
                throw new IllegalStateException("Integritas file tidak sesuai");
            }

            File target = new File(syncDir, cleanRel);
            File parent = target.getParentFile();
            if (parent != null && !parent.exists()) parent.mkdirs();

            String safeSender = sanitizeLabel(senderName);
            String ts = new SimpleDateFormat("yyyyMMdd-HHmmss", Locale.US).format(new Date());
            JSONObject manifest = loadManifest(syncDir);
            JSONObject files = manifest.getJSONObject("files");
            JSONArray archive = manifest.getJSONArray("archive");

            if (!target.exists()) {
                moveAtomic(stagedFile, target);
                putFileMeta(files, cleanRel, expectedSize, actualSha, target.lastModified() / 1000L, safeSender);
                saveManifest(syncDir, manifest);
                return new CommitResult("ok", cleanRel);
            }

            String existingSha = computeSha256(target);
            if (existingSha.equalsIgnoreCase(actualSha)) {
                stagedFile.delete();
                putFileMeta(files, cleanRel, expectedSize, actualSha, target.lastModified() / 1000L, safeSender);
                saveManifest(syncDir, manifest);
                return new CommitResult("skip_identical", cleanRel);
            }

            // Anti-overwrite: archive existing snapshot and save incoming under unique sender-tagged name.
            String archiveRel = makeUniqueName(new File(new File(syncDir, INTERNAL_DIR), ARCHIVE_DIR), cleanRel, "prev", ts);
            File archiveDst = new File(new File(new File(syncDir, INTERNAL_DIR), ARCHIVE_DIR), archiveRel);
            if (archiveDst.getParentFile() != null) archiveDst.getParentFile().mkdirs();
            copyFile(target, archiveDst);

            String conflictRel = makeUniqueName(syncDir, cleanRel, safeSender, ts);
            File conflictDst = new File(syncDir, conflictRel);
            if (conflictDst.getParentFile() != null) conflictDst.getParentFile().mkdirs();
            moveAtomic(stagedFile, conflictDst);

            JSONObject archEntry = new JSONObject();
            archEntry.put("original_rel_path", cleanRel);
            archEntry.put("archive_rel_path", archiveRel);
            archEntry.put("sha256", existingSha);
            archEntry.put("size", target.length());
            archEntry.put("archived_at", ts);
            archEntry.put("incoming_sender", safeSender);
            archEntry.put("incoming_saved_as", conflictRel);
            archive.put(archEntry);

            putFileMeta(files, conflictRel, expectedSize, actualSha, conflictDst.lastModified() / 1000L, safeSender);
            saveManifest(syncDir, manifest);
            return new CommitResult("conflict_renamed", conflictRel);
        }
    }

    public static CommitResult ingestStream(
            File syncDir,
            InputStream in,
            String fileName,
            String senderName
    ) throws Exception {
        File staged = createStagingFile(syncDir);
        MessageDigest md = MessageDigest.getInstance("SHA-256");
        long total = 0;
        byte[] buf = new byte[64 * 1024];
        try (FileOutputStream fos = new FileOutputStream(staged)) {
            int n;
            while ((n = in.read(buf)) != -1) {
                fos.write(buf, 0, n);
                md.update(buf, 0, n);
                total += n;
            }
            fos.flush();
        }
        String sha = toHex(md.digest());
        return commitStagedFile(syncDir, staged, fileName, total, sha, senderName);
    }

    public static CommitResult ingestFile(File syncDir, File source, String senderName) throws Exception {
        try (FileInputStream fis = new FileInputStream(source)) {
            return ingestStream(syncDir, fis, source.getName(), senderName);
        }
    }

    public static boolean shouldIgnore(String name) {
        String lower = name.toLowerCase(Locale.US);
        return lower.equals(INTERNAL_DIR)
                || lower.equals("desktop.ini")
                || lower.equals("thumbs.db")
                || lower.startsWith("~$")
                || lower.endsWith(".tmp")
                || lower.endsWith(".part");
    }

    public static String sanitizeRelPath(String raw) {
        if (raw == null) return "";
        String norm = raw.replace('\\', '/').trim();
        while (norm.startsWith("/")) norm = norm.substring(1);
        String[] parts = norm.split("/");
        StringBuilder out = new StringBuilder();
        for (String p : parts) {
            if (p.isEmpty() || p.equals(".") || p.equals("..") || p.equalsIgnoreCase(INTERNAL_DIR)) {
                continue;
            }
            String clean = p.replaceAll("[<>:\"|?*\\x00-\\x1F]", "_").trim();
            if (clean.isEmpty()) continue;
            if (out.length() > 0) out.append('/');
            out.append(clean);
        }
        return out.toString();
    }

    public static String sanitizeLabel(String raw) {
        if (raw == null) return "Android";
        String s = raw.replaceAll("[^a-zA-Z0-9\\-_\\s]", "").trim().replaceAll("\\s+", "-");
        if (s.isEmpty()) return "Android";
        return s.length() > 32 ? s.substring(0, 32) : s;
    }

    public static String computeSha256(File file) throws Exception {
        MessageDigest md = MessageDigest.getInstance("SHA-256");
        byte[] buf = new byte[64 * 1024];
        try (FileInputStream fis = new FileInputStream(file)) {
            int n;
            while ((n = fis.read(buf)) != -1) {
                md.update(buf, 0, n);
            }
        }
        return toHex(md.digest());
    }

    private static void putFileMeta(JSONObject files, String rel, long size, String sha, long mtime, String sender) throws Exception {
        JSONObject m = new JSONObject();
        m.put("rel_path", rel);
        m.put("size", size);
        m.put("sha256", sha);
        m.put("modified_unix", mtime);
        m.put("sender", sender);
        files.put(rel, m);
    }

    private static String makeUniqueName(File root, String rel, String tag, String ts) {
        int slash = rel.lastIndexOf('/');
        String dir = slash >= 0 ? rel.substring(0, slash) : "";
        String file = slash >= 0 ? rel.substring(slash + 1) : rel;
        int dot = file.lastIndexOf('.');
        String stem = dot > 0 ? file.substring(0, dot) : file;
        String ext = dot > 0 ? file.substring(dot + 1) : "";

        for (int i = 0; i < 1000; i++) {
            String base = i == 0 ? (stem + "__" + tag + "__" + ts) : (stem + "__" + tag + "__" + ts + "_" + (i + 1));
            String name = ext.isEmpty() ? base : (base + "." + ext);
            String candidate = dir.isEmpty() ? name : (dir + "/" + name);
            if (!new File(root, candidate).exists()) {
                return candidate;
            }
        }
        return stem + "__" + UUID.randomUUID().toString() + (ext.isEmpty() ? "" : ("." + ext));
    }

    private static void moveAtomic(File src, File dst) throws Exception {
        if (src.renameTo(dst)) return;
        copyFile(src, dst);
        src.delete();
    }

    public static void copyFile(File src, File dst) throws Exception {
        byte[] buf = new byte[64 * 1024];
        try (FileInputStream in = new FileInputStream(src); FileOutputStream out = new FileOutputStream(dst)) {
            int n;
            while ((n = in.read(buf)) != -1) {
                out.write(buf, 0, n);
            }
            out.flush();
        }
    }

    private static String toHex(byte[] bytes) {
        char[] hex = "0123456789abcdef".toCharArray();
        char[] out = new char[bytes.length * 2];
        for (int i = 0; i < bytes.length; i++) {
            int v = bytes[i] & 0xFF;
            out[i * 2] = hex[v >>> 4];
            out[i * 2 + 1] = hex[v & 0x0F];
        }
        return new String(out);
    }

    private static String readText(File file) throws Exception {
        ByteArrayOutputStream bos = new ByteArrayOutputStream();
        byte[] buf = new byte[8192];
        try (FileInputStream fis = new FileInputStream(file)) {
            int n;
            while ((n = fis.read(buf)) != -1) bos.write(buf, 0, n);
        }
        return new String(bos.toByteArray(), StandardCharsets.UTF_8);
    }

    private static void writeText(File file, String text) throws Exception {
        try (FileOutputStream fos = new FileOutputStream(file)) {
            fos.write(text.getBytes(StandardCharsets.UTF_8));
            fos.flush();
        }
    }
}
