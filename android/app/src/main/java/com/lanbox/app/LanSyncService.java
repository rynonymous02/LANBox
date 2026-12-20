package com.lanbox.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.IBinder;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;

public class LanSyncService extends Service {
    public static final String ACTION_START = "com.lanbox.app.START";
    public static final String ACTION_STOP = "com.lanbox.app.STOP";
    private static final String CHANNEL_ID = "lanbox_sync";
    private static final int NOTIF_ID = 101;

    private static final String MAGIC = "LANBOX1";
    private static final int UDP_PORT = 47830;
    private static final int TCP_PORT = 47831;
    private static final long PEER_TTL_MS = 15000L;

    public static final AtomicBoolean RUNNING = new AtomicBoolean(false);
    public static volatile String ACTIVITY = "Siap.";
    public static volatile String ROLE = "both";
    public static final ConcurrentHashMap<String, Peer> PEERS = new ConcurrentHashMap<>();

    public static final class Peer {
        public final String deviceId;
        public final String deviceName;
        public final String ip;
        public final int tcpPort;
        public final String role;
        public final long lastSeenMs;

        Peer(String deviceId, String deviceName, String ip, int tcpPort, String role, long lastSeenMs) {
            this.deviceId = deviceId;
            this.deviceName = deviceName;
            this.ip = ip;
            this.tcpPort = tcpPort;
            this.role = role;
            this.lastSeenMs = lastSeenMs;
        }
    }

    private ExecutorService pool;
    private ServerSocket serverSocket;
    private DatagramSocket udpSocket;
    private WifiManager.MulticastLock multicastLock;
    private String deviceId;
    private String deviceName;
    private File syncDir;

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String action = intent != null ? intent.getAction() : ACTION_START;
        if (ACTION_STOP.equals(action)) {
            stopSync();
            stopSelf();
            return START_NOT_STICKY;
        }
        startForegroundNotification();
        startSync();
        return START_STICKY;
    }

    @Override
    public void onDestroy() {
        stopSync();
        super.onDestroy();
    }

    private void startForegroundNotification() {
        NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && nm != null) {
            NotificationChannel ch = new NotificationChannel(
                    CHANNEL_ID,
                    getString(R.string.notif_channel_name),
                    NotificationManager.IMPORTANCE_LOW
            );
            nm.createNotificationChannel(ch);
        }
        Notification.Builder nb = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                ? new Notification.Builder(this, CHANNEL_ID)
                : new Notification.Builder(this);
        Notification notif = nb
                .setContentTitle(getString(R.string.app_name))
                .setContentText(getString(R.string.notif_running))
                .setSmallIcon(R.mipmap.ic_launcher)
                .setOngoing(true)
                .build();
        startForeground(NOTIF_ID, notif);
    }

    private void startSync() {
        if (RUNNING.getAndSet(true)) return;
        JSONObject cfg = LanStorage.loadConfig(this);
        deviceId = cfg.optString("device_id", "android");
        deviceName = cfg.optString("device_name", "Android");
        ROLE = cfg.optString("role", "both");
        syncDir = LanStorage.getSyncDir(this);
        ACTIVITY = "Menunggu perangkat.";

        WifiManager wm = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
        if (wm != null) {
            multicastLock = wm.createMulticastLock("lanbox_multicast");
            multicastLock.setReferenceCounted(false);
            try { multicastLock.acquire(); } catch (Exception ignored) {}
        }

        pool = Executors.newCachedThreadPool();
        pool.execute(this::runTcpServer);
        pool.execute(this::runUdpDiscovery);
        pool.execute(this::runLocalWatcher);
    }

    private void stopSync() {
        RUNNING.set(false);
        ACTIVITY = "-";
        PEERS.clear();
        try { if (serverSocket != null) serverSocket.close(); } catch (Exception ignored) {}
        try { if (udpSocket != null) udpSocket.close(); } catch (Exception ignored) {}
        try { if (multicastLock != null && multicastLock.isHeld()) multicastLock.release(); } catch (Exception ignored) {}
        if (pool != null) pool.shutdownNow();
    }

    private void runTcpServer() {
        try {
            serverSocket = new ServerSocket();
            serverSocket.setReuseAddress(true);
            serverSocket.bind(new InetSocketAddress("0.0.0.0", TCP_PORT));
            while (RUNNING.get()) {
                Socket sock = serverSocket.accept();
                pool.execute(() -> handleTcpClient(sock));
            }
        } catch (Exception ignored) {
            if (RUNNING.get()) ACTIVITY = "Koneksi terhenti.";
        }
    }

    private void handleTcpClient(Socket sock) {
        try (Socket s = sock;
             DataInputStream in = new DataInputStream(s.getInputStream());
             DataOutputStream out = new DataOutputStream(s.getOutputStream())) {
            s.setTcpNoDelay(true);
            while (RUNNING.get()) {
                JSONObject frame = readFrame(in);
                String type = frame.optString("type", "");
                if ("Hello".equals(type)) {
                    JSONObject reply = new JSONObject();
                    reply.put("type", "Hello");
                    reply.put("device_id", deviceId);
                    reply.put("device_name", deviceName);
                    writeFrame(out, reply);
                } else if ("ListRequest".equals(type)) {
                    List<File> list = listFilesRecursive(syncDir);
                    JSONObject manifest = LanStorage.loadManifest(syncDir);
                    JSONObject mfFiles = manifest.optJSONObject("files");
                    JSONArray arr = new JSONArray();
                    for (File f : list) {
                        String rel = relPath(syncDir, f);
                        String sender = deviceName;
                        if (mfFiles != null && mfFiles.has(rel)) {
                            sender = mfFiles.getJSONObject(rel).optString("sender", deviceName);
                        }
                        JSONObject m = new JSONObject();
                        m.put("rel_path", rel);
                        m.put("size", f.length());
                        m.put("sha256", "");
                        m.put("modified_unix", f.lastModified() / 1000L);
                        m.put("sender", sender);
                        arr.put(m);
                    }
                    JSONObject resp = new JSONObject();
                    resp.put("type", "ListResponse");
                    resp.put("files", arr);
                    writeFrame(out, resp);
                } else if ("FileRequest".equals(type)) {
                    String reqRel = LanStorage.sanitizeRelPath(frame.optString("rel_path", ""));
                    File target = new File(syncDir, reqRel);
                    if (!reqRel.isEmpty() && target.exists() && target.isFile()) {
                        String sha = LanStorage.computeSha256(target);
                        JSONObject push = new JSONObject();
                        push.put("type", "FilePush");
                        push.put("rel_path", reqRel);
                        push.put("size", target.length());
                        push.put("sha256", sha);
                        push.put("sender_name", deviceName);
                        writeFrame(out, push);
                        byte[] buf = new byte[64 * 1024];
                        try (FileInputStream fis = new FileInputStream(target)) {
                            int n;
                            while ((n = fis.read(buf)) != -1) out.write(buf, 0, n);
                            out.flush();
                        }
                    } else {
                        JSONObject err = new JSONObject();
                        err.put("type", "Error");
                        err.put("message", "File tidak ditemukan");
                        writeFrame(out, err);
                    }
                } else if ("FilePush".equals(type)) {
                    String relPath = frame.optString("rel_path", "");
                    long size = frame.optLong("size", -1);
                    String sha = frame.optString("sha256", "");
                    String sender = frame.optString("sender_name", "Peer");
                    if (size < 0) break;

                    File staged = LanStorage.createStagingFile(syncDir);
                    long rem = size;
                    byte[] buf = new byte[64 * 1024];
                    boolean ok = true;
                    try (FileOutputStream fos = new FileOutputStream(staged)) {
                        while (rem > 0) {
                            int toRead = (int) Math.min(rem, buf.length);
                            int n = in.read(buf, 0, toRead);
                            if (n < 0) { ok = false; break; }
                            fos.write(buf, 0, n);
                            rem -= n;
                        }
                        fos.flush();
                    }
                    if (!ok) {
                        staged.delete();
                        break;
                    }
                    try {
                        LanStorage.CommitResult res = LanStorage.commitStagedFile(syncDir, staged, relPath, size, sha, sender);
                        if ("ok".equals(res.status)) ACTIVITY = "Diterima: " + new File(res.savedAs).getName();
                        else if ("conflict_renamed".equals(res.status)) ACTIVITY = "Konflik aman: " + new File(res.savedAs).getName();
                        JSONObject ack = new JSONObject();
                        ack.put("type", "Ack");
                        ack.put("status", res.status);
                        ack.put("saved_as", res.savedAs);
                        writeFrame(out, ack);
                    } catch (Exception e) {
                        staged.delete();
                        JSONObject err = new JSONObject();
                        err.put("type", "Error");
                        err.put("message", "File ditolak");
                        writeFrame(out, err);
                    }
                }
            }
        } catch (Exception ignored) {}
    }

    private void runUdpDiscovery() {
        try {
            udpSocket = new DatagramSocket(null);
            udpSocket.setReuseAddress(true);
            udpSocket.setBroadcast(true);
            udpSocket.bind(new InetSocketAddress("0.0.0.0", UDP_PORT));
            udpSocket.setSoTimeout(3000);

            byte[] recvBuf = new byte[2048];
            long lastSend = 0;

            while (RUNNING.get()) {
                long now = System.currentTimeMillis();
                if (now - lastSend >= 3000) {
                    lastSend = now;
                    prunePeers(now);
                    JSONObject beacon = new JSONObject();
                    beacon.put("magic", MAGIC);
                    beacon.put("device_id", deviceId);
                    beacon.put("device_name", deviceName);
                    beacon.put("tcp_port", TCP_PORT);
                    beacon.put("role", ROLE);
                    byte[] data = beacon.toString().getBytes(StandardCharsets.UTF_8);
                    try {
                        udpSocket.send(new DatagramPacket(data, data.length, InetAddress.getByName("255.255.255.255"), UDP_PORT));
                    } catch (Exception ignored) {}
                }
                try {
                    DatagramPacket pkt = new DatagramPacket(recvBuf, recvBuf.length);
                    udpSocket.receive(pkt);
                    String txt = new String(pkt.getData(), 0, pkt.getLength(), StandardCharsets.UTF_8);
                    JSONObject obj = new JSONObject(txt);
                    if (MAGIC.equals(obj.optString("magic"))) {
                        String pid = obj.optString("device_id");
                        if (!pid.isEmpty() && !pid.equals(deviceId)) {
                            String pname = obj.optString("device_name", "PC");
                            int port = obj.optInt("tcp_port", TCP_PORT);
                            String prole = obj.optString("role", "both");
                            String ip = pkt.getAddress().getHostAddress();
                            boolean isNew = !PEERS.containsKey(pid);
                            Peer peer = new Peer(pid, pname, ip, port, prole, System.currentTimeMillis());
                            PEERS.put(pid, peer);
                            if (isNew) {
                                ACTIVITY = "Terhubung: " + pname;
                                if ("both".equals(ROLE) && "both".equals(prole)) {
                                    pool.execute(() -> pushAllToPeer(peer));
                                }
                            }
                        }
                    }
                } catch (Exception ignored) {}
            }
        } catch (Exception ignored) {}
    }

    private void runLocalWatcher() {
        Map<String, String> known = new HashMap<>();
        while (RUNNING.get()) {
            try {
                Thread.sleep(2500);
                if (!"both".equals(ROLE)) continue;
                List<File> files = listFilesRecursive(syncDir);
                for (File f : files) {
                    String rel = relPath(syncDir, f);
                    String sha = LanStorage.computeSha256(f);
                    String prev = known.get(rel);
                    if (!sha.equals(prev)) {
                        known.put(rel, sha);
                        long sz = f.length();
                        for (Peer p : PEERS.values()) {
                            if (!"both".equals(p.role)) continue;
                            pushFileToPeer(p, f, rel, sz, sha);
                        }
                    }
                }
            } catch (InterruptedException e) {
                break;
            } catch (Exception ignored) {}
        }
    }

    private void pushAllToPeer(Peer peer) {
        try {
            List<File> files = listFilesRecursive(syncDir);
            for (File f : files) {
                if (!RUNNING.get()) break;
                String rel = relPath(syncDir, f);
                String sha = LanStorage.computeSha256(f);
                pushFileToPeer(peer, f, rel, f.length(), sha);
            }
        } catch (Exception ignored) {}
    }

    private void pushFileToPeer(Peer peer, File file, String rel, long size, String sha) {
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress(peer.ip, peer.tcpPort), 4000);
            s.setTcpNoDelay(true);
            DataOutputStream out = new DataOutputStream(s.getOutputStream());
            DataInputStream in = new DataInputStream(s.getInputStream());

            JSONObject push = new JSONObject();
            push.put("type", "FilePush");
            push.put("rel_path", rel);
            push.put("size", size);
            push.put("sha256", sha);
            push.put("sender_name", deviceName);
            writeFrame(out, push);

            byte[] buf = new byte[64 * 1024];
            try (FileInputStream fis = new FileInputStream(file)) {
                int n;
                while ((n = fis.read(buf)) != -1) out.write(buf, 0, n);
                out.flush();
            }
            JSONObject ack = readFrame(in);
            String st = ack.optString("status");
            if ("ok".equals(st) || "conflict_renamed".equals(st)) {
                ACTIVITY = "Terkirim: " + file.getName();
            }
        } catch (Exception ignored) {}
    }

    public static Peer findHostPeer() {
        prunePeers(System.currentTimeMillis());
        Peer fallback = null;
        for (Peer p : PEERS.values()) {
            if ("host".equals(p.role)) return p;
            if (fallback == null) fallback = p;
        }
        return fallback;
    }

    public static JSONObject fetchHostFilesJson() {
        JSONObject out = new JSONObject();
        Peer host = findHostPeer();
        if (host == null) {
            try { out.put("ok", false); out.put("files", new JSONArray()); } catch (Exception ignored) {}
            return out;
        }
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress(host.ip, host.tcpPort), 4000);
            DataOutputStream outStream = new DataOutputStream(s.getOutputStream());
            DataInputStream inStream = new DataInputStream(s.getInputStream());
            JSONObject req = new JSONObject();
            req.put("type", "ListRequest");
            writeFrame(outStream, req);
            JSONObject resp = readFrame(inStream);
            out.put("ok", true);
            out.put("host_name", host.deviceName);
            out.put("host_role", roleLabel(host.role));
            out.put("files", resp.optJSONArray("files") != null ? resp.optJSONArray("files") : new JSONArray());
        } catch (Exception e) {
            try { out.put("ok", false); out.put("files", new JSONArray()); } catch (Exception ignored) {}
        }
        return out;
    }

    public static String downloadFromHost(File syncDir, String relPath) {
        Peer host = findHostPeer();
        if (host == null) return "Host tidak ditemukan.";
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress(host.ip, host.tcpPort), 5000);
            DataOutputStream outStream = new DataOutputStream(s.getOutputStream());
            DataInputStream inStream = new DataInputStream(s.getInputStream());
            JSONObject req = new JSONObject();
            req.put("type", "FileRequest");
            req.put("rel_path", relPath);
            writeFrame(outStream, req);

            JSONObject head = readFrame(inStream);
            if (!"FilePush".equals(head.optString("type"))) return "Gagal mengunduh.";
            String respRel = head.optString("rel_path", relPath);
            long size = head.optLong("size", 0);
            String sha = head.optString("sha256", "");
            String sender = head.optString("sender_name", host.deviceName);

            File staged = LanStorage.createStagingFile(syncDir);
            long rem = size;
            byte[] buf = new byte[64 * 1024];
            try (FileOutputStream fos = new FileOutputStream(staged)) {
                while (rem > 0) {
                    int toRead = (int) Math.min(rem, buf.length);
                    int n = inStream.read(buf, 0, toRead);
                    if (n < 0) break;
                    fos.write(buf, 0, n);
                    rem -= n;
                }
                fos.flush();
            }
            LanStorage.CommitResult res = LanStorage.commitStagedFile(syncDir, staged, respRel, size, sha, sender);
            if ("conflict_renamed".equals(res.status)) return "Konflik aman: " + res.savedAs;
            if ("skip_identical".equals(res.status)) return "File sudah ada.";
            return "Diunduh: " + res.savedAs;
        } catch (Exception e) {
            return "Gagal mengunduh.";
        }
    }

    public static String uploadFileToHost(File file, String senderName) {
        Peer host = findHostPeer();
        if (host == null) return "Host tidak ditemukan.";
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress(host.ip, host.tcpPort), 5000);
            DataOutputStream outStream = new DataOutputStream(s.getOutputStream());
            DataInputStream inStream = new DataInputStream(s.getInputStream());
            String sha = LanStorage.computeSha256(file);
            JSONObject push = new JSONObject();
            push.put("type", "FilePush");
            push.put("rel_path", file.getName());
            push.put("size", file.length());
            push.put("sha256", sha);
            push.put("sender_name", senderName);
            writeFrame(outStream, push);

            byte[] buf = new byte[64 * 1024];
            try (FileInputStream fis = new FileInputStream(file)) {
                int n;
                while ((n = fis.read(buf)) != -1) outStream.write(buf, 0, n);
                outStream.flush();
            }
            JSONObject ack = readFrame(inStream);
            String st = ack.optString("status");
            String saved = ack.optString("saved_as", file.getName());
            if ("conflict_renamed".equals(st)) return "Konflik aman di Host: " + saved;
            if ("skip_identical".equals(st)) return "Sudah identik di Host.";
            if ("ok".equals(st)) return "Terupload ke Host: " + saved;
            return "Ditolak Host.";
        } catch (Exception e) {
            return "Gagal upload ke Host.";
        }
    }

    public static void prunePeers(long now) {
        for (Map.Entry<String, Peer> e : PEERS.entrySet()) {
            if (now - e.getValue().lastSeenMs > PEER_TTL_MS) {
                PEERS.remove(e.getKey());
            }
        }
    }

    public static JSONArray peersAsJson() {
        prunePeers(System.currentTimeMillis());
        JSONArray arr = new JSONArray();
        for (Peer p : PEERS.values()) {
            try {
                JSONObject o = new JSONObject();
                o.put("name", p.deviceName);
                o.put("role", p.role);
                o.put("role_label", roleLabel(p.role));
                arr.put(o);
            } catch (Exception ignored) {}
        }
        return arr;
    }

    public static String roleLabel(String role) {
        if ("host".equals(role)) return "Host";
        if ("receiver".equals(role)) return "Receiver";
        return "Dua Arah";
    }

    private static List<File> listFilesRecursive(File root) {
        List<File> out = new ArrayList<>();
        walk(root, out);
        return out;
    }

    private static void walk(File dir, List<File> out) {
        File[] list = dir.listFiles();
        if (list == null) return;
        for (File f : list) {
            if (LanStorage.shouldIgnore(f.getName())) continue;
            if (f.isDirectory()) walk(f, out);
            else if (f.isFile()) out.add(f);
        }
    }

    private static String relPath(File root, File f) {
        String r = root.getAbsolutePath();
        String p = f.getAbsolutePath();
        if (p.startsWith(r)) {
            String s = p.substring(r.length()).replace('\\', '/');
            if (s.startsWith("/")) s = s.substring(1);
            return s;
        }
        return f.getName();
    }

    private static void writeFrame(DataOutputStream out, JSONObject obj) throws Exception {
        byte[] bytes = obj.toString().getBytes(StandardCharsets.UTF_8);
        out.writeInt(bytes.length);
        out.write(bytes);
        out.flush();
    }

    private static JSONObject readFrame(DataInputStream in) throws Exception {
        int len = in.readInt();
        if (len <= 0 || len > 4 * 1024 * 1024) throw new IllegalStateException("Bad frame");
        byte[] bytes = new byte[len];
        in.readFully(bytes);
        return new JSONObject(new String(bytes, StandardCharsets.UTF_8));
    }
}
