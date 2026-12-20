# LANBox

Aplikasi pengiriman dan sinkronisasi file lokal (LAN) berbasis Rust dengan manajemen anti timpa dan integrasi Windows Explorer.

## Fitur Utama

- **100% Lokal (LAN)**: Penemuan perangkat dan transfer file langsung di jaringan lokal tanpa internet atau server cloud.
- **Anti Timpa**:
  - Setiap file masuk ditulis melalui staging sementara lalu diverifikasi ukuran dan SHA-256 sebelum dipindahkan.
  - File dengan isi identik dilewati otomatis (tanpa duplikasi).
  - Jika nama file sama namun isi berbeda, file lama tidak ditimpa dan salinannya disimpan ke arsip lokal, sedangkan file baru disimpan dengan nama unik (`nama__pengirim__waktu.ext`).
- **Integrasi Windows Explorer**:
  - Muncul di sidebar Windows Explorer seperti Dropbox/OneDrive (tanpa driver tambahan).
  - Opsi drive virtual tambahan (muncul di This PC) yang dapat diaktifkan atau dilepas dari antarmuka.
- **Antarmuka Minimalis**: GUI Windows native ringan dengan 2 tombol utama (`Mulai`/`Berhenti` dan `Buka Folder`) serta 1 opsi `Drive virtual`.

## Build

```powershell
cargo test
cargo build --release
```

## Penggunaan

Jalankan `target\release\lanbox.exe` untuk membuka antarmuka desktop.

Mode baris perintah opsional:

- `lanbox.exe --headless` : Menjalankan sinkronisasi tanpa jendela.
- `lanbox.exe --pin` / `--unpin` : Memasang atau melepas pintasan sidebar Windows Explorer.
- `lanbox.exe --drive on` / `--drive off` : Memasang atau melepas drive virtual.
- `lanbox.exe --open` : Membuka folder LANBox di Windows Explorer.
- `lanbox.exe --add <file>` : Memasukkan file ke folder dengan pemeriksaan anti timpa.
