//! Yerel panel (`pc-eye serve`): oturumları canlı izle, duraklat, devral.
//!
//! Güvenlik: yalnız 127.0.0.1; her `/api` isteği açılışta üretilen belirteci ister. Belirteç yalnız
//! uçbirime basılan adresin `#` parçasındadır, sayfanın HTML'inde yoktur: adresi bilmeyen (ör.
//! tarayıcı süren bir ajan) paneli kullanamaz. Devralmada girdi oturumun wm soketine doğrudan
//! gider; ajanın `cancel::check` denetimine hiçbir istisna eklenmez.

use crate::daemon::server::{build_context_report, build_xray_for_target};
use crate::director::control;
use crate::eyes::ui_atspi::inspect_window_ui;
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicU64, AtomicUsize, Ordering},
    Arc,
};
use std::thread;
use std::time::{Duration, Instant};

/// İstek başlıkları (istek satırı dâhil) ve gövde için üst sınırlar.
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_TYPE_CHARS: usize = 2000;
const TOKEN_HEADER: &str = "x-pceye-token";
const PANEL_HTML: &str = include_str!("panel.html");

pub fn run_web_dashboard(port: u16) -> Result<()> {
    // Oturuma bağlı süreçte "masaüstü" o oturum olurdu; panel kullanıcının aracıdır.
    if crate::session::active_name().is_some() {
        return Err(anyhow!("`pc-eye serve` ajan oturumunun içinden açılmaz (PC_EYE_SESSION ayarlı)"));
    }
    // Telemetriyi yalnız daemon yazar; panel ayrı toplayıcı başlatmazsa dosyayı ezmez.
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let token = Arc::new(new_token()?);
    eprintln!("Pc-Eye paneli açık. Bu adresi yalnız kendi tarayıcında aç ve paylaşma:");
    eprintln!("http://127.0.0.1:{}/#t={}", port, token);

    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming().flatten() {
        // En fazla 32 eşzamanlı bağlantı: fazlası yeni iş parçacığı açmadan düşürülür.
        if active.fetch_add(1, Ordering::SeqCst) >= 32 {
            active.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let active = Arc::clone(&active);
        let token = Arc::clone(&token);
        thread::spawn(move || {
            let _ = handle_http_client(stream, port, &token);
            active.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(())
}

fn new_token() -> Result<String> {
    let mut raw = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut raw)?;
    Ok(raw.iter().map(|b| format!("{:02x}", b)).collect())
}

struct Reply {
    status: &'static str,
    kind: &'static str,
    body: Vec<u8>,
}

fn reply(status: &'static str, kind: &'static str, body: Vec<u8>) -> Reply {
    Reply { status, kind, body }
}

fn fail(status: &'static str, message: &str) -> Reply {
    reply(status, "application/json", json!({ "error": message }).to_string().into_bytes())
}

fn ok_json(v: &Value) -> Reply {
    reply("200 OK", "application/json", v.to_string().into_bytes())
}

fn handle_http_client(mut stream: TcpStream, port: u16, token: &str) -> Result<()> {
    // Okuma zaman aşımı her read'de sıfırlanır; toplam süre sınırı yavaş damlatmayı keser.
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() >= MAX_HEADER_BYTES || Instant::now() >= deadline {
            return Ok(());
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut body = buf.split_off(header_end);
    let mut first = head.lines().next().unwrap_or("").split_whitespace();
    let method = first.next().unwrap_or("");
    let target = first.next().unwrap_or("/");

    let answer = match gate(&head, method, target, port, token) {
        Err(r) => r,
        Ok(()) => {
            let length = request_header(&head, "content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
            if length > MAX_BODY_BYTES {
                fail("413 Payload Too Large", "gövde 64 KB sınırını aşıyor")
            } else {
                while body.len() < length && Instant::now() < deadline {
                    let n = stream.read(&mut chunk)?;
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..n]);
                }
                if body.len() < length {
                    fail("400 Bad Request", "gövde eksik")
                } else {
                    body.truncate(length);
                    route(method, target, &body).unwrap_or_else(|e| fail("500 Internal Server Error", &e.to_string()))
                }
            }
        }
    };
    write_http_response(&mut stream, &answer)
}

fn split_target(target: &str) -> (&str, Option<&str>) {
    match target.split_once('?') {
        Some((p, q)) => (p, q.split('&').find_map(|kv| kv.strip_prefix("s="))),
        None => (target, None),
    }
}

fn is_write_path(path: &str) -> bool {
    matches!(path, "/api/v1/stop" | "/api/v1/resume" | "/api/v1/input")
}

/// Gövde okunmadan önceki denetimler: Host, Origin, yöntem, belirteç, içerik türü.
fn gate(head: &str, method: &str, target: &str, port: u16, token: &str) -> std::result::Result<(), Reply> {
    // DNS rebinding: yalnız beklenen yerel Host; yabancı Origin ve cross-site de reddedilir.
    if !host_allowed(request_header(head, "host"), port) || cross_origin_blocked(head, port) {
        return Err(fail("403 Forbidden", "bu kaynaktan erişilemez"));
    }
    let (path, _) = split_target(target);
    let write = is_write_path(path);
    if method != if write { "POST" } else { "GET" } {
        return Err(fail("405 Method Not Allowed", "yöntem desteklenmiyor"));
    }
    if !path.starts_with("/api/") {
        return Ok(());
    }
    match request_header(head, TOKEN_HEADER) {
        None => return Err(fail("401 Unauthorized", "belirteç yok")),
        Some(t) if !same(t, token) => return Err(fail("403 Forbidden", "belirteç yanlış")),
        Some(_) => {}
    }
    if write {
        let kind = request_header(head, "content-type").and_then(|v| v.split(';').next()).unwrap_or("");
        if !kind.trim().eq_ignore_ascii_case("application/json") {
            return Err(fail("415 Unsupported Media Type", "Content-Type application/json olmalı"));
        }
    }
    Ok(())
}

/// Süresi içeriğe bağlı olmayan karşılaştırma.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

fn route(method: &str, target: &str, body: &[u8]) -> Result<Reply> {
    let (path, name) = split_target(target);
    if method == "POST" {
        let Ok(req) = serde_json::from_slice::<Value>(body) else {
            return Ok(fail("400 Bad Request", "geçersiz JSON"));
        };
        return Ok(match path {
            "/api/v1/input" => input(&req),
            _ => set_stopped(&req, path == "/api/v1/stop"),
        });
    }
    Ok(match path {
        "/" | "/index.html" => reply("200 OK", "text/html; charset=utf-8", PANEL_HTML.as_bytes().to_vec()),
        "/api/v1/sessions" => ok_json(&session_list()),
        "/api/v1/view" => view(name),
        "/api/v1/frame" => frame(name),
        "/api/v1/context" => ok_json(&serde_json::to_value(build_context_report(None)?)?),
        "/api/v1/xray" => ok_json(&serde_json::to_value(build_xray_for_target(None, None)?)?),
        "/api/v1/ui" => ok_json(&serde_json::to_value(inspect_window_ui(None, None, 60)?)?),
        _ => fail("404 Not Found", "yok"),
    })
}

// ---- Oturumlar ----

/// Ad önce denetlenir, sonra yalnız listede olan oturum kabul edilir.
fn find_session(name: &str) -> std::result::Result<Value, Reply> {
    if crate::session::check_name(name).is_err() {
        return Err(fail("400 Bad Request", "geçersiz oturum adı"));
    }
    crate::session::list()
        .into_iter()
        .find(|s| s["name"].as_str() == Some(name))
        .ok_or_else(|| fail("404 Not Found", "oturum yok"))
}

fn session_list() -> Value {
    let mut sessions: Vec<Value> = crate::session::list()
        .iter()
        .filter_map(|s| {
            let name = s["name"].as_str()?;
            crate::session::check_name(name).ok()?;
            Some(json!({
                "name": name,
                "alive": s["alive"] == true,
                "wm": s["backend"] == "wm",
                "paused": control::is_stopped(Some(name)),
            }))
        })
        .collect();
    sessions.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    json!({ "stopped_all": control::is_stopped(None), "sessions": sessions })
}

/// Pencere başlıkları ve son eylemler. Hepsi güvenilmeyen metindir; sayfa `textContent` ile basar.
fn view(name: Option<&str>) -> Reply {
    let (windows, actions): (Vec<Value>, Vec<Value>) = match name {
        Some(n) => {
            let info = match find_session(n) {
                Ok(i) => i,
                Err(r) => return r,
            };
            let windows = if info["alive"] == true && info["backend"] == "wm" {
                wm_request(&info, json!({ "op": "state" }))
                    .ok()
                    .and_then(|st| st["windows"].as_array().cloned())
                    .unwrap_or_default()
                    .iter()
                    .map(|w| json!({ "app": w["app_id"], "title": w["title"] }))
                    .collect()
            } else {
                Vec::new()
            };
            (windows, control::recent(40, Some(n)))
        }
        None => {
            let windows = crate::eyes::compositor::capture_desktop_state()
                .map(|d| d.windows.iter().map(|w| json!({ "app": w.class, "title": w.title })).collect())
                .unwrap_or_default();
            let mut all: Vec<Value> = control::recent(400, None).into_iter().filter(|v| v["session"].is_null()).collect();
            let skip = all.len().saturating_sub(40);
            (windows, all.split_off(skip))
        }
    };
    ok_json(&json!({ "windows": windows, "actions": actions }))
}

fn set_stopped(req: &Value, stop: bool) -> Reply {
    // Hepsi için açık `all: true` gerekir: boş gövde her şeyi durdurup kaldırmasın.
    let target = match (req["all"].as_bool(), req["session"].as_str()) {
        (Some(true), None) => None,
        (None, Some(n)) => match find_session(n) {
            Ok(_) => Some(n),
            Err(r) => return r,
        },
        _ => return fail("400 Bad Request", "`session` ya da `all: true` gerekli"),
    };
    let done = if stop { control::stop(target) } else { control::resume(target) };
    match done {
        Ok(()) => ok_json(&session_list()),
        Err(e) => fail("500 Internal Server Error", &e.to_string()),
    }
}

// ---- Kompozitör ----

/// Oturumun wm soketine tek istek. `wm_backend` ortam değişkenine bağlı olduğundan burada kullanılmaz.
fn wm_request(info: &Value, request: Value) -> Result<Value> {
    let path = info["wm_ipc"].as_str().context("wm soketi yok")?;
    let mut stream = UnixStream::connect(path).context("oturumun kompozitörüne bağlanılamadı")?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(format!("{}\n", request).as_bytes())?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let v: Value = serde_json::from_str(line.trim()).context("pc-eye-wm yanıtı okunamadı")?;
    if v["ok"] == false {
        return Err(anyhow!("pc-eye-wm: {}", v["error"].as_str().unwrap_or("hata")));
    }
    Ok(v)
}

fn frame(name: Option<&str>) -> Reply {
    let image = match name {
        Some(n) => {
            let info = match find_session(n) {
                Ok(i) => i,
                Err(r) => return r,
            };
            if info["alive"] != true || info["backend"] != "wm" {
                return fail("409 Conflict", "bu oturumdan görüntü alınamıyor");
            }
            session_png(&info)
        }
        None => desktop_png(),
    };
    match image {
        Ok(png) => reply("200 OK", "image/png", png),
        Err(e) => fail("502 Bad Gateway", &e.to_string()),
    }
}

fn session_png(info: &Value) -> Result<Vec<u8>> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let ipc = PathBuf::from(info["wm_ipc"].as_str().context("wm soketi yok")?);
    let path = ipc.with_file_name(format!("panel_{}_{}.ppm", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let captured = wm_request(info, json!({ "op": "capture_region", "path": path.to_string_lossy() }));
    let bytes = std::fs::read(&path);
    let _ = std::fs::remove_file(&path);
    captured?;
    let rgb = crate::eyes::vision::parse_ppm_p6(&bytes?)?;
    let mut png = Vec::new();
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    rgb.write_with_encoder(PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Sub))?;
    Ok(png)
}

/// Kullanıcının ekranı, yarı boyutta. Yalnız izlenir.
fn desktop_png() -> Result<Vec<u8>> {
    let out = std::process::Command::new("grim").args(["-l", "1", "-s", "0.5", "-"]).output().context("grim yok")?;
    if !out.status.success() {
        return Err(anyhow!("masaüstü görüntüsü alınamadı"));
    }
    Ok(out.stdout)
}

// ---- Devralma ----

/// Görüntülenen resimdeki noktayı oturum pikseline çevirir.
fn map_point(x: f64, y: f64, shown: (f64, f64), size: (i64, i64)) -> Option<(i64, i64)> {
    if ![x, y, shown.0, shown.1].iter().all(|v| v.is_finite()) || shown.0 <= 0.0 || shown.1 <= 0.0 {
        return None;
    }
    if size.0 <= 0 || size.1 <= 0 {
        return None;
    }
    let axis = |v: f64, from: f64, to: i64| ((v * to as f64 / from).floor() as i64).clamp(0, to - 1);
    Some((axis(x, shown.0, size.0), axis(y, shown.1, size.1)))
}

fn input(req: &Value) -> Reply {
    let Some(name) = req["session"].as_str() else {
        return fail("400 Bad Request", "`session` gerekli");
    };
    let info = match find_session(name) {
        Ok(i) => i,
        Err(r) => return r,
    };
    if info["alive"] != true || info["backend"] != "wm" {
        return fail("409 Conflict", "devralma yalnız çalışan pc-eye-wm oturumunda");
    }
    if !control::is_stopped(Some(name)) {
        return fail("409 Conflict", "önce oturumu duraklat");
    }
    match send_input(&info, req) {
        Ok(Some(at)) => ok_json(&json!({ "ok": true, "at": [at.0, at.1] })),
        Ok(None) => ok_json(&json!({ "ok": true })),
        Err(e) => fail("400 Bad Request", &e.to_string()),
    }
}

/// `x,y,w,h` alanlarından oturum pikseli; imleci oraya taşır.
fn point_to(info: &Value, req: &Value) -> Result<(i64, i64)> {
    let state = wm_request(info, json!({ "op": "state" }))?;
    let size = (state["size"][0].as_i64().unwrap_or(0), state["size"][1].as_i64().unwrap_or(0));
    let num = |k: &str| req[k].as_f64().ok_or_else(|| anyhow!("`{}` sayı olmalı", k));
    let (x, y) = map_point(num("x")?, num("y")?, (num("w")?, num("h")?), size).context("geçersiz koordinat")?;
    wm_request(info, json!({ "op": "pointer_move", "x": x, "y": y }))?;
    Ok((x, y))
}

fn send_input(info: &Value, req: &Value) -> Result<Option<(i64, i64)>> {
    match req["kind"].as_str() {
        Some("click") => {
            let button = match req["button"].as_str().unwrap_or("left") {
                "left" => 0x110,
                "right" => 0x111,
                "middle" => 0x112,
                _ => return Err(anyhow!("bilinmeyen fare düğmesi")),
            };
            let at = point_to(info, req)?;
            wm_request(info, json!({ "op": "pointer_button", "button": button, "pressed": true }))?;
            wm_request(info, json!({ "op": "pointer_button", "button": button, "pressed": false }))?;
            Ok(Some(at))
        }
        Some("scroll") => {
            let step = |k: &str| req[k].as_i64().unwrap_or(0).clamp(-10, 10);
            let at = point_to(info, req)?;
            wm_request(info, json!({ "op": "pointer_axis", "dx": step("dx"), "dy": step("dy") }))?;
            Ok(Some(at))
        }
        Some("key") => {
            let keys = req["keys"].as_str().unwrap_or("");
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '+' || c == '_';
            if keys.is_empty() || keys.len() > 48 || !keys.chars().all(plain) {
                return Err(anyhow!("geçersiz tuş"));
            }
            wm_request(info, json!({ "op": "key", "keys": keys }))?;
            Ok(None)
        }
        Some("type") => {
            let text = req["text"].as_str().unwrap_or("");
            if text.is_empty() || text.chars().count() > MAX_TYPE_CHARS {
                return Err(anyhow!("metin 1–{} karakter olmalı", MAX_TYPE_CHARS));
            }
            // Karakterler tek tek: toplu gönderimde bazı uygulamalar parça yutuyor.
            for (i, ch) in text.chars().enumerate() {
                if i > 0 {
                    thread::sleep(Duration::from_millis(3));
                }
                wm_request(info, json!({ "op": "type", "text": ch.to_string() }))?;
            }
            Ok(None)
        }
        _ => Err(anyhow!("bilinmeyen girdi türü")),
    }
}

/// Yalnız yerel panelin beklediği Host başlığı geçerlidir (`127.0.0.1:<port>` / `localhost:<port>`).
fn host_allowed(host: Option<&str>, port: u16) -> bool {
    match host {
        Some(h) => {
            h.eq_ignore_ascii_case(&format!("127.0.0.1:{}", port))
                || h.eq_ignore_ascii_case(&format!("localhost:{}", port))
        }
        None => false,
    }
}

/// Bir başlığın değerini döndürür; ilk satır (istek satırı) atlanır.
fn request_header<'a>(req_str: &'a str, key: &str) -> Option<&'a str> {
    req_str.lines().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(key).then(|| v.trim())
    })
}

/// Yabancı Origin ya da `Sec-Fetch-Site: cross-site` varsa panel isteği engellenir.
fn cross_origin_blocked(req_str: &str, port: u16) -> bool {
    if let Some(site) = request_header(req_str, "sec-fetch-site") {
        if site.eq_ignore_ascii_case("cross-site") {
            return true;
        }
    }
    // Köken tam eşleşir: portsuz ya da başka portlu yerel sayfa da yabancıdır.
    request_header(req_str, "origin")
        .is_some_and(|o| !o.strip_prefix("http://").is_some_and(|h| host_allowed(Some(h), port)))
}

fn write_http_response(stream: &mut TcpStream, r: &Reply) -> Result<()> {
    // Yanıtlar başka kökenlere gömülemez/çerçevelenemez; sayfa dış kaynak yükleyemez.
    let header = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nCross-Origin-Resource-Policy: same-origin\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\nContent-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src blob:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\nConnection: close\r\n\r\n",
        r.status,
        r.kind,
        r.body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(&r.body)?;
    stream.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_header_is_restricted_to_loopback() {
        assert!(host_allowed(Some("127.0.0.1:7777"), 7777));
        assert!(host_allowed(Some("localhost:7777"), 7777));
        assert!(!host_allowed(Some("evil.example"), 7777));
        assert!(!host_allowed(Some("127.0.0.1:80"), 7777));
        assert!(!host_allowed(None, 7777));
    }

    #[test]
    fn cross_origin_and_cross_site_are_blocked() {
        let cross_site = "GET /api/v1/vision HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nSec-Fetch-Site: cross-site\r\n\r\n";
        assert!(cross_origin_blocked(cross_site, 7777));
        let foreign = "GET / HTTP/1.1\r\nOrigin: https://evil.example\r\n\r\n";
        assert!(cross_origin_blocked(foreign, 7777));
        let local = "GET /api/v1/context HTTP/1.1\r\nOrigin: http://127.0.0.1:7777\r\nSec-Fetch-Site: same-origin\r\n\r\n";
        assert!(!cross_origin_blocked(local, 7777));
        let plain = "GET / HTTP/1.1\r\nHost: localhost:7777\r\n\r\n";
        assert!(!cross_origin_blocked(plain, 7777));
    }

    fn status(method: &str, target: &str, extra: &str) -> &'static str {
        let head = format!("{} {} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{}\r\n", method, target, extra);
        match gate(&head, method, target, 7777, "abc123") {
            Ok(()) => "200",
            Err(r) => &r.status[..3],
        }
    }

    #[test]
    fn api_needs_token_method_and_json() {
        let ok = "X-PcEye-Token: abc123\r\n";
        let json = "X-PcEye-Token: abc123\r\nContent-Type: application/json\r\n";
        assert_eq!(status("GET", "/", ""), "200");
        assert_eq!(status("GET", "/api/v1/sessions", ""), "401");
        assert_eq!(status("GET", "/api/v1/sessions", "X-PcEye-Token: abc124\r\n"), "403");
        assert_eq!(status("GET", "/api/v1/frame?t=abc123", ""), "401");
        assert_eq!(status("GET", "/api/v1/sessions", ok), "200");
        assert_eq!(status("GET", "/api/v1/stop", ok), "405");
        assert_eq!(status("POST", "/api/v1/stop", ok), "415");
        assert_eq!(status("POST", "/api/v1/stop", json), "200");
        assert_eq!(status("POST", "/api/v1/input", ""), "401");
    }

    #[test]
    fn origin_must_match_port() {
        for bad in ["http://127.0.0.1", "http://127.0.0.1:80", "https://127.0.0.1:7777", "null"] {
            let head = format!("POST / HTTP/1.1\r\nOrigin: {}\r\n\r\n", bad);
            assert!(cross_origin_blocked(&head, 7777), "{}", bad);
        }
    }

    #[test]
    fn tokens_are_long_and_fresh() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(!PANEL_HTML.contains(&a));
    }

    #[test]
    fn points_map_to_session_pixels() {
        let size = (1600, 900);
        assert_eq!(map_point(0.0, 0.0, (800.0, 450.0), size), Some((0, 0)));
        assert_eq!(map_point(400.0, 225.0, (800.0, 450.0), size), Some((800, 450)));
        assert_eq!(map_point(800.0, 450.0, (800.0, 450.0), size), Some((1599, 899)));
        assert_eq!(map_point(10.5, 3.0, (1600.0, 900.0), size), Some((10, 3)));
        assert_eq!(map_point(-5.0, 9999.0, (800.0, 450.0), size), Some((0, 899)));
        assert_eq!(map_point(1.0, 1.0, (0.0, 450.0), size), None);
        assert_eq!(map_point(f64::NAN, 1.0, (800.0, 450.0), size), None);
        assert_eq!(map_point(1.0, 1.0, (800.0, 450.0), (0, 0)), None);
    }
}
