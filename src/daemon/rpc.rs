//! Daemon sorgu soketi: `$XDG_RUNTIME_DIR/pc-eye/daemon.sock`, satır başına bir JSON istek/yanıt.
//!
//! CLI (Codex/Gemini becerileri de onu çağırır) her çağrıda dünyayı baştan okumak yerine sorguyu
//! olay güdümlü önbelleği ve snapshot geçmişi yaşayan daemon'a iletir. Daemon farklı bir build'den
//! geliyorsa (binary yeniden kurulduysa) yanıt reddedilir, istemci yerelde çalışır ve daemon yenilenir.

use crate::daemon::ring_buffer::SeqRingBuffer;
use crate::daemon::server::LiveDaemonState;
use crate::eyes::vision::runtime_dir;
use crate::protocol::types::CompositorEvent;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

static DAEMON_STATE: OnceLock<Arc<Mutex<LiveDaemonState>>> = OnceLock::new();

pub fn set_state(s: Arc<Mutex<LiveDaemonState>>) {
    let _ = DAEMON_STATE.set(s);
}

/// Uzun OCR'lı sorgular (Electron penceresi) birkaç saniye sürebilir.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// Tek istek satırı için bayt üst sınırı: yenisatır göndermeyen istemci okuma zaman aşımına
/// kadar belleği sınırsız büyütemez.
const MAX_REQUEST_BYTES: u64 = 1024 * 1024;

pub fn socket_path() -> PathBuf {
    runtime_dir().join("daemon.sock")
}

/// Bu binary'nin kimliği: dosya değişme zamanı. Süreç başında bir kez alınır; kurulumdan sonra
/// eski daemon'un `current_exe`'si silinmiş dosyayı gösterir, o yüzden saklanan değer kullanılır.
/// Hyprland oturum imzası da kimliğe katılır: yeniden girişten kalan bir daemon eski oturumun
/// soketlerine bakıyor olur.
pub fn build_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let mtime = std::env::current_exe()
            .and_then(|p| p.metadata())
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos().to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let session = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
        format!("{}:{}", mtime, session)
    })
}

/// Bağlantı yuvası: işleyici çökse de sayaç geri düşer, yoksa 32 çökme soketi kalıcı kapatırdı.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn serve() {
    let path = socket_path();
    // Bind öncesi dizini 0700 yap: yalnız sonrası izin, connect yarışına açıktı.
    if let Some(dir) = path.parent() {
        if std::fs::create_dir_all(dir).is_err()
            || std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).is_err()
        {
            return;
        }
    }
    let _ = std::fs::remove_file(&path);
    let Ok(listener) = UnixListener::bind(&path) else { return };
    // İzin daraltılamazsa gevşek yetkili sokette hizmet verme.
    if std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).is_err() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let active = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            // Eşzamanlı bağlantı sınırı: fazlası yeni iş parçacığı açmadan düşürülür.
            if active.fetch_add(1, Ordering::SeqCst) >= 32 {
                active.fetch_sub(1, Ordering::SeqCst);
                continue;
            }
            let slot = Slot(Arc::clone(&active));
            thread::spawn(move || {
                let _slot = slot;
                handle(stream);
            });
        }
    });
}

fn handle(stream: UnixStream) {
    let _ = stream.set_read_timeout(Some(REQUEST_TIMEOUT));
    // Yanıtı hiç okumayan istemci karşısında bloklanıp iş parçacığını süresiz tutmamak için
    // yazma tarafına da okumayla aynı zaman aşımı konur.
    let _ = stream.set_write_timeout(Some(REQUEST_TIMEOUT));
    let mut line = String::new();
    let Ok(mut writer) = stream.try_clone() else { return };
    let mut reader = BufReader::new(stream).take(MAX_REQUEST_BYTES);
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let reply = match serde_json::from_str::<Value>(&line) {
        Ok(req) => dispatch(&req),
        Err(e) => json!({ "ok": false, "error": format!("geçersiz istek: {}", e) }),
    };
    let _ = writeln!(writer, "{}", reply);
}

fn dispatch(req: &Value) -> Value {
    if req["build"].as_str() != Some(build_id()) {
        return json!({ "ok": false, "error": "build-mismatch", "build": build_id() });
    }
    let a = &req["args"];
    let s = |k: &str| a[k].as_str();
    let u = |k: &str| a[k].as_u64();
    let result = match req["cmd"].as_str() {
        Some("snapshot") => crate::eyes::snapshot::build_snapshot(
            s("window"),
            u("max_elements").unwrap_or(40) as usize,
            a["icons"].as_bool().unwrap_or(false),
            u("seq_since"),
            u("since"),
        ),
        Some("ui") => crate::eyes::ui_atspi::inspect_window_ui(
            s("window"),
            s("query"),
            u("max_elements").unwrap_or(60) as usize,
        )
        .and_then(|r| Ok(serde_json::to_value(r)?)),
        Some("events") => query_events(a),
        other => Err(anyhow::anyhow!("bilinmeyen komut: {:?}", other)),
    };
    match result {
        Ok(v) => json!({ "ok": true, "result": v }),
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    }
}

/// Daemon'a sorar. `None`: daemon yok, eski build ya da iletişim hatası → çağıran yerelde çalışır.
/// Komutun kendi hatası (ör. pencere bulunamadı) `Some(Err)` olarak döner, yerelde tekrarlanmaz.
pub fn request(cmd: &str, args: Value) -> Option<Result<Value, String>> {
    let mut stream = UnixStream::connect(socket_path()).ok()?;
    stream.set_read_timeout(Some(REQUEST_TIMEOUT)).ok()?;
    let req = json!({ "build": build_id(), "cmd": cmd, "args": args });
    writeln!(stream, "{}", req).ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let reply: Value = serde_json::from_str(&line).ok()?;
    if reply["ok"].as_bool() == Some(true) {
        return Some(Ok(reply["result"].clone()));
    }
    match reply["error"].as_str() {
        Some("build-mismatch") | None => None,
        Some(e) => Some(Err(e.to_string())),
    }
}

fn query_events(args: &Value) -> anyhow::Result<Value> {
    let state_arc = DAEMON_STATE
        .get()
        .ok_or_else(|| anyhow::anyhow!("olay akışı yalnız daemon'da"))?;
    let since = args["since"].as_u64().unwrap_or(0);
    let limit = args["limit"].as_u64().unwrap_or(200).min(2000) as usize;
    let kinds: Option<Vec<String>> = args["kinds"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty());

    let guard = state_arc
        .lock()
        .map_err(|_| anyhow::anyhow!("daemon durumu kilitlenemedi"))?;
    Ok(filter_events_from_ring(
        &guard.event_ring,
        since,
        kinds.as_deref(),
        limit,
    ))
}

fn filter_events_from_ring(
    ring: &SeqRingBuffer<CompositorEvent>,
    since: u64,
    kinds: Option<&[String]>,
    limit: usize,
) -> Value {
    let last_seq = ring.latest_seq();
    // Daemon yeniden başladıysa (güncelleme) sayaç sıfırlanmıştır: istemcinin eski seq'i halkanın
    // ilerisindedir. Hiçbir şey dönmemek yerine baştan verilir ve `restarted` ile bildirilir.
    let restarted = since > last_seq;
    let since = if restarted { 0 } else { since };
    // En yeni olaylar yalnız ilk çağrıda verilir; yeniden başlamada baştan ve sırayla okunur.
    let first_call = since == 0 && !restarted;
    let limit = limit.max(1);
    // Süzgeçsiz dal da since'ten sonraki en eski `limit` olayı dönmeli; yoksa aradakiler kaybolur.
    let (items, dropped, more) = match kinds {
        Some(allowed) => {
            // Tür süzgeci limitten önce uygulanır ve since'ten sonraki EN ESKİ `limit` öğe döner: en
            // yenileri seçmek, istemci sonraki çağrıda son seq'ten devam edince aradakileri kaybettirirdi.
            let (all, dropped) = ring.since_seq(since, ring.capacity());
            let mut filtered: Vec<_> = all
                .into_iter()
                .filter(|item| allowed.iter().any(|k| k == &item.data.kind))
                .take(limit.saturating_add(1))
                .collect();
            let more = filtered.len() > limit;
            filtered.truncate(limit);
            (filtered, dropped, more)
        }
        None if first_call => {
            // İlk çağrıda bugünkü en yeni `limit` davranışı korunur.
            let (items, dropped) = ring.since_seq(since, limit);
            (items, dropped, false)
        }
        None => {
            let (all, dropped) = ring.since_seq(since, ring.capacity());
            let mut items: Vec<_> = all.into_iter().take(limit.saturating_add(1)).collect();
            let more = items.len() > limit;
            items.truncate(limit);
            (items, dropped, more)
        }
    };
    // `more` iken `last_seq`'ten devam etmek aradaki olayları atlardı; dönen son seq korunur.
    let next_since = if more {
        items.last().map(|item| item.seq).unwrap_or(since)
    } else {
        last_seq
    };
    let events: Vec<Value> = items
        .into_iter()
        .map(|item| {
            json!({
                "seq": item.seq,
                "t": item.timestamp_ms,
                "kind": item.data.kind,
                "payload": item.data.payload,
            })
        })
        .collect();
    json!({
        "events": events,
        "last_seq": last_seq,
        "next_since": next_since,
        "more": more,
        "dropped": dropped,
        "restarted": restarted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_filter_events_kinds_before_limit_and_dropped() {
        let mut ring = SeqRingBuffer::new(4);
        ring.push_at(CompositorEvent { kind: "journal".into(), payload: "j1".into() }, 10);
        ring.push_at(CompositorEvent { kind: "file".into(), payload: "f1".into() }, 20);
        ring.push_at(CompositorEvent { kind: "journal".into(), payload: "j2".into() }, 30);
        ring.push_at(CompositorEvent { kind: "file".into(), payload: "f2".into() }, 40);
        ring.push_at(CompositorEvent { kind: "journal".into(), payload: "j3".into() }, 50);

        let kinds = vec!["journal".to_string()];
        let out = filter_events_from_ring(&ring, 1, Some(&kinds), 2);
        assert_eq!(out["last_seq"], 5);
        assert_eq!(out["dropped"], 0);
        let arr = out["events"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["seq"], 3);
        assert_eq!(arr[0]["t"], 30);
        assert_eq!(arr[1]["seq"], 5);
        assert_eq!(arr[1]["payload"], "j3");
    }

    #[test]
    fn test_filter_events_no_kinds_oldest_limit_and_more() {
        let mut ring = SeqRingBuffer::new(10);
        for i in 1..=6u64 {
            ring.push_at(
                CompositorEvent { kind: "journal".into(), payload: format!("j{}", i) },
                i * 10,
            );
        }

        let out = filter_events_from_ring(&ring, 1, None, 2);
        assert_eq!(out["last_seq"], 6);
        assert_eq!(out["more"].as_bool(), Some(true));
        assert_eq!(out["next_since"], 3);
        let arr = out["events"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["seq"], 2);
        assert_eq!(arr[1]["seq"], 3);

        let out = filter_events_from_ring(&ring, out["next_since"].as_u64().unwrap(), None, 2);
        assert_eq!(out["more"].as_bool(), Some(true));
        assert_eq!(out["next_since"], 5);
        let arr = out["events"].as_array().unwrap();
        assert_eq!(arr[0]["seq"], 4);
        assert_eq!(arr[1]["seq"], 5);

        let out = filter_events_from_ring(&ring, out["next_since"].as_u64().unwrap(), None, 2);
        assert_eq!(out["more"].as_bool(), Some(false));
        assert_eq!(out["next_since"], 6);
        let arr = out["events"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["seq"], 6);
    }

    #[test]
    fn test_filter_events_since_zero_keeps_newest_and_more_false() {
        let mut ring = SeqRingBuffer::new(10);
        for i in 1..=6u64 {
            ring.push_at(
                CompositorEvent { kind: "journal".into(), payload: format!("j{}", i) },
                i * 10,
            );
        }

        let out = filter_events_from_ring(&ring, 0, None, 2);
        assert_eq!(out["more"].as_bool(), Some(false));
        assert_eq!(out["next_since"], 6);
        assert_eq!(out["last_seq"], 6);
        let arr = out["events"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["seq"], 5);
        assert_eq!(arr[1]["seq"], 6);
    }

    #[test]
    fn test_filter_events_restart_and_first_kinds_call_lose_nothing() {
        let mut ring = SeqRingBuffer::new(10);
        for i in 1..=5u64 {
            ring.push_at(CompositorEvent { kind: "file".into(), payload: format!("f{}", i) }, i);
        }
        let kinds = vec!["file".to_string()];
        // Yeniden başlayan daemon (since ileride) ve süzgeçli ilk çağrı: baştan, eksiksiz.
        for (first, kinds) in [(99, None), (0, Some(&kinds))] {
            let (mut since, mut seen) = (first, Vec::new());
            loop {
                let out = filter_events_from_ring(&ring, since, kinds.map(|k| k.as_slice()), 2);
                seen.extend(out["events"].as_array().unwrap().iter().map(|e| e["seq"].as_u64().unwrap()));
                since = out["next_since"].as_u64().unwrap();
                if out["more"] == false {
                    break;
                }
            }
            assert_eq!(seen, [1, 2, 3, 4, 5]);
        }
        assert_eq!(filter_events_from_ring(&ring, 1, None, 0)["events"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn test_filter_events_kinds_more_and_next_since() {
        let mut ring = SeqRingBuffer::new(10);
        for (kind, payload) in [("journal", "j1"), ("file", "f1"), ("journal", "j2"), ("file", "f2"), ("journal", "j3")] {
            ring.push_at(
                CompositorEvent { kind: kind.into(), payload: payload.into() },
                10,
            );
        }
        let kinds = vec!["journal".to_string()];

        let out = filter_events_from_ring(&ring, 1, Some(&kinds), 1);
        assert_eq!(out["more"].as_bool(), Some(true));
        assert_eq!(out["next_since"], 3);
        assert_eq!(out["last_seq"], 5);
        let arr = out["events"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["seq"], 3);

        let out = filter_events_from_ring(&ring, out["next_since"].as_u64().unwrap(), Some(&kinds), 1);
        assert_eq!(out["more"].as_bool(), Some(false));
        assert_eq!(out["next_since"], 5);
        let arr = out["events"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["seq"], 5);
    }
}
