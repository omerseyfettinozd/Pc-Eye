# Pc-Eye: durum, rakipler ve yol haritası (2026-12-28)

`MIMARI_V4.md` §4'ün devamıdır (F0–F10). Rakip bilgileri depolardan ve resmi belgelerden okundu; rakipler
bu turda **çalıştırılmadı**. Ölçülmemiş hiçbir üstünlük burada iddia edilmez.

## 1. Özet

1. **Teknik çekirdek sağlam.** Son commit'ten (2026-11-21) beri gerileme yok: 104 + 3 test geçti, araç ölçümü 31/31.
2. **Pazar altı haftada değişti.** Linux'ta artık yalnız değiliz: yalıtılmış masaüstü, toplu adım, tarif ve
   erişilebilirlik ağacı rakiplerde de var. 1 Kasım tarihli "hiçbiri sunmuyor" tespitinin yarısı geçersiz.
3. **Kapalı kaynak devler Linux'ta hâlâ yok.** Claude ve ChatGPT bilgisayar kullanımı yalnız macOS ve Windows'ta.
4. **En büyük eksiğimiz yetenek değil, güven ve dağıtım.** `LICENSE` dosyası, CI, sürüm ve tek komutla kurulum yok;
   koruma katmanında gerçek açıklar var.
5. **Sıra:** güvenlik → sürüm → yeniden ölçüm → kullanıcı denetimi → diğer masaüstleri → Chromium.

## 2. Pc-Eye'ın durumu

| Alan | Durum | Kanıt |
| --- | --- | --- |
| Testler | 104 birim, 3 entegrasyon geçti; `wm` derleniyor | 2026-12-28 koşusu |
| Araç ölçümü | 31/31, kullanıcı ekranına sızıntı 0/31 | `evals/results/20261228-232036-yhprobe-probe.json` |
| Ajan ölçümü | Haiku 60/60 (masaüstü), 72/72 (web) | Kasım ölçümü, bu turda tekrarlanmadı |
| Yalıtılmış oturum | Hyprland değişkenleri olmadan da açıldı, uygulama başlattı, ekranı okudu | 2026-12-28 denemesi; gerçek GNOME/KDE'de denenmedi |
| Güvenlik | Koruma, yalıtım ve yasak liste katmanlarında açık vardı; doğrulananlar kapandı | §4, F11 |
| Dağıtım | Kaynaktan elle derleme; lisans dosyası, CI ve sürüm yok | depo |

Eski yol haritasından kalanlar: AT-SPI veri yolu yalıtımı (F7), OSWorld Calc alt kümesi (F10; koşucu yazıldı, hiç
koşulmadı), ikinci dış masaüstü rakibi ve Sonnet tekrarı (F10), web dörtlü kıyasının tekrarı, günlük Firefox'taki
imzalı eklentinin 0.1.1'den 0.3.0'a güncellenmesi (AMO anahtarı kullanıcıda).

## 3. Rakipler

### 3.1 Kapalı kaynak

| Ürün | Linux | Arka planda çalışma | Algı | Bizden iyi olduğu yer |
| --- | --- | --- | --- | --- |
| [Claude](https://code.claude.com/docs/en/computer-use) | [Yok](https://code.claude.com/docs/en/desktop-linux) | macOS 15+ var; Windows'ta plana bağlı | Ekran görüntüsü | Uygulama başına izin, uygulama türüne göre erişim düzeyi, Esc ile durdurma |
| [ChatGPT / Codex](https://learn.chatgpt.com/docs/computer-use) | Yok | macOS var; Windows ön planda | Belgede ekran görüntüsü | Uygulama izni, telefondan izleme ve yönlendirme |
| [Gemini API](https://blog.google/innovation-and-ai/models-and-research/gemini-models/introducing-computer-use-gemini-3-5-flash/) | Belirtilmemiş | Belirtilmemiş | Görme | Geri alınamaz işlemde onay, enjeksiyon sezince durma |
| [Copilot Studio](https://techcommunity.microsoft.com/blog/copilot-studio-blog/computer-using-agents-in-microsoft-copilot-studio-are-now-generally-available/4519427) | Belirtilmemiş | Belirtilmemiş | Görme | İzin listesi, ne gördüğünü ve neye tıkladığını gösteren geçmiş |
| [Simular Sai](https://www.simular.ai/alternatives/best-autonomous-computers) | Bulut masaüstü | Var (bulut) | Belirtilmemiş | Görevi koda derleyip tekrar oynatma, zamanlama, telefondan onay |

Gemini masaüstü uygulaması ve Antigravity yalnız ikincil haberlerden biliniyor (macOS), doğrulanamadı.

### 3.2 Açık kaynak, Linux masaüstü

| Araç | Yıldız | Güçlü yanı | Bize karşı zayıf yanı |
| --- | --- | --- | --- |
| [cua-driver](https://github.com/trycua/cua) | 37 bin (tüm depo) | Üç işletim sistemi, SDK, izin kipleri, kendi ölçüm seti | Hyprland arka plan desteği deneysel |
| [computer-use-linux](https://github.com/agent-sh/computer-use-linux) | 1,2 bin | GNOME, KDE, Hyprland, niri, COSMIC, Sway, X11; tek komutla kurulum; ekranda etkinlik göstergesi | Yayımlanmış ölçüm görülmedi |
| [agent-workspace-linux](https://github.com/agent-sh/agent-workspace-linux) | 261 | Altı arka uçlu gizli masaüstü, tarifler, duraklat/durdur düğmeli canlı izleyici | Yalnız yalıtılmış masaüstü |
| [hypruse](https://github.com/IlyasKhallouki/hypruse) | 100 | Tam bizim nişimiz; AUR, salt okunur kip, kapsam sınırı, acil durdurma, eylem günlüğü | Python; yalıtılmış kompozitör yok |
| [agent-kwin](https://github.com/isac322/agent-kwin) | 103 | KDE'de sanal oturum | Yalnız KDE |
| [wayland-mcp](https://github.com/alex-oleshkevich/wayland-mcp) | 3 | İç içe oturum, iz kaydı | Kasım ölçümünde 45/60 (0.5.2; şimdi 0.6.0) |

Tarayıcı tarafında [agent-browser](https://github.com/vercel-labs/agent-browser) (57 bin yıldız) 0.26'dan 0.45'e çıktı ve
Firefox desteği ekledi; köprümüzün doğrudan rakibi oldu. Playwright MCP 0.0.88'de. Kasım web ölçümümüz bu sürümler için geçersiz.

### 3.3 Farkımız ne?

**Hâlâ bize özgü görünen** (dört ana Linux rakibinin README'sinde arandı; bulunmaması kesin kanıt değil):
- Arka plan durumu: açılan portlar, çöken süreçler, dosya ve servis olayları, ses.
- Rakiplerle başa baş, yayımlanmış ölçüm.
- Oturum açık günlük Firefox'ta eklentiyle numaralı DOM özeti.

**Artık fark sayılmaz:** yalıtılmış masaüstü, tek çağrıda çok adım, tarif, OCR, eylem sonrası doğrulama.

**Geride olduğumuz:** kurulum kolaylığı, Hyprland dışı masaüstleri, Chromium/Electron, salt okunur kip ve kapsam sınırı,
genel eylem günlüğü (bizde yalnız tarayıcıda), canlı izleyip devralma, acil durdurma, İngilizce belge.

**Konum önerisi:** "Linux'ta ajanın yalnız ekranı değil bütün sistemi gördüğü, ölçülmüş ve denetlenebilir bilgisayar kullanımı."
Masaüstü sayısında cua ile yarışmak yerine bu üç kelimede (sistem, ölçüm, denetim) önde olmak.

## 4. Denetim sonucu

Helium 10 kapsamda 80, Neon en riskli iki parçada 12 bulgu verdi (3 kritik, 33 yüksek, 51 orta, 5 düşük; modellerin kendi
derecelendirmesi). En ciddi 14 sorun kodda doğrulandı, ikisi canlı üretildi. Kalanlar **henüz doğrulanmadı**.
Doğrulanmamış bulguların ayrıntısı burada yayımlanmaz. Sınıflar:

| Sınıf | Etki |
| --- | --- |
| Girdi koruması | Bazı durumlarda reddetmek yerine izin veriyor; odak doğrulanmadan yazılıyor |
| Uygulama başlatma kısıtı | Kara liste yaklaşımı yetersiz |
| Oturum yalıtımı | Geçersiz ayar kullanıcının masaüstüne düşebiliyor; pano geçmişi ayrılmamış |
| Tarayıcı köprüsü | Yasak liste ve gizli alan süzgecinde boşluklar |
| Veri doğruluğu | Olay akışında sessiz kayıp, bayat önbellek, numara yeniden kullanımı |
| Dayanıklılık | Zaman aşımından sonra süren eylem, sınırsız bellek ayırma |

## 5. Yol haritası

Her faz ölçüm setinde gerileme olmadan ve kabul ölçütü tutunca kapanır.

### F11 — Güven temeli (önce bu)

| # | İş | Kabul ölçütü |
| --- | --- | --- |
| 1 | Korumalar kapalı-başarısız: çözülemeyen hedef, geçersiz oturum adı, bozuk yapılandırma hata döner | Her biri için önce düşen, sonra geçen test |
| 2 | Uygulama başlatmada kara liste yerine izin listesi (`.desktop` girdileri + kullanıcının eklediği) | Bilinen bütün kaçış örnekleri reddedilir; ölçüm setindeki uygulamalar açılır |
| 3 | Girdiden hemen önce odak ve korumanın yeniden denetimi | Odak değişimi testinde yanlış pencereye 0 tuş |
| 4 | Yalıtım: pano geçmişi ve AT-SPI veri yolu oturuma özel | Oturumdan kullanıcı panosu ve pencereleri okunamaz |
| 5 | Tarayıcı: gerçek URL ayrıştırıcı, çerçeve düzeyinde yasak liste, gizli alan süzgeci | Kötü niyetli sayfa seti (`evals/fixtures/web/hostile-*`) |
| 6 | İptal edilebilir eylemler; olay akışında kayıp bildirimi | Zaman aşımından sonra 0 girdi; kayıp her zaman raporlanır |
| 7 | Kalan bulguların elenmesi | Her biri düzeltildi ya da gerekçeyle kapandı |

**Durum (2026-12-28, ilk dilim):** doğrulanmış 14 sorun kapandı; ölçüm 31/31, sızıntı 0.

- 1, 2, 3, 5 ve 6 tamam. 4'ün pano kısmı tamam, **AT-SPI veri yolu yalıtımı kaldı**. 7 (doğrulanmamış bulgular) kaldı.
- Uygulama başlatma artık kurulu masaüstü uygulamalarıyla sınırlı. Geliştirilen bir uygulama için kullanıcı
  `~/.config/pc-eye/launch-allow` dosyasına yolu (dosya ya da klasör) bir satır olarak ekler.

**Durum (2026-12-29):** 4 ve 7 de tamam; F11 kapandı. Oturumun erişilebilirlik yolu artık kendine özel
(`dbus-daemon` yoksa kullanıcınınki paylaşılır).

- Bilinen sınır: uçbirim argümansız açılabilir ve ajan içine yazabilir. Bunu kapsam sınırı (F14) çözer.
- Uzun metin yazılırken odak yalnız başta denetlenir; yazma ortasında çalınan odak yakalanmaz.
- Zaman aşımına uğrayan tarayıcı programı artık her adımda denetlenir ve sürmez (F14).

### F12 — Kurulabilir sürüm (v0.4)

- `LICENSE` (Cargo'da zaten MIT), CI (test, clippy, `wm` derlemesi), etiketli sürüm ve hazır ikililer.
- `pc-eye init`: MCP kaydı, skill kurulumu, `doctor`. Ardından AUR paketi ve Claude Code eklentisi.
- İngilizce README, kısa tanıtım kaydı, `SECURITY.md`. Eski "V2/V3" adlarının temizliği.
- **Kabul:** temiz bir Arch kurulumunda tek komutla kurulup ilk görev tamamlanır.
- **Durum:** kod ve CI hazır. Sürüm etiketi ve AUR yayını kullanıcı kararı; temiz kurulumda denenmedi.

### F13 — Yeniden ölçüm (F12 ile paralel yürüyebilir)

- Masaüstü: cua-driver, computer-use-linux, hypruse; aynı model, görev ve yalıtım.
- Web: agent-browser 0.45, Playwright MCP 0.0.88. Hazır olan OSWorld Calc koşucusu ilk kez koşulur.
- En az bir rakibin kendi görevleri de eklenir; ev sahibi avantajı böyle azalır.
- **Kabul:** `LEADERBOARD.md` yenilenir; kaybettiğimiz görevler de yazılır. Sonuç F15–F17'nin sırasını değiştirebilir.
- **Durum (2026-12-29):** tamam (OSWorld Calc hariç). cua'nın kendi 13 görevinde pc-eye 39/39 (cua-driver ve hypruse
  38/39, computer-use-linux 34/39); web'de Playwright MCP 72/72, pc-eye 71/72, agent-browser 67/72; masaüstünde
  pc-eye 57/60, düzeltmeden sonra 60/60; hypruse 56/60, computer-use-linux 42/60, cua-driver 39/60.
- Ölçümün bulduğu pc-eye hataları düzeltildi: ilk sayfa okumasında eksik içerik, hayali 76 px kayma, tıklama
  sonucunun erken okunması.
- Kalan: OSWorld Calc (görev dosyalarının indirilmesi onay ister).

### F14 — Kullanıcı denetimi

- Salt okunur kip, uygulama/pencere kapsamı, acil durdurma kısayolu.
- Bütün araçları kapsayan eylem günlüğü (yazılan metin maskeli), geri alınamaz eylemde onay.
- Ajan oturumunu canlı izleme, duraklatma ve devralma (`pc-eye serve` üzerine).
- **Kabul:** durdurma sonrası 200 ms içinde girdi kesilir; günlükten bir görev baştan sona izlenebilir.
- **Durum (2026-12-29):** tamam; izleme paneli `pc-eye serve`. Durdurma kısayolunu kullanıcı kendi bağlar.

### F15 — Hyprland dışına açılma

- Önce yalnız **yalıtılmış oturum**: `pc-eye-wm` kendi kompozitörümüz, bu yüzden ucuz. GNOME ve KDE'de sanal makinede dene.
- Kullanıcının kendi masaüstünü yönetmek Hyprland'de kalır; diğerlerine talep görülürse bakılır.
- **Kabul:** GNOME ve KDE'de araç ölçümü en az 28/31.
- **Durum:** KDE'nin kompozitörü (gizli `kwin_wayland`, Hyprland değişkenleri kaldırılmış) altında 31/31,
  sızıntı 0; hiç kompozitör yokken de oturum açılıyor. Aynı makinede yapıldı; GNOME ve gerçek kurulum denenmedi.

### F16 — Chromium ve Electron

- Eklentinin Chromium sürümü (Manifest V3) ya da CDP; hangisi, küçük bir denemeyle seçilir.
- Electron uygulamalarında (VS Code, Discord) erişilebilirlik ağacını açma.
- **Kabul:** web ölçüm seti Chromium'da da geçer.
- **Durum (2026-12-29):** tamam. MV3 eklentisi Firefox betiklerini aynen kullanır; web seti Chrome 159'da 29/29.
  Electron ve Chromium uygulamaları pc-eye ile açılınca arayüz ağacını verir (Obsidian ile denendi). Discord,
  VS Code, Chromium ve Brave denenmedi.

### F17 — Farkı derinleştirme

- Sistem gözlemini ürünleştirme: "uygulamayı çalıştır, çökerse nedenini bul" tek çağrıda (günlük + coredump + port + ekran).
- Tariflerin paylaşılabilir ve sitesine bağlı olması; zamanlanmış çalıştırma.
- Kullanıcının masaüstünde imleci almadan arka plan eylemi (hypruse ve computer-use-linux'ta var).
- **Durum:** `pc-eye diagnose` ve siteye bağlı, dışa/içe aktarılabilir tarifler tamam. Zamanlanmış çalıştırma
  yapılmadı. İmleçsiz eylem kısmen var: `click-ui --prefer-dbus` ve `--set-text`; genel çözüm yapılmadı.

### Şimdilik yapılmayacaklar

Yerel dil/görsel model (2026-11-15 kararı), Windows/macOS, bulut masaüstü, dokunmatik jestler, video kaydı.

## 6. Orkestrasyon

| İş | Kim |
| --- | --- |
| F11 koruma, yalıtım ve iptal çekirdeği; bütün testler | Opus |
| F12 paketleme, F14 izleyici, F16 eklenti | Sonnet (tek klasör) |
| Kötü niyetli sayfa seti, CI dosyaları, tekil küçük düzeltmeler | Ember |
| Her dilimin denetimi / güvenlik dilimlerinde ikinci denetim | Helium / Neon |

## 7. Bu incelemenin sınırları

- Rakipler çalıştırılmadı; yetenekler kendi belgelerinden alındı, yıldızlar 2026-12-28 tarihlidir.
- Ajan (model) katmanı bu turda ölçülmedi; Kasım sayıları kullanıldı.
- Hyprland'sız deneme aynı makinede ortam değişkenleri kaldırılarak yapıldı; gerçek GNOME/KDE değildir.
