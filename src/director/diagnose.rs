//! "Uygulamayı çalıştır, çökerse nedenini bul" tek çağrıda: süreç izlenir, çıkarsa çıkış nedeni,
//! son çıktı satırları ve çekirdek dökümünün yığın izi; yaşıyorsa penceresi ve dinlediği portlar döner.
//! Ajan bunun için ayrı ayrı launch + logs + processes + coredumpctl çağırıyordu.

use crate::eyes::vision::runtime_dir;
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const DEFAULT_WATCH_MS: u64 = 5_000;
/// MCP üst süresinin (45 sn) içinde kalır.
const MAX_WATCH_MS: u64 = 25_000;
const TAIL_LINES: usize = 40;
const TAIL_BYTES: u64 = 64 * 1024;
const MAX_FRAMES: usize = 20;

pub fn run_and_diagnose(cmd: &[String], watch_ms: u64) -> Result<Value> {
    let program = cmd.first().ok_or_else(|| anyhow!("Başlatılacak komut boş olamaz"))?;
    let before: Vec<String> = windows().into_iter().map(|w| w.address).collect();
    let dir = runtime_dir().join("app_logs");
    std::fs::create_dir_all(&dir)?;
    crate::director::cancel::check()?;
    prune_logs(&dir);
    // Koşu başına ayrı dosya: hâlâ çalışan önceki koşunun çıktısı bununkine karışmasın.
    let name: String = program.rsplit('/').next().unwrap_or("app").chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let log = dir.join(format!("{}.{}.diagnose.log", name, epoch_ms()));
    let file = std::fs::File::create(&log)?;
    let since = epoch_ms() / 1000;
    let mut child = Command::new(program)
        .args(&crate::director::process_ctl::with_accessibility(cmd)[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::from(file.try_clone()?))
        .stderr(Stdio::from(file))
        .spawn()
        .with_context(|| format!("Uygulama başlatılamadı: {:?}", cmd))?;
    let pid = child.id() as i32;
    let started = Instant::now();
    let deadline = Duration::from_millis(watch_ms.clamp(200, MAX_WATCH_MS));
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if let Err(e) = crate::director::cancel::check() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        if started.elapsed() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let ran_ms = started.elapsed().as_millis() as u64;
    let window = windows()
        .into_iter()
        .find(|w| !before.contains(&w.address))
        .map(|w| json!({ "address": w.address, "class": w.class, "title": w.title, "pid": w.pid }));
    let tail = tail_lines(&log);
    let mut out = json!({ "command": cmd, "pid": pid, "ran_ms": ran_ms, "window": window, "log": log });
    match status {
        None => {
            // Çocuk beklenmezse çıkınca zombi kalır.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            out["outcome"] = json!("running");
            let ports = listening_ports(pid);
            if !ports.is_empty() {
                out["ports"] = json!(ports);
            }
            let errors: Vec<&String> = tail.iter().filter(|l| looks_like_error(l)).collect();
            if !errors.is_empty() {
                out["error_lines"] = json!(errors);
            }
        }
        Some(s) => {
            let crashed = s.signal().is_some() || s.core_dumped();
            out["outcome"] = json!(match (crashed, s.code()) {
                (true, _) => "crashed",
                // Tek örnekli uygulamalar işi açık olan sürece devredip 0 ile çıkar.
                (_, Some(0)) if window.is_some() => "handed_off",
                (_, Some(0)) => "exited",
                _ => "failed",
            });
            if let Some(c) = s.code() {
                out["exit_code"] = json!(c);
            }
            if let Some(n) = s.signal() {
                out["signal"] = json!(signal_name(n));
                // SIGKILL/SIGTERM döküm bırakmaz: beklemeye gerek yok.
                let stack = if s.core_dumped() { wait_stack(pid, since, Duration::from_secs(8)) } else { None };
                match stack {
                    // gdb kuruluysa işlev adı ve kaynak satırı da gelir; coredumpctl çoğu ikilide "n/a" der.
                    Some(stack) => out["stack"] = json!(gdb_stack(pid, since).unwrap_or(stack)),
                    None => out["stack_note"] = json!(if s.core_dumped() {
                        "çekirdek dökümü bulunamadı (systemd-coredump kapalı olabilir)"
                    } else {
                        "bu sinyal çekirdek dökümü üretmedi"
                    }),
                }
            }
            out["output"] = json!(tail);
        }
    }
    Ok(out)
}

fn epoch_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// PID yeniden kullanılır: yalnız bu koşudan sonraki dökümler sayılır.
fn since_arg(since: u64) -> String {
    format!("--since=@{}", since)
}

/// Bir günden eski tanı günlükleri silinir; çalışma dizini bellektedir.
fn prune_logs(dir: &std::path::Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if e.file_name().to_string_lossy().ends_with(".diagnose.log") && old.map_or(false, |a| a.as_secs() > 86_400) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn windows() -> Vec<crate::protocol::types::WindowInfo> {
    crate::eyes::compositor::capture_desktop_state().map(|d| d.windows).unwrap_or_default()
}

fn tail_lines(path: &std::path::Path) -> Vec<String> {
    let Ok(mut f) = std::fs::File::open(path) else { return Vec::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)));
    let mut bytes = Vec::new();
    let _ = f.take(TAIL_BYTES).read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(TAIL_LINES)..].iter().map(|l| l.chars().take(400).collect()).collect()
}

fn looks_like_error(line: &str) -> bool {
    let l = line.to_lowercase();
    ["error", "panic", "fatal", "critical", "exception", "traceback", "hata", "segfault", "assert"].iter().any(|w| l.contains(w))
}

fn listening_ports(pid: i32) -> Vec<String> {
    crate::eyes::process_xray::inspect_process_xray(pid, None, None, None, None)
        .ok()
        .and_then(|x| serde_json::to_value(x).ok())
        .and_then(|v| v["network_connections"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|c| c["state"].as_str() == Some("LISTEN"))
        .filter_map(|c| c["local_addr"].as_str().map(str::to_string))
        .collect()
}

fn signal_name(n: i32) -> String {
    let name = match n {
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGILL => "SIGILL",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGTERM => "SIGTERM",
        libc::SIGTRAP => "SIGTRAP",
        _ => return format!("sinyal {}", n),
    };
    name.to_string()
}

/// systemd-coredump dökümü çıkıştan sonra birkaç saniyede işler; gelene dek yoklanır.
fn wait_stack(pid: i32, since: u64, limit: Duration) -> Option<Vec<String>> {
    let start = Instant::now();
    while start.elapsed() < limit && crate::director::cancel::check().is_ok() {
        if let Ok(o) = Command::new("coredumpctl").args(["info", "--no-pager", "-1", &since_arg(since), &pid.to_string()]).output() {
            let frames = parse_stack(&String::from_utf8_lossy(&o.stdout));
            if !frames.is_empty() {
                return Some(frames);
            }
        } else {
            return None;
        }
        std::thread::sleep(Duration::from_millis(400));
    }
    None
}

fn gdb_stack(pid: i32, since: u64) -> Option<Vec<String>> {
    // Dökümdeki ikilinin yanındaki gdb betikleri yüklenmez, hata ayıklama bilgisi ağdan indirilmez.
    let out = Command::new("timeout")
        .args(["-k", "1", "8", "coredumpctl", "debug", "-1", &since_arg(since), &pid.to_string(), "--debugger=gdb"])
        .arg("--debugger-arguments=-nx -batch -iex 'set auto-load off' -iex 'set debuginfod enabled off' -ex bt")
        .env("DEBUGINFOD_URLS", "")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let frames = parse_gdb(&String::from_utf8_lossy(&out.stdout));
    (!frames.is_empty()).then_some(frames)
}

/// `bt` çıktısı; değişken değerleri kişisel veri taşıyabildiği için argümanlar atılır.
fn parse_gdb(text: &str) -> Vec<String> {
    let start = text.rfind("\n#0 ").map_or(0, |i| i + 1);
    text[start..]
        .lines()
        .take_while(|l| l.starts_with('#') || l.starts_with(' '))
        .filter(|l| l.starts_with('#'))
        .take(MAX_FRAMES)
        .map(|l| {
            let (n, rest) = l.split_once(char::is_whitespace).unwrap_or((l, ""));
            let rest = rest.trim_start();
            let rest = if rest.starts_with("0x") { rest.split_once(" in ").map_or(rest, |(_, r)| r) } else { rest };
            let func = rest.split(" (").next().unwrap_or(rest);
            let place = rest.rsplit_once(") at ").or_else(|| rest.rsplit_once(") from ")).map(|(_, p)| p);
            match place {
                Some(p) => format!("{} {} ({})", n, func, p),
                None => format!("{} {}", n, func),
            }
        })
        .collect()
}

/// Çöken iş parçacığının çerçeveleri: ilk "Stack trace of thread" bölümü.
fn parse_stack(info: &str) -> Vec<String> {
    info.lines()
        .map(str::trim)
        .skip_while(|l| !l.contains("Stack trace of thread"))
        .skip(1)
        .take_while(|l| l.starts_with('#'))
        .take(MAX_FRAMES)
        .map(|l| {
            // "#0  0x00007f.. main (/x/app + 0x11)" → adres atılır, işlev ve modül kalır.
            let mut it = l.splitn(3, char::is_whitespace);
            let n = it.next().unwrap_or_default();
            let rest = l[n.len()..].trim_start();
            let rest = if rest.starts_with("0x") { rest.split_once(' ').map_or(rest, |(_, r)| r) } else { rest };
            format!("{} {}", n, rest)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_of_the_crashing_thread_only() {
        let info = "       Message: Process 1 (app) dumped core.\n\n                Stack trace of thread 7:\n                #0  0x000055d0 patla (/x/app + 0x1139)\n                #1  0x000055d1 main (/x/app + 0x1150)\n\n                Stack trace of thread 8:\n                #0  0x01 poll (libc.so.6 + 0x1)\n";
        assert_eq!(parse_stack(info), vec!["#0 patla (/x/app + 0x1139)", "#1 main (/x/app + 0x1150)"]);
        assert!(parse_stack("No match found").is_empty());
        let bt = "Program terminated\n#0  0x0000 in patla (p=0x8 \"gizli\") at crash.c:3\n\n#0  0x0000 in patla (p=0x8 \"gizli\") at crash.c:3\n#1  0x0001 in main (c=1) at crash.c:4\n#2  0x0002 in ?? () from /usr/lib/libc.so.6\n";
        assert_eq!(parse_gdb(bt), vec!["#0 patla (crash.c:3)", "#1 main (crash.c:4)", "#2 ?? (/usr/lib/libc.so.6)"]);
        assert!(parse_gdb("").is_empty());
    }
}
