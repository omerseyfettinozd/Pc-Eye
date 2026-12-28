# Kıyas tablosu

## F13: yeni rakiplerle yeniden ölçüm (2026-12-29)

Aynı makine, aynı model (claude-haiku-5-5), görev başına 3 koşu, seed 1229. Başarı uygulamanın gerçek
durumundan denetlenir. Kullanıcının ekranına sızıntı bütün tamamlanan koşularda 0.

### cua'nın kendi 13 temel görevi (ev sahibi rakip)

Görev metni, sayfa ve denetim [trycua/cua](https://github.com/trycua/cua) `cua-bench-basic`ten (`3fa95509`).

| Sistem | Başarı | Toplam süre | Medyan | Görev başı $ |
| --- | --- | --- | --- | --- |
| **pc-eye** (yeni) | **39/39** | **329 s** | **7.6 s** | **$0.0029** |
| pc-eye (önceki sürüm, `10d3a37`) | 39/39 | 466 s | 8.6 s | $0.0049 |
| cua-driver 0.87.0 | 38/39 | 555 s | 10.6 s | $0.0045 |
| hypruse 0.17.1 | 38/39 | 604 s | 13.1 s | $0.0043 |
| computer-use-linux 0.7.77 | 34/39 | 606 s | 11.8 s | $0.0113 |

Aradaki bir pc-eye derlemesi 38/39 yaptı (`cua-toggle-switch`); kaybın nedeni olan ilk okuma hatası
"yeni" sürümde düzeltildi. Üç rakip de sağ tık menüsünde koşu kaybetti; computer-use-linux
sürükle-bırakta 0/3.

### Masaüstü (kendi 20 görevimiz)

| Sistem | Başarı | GUI (15 görev) | Arka plan (5 görev) | Toplam süre | Medyan | Görev başı $ |
| --- | --- | --- | --- | --- | --- | --- |
| **pc-eye** (düzeltilmiş, `6138aa3`) | 60/60 | 45/45 | 15/15 | 670 s | 7.9 s | $0.0030 |
| pc-eye (düzeltmeden önce, `01ed39c`) | 57/60 | 42/45 | 15/15 | 784 s | 9.0 s | $0.0041 |
| hypruse 0.17.1 | 56/60 | 44/45 | 12/15 | 1220 s | 15.4 s | $0.0052 |
| computer-use-linux 0.7.77 | 42/60 | 42/45 | 0/15 | 1791 s | 13.9 s | $0.0193 |
| cua-driver 0.87.0 | 39/60 | 39/45 | 0/15 | 948 s | 11.6 s | $0.0054 |

Rakiplerle aynı anda koşan pc-eye sürümü 57/60 yaptı: `hard-settings` 1/3, `hard-wizard` 2/3. İkisinde de
tıklamanın sonucu uygulama oturmadan okunuyor, ajan yeniden tıklıyordu. Hata bu görevlerde bulunup
düzeltildi, ardından tur baştan koşuldu; yani 60/60, bu görevleri gördükten sonraki sonuçtur ve süresi daha
az yüklü makinede ölçülmüş olabilir. Rakiplere böyle bir düzeltme turu verilmedi.

Önde olmadığımız yerler: hypruse, düzeltmeden önceki sürümü GUI'de geçti (44/45'e 42/45); `live-youtube-play`de
hypruse medyanda daha hızlı. hypruse arka plan görevlerini uçbirim açıp komut çalıştırarak yaptı (12/15);
diğer iki rakipte bu bilgileri okuyacak yol yoktu.

| Görev | pc-eye | hypruse | computer-use-linux | cua-driver |
| --- | --- | --- | --- | --- |
| crash-signal | 3/3  8.1s | 2/3  35.5s | 0/3  9.8s | 0/3  6.7s |
| download-wait | 3/3  10.7s | 2/3  74.6s | 0/3  26.5s | 0/3  11.2s |
| hard-cross-app | 3/3  7.7s | 3/3  10.8s | 3/3  13.0s | 3/3  11.7s |
| hard-dolphin-move | 3/3  33.0s | 3/3  35.0s | 3/3  92.7s | 3/3  60.2s |
| hard-kate-save-as | 3/3  15.2s | 3/3  20.8s | 0/3  300.0s | 3/3  29.3s |
| hard-process-form | 3/3  10.7s | 3/3  26.4s | 0/3  11.9s | 0/3  10.4s |
| hard-settings | 3/3  11.4s | 3/3  24.8s | 3/3  46.5s | 0/3  26.4s |
| hard-web-long | 3/3  5.8s | 3/3  22.5s | 3/3  9.7s | 3/3  11.7s |
| hard-web-validation | 3/3  10.2s | 3/3  11.9s | 3/3  13.9s | 3/3  12.0s |
| hard-wizard | 3/3  15.9s | 2/3  18.0s | 3/3  16.7s | 3/3  22.2s |
| live-youtube-play | 3/3  24.6s | 3/3  19.1s | 3/3  32.6s | 3/3  24.3s |
| logs-journal | 3/3  5.7s | 2/3  21.6s | 0/3  10.2s | 0/3  7.8s |
| ocr-canvas-read | 3/3  3.6s | 3/3  5.0s | 3/3  4.6s | 3/3  5.4s |
| recipe-web-form | 3/3  6.4s | 3/3  11.3s | 3/3  18.0s | 3/3  13.9s |
| terminal-read | 3/3  3.6s | 3/3  6.4s | 3/3  5.9s | 0/3  8.8s |
| ui-click-button | 3/3  4.6s | 3/3  5.4s | 3/3  7.4s | 3/3  7.8s |
| ui-form-fill | 3/3  7.1s | 3/3  14.0s | 3/3  23.4s | 3/3  15.7s |
| web-form-fill | 3/3  8.1s | 3/3  12.1s | 3/3  17.0s | 3/3  12.9s |
| web-table-read | 3/3  3.7s | 3/3  5.7s | 3/3  5.5s | 3/3  4.8s |
| xray-port | 3/3  4.3s | 3/3  28.3s | 0/3  8.3s | 0/3  6.7s |

### Web (24 görev)

| Sistem | Başarı | Toplam süre | Medyan | Görev başı $ |
| --- | --- | --- | --- | --- |
| **Playwright MCP 0.0.88** | **72/72** | 913 s | 11.5 s | $0.0019 |
| pc-eye (web profili + Firefox köprüsü) | 71/72 | **767 s** | **9.9 s** | **$0.0014** |
| agent-browser 0.45.1 | 67/72 | 1105 s | 12.4 s | $0.0021 |

pc-eye'nin eksik koşusu `web-console-network`: tarayıcı köprüsü bağlanmadı (kurulum hatası, ajan hiç
başlamadı). agent-browser: `web-cross-frame` 0/3, `web-drag-drop` 1/3. Playwright MCP'nin medyanda daha
hızlı olduğu görevler: ext-hover, ext-js-confirm, ext-table, web-dialog-accept, web-forms-extra,
web-snapshot-scope, web-upload.

### Koşullar ve sınırlar

- Rakipler `evals/rival_sandbox.py` ile kum havuzunda koştu: ev klasörü, ağ, sistem günlüğü ve
  `/dev/uinput` kapalı. Uinput kullanıcının gerçek imlecini oynatırdı; computer-use-linux'un koordinat
  tıklaması bu yüzden çalışmadı ve sonucu olduğundan düşük olabilir.
- cua-driver genel wlroots yolunda, ön plan kipinde koştu; Hyprland eklentisi kurulmadı. Bu yolda
  erişilebilirlik ağacı olmayan pencereyi (kitty) listede görmedi: `terminal-read` 0/3 bundandır.
- Süreler paralel koşularda ölçüldü; model servisinin hızı da değişir. Küçük farklar gürültü sayılmalı.
- İlk masaüstü turu geçersiz sayıldı ve kullanılmadı: bir görevin penceresi sonrakine sızıyordu, eş
  zamanlı oturumlar aynı izleme klasörünü paylaşıyordu. İkisi de düzeltilip tur baştan koşuldu.
- OSWorld Calc koşulmadı.

Kaynak dosyalar: `evals/results/20261229-*-f13{c,g,h,s,w}-*-agent.json`.

## F10: dış rakip kıyası (2026-11-15)

Aynı makine, aynı model (claude-haiku-5-5), aynı 20 görev × 3 tekrar, rastgele değerler; başarı
uygulamanın gerçek durumundan denetlenir. Her koşu kullanıcının ekranından yalıtılmış oturumda
(sızıntı: üç sistemde de 0/60).

- **pc-eye**: bugünkü sürüm, varsayılan pc-eye-wm oturumu.
- **wayland-mcp** v0.5.2 ([alex-oleshkevich/wayland-mcp](https://github.com/alex-oleshkevich/wayland-mcp),
  kaynaktan derlendi; erişilebilirlik ağacı + OCR + wlroots girdi/yakalama, 49 araç): iç içe Hyprland
  oturumunda, "host" hedefi o oturum. OCR modelleri yazarın HF deposundan (varsayılan S3 sunucusu 403).
- **ekran görüntüsü + koordinat**: computer use / CUA mimarisi; model yalnız ekran görüntüsü görür,
  fare ve klavyeyle koordinata göre çalışır (pc-eye'nin vision + input araçlarıyla).

| Sistem | Başarı | Toplam süre | Medyan | Görev başı girdi token | Görev başı $ |
| --- | --- | --- | --- | --- | --- |
| **pc-eye** | **60/60** | **1271 s** | **14.7 s** | **86K** | **$0.0037** |
| wayland-mcp | 45/60 | 2325 s | 26.8 s | 528K | $0.0127 |
| ekran görüntüsü + koordinat | 37/60 | 1503 s | 20.0 s | 121K | $0.0054 |

Ayrım: **GUI görevleri (16)** pc-eye 48/48 · wayland-mcp 43/48 · ekran görüntüsü 37/48.
**Arka plan görevleri (4: servis günlüğü, port, çöken süreç, indirme beklemesi)** pc-eye 12/12 ·
wayland-mcp 2/12 · ekran görüntüsü 0/12 — rakiplerde bu bilgileri okuyan araç yok (gerçek yetenek farkı).

Sınırlar: görevleri biz tasarladık (ev sahibi avantajı olabilir); tek dış rakip; OSWorld alt kümesi
henüz koşulmadı; ekran görüntüsü tabanı Anthropic'in referans uygulaması değil, aynı mimarinin
pc-eye araçlarıyla taklidi.

| Görev | wayland-mcp | pc-eye | ekran görüntüsü |
| --- | --- | --- | --- |
| crash-signal | 0/3  18.2s | 3/3  14.5s | 0/3  18.3s |
| download-wait | 2/3  55.6s | 3/3  14.7s | 0/3  90.3s |
| hard-cross-app | 0/3  18.4s | 3/3  15.0s | 2/3  31.8s |
| hard-dolphin-move | 3/3  75.2s | 3/3  52.8s | 3/3  34.8s |
| hard-kate-save-as | 3/3  31.6s | 3/3  20.0s | 3/3  20.8s |
| hard-process-form | 3/3  21.6s | 3/3  12.0s | 0/3  15.5s |
| hard-settings | 1/3  41.6s | 3/3  22.6s | 0/3  37.0s |
| hard-web-long | 3/3  41.7s | 3/3  12.5s | 3/3  21.1s |
| hard-web-validation | 3/3  39.0s | 3/3  18.6s | 3/3  23.7s |
| hard-wizard | 3/3  35.9s | 3/3  29.3s | 3/3  27.3s |
| live-youtube-play | 3/3 190.1s | 3/3  66.6s | 1/3  55.1s |
| logs-journal | 0/3  18.0s | 3/3  10.1s | 0/3  12.7s |
| ocr-canvas-read | 3/3   7.7s | 3/3  12.3s | 3/3   6.7s |
| recipe-web-form | 3/3  27.4s | 3/3  14.1s | 3/3  22.5s |
| terminal-read | 3/3  12.0s | 3/3   9.6s | 3/3   8.4s |
| ui-click-button | 3/3  12.3s | 3/3  13.1s | 3/3   9.6s |
| ui-form-fill | 3/3  32.3s | 3/3  15.5s | 1/3  24.7s |
| web-form-fill | 3/3  31.8s | 3/3  27.5s | 3/3  20.8s |
| web-table-read | 3/3  10.3s | 3/3   8.8s | 3/3   7.7s |
| xray-port | 0/3  13.7s | 3/3  10.3s | 0/3  13.7s |

Kaynak dosyalar: 20261115-205624-f10r-wayland-mcp-agent.json, 20261115-224353-f10q-agent.json,
20261115-220120-f10x-pixels-agent.json


Aynı makine (CachyOS + Hyprland), aynı görevler, rastgele değerler; başarı uygulamanın gerçek
durumundan denetlenir. Görevler ajana ayrılmış iç içe Hyprland oturumunda koşar.
Ortak görevler (7): hard-cross-app, hard-dolphin-move, hard-kate-save-as, hard-settings, hard-web-long, hard-web-validation, hard-wizard.

| Sistem | Model | Başarı | Medyan süre | Görev başı $ (ort.) | Medyan tur | Ajan sızıntısı |
| --- | --- | --- | --- | --- | --- | --- |
| pc-eye (erişilebilirlik + eylem programı + doğrulama) | claude-haiku-5-5 | 21/21 (100%) | 21.7 s | $0.005 | 10 | 0/21 |
| pc-eye (erişilebilirlik + eylem programı + doğrulama) | claude-sonnet-5-5 | 21/21 (100%) | 24.2 s | $0.049 | 6 | 0/21 |
| piksel tabanı (yalnız ekran görüntüsü + fare/klavye; computer-use/CUA mimarisi) | claude-sonnet-5-5 | 19/21 (90%) | 18.9 s | $0.075 | 10 | 0/21 |

## Görev bazında (başarı · medyan süre · ortalama $)

| Görev | full/haiku-5-5 | full/sonnet-5-5 | pixels/sonnet-5-5 |
| --- | --- | --- | --- |
| hard-cross-app | 3/3 · 11 s · $0.002 | 3/3 · 17 s · $0.036 | 1/3 · 11 s · $0.045 |
| hard-dolphin-move | 3/3 · 51 s · $0.013 | 3/3 · 56 s · $0.085 | 3/3 · 19 s · $0.074 |
| hard-kate-save-as | 3/3 · 23 s · $0.005 | 3/3 · 29 s · $0.049 | 3/3 · 18 s · $0.055 |
| hard-settings | 3/3 · 34 s · $0.004 | 3/3 · 32 s · $0.062 | 3/3 · 27 s · $0.130 |
| hard-web-long | 3/3 · 11 s · $0.002 | 3/3 · 12 s · $0.026 | 3/3 · 14 s · $0.058 |
| hard-web-validation | 3/3 · 17 s · $0.003 | 3/3 · 17 s · $0.040 | 3/3 · 19 s · $0.077 |
| hard-wizard | 3/3 · 24 s · $0.005 | 3/3 · 31 s · $0.043 | 3/3 · 19 s · $0.085 |

Kaynak dosyalar: 20261101-200615-g9h-agent.json, 20261101-200615-g9s-agent.json, 20261101-201745-p2-pixels-agent.json

## Tarayıcı görevleri (köprü vs erişilebilirlik ağacı)

Aynı makine (CachyOS + Hyprland), aynı görevler, rastgele değerler; başarı uygulamanın gerçek
durumundan denetlenir. Görevler ajana ayrılmış iç içe Hyprland oturumunda koşar.
Ortak görevler (6): hard-cross-app, hard-web-long, hard-web-validation, live-youtube-play, web-form-fill, web-table-read.

| Sistem | Model | Başarı | Medyan süre | Görev başı $ (ort.) | Medyan tur | Ajan sızıntısı |
| --- | --- | --- | --- | --- | --- | --- |
| pc-eye (erişilebilirlik + eylem programı + doğrulama) | claude-haiku-5-5 | 21/21 (100%) | 11.9 s | $0.003 | 4 | 0/21 |
| pc-eye + tarayıcı köprüsü (Firefox DOM, pc_eye_browser) | claude-haiku-5-5 | 18/18 (100%) | 9.0 s | $0.003 | 4 | 0/18 |

### Görev bazında (başarı · medyan süre · ortalama $)

| Görev | full/haiku-5-5 | full+bridge/haiku-5-5 |
| --- | --- | --- |
| hard-cross-app | 6/6 · 10 s · $0.003 | 3/3 · 10 s · $0.003 |
| hard-web-long | 3/3 · 9 s · $0.002 | 3/3 · 6 s · $0.002 |
| hard-web-validation | 3/3 · 15 s · $0.003 | 3/3 · 15 s · $0.002 |
| live-youtube-play | 3/3 · 26 s · $0.007 | 3/3 · 41 s · $0.007 |
| web-form-fill | 3/3 · 12 s · $0.002 | 3/3 · 9 s · $0.002 |
| web-table-read | 3/3 · 6 s · $0.001 | 3/3 · 6 s · $0.001 |

Kaynak dosyalar: 20261115-004335-aga-merged-agent.json, 20261115-004335-agb-bridge-agent.json

Not: Araç seviyesinde (probe, model yok) köprü form doldurmayı 2858 → 824 ms, doğrulamalı formu
3133 → 1015 ms, 150 satırlık listede aramayı 143 → 30 ms, tablo okumayı 56 → 15 ms'ye indirdi.
Ajan süresine model düşünme süresi hâkim; köprü kazancı en çok uzun sayfada ve formda görünür.
YouTube'da köprülü koşu yavaş: Shorts sayfasında birden çok `video` öğesi var, ajan oynayanı
bulana kadar ek tur harcadı (başarı etkilenmedi).
