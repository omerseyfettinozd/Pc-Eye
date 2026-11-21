//! Paylaşılan sinir ağı OCR sunucusu: `$XDG_RUNTIME_DIR/pc-eye/ocr.sock`.
//!
//! Her MCP istemcisi (her Claude Code oturumunda iki, opencode'da bir) kendi `pc-eye mcp` sürecini açar.
//! Motor her süreçte ayrı yüklendiğinde her biri ~514 MB CUDA belleği tutuyordu ve ekran kartı dolunca
//! yeni pencereler arabellek alamadı. Motor artık yalnız bu sunucuda yaşar: istemci sayısından bağımsız
//! tek CUDA bağlamı. Sunucu ilk tanıma isteğinde açılır, `PCEYE_OCR_IDLE_SECS` (varsayılan 300) boyunca
//! istek gelmezse kendini kapatır ve VRAM tamamen boşalır. Ajan oturumları da aynı sunucuyu paylaşır:
//! OCR yalnız piksel alır, oturuma bağlı değildir.
//!
//! Protokol (bağlantı başına bir istek): `{"v":1,"w":W,"h":H,"stamp":N}\n` + W*H*3 bayt RGB →
//! `{"ok":true,"words":[...]}\n`.

use crate::eyes::ocr::OcrWord;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

const PROTO: u64 = 1;
const MAX_SIDE: u32 = 16384;
const MAX_PIXELS: u64 = 64 * 1024 * 1024;
/// İstekler sunucuda sırayla işlenir; birkaç istemcinin kuyruğu için pay.
const IO_TIMEOUT: Duration = Duration::from_secs(60);
/// GPU'da CUDA bağlamı + cuDNN ısınması ~4 sn; soğuk diskte daha uzun sürebilir.
const SPAWN_WAIT: Duration = Duration::from_secs(25);
/// Sunucu açılamadıysa bu süre boyunca yeniden denenmez (her çağrı beklemesin), süreç içi CPU kullanılır.
const SPAWN_BACKOFF: Duration = Duration::from_secs(60);

/// Oturumdan bağımsız dizin: kullanıcının ve ajan oturumlarının süreçleri tek sunucuyu paylaşır.
fn shared_dir() -> PathBuf {
    let base = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    let dir = PathBuf::from(base).join("pc-eye");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn socket_path() -> PathBuf {
    shared_dir().join("ocr.sock")
}

/// Bu binary'nin kurulum damgası (süreç başında alınır). Daha yeni bir istemci görünce eski sunucu
/// isteği yanıtlayıp kapanır; sonraki istek yeni binary'den sunucu açar.
fn exe_stamp() -> u64 {
    static S: OnceLock<u64> = OnceLock::new();
    *S.get_or_init(|| {
        std::env::current_exe()
            .and_then(|p| p.metadata())
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    })
}

fn idle_limit() -> Duration {
    let secs = std::env::var("PCEYE_OCR_IDLE_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(300)
        .max(5);
    Duration::from_secs(secs)
}

fn word_to_json(w: &OcrWord) -> Value {
    json!([w.block_num, w.par_num, w.line_num, w.word_num, w.left, w.top, w.width, w.height, w.conf, w.text])
}

fn word_from_json(v: &Value) -> Option<OcrWord> {
    let a = v.as_array()?;
    if a.len() != 10 {
        return None;
    }
    let i = |k: usize| a[k].as_i64();
    Some(OcrWord {
        block_num: i(0)? as i32,
        par_num: i(1)? as i32,
        line_num: i(2)? as i32,
        word_num: i(3)? as i32,
        left: i(4)?,
        top: i(5)?,
        width: i(6)?,
        height: i(7)?,
        conf: a[8].as_f64()?,
        text: a[9].as_str()?.to_string(),
    })
}

/// `pc-eye ocr-server`: tek örnek, motoru yükler, soketi dinler, boşta kalınca çıkar.
pub fn run_server() -> Result<()> {
    let dir = shared_dir();
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join("ocr.lock"))?;
    let fd = std::os::unix::io::AsRawFd::as_raw_fd(&lock);
    // Kapanmakta olan önceki sunucu kilidi kısa süre daha tutabilir.
    let mut locked = false;
    for _ in 0..60 {
        if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            locked = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !locked {
        return Ok(());
    }
    std::mem::forget(lock);

    crate::eyes::ocr_neural::mark_server();
    if !crate::eyes::ocr_neural::warm_up() {
        return Err(anyhow!("sinir ağı OCR motoru açılamadı"));
    }

    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let _ = std::fs::write(dir.join("ocr.pid"), std::process::id().to_string());

    let last_use = Arc::new(Mutex::new(Instant::now()));
    let active = Arc::new(AtomicUsize::new(0));
    let quit = Arc::new(AtomicBool::new(false));
    {
        let (last_use, active, quit, path) = (last_use.clone(), active.clone(), quit.clone(), path.clone());
        let idle = idle_limit();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            let idle_for = last_use.lock().map(|t| t.elapsed()).unwrap_or_default();
            if active.load(Ordering::SeqCst) == 0 && (idle_for >= idle || quit.load(Ordering::SeqCst)) {
                // Önce soket kaldırılır: yeni istemciler yeni sunucu açar. Kuyrukta kalmış bağlantılar
                // bitene kadar beklenir, sonra süreç (ve CUDA bağlamı) kapanır.
                let _ = std::fs::remove_file(&path);
                std::thread::sleep(Duration::from_millis(300));
                while active.load(Ordering::SeqCst) > 0 {
                    std::thread::sleep(Duration::from_millis(50));
                }
                std::process::exit(0);
            }
        });
    }

    for stream in listener.incoming().flatten() {
        active.fetch_add(1, Ordering::SeqCst);
        let (last_use, active, quit) = (last_use.clone(), active.clone(), quit.clone());
        std::thread::spawn(move || {
            if let Ok(newer_client) = handle(stream) {
                if newer_client {
                    quit.store(true, Ordering::SeqCst);
                }
            }
            if let Ok(mut t) = last_use.lock() {
                *t = Instant::now();
            }
            active.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(())
}

/// Bir isteği yanıtlar; istemci daha yeni bir binary'den geliyorsa `true`.
fn handle(stream: UnixStream) -> Result<bool> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut header = String::new();
    (&mut reader).take(4096).read_line(&mut header)?;
    let req: Value = serde_json::from_str(&header)?;
    let newer_client = req["stamp"].as_u64().unwrap_or(0) > exe_stamp();
    let reply = (|| -> Result<Value> {
        if req["v"].as_u64() != Some(PROTO) {
            return Err(anyhow!("protokol uyuşmuyor"));
        }
        let w = req["w"].as_u64().unwrap_or(0) as u32;
        let h = req["h"].as_u64().unwrap_or(0) as u32;
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || (w as u64) * (h as u64) > MAX_PIXELS {
            return Err(anyhow!("geçersiz görüntü boyutu {w}x{h}"));
        }
        let mut buf = vec![0u8; w as usize * h as usize * 3];
        reader.read_exact(&mut buf)?;
        let img = image::RgbImage::from_raw(w, h, buf).ok_or_else(|| anyhow!("görüntü kurulamadı"))?;
        let words = crate::eyes::ocr_neural::recognize_local(&img)?;
        Ok(json!({ "ok": true, "words": words.iter().map(word_to_json).collect::<Vec<_>>() }))
    })()
    .unwrap_or_else(|e| json!({ "ok": false, "error": e.to_string() }));
    writeln!(writer, "{}", reply)?;
    Ok(newer_client)
}

fn try_once(img: &image::RgbImage) -> Result<Vec<OcrWord>> {
    let mut stream = UnixStream::connect(socket_path())?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let (w, h) = img.dimensions();
    let header = json!({ "v": PROTO, "w": w, "h": h, "stamp": exe_stamp() });
    writeln!(stream, "{}", header)?;
    stream.write_all(img.as_raw())?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let reply: Value = serde_json::from_str(&line)?;
    if reply["ok"].as_bool() != Some(true) {
        return Err(anyhow!("ocr-server: {}", reply["error"].as_str().unwrap_or("bilinmeyen hata")));
    }
    reply["words"]
        .as_array()
        .ok_or_else(|| anyhow!("ocr-server yanıtı bozuk"))?
        .iter()
        .map(|v| word_from_json(v).ok_or_else(|| anyhow!("ocr-server kelimesi bozuk")))
        .collect()
}

fn backoff() -> &'static Mutex<Option<Instant>> {
    static B: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
    B.get_or_init(|| Mutex::new(None))
}

/// Sunucuyu ayrı süreç grubunda başlatır (istemci kapanınca ölmesin) ve soket açılana kadar bekler.
fn spawn_and_wait() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe_str = exe.to_string_lossy();
    // Test binary'sinden arka plan sunucusu başlatılmaz.
    if exe_str.contains("/deps/") {
        return false;
    }
    use std::os::unix::process::CommandExt;
    let child = std::process::Command::new(&exe)
        .arg("ocr-server")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn();
    let Ok(mut child) = child else { return false };
    // Sunucu bu istemciden önce kapanırsa zombi kalmasın.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    let deadline = Instant::now() + SPAWN_WAIT;
    while Instant::now() < deadline {
        if UnixStream::connect(socket_path()).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// Sunucu yoksa arka planda açar (en çok 30 sn'de bir denetler).
pub fn prewarm() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let Ok(mut last) = LAST.lock() else { return };
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(30)) {
            return;
        }
        *last = Some(Instant::now());
    }
    std::thread::spawn(|| {
        if UnixStream::connect(socket_path()).is_ok() {
            return;
        }
        static SPAWN_GUARD: Mutex<()> = Mutex::new(());
        let Ok(_g) = SPAWN_GUARD.try_lock() else { return };
        if !spawn_and_wait() {
            if let Ok(mut b) = backoff().lock() {
                *b = Some(Instant::now());
            }
        }
    });
}

/// Paylaşılan sunucuda tanır; yoksa açar. Hata: çağıran süreç içi motora düşer.
pub fn recognize_remote(img: &image::RgbImage) -> Result<Vec<OcrWord>> {
    if let Ok(b) = backoff().lock() {
        if b.is_some_and(|t| t.elapsed() < SPAWN_BACKOFF) {
            return Err(anyhow!("ocr-server kısa süre önce açılamadı"));
        }
    }
    if let Ok(words) = try_once(img) {
        return Ok(words);
    }
    // Aynı süreçte eşzamanlı çağrılar tek başlatma yapsın.
    static SPAWN: Mutex<()> = Mutex::new(());
    let _g = SPAWN.lock();
    if let Ok(words) = try_once(img) {
        return Ok(words);
    }
    if !spawn_and_wait() {
        if let Ok(mut b) = backoff().lock() {
            *b = Some(Instant::now());
        }
        return Err(anyhow!("ocr-server açılamadı"));
    }
    try_once(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_json_roundtrip() {
        let w = OcrWord {
            block_num: 1,
            par_num: 2,
            line_num: 3,
            word_num: 4,
            left: 10,
            top: 20,
            width: 30,
            height: 40,
            conf: 87.5,
            text: "Kaydet ğüş".into(),
        };
        let back = word_from_json(&word_to_json(&w)).unwrap();
        assert_eq!((back.left, back.top, back.width, back.height), (10, 20, 30, 40));
        assert_eq!((back.block_num, back.par_num, back.line_num, back.word_num), (1, 2, 3, 4));
        assert_eq!(back.conf, 87.5);
        assert_eq!(back.text, "Kaydet ğüş");
        assert!(word_from_json(&json!([1, 2])).is_none());
    }

    /// Gerçek modelle uçtan uca: `cargo test -- --ignored ocr_server_end_to_end` (kurulu modeller ve
    /// `PCEYE_OCR_TEST_SERVER=1` gerekir; test binary'si sunucu başlatmadığından elle açılmış sunucu kullanılır).
    #[test]
    #[ignore]
    fn ocr_server_end_to_end() {
        let img = image::RgbImage::from_pixel(320, 80, image::Rgb([255, 255, 255]));
        assert!(try_once(&img).is_ok(), "çalışan bir `pc-eye ocr-server` gerekli");
    }
}
