use crate::daemon::ring_buffer::{now_ms, SeqItem, SeqRingBuffer};
use crate::eyes::audio_pipewire::capture_audio_report;
use crate::eyes::compositor::{capture_desktop_state, resolve_hyprland_socket};
use crate::eyes::logs_notify::query_recent_journal_logs;
use crate::eyes::process_xray::{inspect_process_xray, read_system_health_summary};
use crate::eyes::vision::runtime_dir;
use crate::protocol::types::{
    CompositorEvent, LogEntry, ProcessXrayReport, SystemContextReport,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PersistedTelemetryState {
    pub next_seq: u64,
    pub cpu_load_history: Vec<f64>,
    pub mem_used_history: Vec<f64>,
    pub pid_rss_history: HashMap<i32, Vec<f64>>,
    pub recent_events: Vec<SeqItem<CompositorEvent>>,
}

/// Telemetri dosyası için süreçler arası kilit; dönen dosya kapanınca kilit düşer.
fn telemetry_lock() -> Option<fs::File> {
    let f = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .open(runtime_dir().join("telemetry_ring.json.lock"))
        .ok()?;
    let fd = std::os::unix::io::AsRawFd::as_raw_fd(&f);
    if unsafe { libc::flock(fd, libc::LOCK_EX) } != 0 {
        return None;
    }
    Some(f)
}

impl PersistedTelemetryState {
    pub fn load() -> Self {
        let p = runtime_dir().join("telemetry_ring.json");
        fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| Self {
                next_seq: 1,
                cpu_load_history: Vec::new(),
                mem_used_history: Vec::new(),
                pid_rss_history: HashMap::new(),
                recent_events: Vec::new(),
            })
    }

    pub fn save(&self) {
        // Kilit altında taze kopyayla birleştir: başka yazarların kayıtları ezilmesin.
        let _lock = telemetry_lock();
        let mut merged = Self::load();
        merged.next_seq = merged.next_seq.max(self.next_seq);
        merged.cpu_load_history = self.cpu_load_history.clone();
        merged.mem_used_history = self.mem_used_history.clone();
        merged.recent_events = self.recent_events.clone();
        for (pid, hist) in &self.pid_rss_history {
            let entry = merged.pid_rss_history.entry(*pid).or_default();
            if hist.len() > entry.len() {
                *entry = hist.clone();
            }
        }
        // Birleştirme kapanmış süreçlerin geçmişini sonsuza dek taşımasın.
        merged.pid_rss_history.retain(|pid, _| std::path::Path::new("/proc").join(pid.to_string()).exists());
        if let Ok(json) = serde_json::to_string(&merged) {
            crate::eyes::vision::atomic_write_str(&runtime_dir().join("telemetry_ring.json"), &json);
        }
    }

    /// Kilidi çağıran tutarken yazmak için: `save()` yeniden kilitlenirse aynı süreçte takılır.
    fn save_unlocked(&self) {
        let p = runtime_dir().join("telemetry_ring.json");
        if let Ok(json) = serde_json::to_string(self) {
            crate::eyes::vision::atomic_write_str(&p, &json);
        }
    }

    pub fn record_sample(&mut self, load_1m: f64, mem_used_mb: u64, window_pids: &[(i32, f64)]) {
        if self.next_seq == 0 {
            self.next_seq = 1;
        } else {
            self.next_seq += 1;
        }
        push_bounded(&mut self.cpu_load_history, load_1m * 10.0, 120);
        push_bounded(&mut self.mem_used_history, mem_used_mb as f64, 120);
        for &(pid, rss) in window_pids {
            if pid > 0 {
                let entry = self.pid_rss_history.entry(pid).or_default();
                push_bounded(entry, rss, 120);
            }
        }
    }

    /// Yalnız PID RSS geçmişine örnek ekler; CPU/bellek serilerine dokunmaz. X-Ray her
    /// çağrıldığında sistem geçmişine sahte 0 yazıp istatistikleri bozuyordu.
    pub fn record_pid_rss(&mut self, pid: i32, rss_mb: f64) {
        if pid > 0 {
            let entry = self.pid_rss_history.entry(pid).or_default();
            push_bounded(entry, rss_mb, 120);
        }
    }
}

fn push_bounded(vec: &mut Vec<f64>, val: f64, cap: usize) {
    if vec.len() >= cap {
        vec.remove(0);
    }
    vec.push(val);
}

/// Canlı arka plan durum motoru (MCP sunucusu ve Web Dashboard için paylaşımlı Halka Bellek).
pub struct LiveDaemonState {
    pub event_ring: SeqRingBuffer<CompositorEvent>,
    pub log_ring: SeqRingBuffer<LogEntry>,
    pub telemetry: PersistedTelemetryState,
    // Kalıcı seq kayması: halka 1'den başlasa da olaylar diskteki son seq'ten sürsün.
    seq_base: u64,
}

/// Diskteki en yüksek seq: halka sıfırdan başlasa da kalıcı uzay buradan sürsün.
fn persisted_seq_base(telemetry: &PersistedTelemetryState) -> u64 {
    telemetry
        .next_seq
        .max(telemetry.recent_events.last().map(|e| e.seq).unwrap_or(0))
}

impl LiveDaemonState {
    pub fn new() -> Self {
        let telemetry = PersistedTelemetryState::load();
        let seq_base = persisted_seq_base(&telemetry);
        Self {
            event_ring: SeqRingBuffer::new(8192),
            log_ring: SeqRingBuffer::new(512),
            telemetry,
            seq_base,
        }
    }

    pub fn push_event(&mut self, ev: CompositorEvent) -> u64 {
        let ts = now_ms();
        let ring_seq = self.event_ring.push_at(ev.clone(), ts);
        // Kalıcı uzayda seq diskteki son değerden sürer; halka seq'i yalnız RPC'ye aittir.
        let seq = self.seq_base.saturating_add(ring_seq);
        self.telemetry.next_seq = self.telemetry.next_seq.max(seq);
        self.telemetry.recent_events.push(SeqItem {
            seq,
            timestamp_ms: ts,
            data: ev,
        });
        if self.telemetry.recent_events.len() > 128 {
            self.telemetry.recent_events.remove(0);
        }
        seq
    }
}

/// Arka planda `pc-eye daemon` sürecinin aktif olup olmadığını `/run/user/1000/pc-eye/daemon.pid` üzerinden kontrol eder.
pub fn is_daemon_running() -> bool {
    let pid_file = runtime_dir().join("daemon.pid");
    let Some(pid_str) = fs::read_to_string(pid_file).ok() else {
        return false;
    };
    let Some(pid) = pid_str.trim().parse::<i32>().ok() else {
        return false;
    };
    if pid <= 1 {
        return false;
    }
    let comm_path = format!("/proc/{}/comm", pid);
    fs::read_to_string(comm_path)
        .map(|c| c.contains("pc-eye"))
        .unwrap_or(false)
}

/// Arka planda `pc-eye daemon` çalışmıyorsa otomatik olarak sessizce başlatır. Çalışan daemon
/// başka bir build'den (binary yeniden kurulmuş) ya da başka bir oturumdansa yenilenir.
pub fn ensure_background_daemon() -> bool {
    if is_daemon_running() {
        let daemon_build = fs::read_to_string(runtime_dir().join("daemon.build")).unwrap_or_default();
        if daemon_build.trim() == crate::daemon::rpc::build_id() {
            return true;
        }
        if let Some(pid) = fs::read_to_string(runtime_dir().join("daemon.pid"))
            .ok()
            .and_then(|p| p.trim().parse::<i32>().ok())
        {
            // PID yeniden kullanımı yarışına karşı: sinyalden hemen önce aynı pid'in hâlâ
            // pc-eye olduğunu doğrula, başka bir süreci öldürmeyelim.
            if fs::read_to_string(format!("/proc/{}/comm", pid))
                .map(|c| c.contains("pc-eye"))
                .unwrap_or(false)
            {
                unsafe {
                    libc::kill(pid, libc::SIGTERM);
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let exe_str = exe.to_string_lossy();
        // Debug/test binary'si içindeyken arka plan daemon başlatma
        if exe_str.contains("/deps/") || exe_str.contains("target/debug") {
            return false;
        }
        let _ = std::process::Command::new(exe)
            .arg("daemon")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        thread::sleep(Duration::from_millis(30));
    }
    is_daemon_running()
}

/// `pc-eye daemon` komutu için kesintisiz arka plan Kara Kutu (Flight Recorder) döngüsü.
pub fn run_daemon_forever() -> Result<()> {
    crate::eyes::ocr_neural::set_long_lived();
    // Tek örnek: aynı anda build uyuşmazlığı gören iki istemci iki daemon başlatıyor ve pid
    // dosyasına yalnız sonuncusu yazıldığı için diğerleri sahipsiz kalıyordu (5 eski daemon birikti).
    // Kilit önceki daemon kapanana kadar kısa süre beklenir; alınamazsa bu örnek çıkar.
    let lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .open(runtime_dir().join("daemon.lock"))?;
    let fd = std::os::unix::io::AsRawFd::as_raw_fd(&lock);
    let mut locked = false;
    for _ in 0..40 {
        if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            locked = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    if !locked {
        return Ok(());
    }
    // Kilit süreç boyunca tutulur.
    std::mem::forget(lock);
    let pid_file = runtime_dir().join("daemon.pid");
    // Önce build, sonra pid ve ikisi de atomik: yarım dosyayı okuyan istemci yeni daemon'u öldürmez.
    crate::eyes::vision::atomic_write_str(
        &runtime_dir().join("daemon.build"),
        crate::daemon::rpc::build_id(),
    );
    crate::eyes::vision::atomic_write_str(&pid_file, &std::process::id().to_string());
    let state = spawn_background_collectors();
    crate::daemon::rpc::set_state(state.clone());
    crate::daemon::streams::start(state);
    crate::eyes::a11y_events::start();
    crate::daemon::rpc::serve();
    loop {
        thread::sleep(Duration::from_secs(3600));
    }
}

/// Arka plan toplayıcı iş parçacıklarını (Hyprland `.socket2.sock` olay akışı + 1000ms sistem telemetri halka belleği) başlatır.
pub fn spawn_background_collectors() -> Arc<Mutex<LiveDaemonState>> {
    let state = Arc::new(Mutex::new(LiveDaemonState::new()));

    // 1. Hyprland .socket2.sock gerçek zamanlı olay dinleyicisi
    let state_ev = Arc::clone(&state);
    thread::spawn(move || loop {
        if let Ok(sock_path) = resolve_hyprland_socket(".socket2.sock") {
            if let Ok(stream) = UnixStream::connect(&sock_path) {
                let reader = BufReader::new(stream);
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if let Some((kind, payload)) = trimmed.split_once(">>") {
                        let ev = CompositorEvent {
                            kind: kind.to_string(),
                            payload: payload.to_string(),
                        };
                        if let Ok(mut guard) = state_ev.lock() {
                            guard.push_event(ev);
                        }
                    }
                }
            }
        }
        thread::sleep(Duration::from_secs(1));
    });

    // 2. 1000ms aralıklarla çalışan Sistem & Süreç Halka Bellek Toplayıcısı
    let state_tel = Arc::clone(&state);
    thread::spawn(move || loop {
        let health = read_system_health_summary(&[], &[]);
        if let Ok(mut guard) = state_tel.lock() {
            guard
                .telemetry
                .record_sample(health.load_avg_1m, health.mem_used_mb, &[]);
            guard.telemetry.save();
        }
        thread::sleep(Duration::from_millis(1000));
    });

    state
}

/// `since`'ten önce düşen ilk olaydan kayıp sayısını hesaplar.
/// `since == u64::MAX` ise `+1` taşar; saturating_add bunu engeller.
fn dropped_events_since(first_seq: Option<u64>, since: u64) -> u64 {
    first_seq
        .map(|seq| {
            if since > 0 && seq > since.saturating_add(1) {
                seq - since.saturating_add(1)
            } else {
                0
            }
        })
        .unwrap_or(0)
}

/// Tek çağrıda birleşik `SystemContextReport` (`pc_eye_context`) üretir.
pub fn build_context_report(seq_since: Option<u64>) -> Result<SystemContextReport> {
    let ts = now_ms();
    let daemon_running = ensure_background_daemon();
    let desktop = capture_desktop_state()?;
    // Oku-değiştir-yaz kilit altında: daemon'un arada yazdığı olaylar ezilmesin.
    let _telemetry_guard = telemetry_lock();
    let mut telemetry = PersistedTelemetryState::load();

    let health_now =
        read_system_health_summary(&telemetry.cpu_load_history, &telemetry.mem_used_history);
    telemetry.record_sample(health_now.load_avg_1m, health_now.mem_used_mb, &[]);
    telemetry.save_unlocked();
    drop(_telemetry_guard);

    let system_health =
        read_system_health_summary(&telemetry.cpu_load_history, &telemetry.mem_used_history);
    let audio_summary = capture_audio_report().unwrap_or_else(|_| crate::protocol::types::AudioReport {
        timestamp_ms: ts,
        default_sink_volume: None,
        default_sink_muted: false,
        active_playback_streams: 0,
        active_recording_streams: 0,
        pcm_signal: None,
        pcm_signal_note: Some("ses raporu alınamadı".to_string()),
        media_players: Vec::new(),
        nodes: Vec::new(),
    });

    let since = seq_since.unwrap_or(0);
    let last_seq = telemetry.recent_events.last().map(|e| e.seq).unwrap_or(0);
    // Yeniden başlayan daemon'da istemcinin eski seq'i ileride kalır; baştan ver.
    let since = if since > last_seq { 0 } else { since };
    let recent_events: Vec<SeqItem<CompositorEvent>> = telemetry
        .recent_events
        .iter()
        .filter(|e| e.seq > since)
        .cloned()
        .collect();

    let window_pids: Vec<i32> = desktop
        .windows
        .iter()
        .map(|w| w.pid)
        .filter(|&p| p > 0)
        .collect();
    let logs_raw = query_recent_journal_logs(
        if window_pids.is_empty() {
            None
        } else {
            Some(&window_pids)
        },
        15,
    )
    .unwrap_or_default();

    let mut log_ring = SeqRingBuffer::new(32);
    for l in logs_raw {
        log_ring.push_at(l.clone(), l.timestamp_ms);
    }
    let (recent_logs, _) = log_ring.since_seq(0, 15);
    // Olay kaybı gerçek olay geçmişinden hesaplanır: günlük halkasından türetilince daima 0
    // kalıyor ve ajan kaçırdığı olayları öğrenemiyordu.
    let dropped_events = dropped_events_since(
        telemetry.recent_events.first().map(|e| e.seq),
        since,
    );

    Ok(SystemContextReport {
        // Döndürülen seq olay uzayından gelir; `seq_since` filtresi `recent_events` seq'iyle
        // aynı uzayda olmazsa ajan hiç yeni olay göremez.
        seq: telemetry
            .recent_events
            .last()
            .map(|e| e.seq)
            .unwrap_or(0),
        timestamp_ms: ts,
        daemon_running,
        desktop,
        system_health,
        audio_summary,
        recent_events,
        recent_logs,
        dropped_events,
    })
}

/// Pencere adresinden veya PID'den halka bellek geçmişiyle zenginleştirilmiş `ProcessXrayReport` üretir.
pub fn build_xray_for_target(
    window_addr: Option<&str>,
    pid: Option<i32>,
) -> Result<ProcessXrayReport> {
    let desktop = capture_desktop_state()?;
    let (target_pid, win_addr, win_title) = if let Some(p) = pid {
        let matched_win = desktop.windows.iter().find(|w| w.pid == p);
        (
            p,
            matched_win.map(|w| w.address.clone()),
            matched_win.map(|w| w.title.clone()),
        )
    } else if let Some(addr) = window_addr {
        let norm = crate::eyes::compositor::resolve_window_ref(addr, &desktop.windows)?;
        let win = desktop
            .windows
            .iter()
            .find(|w| w.address == norm)
            .ok_or_else(|| anyhow::anyhow!("Pencere bulunamadı: {}", norm))?;
        (win.pid, Some(win.address.clone()), Some(win.title.clone()))
    } else if let Some(active_pid) = desktop.active_window_pid {
        (
            active_pid,
            desktop.active_window_address,
            desktop.active_window_title,
        )
    } else {
        return Err(anyhow::anyhow!(
            "X-Ray için `--pid` veya `--window` belirtilmeli ya da aktif bir pencere olmalı"
        ));
    };

    let telemetry = PersistedTelemetryState::load();
    let rss_hist = telemetry.pid_rss_history.get(&target_pid).cloned();
    let mut report = inspect_process_xray(
        target_pid,
        win_addr,
        win_title,
        Some(&telemetry.cpu_load_history),
        rss_hist.as_deref(),
    )?;

    // Kilit yalnız oku-değiştir-yaz boyunca tutulur: süren inceleme daemon'u bekletmesin.
    let _telemetry_guard = telemetry_lock();
    let mut telemetry = PersistedTelemetryState::load();
    // Yeni RSS örneğini yalnız bu PID'in geçmişine kaydet; CPU/bellek serilerine sahte 0 yazma.
    telemetry.record_pid_rss(target_pid, report.total_rss_mb);
    // Kilidi tutan bölüm save_unlocked kullanır; save() yeniden kilit isterdi.
    telemetry.save_unlocked();
    drop(_telemetry_guard);
    if let Some(updated_hist) = telemetry.pid_rss_history.get(&target_pid) {
        report.cluster_rss_mb_stats =
            crate::daemon::ring_buffer::PercentileStats::from_slice(updated_hist, 1.5);
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dropped_events_since_max_does_not_overflow() {
        assert_eq!(dropped_events_since(Some(3), u64::MAX), 0);
        assert_eq!(dropped_events_since(None, u64::MAX), 0);
        assert_eq!(dropped_events_since(Some(5), 1), 3);
        assert_eq!(dropped_events_since(Some(5), 0), 0);
    }

    #[test]
    fn test_push_event_continues_persisted_seq_after_restart() {
        let telemetry = PersistedTelemetryState {
            next_seq: 627,
            recent_events: vec![SeqItem {
                seq: 627,
                timestamp_ms: 1,
                data: CompositorEvent { kind: "x".into(), payload: "eski".into() },
            }],
            ..Default::default()
        };
        let seq_base = persisted_seq_base(&telemetry);
        assert_eq!(seq_base, 627);
        let mut state = LiveDaemonState {
            event_ring: SeqRingBuffer::new(8192),
            log_ring: SeqRingBuffer::new(512),
            telemetry,
            seq_base,
        };
        let seq = state.push_event(CompositorEvent { kind: "x".into(), payload: "yeni".into() });
        assert_eq!(seq, 628);
        assert_eq!(state.telemetry.recent_events.len(), 2);
        assert_eq!(state.telemetry.recent_events.last().unwrap().seq, 628);
        assert_eq!(state.telemetry.next_seq, 628);
    }
}
