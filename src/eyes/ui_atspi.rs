use crate::daemon::ring_buffer::now_ms;
use crate::eyes::{a11y_events, atspi_bus};
use crate::eyes::compositor::{capture_desktop_state, resolve_window_ref};
use crate::eyes::process_xray::collect_app_cluster;
use crate::protocol::types::{TerminalContext, UiElement, UiTreeReport, WindowInfo};
use anyhow::{anyhow, Result};
use serde_json::Value;
use futures_util::future::join_all;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::fd::AsRawFd;
use std::process::Command;
use std::time::{Duration, Instant};

const TERMINAL_CLASSES: &[&str] = &[
    "kitty",
    "alacritty",
    "foot",
    "wezterm",
    "org.wezfurlong.wezterm",
    "ghostty",
    "konsole",
    "org.kde.konsole",
    "gnome-terminal",
    "xterm",
    "urxvt",
    "terminator",
    "tilix",
];

/// K1 Kuralı: Hyprland oturumunda AT-SPI2 erişilebilirlik veri yolunu (`IsEnabled = true`) zorunlu olarak etkinleştirir.
pub fn ensure_atspi_enabled() -> bool {
    let status = Command::new("busctl")
        .args([
            "--user",
            "set-property",
            "org.a11y.Bus",
            "/org/a11y/bus",
            "org.a11y.Status",
            "IsEnabled",
            "b",
            "true",
        ])
        .output();
    status.map(|o| o.status.success()).unwrap_or(false)
}

/// AT-SPI2 özel veri yolu adresini (`unix:path=/run/user/1000/at-spi/bus_0`) çözümler.
pub fn resolve_atspi_bus_address() -> Option<String> {
    // Ajan oturumunun kendi veri yolu: kullanıcının uygulamaları orada hiç yoktur.
    if let Some(addr) = std::env::var("AT_SPI_BUS_ADDRESS").ok().filter(|a| !a.is_empty()) {
        return Some(addr);
    }
    let out = Command::new("busctl")
        .args([
            "--user",
            "call",
            "org.a11y.Bus",
            "/org/a11y/bus",
            "org.a11y.Bus",
            "GetAddress",
            "--json=short",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val: Value = serde_json::from_slice(&out.stdout).ok()?;
    val.get("data")?
        .as_array()?
        .first()?
        .as_str()
        .map(|s| s.to_string())
}

pub fn is_terminal_window(class: &str) -> bool {
    let lower = class.to_ascii_lowercase();
    TERMINAL_CLASSES.iter().any(|t| lower.contains(t))
}

/// Bir UI elemanının "anlamlı içerik" taşıyıp taşımadığını söyler: boş olmayan `name` VEYA boş olmayan `value`.
fn element_has_content(el: &UiElement) -> bool {
    !el.name.trim().is_empty()
        || el
            .value
            .as_deref()
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
}

/// Anlamlı içerikli eleman sayısı (boş `name` + `value: None` düğümler "trivial" sayılır).
pub fn count_contentful_elements(elements: &[UiElement]) -> usize {
    elements.iter().filter(|e| element_has_content(e)).count()
}

/// OCR geri dönüş kapısı (saf fonksiyon; birim test edilebilir).
///
/// Kural:
/// - Terminal penceresinde sorgu yoksa OCR'a DÜŞME (terminal PTY bağlamı yeterli).
/// - Aksi halde AT-SPI ağacı "anlamlı içerik" taşımıyorsa OCR dene: toplam eleman `<= 1` VEYA
///   içerikli (name/value dolu) eleman sayısı `<= 2`.
fn needs_ocr_fallback(elements: &[UiElement], is_terminal: bool, has_query: bool) -> bool {
    if is_terminal && !has_query {
        return false;
    }
    // Arama süzülmüş listede eşleşme bulduysa ağaç işini görmüştür: tek eşleşme "ağaç boş" demek
    // değildir. Önceden her `--name` tıklaması tüm pencereye OCR yaptırıyordu (+120–3000 ms).
    if has_query {
        return !elements
            .iter()
            .any(|e| !e.name.trim().is_empty() && e.role != "window" && e.role != "frame");
    }
    elements.len() <= 1 || count_contentful_elements(elements) <= 2
}

/// Göz 2a: Hedef pencere (veya odaktaki pencere) için Semantik UI Ağacı + Durum/Değer + Koordinat Çözümlemesi + Terminal PTY Bağlamı üretir.
pub fn inspect_window_ui(
    target_window_addr: Option<&str>,
    query_filter: Option<&str>,
    max_elements: usize,
) -> Result<UiTreeReport> {
    let ts = now_ms();
    let a11y_bus_enabled = ensure_atspi_enabled();
    let desktop = capture_desktop_state()?;

    let mut windows = desktop.windows;
    let idx = if let Some(addr) = target_window_addr {
        let norm = resolve_window_ref(addr, &windows)?;
        windows
            .iter()
            .position(|w| w.address == norm)
            .ok_or_else(|| anyhow!("Pencere bulunamadı: {}", norm))?
    } else if let Some(active_addr) = desktop.active_window_address.as_deref() {
        windows
            .iter()
            .position(|w| w.address == active_addr)
            .ok_or_else(|| anyhow!("Aktif pencere bulunamadı"))?
    } else {
        return Err(anyhow!("Masaüstünde seçili veya aktif pencere yok"));
    };
    let win: WindowInfo = windows.swap_remove(idx);
    let peers: Vec<Peer> = windows
        .iter()
        .filter(|w| w.mapped && win.pid > 0 && w.pid == win.pid)
        .map(|w| Peer {
            title: w.title.clone(),
            focused: w.focused,
            size: (w.width, w.height),
        })
        .collect();
    // Pencere kare almaya yeni başladıysa uygulamanın ilk karesini bekle.
    let woken = crate::eyes::compositor::keep_hidden_window_fresh(&win, &desktop.monitors);
    if woken {
        std::thread::sleep(Duration::from_millis(150));
    }

    let win_geom = [win.x, win.y, win.width, win.height];

    let terminal_context = if is_terminal_window(&win.class) && win.pid > 0 {
        Some(extract_terminal_context(win.pid, win_geom))
    } else {
        None
    };

    let mut elements = Vec::new();
    let mut used_ocr = false;
    let mut page_loading = false;
    let mut truncated = false;
    let mut ambiguous = false;
    if let Ok(conn) = atspi_bus::connection() {
        // Firefox içerik erişilebilirliğini ilk AT-SPI sorgusunda başlatır ve belge ağacı ~1 sn
        // sonra gelir; o arada yalnız araç çubuğu görünür. Belge yoksa (yalnız tarayıcıda) en fazla
        // ~2,5 sn yeniden oku: ajanın bir turu boşa gitmesin.
        let browser = is_browser_window(&win.class);
        let key = tree_cache_key(&win, query_filter, max_elements.max(10));
        // Yeni uyanan pencerenin önbellekteki ağacı uykudan kalmadır.
        if let Some((cached, was_truncated)) = cached_tree(&key, &win).filter(|_| !woken) {
            elements = cached;
            truncated = was_truncated;
        } else if let Some(filtered) = query_filter.filter(|_| !woken).and_then(|q| filter_cached_full_tree(&win, q, max_elements.max(10))) {
            // Aynı pencerenin geçerli, kesilmemiş tam ağacı varsa (ör. önceki eylemden sonra
            // okunmuş) arama bellekte yapılır: her yeni ad için ağacı yeniden gezmek ~35 ms'ydi.
            elements = filtered;
        } else {
            let deadline = Instant::now() + Duration::from_millis(2500);
            let started_at = Instant::now();
            loop {
                let generations_before = a11y_events::generations_snapshot();
                // Dönem, tarama sürerken değişirse eski ağacı yazmamak için önceden okunur.
                let epoch_before = a11y_events::action_epoch();
                let tree = atspi_bus::block_on(collect_atspi_elements_for_window(
                    &conn,
                    &win,
                    &peers,
                    query_filter,
                    max_elements.max(10),
                ));
                if tree.ambiguous {
                    ambiguous = true;
                    break;
                }
                // Firefox erişilebilirliği yeni açınca sayfa elemanları konumlarından önce gelir; hepsi
                // boyutsuz diye eleniyor, ajan yalnız araç çubuğunu görüyordu. Konumlar ~0,3 sn'de gelir;
                // gerçekten boyutsuz elemanlarla dolu sayfa takılmasın diye bekleme sınırlıdır.
                if browser && tree.saw_document && tree.unplaced && started_at.elapsed() < LAYOUT_WAIT {
                    std::thread::sleep(Duration::from_millis(60));
                    continue;
                }
                elements = tree.elements;
                truncated = tree.truncated;
                // Belge varlığı filtreden bağımsız ölçülür: `--name "Ad Soyad"` gibi sorgular da beklemeli.
                // Belge görüldü ama neredeyse boşsa (Firefox içerik erişilebilirliğini ilk sorguda
                // başlatıyor; kullanıcının açık Firefox'unda ilk okuma 0 eleman döndü) biraz daha bekle.
                let sparse = browser && query_filter.is_none()
                    && found_named(&elements) < 3;
                // Yeni açılmış uygulama: AT-SPI'ye kayıtlı ama ağacında pencere bile yok. Hemen OCR'a
                // düşmek birkaç saniye sürüyordu (ilk snapshot 5,3 sn); ~1 sn ağacın dolmasını bekle.
                // Ağacı seyrek ama var olan pencereler (tuval, açılır menü) beklemez.
                let app_warming = !browser
                    && query_filter.is_none()
                    && !tree.services.is_empty()
                    && elements.is_empty()
                    && started_at.elapsed() < Duration::from_millis(1000);
                let done = (!browser && !app_warming) || (browser && tree.saw_document && !sparse) || Instant::now() >= deadline;
                if done {
                    // Belge yoksa veya seyrekse sonuç geçicidir; önbelleğe alınmaz.
                    if !browser || (tree.saw_document && !sparse) {
                        store_tree(
                            key,
                            &win,
                            generations_before,
                            epoch_before,
                            &tree.services,
                            &elements,
                            truncated,
                        );
                    } else {
                        page_loading = true;
                    }
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }

    // Bu pencere için ölçülmüş AT-SPI kayması varsa uygulanır (bkz. `calibrate`).
    if let Some(offset) = crate::eyes::calibrate::offset_for(&win.address, win.pid as i64, win_geom) {
        crate::eyes::calibrate::apply(&mut elements, offset);
    }

    // V4 Yükseltmesi (TRIVIAL ağaç düzeltmesi): AT-SPI2 ağacı "boş" olmasa bile ANLAMLI İÇERİK taşımıyorsa
    // (ör. WebKitGTK/Tauri yalnızca tek bir "frame" düğümü yayınlar; ad/değer yok, koordinat yok) OCR geri
    // dönüşünü DENE. Kapı `elements.is_empty()` yerine "içerikli eleman sayısı" ölçütüne bağlandı.
    let atspi_count = elements.len();
    // Yüklenmekte olan sayfada OCR'a düşmek gürültülü metin verir ("Youlube") ve birkaç saniye
    // sürer; belge birazdan erişilebilirlik ağacına gelecek. Ajana "yükleniyor" denir.
    // Tarayıcıda hiç: içerik yüklenirken iskelet sayfanın birkaç elemanı eşiği tutturamıyor ve tüm
    // pencere OCR'lanıyordu (3 sn, gürültülü). Web içeriği erişilebilirlik ağacından gelir.
    let browser_window = is_browser_window(&win.class);
    if !ambiguous && !page_loading && !browser_window && needs_ocr_fallback(&elements, is_terminal_window(&win.class), query_filter.is_some()) {
        if let Ok(mut ocr_els) = crate::eyes::ocr::ocr_region_elements(
            win_geom,
            query_filter,
            max_elements.max(10),
        ) {
            if !ocr_els.is_empty() {
                // AT-SPI elemanları KORUNUR; OCR mark numaraları onların üstünden devam eder ki
                // `click-ui --mark <N>` hem AT-SPI hem OCR elemanları için çakışmasız çalışsın.
                let base = elements.len();
                for el in ocr_els.iter_mut() {
                    el.mark += base;
                }
                elements.extend(ocr_els);
                used_ocr = true;
            }
        }
    }

    // Süzülmüş listede az eleman olağandır: 1-2 eşleşme "sayfa yükleniyor" diye geri çevriliyordu.
    let sparse_page = !ambiguous && browser_window && !page_loading && query_filter.is_none() && elements.iter().filter(|e| !e.name.is_empty()).count() < 3;
    let perception_mode = if page_loading || sparse_page {
        "at-spi2-page-loading".to_string()
    } else if used_ocr && atspi_count > 0 {
        "hybrid-atspi-ocr".to_string()
    } else if used_ocr {
        "ocr-semantic".to_string()
    } else if !elements.is_empty() || (browser_window && query_filter.is_some()) {
        "at-spi2".to_string()
    } else if terminal_context.is_some() {
        "terminal-pty".to_string()
    } else {
        "vision-fallback".to_string()
    };

    let hint = match perception_mode.as_str() {
        _ if ambiguous => Some(
            "Bu uygulamanın aynı başlıklı birden çok penceresi var ve hangisinin okunacağı kanıtlanamadı; önce `window focus` ile pencereyi odakla, sonra yeniden bak."
                .to_string(),
        ),
        _ if page_loading || sparse_page => Some(
            "Sayfa hâlâ yükleniyor (belge erişilebilirlik ağacına gelmedi); kısa süre sonra tekrar bak ya da `wait ui_match` ile bekle."
                .to_string(),
        ),
        _ if query_filter.is_some() && elements.is_empty() && truncated => Some(
            "Eleman bulunamadı ama ağaç büyük olduğu için tamamı okunamadı; sayfayı kaydır ya da daha belirgin bir sözcükle ara."
                .to_string(),
        ),
        "at-spi2" if elements.is_empty() => Some(
            "Bu sorguya uyan eleman yok. Başka bir sözcükle ya da sorgusuz bak; sayfa değişiyorsa `wait ui_match` ile bekle."
                .to_string(),
        ),
        "at-spi2" => Some(
            "Semantik UI elemanları (states ve value dahil) hazır. `click-ui --mark <N>` veya `--name <AD>` (veya arka plan için `--dbus-action`) kullanabilirsiniz."
                .to_string(),
        ),
        "hybrid-atspi-ocr" => Some(format!(
            "AT-SPI2 ağacı {} anlamlı eleman taşıdı (trivial) ve {} OCR elemanı ile birleştirildi. \
             Mark numaraları AT-SPI elemanlarından başlayıp OCR ile devam eder; `click-ui --mark <N>` veya `--name <METİN>` ile tıklayın.",
            atspi_count,
            elements.len() - atspi_count
        )),
        "ocr-semantic" => Some(
            "AT-SPI2 ağacı anlamlı içerik taşımıyor (boş ya da yalnızca trivial düğümler) olduğu için Sıfır-Disk Bellek-İçi OCR (eng+tur) ile penceredeki metinler ve tıklama koordinatları çıkarıldı. `click-ui --name <METİN>` veya `--mark <N>` ile doğrudan tıklayabilirsiniz."
                .to_string(),
        ),
        "terminal-pty" => Some(
            "Bu pencere bir terminal emülatörüdür. Ön plandaki kabuk/süreç durumu ve ekrandaki görünür metin satırları (`visible_lines`) `terminal_context` altında verilmiştir."
                .to_string(),
        ),
        _ => Some(
            "Bu uygulama AT-SPI ağacı yayınlamıyor. Görsel inceleme ve otomatik kutulama için `pc-eye vision --window <ADDR> --marks` kullanın."
                .to_string(),
        ),
    };

    if !elements.is_empty() {
        stabilize_marks(&win.address, &mut elements);
        crate::eyes::vision::save_persisted_marks(Some(&win.address), &elements);
    }

    Ok(UiTreeReport {
        timestamp_ms: ts,
        window_address: win.address,
        window_class: win.class,
        window_title: win.title,
        window_pid: win.pid,
        window_geometry: win_geom,
        a11y_bus_enabled,
        perception_mode,
        element_count: elements.len(),
        elements,
        terminal_context,
        hint,
    })
}

fn extract_terminal_context(term_pid: i32, win_geom: [i64; 4]) -> TerminalContext {
    let (members, _) = collect_app_cluster(term_pid).unwrap_or_default();
    let mut foreground_pid = term_pid;
    let mut foreground_cmd = String::new();
    let mut recent_children = Vec::new();

    for m in &members {
        if m.pid != term_pid {
            recent_children.push(format!("PID {} ({}): {}", m.pid, m.state, m.cmdline));
            if m.pid > foreground_pid {
                foreground_pid = m.pid;
                foreground_cmd = m.cmdline.clone();
            }
        } else if foreground_cmd.is_empty() {
            foreground_cmd = m.cmdline.clone();
        }
    }

    let cwd = fs::read_link(format!("/proc/{}/cwd", foreground_pid))
        .or_else(|_| fs::read_link(format!("/proc/{}/cwd", term_pid)))
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "unknown".to_string());

    let pty_path = fs::read_link(format!("/proc/{}/fd/0", foreground_pid))
        .ok()
        .map(|p| p.to_string_lossy().to_string())
        .filter(|s| s.contains("/dev/pts/"));

    // Katman 1: Kitty uzaktan kontrol soketi varsa doğrudan metni oku
    let mut visible_lines = read_kitty_socket_lines(term_pid);
    // Katman 2: Soket yoksa terminal penceresinin bellek-içi OCR satırlarını çıkar
    if visible_lines.is_empty() {
        visible_lines = crate::eyes::ocr::ocr_region_lines(win_geom, 35).unwrap_or_default();
    }

    TerminalContext {
        terminal_pid: term_pid,
        foreground_pid,
        foreground_cmd,
        cwd,
        pty_path,
        recent_child_processes: recent_children,
        visible_lines,
    }
}

fn read_kitty_socket_lines(term_pid: i32) -> Vec<String> {
    let candidates = [
        format!("/tmp/kitty-{}", term_pid),
        format!("/run/user/1000/kitty-{}", term_pid),
        "/tmp/mykitty".to_string(),
    ];
    for sock in &candidates {
        if std::path::Path::new(sock).exists() {
            // Askıya alınmış kitty yanıt vermezse araç çağrısı kilitlenmesin: çağrıya 2 sn sınır.
            if let Some(out) = run_with_timeout(
                Command::new("kitty").args(["@", "--to", &format!("unix:{}", sock), "get-text"]),
                KITTY_REMOTE_TIMEOUT,
            ) {
                if out.status.success() {
                    let text = String::from_utf8_lossy(&out.stdout);
                    let lines: Vec<String> = text
                        .lines()
                        .map(|l| l.trim_end().to_string())
                        .filter(|l| !l.trim().is_empty())
                        .collect();
                    let skip = lines.len().saturating_sub(40);
                    return lines.into_iter().skip(skip).collect();
                }
            }
        }
    }
    Vec::new()
}

/// Kitty uzaktan kontrolü yanıt vermezse (SIGSTOP, asılı istek) terminal okuması kilitlenmesin.
const KITTY_REMOTE_TIMEOUT: Duration = Duration::from_secs(2);

/// Çocuk süreci en fazla `limit` boyunca bekler; süre dolarsa süreci öldürür. `output()` yanıt
/// gelmediğinde süresiz beklediği için araç çağrısı hiç dönmüyordu.
fn run_with_timeout(cmd: &mut Command, limit: Duration) -> Option<std::process::Output> {
    use std::io::Read;
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    // Çıktı süreç bitmeden okunur: 64 KiB'ı aşan terminal dökümünde boru dolar, süreç yazmada
    // takılır ve zaman aşımına düşerdi.
    let mut pipe = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = pipe.as_mut() {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = reader.join().unwrap_or_default();
                return Some(std::process::Output { status, stdout, stderr: Vec::new() });
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(4)),
            Err(_) => return None,
        }
    }
}

/// Okuma bütçesi: bu sınırlar içinde ağaç tam okunur, çıktı sınırı (`max_elements`) ayrıca uygulanır.
/// Eski 85 düğüm sınırı Firefox'ta araç çubuğunda tükenip sayfa içeriğine hiç ulaşmıyordu.
const NODE_BUDGET: usize = 3000;
/// Ekran dışı belge düğümleri için üst sınır (uzun tablo ~600 düğüm).
const MAX_OFFSCREEN_NODES: usize = 1200;
const TIME_BUDGET: Duration = Duration::from_millis(1500);

struct NodeInfo {
    path: String,
    role: String,
    name: String,
    states: Vec<String>,
    children: Vec<(String, String)>,
    in_document: bool,
}

async fn read_node(conn: &zbus::Connection, service: &str, path: String, in_document: bool) -> NodeInfo {
    let (role, name, states, children) = futures_util::join!(
        atspi_bus::role_name(conn, service, &path),
        atspi_bus::name(conn, service, &path),
        atspi_bus::states(conn, service, &path),
        atspi_bus::children(conn, service, &path),
    );
    NodeInfo {
        path,
        role: role.unwrap_or_else(|| "unknown".to_string()),
        name: name.unwrap_or_default(),
        states,
        children,
        in_document,
    }
}

/// Pencere sürecinin kümesi (alt süreçler, aynı cgroup). Bulmak için tüm `/proc` taranır (~20 ms,
/// her erişilebilirlik okumasında); küme ancak yeni alt süreçle değişir: 10 sn önbellek.
fn cluster_pids_cached(root: i32) -> HashSet<i32> {
    static CACHE: std::sync::Mutex<Option<(i32, Instant, HashSet<i32>)>> = std::sync::Mutex::new(None);
    if let Ok(g) = CACHE.lock() {
        if let Some((pid, at, set)) = g.as_ref() {
            if *pid == root && at.elapsed() < Duration::from_secs(10) {
                return set.clone();
            }
        }
    }
    let set: HashSet<i32> = collect_app_cluster(root)
        .map(|(m, _)| m.into_iter().map(|p| p.pid).collect())
        .unwrap_or_else(|_| {
            let mut s = HashSet::new();
            if root > 0 {
                s.insert(root);
            }
            s
        });
    if let Ok(mut g) = CACHE.lock() {
        *g = Some((root, Instant::now(), set.clone()));
    }
    set
}

/// Ad eşleşmesi yalnız PID çözülememiş ve sınıf boş değilken denenir.
fn name_may_match(conn_pid: Option<i32>, app_name: &str, win_class_lower: &str) -> bool {
    conn_pid.is_none()
        && !win_class_lower.is_empty()
        && !app_name.is_empty()
        && (win_class_lower.contains(app_name) || app_name.contains(win_class_lower))
}

/// Başlığı pencereninkiyle eşleşen üst düzey düğümler. Birebir eşleşme yoksa biri ötekini içeren
/// ad kabul edilir ("belge.txt" / "belge.txt — Kate"): aksi halde sürecin bütün pencereleri taranıp
/// başka pencerenin elemanı bu pencerenin koordinatına kayıyordu.
/// Chromium açılır listenin değerini vermez: seçili seçeneğin adı okunur.
async fn selected_option(conn: &zbus::Connection, service: &str, path: &str) -> Option<String> {
    let mut level = vec![path.to_string()];
    for _ in 0..2 {
        let kids: Vec<String> = join_all(level.iter().map(|p| atspi_bus::children(conn, service, p)))
            .await
            .into_iter()
            .flatten()
            .filter(|(s, _)| s == service)
            .map(|(_, p)| p)
            .take(200)
            .collect();
        let states = join_all(kids.iter().map(|p| atspi_bus::states(conn, service, p))).await;
        if let Some((p, _)) = kids.iter().zip(&states).find(|(_, st)| st.iter().any(|s| s == "selected")) {
            return atspi_bus::name(conn, service, p).await.filter(|n| !n.is_empty());
        }
        level = kids;
    }
    None
}

fn tops_for_title(tops: &[(String, String)], title: &str) -> Vec<String> {
    let pick = |f: &dyn Fn(&str) -> bool| -> Vec<String> {
        tops.iter().filter(|(_, n)| f(n)).map(|(p, _)| p.clone()).collect()
    };
    let exact = pick(&|n| n == title);
    if !exact.is_empty() || title.trim().is_empty() {
        return exact;
    }
    pick(&|n| !n.trim().is_empty() && (title.contains(n) || n.contains(title)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Top {
    path: String,
    name: String,
    active: bool,
    size: Option<(i64, i64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Peer {
    title: String,
    focused: bool,
    size: (i64, i64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FramePick {
    One(String),
    Many(Vec<String>),
    All,
    Ambiguous,
}

fn pick_frame(tops: &[Top], win_title: &str, win_focused: bool, win_size: (i64, i64), peers: &[Peer]) -> FramePick {
    let pairs: Vec<(String, String)> = tops.iter().map(|t| (t.path.clone(), t.name.clone())).collect();
    let matched: HashSet<String> = tops_for_title(&pairs, win_title).into_iter().collect();
    let mut candidates: Vec<&Top> = tops.iter().filter(|t| matched.contains(&t.path)).collect();
    if candidates.is_empty() {
        return FramePick::All;
    }
    if candidates.len() == 1 {
        return FramePick::One(candidates[0].path.clone());
    }
    // Rakip: başlığı aynı adaylardan birine düşen öteki pencere.
    let rivals: Vec<&Peer> = peers
        .iter()
        .filter(|p| tops_for_title(&pairs, &p.title).iter().any(|t| matched.contains(t)))
        .collect();
    if win_focused {
        let active: Vec<&Top> = candidates.iter().copied().filter(|t| t.active).collect();
        if active.len() == 1 {
            return FramePick::One(active[0].path.clone());
        }
    } else if rivals.iter().any(|p| p.focused) {
        candidates.retain(|t| !t.active);
        if candidates.len() == 1 {
            return FramePick::One(candidates[0].path.clone());
        }
    }
    let near = |a: (i64, i64), b: (i64, i64)| (a.0 - b.0).abs() <= 2 && (a.1 - b.1).abs() <= 2;
    let peer_same_size = rivals.iter().any(|p| near(p.size, win_size));
    if !peer_same_size {
        let sized: Vec<&Top> = candidates
            .iter()
            .copied()
            .filter(|t| t.size.map_or(false, |s| near(s, win_size)))
            .collect();
        if sized.len() == 1 {
            return FramePick::One(sized[0].path.clone());
        }
    }
    if rivals.is_empty() && !candidates.is_empty() {
        return FramePick::Many(candidates.iter().map(|t| t.path.clone()).collect());
    }
    FramePick::Ambiguous
}

/// Birden çok başlık adayı varken gereksiz D-Bus turu olmadan `active` ve boyutu okuyup seçer.
async fn pick_tops(
    conn: &zbus::Connection,
    service: &str,
    own_tops: &[(String, String)],
    matched: &[String],
    win: &WindowInfo,
    peers: &[Peer],
) -> FramePick {
    let matched_set: HashSet<&str> = matched.iter().map(|s| s.as_str()).collect();
    let extras = join_all(own_tops.iter().map(|(p, _)| {
        let wanted = matched_set.contains(p.as_str());
        async move {
            if wanted {
                let (st, ext) = futures_util::join!(
                    atspi_bus::states(conn, service, p),
                    atspi_bus::extents(conn, service, p, atspi_bus::COORD_WINDOW),
                );
                (st.iter().any(|s| s == "active"), ext.map(|[_, _, w, h]| (w, h)))
            } else {
                (false, None)
            }
        }
    }))
    .await;
    let tops: Vec<Top> = own_tops
        .iter()
        .zip(extras)
        .map(|((path, name), (active, size))| Top {
            path: path.clone(),
            name: name.clone(),
            active,
            size,
        })
        .collect();
    pick_frame(&tops, &win.title, win.focused, (win.width, win.height), peers)
}

/// Yeni açılan sayfada eleman konumlarının gelmesi için en uzun bekleme.
const LAYOUT_WAIT: Duration = Duration::from_millis(1000);

struct TreeRead {
    elements: Vec<UiElement>,
    saw_document: bool,
    unplaced: bool,
    services: Vec<String>,
    truncated: bool,
    ambiguous: bool,
}

async fn collect_atspi_elements_for_window(
    conn: &zbus::Connection,
    win: &WindowInfo,
    peers: &[Peer],
    query_filter: Option<&str>,
    max_elements: usize,
) -> TreeRead {
    let root_children = atspi_bus::children(
        conn,
        "org.a11y.atspi.Registry",
        "/org/a11y/atspi/accessible/root",
    )
    .await;
    if root_children.is_empty() {
        return TreeRead {
            elements: Vec::new(),
            saw_document: false,
            unplaced: false,
            services: Vec::new(),
            truncated: false,
            ambiguous: false,
        };
    }

    let cluster_pids = cluster_pids_cached(win.pid);

    let win_class_lower = win.class.to_ascii_lowercase();
    let mut pid_services = Vec::new();
    let mut name_services = Vec::new();

    let apps = join_all(root_children.into_iter().map(|(service, root_path)| async move {
        let (pid, name) = futures_util::join!(
            atspi_bus::service_pid(conn, &service),
            atspi_bus::name(conn, &service, &root_path),
        );
        (service, root_path, pid, name.unwrap_or_default().to_ascii_lowercase())
    }))
    .await;

    for (service, root_path, conn_pid, app_name) in apps {
        let pid_matches = conn_pid.map(|p| cluster_pids.contains(&p)).unwrap_or(false);
        // PID çözülmüşse ad eşleşmesi başka süreci bu pencereye bağlamaz.
        let name_matches = name_may_match(conn_pid, app_name.as_str(), &win_class_lower);

        if pid_matches {
            pid_services.push((service, root_path));
        } else if name_matches {
            name_services.push((service, root_path));
        }
    }
    // Ad eşleşmesi yalnız PID çözülemediğinde: aksi halde aynı adlı başka örneklerin
    // (ikinci Firefox, eski bir süreç) elemanları bu pencerenin sonucuna karışır.
    let matching_services = if pid_services.is_empty() { name_services } else { pid_services };
    let services: Vec<String> = matching_services.iter().map(|(s, _)| s.clone()).collect();

    let filter_lower = query_filter.map(crate::eyes::fold);
    // Tablo satırı bağlamı için: belge düğümlerinin rolü/adı/çocukları ve ebeveyn eşlemesi.
    let mut offscreen_seen = 0usize;
    let mut parent_of: HashMap<String, String> = HashMap::new();
    let mut doc_nodes: HashMap<String, (String, String, Vec<String>)> = HashMap::new();
    let started = Instant::now();
    let mut inspected = 0usize;
    let mut candidates: Vec<(String, NodeInfo)> = Vec::new();
    let mut document_ready = false;
    let mut truncated = false;
    let mut ambiguous = false;

    for (service, root_path) in matching_services {
        let mut visited = HashSet::new();
        visited.insert(root_path.clone());
        // Uygulamanın birden çok penceresi varsa yalnız başlığı bu pencereninki olanı tara.
        let top_level = atspi_bus::children(conn, &service, &root_path).await;
        let top_names =
            join_all(top_level.iter().map(|(_, p)| atspi_bus::name(conn, &service, p))).await;
        let own_tops: Vec<(String, String)> = top_level
            .iter()
            .zip(top_names)
            .filter(|((srv, _), _)| *srv == service)
            .map(|((_, p), name)| (p.clone(), name.unwrap_or_default()))
            .collect();
        let mut frontier: Vec<(String, bool)> = if top_level.len() > 1 {
            let matched = tops_for_title(&own_tops, &win.title);
            let pick = if matched.is_empty() {
                FramePick::All
            } else if matched.len() == 1 {
                FramePick::One(matched[0].clone())
            } else {
                pick_tops(conn, &service, &own_tops, &matched, win, peers).await
            };
            match pick {
                FramePick::One(p) => vec![(p, false)],
                FramePick::Many(ps) => ps.into_iter().map(|p| (p, false)).collect(),
                FramePick::All => vec![(root_path, false)],
                FramePick::Ambiguous => {
                    ambiguous = true;
                    continue;
                }
            }
        } else {
            vec![(root_path, false)]
        };
        for (p, _) in &frontier {
            visited.insert(p.clone());
        }

        // Seviye seviye: bir seviyedeki tüm düğümler aynı anda okunur.
        let mut depth = 0usize;
        while !frontier.is_empty() && inspected < NODE_BUDGET && started.elapsed() < TIME_BUDGET {
            let keep = NODE_BUDGET - inspected;
            if frontier.len() > keep {
                truncated = true;
                frontier.truncate(keep);
            }
            inspected += frontier.len();
            let level = join_all(
                frontier
                    .drain(..)
                    .map(|(path, in_doc)| read_node(conn, &service, path, in_doc)),
            )
            .await;

            let mut text_leaves: Vec<NodeInfo> = Vec::new();
            for mut node in level {
                // Görünmeyen alt ağaçlar (arka plan sekmeleri, kapalı menüler) gürültüdür ve bütçeyi yer.
                // Etkin belgenin içindeki görünmeyen düğümler ise kaydırılınca görünecek içeriktir:
                // uzun bir sayfayı okumak için ajan 8-10 tur kaydırıp ekran görüntüsü alıyordu.
                // `offscreen` işaretiyle alınır (kapalı açılır menü seçenekleri hariç).
                let showing = node.states.iter().any(|s| s == "showing");
                if depth > 0 && !showing {
                    // Görünmeyen içerik bütçeyi yemesin: ağır sayfalarda (YouTube sonuçları) görünür
                    // elemanlara sıra gelmiyor, okuma OCR'a düşüyordu.
                    if !node.in_document
                        || matches!(node.role.as_str(), "menu" | "menu item" | "option")
                    {
                        continue;
                    }
                    if offscreen_seen >= MAX_OFFSCREEN_NODES {
                        truncated = true;
                        continue;
                    }
                    offscreen_seen += 1;
                    node.states.push("offscreen".to_string());
                }
                {
                    for (_, child) in &node.children {
                        parent_of.insert(child.clone(), node.path.clone());
                    }
                    doc_nodes.insert(
                        node.path.clone(),
                        (node.role.clone(), node.name.clone(), node.children.iter().map(|(_, c)| c.clone()).collect()),
                    );
                }
                let is_document = matches!(node.role.as_str(), "document web" | "document frame");
                let in_doc = node.in_document || is_document;
                // Belge hazırlığı filtreden bağımsız: belgenin içinde içerikli bir düğüm görüldüyse
                // hazırdır. Filtreli sonuca bakmak, belgede olmayan bir şeyi (açılır menü seçeneği,
                // henüz görünmemiş "Kaydedildi") arayan her sorguyu 2,5 sn bekletiyordu.
                if node.in_document && (!node.name.is_empty() || is_interactive_role(&node.role)) {
                    document_ready = true;
                }
                for (srv, child) in &node.children {
                    if *srv == service && visited.insert(child.clone()) {
                        frontier.push((child.clone(), in_doc));
                    }
                }
                if node.name.is_empty() && !is_interactive_role(&node.role) {
                    // Firefox paragraf/durum metnini ad olarak değil yalnız Text arayüzünden verir:
                    // form gönderildikten sonra beliren "Kaydedildi" hiç görünmüyor, ajan ekran
                    // görüntüsüne başvuruyordu (ölçüm 113644). Yaprak metin kapları okunur.
                    if node.in_document && node.children.is_empty() && is_text_container_role(&node.role) {
                        text_leaves.push(NodeInfo { in_document: in_doc, ..node });
                    }
                    continue;
                }
                let matches_query = filter_lower.as_ref().map_or(true, |q| {
                    crate::eyes::fold(&node.name).contains(q.as_str()) || node.role.to_lowercase().contains(q.as_str())
                });
                if matches_query {
                    candidates.push((service.clone(), NodeInfo { in_document: in_doc, ..node }));
                }
            }
            let texts = join_all(
                text_leaves.iter().map(|n| atspi_bus::text_or_value(conn, &service, &n.path)),
            )
            .await;
            for (mut node, text) in text_leaves.into_iter().zip(texts) {
                let text: String = text.unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
                if text.is_empty() {
                    continue;
                }
                node.name = text.chars().take(200).collect();
                if let Some(entry) = doc_nodes.get_mut(&node.path) {
                    entry.1 = node.name.clone();
                }
                document_ready = true;
                let matches_query = filter_lower.as_ref().map_or(true, |q| crate::eyes::fold(&node.name).contains(q.as_str()));
                if matches_query {
                    candidates.push((service.clone(), node));
                }
            }
            depth += 1;
        }
        if !frontier.is_empty() {
            truncated = true;
        }
    }

    // Sayfa/belge içeriği önce: tarayıcıda araç çubuğu düğmeleri sayfanın önüne geçip çıktı
    // sınırını doldurmasın. Sıralama kararlı; her grupta ağaç sırası korunur.
    // Görünür olan her zaman önce: ekran dışı içerik sınırı doldurup görünür elemanları dışarıda
    // bırakmasın (sınır sorgusuz okumada küçüktür).
    candidates.sort_by_key(|(_, n)| (!n.in_document, n.states.iter().any(|s| s == "offscreen")));
    // Boyutsuz düğümler sonradan elenir; sınırı tutturmak için biraz fazlasının konumu istenir.
    let cand_limit = max_elements.saturating_mul(2) + 20;
    if candidates.len() > cand_limit {
        truncated = true;
        candidates.truncate(cand_limit);
    }

    let details = join_all(candidates.iter().map(|(service, node)| async move {
        // Wayland'de istemci ekrandaki yerini bilmez: GTK4 `SCREEN` için her elemanı (0,0)
        // döndürür. `WINDOW` araç takımlarında pencereye göreli doğru konumu verir.
        let (window_ext, description) = futures_util::join!(
            atspi_bus::extents(conn, service, &node.path, atspi_bus::COORD_WINDOW),
            atspi_bus::description(conn, service, &node.path),
        );
        let extents = match window_ext {
            Some(e) => Some((e, true)),
            None => atspi_bus::extents(conn, service, &node.path, atspi_bus::COORD_SCREEN)
                .await
                .map(|e| (e, false)),
        };
        // Şifre alanlarının içeriği hiçbir zaman okunmaz.
        let wants_value = node.role != "password text"
            && (is_value_or_text_role(&node.role) || node.states.iter().any(|s| s == "editable"));
        let value = if wants_value {
            atspi_bus::text_or_value(conn, service, &node.path).await
        } else {
            None
        };
        let value = match value {
            None if node.role == "combo box" => selected_option(conn, service, &node.path).await,
            v => v,
        };
        (extents, description, value)
    }))
    .await;

    // Tablo hücresi bulunduysa satırın tamamı değer olarak eklenir: "GK-2546 kodlu ürünün stoğu"
    // gibi bir soru, hücreyi bulan tek sorguyla cevaplanır.
    let row_text = |cell_path: &str| -> Option<String> {
        let row = parent_of.get(cell_path)?;
        let (role, _, children) = doc_nodes.get(row)?;
        if !matches!(role.as_str(), "table row" | "row") {
            return None;
        }
        let cells: Vec<&str> = children
            .iter()
            .filter_map(|c| doc_nodes.get(c).map(|(_, n, _)| n.as_str()))
            .filter(|n| !n.is_empty())
            .collect();
        (cells.len() > 1).then(|| cells.join(" | "))
    };

    let container_of = |path: &str| -> Option<String> {
        let mut cur = parent_of.get(path)?;
        for _ in 0..6 {
            let (role, name, _) = doc_nodes.get(cur)?;
            if !name.is_empty()
                && matches!(
                    role.as_str(),
                    "list" | "list box" | "tree" | "table" | "tree table" | "panel" | "page tab" | "scroll pane"
                )
            {
                return Some(name.clone());
            }
            cur = parent_of.get(cur)?;
        }
        None
    };

    let mut elements = Vec::new();
    let (mut placed, mut unplaced) = (0usize, 0usize);
    let mut iter = candidates.into_iter().zip(details).peekable();
    while let Some(((service, node), (extents, description, value))) = iter.next() {
        let container = if matches!(
            node.role.as_str(),
            "list item" | "tree item" | "table cell" | "cell" | "grid cell" | "row" | "table row"
        ) {
            container_of(&node.path)
        } else {
            None
        };
        let value = match value {
            Some(v) => Some(v),
            None if matches!(node.role.as_str(), "table cell" | "cell" | "grid cell") => row_text(&node.path),
            None => None,
        };
        let sized = extents.filter(|([_, _, w, h], _)| *w > 2 && *h > 2);
        if node.in_document && !node.states.iter().any(|s| s == "offscreen") {
            if sized.is_some() { placed += 1 } else { unplaced += 1 }
        }
        let Some(([rx, ry, rw, rh], window_relative)) = sized else { continue };
        let (sx, sy) = if window_relative {
            (win.x + rx, win.y + ry)
        } else {
            resolve_screen_coordinates(rx, ry, rw, rh, win)
        };
        // "Ekran dışı" geometriden karar verilir: sayfalar (YouTube) görünür içeriği de "showing"
        // durumu olmadan bildiriyor. Merkezi pencerenin dışındaysa ekran dışıdır.
        let mut states = node.states;
        states.retain(|s| s != "offscreen");
        let (cx, cy) = (sx + rw / 2, sy + rh / 2);
        if cx < win.x || cy < win.y || cx >= win.x + win.width || cy >= win.y + win.height {
            states.push("offscreen".to_string());
        }
        elements.push(UiElement {
            mark: elements.len() + 1,
            role: node.role,
            name: node.name,
            value,
            description,
            states,
            actions: vec!["click".to_string(), "dbus_do_action".to_string()],
            rel_bounds: [rx, ry, rw, rh],
            screen_bounds: [sx, sy, rw, rh],
            click_point: [sx + rw / 2, sy + rh / 2],
            dbus_service: service,
            dbus_path: node.path,
            container,
        });
        if elements.len() >= max_elements {
            if iter.peek().is_some() {
                truncated = true;
            }
            break;
        }
    }
    TreeRead {
        elements,
        saw_document: document_ready,
        unplaced: unplaced > placed,
        services,
        truncated,
        ambiguous,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveElement {
    pub name: String,
    pub role: String,
    pub extents: Option<[i64; 4]>,
}

/// Elemanın güncel adı, rolü ve pencere göreli konumunu tek gidiş-dönüşte okur.
pub fn atspi_element_now(service: &str, path: &str) -> Option<LiveElement> {
    let conn = atspi_bus::connection().ok()?;
    let (name, role, extents) = atspi_bus::block_on(async {
        futures_util::join!(
            atspi_bus::name(&conn, service, path),
            atspi_bus::role_name(&conn, service, path),
            atspi_bus::extents(&conn, service, path, atspi_bus::COORD_WINDOW),
        )
    });
    Some(LiveElement {
        name: name.unwrap_or_default(),
        role: role?,
        extents,
    })
}

fn click_action_index(names: &[String]) -> Option<i32> {
    const PRIORITY: &[&str] = &[
        "click", "press", "activate", "jump", "toggle", "check", "uncheck", "select", "open",
    ];
    let lower: Vec<String> = names.iter().map(|n| n.trim().to_ascii_lowercase()).collect();
    for want in PRIORITY {
        if let Some(i) = lower.iter().position(|n| n == want) {
            return Some(i as i32);
        }
    }
    if lower.is_empty() {
        return Some(0);
    }
    if lower.len() == 1
        && !matches!(
            lower[0].as_str(),
            "setfocus" | "showmenu" | "show menu" | "expand or contract"
        )
    {
        return Some(0);
    }
    None
}

/// Elemanın tıklama benzeri eylemini adından seçip tetikler.
pub fn atspi_click(service: &str, path: &str) -> Result<bool> {
    let conn = atspi_bus::connection()?;
    let names = atspi_bus::block_on(atspi_bus::action_names(&conn, service, path));
    let idx = click_action_index(&names)
        .ok_or_else(|| anyhow!("Tıklanabilir AT-SPI eylemi yok: {:?} ({} {})", names, service, path))?;
    atspi_invoke_do_action(service, path, idx)
}

/// Fareyi hareket ettirmeden doğrudan D-Bus `org.a11y.atspi.Action.DoAction(0)` ile kontrolü tetikler.
pub fn atspi_invoke_do_action(service: &str, path: &str, action_index: i32) -> Result<bool> {
    let conn = atspi_bus::connection()?;
    atspi_bus::block_on(atspi_bus::do_action(&conn, service, path, action_index))
        .ok_or_else(|| anyhow!("AT-SPI DoAction başarısız: {} {}", service, path))
}

/// Olay güdümlü eleman önbelleği (yalnız olay izleyicisi çalışan uzun yaşayan süreçlerde).
/// Geçerlilik: ilgili uygulamalardan olay gelmemiş, pc-eye o arada hiçbir eylem yapmamış (eylem
/// dönemi), pencere yerinde ve okuma 2 sn'den taze. GTK4 etiket metni değişiminde olay
/// yayınlamadığı ölçüldü; dönem ve yaş sınırı bu açığı kapatır.
const TREE_CACHE_MAX_AGE: Duration = Duration::from_secs(2);

struct CachedTree {
    at: Instant,
    epoch: String,
    geometry: [i64; 4],
    generations: Vec<(String, u64)>,
    elements: Vec<UiElement>,
    truncated: bool,
}

static TREE_CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, CachedTree>>> =
    std::sync::OnceLock::new();

fn tree_cache_key(win: &WindowInfo, query: Option<&str>, max: usize) -> String {
    format!("{}|{}|{}", win.address, query.unwrap_or(""), max)
}

fn cached_tree(key: &str, win: &WindowInfo) -> Option<(Vec<UiElement>, bool)> {
    if a11y_events::cache_bypassed() {
        return None;
    }
    let cache = TREE_CACHE.get()?.lock().ok()?;
    let entry = cache.get(key)?;
    let fresh = entry.at.elapsed() < TREE_CACHE_MAX_AGE
        && entry.epoch == a11y_events::action_epoch()
        && entry.geometry == [win.x, win.y, win.width, win.height]
        && entry
            .generations
            .iter()
            .all(|(svc, g)| a11y_events::generation(svc) == Some(*g));
    fresh.then(|| (entry.elements.clone(), entry.truncated))
}

fn is_untruncated_full_entry(key: &str, prefix: &str, len: usize, truncated: bool) -> bool {
    key.strip_prefix(prefix)
        .and_then(|s| s.parse::<usize>().ok())
        .map_or(false, |limit| !truncated && len < limit)
}

/// Geçerli tam ağaç (sorgusuz, sınıra takılmamış) varsa sorgu bellekte uygulanır. Eşleşme kuralı
/// gezinme sırasındakiyle aynıdır (katlanmış ad içerir ya da rol içerir).
fn filter_cached_full_tree(win: &WindowInfo, query: &str, max: usize) -> Option<Vec<UiElement>> {
    if a11y_events::cache_bypassed() {
        return None;
    }
    let prefix = format!("{}||", win.address);
    let keys: Vec<String> = {
        let cache = TREE_CACHE.get()?.lock().ok()?;
        cache
            .iter()
            .filter(|(k, v)| is_untruncated_full_entry(k, &prefix, v.elements.len(), v.truncated))
            .map(|(k, _)| k.clone())
            .collect()
    };
    let q = crate::eyes::fold(query);
    for key in keys {
        if let Some((all, false)) = cached_tree(&key, win) {
            let hits: Vec<UiElement> = all
                .into_iter()
                .filter(|e| crate::eyes::fold(&e.name).contains(q.as_str()) || e.role.to_lowercase().contains(q.as_str()))
                .take(max)
                .collect();
            return Some(hits);
        }
    }
    None
}

fn store_tree(
    key: String,
    win: &WindowInfo,
    generations_before: Option<std::collections::HashMap<String, u64>>,
    epoch_before: String,
    services: &[String],
    elements: &[UiElement],
    truncated: bool,
) {
    // Tarama sırasında dönem değiştiyse eylem öncesi ağacı yeni dönemle yazma.
    if epoch_before != a11y_events::action_epoch() {
        return;
    }
    let Some(before) = generations_before else { return };
    let epoch = epoch_before;
    // Uygulama henüz AT-SPI'a kaydolmamışsa (yeni açılmış) izlenecek servis yoktur: hiçbir olay
    // bu kaydı geçersiz kılamaz ve boş/eksik sonuç 5 sn boyunca dönerdi. Böyle sonuç saklanmaz.
    if services.is_empty() || elements.is_empty() {
        return;
    }
    let generations = services
        .iter()
        .map(|s| (s.clone(), before.get(s).or_else(|| before.get("")).copied().unwrap_or(0)))
        .collect();
    let cache = TREE_CACHE.get_or_init(Default::default);
    if let Ok(mut map) = cache.lock() {
        map.retain(|_, v| v.at.elapsed() < TREE_CACHE_MAX_AGE);
        map.insert(
            key,
            CachedTree {
                at: Instant::now(),
                epoch,
                geometry: [win.x, win.y, win.width, win.height],
                generations,
                elements: elements.to_vec(),
                truncated,
            },
        );
    }
}

/// Bir elemanın snapshot'lar arası kararlı kimliği (AT-SPI: D-Bus yolu; OCR: rol + ad + konum).
pub fn element_key(e: &UiElement) -> String {
    if e.dbus_path.is_empty() {
        format!("{}|{}|{},{}", e.role, e.name, e.click_point[0], e.click_point[1])
    } else {
        format!("{}{}", e.dbus_service, e.dbus_path)
    }
}

/// Pencere başına "eleman kimliği → mark" kaydı. Dosyada tutulur ki daemon, MCP ve CLI aynı
/// numaraları versin (`click-ui --mark` ortak işaret dosyasından okur). Eleman var olduğu sürece
/// numarası değişmez: üstte yeni bir eleman belirince alttakilerin numarası kaymaz; ajan önceki
/// snapshot'taki numarayla güvenle tıklar ve delta yalnız gerçekten değişeni taşır.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct WindowMarks {
    next: usize,
    keys: std::collections::HashMap<String, usize>,
    touched: u64,
}

const MARK_REGISTRY_WINDOWS: usize = 24;
const MARK_REGISTRY_KEYS: usize = 4000;

/// Taşmada yalnız anahtarlar temizlenir; mark sayacı korunur.
fn clear_mark_keys_keep_next(entry: &mut WindowMarks) {
    entry.keys.clear();
}

/// `marks_registry.json` daemon, MCP ve CLI arasında paylaşılır: oku-değiştir-yaz yarışında ikinci
/// yazan birincinin kayıtlarını siliyordu. Kilit, sahibi düşünce fd kapanarak bırakılır.
struct MarkRegistryLock(std::fs::File);

impl MarkRegistryLock {
    fn acquire(lock_path: &std::path::Path) -> Option<Self> {
        let file = fs::OpenOptions::new().create(true).write(true).open(lock_path).ok()?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        (rc == 0).then_some(Self(file))
    }
}

impl Drop for MarkRegistryLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn stabilize_marks(window: &str, elements: &mut [UiElement]) {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock();
    let path = crate::eyes::vision::runtime_dir().join("marks_registry.json");
    let _file_lock = MarkRegistryLock::acquire(&path.with_file_name("marks_registry.json.lock"));
    let mut registry: std::collections::HashMap<String, WindowMarks> = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let entry = registry.entry(window.to_string()).or_default();
    if entry.keys.len() > MARK_REGISTRY_KEYS {
        // Sayaç korunur; eski mark numaraları yeni elemanlara yeniden verilmez.
        clear_mark_keys_keep_next(entry);
    }
    for e in elements.iter_mut() {
        let key = element_key(e);
        e.mark = match entry.keys.get(&key) {
            Some(&m) => m,
            None => {
                entry.next += 1;
                entry.keys.insert(key, entry.next);
                entry.next
            }
        };
    }
    entry.touched = now_ms();
    if registry.len() > MARK_REGISTRY_WINDOWS {
        let mut by_age: Vec<(u64, String)> = registry.iter().map(|(k, v)| (v.touched, k.clone())).collect();
        by_age.sort();
        for (_, k) in by_age.into_iter().take(registry.len() - MARK_REGISTRY_WINDOWS) {
            registry.remove(&k);
        }
    }
    if let Ok(json) = serde_json::to_string(&registry) {
        crate::eyes::vision::atomic_write_str(&path, &json);
    }
}

/// Sınıf adının parçalarından biri tarayıcı adı mı. Alt dize araması "zenity"yi Zen tarayıcısı
/// sanıyordu: her okuma belge için 2,5 sn bekliyor, sihirbaz görevi 18 sn yerine 95 sn sürüyordu.
pub fn is_browser_class(class: &str) -> bool {
    is_browser_window(class)
}

fn found_named(elements: &[UiElement]) -> usize {
    elements.iter().filter(|e| !e.name.is_empty()).count()
}

/// Tarayıcı penceresinde görünen sayfanın adresi. Bulunamazsa `None` (yükleniyor, erişilebilirlik kapalı).
pub fn window_page_url(address: &str) -> Option<String> {
    let desktop = crate::eyes::compositor::capture_desktop_state().ok()?;
    let win = desktop.windows.iter().find(|w| w.address == address)?;
    let peers: Vec<Peer> = desktop
        .windows
        .iter()
        .filter(|w| w.address != win.address && w.mapped && win.pid > 0 && w.pid == win.pid)
        .map(|w| Peer {
            title: w.title.clone(),
            focused: w.focused,
            size: (w.width, w.height),
        })
        .collect();
    let conn = atspi_bus::connection().ok()?;
    let pids = cluster_pids_cached(win.pid);
    atspi_bus::block_on(async {
        let apps = atspi_bus::children(&conn, "org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root").await;
        for (service, root) in apps {
            if !atspi_bus::service_pid(&conn, &service).await.map_or(false, |p| pids.contains(&p)) {
                continue;
            }
            let mut tops = Vec::new();
            for (_, p) in atspi_bus::children(&conn, &service, &root).await {
                tops.push((p.clone(), atspi_bus::name(&conn, &service, &p).await.unwrap_or_default()));
            }
            // Adsız üst düğümler bildirim baloncuğudur (Chrome'un tam ekran uyarısı), pencere değil.
            tops.retain(|(_, n)| !n.trim().is_empty());
            // Başka pencerenin sitesi bu pencereninmiş gibi dönmesin: tek pencere yoksa başlık tutmalı.
            let mut level = if tops.len() == 1 {
                vec![tops[0].0.clone()]
            } else {
                let matched = tops_for_title(&tops, &win.title);
                if matched.is_empty() {
                    continue;
                } else if matched.len() == 1 {
                    matched
                } else {
                    match pick_tops(&conn, &service, &tops, &matched, win, &peers).await {
                        FramePick::One(p) => vec![p],
                        FramePick::Many(ps) => ps,
                        FramePick::All | FramePick::Ambiguous => continue,
                    }
                }
            };
            let mut budget = 600usize;
            while !level.is_empty() && budget > 0 {
                level.truncate(budget);
                budget -= level.len();
                let nodes = join_all(level.iter().map(|p| async {
                    futures_util::join!(
                        atspi_bus::role_name(&conn, &service, p),
                        atspi_bus::states(&conn, &service, p),
                        atspi_bus::children(&conn, &service, p),
                    )
                }))
                .await;
                let mut next = Vec::new();
                for (path, (role, states, kids)) in level.iter().zip(nodes) {
                    if !states.iter().any(|s| s == "showing") {
                        continue;
                    }
                    if role.as_deref().map_or(false, |r| r.starts_with("document")) {
                        if let Some(url) = atspi_bus::document_url(&conn, &service, path).await.filter(|u| !u.is_empty()) {
                            return Some(url);
                        }
                    }
                    next.extend(kids.into_iter().filter(|(s, _)| *s == service).map(|(_, p)| p));
                }
                level = next;
            }
        }
        None
    })
}

pub fn is_browser_window(class: &str) -> bool {
    const BROWSERS: &[&str] = &[
        "firefox", "librewolf", "floorp", "zen", "zen-browser", "chromium", "chrome", "google-chrome",
        "brave", "brave-browser", "vivaldi", "msedge", "microsoft-edge", "waterfox", "mullvadbrowser",
    ];
    let c = class.to_ascii_lowercase();
    c.split(|ch: char| ch == '.' || ch == '_' || ch == ' ')
        .any(|part| BROWSERS.contains(&part) || part.starts_with("firefox") || part.starts_with("chromium"))
}

/// Elemanın o anki durumları (önbelleksiz).
pub fn atspi_states(service: &str, path: &str) -> Vec<String> {
    let Ok(conn) = atspi_bus::connection() else { return Vec::new() };
    atspi_bus::block_on(atspi_bus::states(&conn, service, path))
}

/// Bir metin kutusunun güncel içeriği (yazma sonrası doğrulama için).
pub fn atspi_read_text(service: &str, path: &str) -> Option<String> {
    let conn = atspi_bus::connection().ok()?;
    atspi_bus::block_on(atspi_bus::text_or_value(&conn, service, path))
}

/// Alana `text` imleçte (seçim varsa onun yerine) yazılınca oluşması gereken içerik.
pub fn atspi_expected_after_insert(service: &str, path: &str, text: &str) -> Option<String> {
    let conn = atspi_bus::connection().ok()?;
    let (current, caret, selection) = atspi_bus::block_on(atspi_bus::text_state(&conn, service, path))?;
    let chars: Vec<char> = current.chars().collect();
    let len = chars.len() as i32;
    let (start, end) = selection.unwrap_or((caret, caret));
    let (start, end) = (start.clamp(0, len) as usize, end.clamp(0, len) as usize);
    let mut new: String = chars[..start].iter().collect();
    new.push_str(text);
    new.extend(chars[end..].iter());
    Some(new)
}

/// İçeriği değiştirir, geri okuyarak doğrular ve imleci sona koyar.
pub fn atspi_replace_text(service: &str, path: &str, content: &str) -> bool {
    let Ok(conn) = atspi_bus::connection() else { return false };
    atspi_bus::block_on(async {
        if atspi_bus::set_text_contents(&conn, service, path, content).await != Some(true) {
            return false;
        }
        let ok = atspi_bus::text_or_value(&conn, service, path).await.unwrap_or_default() == content;
        if ok {
            let _ = atspi_bus::set_caret(&conn, service, path, content.chars().count() as i32).await;
        }
        ok
    })
}

/// Görünür alanın dışındaki elemanı kaydırarak görünür yapar.
pub fn atspi_scroll_into_view(service: &str, path: &str) -> bool {
    let Ok(conn) = atspi_bus::connection() else { return false };
    atspi_bus::block_on(atspi_bus::scroll_to(&conn, service, path))
}

/// Sayısal kontrolün (spin button, kaydırıcı) değerini `Value.CurrentValue` ile yazar ve geri okur.
/// Metin yazmak GTK4 spin button'da değeri işlemiyordu (Enter ya da odak kaybı gerekir).
pub fn atspi_set_value(service: &str, path: &str, value: f64) -> bool {
    let Ok(conn) = atspi_bus::connection() else { return false };
    atspi_bus::block_on(async {
        atspi_bus::set_current_value(&conn, service, path, value).await
            && atspi_bus::current_value(&conn, service, path)
                .await
                .map_or(false, |v| (v - value).abs() < 1e-6)
    })
}

/// Düzenlenebilir bir AT-SPI metin kutusunun içeriğini doğrudan D-Bus (`EditableText.SetTextContents`) üzerinden değiştirir.
pub fn atspi_set_editable_text(service: &str, path: &str, new_text: &str) -> Result<bool> {
    let conn = atspi_bus::connection()?;
    atspi_bus::block_on(atspi_bus::set_text_contents(&conn, service, path, new_text))
        .ok_or_else(|| anyhow!("AT-SPI SetTextContents başarısız: {} {}", service, path))
}

/// K1 Kuralı: Wayland pencere-içi `(rx, ry)` koordinatlarını Hyprland ekran `(sx, sy)` koordinatlarına dönüştürür.
pub fn resolve_screen_coordinates(
    rx: i64,
    ry: i64,
    rw: i64,
    rh: i64,
    win: &WindowInfo,
) -> (i64, i64) {
    let already_global = (win.x > 50 || win.y > 50)
        && rx >= win.x
        && ry >= win.y
        && (rx + rw) <= (win.x + win.width + 20)
        && (ry + rh) <= (win.y + win.height + 20);

    if already_global {
        (rx, ry)
    } else {
        (win.x + rx, win.y + ry)
    }
}

/// 64-bit AT-SPI `StateSet` (`[low_u32, high_u32]`) bit maskesini okunabilir durum etiketlerine çevirir.
pub fn decode_atspi_states(low: u32, high: u32) -> Vec<String> {
    let bits = ((high as u64) << 32) | (low as u64);
    // Bit numaraları upstream `AtspiStateType` sırasıyla birebir eşleşmeli; kaymış etiketler
    // ajana yanlış durum bildiriyordu (ör. invalid_entry "read_only" görünüyordu).
    let table: &[(u32, &str)] = &[
        (1, "active"),
        (2, "armed"),
        (3, "busy"),
        (4, "checked"),
        (7, "editable"),
        (8, "enabled"),
        (9, "expandable"),
        (10, "expanded"),
        (12, "focused"),
        (15, "iconified"),
        (16, "modal"),
        (20, "pressed"),
        (23, "selected"),
        (24, "sensitive"),
        (25, "showing"),
        (28, "transient"),
        (30, "visible"),
        (32, "indeterminate"),
        (36, "invalid_entry"),
        (43, "read_only"),
    ];

    let mut out = Vec::new();
    for &(bit, label) in table {
        if (bits >> bit) & 1 == 1 {
            out.push(label.to_string());
        }
    }
    out
}

fn is_value_or_text_role(role: &str) -> bool {
    matches!(
        role,
        "text"
            | "entry"
            | "password text"
            | "combo box"
            | "slider"
            | "spin button"
            | "progress bar"
            | "scroll bar"
    )
}

/// Kendi adı olmayıp metnini Text arayüzünden veren kaplar (paragraf, durum çubuğu, uyarı).
fn is_text_container_role(role: &str) -> bool {
    matches!(
        role,
        "paragraph"
            | "status bar"
            | "statusbar"
            | "section"
            | "static"
            | "label"
            | "heading"
            | "notification"
            | "alert"
            | "list item"
            | "table cell"
            | "caption"
            | "block quote"
    )
}

fn is_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "push button"
            | "button"
            | "toggle button"
            | "check box"
            | "radio button"
            | "menu item"
            | "text"
            | "entry"
            | "password text"
            | "combo box"
            | "link"
            | "page tab"
            | "slider"
            | "spin button"
            | "switch"
            | "text box"
            | "menu button"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_coordinate_space_resolver_relative_to_global() {
        let win = WindowInfo {
            address: "0x123".to_string(),
            class: "firefox".to_string(),
            title: "Test".to_string(),
            pid: 1000,
            workspace_id: 1,
            workspace_name: "1".to_string(),
            monitor: 0,
            x: 400,
            y: 200,
            width: 1200,
            height: 800,
            floating: false,
            fullscreen: 0,
            xwayland: false,
            mapped: true,
            hidden: false,
            focused: true,
            protected_window: false,
        };

        let (sx, sy) = resolve_screen_coordinates(20, 30, 80, 32, &win);
        assert_eq!((sx, sy), (420, 230));

        let (gx, gy) = resolve_screen_coordinates(450, 250, 80, 32, &win);
        assert_eq!((gx, gy), (450, 250));
    }

    #[test]
    fn test_decode_atspi_states_bitmask() {
        // Bit 4 (checked), Bit 7 (editable), Bit 8 (enabled), Bit 12 (focused)
        let mask: u32 = (1 << 4) | (1 << 7) | (1 << 8) | (1 << 12);
        let states = decode_atspi_states(mask, 0);
        assert!(states.contains(&"checked".to_string()));
        assert!(states.contains(&"editable".to_string()));
        assert!(states.contains(&"enabled".to_string()));
        assert!(states.contains(&"focused".to_string()));
    }

    #[test]
    fn test_decode_atspi_states_matches_atspi_state_type() {
        // Bit 15 iconified, 28 transient, 30 visible, 32 indeterminate, 36 invalid_entry, 43 read_only.
        let bits: u64 = (1u64 << 15) | (1 << 28) | (1 << 30) | (1 << 32) | (1 << 36) | (1u64 << 43);
        let states = decode_atspi_states(bits as u32, (bits >> 32) as u32);
        for label in ["iconified", "transient", "visible", "indeterminate", "invalid_entry", "read_only"] {
            assert!(states.contains(&label.to_string()), "{}", label);
        }
        assert!(!states.contains(&"modal".to_string()));
    }

    fn el(mark: usize, name: &str, value: Option<&str>) -> UiElement {
        UiElement {
            mark,
            role: "push button".to_string(),
            name: name.to_string(),
            value: value.map(|v| v.to_string()),
            description: None,
            states: vec![],
            actions: vec![],
            rel_bounds: [0, 0, 10, 10],
            screen_bounds: [0, 0, 10, 10],
            click_point: [5, 5],
            dbus_service: String::new(),
            dbus_path: String::new(),
            container: None,
        }
    }

    #[test]
    fn browser_detection_is_by_name_not_substring() {
        for c in ["firefox", "org.mozilla.firefox", "firefox-esr", "zen", "chromium", "google-chrome", "brave-browser"] {
            assert!(is_browser_window(c), "{}", c);
        }
        for c in ["zenity", "org.kde.dolphin", "kitty", "org.gnome.Chromatic"] {
            assert!(!is_browser_window(c), "{}", c);
        }
    }

    #[test]
    fn name_match_only_when_pid_unresolved_and_class_nonempty() {
        assert!(name_may_match(None, "firefox", "firefox"));
        assert!(name_may_match(None, "zen", "zenity"));
        assert!(!name_may_match(Some(123), "firefox", "firefox"));
        assert!(!name_may_match(None, "firefox", ""));
        assert!(!name_may_match(None, "", "firefox"));
        assert!(!name_may_match(None, "kitty", "firefox"));
    }

    #[test]
    fn mark_overflow_clears_keys_but_keeps_next() {
        let mut entry = WindowMarks {
            next: 4001,
            touched: 42,
            ..Default::default()
        };
        entry.keys.insert("a".to_string(), 1);
        entry.keys.insert("b".to_string(), 2);
        clear_mark_keys_keep_next(&mut entry);
        assert!(entry.keys.is_empty());
        assert_eq!(entry.next, 4001);
    }

    #[test]
    fn test_needs_ocr_fallback_trivial_webkit_frame() {
        // Kanıtlanan senaryo: WebKitGTK/Tauri penceresi tek bir "frame" düğümü yayınlar
        // (name boş, value yok) -> eski `elements.is_empty()` kapısı OCR'ı atlıyordu.
        let trivial = vec![el(1, "", None)];
        assert_eq!(count_contentful_elements(&trivial), 0);
        assert!(needs_ocr_fallback(&trivial, false, false));
    }

    #[test]
    fn test_needs_ocr_fallback_rich_tree_skips_ocr() {
        let rich = vec![
            el(1, "Kaydet", None),
            el(2, "İptal", None),
            el(3, "Ara", Some("hello")),
        ];
        assert_eq!(count_contentful_elements(&rich), 3);
        assert!(!needs_ocr_fallback(&rich, false, false));
    }

    #[test]
    fn test_needs_ocr_fallback_contentful_threshold_two() {
        // Tam olarak 2 içerikli eleman -> çok az sayılır, OCR denenir.
        let two = vec![el(1, "A", None), el(2, "B", None)];
        assert!(needs_ocr_fallback(&two, false, false));

        // 3 içerikli eleman (trivial'ler araya karışsa bile) -> OCR denenmez.
        let three = vec![
            el(1, "A", None),
            el(2, "B", None),
            el(3, "", None),
            el(4, "C", None),
        ];
        assert_eq!(count_contentful_elements(&three), 3);
        assert!(!needs_ocr_fallback(&three, false, false));
    }

    #[test]
    fn test_needs_ocr_fallback_terminal_rule_preserved() {
        // Terminal + sorgu yok -> içerik trivial olsa bile OCR'a düşme (terminal PTY yeterli).
        let trivial = vec![el(1, "", None)];
        assert!(!needs_ocr_fallback(&trivial, true, false));
        // Terminal + sorgu var -> OCR denenir.
        assert!(needs_ocr_fallback(&trivial, true, true));
        // Terminal + sorgu var ama içerik zengin -> denenmez.
        let rich = vec![
            el(1, "A", None),
            el(2, "B", None),
            el(3, "C", None),
        ];
        assert!(!needs_ocr_fallback(&rich, true, true));
    }

    #[test]
    fn window_title_picks_its_own_top_level() {
        let t = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        let tops = t(&[("/1", "belge.txt"), ("/2", "Ayarlar"), ("/3", "")]);
        assert_eq!(tops_for_title(&tops, "belge.txt — Kate"), vec!["/1"]);
        assert_eq!(tops_for_title(&tops, "Ayarlar"), vec!["/2"]);
        assert!(tops_for_title(&tops, "Başka").is_empty());
        assert!(tops_for_title(&tops, "").len() <= 1);
    }

    fn top(path: &str, name: &str, active: bool, size: Option<(i64, i64)>) -> Top {
        Top {
            path: path.to_string(),
            name: name.to_string(),
            active,
            size,
        }
    }

    fn peer(title: &str, focused: bool, size: (i64, i64)) -> Peer {
        Peer {
            title: title.to_string(),
            focused,
            size,
        }
    }

    #[test]
    fn pick_frame_all_branches() {
        // Aday yok -> All
        let tops = vec![top("/1", "A", false, None), top("/2", "B", false, None)];
        assert_eq!(pick_frame(&tops, "C", false, (800, 600), &[]), FramePick::All);

        // Tek aday -> One
        assert_eq!(pick_frame(&tops, "A", false, (800, 600), &[]), FramePick::One("/1".to_string()));

        // (a) Odaklı pencere ve tek active aday -> One
        let dup = vec![
            top("/1", "Doc", false, Some((800, 600))),
            top("/2", "Doc", true, Some((800, 600))),
        ];
        let same_peer = [peer("Doc", false, (800, 600))];
        assert_eq!(pick_frame(&dup, "Doc", true, (800, 600), &same_peer), FramePick::One("/2".to_string()));

        // (b) Odaksız pencere + odaklı peer -> active olan elenir, tek kalırsa One
        let focused_peer = [peer("Doc", true, (800, 600))];
        assert_eq!(pick_frame(&dup, "Doc", false, (800, 600), &focused_peer), FramePick::One("/1".to_string()));

        // (c) Boyut ±2 eşleşmesi ve aynı başlıklı peer'ın boyutu farklı -> One
        let sized = vec![
            top("/1", "Doc", false, Some((801, 599))),
            top("/2", "Doc", false, Some((1000, 700))),
        ];
        let diff_size_peer = [peer("Doc", false, (1000, 700))];
        assert_eq!(pick_frame(&sized, "Doc", false, (800, 600), &diff_size_peer), FramePick::One("/1".to_string()));

        // (c) Aynı başlıklı peer da ±2 aynı boyuttaysa elenemez -> Ambiguous
        let same_size_peer = [peer("Doc", false, (802, 598))];
        assert_eq!(pick_frame(&sized, "Doc", false, (800, 600), &same_size_peer), FramePick::Ambiguous);

        // (d) Aynı başlıklı peer yoksa birden çok aday -> Many
        let inactive = vec![
            top("/1", "Doc", false, Some((800, 600))),
            top("/2", "Doc", false, Some((800, 600))),
        ];
        assert_eq!(
            pick_frame(&inactive, "Doc", false, (800, 600), &[peer("Other", false, (800, 600))]),
            FramePick::Many(vec!["/1".to_string(), "/2".to_string()])
        );

        // Çerçeveler kısa ad taşıyor, pencere başlıkları farklı: öteki pencere yine rakiptir.
        let short = vec![
            top("/1", "Firefox", false, Some((800, 600))),
            top("/2", "Firefox", false, Some((800, 600))),
        ];
        assert_eq!(
            pick_frame(&short, "A — Firefox", false, (800, 600), &[peer("B — Firefox", false, (800, 600))]),
            FramePick::Ambiguous
        );
        // Odaklı pencere yarışmıyorsa active olan aday elenmez.
        assert_eq!(
            pick_frame(&dup, "Doc", false, (800, 600), &[peer("Doc", false, (800, 600)), peer("Ayarlar", true, (300, 200))]),
            FramePick::Ambiguous
        );

        // (e) Aynı başlıklı peer var, active ve boyut ayırmıyorsa -> Ambiguous
        assert_eq!(pick_frame(&inactive, "Doc", false, (800, 600), &same_peer), FramePick::Ambiguous);
    }

    #[test]
    fn click_action_index_rules() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(click_action_index(&s(&["showmenu", "open", "Click"])), Some(2));
        assert_eq!(click_action_index(&s(&["Open", "Press"])), Some(1));
        assert_eq!(click_action_index(&s(&["uncheck", "toggle", "check"])), Some(1));
        assert_eq!(click_action_index(&s(&["select", "uncheck"])), Some(1));
        assert_eq!(click_action_index(&s(&["open", "jump", "activate"])), Some(2));
        assert_eq!(click_action_index(&s(&[])), Some(0));
        assert_eq!(click_action_index(&s(&["custom"])), Some(0));
        assert_eq!(click_action_index(&s(&["SetFocus"])), None);
        assert_eq!(click_action_index(&s(&["showmenu"])), None);
        assert_eq!(click_action_index(&s(&["Show Menu"])), None);
        assert_eq!(click_action_index(&s(&["Expand or Contract"])), None);
        assert_eq!(click_action_index(&s(&["foo", "bar"])), None);
    }

    #[test]
    fn truncated_cache_entry_is_not_filtered() {
        assert!(is_untruncated_full_entry("0x1||50", "0x1||", 10, false));
        assert!(!is_untruncated_full_entry("0x1||50", "0x1||", 10, true));
        assert!(!is_untruncated_full_entry("0x1||50", "0x1||", 50, false));
        assert!(!is_untruncated_full_entry("0x1|ara|50", "0x1||", 10, false));
    }
}
