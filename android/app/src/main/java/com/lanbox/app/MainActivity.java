package com.lanbox.app;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.StatFs;
import android.provider.OpenableColumns;
import android.provider.Settings;
import android.webkit.JavascriptInterface;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.File;
import java.io.InputStream;
import java.util.Arrays;
import java.util.Comparator;
import java.util.Locale;

public class MainActivity extends Activity {
    private static final int REQ_PICK_FILE = 2001;
    private static final int REQ_PERMS = 2002;
    private WebView webView;

    @SuppressLint("SetJavaScriptEnabled")
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        webView = new WebView(this);
        webView.setBackgroundColor(0xFF08080B);
        WebSettings ws = webView.getSettings();
        ws.setJavaScriptEnabled(true);
        ws.setDomStorageEnabled(true);
        ws.setAllowFileAccess(true);
        webView.setWebViewClient(new WebViewClient());
        webView.addJavascriptInterface(new Bridge(), "AndroidBridge");
        setContentView(webView);

        webView.loadUrl("file:///android_asset/index.html");

        if (Build.VERSION.SDK_INT >= 33) {
            requestPermissions(new String[]{"android.permission.POST_NOTIFICATIONS"}, REQ_PERMS);
        } else if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            requestPermissions(new String[]{
                    android.Manifest.permission.READ_EXTERNAL_STORAGE,
                    android.Manifest.permission.WRITE_EXTERNAL_STORAGE
            }, REQ_PERMS);
        }

        JSONObject initCfg = LanStorage.loadConfig(this);
        if (initCfg.optBoolean("auto_start", false) && !LanSyncService.RUNNING.get()) {
            Intent svc = new Intent(this, LanSyncService.class);
            svc.setAction(LanSyncService.ACTION_START);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                startForegroundService(svc);
            } else {
                startService(svc);
            }
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (webView != null) {
            webView.post(() -> webView.evaluateJavascript("if(typeof refreshData==='function')refreshData();", null));
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_PICK_FILE && resultCode == RESULT_OK && data != null && data.getData() != null) {
            Uri uri = data.getData();
            String name = queryDisplayName(uri);
            File syncDir = LanStorage.getSyncDir(this);
            JSONObject cfg = LanStorage.loadConfig(this);
            String sender = cfg.optString("device_name", "Android");
            try (InputStream is = getContentResolver().openInputStream(uri)) {
                if (is != null) {
                    LanStorage.CommitResult res = LanStorage.ingestStream(syncDir, is, name, sender);
                    String msg = "conflict_renamed".equals(res.status)
                            ? "Konflik aman: " + res.savedAs
                            : "Tersimpan: " + res.savedAs;
                    webView.post(() -> webView.evaluateJavascript(
                            "toast(" + JSONObject.quote(msg) + ");refreshData();", null));
                }
            } catch (Exception e) {
                webView.post(() -> webView.evaluateJavascript("toast('Gagal menyimpan file.');", null));
            }
        }
    }

    private String queryDisplayName(Uri uri) {
        try (Cursor c = getContentResolver().query(uri, null, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                int idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (idx >= 0) return c.getString(idx);
            }
        } catch (Exception ignored) {}
        return "file";
    }

    private boolean hasAllFilesAccess() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            return Environment.isExternalStorageManager();
        }
        return true;
    }

    private File findExternalSdRoot() {
        File primary = Environment.getExternalStorageDirectory();
        File[] extDirs = getExternalFilesDirs(null);
        if (extDirs != null) {
            for (File d : extDirs) {
                if (d == null) continue;
                String p = d.getAbsolutePath();
                int androidIdx = p.indexOf("/Android/");
                if (androidIdx > 0) {
                    File vol = new File(p.substring(0, androidIdx));
                    if (!vol.getAbsolutePath().equals(primary.getAbsolutePath()) && vol.exists()) {
                        return vol;
                    }
                }
            }
        }
        return null;
    }

    private static String formatFreeSpace(File dir) {
        try {
            if (dir == null || !dir.exists()) return "-";
            StatFs sf = new StatFs(dir.getAbsolutePath());
            long bytes = sf.getAvailableBytes();
            if (bytes >= 1073741824L) {
                return String.format(Locale.US, "%.1f GB", bytes / 1073741824.0);
            }
            return String.format(Locale.US, "%.0f MB", bytes / 1048576.0);
        } catch (Exception e) {
            return "-";
        }
    }

    public final class Bridge {
        @JavascriptInterface
        public String getState() {
            JSONObject out = new JSONObject();
            try {
                JSONObject cfg = LanStorage.loadConfig(MainActivity.this);
                File syncDir = LanStorage.getSyncDir(MainActivity.this);
                JSONObject manifest = LanStorage.loadManifest(syncDir);
                JSONObject mfFiles = manifest.optJSONObject("files");
                JSONArray mfArchive = manifest.optJSONArray("archive");
                String own = cfg.optString("device_name", "Android");
                String role = cfg.optString("role", "both");
                File internal = Environment.getExternalStorageDirectory();
                File external = findExternalSdRoot();

                JSONArray filesArr = new JSONArray();
                File[] list = syncDir.listFiles();
                if (list != null) {
                    Arrays.sort(list, Comparator.comparingLong(File::lastModified).reversed());
                    for (File f : list) {
                        if (LanStorage.shouldIgnore(f.getName()) || f.isDirectory()) continue;
                        String sender = own;
                        if (mfFiles != null && mfFiles.has(f.getName())) {
                            sender = mfFiles.getJSONObject(f.getName()).optString("sender", own);
                        }
                        JSONObject item = new JSONObject();
                        item.put("name", f.getName());
                        item.put("abs_path", f.getAbsolutePath());
                        item.put("size", f.length());
                        item.put("sender", sender);
                        item.put("is_local", sender.equalsIgnoreCase(own));
                        filesArr.put(item);
                    }
                }

                JSONArray archArr = new JSONArray();
                if (mfArchive != null) {
                    for (int i = mfArchive.length() - 1; i >= 0; i--) {
                        JSONObject a = mfArchive.optJSONObject(i);
                        if (a == null) continue;
                        JSONObject item = new JSONObject();
                        item.put("name", new File(a.optString("original_rel_path")).getName());
                        item.put("saved_as", a.optString("incoming_saved_as"));
                        item.put("sender", a.optString("incoming_sender"));
                        item.put("size", a.optLong("size", 0));
                        archArr.put(item);
                    }
                }

                JSONArray peers = LanSyncService.peersAsJson();
                out.put("running", LanSyncService.RUNNING.get());
                out.put("activity", LanSyncService.ACTIVITY);
                out.put("device_name", own);
                out.put("role", role);
                out.put("role_label", LanSyncService.roleLabel(role));
                out.put("auto_start", cfg.optBoolean("auto_start", false));
                out.put("peer_count", peers.length());
                out.put("peers", peers);
                out.put("files", filesArr);
                out.put("archive", archArr);
                out.put("internal_free", formatFreeSpace(internal));
                out.put("has_external", external != null);
                out.put("external_free", formatFreeSpace(external));
            } catch (Exception ignored) {}
            return out.toString();
        }

        @JavascriptInterface
        public String listDir(String rootType, String currentPath) {
            JSONObject out = new JSONObject();
            try {
                File root;
                String displayRoot;
                boolean needsPerm = false;
                if ("internal".equals(rootType)) {
                    root = Environment.getExternalStorageDirectory();
                    displayRoot = "Internal";
                    needsPerm = !hasAllFilesAccess();
                } else if ("external".equals(rootType)) {
                    root = findExternalSdRoot();
                    displayRoot = "External";
                    needsPerm = root != null && !hasAllFilesAccess();
                } else {
                    root = LanStorage.getSyncDir(MainActivity.this);
                    displayRoot = "LANBox";
                }

                out.put("needs_permission", needsPerm);
                if (root == null || !root.exists()) {
                    out.put("display_path", displayRoot);
                    out.put("can_up", false);
                    out.put("parent_path", "");
                    out.put("items", new JSONArray());
                    return out.toString();
                }

                File target = (currentPath == null || currentPath.isEmpty()) ? root : new File(currentPath);
                if (!target.exists() || !target.isDirectory()) target = root;

                String rootAbs = root.getAbsolutePath();
                String targetAbs = target.getAbsolutePath();
                boolean canUp = !targetAbs.equals(rootAbs) && targetAbs.startsWith(rootAbs);
                String parentPath = canUp && target.getParentFile() != null ? target.getParentFile().getAbsolutePath() : "";

                JSONObject cfg = LanStorage.loadConfig(MainActivity.this);
                String own = cfg.optString("device_name", "Android");
                JSONObject manifest = LanStorage.loadManifest(LanStorage.getSyncDir(MainActivity.this));
                JSONObject mfFiles = manifest.optJSONObject("files");

                File[] list = target.listFiles();
                JSONArray items = new JSONArray();
                if (list != null) {
                    Arrays.sort(list, (a, b) -> {
                        if (a.isDirectory() != b.isDirectory()) return a.isDirectory() ? -1 : 1;
                        return a.getName().compareToIgnoreCase(b.getName());
                    });
                    for (File f : list) {
                        if ("lanbox".equals(rootType) && LanStorage.shouldIgnore(f.getName())) continue;
                        if (f.getName().startsWith(".") && !"lanbox".equals(rootType)) continue;
                        JSONObject item = new JSONObject();
                        item.put("name", f.getName());
                        item.put("path", f.getAbsolutePath());
                        item.put("is_dir", f.isDirectory());
                        item.put("size", f.isDirectory() ? 0 : f.length());
                        if ("lanbox".equals(rootType) && !f.isDirectory()) {
                            String sender = own;
                            if (mfFiles != null && mfFiles.has(f.getName())) {
                                sender = mfFiles.getJSONObject(f.getName()).optString("sender", own);
                            }
                            item.put("sender", sender);
                            item.put("is_local", sender.equalsIgnoreCase(own));
                        }
                        items.put(item);
                    }
                }

                String rel = targetAbs.equals(rootAbs) ? "" : targetAbs.substring(rootAbs.length());
                out.put("display_path", displayRoot + rel);
                out.put("can_up", canUp);
                out.put("parent_path", parentPath);
                out.put("items", items);
            } catch (Exception ignored) {}
            return out.toString();
        }

        @JavascriptInterface
        public boolean toggleSync() {
            Intent intent = new Intent(MainActivity.this, LanSyncService.class);
            if (LanSyncService.RUNNING.get()) {
                intent.setAction(LanSyncService.ACTION_STOP);
                startService(intent);
                return false;
            } else {
                intent.setAction(LanSyncService.ACTION_START);
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    startForegroundService(intent);
                } else {
                    startService(intent);
                }
                return true;
            }
        }

        @JavascriptInterface
        public void setRole(String role) {
            String clean = ("host".equals(role) || "receiver".equals(role)) ? role : "both";
            JSONObject cfg = LanStorage.loadConfig(MainActivity.this);
            try {
                cfg.put("role", clean);
                LanStorage.saveConfig(MainActivity.this, cfg);
            } catch (Exception ignored) {}
            LanSyncService.ROLE = clean;
        }

        @JavascriptInterface
        public boolean toggleAutoStart() {
            JSONObject cfg = LanStorage.loadConfig(MainActivity.this);
            boolean next = !cfg.optBoolean("auto_start", false);
            try {
                cfg.put("auto_start", next);
                LanStorage.saveConfig(MainActivity.this, cfg);
            } catch (Exception ignored) {}
            return next;
        }

        @JavascriptInterface
        public String importLocalFile(String path) {
            try {
                File src = new File(path);
                if (!src.exists() || !src.isFile()) return "File tidak ditemukan.";
                JSONObject cfg = LanStorage.loadConfig(MainActivity.this);
                String own = cfg.optString("device_name", "Android");
                String role = cfg.optString("role", "both");
                if ("receiver".equals(role) && LanSyncService.findHostPeer() != null) {
                    return LanSyncService.uploadFileToHost(src, own);
                }
                LanStorage.CommitResult res = LanStorage.ingestFile(LanStorage.getSyncDir(MainActivity.this), src, own);
                if ("conflict_renamed".equals(res.status)) return "Konflik aman: " + res.savedAs;
                if ("skip_identical".equals(res.status)) return "File sudah identik.";
                return "Terkirim ke LANBox: " + res.savedAs;
            } catch (Exception e) {
                return "Gagal menyalin file.";
            }
        }

        @JavascriptInterface
        public String getHostFiles() {
            return LanSyncService.fetchHostFilesJson().toString();
        }

        @JavascriptInterface
        public String downloadFromHost(String relPath) {
            return LanSyncService.downloadFromHost(LanStorage.getSyncDir(MainActivity.this), relPath);
        }

        @JavascriptInterface
        public void pickFileToImport() {
            Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
            intent.addCategory(Intent.CATEGORY_OPENABLE);
            intent.setType("*/*");
            startActivityForResult(intent, REQ_PICK_FILE);
        }

        @JavascriptInterface
        public void openPath(String path) {
            try {
                File f = new File(path);
                if (!f.exists() || f.isDirectory()) return;
                Uri uri = LocalFileProvider.uriForFile(f);
                String mime = getContentResolver().getType(uri);
                Intent intent = new Intent(Intent.ACTION_VIEW);
                intent.setDataAndType(uri, mime != null ? mime : "*/*");
                intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
                startActivity(intent);
            } catch (Exception ignored) {}
        }

        @JavascriptInterface
        public void requestStoragePermission() {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                try {
                    Intent i = new Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION);
                    i.setData(Uri.parse("package:" + getPackageName()));
                    startActivity(i);
                } catch (Exception e) {
                    startActivity(new Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION));
                }
            }
        }
    }
}
