use crate::daemon::ring_buffer::now_ms;
use crate::protocol::types::{
    CompositorEvent, DesktopState, KeybindInfo, LayerSurfaceInfo, MonitorInfo, WindowInfo,
    WorkspaceInfo,
};
use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

const AUTH_KEYWORDS: &[&str] = &[
    "polkit",
    "pinentry",
    "hyprlock",
    "swaylock",
    "gtklock",
    "gcr-prompter",
    "lxpolkit",
    "xfce-polkit",
    "kde-polkit",
];

const PROTECTED_WINDOW_KEYWORDS: &[&str] = &[
    "antigravity",
    "pc-eye",
    "1password",
    "bitwarden",
    "keepassxc",
];

/// Hyprland `.socket.sock` veya `.socket2.sock` yolunu bulur.
pub fn resolve_hyprland_socket(socket_name: &str) -> Result<PathBuf> {
    // pc-eye-wm oturumu: olay soketi wm'in Hyprland biçimli olay akışı; istek soketi yok
    // (istekler `hypr_request_raw` içinde wm IPC'sine çevrilir).
    if crate::wm_backend::active() {
        return match socket_name {
            ".socket2.sock" => crate::wm_backend::events_path()
                .filter(|p| p.exists())
                .ok_or_else(|| anyhow!("pc-eye-wm olay soketi yok")),
            other => Err(anyhow!("pc-eye-wm oturumunda Hyprland soketi yok ({})", other)),
        };
    }
    let runtime_dir = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/1000".to_string());
    if let Ok(sig) = env::var("HYPRLAND_INSTANCE_SIGNATURE") {
        let p = PathBuf::from(&runtime_dir)
            .join("hypr")
            .join(&sig)
            .join(socket_name);
        if p.exists() {
            return Ok(p);
        }
    }
    // Ajan oturumunda başka bir örneğe düşmek, ajanın kullanıcının masaüstünü sürmesi demektir:
    // iç Hyprland kapanınca ajan kullanıcının pencerelerini görmeye başlamıştı (paralel ölçüm 125142).
    if let Some(name) = crate::session::active_name() {
        return Err(anyhow!("ajan oturumu `{}` kapalı: Hyprland soketi yok ({})", name, socket_name));
    }

    let hypr_dir = PathBuf::from(&runtime_dir).join("hypr");
    if hypr_dir.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&hypr_dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join(socket_name).exists())
            .collect();
        entries.sort();
        if let Some(last) = entries.pop() {
            return Ok(last.join(socket_name));
        }
    }

    Err(anyhow!(
        "Hyprland UNIX soketi bulunamadı ({}/hypr/*/{}). Kullanıcının kendi masaüstü yalnız Hyprland'de yönetilir; başka masaüstlerinde yalıtılmış oturumu kullanın: PC_EYE_SESSION=agent pc-eye <komut>",
        runtime_dir,
        socket_name
    ))
}

/// Hyprland `.socket.sock` üzerinden süreç başlatmadan (<0.3ms) ham komut/sorgu çalıştırır.
pub fn hypr_request_raw(command: &str) -> Result<String> {
    // pc-eye-wm oturumu: Hyprland yok, istek wm'in IPC'sinden Hyprland biçiminde yanıtlanır.
    if crate::wm_backend::active() {
        return crate::wm_backend::hypr_emulate(command);
    }
    let sock_path = resolve_hyprland_socket(".socket.sock")?;
    let mut stream = UnixStream::connect(&sock_path)
        .with_context(|| format!("Hyprland soketine bağlanılamadı: {}", sock_path.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(command.as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;

    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes)?;
    // Bozuk UTF-8 içeren tek bir pencere başlığı bütün IPC okumasını düşürmesin.
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Çalışma alanı nesnesinin (`activeWorkspace`, istemcinin `workspace`'i, `workspaces` öğesi) id'si.
///
/// Hyprland 0.57 adlı çalışma alanları için JSON'da `id` vermiyor (yalnız `name`/`type`/`address`;
/// 2026-11-13, 0.57.2'de ölçüldü). Eskiden adlılar negatif id alırdı; ajan oturumu (`session.rs`)
/// "adlı mı" kararını ve görünürlük karşılaştırmaları id eşitliğini buna dayandırıyor. id yoksa:
/// sayısal ad -> o sayı, diğer ad -> addan türetilen sabit negatif id.
pub fn workspace_id_of(ws: Option<&Value>, fallback: i64) -> i64 {
    let Some(ws) = ws else { return fallback };
    if let Some(id) = ws.get("id").and_then(|v| v.as_i64()) {
        return id;
    }
    match ws.get("name").and_then(|v| v.as_str()) {
        Some(n) if !n.is_empty() => n.parse::<i64>().unwrap_or_else(|_| named_workspace_id(n)),
        _ => fallback,
    }
}

/// Adlı çalışma alanı için süreçler arası sabit negatif id (FNV-1a; std hasher'ı tohumlu).
/// -1000'in altında: özel çalışma alanlarının (-98, -99 ...) aralığıyla çakışmaz.
fn named_workspace_id(name: &str) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.trim_start_matches("name:").bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    -((h % 1_000_000_000) as i64) - 1000
}

/// Hyprland `.socket.sock` üzerinden JSON sorgusu (`j/<endpoint>`) çalıştırır.
pub fn hypr_query_json(endpoint: &str) -> Result<Value> {
    let cmd = format!("j/{}", endpoint.trim_start_matches("j/"));
    let raw = hypr_request_raw(&cmd)?;
    let val: Value = serde_json::from_str(&raw)
        .with_context(|| format!("Hyprland JSON ayrıştırma hatası ({}): {}", cmd, raw))?;
    Ok(val)
}

fn parse_batch(raw: &str, expected: usize) -> Result<Vec<Value>> {
    let mut values = Vec::with_capacity(expected);
    for item in serde_json::Deserializer::from_str(raw).into_iter::<Value>() {
        values.push(item.context("Hyprland batch JSON ayrıştırma hatası")?);
    }
    if values.len() != expected {
        return Err(anyhow!(
            "Hyprland batch yanıt sayısı uyuşmadı: beklenen {}, gelen {}",
            expected,
            values.len()
        ));
    }
    Ok(values)
}

fn hypr_batch_json(endpoints: &[&str]) -> Result<Vec<Value>> {
    if endpoints.is_empty() {
        return Ok(Vec::new());
    }
    if crate::wm_backend::active() {
        return endpoints.iter().map(|e| hypr_query_json(e)).collect();
    }
    let cmd = format!(
        "[[BATCH]]{}",
        endpoints
            .iter()
            .map(|e| format!("j/{}", e.trim_start_matches("j/")))
            .collect::<Vec<_>>()
            .join(" ; ")
    );
    let raw = hypr_request_raw(&cmd)?;
    parse_batch(&raw, endpoints.len())
}

/// Hyprland `dispatch` komutunu ham metinle gönderir. Yanıt yalnızca `ok` ise başarıdır;
/// `error:`/`warning:` gibi her şey (Lua tarafı pencere bulunamadı uyarıları dahil) hata sayılır.
pub fn hypr_dispatch(args: &str) -> Result<String> {
    let cmd = format!("dispatch {}", args.trim());
    let resp = hypr_request_raw(&cmd)?;
    if resp.trim() == "ok" {
        Ok("ok".to_string())
    } else {
        Err(anyhow!(
            "Hyprland dispatch hatası (`{}`): {}",
            cmd,
            if resp.trim().is_empty() { "(boş yanıt)" } else { resp.trim() }
        ))
    }
}

/// Yapılandırılmış Hyprland dispatch isteği. Hyprland >= 0.55 Lua tabanlı (`hl.dsp.*`),
/// eski sürümler `movecursor X Y` biçimini kullanır; her iki sözdizimi de burada üretilir.
#[derive(Debug, Clone)]
pub enum HyprDispatch {
    CursorMove { x: i64, y: i64 },
    FocusWindow(String),
    FocusWorkspace(String),
    CloseWindow(String),
    MoveToWorkspaceSilent { workspace: String, address: String },
    ToggleFloat(Option<String>),
    /// `maximized=false` gerçek tam ekran, `true` yalnız büyütme. `state`: `None` geçiş (toggle),
    /// `Some(true)` kur, `Some(false)` kaldır. Hedef pencere yoksa aktif pencere.
    Fullscreen { maximized: bool, state: Option<bool>, window: Option<String> },
    /// `X Y` mutlak konum; hedef pencere adresi (yoksa aktif pencere).
    MoveExact { coords: String, window: Option<String> },
    /// `W H` mutlak boyut; hedef pencere adresi (yoksa aktif pencere).
    ResizeExact { coords: String, window: Option<String> },
    /// Komutu Hyprland üzerinden başlatır; pencere odak çalmadan verilen çalışma alanında açılır.
    ExecSilent { command: String, workspace: String },
    SetProp { address: String, prop: &'static str, value: &'static str },
    TagWindow { address: String, tag: &'static str },
}

fn lua_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Çalışma alanı kimliği sayıysa Lua sayı, değilse (isim, `e+1`, `special:x`) metin olarak yazılır.
fn lua_ws(ws: &str) -> String {
    match ws.trim().parse::<i64>() {
        Ok(n) => n.to_string(),
        Err(_) => lua_str(ws.trim()),
    }
}

fn two_nums(s: &str) -> Option<(i64, i64)> {
    let mut it = s.split_whitespace();
    let a = it.next()?.parse().ok()?;
    let b = it.next()?.parse().ok()?;
    Some((a, b))
}

impl HyprDispatch {
    /// Hyprland 0.55+ Lua dispatcher ifadesi.
    pub fn lua(&self) -> String {
        let win = |a: &str| lua_str(&format!("address:{}", a));
        match self {
            Self::CursorMove { x, y } => format!("hl.dsp.cursor.move({{x={}, y={}}})", x, y),
            Self::FocusWindow(a) => format!("hl.dsp.focus({{window={}}})", win(a)),
            Self::FocusWorkspace(w) => format!("hl.dsp.focus({{workspace={}}})", lua_ws(w)),
            Self::CloseWindow(a) => format!("hl.dsp.window.close({{window={}}})", win(a)),
            Self::MoveToWorkspaceSilent { workspace, address } => format!(
                "hl.dsp.window.move({{workspace={}, follow=false, window={}}})",
                lua_ws(workspace),
                win(address)
            ),
            Self::ToggleFloat(None) => "hl.dsp.window.float({action=\"toggle\"})".to_string(),
            Self::ToggleFloat(Some(a)) => {
                format!("hl.dsp.window.float({{action=\"toggle\", window={}}})", win(a))
            }
            Self::Fullscreen { maximized, state, window } => {
                let mut fields = vec![format!(
                    "mode=\"{}\"",
                    if *maximized { "maximized" } else { "fullscreen" }
                )];
                if let Some(on) = state {
                    fields.push(format!("action=\"{}\"", if *on { "set" } else { "unset" }));
                }
                if let Some(a) = window {
                    fields.push(format!("window={}", win(a)));
                }
                format!("hl.dsp.window.fullscreen({{{}}})", fields.join(", "))
            }
            Self::MoveExact { coords, window } => {
                let w = window.as_deref().map(|a| format!(", window={}", win(a))).unwrap_or_default();
                match two_nums(coords) {
                    Some((x, y)) => format!("hl.dsp.window.move({{x={}, y={}{}}})", x, y, w),
                    None => format!("hl.dsp.window.move({{x={}{}}})", lua_str(coords), w),
                }
            }
            Self::ResizeExact { coords, window } => {
                let w = window.as_deref().map(|a| format!(", window={}", win(a))).unwrap_or_default();
                match two_nums(coords) {
                    Some((x, y)) => format!("hl.dsp.window.resize({{x={}, y={}{}}})", x, y, w),
                    None => format!("hl.dsp.window.resize({{x={}{}}})", lua_str(coords), w),
                }
            }
            Self::ExecSilent { command, workspace } => format!(
                "hl.dsp.exec_cmd({}, {{ workspace = {} }})",
                lua_str(command),
                lua_str(&format!("{} silent", workspace))
            ),
            Self::SetProp { address, prop, value } => format!(
                "hl.dsp.window.set_prop({{window={}, prop={}, value={}}})",
                win(address),
                lua_str(prop),
                lua_str(value)
            ),
            Self::TagWindow { address, tag } => format!(
                "hl.dsp.window.tag({{tag={}, window={}}})",
                lua_str(tag),
                win(address)
            ),
        }
    }

    /// Klasik sözdizimi bu isteği aynı anlamla ifade edebiliyor mu? Hedefli/kur-kaldır fullscreen
    /// edemez; oraya düşmek isteği yanlışlıkla kullanıcının aktif penceresine uygular.
    pub fn legacy_equivalent(&self) -> bool {
        !matches!(self, Self::Fullscreen { window: Some(_), .. } | Self::Fullscreen { state: Some(_), .. })
    }

    /// Hyprland < 0.55 klasik dispatcher sözdizimi.
    pub fn legacy(&self) -> String {
        match self {
            Self::CursorMove { x, y } => format!("movecursor {} {}", x, y),
            Self::FocusWindow(a) => format!("focuswindow address:{}", a),
            Self::FocusWorkspace(w) => format!("workspace {}", w),
            Self::CloseWindow(a) => format!("closewindow address:{}", a),
            Self::MoveToWorkspaceSilent { workspace, address } => {
                format!("movetoworkspacesilent {},address:{}", workspace, address)
            }
            Self::ToggleFloat(None) => "togglefloating".to_string(),
            Self::ToggleFloat(Some(a)) => format!("togglefloating address:{}", a),
            // Klasik sözdizimi hedef pencere/kur-kaldır desteklemez: aktif pencerede geçiş yapar.
            Self::Fullscreen { maximized, .. } => {
                format!("fullscreen {}", if *maximized { 1 } else { 0 })
            }
            Self::MoveExact { coords, window: None } => format!("moveactive exact {}", coords),
            Self::MoveExact { coords, window: Some(a) } => {
                format!("movewindowpixel exact {},address:{}", coords, a)
            }
            Self::ResizeExact { coords, window: None } => format!("resizeactive exact {}", coords),
            Self::ResizeExact { coords, window: Some(a) } => {
                format!("resizewindowpixel exact {},address:{}", coords, a)
            }
            Self::ExecSilent { command, workspace } => format!("exec [workspace {} silent] {}", workspace, command),
            Self::SetProp { address, prop, value } => {
                format!("setprop address:{} {} {}", address, prop, value)
            }
            Self::TagWindow { address, tag } => {
                format!("tagwindow {} address:{}", tag, address)
            }
        }
    }
}

/// 0 = bilinmiyor, 1 = Lua sözdizimi çalıştı, 2 = klasik sözdizimi çalıştı.
static DISPATCH_MODE: AtomicU8 = AtomicU8::new(0);

/// Tek merkezî dispatch noktası: önce bilinen/çalışan sözdizimini dener, hata olursa diğerine düşer.
/// Başarılı sözdizimi sonraki çağrılar için hatırlanır. Her iki yol da başarısızsa ilk hata döner.
pub fn hypr_dispatch_cmd(d: &HyprDispatch) -> Result<String> {
    crate::director::cancel::check()?;
    dispatch_any(d)
}

fn dispatch_any(d: &HyprDispatch) -> Result<String> {
    let attempts: [(u8, String); 2] = if DISPATCH_MODE.load(Ordering::Relaxed) == 2 {
        [(2, d.legacy()), (1, d.lua())]
    } else {
        [(1, d.lua()), (2, d.legacy())]
    };
    let mut first_err = None;
    for (mode, cmd) in attempts {
        if mode == 2 && !d.legacy_equivalent() {
            continue;
        }
        match hypr_dispatch(&cmd) {
            Ok(r) => {
                DISPATCH_MODE.store(mode, Ordering::Relaxed);
                return Ok(r);
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }
    Err(first_err.unwrap_or_else(|| anyhow!("Hyprland dispatch hatası")))
}

/// Monitörlerde o an görünür olan çalışma alanları (etkin + açık özel/scratchpad alanlar).
pub fn shown_workspaces(monitors: &[MonitorInfo]) -> Vec<i64> {
    let mut out = Vec::with_capacity(monitors.len() * 2);
    for m in monitors {
        out.push(m.active_workspace_id);
        if let Some(sp) = m.special_workspace_id {
            out.push(sp);
        }
    }
    out
}

/// Hyprland görünmeyen çalışma alanındaki pencereye kare göndermez; a11y ağacı bayat kalır.
/// Salt okunur kipte, wm_backend etkinse, eşlenmemiş/görünür veya zaten işlenmişse false döner.
pub fn keep_hidden_window_fresh(win: &WindowInfo, monitors: &[MonitorInfo]) -> bool {
    if crate::director::control::read_only()
        || crate::wm_backend::active()
        || !win.mapped
        || win.protected_window
        || shown_workspaces(monitors).contains(&win.workspace_id)
    {
        return false;
    }
    static FRESH_WINDOWS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    let mut seen = FRESH_WINDOWS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // Kapanan pencerenin adresi yeniden kullanılabilir; pid de anahtara girer.
    let key = format!("{}:{}", win.address, win.pid);
    if seen.contains(&key) {
        return false;
    }
    let prop = HyprDispatch::SetProp {
        address: win.address.clone(),
        prop: "render_unfocused",
        value: "1",
    };
    if dispatch_any(&prop).is_err() {
        return false;
    }
    // Etiket değişimi Hyprland'e kuralları yeniden okutur; özellik tek başına kareleri başlatmaz.
    let tag = HyprDispatch::TagWindow {
        address: win.address.clone(),
        tag: "+pc-eye-fresh",
    };
    if dispatch_any(&tag).is_err() {
        return false;
    }
    seen.insert(key);
    true
}

pub fn is_auth_surface(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    AUTH_KEYWORDS.iter().any(|k| lower.contains(k))
}

/// `/home/u/pc-eye`, `src/pc-eye` dosya yoludur; `1password.com/giris`, `https://…` adrestir ve denetlenir.
fn is_file_path_word(word: &str) -> bool {
    match word.split_once('/') {
        None => false,
        Some((head, _)) => head == "file:" || head.starts_with('.') || !head.contains(['.', ':']),
    }
}

pub fn is_protected_window(class: &str, title: &str) -> bool {
    // Tarayıcıda başlığı sayfa yazar: `1Password/Giriş` yol sayılıp denetimden düşmemeli.
    let browser = crate::eyes::ui_atspi::is_browser_class(class);
    let c = class.to_ascii_lowercase();
    // Başlıktaki dosya yolu parçaları (`/…/pc-eye-eval/…`) eşleşmeye katılmaz: dosya yöneticisi ya da
    // düzenleyici bir klasörü gösterdi diye pencere korumalı sayılıp ajanın girdisi reddediliyordu
    // (Dolphin araması: başlık tam yolu içeriyor). Uygulama adı ve başlığın geri kalanı yine denetlenir.
    let t: String = title
        .split_whitespace()
        .filter(|w| browser || !is_file_path_word(w))
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    PROTECTED_WINDOW_KEYWORDS
        .iter()
        .any(|k| c.contains(k) || t.contains(k))
        || is_auth_surface(class)
        || is_auth_surface(&t)
}

/// `0x…` ya da en az 8 haneli onaltılık dizgi adres sayılır; "cafe" gibi kısa başlıklar sayılmaz.
fn looks_like_window_address(s: &str) -> bool {
    let t = s.trim().to_ascii_lowercase();
    let hex = t.strip_prefix("0x").unwrap_or(&t);
    !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit()) && (t.starts_with("0x") || hex.len() >= 8)
}

fn hex_address(s: &str) -> String {
    let t = s.trim().to_ascii_lowercase();
    if t.starts_with("0x") { t } else { format!("0x{}", t) }
}

fn describe_windows<'a>(windows: impl Iterator<Item = &'a WindowInfo>) -> String {
    windows
        .take(8)
        .map(|w| format!("{} «{}» ({})", w.address, w.title, w.class))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Pencere referansını adrese çözer: adres, tam başlık, başlık parçası, sınıf (bu sırayla).
/// Ajanlar başlıkla sormayı doğal bulur; belirsizlikte tahmin etmek yerine adayları listeler.
pub fn resolve_window_ref(reference: &str, windows: &[WindowInfo]) -> Result<String> {
    if looks_like_window_address(reference) {
        let norm = hex_address(reference);
        return if windows.iter().any(|w| w.address == norm) {
            Ok(norm)
        } else {
            Err(anyhow!(
                "Pencere bulunamadı: {} (açık pencereler: {})",
                norm,
                describe_windows(windows.iter())
            ))
        };
    }
    let q = reference.trim().to_lowercase();
    let tiers: [&dyn Fn(&WindowInfo) -> bool; 4] = [
        &|w| w.title.to_lowercase() == q,
        &|w| w.title.to_lowercase().contains(&q),
        &|w| w.class.to_lowercase() == q,
        &|w| w.class.to_lowercase().contains(&q),
    ];
    for tier in tiers {
        let hits: Vec<&WindowInfo> = windows.iter().filter(|w| tier(w)).collect();
        match hits.len() {
            0 => continue,
            1 => return Ok(hits[0].address.clone()),
            _ => {
                return Err(anyhow!(
                    "`{}` birden çok pencereyle eşleşti, adres ver: {}",
                    reference,
                    describe_windows(hits.into_iter())
                ))
            }
        }
    }
    Err(anyhow!(
        "`{}` adres, başlık veya sınıfla eşleşen pencere yok (açık pencereler: {})",
        reference,
        describe_windows(windows.iter())
    ))
}

/// Pencere referansını adrese çevirir; başlık/sınıf verildiyse Hyprland'den çözer.
/// Çözülemezse girdiyi olduğu gibi döner, böylece çağıranın "bulunamadı" hatası onu gösterir.
pub fn normalize_window_address(addr: &str) -> String {
    if looks_like_window_address(addr) {
        return hex_address(addr);
    }
    capture_desktop_state()
        .ok()
        .and_then(|d| resolve_window_ref(addr, &d.windows).ok())
        .unwrap_or_else(|| addr.trim().to_string())
}

/// Hyprland `j/binds` üzerinden kullanıcının tanımladığı tüm kısayolları çözümler.
pub fn list_hyprland_binds() -> Result<Vec<KeybindInfo>> {
    let val = hypr_query_json("binds")?;
    let mut binds = Vec::new();
    if let Some(arr) = val.as_array() {
        for b in arr {
            let modmask = b.get("modmask").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let key = b
                .get("key")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if key.is_empty() {
                continue;
            }
            let dispatcher = b
                .get("dispatcher")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let arg = b
                .get("arg")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let description = b
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let submap = b
                .get("submap")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            let combo = format_modmask_combo(modmask, &key);
            binds.push(KeybindInfo {
                combo,
                modmask,
                key,
                dispatcher,
                arg,
                description,
                submap,
            });
        }
    }
    Ok(binds)
}

pub fn format_modmask_combo(modmask: u32, key: &str) -> String {
    let mut parts = Vec::new();
    if modmask & 64 != 0 {
        parts.push("SUPER");
    }
    if modmask & 4 != 0 {
        parts.push("CTRL");
    }
    if modmask & 8 != 0 {
        parts.push("ALT");
    }
    if modmask & 1 != 0 {
        parts.push("SHIFT");
    }
    parts.push(key);
    parts.join("+")
}

fn special_workspace_id_of(ws: Option<&Value>) -> Option<i64> {
    let w = ws?;
    let name = w.get("name").and_then(|v| v.as_str()).unwrap_or("");
    if name.is_empty() {
        None
    } else {
        Some(workspace_id_of(Some(w), 0))
    }
}

/// Göz 1: Tüm masaüstü, monitör, çalışma alanı, pencere ve katman durumunu tek seferde toplar.
pub fn capture_desktop_state() -> Result<DesktopState> {
    let ts = now_ms();

    // Altı sorgu tek batch'ten okunur; okuma sırasında odak değişse de liste ve aktif pencere çelişmez.
    let batch = hypr_batch_json(&[
        "cursorpos",
        "activewindow",
        "monitors",
        "workspaces",
        "clients",
        "layers",
    ])
    .ok();
    let (cursor_val, active_val, monitors_val, workspaces_val, clients_val, layers_val) =
        match batch {
            Some(v) if v.len() == 6 => {
                let mut it = v.into_iter();
                (
                    it.next().unwrap_or(Value::Null),
                    it.next().unwrap_or(Value::Null),
                    it.next().unwrap_or(Value::Null),
                    it.next().unwrap_or(Value::Array(vec![])),
                    it.next().unwrap_or(Value::Null),
                    it.next().unwrap_or(Value::Null),
                )
            }
            _ => (
                hypr_query_json("cursorpos").unwrap_or(Value::Null),
                hypr_query_json("activewindow").unwrap_or(Value::Null),
                // Kompozitör sorgusu başarısız olursa hatayı yutma: guard boş liste görüp masaüstünü
                // "boş" sanarak girdi enjeksiyonuna izin veriyordu (kapalı-başarısız olmalı).
                hypr_query_json("monitors")?,
                hypr_query_json("workspaces").unwrap_or(Value::Array(vec![])),
                // Pencere listesi alınamazsa hatayı yay; boş liste guard'ı yanlış karara itiyordu.
                hypr_query_json("clients")?,
                hypr_query_json("layers").unwrap_or(Value::Null),
            ),
        };
    let cursor_x = cursor_val.get("x").and_then(|v| v.as_i64()).unwrap_or(0);
    let cursor_y = cursor_val.get("y").and_then(|v| v.as_i64()).unwrap_or(0);
    let active_window_address = active_val
        .get("address")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty() && *s != "0x0")
        .map(normalize_window_address);
    let active_window_class = active_val
        .get("class")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let active_window_title = active_val
        .get("title")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let active_window_pid = active_val
        .get("pid")
        .and_then(|v| v.as_i64())
        .filter(|&p| p > 0)
        .map(|p| p as i32);

    let mut monitors = Vec::new();
    if let Some(arr) = monitors_val.as_array() {
        for m in arr {
            monitors.push(MonitorInfo {
                id: m.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
                name: m
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                width: m.get("width").and_then(|v| v.as_i64()).unwrap_or(0),
                height: m.get("height").and_then(|v| v.as_i64()).unwrap_or(0),
                x: m.get("x").and_then(|v| v.as_i64()).unwrap_or(0),
                y: m.get("y").and_then(|v| v.as_i64()).unwrap_or(0),
                scale: m.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0),
                active_workspace_id: workspace_id_of(m.get("activeWorkspace"), 1),
                active_workspace_name: m
                    .get("activeWorkspace")
                    .and_then(|w| w.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("1")
                    .to_string(),
                special_workspace_id: special_workspace_id_of(m.get("specialWorkspace")),
                focused: m.get("focused").and_then(|v| v.as_bool()).unwrap_or(false),
            });
        }
    }

    let mut workspaces = Vec::new();
    if let Some(arr) = workspaces_val.as_array() {
        for w in arr {
            workspaces.push(WorkspaceInfo {
                id: workspace_id_of(Some(w), 0),
                name: w
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                monitor: w
                    .get("monitor")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                windows: w.get("windows").and_then(|v| v.as_i64()).unwrap_or(0),
                has_fullscreen: w
                    .get("hasfullscreen")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                last_window: w
                    .get("lastwindow")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                last_window_title: w
                    .get("lastwindowtitle")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }
    workspaces.sort_by_key(|w| w.id);

    let mut windows = Vec::new();
    let mut auth_guard_tripped = false;
    let mut auth_guard_reason = None;

    if let Some(arr) = clients_val.as_array() {
        for c in arr {
            let addr = c
                .get("address")
                .and_then(|v| v.as_str())
                .map(normalize_window_address)
                .unwrap_or_default();
            let class = c
                .get("class")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let title = c
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let pid = c.get("pid").and_then(|v| v.as_i64()).unwrap_or(-1) as i32;
            let at = c.get("at").and_then(|v| v.as_array());
            let size = c.get("size").and_then(|v| v.as_array());
            let x = at
                .and_then(|a| a.first())
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let y = at
                .and_then(|a| a.get(1))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let width = size
                .and_then(|s| s.first())
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let height = size
                .and_then(|s| s.get(1))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);

            let mapped = c.get("mapped").and_then(|v| v.as_bool()).unwrap_or(true);
            let hidden = c.get("hidden").and_then(|v| v.as_bool()).unwrap_or(false);
            let focused = active_window_address.as_deref() == Some(addr.as_str());
            let protected = is_protected_window(&class, &title);

            if mapped && !hidden && (is_auth_surface(&class) || is_auth_surface(&title)) {
                auth_guard_tripped = true;
                auth_guard_reason = Some(format!(
                    "Kimlik doğrulama / güvenlik penceresi aktif: {} ({})",
                    class, title
                ));
            }

            windows.push(WindowInfo {
                address: addr,
                class,
                title,
                pid,
                workspace_id: workspace_id_of(c.get("workspace"), 0),
                workspace_name: c
                    .get("workspace")
                    .and_then(|w| w.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                monitor: c.get("monitor").and_then(|v| v.as_i64()).unwrap_or(0),
                x,
                y,
                width,
                height,
                floating: c.get("floating").and_then(|v| v.as_bool()).unwrap_or(false),
                fullscreen: c.get("fullscreen").and_then(|v| v.as_i64()).unwrap_or(0),
                xwayland: c.get("xwayland").and_then(|v| v.as_bool()).unwrap_or(false),
                mapped,
                hidden,
                focused,
                protected_window: protected,
            });
        }
    }

    let mut layers = Vec::new();
    if let Some(mon_map) = layers_val.as_object() {
        for (mon_name, mon_obj) in mon_map {
            if let Some(levels) = mon_obj.get("levels").and_then(|l| l.as_object()) {
                for (lvl, arr_val) in levels {
                    if let Some(arr) = arr_val.as_array() {
                        for item in arr {
                            let ns = item
                                .get("namespace")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let is_auth = is_auth_surface(&ns) || lvl == "3";
                            if is_auth_surface(&ns) {
                                auth_guard_tripped = true;
                                auth_guard_reason =
                                    Some(format!("Güvenlik/kilit katmanı aktif: {}", ns));
                            }
                            layers.push(LayerSurfaceInfo {
                                monitor: mon_name.clone(),
                                level: lvl.clone(),
                                address: item
                                    .get("address")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                namespace: ns,
                                x: item.get("x").and_then(|v| v.as_i64()).unwrap_or(0),
                                y: item.get("y").and_then(|v| v.as_i64()).unwrap_or(0),
                                width: item.get("w").and_then(|v| v.as_i64()).unwrap_or(0),
                                height: item.get("h").and_then(|v| v.as_i64()).unwrap_or(0),
                                pid: item.get("pid").and_then(|v| v.as_i64()).unwrap_or(-1) as i32,
                                is_auth_or_lock: is_auth,
                            });
                        }
                    }
                }
            }
        }
    }

    Ok(DesktopState {
        timestamp_ms: ts,
        cursor_x,
        cursor_y,
        active_window_address,
        active_window_class,
        active_window_title,
        active_window_pid,
        auth_guard_tripped,
        auth_guard_reason,
        monitors,
        workspaces,
        windows,
        layers,
    })
}

/// Hyprland `.socket2.sock` üzerinden belirli bir olayın gerçekleşmesini deterministik olarak bekler.
pub fn wait_for_compositor_event(
    event_prefix: &str,
    substring_match: Option<&str>,
    timeout_ms: u64,
) -> Result<CompositorEvent> {
    let sock_path = resolve_hyprland_socket(".socket2.sock")?;
    let stream = UnixStream::connect(&sock_path)?;
    stream.set_read_timeout(Some(Duration::from_millis(250)))?;
    let mut reader = BufReader::new(stream);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);

    let mut line = String::new();
    while Instant::now() < deadline {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if let Some((kind, payload)) = trimmed.split_once(">>") {
                    let kind_matches = event_prefix.is_empty()
                        || event_prefix == "*"
                        || kind.eq_ignore_ascii_case(event_prefix);
                    let payload_matches = substring_match
                        .map(|m| {
                            payload
                                .to_ascii_lowercase()
                                .contains(&m.to_ascii_lowercase())
                        })
                        .unwrap_or(true);
                    if kind_matches && payload_matches {
                        return Ok(CompositorEvent {
                            kind: kind.to_string(),
                            payload: payload.to_string(),
                        });
                    }
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    }

    Err(anyhow!(
        "Zaman aşımı ({} ms): beklenen Hyprland olayı (`{}`) gerçekleşmedi",
        timeout_ms,
        event_prefix
    ))
}

/// Odaktaki pencere bir XWayland istemcisi mi? (`activewindow` -> `"xwayland": true`)
pub fn active_window_is_xwayland() -> bool {
    hypr_query_json("activewindow")
        .ok()
        .and_then(|v| v.get("xwayland").and_then(|x| x.as_bool()))
        .unwrap_or(false)
}

#[cfg(test)]
mod dispatch_tests {
    use super::*;

    #[test]
    fn lua_and_legacy_syntax() {
        let d = HyprDispatch::CursorMove { x: 3, y: 4 };
        assert_eq!(d.lua(), "hl.dsp.cursor.move({x=3, y=4})");
        assert_eq!(d.legacy(), "movecursor 3 4");
        let m = HyprDispatch::MoveToWorkspaceSilent { workspace: "2".into(), address: "0xab".into() };
        assert_eq!(m.lua(), "hl.dsp.window.move({workspace=2, follow=false, window=\"address:0xab\"})");
        assert_eq!(m.legacy(), "movetoworkspacesilent 2,address:0xab");
        assert_eq!(HyprDispatch::FocusWindow("0xab".into()).lua(), "hl.dsp.focus({window=\"address:0xab\"})");
        assert_eq!(HyprDispatch::FocusWorkspace("e+1".into()).lua(), "hl.dsp.focus({workspace=\"e+1\"})");
        let f = HyprDispatch::Fullscreen { maximized: false, state: Some(true), window: Some("0xab".into()) };
        assert_eq!(
            f.lua(),
            "hl.dsp.window.fullscreen({mode=\"fullscreen\", action=\"set\", window=\"address:0xab\"})"
        );
        // Hedefli istek klasik sözdizimine düşmemeli: o yol aktif pencereye uygulanır.
        assert!(!f.legacy_equivalent());
        let t = HyprDispatch::Fullscreen { maximized: false, state: None, window: None };
        assert_eq!(t.lua(), "hl.dsp.window.fullscreen({mode=\"fullscreen\"})");
        assert!(t.legacy_equivalent());
    }

    #[test]
    fn workspace_id_without_id_field() {
        use serde_json::json;
        // Hyprland 0.57.2: numaralı alan id'li, adlı alan id'siz geliyor
        assert_eq!(workspace_id_of(Some(&json!({"id": 2, "name": "2"})), 0), 2);
        assert_eq!(workspace_id_of(Some(&json!({"address": "3", "type": "normal", "name": "3"})), 0), 3);
        let a = workspace_id_of(Some(&json!({"address": "pceye-agent", "type": "normal", "name": "pceye-agent"})), 0);
        assert!(a < -999, "adlı alan negatif olmalı: {a}");
        assert_eq!(a, workspace_id_of(Some(&json!({"name": "pceye-agent"})), 0), "aynı ad aynı id");
        assert_eq!(a, workspace_id_of(Some(&json!({"name": "name:pceye-agent"})), 0));
        assert_ne!(a, workspace_id_of(Some(&json!({"name": "pceye-other"})), 0));
        assert_eq!(workspace_id_of(None, 7), 7);
        assert_eq!(workspace_id_of(Some(&json!({})), 7), 7);
    }

    #[test]
    fn set_prop_and_tag_window_syntax() {
        let p = HyprDispatch::SetProp {
            address: "0xab".into(),
            prop: "render_unfocused",
            value: "1",
        };
        assert_eq!(
            p.lua(),
            "hl.dsp.window.set_prop({window=\"address:0xab\", prop=\"render_unfocused\", value=\"1\"})"
        );
        assert_eq!(p.legacy(), "setprop address:0xab render_unfocused 1");
        assert!(p.legacy_equivalent());
        let t = HyprDispatch::TagWindow { address: "0xab".into(), tag: "+pc-eye-fresh" };
        assert_eq!(t.lua(), "hl.dsp.window.tag({tag=\"+pc-eye-fresh\", window=\"address:0xab\"})");
        assert_eq!(t.legacy(), "tagwindow +pc-eye-fresh address:0xab");
        assert!(t.legacy_equivalent());
    }

    #[test]
    fn shown_workspaces_and_special_parsing() {
        use serde_json::json;
        assert_eq!(special_workspace_id_of(None), None);
        assert_eq!(special_workspace_id_of(Some(&json!({}))), None);
        assert_eq!(special_workspace_id_of(Some(&json!({"id": 0, "name": ""}))), None);
        assert_eq!(
            special_workspace_id_of(Some(&json!({"id": -98, "name": "special:magic"}))),
            Some(-98)
        );
        let named = special_workspace_id_of(Some(&json!({"name": "special:scratch"})));
        assert!(named.is_some_and(|id| id < -999));

        let mon = |active: i64, special: Option<i64>| MonitorInfo {
            id: 0,
            name: "DP-1".into(),
            width: 1920,
            height: 1080,
            x: 0,
            y: 0,
            scale: 1.0,
            active_workspace_id: active,
            active_workspace_name: active.to_string(),
            special_workspace_id: special,
            focused: false,
        };
        assert_eq!(shown_workspaces(&[mon(1, None), mon(2, Some(-98))]), vec![1, 2, -98]);
    }

    #[test]
    fn parse_batch_valid_and_invalid() {
        let ok = parse_batch("{\"x\":1}\n\n\n[2,3]{\"a\":\"b\"}", 3).unwrap();
        assert_eq!(ok.len(), 3);
        assert_eq!(ok[0]["x"], 1);
        assert_eq!(ok[1][1], 3);
        assert_eq!(ok[2]["a"], "b");
        assert!(parse_batch("{\"x\":1}", 2).is_err());
        assert!(parse_batch("{\"x\":1}{\"y\":2}", 1).is_err());
        assert!(parse_batch("{\"x\":}", 1).is_err());
    }
}

#[cfg(test)]
mod window_ref_tests {
    use super::*;

    fn win(address: &str, title: &str, class: &str) -> WindowInfo {
        WindowInfo {
            address: address.to_string(),
            class: class.to_string(),
            title: title.to_string(),
            pid: 1,
            workspace_id: 1,
            workspace_name: "1".to_string(),
            monitor: 0,
            x: 0,
            y: 0,
            width: 100,
            height: 100,
            floating: false,
            fullscreen: 0,
            xwayland: false,
            mapped: true,
            hidden: false,
            focused: false,
            protected_window: false,
        }
    }

    fn sample() -> Vec<WindowInfo> {
        vec![
            win("0x55aa00000001", "Eval Düğmeler LKJG", "eval_app.py"),
            win("0x55aa00000002", "Mozilla Firefox", "firefox"),
            win("0x55aa00000003", "Firefox — Ayarlar", "firefox"),
            win("0x55aa00000004", "cafe", "kitty"),
        ]
    }

    #[test]
    fn resolves_address_title_and_class_in_order() {
        let w = sample();
        assert_eq!(resolve_window_ref("0x55AA00000002", &w).unwrap(), "0x55aa00000002");
        assert_eq!(resolve_window_ref("55aa00000002", &w).unwrap(), "0x55aa00000002");
        assert_eq!(resolve_window_ref("eval düğmeler lkjg", &w).unwrap(), "0x55aa00000001");
        assert_eq!(resolve_window_ref("Ayarlar", &w).unwrap(), "0x55aa00000003");
        // Tam başlık eşleşmesi, parça eşleşmelerinden önce gelir.
        assert_eq!(resolve_window_ref("Mozilla Firefox", &w).unwrap(), "0x55aa00000002");
        // Kısa onaltılık görünümlü başlık adres sanılmaz.
        assert_eq!(resolve_window_ref("cafe", &w).unwrap(), "0x55aa00000004");
    }

    #[test]
    fn ambiguous_or_missing_lists_candidates() {
        let w = sample();
        let err = resolve_window_ref("firefox", &w).unwrap_err().to_string();
        assert!(err.contains("birden çok") && err.contains("0x55aa00000003"), "{}", err);
        let err = resolve_window_ref("yok böyle", &w).unwrap_err().to_string();
        assert!(err.contains("Eval Düğmeler"), "{}", err);
        assert!(resolve_window_ref("0xdeadbeef", &w).is_err());
    }

    #[test]
    fn protected_window_ignores_paths_in_title() {
        assert!(!is_protected_window("org.kde.dolphin", "/run/user/1000/pc-eye-eval/x İçinde “rapor” Araması — Dolphin"));
        assert!(!is_protected_window("org.kde.kate", "notlar.md — ~/Belgeler/Pc-Eye/docs — Kate"));
        assert!(!is_protected_window("org.kde.kate", "src/pc-eye/main.rs — Kate"));
        // Tarayıcı başlığındaki adres dosya yolu değildir: parola yöneticisi sayfası korunur.
        assert!(is_protected_window("firefox", "1Password/Giriş — Mozilla Firefox"));
        assert!(is_protected_window("firefox", "my.1password.com/signin — Mozilla Firefox"));
        assert!(is_protected_window("firefox", "PC-Eye Gözlem Paneli — Mozilla Firefox"));
        assert!(is_protected_window("org.keepassxc.KeePassXC", "Veritabanı"));
        assert!(is_protected_window("polkit-gnome-authentication-agent-1", "Kimlik doğrulama"));
    }
}
