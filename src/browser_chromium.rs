//! Chromium ailesi (Chrome, Chromium, Brave) için köprü başlatıcısı.
//!
//! Firefox'taki background/content/hooks betikleri MV3 eklentisi olarak aynen yüklenir; farklar
//! `extension/chromium/` altındaki uyum katmanındadır. Markalı Chrome `--load-extension` bayrağını
//! yok saydığı için eklenti CDP `Extensions.loadUnpacked` ile kurulur. CDP yalnız anonim borudan
//! (`--remote-debugging-pipe`) konuşulur: açık TCP portu ya da soket yoktur.

use crate::browser;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// manifest.json'daki `key` alanından türeyen sabit kimlik.
const EXTENSION_ID: &str = "jkaambcoeeonobknoanjpkpnbamcicpe";
/// Otomatik seçim sırası.
const BINARIES: &[&str] = &["google-chrome-stable", "chromium", "brave"];

const MANIFEST: &str = include_str!("../extension/chromium/manifest.json");
const CHROME_SHIM_JS: &str = include_str!("../extension/chromium/chrome-shim.js");
const CONTENT_SHIM_JS: &str = include_str!("../extension/chromium/content-shim.js");
const HOOKS_HEAD_JS: &str = include_str!("../extension/chromium/hooks-head.js");
const HOOKS_TAIL_JS: &str = include_str!("../extension/chromium/hooks-tail.js");
const BACKGROUND_JS: &str = include_str!("../extension/background.js");
const CONTENT_JS: &str = include_str!("../extension/content.js");
const HOOKS_JS: &str = include_str!("../extension/hooks.js");
const FIREFOX_MANIFEST: &str = include_str!("../extension/manifest.json");

/// `browser` argümanı bir Chromium ailesi tarayıcısını mı istiyor? Yoksa/`firefox` ise `None`.
pub(crate) fn requested(args: &Value) -> Result<Option<&'static [&'static str]>> {
    let name = match args.get("browser") {
        None | Some(Value::Null) => return Ok(None),
        Some(v) => v.as_str().ok_or_else(|| anyhow!("`browser` dize olmalı"))?,
    };
    Ok(match name {
        "" | "firefox" => None,
        "chromium" => Some(BINARIES),
        "chrome" => Some(&["google-chrome-stable"]),
        "brave" => Some(&["brave"]),
        other => bail!("bilinmeyen tarayıcı: {} (firefox | chromium | chrome | brave)", other),
    })
}

/// Durdurma sırasında PID'nin hâlâ bizim tarayıcımız olduğunu doğrular.
pub(crate) fn is_chromium_comm(comm: &str) -> bool {
    matches!(comm.trim(), "chrome" | "chromium" | "brave")
}

fn find_binary(names: &[&str]) -> Result<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    names
        .iter()
        .flat_map(|n| std::env::split_paths(&path).map(move |d| d.join(n)))
        .find(|p| p.is_file())
        .ok_or_else(|| anyhow!("Chromium ailesi tarayıcı bulunamadı (arananlar: {})", names.join(", ")))
}

pub(crate) fn class_of(binary: &str) -> &'static str {
    match binary {
        "chromium" => "chromium",
        "brave" => "brave-browser",
        _ => "google-chrome",
    }
}

/// `launch` ile açılacak tarayıcının pencere sınıfı.
pub(crate) fn window_class(names: &[&str]) -> Result<String> {
    let binary = find_binary(names)?;
    Ok(class_of(&binary.file_name().unwrap_or_default().to_string_lossy()).into())
}

fn write_extension(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).context("Chromium eklenti dizini oluşturulamadı")?;
    // Sürüm tek yerden gelsin: Firefox manifest'i.
    let mut manifest: Value = serde_json::from_str(MANIFEST).context("Chromium manifest bozuk")?;
    manifest["version"] = serde_json::from_str::<Value>(FIREFOX_MANIFEST)?["version"].clone();
    let hooks = format!("{}{}{}", HOOKS_HEAD_JS, HOOKS_JS, HOOKS_TAIL_JS);
    // Chrome service worker'ı profilde önbellekte tutar; ad içerikle değişmezse güncellenen ikili eski
    // betiği çalıştırır. Bu yüzden uyum katmanı ve background tek dosya, adı içerik özetli.
    let worker = format!("{}\n{}", CHROME_SHIM_JS, BACKGROUND_JS);
    let worker_name = format!("sw-{:08x}.js", browser::crc32_ieee(worker.as_bytes()));
    manifest["background"] = json!({ "service_worker": worker_name });
    let manifest = serde_json::to_string_pretty(&manifest)?;
    for (name, body) in [
        ("manifest.json", manifest.as_str()),
        (worker_name.as_str(), worker.as_str()),
        ("content-shim.js", CONTENT_SHIM_JS),
        ("content.js", CONTENT_JS),
        ("hooks-main.js", hooks.as_str()),
    ] {
        fs::write(dir.join(name), body).with_context(|| format!("{} yazılamadı", name))?;
    }
    Ok(())
}

/// Native messaging tanımı yalnız ajan profiline yazılır; `~/.config/google-chrome` hiç değişmez.
fn write_native_host(profile: &Path) -> Result<()> {
    let exe = std::env::current_exe().context("çalışan ikili yolu alınamadı")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let wrapper = profile.join("pc-eye-browser-host.sh");
    // Yoldaki kabuk karakterleri komut olarak yorumlanmasın diye tek tırnak.
    let quoted = exe.to_string_lossy().replace('\'', "'\\''");
    fs::write(&wrapper, format!("#!/bin/sh\nexec '{}' browser-host \"$@\"\n", quoted))
        .context("ana makine sarmalayıcısı yazılamadı")?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))
        .context("sarmalayıcı çalıştırma izni verilemedi")?;
    let hosts = profile.join("NativeMessagingHosts");
    fs::create_dir_all(&hosts).context("NativeMessagingHosts oluşturulamadı")?;
    let manifest = json!({
        "name": "pc_eye_bridge",
        "description": "Pc-Eye browser bridge",
        "path": wrapper.to_string_lossy(),
        "type": "stdio",
        "allowed_origins": [format!("chrome-extension://{}/", EXTENSION_ID)],
    });
    fs::write(hosts.join("pc_eye_bridge.json"), serde_json::to_string_pretty(&manifest)?)
        .context("ana makine tanımı yazılamadı")?;
    Ok(())
}

// Ajan profilinde "parola kaydedilsin mi" balonu sayfayı örtmesin; var olan tercih ezilmez.
fn write_preferences(profile: &Path) -> Result<()> {
    let dir = profile.join("Default");
    let file = dir.join("Preferences");
    if file.exists() {
        return Ok(());
    }
    fs::create_dir_all(&dir).context("profil dizini oluşturulamadı")?;
    let prefs = json!({
        "credentials_enable_service": false,
        "profile": { "password_manager_enabled": false },
        "autofill": { "profile_enabled": false, "credit_card_enabled": false },
        "translate": { "enabled": false },
    });
    fs::write(file, prefs.to_string()).context("Preferences yazılamadı")
}

fn pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0i32; 2];
    // SAFETY: `fds` iki elemanlıdır; başarıda iki yeni tanıtıcının sahibi biziz.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error()).context("boru açılamadı");
    }
    unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

/// Tarayıcıyı CDP borusu fd 3/4'e bağlı başlatır. Dönen uçlar: (yazılacak, okunacak).
///
/// Chrome boru kapanınca çıkar; CLI ise hemen biter. Bu yüzden karşı uçların birer kopyası
/// tarayıcının kendisine bırakılır: EOF hiç oluşmaz ve boruya başka süreç erişemez.
fn spawn_with_pipe(mut cmd: Command) -> Result<(Child, File, File)> {
    let (cmd_read, cmd_write) = pipe()?;
    let (reply_read, reply_write) = pipe()?;
    let fds = [
        cmd_read.as_raw_fd(),
        reply_write.as_raw_fd(),
        cmd_write.as_raw_fd(),
        reply_read.as_raw_fd(),
    ];
    // SAFETY: fork sonrası yalnız async-signal-safe çağrılar (fcntl, dup2) yapılır.
    unsafe {
        cmd.pre_exec(move || {
            let mut high = [0i32; 4];
            for (i, fd) in fds.iter().enumerate() {
                // Önce yükseğe kopyala: hedef 3/4 kaynaklardan birini ezmesin.
                high[i] = libc::fcntl(*fd, libc::F_DUPFD_CLOEXEC, 20);
                if high[i] < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            // dup2 CLOEXEC'i temizler: 3 okuma, 4 yazma, 10 ve 11 canlı tutan kopyalar.
            for (from, to) in high.iter().zip([3, 4, 10, 11]) {
                if libc::dup2(*from, to) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let child = cmd.spawn().context("tarayıcı süreci başlatılamadı")?;
    Ok((child, File::from(cmd_write), File::from(reply_read)))
}

/// Tek CDP çağrısı; yanıt NUL ile biter. Tarayıcı susarsa süre dolunca hata döner.
fn cdp_call(
    writer: &mut File,
    reader: &mut File,
    id: u64,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value> {
    let mut msg = serde_json::to_vec(&json!({ "id": id, "method": method, "params": params }))?;
    msg.push(0);
    writer.write_all(&msg).context("CDP borusuna yazılamadı")?;
    let deadline = Instant::now() + timeout;
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        while let Some(end) = buf.iter().position(|&b| b == 0) {
            let line: Vec<u8> = buf.drain(..=end).collect();
            let reply: Value = serde_json::from_slice(&line[..end]).context("CDP yanıtı bozuk")?;
            if reply["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(err) = reply.get("error") {
                bail!("CDP {} hatası: {}", method, err["message"].as_str().unwrap_or("?"));
            }
            return Ok(reply["result"].clone());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let mut poll = libc::pollfd { fd: reader.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: tek elemanlı, yaşayan bir pollfd veriliyor.
        let ready = unsafe { libc::poll(&mut poll, 1, left.as_millis() as i32) };
        if ready <= 0 || left.is_zero() {
            bail!("tarayıcı CDP çağrısına yanıt vermedi: {}", method);
        }
        match reader.read(&mut chunk).context("CDP borusu okunamadı")? {
            // Kendi kopyamız tarayıcıda durduğundan EOF beklenmez; yine de sonsuz döngü olmasın.
            0 => bail!("tarayıcı CDP borusunu kapattı"),
            n => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

pub(crate) fn launch(args: &Value, names: &[&str], url: Option<String>) -> Result<Value> {
    if args.get("port").is_some_and(|v| !v.is_null()) {
        bail!("`port` yalnız Firefox içindir: Chromium'da hata ayıklama portu açılmaz");
    }
    let binary = find_binary(names)?;
    let rdir = crate::eyes::vision::runtime_dir();
    let profile = browser::resolve_profile_dir_in(
        &rdir,
        "chromium-profile",
        "chromium-profiles",
        args.get("profile"),
    )?;
    // Aynı profille ikinci süreç isteği birinciye devredip çıkar; boru boşa düşerdi.
    browser::refuse_if_launched(&rdir)?;
    fs::create_dir_all(&profile).context("Chromium profil dizini oluşturulamadı")?;
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o700))
        .context("profil izinleri 0700 yapılamadı")?;
    let ext_dir = rdir.join("chromium-extension");
    write_extension(&ext_dir)?;
    write_native_host(&profile)?;
    write_preferences(&profile)?;

    let prev_info = browser::read_host_info_stamp(&rdir);
    let mut cmd = Command::new(&binary);
    cmd.arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--remote-debugging-pipe",
            "--enable-unsafe-extension-debugging",
            // eval sırasında "hata ayıklanıyor" şeridi sayfayı kaydırmasın.
            "--silent-debugger-extension-api",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-sync",
            "--disable-session-crashed-bubble",
            "--disable-crash-reporter",
            // Kullanıcının anahtarlığı açılmasın, parola sorusu çıkmasın.
            "--password-store=basic",
            // Firefox profiliyle aynı davranış: açılır pencere ve otomatik oynatma serbest.
            "--disable-popup-blocking",
            "--autoplay-policy=no-user-gesture-required",
            // Köprü dışındaki araçlar (snapshot, tarif sitesi) da sayfayı görsün.
            "--force-renderer-accessibility",
        ]);
    // Ajan oturumunda X11'e düşüp başka ekrana açılmasın.
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        cmd.arg("--ozone-platform=wayland");
    }
    // Çökme kayıtları `--user-data-dir`den bağımsız `~/.config/google-chrome`a yazılır; orası da profile alınır.
    cmd.arg("about:blank")
        .env("CHROME_CONFIG_HOME", &profile)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);

    let (child, mut writer, mut reader) = spawn_with_pipe(cmd)?;
    let pid = child.id();
    let mut guard = browser::ChildGuard { child: Some(child) };

    let loaded = cdp_call(
        &mut writer,
        &mut reader,
        1,
        "Extensions.loadUnpacked",
        json!({ "path": ext_dir.to_string_lossy() }),
        Duration::from_secs(20),
    )
    .context("köprü eklentisi Chromium'a yüklenemedi")?;
    if loaded["id"].as_str() != Some(EXTENSION_ID) {
        bail!("beklenmeyen eklenti kimliği: {}", loaded["id"]);
    }

    let ping = browser::wait_new_bridge(&rdir, &prev_info, Duration::from_secs(15))
        .ok_or_else(|| anyhow!("Chromium köprüsü 15 sn içinde bağlanmadı"))?;

    if let Some(mut child) = guard.disarm() {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
    let record = json!({
        "pid": pid,
        "browser": binary.file_name().map(|n| n.to_string_lossy().into_owned()),
        "profile": profile.to_string_lossy(),
    });
    let _ = fs::write(browser::launch_info_path_in(&rdir), serde_json::to_string_pretty(&record)?);

    let mut out = record;
    out["bridge"] = json!(true);
    out["ping"] = ping;
    if let Some(url) = url {
        out["navigated"] = browser::command("navigate", &json!({ "url": url }))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_argument_selects_family() {
        assert!(requested(&json!({})).unwrap().is_none());
        assert!(requested(&json!({ "browser": "firefox" })).unwrap().is_none());
        assert_eq!(requested(&json!({ "browser": "chromium" })).unwrap().unwrap()[0], "google-chrome-stable");
        assert!(requested(&json!({ "browser": "opera" })).is_err());
        assert!(requested(&json!({ "browser": 1 })).is_err());
    }

    #[test]
    fn extension_keeps_shared_scripts_verbatim() {
        let dir = std::env::temp_dir().join(format!("pc-eye-crx-{}", std::process::id()));
        write_extension(&dir).unwrap();
        let read = |n: &str| fs::read_to_string(dir.join(n)).unwrap();
        let manifest: Value = serde_json::from_str(&read("manifest.json")).unwrap();
        let worker = read(manifest["background"]["service_worker"].as_str().unwrap());
        assert!(worker.ends_with(BACKGROUND_JS));
        assert_eq!(read("content.js"), CONTENT_JS);
        assert!(read("hooks-main.js").contains(HOOKS_JS));
        let firefox: Value = serde_json::from_str(FIREFOX_MANIFEST).unwrap();
        assert_eq!(manifest["version"], firefox["version"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cdp_pipe_reaches_child_and_stays_open() {
        // fd 3'ten okuyup fd 4'e yanıt veren sahte tarayıcı.
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("head -c 1 <&3 >/dev/null; printf '{\"id\":7,\"result\":{\"ok\":1}}\\0' >&4");
        let (mut child, mut w, mut r) = spawn_with_pipe(cmd).unwrap();
        let res = cdp_call(&mut w, &mut r, 7, "X.y", json!({}), Duration::from_secs(5)).unwrap();
        assert_eq!(res["ok"], 1);
        let _ = child.wait();
    }
}
