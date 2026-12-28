//! Kullanıcının ajan üzerindeki denetimi: acil durdurma, salt okunur kip, uygulama kapsamı, geri
//! alınamaz eylemde onay ve eylem günlüğü.
//!
//! Hepsi sunucuyu başlatan kullanıcının elindedir (ortam değişkeni, `pc-eye mcp` bayrağı ya da
//! `pc-eye stop`); hiçbiri ajanın JSON argümanıyla açılıp kapanmaz.

use crate::eyes::fold;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const READ_ONLY_VAR: &str = "PC_EYE_READ_ONLY";
const SCOPE_VAR: &str = "PC_EYE_SCOPE";
const CONFIRM_VAR: &str = "PC_EYE_CONFIRM";
const LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;
const CONFIRM_WAIT_MS: u64 = 30_000;

fn flag(var: &str) -> bool {
    std::env::var(var).map_or(false, |v| !matches!(v.trim(), "" | "0" | "false"))
}

pub fn read_only() -> bool {
    flag(READ_ONLY_VAR)
}

/// `pc-eye mcp` bayrakları; ortam değişkenleri aynı işi görür.
pub fn configure(read_only: bool, scope: Option<&str>, confirm: bool) {
    if read_only {
        std::env::set_var(READ_ONLY_VAR, "1");
    }
    if let Some(s) = scope {
        std::env::set_var(SCOPE_VAR, s);
    }
    if confirm {
        std::env::set_var(CONFIRM_VAR, "1");
    }
}

// ---- Durdurma ----

fn base_dir() -> PathBuf {
    PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into())).join("pc-eye")
}

fn stop_file(session: Option<&str>) -> PathBuf {
    match session {
        Some(name) => base_dir().join("sessions").join(name).join("stop"),
        None => base_dir().join("stop"),
    }
}

/// `session` verilmezse bütün ajanlar durur (kullanıcının masaüstü ve tüm oturumlar).
pub fn stop(session: Option<&str>) -> Result<()> {
    session.map_or(Ok(()), crate::session::check_name)?;
    let path = stop_file(session);
    if let Some(dir) = path.parent() {
        if session.is_some() && !dir.is_dir() {
            return Err(anyhow!("ajan oturumu yok: {}", session.unwrap_or_default()));
        }
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, b"")?;
    Ok(())
}

pub fn resume(session: Option<&str>) -> Result<()> {
    session.map_or(Ok(()), crate::session::check_name)?;
    match std::fs::remove_file(stop_file(session)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

pub fn is_stopped(session: Option<&str>) -> bool {
    stop_file(None).exists() || session.map_or(false, |s| stop_file(Some(s)).exists())
}

/// Her girdiden hemen önce (`cancel::check`): durdurma en geç bir sonraki tuşta etkili olur.
pub fn check_input() -> Result<()> {
    if is_stopped(crate::session::active_name().as_deref()) {
        return Err(anyhow!(
            "USER_STOPPED: kullanıcı ajanı durdurdu. Yeniden deneme ve başka yol arama; kullanıcıya sor (`pc-eye resume` devam ettirir)"
        ));
    }
    if read_only() {
        return Err(anyhow!("READ_ONLY: pc-eye salt okunur kipte, girdi gönderilmez"));
    }
    Ok(())
}

// ---- Kapsam ----

fn scope() -> Option<Vec<String>> {
    let raw = std::env::var(SCOPE_VAR).ok()?;
    // Ayarlı ama boş kapsam "her şey" değil "hiçbir şey" demektir.
    Some(raw.split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect())
}

/// Sınıf adı tam eşleşir ya da ters alan adının son parçasıdır (`kate` = `org.kde.kate`).
fn class_in(scope: &[String], class: &str) -> bool {
    let class = class.to_lowercase();
    let last = class.rsplit('.').next().unwrap_or_default();
    scope.iter().any(|s| *s == class || s == last)
}

pub fn check_class(class: &str) -> Result<()> {
    match scope() {
        Some(s) if !class_in(&s, class) => Err(anyhow!(
            "OUT_OF_SCOPE: `{}` bu ajanın kapsamında değil (izinli: {})",
            class,
            s.join(", ")
        )),
        _ => Ok(()),
    }
}

pub fn scoped() -> bool {
    scope().is_some()
}

/// Kapsam varken anlamı pencereyle sınırlanamayan araçlar kapalıdır.
const SCOPED_TOOLS: &[&str] = &[
    "pc_eye_snapshot",
    "pc_eye_run",
    "pc_eye_click_ui",
    "pc_eye_input",
    "pc_eye_ui",
    "pc_eye_vision",
    "pc_eye_wait",
    "pc_eye_window",
    "pc_eye_launch",
    "pc_eye_browser",
];

const BROWSER_READS: &[&str] =
    &["snapshot", "text", "tabs", "status", "wait", "console", "network", "rect", "ping", "version", "ver", "dialogs"];

/// Çağrı bir şeyi değiştirir mi. Bilinmeyen araç ve işlem değiştirir sayılır.
pub fn mutates(tool: &str, args: &Value) -> bool {
    let op = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or_default();
    match tool {
        "pc_eye_snapshot" | "pc_eye_ui" | "pc_eye_processes" | "pc_eye_xray" | "pc_eye_logs" | "pc_eye_context"
        | "pc_eye_wait" | "pc_eye_events" => false,
        "pc_eye_vision" => args.get("out").map_or(false, |v| !v.is_null()),
        "pc_eye_audio" => args.get("op").map_or(false, |v| !v.is_null()),
        "pc_eye_display" => !matches!(op("action"), "" | "list"),
        // `dialogs` ilke değiştirebilir (accept/text); yalnız okuma biçimi serbest.
        "pc_eye_browser" => {
            !BROWSER_READS.contains(&op("op"))
                || (op("op") == "dialogs" && ["accept", "text"].iter().any(|k| args.get(*k).is_some()))
        }
        "pc_eye_director" => match op("op") {
            "binds" => false,
            "" | "clipboard" => ["text", "file", "restore_id"].iter().any(|k| args.get(*k).map_or(false, |v| !v.is_null())),
            _ => true,
        },
        _ => true,
    }
}

/// Bu kipte listelenecek araç mı (salt okunurda yalnız değiştirenler gizlenir).
pub fn tool_visible(tool: &str) -> bool {
    let never_reads = matches!(tool, "pc_eye_run" | "pc_eye_click_ui" | "pc_eye_input" | "pc_eye_window" | "pc_eye_launch");
    !(read_only() && never_reads) && (!scoped() || SCOPED_TOOLS.contains(&tool))
}

/// MCP çağrısının kapısı: durdurma, salt okunur kip ve kapsam.
pub fn check_tool(tool: &str, args: &Value) -> Result<()> {
    if mutates(tool, args) {
        check_input()?;
    }
    if !scoped() {
        return Ok(());
    }
    if !SCOPED_TOOLS.contains(&tool) {
        return Err(anyhow!("OUT_OF_SCOPE: `{}` kapsam sınırlıyken kapalı", tool));
    }
    match tool {
        "pc_eye_browser" => {
            check_class(&crate::browser::target_class(args["op"].as_str().unwrap_or_default(), args)?)
        }
        "pc_eye_launch" => {
            let program = args["command"][0].as_str().unwrap_or_default();
            check_class(program.rsplit('/').next().unwrap_or_default())
        }
        _ => {
            if tool == "pc_eye_window" && args["action"].as_str().map_or(false, |a| a.eq_ignore_ascii_case("workspace")) {
                return Err(anyhow!("OUT_OF_SCOPE: çalışma alanı değiştirme kapsam sınırlıyken kapalı"));
            }
            check_window(args.get("window").and_then(Value::as_str))
        }
    }
}

/// Hedef (yoksa odaktaki) pencere kapsamda mı; okuma araçları koruma katmanından geçmez.
fn check_window(target: Option<&str>) -> Result<()> {
    let desktop = crate::eyes::compositor::capture_desktop_state()?;
    let address = match target {
        Some(t) => crate::eyes::compositor::resolve_window_ref(t, &desktop.windows)?,
        None => desktop
            .active_window_address
            .clone()
            .ok_or_else(|| anyhow!("OUT_OF_SCOPE: odakta pencere yok; kapsamdaki pencereyi `window` ile belirt"))?,
    };
    let win = desktop.windows.iter().find(|w| w.address == address);
    check_class(win.map(|w| w.class.as_str()).unwrap_or_default())
}

// ---- Onay ----

/// Geri alınamaz sayılan sözcükler (`fold` biçiminde). Sözcük başı eşleşir: "silinsin", "deleting".
const IRREVERSIBLE: &[&str] = &[
    "sil", "kaldir", "gonder", "satin", "ode", "odeme", "siparis", "yayinla", "paylas", "onayla", "havale", "bicimlendir",
    "delete", "remove", "send", "buy", "pay", "payment", "purchase", "checkout", "order", "publish", "post", "share",
    "transfer", "erase", "format", "uninstall", "discard",
];

pub fn confirm_enabled() -> bool {
    flag(CONFIRM_VAR)
}

fn plain(s: &str) -> String {
    fold(s)
        .chars()
        .map(|c| match c {
            'ö' => 'o',
            'ü' => 'u',
            'ş' => 's',
            'ç' => 'c',
            'ğ' => 'g',
            c => c,
        })
        .collect()
}

/// Kısa köklerin çekimleri tek tek sayılır: "silgi", "payda", "ödev", "postala" eşleşmesin.
const SHORT_FORMS: &[&str] = &[
    "silin", "silme", "siliyor", "sildi", "silip", "silel", "silece", "odeyi", "odeye", "odeni", "odendi", "odeniyor",
    "sending", "sends", "posting", "posts", "buying", "paying", "pays",
];

/// Etiketteki geri alınamaz sözcük (`plain` biçiminde).
fn irreversible(label: &str) -> Option<String> {
    plain(label)
        .split(|c: char| !c.is_alphanumeric())
        .find(|word| {
            IRREVERSIBLE.iter().any(|w| word == w || (w.len() > 4 && word.starts_with(w)))
                || SHORT_FORMS.iter().any(|p| word.starts_with(p))
        })
        .map(str::to_string)
}

/// Bildirimde gösterilecek etiket: boşlukla uzatılan ya da kırpılan metin tehlikeli sözcüğü saklayamaz.
fn shown_label(label: &str, word: &str) -> String {
    let flat = label.split(|c: char| c.is_whitespace() || c.is_control()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= 80 {
        return flat;
    }
    format!("{}… (içinde “{}” geçiyor)", flat.chars().take(80).collect::<String>(), word.chars().take(30).collect::<String>())
}

/// `--confirm` açıkken geri alınamaz görünen düğmeye basmadan önce kullanıcıya bildirimle sorulur.
/// Yanıt yoksa ya da bildirim gösterilemiyorsa reddedilir. Yalnız adı bilinen hedefleri kapsar:
/// çıplak koordinat tıklaması ve Enter adsızdır.
pub fn confirm(label: &str) -> Result<()> {
    if !confirm_enabled() {
        return Ok(());
    }
    let Some(word) = irreversible(label) else { return Ok(()) };
    let shown = shown_label(label, &word);
    let refused = |why: &str| anyhow!("CONFIRM_REFUSED: `{}` için kullanıcı onayı alınamadı ({}). Yeniden deneme, kullanıcıya sor", shown, why);
    let mut child = std::process::Command::new("notify-send")
        .args(["-u", "critical", "-a", "pc-eye", "-t", &CONFIRM_WAIT_MS.to_string(), "--wait"])
        .args(["-A", "izin=İzin ver", "-A", "ret=Reddet"])
        .arg("--")
        .arg("Ajan geri alınamaz bir eylem istiyor")
        .arg(shown.replace('&', "&amp;").replace('<', "&lt;"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| refused("notify-send yok"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(CONFIRM_WAIT_MS);
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if std::time::Instant::now() >= deadline || crate::director::cancel::check().is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(refused("yanıt gelmedi"));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let mut answer = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = std::io::Read::read_to_string(&mut out, &mut answer);
    }
    if answer.trim() == "izin" {
        Ok(())
    } else {
        Err(refused("reddedildi"))
    }
}

// ---- Eylem günlüğü ----

pub fn log_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("pc-eye").join("actions.jsonl"))
}

const SECRET: &[&str] = &["text", "set_text", "dialog_text", "code", "value", "data", "type", "args"];

/// Yazılan metin, kod ve değerler uzunluklarıyla değişir; hedef adları ve tuşlar kalır.
pub fn mask(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| {
                    let m = match x {
                        Value::String(s) if k == "url" => json!(crate::browser::mask_url(s)),
                        Value::Null | Value::Bool(_) => x.clone(),
                        _ if SECRET.contains(&k.as_str()) => {
                            let n = x.as_str().map_or_else(|| x.to_string().chars().count(), |s| s.chars().count());
                            json!(format!("‹{} karakter›", n))
                        }
                        _ => mask(x),
                    };
                    (k.clone(), m)
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(mask).collect()),
        other => other.clone(),
    }
}

/// Bir MCP çağrısını günlüğe ekler. Yazılamazsa çağrı etkilenmez.
pub fn record(tool: &str, args: &Value, ms: u64, error: Option<&str>) {
    let Some(path) = log_path() else { return };
    let mut line = json!({
        "ts": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
        "pid": std::process::id(),
        "session": crate::session::active_name(),
        "tool": tool,
        "write": mutates(tool, args),
        "args": mask(args),
        "ms": ms,
        "ok": error.is_none(),
    });
    if let Some(e) = error {
        line["error"] = json!(scrub(e, args).chars().take(300).collect::<String>());
    }
    let _ = append(&path, &line.to_string());
}

/// Hata iletisi yazılan metni yineleyebilir: argümandaki gizli dizgiler iletiden çıkarılır.
fn scrub(message: &str, args: &Value) -> String {
    fn collect(v: &Value, secret: bool, out: &mut Vec<String>) {
        match v {
            Value::Object(o) => o.iter().for_each(|(k, x)| match x {
                Value::String(u) if k == "url" => {
                    out.push(u.clone());
                    out.extend(u.split(['?', '&', '#']).skip(1).filter_map(|p| p.split_once('=')).map(|(_, v)| v.to_string()));
                }
                _ => collect(x, secret || SECRET.contains(&k.as_str()), out),
            }),
            Value::Array(a) => a.iter().for_each(|x| collect(x, secret, out)),
            Value::String(s) if secret => out.push(s.clone()),
            Value::Number(n) if secret => out.push(n.to_string()),
            _ => {}
        }
    }
    let mut secrets = Vec::new();
    collect(args, false, &mut secrets);
    // Bir iki karakterlik parçalar her yerde geçer; iletiyi okunmaz yapardı.
    secrets.retain(|s| s.chars().count() > 2);
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    secrets.iter().fold(message.to_string(), |m, s| m.replace(s.as_str(), "‹gizli›"))
}

fn append(path: &std::path::Path, line: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    // Döndürme kilitli: iki sunucu aynı anda döndürürse ikincisi yeni dosyayı eskisinin üstüne taşırdı.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.with_extension("jsonl.lock"))?;
    if unsafe { libc::flock(std::os::unix::io::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if path.metadata().map_or(false, |m| m.len() > LOG_MAX_BYTES) {
        std::fs::rename(path, path.with_extension("jsonl.1"))?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    // Tek yazma: aynı anda yazan sunucuların satırları karışmaz.
    f.write_all(format!("{}\n", line).as_bytes())
}

/// Son `n` kayıt, eskiden yeniye.
pub fn recent(n: usize, session: Option<&str>) -> Vec<Value> {
    let Some(path) = log_path() else { return Vec::new() };
    let mut text = std::fs::read_to_string(path.with_extension("jsonl.1")).unwrap_or_default();
    text.push_str(&std::fs::read_to_string(&path).unwrap_or_default());
    let mut out: Vec<Value> = text
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| session.map_or(true, |s| v["session"].as_str() == Some(s)))
        .take(n)
        .collect();
    out.reverse();
    out
}

/// Terminal için tek satır: saat, oturum, araç, süre, sonuç, argümanlar.
pub fn format_entry(v: &Value) -> String {
    let secs = (v["ts"].as_u64().unwrap_or(0) / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&secs, &mut tm) };
    // Günlükteki adlar güvenilmeyen arayüzden gelir: uçbirim denetim karakteri basılmaz.
    let clean = |s: String| s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>();
    clean(format!(
        "{:02}-{:02} {:02}:{:02}:{:02}  {:<9} {} {:<16} {:>6} ms  {}{}",
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        v["session"].as_str().unwrap_or("masaüstü"),
        if v["ok"] == true { "✓" } else { "✗" },
        v["tool"].as_str().unwrap_or("?").trim_start_matches("pc_eye_"),
        v["ms"].as_u64().unwrap_or(0),
        v["args"],
        v["error"].as_str().map(|e| format!("  → {}", e)).unwrap_or_default()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes_are_told_apart() {
        for (t, a) in [
            ("pc_eye_snapshot", json!({})),
            ("pc_eye_browser", json!({"op": "snapshot"})),
            ("pc_eye_browser", json!({"op": "dialogs"})),
            ("pc_eye_director", json!({"op": "clipboard"})),
            ("pc_eye_display", json!({})),
            ("pc_eye_vision", json!({"window": "x"})),
        ] {
            assert!(!mutates(t, &a), "{} {}", t, a);
        }
        for (t, a) in [
            ("pc_eye_browser", json!({"op": "eval"})),
            ("pc_eye_browser", json!({})),
            ("pc_eye_browser", json!({"op": "dialogs", "accept": true})),
            ("pc_eye_director", json!({"op": "clipboard", "text": "x"})),
            ("pc_eye_director", json!({"op": "freeze"})),
            ("pc_eye_audio", json!({"op": "mute"})),
            ("pc_eye_vision", json!({"out": "/x.png"})),
            ("pc_eye_yeni", json!({})),
        ] {
            assert!(mutates(t, &a), "{} {}", t, a);
        }
    }

    #[test]
    fn scope_matches_whole_names() {
        let s = vec!["kate".to_string(), "firefox".to_string()];
        assert!(class_in(&s, "org.kde.kate"));
        assert!(class_in(&s, "Firefox"));
        assert!(!class_in(&s, "katekiller"));
        assert!(!class_in(&s, "org.kate.evil"));
        assert!(!class_in(&s, ""));
        assert!(!class_in(&[], "kate"));
    }

    #[test]
    fn irreversible_words() {
        for l in ["Sil", "Kalıcı olarak SİL", "Satın Al", "Öde", "Gönder", "Delete file", "Place order", "Siparişi onayla", "Pay now", "Sending email", "Ödeyin", "Sildi", "Buying"] {
            assert!(irreversible(l).is_some(), "{}", l);
        }
        for l in ["Silgi", "Tamam", "Ödev", "Payda", "Kaydet", "Postala defteri", "Border", ""] {
            assert!(irreversible(l).is_none(), "{}", l);
        }
        let padded = format!("Taslağı kaydet{}Tümünü sil", " ".repeat(90));
        assert_eq!(shown_label(&padded, "sil"), "Taslağı kaydet Tümünü sil");
        assert!(shown_label(&format!("{} sil", "a ".repeat(60)), "sil").contains("“sil”"));
    }

    #[test]
    fn typed_text_never_reaches_the_log() {
        let args = json!({
            "window": "Kate", "url": "https://a.b/?token=gizli-deger",
            "steps": [{"set": "Parola", "text": "gizli-deger"}, {"type": "gizli-deger"}, {"click": "Tamam"}],
            "args": {"q": "gizli-deger"}
        });
        let out = mask(&args).to_string();
        assert!(!out.contains("gizli-deger"), "{}", out);
        assert!(out.contains("Parola") && out.contains("Tamam") && out.contains("Kate"));
        assert!(!scrub("`gizli-deger` yazılamadı", &args).contains("gizli-deger"));
        for (args, secret) in [
            (json!({"args": {"q": "gizli-deger"}}), "gizli-deger"),
            (json!({"args": ["gizli-deger"]}), "gizli-deger"),
            (json!({"data": ["gizli-deger"]}), "gizli-deger"),
            (json!({"code": 482913}), "482913"),
            (json!({"url": "https://a.b/?t=gizli-deger"}), "gizli-deger"),
        ] {
            assert!(!mask(&args).to_string().contains(secret), "{}", args);
            assert!(!scrub(&format!("hata: {}", secret), &args).contains(secret), "{}", args);
        }
    }

    #[test]
    fn session_names_cannot_escape() {
        for n in ["..", "/tmp", "a/b", ""] {
            assert!(stop(Some(n)).is_err() && resume(Some(n)).is_err(), "{}", n);
        }
    }
}
