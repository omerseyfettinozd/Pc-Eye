# PC-Eye (`v0.3.0` — Full White-Box OS Observability & Deterministic Director Engine)

[English](README.md)

**PC-Eye V3**, yapay zeka modellerinin (LLM / VLM ajanlarının) Linux (`Wayland` / `Hyprland`) işletim sistemini **kör ekran görüntüsü tahminleriyle (Black-Box)** değil, işletim sisteminin tüm iç katmanlarını **Tam Beyaz Kutu (Full White-Box)** olarak anlık izleyerek ve deterministik biçimde yöneterek kullanması için geliştirilmiş **saf Rust (`pure-Rust`)** tek-binary çekirdektir.

---

## 5 Göz (5-Eyes Observability) + 1 Yönetmen (Deterministic Director)

| Katman | Modül | V3.0 Yetenekleri |
| :--- | :--- | :--- |
| **Göz 1: Kompozitör & Uzay** | [`src/eyes/compositor.rs`](src/eyes/compositor.rs) | Doğrudan Hyprland UNIX soketi (`.socket.sock` & `.socket2.sock`, `<0.5ms`), monitör/workspace/pencere topolojisi, `layer-shell` (`waybar`, `rofi`, `dunst`), `AuthGuard` (`polkit`/`gpg` kilit tespiti), `ProtectedWindow` koruması, Hyprland kısayol (`binds`) keşfi |
| **Göz 2a: Semantik UI, Bellek-İçi OCR & Terminal Ekranı** | [`src/eyes/ui_atspi.rs`](src/eyes/ui_atspi.rs), [`src/eyes/ocr.rs`](src/eyes/ocr.rs) | Otomatik `org.a11y.Status.IsEnabled=true` aktivasyonu, `AT-SPI2` erişilebilirlik ağacı, **Pencere-İçi -> Global Koordinat Çözücü**, **64-bit State Bitmask & Value okuyucu**, D-Bus `Action.DoAction(0)` & `EditableText.SetTextContents`, **Sıfır-Disk Bellek-İçi OCR (`grim PPM -> tesseract eng+tur TSV` ifade gruplayıcı: Electron/oyun/Canvas pencerelerindeki tüm metinleri koordinatlarıyla çıkarır)**, ve **Terminal PTY + Görünür Ekran Satırları (`visible_lines`)** |
| **Göz 2b: Diferansiyel Vizyon & SoM** | [`src/eyes/vision.rs`](src/eyes/vision.rs) | Sıfır-disk (`grim -t ppm -` pipe) görüntü işleme, 64-bit `dHash`, kareler arası `pixel_diff_pct` değişim yüzdesi, bölgesel `zoom`, **Set-of-Marks (`--marks`)** numaralı kutu çizimi (AT-SPI2 + OCR + yüksek kontrastlı görsel kontrol kutusu dedektörü) ve **kare dizisi (`--frames`)** ile animasyon izleme |
| **Göz 3: Süreç Kümesi & GPU X-Ray** | [`src/eyes/process_xray.rs`](src/eyes/process_xray.rs) | Uygulama süreç soy ağacı (`AppCluster` + `cgroup`), `p50/p95/p99` spike istatistikleri, açık dosyalar (`/proc/<pid>/fd`), canlı `TCP/UDP` soket tablosu (`/proc/net/*`), Linux PSI (`/proc/pressure/*`), çift GPU telemetrisi (`NVIDIA RTX` + `AMD Radeon`) |
| **Göz 4: Birleşik Log, Coredump & Bildirim** | [`src/eyes/logs_notify.rs`](src/eyes/logs_notify.rs) | `systemd-journald` JSON logları + `pc-eye launch` uygulama `stdout/stderr` kayıtları (`app_logs/*.log`) + **`coredumpctl` süreç çökme röntgeni (`SIGSEGV`/`SIGABRT`)** + `dunstctl history` masaüstü bildirimlerinin tek kronolojik akışta birleştirilmesi |
| **Göz 5: Ses, Fiziksel PCM, WAV Kaydı & MPRIS** | [`src/eyes/audio_pipewire.rs`](src/eyes/audio_pipewire.rs) | `PipeWire` aktif ses akışları, **`pw-record` ile gerçek fiziksel PCM 16-bit ses sinyali (`rms_dbfs`, `peak_dbfs`, `audible_signal`)**, **Masaüstü Ses Kaydedici (`audio --op record --arg <ms>` -> `.wav`)**, **D-Bus MPRIS medya ve aktif tarayıcı URL (`xesam:url`) okuyucu**, ve ses/medya kontrolü |
| **Yönetmen (Director) & Kara Kutu Daemon** | [`src/director/`](src/director/), [`src/daemon/`](src/daemon/) | **Yalıtılmış sanal ekran (`display`: kullanıcının ekranına bitişik olmayan headless çıkış, hedefli `window fullscreen`)**, Saf-Rust Wayland `zwlr_virtual_pointer_v1` + `zwp_virtual_keyboard_v1` (dinamik `memfd` XKB keymap ile tam Türkçe/UTF-8 dizgi yazımı), **Zengin Çok-Formatlı Pano (`MIME`, `chromium/x-source-url`, `cliphist` geçmişi, `--file` ile görsel/dosya kopyalama, `--restore-id`)**, **Kesintisiz Arka Plan `pc-eye daemon` (`.socket2.sock` Kara Kutu kaydedicisi)**, Watchdog korumalı `freeze`/`thaw` ve çok-modlu `wait` (`visual_settle`, `log_match`, `ui_match`, `port_open`) |

---

## Kurulum ve Çalıştırma

```bash
cargo test
cargo build --release
install -m 755 target/release/pc-eye ~/.local/bin/pc-eye
```

### Sinir ağı OCR (isteğe bağlı, F6b)

Daemon ve MCP sunucusu, aşağıdaki dosyalar varsa tesseract yerine PP-OCRv5 (ONNX Runtime) kullanır;
yoksa tesseract'a düşer. `pc-eye doctor` → `neural_ocr` kurulumu gösterir. `PCEYE_OCR=tesseract` kapatır.

```bash
M=~/.local/share/pc-eye/models/ppocrv5; mkdir -p $M
for f in pp-ocrv5_mobile_det.onnx latin_pp-ocrv5_mobile_rec.onnx ppocrv5_latin_dict.txt; do
  curl -sSL --fail -o $M/$f https://github.com/GreatV/oar-ocr/releases/download/v0.3.0/$f; done
O=~/.local/share/pc-eye/onnxruntime; mkdir -p $O
curl -sSL --fail https://github.com/microsoft/onnxruntime/releases/download/v1.30.1/onnxruntime-linux-x64-1.30.1.tgz | tar xz -C $O
```

GPU (NVIDIA, isteğe bağlı): CUDA 13 + cuDNN 9 kütüphaneleri `~/.local/share/pc-eye/cuda/lib`'de ve
ONNX Runtime'ın CUDA derlemesi varsa sinir ağı OCR'ı GPU'da çalışır (yoksa CPU). `PCEYE_OCR_GPU=0` kapatır.

Model yalnız tek bir paylaşılan süreçte yaşar: daemon ve her `pc-eye mcp` (her MCP istemcisi kendi sürecini
açar) tanımayı `$XDG_RUNTIME_DIR/pc-eye/ocr.sock` üzerinden `pc-eye ocr-server`'a gönderir. Sunucu MCP'nin
ilk araç çağrısında arka planda açılır, `PCEYE_OCR_IDLE_SECS` (varsayılan 300) boşta kalınca kapanır; VRAM
istemci sayısından bağımsızdır (ısınmış ~0,6 GB, tam ekran OCR sonrası ~0,8 GB, boşta 0). Sunucuya
ulaşılamazsa istemci süreç içi CPU motoruna düşer. `PCEYE_OCR_SHARED=0` eski süreç içi motoru kullanır.

```bash
curl -sSL --fail https://github.com/microsoft/onnxruntime/releases/download/v1.30.1/onnxruntime-linux-x64-gpu_cuda13-1.30.1.tgz | tar xz -C $O
W=$(mktemp -d); pip download --no-deps --only-binary :all: -d $W nvidia-cuda-runtime nvidia-cublas nvidia-curand nvidia-cudnn-cu13 nvidia-cuda-nvrtc
L=~/.local/share/pc-eye/cuda/lib; mkdir -p $L
for w in $W/*.whl; do python3 -c "import zipfile,sys,os
z=zipfile.ZipFile(sys.argv[1])
for n in z.namelist():
    if '/lib/' in n and '.so' in n: open(os.path.join(sys.argv[2],os.path.basename(n)),'wb').write(z.read(n))" $w $L; done
```

### pc-eye-wm: ajana özel kompozitör (F7)

`wm/` krateindeki Smithay kompozitörü ajan oturumunu Hyprland yerine çalıştırır: ekrana hiç çizmez,
uygulamaların tamponlarını doğrudan okur (yakalama ~4 ms), girdiyi hedef yüzeye kaynağında verir,
"durdu" kararını kare sessizliğinden verir. Kullanıcının Hyprland'ine hiç dokunmaz.

```bash
(cd wm && cargo build --release) && install -m 755 wm/target/release/pc-eye-wm ~/.local/bin/
pc-eye session start agent                     # varsayılan arka uç wm; eskisi: --backend hyprland / PC_EYE_BACKEND=hyprland
PC_EYE_SESSION=agent pc-eye launch -- kate
```

### Temel CLI Komutları

```bash
# Çalıştır, çökerse nedenini bul: çıkış kodu/sinyal, yığın izi, son çıktı; yaşıyorsa pencere ve portlar
pc-eye diagnose -- ./uygulamam

# Acil durdurma (bir kısayola bağlayın), devam, yapılanların günlüğü (yazılan metin maskeli)
pc-eye stop; pc-eye resume; pc-eye actions --last 20

# Ajanları tarayıcında canlı izle, duraklat, devral (uçbirimde yazan adresi aç, paylaşma)
pc-eye serve

# Köprüyü Chrome'da aç (ayrı ajan profili)
pc-eye browser launch --browser chrome --url https://example.com

# Ajanı sınırla: yalnız okuma, yalnız belirli pencere/uygulama, geri alınamaz tıklamada onay
pc-eye mcp --read-only | --scope kate | --confirm

# Tarif paylaş: tarayıcı tarifi yalnız kaydedildiği sitede oynar; içe aktarılanı önce okuyun
pc-eye recipe export <id> > form.json; pc-eye recipe import form.json; pc-eye recipe show <id>

# Sistem yetenek, OCR, AT-SPI2, GPU ve arka plan daemon kontrolü
pc-eye doctor

# Tek çağrıda birleşik masaüstü, sistem sağlığı (CPU/RAM/PSI/GPU), ses/MPRIS ve delta olay özeti
pc-eye context

# Hedef pencerenin AT-SPI2 veya Otomatik Bellek-İçi OCR (eng+tur) UI elemanları ve Terminal ekran satırları
pc-eye ui --window 0x55fd87a5cad0 --max-elements 20

# Set-of-Marks numaralı görsel yakalama + dHash + pixel_diff_pct
pc-eye vision --marks

# Kare dizisi: animasyonun ne zaman durduğu, kareler arası değişim (zero-disk)
pc-eye vision --frames 10 --interval-ms 100

# Kullanıcının ekranından yalıtılmış sanal (headless) ekran: uygulamayı orada aç, tam ekran yap
pc-eye display create --name AGENT-1 --mode 1920x1080@60   # workspace_id döner
pc-eye launch --workspace <workspace_id> -- <uygulama>
pc-eye window fullscreen --window <adres>                  # yalnız o pencere; --arg on|max|off|toggle
pc-eye display mode --name AGENT-1 --mode 1920x2400@30     # uzun sayfayı tek karede yakala
pc-eye display remove --name AGENT-1

# Süreç kümesi (AppCluster), açık dosyalar ve aktif ağ soketleri röntgeni
pc-eye xray --pid 1234

# Birleşik journald + uygulama stdout/stderr + coredumpctl çökmeleri + masaüstü bildirim geçmişi
pc-eye logs --limit 20

# PipeWire ses akışları + gerçek fiziksel PCM ses sinyali (dBFS) + MPRIS medya/URL + WAV ses kaydı
pc-eye audio
pc-eye audio --op record --arg 3000
pc-eye audio --op play-pause

# Semantik UI / OCR metni tıklama / doğrudan D-Bus DoAction / metin yazma
pc-eye click-ui --name "New Conversation"
pc-eye click-ui --mark 3

# Saf-Rust Wayland sanal fare ve klavye (Türkçe/UTF-8 destekli)
pc-eye input click --x 640 --y 360
pc-eye input type --text "Merhaba Dünya! ŞĞÜÖÇİ"
pc-eye input key --keys "Ctrl+Shift+P"

# Zengin Pano (MIME türleri, kaynak URL, cliphist geçmişi, görsel/dosya kopyalama)
pc-eye director clipboard
pc-eye director clipboard --file /path/to/image.png
pc-eye director clipboard --restore-id 16

# Hyprland kısayollarını keşfetme ve tetikleme
pc-eye director binds
pc-eye director use-bind --text "SUPER+Return"

# Kör sleep yerine deterministik çok-modlu bekleme (AT-SPI2 ve OCR destekli)
pc-eye wait visual_settle --timeout-ms 3000
pc-eye wait ui_match --match "Tamamlandı" --timeout-ms 5000
pc-eye wait port_open --match "8080" --timeout-ms 5000

# Tarayıcı köprüsü: sayfayı DOM'dan oku (~20 ms), numaralı ref ile tıkla/yaz
pc-eye browser launch --url https://example.com     # ajan Firefox'u (ayrı profil, eklenti otomatik)
pc-eye browser snapshot --query "gönder"            # [e12] button "Gönder" ...
pc-eye browser type --ref e7 --text "Ali Veli" && pc-eye browser click --ref e12
pc-eye browser wait --text "Kaydedildi" --timeout-ms 3000
pc-eye browser click --name "Gönder"                # ref yerine görünen ad; --args '{"real":true}' gerçek imleç
pc-eye browser run --args '{"steps":[{"op":"type","name":"Ad Soyad","text":"Ali"},{"op":"click","name":"Gönder"}]}'
pc-eye browser pack                                  # imzalanmaya hazır XPI (günlük Firefox için)
# Günlük Firefox'a kalıcı kurulum (bir kez): AMO API anahtarıyla imzala, xpi'yi Firefox'ta aç → "Ekle"
#   npx web-ext sign --channel unlisted --source-dir ~/.local/share/pc-eye/extension \
#     --artifacts-dir ~/.local/share/pc-eye/signed --api-key "$AMO_JWT_ISSUER" --api-secret "$AMO_JWT_SECRET"
#   firefox ~/.local/share/pc-eye/signed/*.xpi       # yeni imza için manifest sürümünü artır
pc-eye browser status                                # connected:true → köprü günlük Firefox'ta hazır
pc-eye browser stop

# Canlı Web Gözlem Paneli (http://127.0.0.1:7777)
pc-eye serve --port 7777
```
