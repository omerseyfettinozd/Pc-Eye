//! Ajan oturumu: ajana kullanıcının oturumundan ayrı bir Hyprland örneği.
//!
//! Sanal fare/klavye olayları Wayland bağlantısının ait olduğu kompozitöre gider. Ajan kendi
//! (iç içe) Hyprland örneğinde çalışınca kullanıcının imleci, odağı ve panosu hiç değişmez; aynı
//! anda birden çok ajan da çalışabilir.
//!
//! Hyprland yalnız headless arka uçla açılamıyor; `WAYLAND_DISPLAY` varken Wayland arka ucuyla iç
//! içe açılır. İç örneğin penceresi kullanıcının oturumundaki görünmez bir headless çıkışa, odak
//! çalmadan (`exec_cmd` + `silent`) yerleştirilir ve tam ekran yapılır: iç ekran o çıkışın boyutundadır.
//!
//! `PC_EYE_SESSION=<ad>` ile çalışan her pc-eye süreci (CLI, MCP, daemon) o oturumun
//! `HYPRLAND_INSTANCE_SIGNATURE` ve `WAYLAND_DISPLAY` değerlerini kullanır; çalışma dosyaları
//! (daemon soketi, mark kayıtları, yakalamalar) oturuma özel dizindedir.

use crate::director::display::manage_display;
use crate::eyes::compositor::{hypr_dispatch_cmd, HyprDispatch};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const START_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_MODE: &str = "1600x900";
const TAG_VAR: &str = "PC_EYE_SESSION_TAG";
const START_ATTEMPTS: usize = 3;
static ACTIVATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 32 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Bu sürecin bağlı olduğu ajan oturumu (`PC_EYE_SESSION`).
pub fn active_name() -> Option<String> {
    std::env::var("PC_EYE_SESSION").ok().filter(|n| valid_name(n))
}

/// Geçersiz ad "oturum yok" sayılınca ajan kullanıcının gerçek masaüstünü sürüyordu: her komuttan
/// önce çağrılır, hata verir. Boş değer de hatadır (`PC_EYE_SESSION="$AD"`, AD tanımsız).
pub fn validate_env() -> Result<()> {
    check_env_value(std::env::var_os("PC_EYE_SESSION").as_deref())
}

fn check_env_value(value: Option<&std::ffi::OsStr>) -> Result<()> {
    match value {
        None => Ok(()),
        Some(v) if v.to_str().map_or(false, valid_name) => Ok(()),
        Some(v) => Err(anyhow!("PC_EYE_SESSION geçersiz: {:?} (harf, rakam, `-` ve `_`)", v)),
    }
}

fn runtime_base() -> PathBuf {
    PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into()))
}

fn session_dir(name: &str) -> PathBuf {
    runtime_base().join("pc-eye").join("sessions").join(name)
}

fn load(name: &str) -> Option<Value> {
    // Ad yola katılır ve `stop` o klasörü siler: `../x` buraya hiç ulaşmamalı.
    if !valid_name(name) {
        return None;
    }
    let text = std::fs::read_to_string(session_dir(name).join("session.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// Ad yola katılmadan önce denetlenir.
pub fn check_name(name: &str) -> Result<()> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(anyhow!("geçersiz oturum adı: {}", name))
    }
}

fn is_wm(info: &Value) -> bool {
    info["backend"].as_str() == Some("wm")
}

/// Oturum kompozitörü: `PC_EYE_BACKEND=wm` ile pc-eye-wm (F7), yoksa iç içe Hyprland (F4).
/// Varsayılan oturum kompozitörü (2026-11-15'ten beri pc-eye-wm). `PC_EYE_BACKEND=hyprland`
/// eski iç içe Hyprland'e döner; pc-eye-wm ikilisi kurulu değilse de Hyprland kullanılır.
pub fn default_backend() -> String {
    match std::env::var("PC_EYE_BACKEND").ok().as_deref() {
        Some("hyprland") => "hyprland".into(),
        _ if wm_available() => "wm".into(),
        _ => "hyprland".into(),
    }
}

/// pc-eye-wm ikilisi bulunabiliyor mu (pc-eye'in yanında ya da PATH'te).
pub fn wm_available() -> bool {
    let b = wm_binary();
    if b.is_absolute() {
        return b.exists();
    }
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join("pc-eye-wm").is_file()))
        .unwrap_or(false)
}

fn alive(info: &Value) -> bool {
    let pid = info["pid"].as_i64().unwrap_or(0);
    if is_wm(info) {
        return pid > 0
            && has_tag(pid, info["tag"].as_str().unwrap_or(""))
            && std::path::Path::new(info["wm_ipc"].as_str().unwrap_or("")).exists();
    }
    let sig = info["signature"].as_str().unwrap_or("");
    pid > 0
        && has_tag(pid, info["tag"].as_str().unwrap_or(""))
        && runtime_base().join("hypr").join(sig).join(".socket.sock").exists()
}

/// `PC_EYE_SESSION` ayarlıysa süreç ortamını o oturumun kompozitörüne yönlendirir.
/// `main` başında, iş parçacıkları açılmadan çağrılır. `autostart`: oturum yoksa açılır; böylece
/// `PC_EYE_SESSION=agent pc-eye mcp` diye kayıtlı bir MCP sunucusu ilk çağrıda kendi oturumunu kurar.
/// (Daemon için kapalı: ortamı zaten oturuma çevrilmiş bir süreç dış oturumu bilemez.)
pub fn activate(autostart: bool) -> Result<()> {
    let Some(name) = active_name() else { return Ok(()) };
    let info = match load(&name).filter(alive) {
        Some(info) => info,
        None if autostart => start_backend(&name, DEFAULT_MODE, &default_backend())?,
        None => return Err(anyhow!("ajan oturumu çalışmıyor: {} (`pc-eye session start {}`)", name, name)),
    };
    if is_wm(&info) {
        // Hyprland'e hiçbir istek gitmesin: her şey wm IPC'sinden (bkz. wm_backend).
        std::env::remove_var("HYPRLAND_INSTANCE_SIGNATURE");
        std::env::set_var(crate::wm_backend::IPC_VAR, info["wm_ipc"].as_str().unwrap_or(""));
        // wm GPU tamponlarını (dmabuf) okuyabiliyorsa uygulamalar GPU'da çizer; okuyamıyorsa
        // OpenGL ile çizenler (kitty, Electron) yazılım çizimine düşer ki piksel versin.
        let dmabuf = crate::wm_backend::request(json!({ "op": "state" }))
            .ok()
            .and_then(|s| s["dmabuf"].as_bool())
            .unwrap_or(false);
        if !dmabuf {
            std::env::set_var("LIBGL_ALWAYS_SOFTWARE", "1");
        }
        // GTK4'ün GPU çizicisi odaktaki metin kutusunun imlecini her karede soldurup açar: pencere
        // hiç durulmaz ("durdu" kararı ve doğrulama bozulur). Yazılım çizicisinde bu animasyon yok.
        std::env::set_var("GSK_RENDERER", "cairo");
        std::env::set_var("GDK_BACKEND", "wayland");
        std::env::set_var("QT_QPA_PLATFORM", "wayland");
        std::env::set_var("MOZ_ENABLE_WAYLAND", "1");
    } else {
        std::env::set_var("HYPRLAND_INSTANCE_SIGNATURE", info["signature"].as_str().unwrap_or(""));
    }
    ACTIVATED.store(true, std::sync::atomic::Ordering::SeqCst);
    std::env::set_var("WAYLAND_DISPLAY", info["wayland_display"].as_str().unwrap_or(""));
    // Yalnız X11 konuşan bir uygulama kullanıcının Xwayland'ine, yani onun ekranına açılırdı.
    std::env::remove_var("DISPLAY");
    // pc-eye-wm kendi Xwayland'ini açar: X11 uygulamaları oraya (ajanın ekranına) gider.
    if is_wm(&info) {
        if let Some(d) = crate::wm_backend::request(json!({ "op": "state" }))
            .ok()
            .and_then(|s| s["x_display"].as_str().map(str::to_string))
        {
            std::env::set_var("DISPLAY", d);
        }
    }
    // Erişilebilirlik yolu oturuma özel: ajan kullanıcının uygulamalarını okuyamaz, kullanıcının
    // ekran okuyucusu da ajanınkileri görmez.
    if let Some(addr) = info["a11y_bus"].as_str() {
        std::env::set_var("AT_SPI_BUS_ADDRESS", addr);
    } else {
        std::env::remove_var("AT_SPI_BUS_ADDRESS");
    }
    // Oturumda açılan uygulamaların sesi kullanıcının hoparlörüne değil oturumun boş çıkışına gider
    // (uygulama yine "sesli" çalar: tarayıcı medya durumunu MPRIS'te yayınlar).
    if let Some(sink) = info["audio_sink"].as_str() {
        std::env::set_var("PULSE_SINK", sink);
    }
    Ok(())
}

/// Uzun yaşayan süreçler (MCP) için: oturumun kompozitörü hâlâ ayakta mı. Kapandıysa ajan boş bir
/// masaüstü yerine açık bir hata görür.
pub fn ensure_alive() -> Result<()> {
    let Some(name) = active_name() else { return Ok(()) };
    if !ACTIVATED.load(std::sync::atomic::Ordering::SeqCst) {
        return activate(true);
    }
    match load(&name) {
        // Aynı adla yeniden açılmışsa bu süreç hâlâ eski örneğe bakıyordur.
        Some(info)
            if alive(&info)
                && if is_wm(&info) {
                    info["wm_ipc"].as_str() == std::env::var(crate::wm_backend::IPC_VAR).ok().as_deref()
                } else {
                    info["signature"].as_str() == std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok().as_deref()
                } =>
        {
            Ok(())
        }
        _ => Err(anyhow!("ajan oturumu `{}` kapandı; yeniden açmak için `pc-eye session start {}`", name, name)),
    }
}

/// Belirli bir Hyprland örneğine istek (süreç ortamından bağımsız).
fn instance_request(signature: &str, command: &str) -> Result<String> {
    let path = runtime_base().join("hypr").join(signature).join(".socket.sock");
    let mut s = UnixStream::connect(&path).with_context(|| format!("{} bağlanılamadı", path.display()))?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    s.write_all(command.as_bytes())?;
    s.shutdown(std::net::Shutdown::Write)?;
    let mut out = String::new();
    s.read_to_string(&mut out)?;
    Ok(out)
}

fn instance_dirs() -> HashSet<String> {
    std::fs::read_dir(runtime_base().join("hypr"))
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default()
}

/// Sürecin ortamında oturum etiketi var mı (`/proc/<pid>/environ`).
fn has_tag(pid: i64, tag: &str) -> bool {
    let want = format!("{}={}", TAG_VAR, tag);
    std::fs::read(format!("/proc/{}/environ", pid))
        .map(|env| env.split(|b| *b == 0).any(|kv| kv == want.as_bytes()))
        .unwrap_or(false)
}

fn is_session_daemon(pid: i32, name: &str) -> bool {
    if pid <= 1 {
        return false;
    }
    let read = |f: &str| std::fs::read(format!("/proc/{}/{}", pid, f)).unwrap_or_default();
    looks_like_daemon(&read("cmdline"), &read("environ"), name)
}

fn looks_like_daemon(cmdline: &[u8], environ: &[u8], name: &str) -> bool {
    let want = format!("PC_EYE_SESSION={}", name);
    let mut args = cmdline.split(|b| *b == 0);
    let program = String::from_utf8_lossy(args.next().unwrap_or_default()).into_owned();
    program.rsplit('/').next() == Some("pc-eye")
        && args.next() == Some(b"daemon".as_slice())
        && environ.split(|b| *b == 0).any(|kv| kv == want.as_bytes())
}

/// Bu oturumun örneğinin kimliği, PID'i ve Wayland soketi (`hyprland.lock`: "pid\nwayland-N").
/// "Önceden olmayan ilk örnek" yetmez: aynı anda açılan iki oturum aynı örneği sahiplenip birinin
/// kapanışı ötekinin kompozitörünü kapatıyordu (paralel ölçüm 125142). Örnek etiketinden tanınır.
fn wait_new_instance(before: &HashSet<String>, tag: &str) -> Result<(String, i64, String)> {
    let start = Instant::now();
    while start.elapsed() < START_TIMEOUT {
        for sig in instance_dirs().difference(before) {
            let dir = runtime_base().join("hypr").join(sig);
            let lock = std::fs::read_to_string(dir.join("hyprland.lock")).unwrap_or_default();
            let mut lines = lock.lines();
            if let (Some(pid), Some(wl)) = (lines.next().and_then(|p| p.trim().parse::<i64>().ok()), lines.next()) {
                if !has_tag(pid, tag) {
                    continue;
                }
                if dir.join(".socket.sock").exists() && instance_request(sig, "j/monitors").is_ok() {
                    return Ok((sig.clone(), pid, wl.trim().to_string()));
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    // Zaman aşımında yarım kalan örnek canlı kalır: etiketinden PID'i bulunup sonlandırılır, yoksa
    // `session list`te görünmeyen ve hiçbir oturuma bağlı olmayan bir Hyprland öksüz kalır.
    for sig in instance_dirs().difference(before) {
        let dir = runtime_base().join("hypr").join(sig);
        let pid = std::fs::read_to_string(dir.join("hyprland.lock"))
            .ok()
            .and_then(|lock| lock.lines().next().and_then(|p| p.trim().parse::<i64>().ok()));
        if let Some(pid) = pid {
            if has_tag(pid, tag) {
                terminate(pid as i32);
            }
        }
    }
    Err(anyhow!("iç Hyprland {} sn içinde açılmadı", START_TIMEOUT.as_secs()))
}

/// `pactl list short modules` çıktısından verilen `sink_name` ile yüklü null-sink modül kimlikleri.
fn null_sink_module_ids(listing: &str, sink_name: &str) -> Vec<String> {
    let needle = format!("sink_name={}", sink_name);
    listing
        .lines()
        .filter(|l| l.split_whitespace().any(|t| t == needle))
        .filter_map(|l| l.split_whitespace().next())
        .filter(|id| id.chars().all(|c| c.is_ascii_digit()))
        .map(|id| id.to_string())
        .collect()
}

fn config_lua(mode: &str) -> String {
    // Yalnız ajan için: animasyon, bulanıklık, kenar ve boşluk yok (her kare doğrulama için daha
    // az değişen piksel, eylemden sonra daha hızlı durulma). Haber/bağış pencereleri ilk açılışta
    // uygulamanın üstüne çıkıp tıklamaları yutuyordu; "start-hyprland olmadan başlatıldı" uyarısı da
    // her oturumda ekranın sağ üstünü kaplıyordu. İmleç görünmez: iç oturumda yazılımla kareye
    // çiziliyor ve tıklama doğrulamasında imlecin yer değiştirmesi (~1000 piksel) "değişti" sayılıyordu.
    format!(
        r#"hl.monitor({{ output = "", mode = "{mode}@60", position = "0x0", scale = 1 }})
hl.config({{
    general = {{ gaps_in = 0, gaps_out = 0, border_size = 0 }},
    decoration = {{ rounding = 0, blur = {{ enabled = false }}, shadow = {{ enabled = false }} }},
    animations = {{ enabled = false }},
    misc = {{ disable_hyprland_logo = true, disable_splash_rendering = true, force_default_wallpaper = 0, disable_watchdog_warning = true }},
    ecosystem = {{ no_update_news = true, no_donation_nag = true }},
    input = {{ kb_layout = "tr" }},
    cursor = {{ invisible = true }},
}})
"#
    )
}

fn output_name(name: &str) -> String {
    format!("PCEYE-{}", name.to_ascii_uppercase())
}

/// Oturumu açar (çalışıyorsa olduğu gibi döner).
pub fn start(name: &str, mode: &str, backend: &str) -> Result<Value> {
    if active_name().is_some() {
        return Err(anyhow!("ajan oturumunun içinden yeni oturum açılamaz (PC_EYE_SESSION ayarlı)"));
    }
    start_backend(name, mode, backend)
}

/// "1600x900" biçimi. `mode` Hyprland'in Lua ayarına gömülür: serbest metin orada komut çalıştırırdı.
fn valid_mode(mode: &str) -> bool {
    let side = |s: &str| {
        s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u32>().map_or(false, |n| (64..=8192).contains(&n))
    };
    mode.split_once('x').map_or(false, |(w, h)| side(w) && side(h))
}

fn start_backend(name: &str, mode: &str, backend: &str) -> Result<Value> {
    if !valid_mode(mode) {
        return Err(anyhow!("ekran boyutu GENİŞLİKxYÜKSEKLİK olmalı, ör. {}: {}", DEFAULT_MODE, mode));
    }
    match backend {
        "wm" => start_wm(name, mode),
        "hyprland" => start_unchecked(name, mode),
        other => Err(anyhow!("bilinmeyen oturum arka ucu: {} (hyprland | wm)", other)),
    }
}

/// pc-eye-wm ikilisi: pc-eye'in yanında, yoksa PATH'te.
fn wm_binary() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("pc-eye-wm")))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("pc-eye-wm"))
}

/// pc-eye-wm oturumu (F7): kullanıcının Hyprland'ine hiç dokunmaz (headless çıkış, iç örnek yok).
fn start_wm(name: &str, mode: &str) -> Result<Value> {
    if !valid_name(name) {
        return Err(anyhow!("oturum adı yalnız harf, rakam, `-`, `_` (en çok 32): {}", name));
    }
    let dir = session_dir(name);
    std::fs::create_dir_all(&dir)?;
    let lock = std::fs::OpenOptions::new().create(true).write(true).open(dir.join("start.lock"))?;
    unsafe { libc::flock(std::os::unix::io::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) };
    if let Some(info) = load(name).filter(alive) {
        let mut out = info;
        out["reused"] = json!(true);
        return Ok(out);
    }
    let tag = format!(
        "{}-{}-{}",
        name,
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    );
    let socket = format!("pceye-wm-{}", name);
    let ipc = dir.join("wm.sock");
    let log = std::fs::File::create(dir.join("wm.log"))?;
    let mut cmd = std::process::Command::new(wm_binary());
    cmd.args(["--socket", &socket, "--ipc"])
        .arg(&ipc)
        .args(["--size", mode])
        .env(TAG_VAR, &tag)
        .env("RUST_LOG", "warn")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(log);
    // CLI süreci bitince oturum yaşamaya devam etsin (kendi süreç grubunda).
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().context("pc-eye-wm başlatılamadı (wm/ krateini derleyip ~/.local/bin'e kurun)")?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("pc-eye-wm stdout yok"))?;
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(stdout), &mut line);
        let _ = tx.send(line);
    });
    let ready = rx.recv_timeout(START_TIMEOUT).unwrap_or_default();
    if !ready.contains("\"ready\":true") {
        let _ = child.kill();
        return Err(anyhow!("pc-eye-wm hazır olmadı: {}", ready.trim()));
    }
    // Xwayland eşzamansız hazır olur: oturumun ilk komutu X11 uygulaması açabilsin diye kısa süre beklenir.
    let x_display = {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut d = None;
        while d.is_none() && Instant::now() < deadline {
            let mut s = UnixStream::connect(&ipc).ok();
            if let Some(s) = s.as_mut() {
                let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
                let _ = s.write_all(b"{\"op\":\"state\"}\n");
                let mut line = String::new();
                let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(&*s), &mut line);
                d = serde_json::from_str::<Value>(&line).ok().and_then(|v| v["x_display"].as_str().map(str::to_string));
            }
            if d.is_none() {
                thread::sleep(Duration::from_millis(50));
            }
        }
        d
    };
    let (audio_sink, audio_module) = setup_audio(name);
    let a11y = start_a11y_bus(&dir, &tag);
    let size: Vec<i64> = mode.split('x').filter_map(|n| n.parse().ok()).collect();
    let info = json!({
        "name": name,
        "backend": "wm",
        "a11y_bus": a11y.as_ref().map(|(addr, _)| addr.clone()),
        "a11y_pid": a11y.as_ref().map(|(_, pid)| *pid),
        "audio_sink": audio_module.map(|_| audio_sink.clone()),
        "audio_module": audio_module,
        "wayland_display": socket,
        "wm_ipc": ipc.to_string_lossy(),
        "x_display": x_display,
        "pid": child.id(),
        "tag": tag,
        "output": "",
        "size": size,
        "created": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "use": format!("PC_EYE_SESSION={} pc-eye <komut>  |  MCP: env PC_EYE_SESSION={}", name, name),
    });
    std::fs::write(dir.join("session.json"), serde_json::to_string_pretty(&info)?)?;
    Ok(info)
}

/// Oturuma özel erişilebilirlik veri yolu. `dbus-daemon` ya da ayar dosyası yoksa `None`: oturum
/// kullanıcının yolunu paylaşır (`session.json` `a11y_bus: null`, `doctor` bunu söyler).
fn start_a11y_bus(dir: &std::path::Path, tag: &str) -> Option<(String, u32)> {
    let conf = ["/usr/share/defaults/at-spi2/accessibility.conf", "/etc/at-spi2/accessibility.conf"]
        .iter()
        .find(|p| std::path::Path::new(p).is_file())?;
    let sock = dir.join("a11y.sock");
    let _ = std::fs::remove_file(&sock);
    let addr = format!("unix:path={}", sock.display());
    let mut cmd = std::process::Command::new("dbus-daemon");
    cmd.arg(format!("--config-file={}", conf))
        .arg(format!("--address={}", addr))
        .arg("--nofork")
        // Kayıt servisini bu süreç başlatır; adres ortamında olmazsa kullanıcının yoluna bağlanır.
        .env("AT_SPI_BUS_ADDRESS", &addr)
        .env(TAG_VAR, tag)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if UnixStream::connect(&sock).is_ok() {
            return Some((addr, child.id()));
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

/// Veri yolunu ve onun başlattığı kayıt servisini kapatır (servis yol kapanınca kendiliğinden ölmüyor).
fn stop_a11y_bus(info: &Value) {
    let (Some(addr), Some(tag)) = (info["a11y_bus"].as_str(), info["tag"].as_str()) else { return };
    let want = format!("AT_SPI_BUS_ADDRESS={}", addr);
    let Ok(rd) = std::fs::read_dir("/proc") else { return };
    for pid in rd.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i32>().ok()) {
        let comm = std::fs::read_to_string(format!("/proc/{}/comm", pid)).unwrap_or_default();
        if !matches!(comm.trim(), "dbus-daemon" | "at-spi2-registr") || !has_tag(pid as i64, tag) {
            continue;
        }
        let env = std::fs::read(format!("/proc/{}/environ", pid)).unwrap_or_default();
        if env.split(|b| *b == 0).any(|kv| kv == want.as_bytes()) {
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
    }
}

/// Oturumun ses çıkışı: uygulamalar kullanıcının hoparlörüne değil boş bir sink'e çalar.
fn setup_audio(name: &str) -> (String, Option<u32>) {
    // `-` korunur: `a-b` ile `a_b` aynı çıkışı paylaşıp birbirinin sesini kapatıyordu.
    let audio_sink = format!("pceye_{}", name);
    // Ölmüş eski oturumun null-sink modülü ses sunucusunda kalmış olabilir; yeni modülü yüklemeden
    // önce kayıtlı modül ve aynı sink_name'i taşıyan artıklar boşaltılır, yoksa kalıcı olarak birikir.
    if let Some(old) = load(name).and_then(|i| i["audio_module"].as_u64()) {
        let old_id = old.to_string();
        let _ = std::process::Command::new("pactl").args(["unload-module", old_id.as_str()]).output();
    }
    if let Ok(out) = std::process::Command::new("pactl").args(["list", "short", "modules"]).output() {
        let listing = String::from_utf8_lossy(&out.stdout);
        for id in null_sink_module_ids(&listing, &audio_sink) {
            let _ = std::process::Command::new("pactl").args(["unload-module", id.as_str()]).output();
        }
    }
    let audio_module = std::process::Command::new("pactl")
        .args([
            "load-module",
            "module-null-sink",
            &format!("sink_name={}", audio_sink),
            &format!("sink_properties=device.description=PC-Eye-{}", name),
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u32>().ok());
    (audio_sink, audio_module)
}

fn start_unchecked(name: &str, mode: &str) -> Result<Value> {
    if !valid_name(name) {
        return Err(anyhow!("oturum adı yalnız harf, rakam, `-`, `_` (en çok 32): {}", name));
    }
    if std::env::var("WAYLAND_DISPLAY").map_or(true, |d| d.is_empty()) {
        // Wayland soketi yoksa Hyprland DRM arka ucunu dener: kullanıcının ekranını ele geçirir.
        return Err(anyhow!("WAYLAND_DISPLAY yok: ajan oturumu yalnız bir Wayland oturumunun içinden açılır"));
    }
    // Aynı anda açılmaya çalışan iki süreç (ör. iki CLI çağrısı) iki iç Hyprland başlatmasın.
    std::fs::create_dir_all(session_dir(name))?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .open(session_dir(name).join("start.lock"))?;
    unsafe { libc::flock(std::os::unix::io::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) };
    if let Some(info) = load(name).filter(alive) {
        let mut out = info;
        out["reused"] = json!(true);
        return Ok(out);
    }

    let output = output_name(name);
    let _ = manage_display("remove", Some(&output), None, None, None);
    let created = manage_display("create", Some(&output), Some(mode), None, None)?;
    let details: Value = serde_json::from_str(&created.details).unwrap_or_default();
    // Adlı çalışma alanı (bkz. display create): numara verilirse kullanıcının Super+N kısayolu onu
    // kendi ekranına çekebiliyordu.
    let workspace = match details["workspace_name"].as_str() {
        Some(n) if details["workspace_id"].as_i64().map_or(false, |id| id < 0) => format!("name:{}", n),
        _ => {
            let _ = manage_display("remove", Some(&output), None, None, None);
            return Err(anyhow!(
                "headless çıkış adlı çalışma alanı almadı ({}); kullanıcının numaralı çalışma alanları kullanılmaz",
                created.details
            ));
        }
    };

    let dir = session_dir(name);
    std::fs::create_dir_all(&dir)?;
    let cfg = dir.join("hyprland.lua");
    std::fs::write(&cfg, config_lua(mode))?;

    // NVIDIA'da iç örneğin ilk GBM tamponu ara sıra ayrılamıyor ("bo null"): dış pencere hiç
    // oluşmuyor, iç ekran 0x0 FALLBACK kalıyor (6 açılışta 2). İç ekran istenen boyuta gelmezse
    // örnek kapatılıp yeniden denenir.
    let want: Vec<i64> = mode.split('x').filter_map(|n| n.parse().ok()).collect();
    let mut last_err = anyhow!("iç Hyprland açılmadı");
    let mut launched_instance = None;
    let tag = format!(
        "{}-{}-{}",
        name,
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    );
    // Hyprland'den önce açılır: iç örneğin kendi başlattığı uygulamalar da bu yola bağlansın.
    let a11y = start_a11y_bus(&dir, &tag);
    let a11y_addr = a11y.as_ref().map(|(addr, _)| addr.as_str());
    for _attempt in 0..START_ATTEMPTS {
        match launch_instance(&cfg, &workspace, &want, &tag, a11y_addr) {
            Ok(v) => {
                launched_instance = Some(v);
                break;
            }
            Err(e) => last_err = e,
        }
    }
    let Some((signature, pid, wayland_display, size)) = launched_instance else {
        stop_a11y_bus(&json!({ "a11y_bus": a11y_addr, "tag": tag }));
        let _ = manage_display("remove", Some(&output), None, None, None);
        return Err(last_err);
    };

    let (audio_sink, audio_module) = setup_audio(name);

    let info = json!({
        "name": name,
        "backend": "hyprland",
        "a11y_bus": a11y.as_ref().map(|(addr, _)| addr.clone()),
        "a11y_pid": a11y.as_ref().map(|(_, pid)| *pid),
        "audio_sink": audio_module.map(|_| audio_sink.clone()),
        "audio_module": audio_module,
        "signature": signature,
        "wayland_display": wayland_display,
        "pid": pid,
        "tag": tag,
        "output": output,
        "outer_workspace": workspace,
        "outer_signature": std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default(),
        "size": size,
        "created": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "use": format!("PC_EYE_SESSION={} pc-eye <komut>  |  MCP: env PC_EYE_SESSION={}", name, name),
    });
    std::fs::write(dir.join("session.json"), serde_json::to_string_pretty(&info)?)?;
    Ok(info)
}

/// İç örneği başlatır ve ekranı istenen boyuta gelene kadar bekler; gelmezse örneği kapatır.
fn launch_instance(
    cfg: &std::path::Path,
    workspace: &str,
    want: &[i64],
    tag: &str,
    a11y_addr: Option<&str>,
) -> Result<(String, i64, String, Value)> {
    let before = instance_dirs();
    let a11y = a11y_addr.map(|a| format!("AT_SPI_BUS_ADDRESS='{}' ", a)).unwrap_or_default();
    hypr_dispatch_cmd(&HyprDispatch::ExecSilent {
        command: format!("{}={} {}HYPRLAND_NO_SD_NOTIFY=1 Hyprland -c '{}'", TAG_VAR, tag, a11y, cfg.display()),
        workspace: workspace.to_string(),
    })?;
    let (signature, pid, wayland_display) = wait_new_instance(&before, tag)?;

    let start = Instant::now();
    let mut size = Value::Null;
    let mut fullscreened = false;
    while start.elapsed() < Duration::from_secs(3) {
        // İç ekranın boyutu dış penceresininkidir: tam ekranla çıkışın tamamını kaplasın.
        if !fullscreened {
            if let Ok(desk) = crate::eyes::compositor::capture_desktop_state() {
                if let Some(w) = desk.windows.iter().find(|w| w.pid as i64 == pid) {
                    let _ = hypr_dispatch_cmd(&HyprDispatch::Fullscreen {
                        maximized: false,
                        state: Some(true),
                        window: Some(w.address.clone()),
                    });
                    fullscreened = true;
                }
            }
        }
        if let Some(m) = instance_request(&signature, "j/monitors")
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.as_array().and_then(|a| a.first().cloned()))
        {
            size = json!([m["width"], m["height"]]);
            if want.len() == 2 && m["width"] == want[0] && m["height"] == want[1] {
                return Ok((signature, pid, wayland_display, size));
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    terminate(pid as i32);
    Err(anyhow!("iç Hyprland ekranı {:?} boyutuna gelmedi (son: {})", want, size))
}

fn terminate(pid: i32) {
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) && unsafe { libc::kill(pid, 0) } == 0 {
        thread::sleep(Duration::from_millis(50));
    }
    if unsafe { libc::kill(pid, 0) } == 0 {
        unsafe { libc::kill(pid, libc::SIGKILL) };
        thread::sleep(Duration::from_millis(200));
    }
}

/// Oturumu kapatır: önce iç Hyprland (pencere çıkış silinmeden gitsin, yoksa kullanıcının
/// çalışma alanına taşınır), sonra headless çıkış.
pub fn stop(name: &str) -> Result<Value> {
    if active_name().is_some() {
        return Err(anyhow!("oturum kendi içinden kapatılamaz (PC_EYE_SESSION ayarlı)"));
    }
    let info = load(name).ok_or_else(|| anyhow!("ajan oturumu yok: {}", name))?;
    let pid = info["pid"].as_i64().unwrap_or(0) as i32;
    let mut killed = false;
    // PID yeniden kullanılmış olabilir: yalnız bu oturumun etiketini taşıyan süreç öldürülür.
    if pid > 0 && has_tag(pid as i64, info["tag"].as_str().unwrap_or("")) {
        terminate(pid);
        killed = true;
    }
    // Oturumun daemon'u kendi Hyprland'ı gidince işe yaramaz.
    if let Some(dpid) = std::fs::read_to_string(session_dir(name).join("daemon.pid"))
        .ok()
        .and_then(|p| p.trim().parse::<i32>().ok())
    {
        // PID başka bir sürece geçmiş olabilir: yalnız bu oturumun kendi daemon'u öldürülür.
        if is_session_daemon(dpid, name) {
            unsafe { libc::kill(dpid, libc::SIGTERM) };
        }
    }
    stop_a11y_bus(&info);
    if let Some(module) = info["audio_module"].as_u64() {
        let _ = std::process::Command::new("pactl").args(["unload-module", &module.to_string()]).output();
    }
    let output = info["output"].as_str().unwrap_or("");
    let removed = !output.is_empty() && manage_display("remove", Some(output), None, None, None).is_ok();
    let _ = std::fs::remove_dir_all(session_dir(name));
    Ok(json!({ "ok": true, "name": name, "compositor_stopped": killed, "output_removed": removed }))
}

pub fn list() -> Vec<Value> {
    let root = runtime_base().join("pc-eye").join("sessions");
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.filter_map(|e| e.ok()) {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(mut info) = load(&name) {
                info["alive"] = json!(alive(&info));
                out.push(info);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_restricted() {
        assert!(valid_name("agent-1"));
        assert!(!valid_name("../x"));
        assert!(!valid_name(""));
        assert!(!valid_name("a b"));
    }

    #[test]
    fn invalid_session_env_is_an_error_not_the_users_desktop() {
        use std::ffi::OsStr;
        assert!(check_env_value(None).is_ok());
        assert!(check_env_value(Some(OsStr::new(""))).is_err());
        assert!(check_env_value(Some(OsStr::new("agent"))).is_ok());
        assert!(check_env_value(Some(OsStr::new("a b"))).is_err());
        assert!(check_env_value(Some(OsStr::new("../x"))).is_err());
        assert!(load("../x").is_none());
    }

    #[test]
    fn mode_is_only_a_size() {
        assert!(valid_mode(DEFAULT_MODE));
        for bad in ["", "1600", "0x0", "1600x900@60", "99999x10", "1600x900\" }) os.execute(\"id\") --", "+100x100"] {
            assert!(!valid_mode(bad), "{}", bad);
        }
    }

    #[test]
    fn only_own_daemon_is_recognized() {
        let env = b"A=1\0PC_EYE_SESSION=agent\0".as_slice();
        assert!(looks_like_daemon(b"/x/pc-eye\0daemon\0", env, "agent"));
        assert!(!looks_like_daemon(b"/x/pc-eye\0daemon\0", env, "agent2"));
        assert!(!looks_like_daemon(b"/usr/bin/vim\0daemon\0", env, "agent"));
        assert!(!looks_like_daemon(b"/x/pc-eye\0mcp\0", env, "agent"));
    }

    #[test]
    fn null_sink_module_ids_match_exactly() {
        let listing = "1\tmodule-null-sink\tsink_name=pceye_agent sink_properties=device.description=PC-Eye-agent\n2\tmodule-null-sink\tsink_name=pceye_agent2\n3\tmodule-echo-cancel\tsource_name=pc_eye\n";
        assert_eq!(null_sink_module_ids(listing, "pceye_agent"), vec!["1".to_string()]);
        assert!(null_sink_module_ids(listing, "pceye_yok").is_empty());
    }

    #[test]
    fn exec_silent_lua_quotes_command() {
        let d = HyprDispatch::ExecSilent { command: "Hyprland -c '/a b.lua'".into(), workspace: "7".into() };
        assert_eq!(d.lua(), "hl.dsp.exec_cmd(\"Hyprland -c '/a b.lua'\", { workspace = \"7 silent\" })");
        assert_eq!(d.legacy(), "exec [workspace 7 silent] Hyprland -c '/a b.lua'");
    }
}
