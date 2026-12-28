use crate::director::guard::{enforce_action_guard, verify_freeze_target_safe};
use crate::director::input::ActionReceipt;
use crate::eyes::compositor::{
    capture_desktop_state, hypr_dispatch, hypr_dispatch_cmd, normalize_window_address, HyprDispatch, wait_for_compositor_event,
};
use crate::eyes::process_xray::collect_app_cluster;
use crate::eyes::vision::runtime_dir;
use anyhow::{anyhow, Context, Result};
use std::fs::OpenOptions;
use std::io::Write;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

/// Pencerenin (çıkış, çalışma alanı) konumu.
fn window_place(addr: &str) -> Option<(i64, i64)> {
    capture_desktop_state()
        .ok()?
        .windows
        .into_iter()
        .find(|w| w.address == addr)
        .map(|w| (w.monitor, w.workspace_id))
}

/// Pencere ve çalışma alanı yönetimi (Hyprland IPC).
pub fn manage_window(action: &str, target: Option<&str>, arg: Option<&str>) -> Result<ActionReceipt> {
    // `workspace` hedefi pencere değil çalışma alanı adıdır; odaktaki korumalı pencereye girdi de gitmez.
    let workspace = action.eq_ignore_ascii_case("workspace");
    enforce_action_guard(target.filter(|_| !workspace), workspace)?;

    let dispatch_cmd: HyprDispatch = match action.to_ascii_lowercase().as_str() {
        "focus" => {
            let addr = normalize_window_address(
                target.ok_or_else(|| anyhow!("focus için pencere adresi gerekli"))?,
            );
            HyprDispatch::FocusWindow(addr)
        }
        "close" => {
            let addr = normalize_window_address(
                target.ok_or_else(|| anyhow!("close için pencere adresi gerekli"))?,
            );
            HyprDispatch::CloseWindow(addr)
        }
        "workspace" => {
            let ws = target
                .or(arg)
                .ok_or_else(|| anyhow!("workspace numarası/adı gerekli"))?;
            HyprDispatch::FocusWorkspace(ws.to_string())
        }
        "movetoworkspace" => {
            let addr = normalize_window_address(
                target.ok_or_else(|| anyhow!("pencere adresi gerekli"))?,
            );
            let ws = arg.ok_or_else(|| anyhow!("hedef workspace gerekli"))?;
            HyprDispatch::MoveToWorkspaceSilent { workspace: ws.to_string(), address: addr }
        }
        "fullscreen" => {
            // `--arg`: on|fullscreen (varsayılan) | max|maximized | off|unset | toggle.
            // Hedef verilip `--arg` verilmezse kur; hiçbiri yoksa eski davranış (aktifte geçiş).
            let mode = arg.map(|a| a.trim().to_ascii_lowercase());
            let (maximized, state) = match mode.as_deref() {
                None => (false, target.map(|_| true)),
                Some("on" | "1" | "set" | "fullscreen") => (false, Some(true)),
                Some("max" | "maximize" | "maximized") => (true, Some(true)),
                Some("off" | "0" | "unset") => (false, Some(false)),
                Some("toggle") => (false, None),
                Some(other) => {
                    return Err(anyhow!(
                        "fullscreen için geçersiz --arg `{}` (on | max | off | toggle)",
                        other
                    ))
                }
            };
            HyprDispatch::Fullscreen { maximized, state, window: target.map(normalize_window_address) }
        }
        "float" => {
            if let Some(t) = target {
                HyprDispatch::ToggleFloat(Some(normalize_window_address(t)))
            } else {
                HyprDispatch::ToggleFloat(None)
            }
        }
        "move" | "resize" => {
            let is_move = action.eq_ignore_ascii_case("move");
            // `--arg` koordinatı taşır; `--window` hedef pencereyi seçer. Yalnız tek değer varsa o koordinattır.
            let (coords, win_addr) = match (arg, target) {
                (Some(a), Some(t)) => (a.to_string(), Some(normalize_window_address(t))),
                (Some(a), None) => (a.to_string(), None),
                (None, Some(t)) => (t.to_string(), None),
                (None, None) => {
                    return Err(anyhow!(
                        "{} için `{}` gerekli",
                        action,
                        if is_move { "X Y koordinatı" } else { "W H boyutu" }
                    ))
                }
            };
            // Hedef verilmediyse aktif pencerenin adresini çöz ki öncesi/sonrası çıkış doğrulanabilsin.
            let win_addr = win_addr.or_else(|| {
                capture_desktop_state()
                    .ok()
                    .and_then(|d| d.windows.into_iter().find(|w| w.focused).map(|w| w.address))
            });
            let before = win_addr.as_ref().and_then(|a| window_place(a));
            let d = if is_move {
                HyprDispatch::MoveExact { coords, window: win_addr.clone() }
            } else {
                HyprDispatch::ResizeExact { coords, window: win_addr.clone() }
            };
            hypr_dispatch_cmd(&d)?;
            // Pencere başka çıkışa/çalışma alanına kaymışsa geri al (kullanıcının ekranına taşmasın).
            if let (Some(addr), Some((mon0, ws0))) = (win_addr, before) {
                thread::sleep(Duration::from_millis(60));
                if let Some((mon1, _)) = window_place(&addr) {
                    if mon1 != mon0 && !is_move {
                        let _ = hypr_dispatch_cmd(&HyprDispatch::MoveToWorkspaceSilent {
                            workspace: ws0.to_string(),
                            address: addr.clone(),
                        });
                        return Err(anyhow!(
                            "resize pencereyi çıkış {} -> {} taşıdı; çalışma alanı {} geri yüklendi",
                            mon0, mon1, ws0
                        ));
                    }
                }
            }
            return Ok(ActionReceipt {
                ok: true,
                action: format!("window_{}", action.to_ascii_lowercase()),
                target: target.unwrap_or("active").to_string(),
                coordinates: None,
                details: format!("Hyprland dispatch çalıştırıldı: `{}`", d.lua()),
                verification: None,
            });
        }
        other => return Err(anyhow!("Bilinmeyen pencere aksiyonu: {}", other)),
    };

    hypr_dispatch_cmd(&dispatch_cmd)?;
    if action.eq_ignore_ascii_case("close") {
        if let Some(addr) = target {
            let clean = addr.trim_start_matches("0x");
            let _ = wait_for_compositor_event("closewindow", Some(clean), 800);
        }
    }

    Ok(ActionReceipt {
        ok: true,
        action: format!("window_{}", action),
        target: target.unwrap_or("active").to_string(),
        coordinates: None,
        details: format!("Hyprland dispatch çalıştırıldı: `{}`", dispatch_cmd.lua()),
        verification: None,
    })
}

/// Electron ve Chromium arayüz ağacını ancak bu bayrakla açar; bayraksız yalnız pencere görünür.
const A11Y_FLAG: &str = "--force-renderer-accessibility";

/// Chromium tabanlı uygulamaya erişilebilirlik bayrağını ekler; diğer komutlar aynen döner.
pub fn with_accessibility(cmd: &[String]) -> Vec<String> {
    let mut out = cmd.to_vec();
    // `--` sonrası bayrak değil dosya adıdır.
    let skip = cmd.iter().any(|a| a == "--" || a.starts_with(A11Y_FLAG));
    if !skip && cmd.first().and_then(|p| find_program(p)).map_or(false, |p| is_chromium_based(&p)) {
        out.push(A11Y_FLAG.into());
    }
    out
}

fn find_program(name: &str) -> Option<std::path::PathBuf> {
    if name.contains('/') {
        return Some(name.into());
    }
    let path = std::env::var_os("PATH")?;
    let found = std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file());
    found
}

fn is_chromium_based(program: &std::path::Path) -> bool {
    use std::io::Read;
    let Ok(real) = program.canonicalize() else { return false };
    if beside_chromium_pak(&real) {
        return true;
    }
    // Dağıtımlar küçük bir kabuk betiği kurar: `exec electron43 /usr/lib/uygulama/app.asar "$@"`.
    let mut head = Vec::new();
    let read = std::fs::File::open(&real).and_then(|f| f.take(16 * 1024).read_to_end(&mut head));
    read.is_ok() && head.starts_with(b"#!") && script_runs_electron(&String::from_utf8_lossy(&head))
}

/// Chromium'un kaynak paketi ikilinin yanında durur.
fn beside_chromium_pak(program: &std::path::Path) -> bool {
    program.parent().map_or(false, |d| d.join("chrome_100_percent.pak").is_file())
}

/// Betik argümanlarını Electron'a aktarıyor mu (aktarmıyorsa bayrak eklemenin anlamı yok).
fn script_runs_electron(text: &str) -> bool {
    text.lines().map(str::trim).filter(|l| !l.starts_with('#')).any(|l| {
        l.contains("$@")
            && (l.split_whitespace().any(|w| w.starts_with('/') && beside_chromium_pak(w.trim_matches('"').as_ref()))
                || l.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '/'))
                .any(|w| w.strip_prefix("electron").map_or(false, |v| v.chars().all(|c| c.is_ascii_digit()))))
    })
}

/// Uygulamayı başlatır, `stdout/stderr` çıktısını PC-Eye log dosyasına bağlar ve yeni pencere açılana kadar bekler.
pub fn launch_application(
    cmd_args: &[String],
    workspace: Option<&str>,
    wait_window_ms: u64,
) -> Result<ActionReceipt> {
    if cmd_args.is_empty() {
        return Err(anyhow!("Başlatılacak komut boş olamaz"));
    }
    let cmd_args = &with_accessibility(cmd_args)[..];

    let before = capture_desktop_state()?;
    let existing_addrs: std::collections::HashSet<String> =
        before.windows.into_iter().map(|w| w.address).collect();

    let log_dir = runtime_dir().join("app_logs");
    let _ = std::fs::create_dir_all(&log_dir);
    let app_name = cmd_args[0]
        .rsplit('/')
        .next()
        .unwrap_or("app")
        .replace(|c: char| !c.is_ascii_alphanumeric(), "_");
    let log_file_path = log_dir.join(format!("{}.log", app_name));

    let stdout_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file_path)?;
    let stderr_file = stdout_file.try_clone()?;

    let mut command = Command::new(&cmd_args[0]);
    if cmd_args.len() > 1 {
        command.args(&cmd_args[1..]);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    crate::director::cancel::check()?;
    let mut child = command
        .spawn()
        .with_context(|| format!("Uygulama başlatılamadı: {:?}", cmd_args))?;
    let spawned_pid = child.id() as i32;
    // Çocuk hiç beklenmezse uygulama çıkınca zombi kalır (daemon/MCP uzun yaşar): ayrık iş parçacığı
    // çıkış durumunu toplar, başlatma akışını bloklamaz.
    thread::spawn(move || {
        let _ = child.wait();
    });

    if wait_window_ms > 0 {
        let _ = wait_for_compositor_event("openwindow", None, wait_window_ms);
    }

    let after = capture_desktop_state()?;
    let new_win = after
        .windows
        .iter()
        .find(|w| !existing_addrs.contains(&w.address))
        .cloned();

    if let (Some(ws), Some(win)) = (workspace, new_win.as_ref()) {
        let _ = hypr_dispatch_cmd(&HyprDispatch::MoveToWorkspaceSilent {
            workspace: ws.to_string(),
            address: win.address.clone(),
        });
    }

    let target_desc = if let Some(w) = new_win {
        format!("address={} pid={} title={}", w.address, w.pid, w.title)
    } else {
        format!("pid={} (pencere henüz açılmadı)", spawned_pid)
    };

    Ok(ActionReceipt {
        ok: true,
        action: "launch".to_string(),
        target: target_desc,
        coordinates: None,
        details: format!(
            "Komut başlatıldı (`{}`), stdout/stderr logu: {}",
            cmd_args.join(" "),
            log_file_path.display()
        ),
        verification: None,
    })
}

/// K5 Kuralı: Watchdog korumalı ve Denylist denetimli süreç dondurma (`SIGSTOP` + otomatik `SIGCONT`).
pub fn freeze_process_safe(pid: i32, max_freeze_ms: u64) -> Result<ActionReceipt> {
    let clamped_ms = max_freeze_ms.clamp(10, 5000);
    let (members, _) = collect_app_cluster(pid)?;
    for m in &members {
        verify_freeze_target_safe(m.pid, &format!("{} {}", m.name, m.cmdline))?;
    }

    unsafe {
        if libc::kill(pid, libc::SIGSTOP) != 0 {
            return Err(anyhow!("PID {} için SIGSTOP gönderilemedi", pid));
        }
    }

    // K5 Kuralı: Masaüstünün asla kilitli kalmaması için arka planda bağımsız bir Watchdog başlat
    let watchdog = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "sleep {:.3} && kill -CONT {} 2>/dev/null || true",
            (clamped_ms as f64) / 1000.0,
            pid
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    // Watchdog başlamazsa hedef SIGSTOP'ta kalırdı: beklemeden SIGCONT gönderip hata dön.
    if let Err(e) = watchdog {
        unsafe { libc::kill(pid, libc::SIGCONT) };
        return Err(anyhow!("Watchdog başlatılamadı ({}): PID {} hemen çözüldü", e, pid));
    }

    Ok(ActionReceipt {
        ok: true,
        action: "freeze_process".to_string(),
        target: format!("PID {}", pid),
        coordinates: None,
        details: format!(
            "PID {} donduruldu (SIGSTOP). Watchdog en geç {} ms sonra otomatik SIGCONT gönderecek.",
            pid, clamped_ms
        ),
        verification: None,
    })
}

/// Dondurulmuş süreci anında çözer (`SIGCONT`).
pub fn thaw_process(pid: i32) -> Result<ActionReceipt> {
    unsafe {
        if libc::kill(pid, libc::SIGCONT) != 0 {
            return Err(anyhow!("PID {} için SIGCONT gönderilemedi", pid));
        }
    }
    Ok(ActionReceipt {
        ok: true,
        action: "thaw_process".to_string(),
        target: format!("PID {}", pid),
        coordinates: None,
        details: format!("PID {} çözüldü (SIGCONT)", pid),
        verification: None,
    })
}

/// Zengin Çok-Formatlı Pano Gözlemi (`MIME` türleri, metin, tarayıcı `source_url`, görsel varlığı ve `cliphist` geçmişi).
pub fn inspect_clipboard_rich() -> Result<crate::protocol::types::ClipboardReport> {
    let ts = crate::daemon::ring_buffer::now_ms();
    let types_out = Command::new("wl-paste").arg("--list-types").output().ok();
    let mime_types: Vec<String> = types_out
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let has_image = mime_types.iter().any(|m| m.starts_with("image/"));

    let source_url = if mime_types.iter().any(|m| m == "chromium/x-source-url") {
        Command::new("wl-paste")
            .args(["--no-newline", "--type", "chromium/x-source-url"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    let current_text = if mime_types
        .iter()
        .any(|m| m.starts_with("text/plain") || m == "UTF8_STRING" || m == "TEXT")
    {
        Command::new("wl-paste")
            .arg("--no-newline")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
    } else {
        None
    };

    let mut history = Vec::new();
    // cliphist veritabanı kullanıcının panosudur; ajan oturumu onu göremez.
    if crate::session::active_name().is_some() {
        // geçmiş boş kalır
    } else if let Ok(ch_out) = Command::new("cliphist").arg("list").output() {
        if ch_out.status.success() {
            let stdout = String::from_utf8_lossy(&ch_out.stdout);
            for line in stdout.lines().take(15) {
                if let Some((id, preview)) = line.split_once('\t') {
                    let prev_trim = preview.trim().to_string();
                    let is_binary = prev_trim.starts_with("[[ binary data");
                    history.push(crate::protocol::types::ClipboardHistoryItem {
                        id: id.trim().to_string(),
                        preview: prev_trim,
                        is_binary,
                    });
                }
            }
        }
    }

    Ok(crate::protocol::types::ClipboardReport {
        timestamp_ms: ts,
        mime_types,
        current_text,
        source_url,
        has_image,
        history,
    })
}

/// `wl-copy` varsayılan olarak arka plana çatallanır: ebeveyn süreç kurulum hatasında sıfırdan farklı
/// kodla çıkar. Çıkışı en çok 2 sn bekle; süre dolarsa pano sahipliği sürüyordur, hata sayılmaz.
fn wait_clipboard_writer(child: &mut std::process::Child) -> Result<()> {
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        match child.try_wait()? {
            Some(status) if status.success() => return Ok(()),
            Some(status) => return Err(anyhow!("wl-copy panoya yazamadı: {}", status)),
            None => thread::sleep(Duration::from_millis(20)),
        }
    }
    Ok(())
}

/// Zengin pano kontrolü: metin yazma, görsel/dosya (`image/png` veya `text/uri-list`) kopyalama, `cliphist` ID geri yükleme veya zengin okuma.
pub fn clipboard_action_ext(
    write_text: Option<&str>,
    file_path: Option<&str>,
    restore_id: Option<&str>,
) -> Result<serde_json::Value> {
    crate::director::cancel::check()?;
    if let Some(id) = restore_id {
        if crate::session::active_name().is_some() {
            return Err(anyhow!("pano geçmişi kullanıcıya aittir; ajan oturumunda geri yüklenemez"));
        }
        let dec = Command::new("cliphist")
            .args(["decode", id.trim()])
            .output()
            .context("cliphist decode çalıştırılamadı")?;
        if !dec.status.success() {
            return Err(anyhow!("cliphist ID bulunamadı: {}", id));
        }
        let mut child = Command::new("wl-copy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(&dec.stdout)?;
        }
        wait_clipboard_writer(&mut child)?;
        return Ok(serde_json::to_value(ActionReceipt {
            ok: true,
            action: "clipboard_restore".to_string(),
            target: format!("cliphist:{}", id),
            coordinates: None,
            details: format!("cliphist #{} öğesi panoya geri yüklendi", id),
            verification: None,
        })?);
    }

    if let Some(fp) = file_path {
        let path = std::path::Path::new(fp);
        if !path.exists() {
            return Err(anyhow!("Panoya kopyalanacak dosya bulunamadı: {}", fp));
        }
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let ext = abs
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if ext == "png" || ext == "jpg" || ext == "jpeg" || ext == "webp" {
            let mime = if ext == "png" {
                "image/png"
            } else if ext == "webp" {
                "image/webp"
            } else {
                "image/jpeg"
            };
            let bytes = std::fs::read(&abs)?;
            let mut child = Command::new("wl-copy")
                .args(["--type", mime])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(&bytes)?;
            }
            wait_clipboard_writer(&mut child)?;
            return Ok(serde_json::to_value(ActionReceipt {
                ok: true,
                action: "clipboard_copy_image".to_string(),
                target: abs.to_string_lossy().to_string(),
                coordinates: None,
                details: format!("Görsel ({}, {} bayt) panoya kopyalandı", mime, bytes.len()),
                verification: None,
            })?);
        } else {
            let uri = format!("file://{}\r\n", abs.to_string_lossy());
            let mut child = Command::new("wl-copy")
                .args(["--type", "text/uri-list"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(uri.as_bytes())?;
            }
            wait_clipboard_writer(&mut child)?;
            return Ok(serde_json::to_value(ActionReceipt {
                ok: true,
                action: "clipboard_copy_file_uri".to_string(),
                target: abs.to_string_lossy().to_string(),
                coordinates: None,
                details: format!("Dosya URI (`text/uri-list`) panoya kopyalandı: {}", uri.trim()),
                verification: None,
            })?);
        }
    }

    if let Some(txt) = write_text {
        let rec = clipboard_action(Some(txt))?;
        return Ok(serde_json::to_value(rec)?);
    }

    let rep = inspect_clipboard_rich()?;
    Ok(serde_json::to_value(rep)?)
}

/// Wayland panosunu (`wl-paste` / `wl-copy`) okur veya yazar.
pub fn clipboard_action(write_text: Option<&str>) -> Result<ActionReceipt> {
    if let Some(txt) = write_text {
        let mut child = Command::new("wl-copy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("wl-copy başlatılamadı")?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(txt.as_bytes())?;
        }
        wait_clipboard_writer(&mut child)?;
        Ok(ActionReceipt {
            ok: true,
            action: "clipboard_write".to_string(),
            target: "wayland_clipboard".to_string(),
            coordinates: None,
            details: format!("Panoya {} bayt yazıldı", txt.len()),
            verification: None,
        })
    } else {
        let rep = inspect_clipboard_rich()?;
        Ok(ActionReceipt {
            ok: true,
            action: "clipboard_read".to_string(),
            target: "wayland_clipboard".to_string(),
            coordinates: None,
            details: serde_json::to_string(&rep).unwrap_or_default(),
            verification: None,
        })
    }
}

/// Kullanıcının Hyprland yapılandırmasındaki bir kısayolu (`SUPER+Return`, `SUPER+D` vb.) doğrudan çalıştırır.
pub fn trigger_hyprland_bind(combo: &str) -> Result<ActionReceipt> {
    enforce_action_guard(None, false)?;
    let binds = crate::eyes::compositor::list_hyprland_binds()?;
    let target = binds
        .into_iter()
        .find(|b| b.combo.eq_ignore_ascii_case(combo.trim()))
        .ok_or_else(|| anyhow!("Hyprland kısayolu bulunamadı: `{}`", combo))?;

    if target.dispatcher.eq_ignore_ascii_case("lua") {
        return Err(anyhow!(
            "`{}` kısayolu anonim bir Lua kapanışıdır (hyprland.lua), IPC üzerinden tetiklenemez",
            combo
        ));
    }

    let dispatch_str = if target.arg.is_empty() {
        target.dispatcher.clone()
    } else {
        format!("{} {}", target.dispatcher, target.arg)
    };
    hypr_dispatch(&dispatch_str)?;

    Ok(ActionReceipt {
        ok: true,
        action: "use_bind".to_string(),
        target: target.combo,
        coordinates: None,
        details: format!("Hyprland kısayolu çalıştırıldı: `dispatch {}`", dispatch_str),
        verification: None,
    })
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn electron_wrappers_are_recognised() {
        assert!(script_runs_electron("#!/bin/bash\nexec electron43 /usr/lib/obsidian/app.asar $F \"$@\""));
        assert!(script_runs_electron("exec /usr/lib/electron39/electron /x \"$@\""));
        assert!(!script_runs_electron("# electron \"$@\"\nexec kate \"$@\""));
        assert!(!script_runs_electron("exec electron-builder-kontrol \"$@\""));
        assert!(!script_runs_electron("exec electron43 /x"));
        let kate = vec!["sh".to_string(), "x".to_string()];
        assert_eq!(with_accessibility(&kate), kate);
    }
}
