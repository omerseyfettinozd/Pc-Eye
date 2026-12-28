//! `pc-eye init`: skill ve ajan dosyalarını kurar, iki MCP sunucusunu kaydeder, eksikleri bildirir.
//! Tekrar çalıştırmak güvenlidir: aynı olan atlanır, farklı dosya önce yedeklenir, farklı bir MCP
//! kaydı değiştirilmez (yalnız komutu yazdırılır). Sembolik bağlar izlenmez.

use anyhow::{Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const SKILL: &str = include_str!("../SKILL.md");
const AGENTS: [(&str, &str); 2] = [
    ("pc-eye.md", include_str!("../agents/pc-eye.md")),
    ("pc-eye-isolated.md", include_str!("../agents/pc-eye-isolated.md")),
];
/// SKILL.md'deki örnek ikili yolu; kurulumda bu makinedeki yolla değiştirilir.
const SKILL_BIN_PATH: &str = "pc-eye on PATH";
/// (sunucu adı, `PC_EYE_SESSION` değeri)
const SERVERS: [(&str, Option<&str>); 2] = [("pc-eye", None), ("pc-eye-agent", Some("agent"))];

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Client {
    /// Claude Code: skill, ajanlar ve MCP kayıtları
    Claude,
    /// Codex: yalnız MCP kayıtları
    Codex,
    /// Hiçbir şeyi değiştirme, elle kurulum komutlarını yazdır
    Print,
}

struct CmdOutput {
    ok: bool,
    text: String,
}

type Runner<'a> = dyn Fn(&Path, &[String]) -> Result<CmdOutput> + 'a;

struct Ctx<'a> {
    /// Claude Code yapılandırma dizini (`CLAUDE_CONFIG_DIR` ya da `~/.claude`).
    claude_dir: PathBuf,
    /// MCP kayıtlarına yazılacak pc-eye yolu.
    exe: PathBuf,
    path_dirs: Vec<PathBuf>,
    dry_run: bool,
    stamp: u64,
    run: &'a Runner<'a>,
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn find_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join(name)).find(|p| is_executable(p))
}

fn is_symlink(p: &Path) -> bool {
    p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink())
}

/// Kabuğa yapıştırılacak komutlar için tırnaklama.
fn quote(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-=+:@".contains(c);
    if !s.is_empty() && s.chars().all(plain) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn backup_path(target: &Path, stamp: u64) -> PathBuf {
    let base = format!("{}.bak-{}", target.display(), stamp);
    let mut path = PathBuf::from(&base);
    let mut n = 1;
    while path.symlink_metadata().is_ok() {
        path = PathBuf::from(format!("{}-{}", base, n));
        n += 1;
    }
    path
}

/// Tek dosyayı kurar; olanı ya da olacağı tek satırla döndürür.
fn install_file(ctx: &Ctx, target: &Path, content: &str) -> Result<String> {
    let shown = target.display().to_string();
    // Bağ izlenirse başka bir yerdeki (ör. depodaki) dosyanın üzerine yazılırdı.
    if is_symlink(target) || target.parent().is_some_and(|d| d.ends_with("pc-eye") && is_symlink(d)) {
        return Ok(format!("ATLANDI (sembolik bağ, dokunulmadı): {}", shown));
    }
    let exists = match target.symlink_metadata() {
        Ok(m) if !m.is_file() => return Ok(format!("ATLANDI (normal dosya değil): {}", shown)),
        Ok(_) => {
            if std::fs::read(target).with_context(|| format!("{} okunamadı", shown))? == content.as_bytes() {
                return Ok(format!("güncel: {}", shown));
            }
            true
        }
        Err(_) => false,
    };
    let backup = exists.then(|| backup_path(target, ctx.stamp));
    let note = backup.as_ref().map(|b| format!(" (eskisi: {})", b.display())).unwrap_or_default();
    if ctx.dry_run {
        let verb = if exists { "yedeklenip güncellenecek" } else { "yazılacak" };
        return Ok(format!("{}: {}{}", verb, shown, note));
    }
    let dir = target.parent().context("hedefin üst klasörü yok")?;
    std::fs::create_dir_all(dir).with_context(|| format!("{} oluşturulamadı", dir.display()))?;
    let tmp = dir.join(format!(".pc-eye-init-{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    // `create_new`: araya konmuş bir bağın üzerinden yazılmaz.
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    if let Some(b) = &backup {
        std::fs::rename(target, b).with_context(|| format!("{} yedeklenemedi", shown))?;
    }
    std::fs::rename(&tmp, target).with_context(|| format!("{} yazılamadı", shown))?;
    let verb = if exists { "güncellendi" } else { "yazıldı" };
    Ok(format!("{}: {}{}", verb, shown, note))
}

fn install_claude_files(ctx: &Ctx) -> Result<Vec<String>> {
    let skill = match ctx.exe.to_str() {
        Some(exe) => SKILL.replace(SKILL_BIN_PATH, exe),
        None => SKILL.to_string(),
    };
    let mut out = vec![install_file(ctx, &ctx.claude_dir.join("skills/pc-eye/SKILL.md"), &skill)?];
    for (name, content) in AGENTS {
        out.push(install_file(ctx, &ctx.claude_dir.join("agents").join(name), content)?);
    }
    Ok(out)
}

fn add_args(client: Client, name: &str, session: Option<&str>, exe: &str) -> Vec<String> {
    let mut args: Vec<&str> = vec!["mcp", "add"];
    if client == Client::Claude {
        args.extend(["-s", "user"]);
    }
    args.push(name);
    let env = session.map(|s| format!("PC_EYE_SESSION={}", s));
    if let Some(env) = &env {
        args.extend([if client == Client::Claude { "-e" } else { "--env" }, env]);
    }
    args.extend(["--", exe, "mcp"]);
    args.into_iter().map(String::from).collect()
}

fn command_line(program: &str, args: &[String]) -> String {
    std::iter::once(program.to_string()).chain(args.iter().map(|a| quote(a))).collect::<Vec<_>>().join(" ")
}

/// Kayıtlı komut bu pc-eye mi: aynı yol ya da aynı dosyaya çözülen yol / `PATH` adı.
fn same_binary(ctx: &Ctx, command: &str) -> bool {
    let found = if command.contains('/') { Some(PathBuf::from(command)) } else { find_in(&ctx.path_dirs, command) };
    match found {
        Some(p) => p == ctx.exe || matches!((p.canonicalize(), ctx.exe.canonicalize()), (Ok(a), Ok(b)) if a == b),
        None => false,
    }
}

/// `claude mcp get` (düz metin) ve `codex mcp get --json` çıktısı beklenen kayıtla uyuşuyor mu.
fn registration_matches(ctx: &Ctx, client: Client, text: &str, session: Option<&str>) -> bool {
    let (command, args, env): (String, String, Option<String>) = if client == Client::Codex {
        // Codex uyarıları JSON'dan önce gelebilir.
        let Some(json) = text.find('{').and_then(|i| {
            serde_json::Deserializer::from_str(&text[i..]).into_iter::<serde_json::Value>().next()?.ok()
        }) else {
            return false;
        };
        let transport = &json["transport"];
        let args: Vec<&str> = transport["args"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).collect();
        (
            transport["command"].as_str().unwrap_or_default().to_string(),
            args.join(" "),
            transport["env"]["PC_EYE_SESSION"].as_str().map(String::from),
        )
    } else {
        let field = |key: &str| {
            text.lines().find_map(|l| l.trim().strip_prefix(key)).map(|v| v.trim().to_string()).unwrap_or_default()
        };
        if !field("Scope:").starts_with("User") {
            return false;
        }
        let env = text.lines().find_map(|l| l.trim().strip_prefix("PC_EYE_SESSION=")).map(String::from);
        (field("Command:"), field("Args:"), env)
    };
    same_binary(ctx, &command) && args == "mcp" && env.as_deref() == session
}

fn register(ctx: &Ctx, client: Client) -> Vec<String> {
    let program = if client == Client::Codex { "codex" } else { "claude" };
    let exe = ctx.exe.display().to_string();
    let bin = find_in(&ctx.path_dirs, program);
    let mut out = Vec::new();
    for (name, session) in SERVERS {
        let args = add_args(client, name, session, &exe);
        let manual = command_line(program, &args);
        let Some(bin) = &bin else {
            out.push(format!("`{}` bulunamadı, elle çalıştır: {}", program, manual));
            continue;
        };
        let mut get: Vec<String> = ["mcp", "get", name].map(String::from).to_vec();
        if client == Client::Codex {
            get.push("--json".into());
        }
        match (ctx.run)(bin, &get) {
            Ok(found) if found.ok => {
                out.push(if registration_matches(ctx, client, &found.text, session) {
                    format!("güncel: MCP `{}`", name)
                } else {
                    let scope = if client == Client::Claude { " -s user" } else { "" };
                    format!(
                        "ATLANDI: MCP `{}` farklı ayarla kayıtlı, değiştirilmedi. Yenilemek için: {} mcp remove {}{} && {}",
                        name, program, name, scope, manual
                    )
                });
                continue;
            }
            Ok(_) => {}
            Err(e) => {
                out.push(format!("`{}` çalıştırılamadı ({}), elle çalıştır: {}", program, e, manual));
                continue;
            }
        }
        if ctx.dry_run {
            out.push(format!("çalıştırılacak: {}", manual));
            continue;
        }
        out.push(match (ctx.run)(bin, &args) {
            Ok(r) if r.ok => format!("kaydedildi: MCP `{}`", name),
            Ok(r) => format!("BAŞARISIZ: {}\n    {}", manual, r.text.trim()),
            Err(e) => format!("BAŞARISIZ ({}): {}", e, manual),
        });
    }
    out
}

fn manual_steps(ctx: &Ctx) -> Vec<String> {
    let exe = ctx.exe.display().to_string();
    let mut out = vec![
        "Claude Code dosyaları (depo kökünden kopyala):".to_string(),
        format!("  SKILL.md -> {}", ctx.claude_dir.join("skills/pc-eye/SKILL.md").display()),
        format!("  agents/*.md -> {}/", ctx.claude_dir.join("agents").display()),
        "MCP kayıtları:".to_string(),
    ];
    for client in [Client::Claude, Client::Codex] {
        let program = if client == Client::Codex { "codex" } else { "claude" };
        for (name, session) in SERVERS {
            out.push(format!("  {}", command_line(program, &add_args(client, name, session, &exe))));
        }
    }
    out
}

fn missing_tools(path_dirs: &[PathBuf], wm_ok: bool) -> Vec<String> {
    let tools = [
        ("grim", "grim", "ekran görüntüsü"),
        ("tesseract", "tesseract tesseract-data-eng tesseract-data-tur", "OCR"),
        ("wl-copy", "wl-clipboard", "pano"),
        ("dbus-daemon", "dbus", "yalıtılmış oturumun erişilebilirlik yolu; yoksa oturum seninkini paylaşır"),
    ];
    let mut out: Vec<String> = tools
        .iter()
        .filter(|(bin, _, _)| find_in(path_dirs, bin).is_none())
        .map(|(bin, pkg, what)| format!("{} ({}): sudo pacman -S {}", bin, what, pkg))
        .collect();
    if !wm_ok {
        out.push("pc-eye-wm (yalıtılmış oturum): depodaki wm/ klasöründen derle ya da AUR paketi pc-eye-git".into());
    }
    out
}

/// Yalnız okur: ayarı açmak kullanıcıya bırakılır.
fn accessibility_note(ctx: &Ctx) -> String {
    const PROP: [&str; 4] = ["org.a11y.Bus", "/org/a11y/bus", "org.a11y.Status", "IsEnabled"];
    let args: Vec<String> = ["--user", "get-property"].iter().chain(PROP.iter()).map(|s| s.to_string()).collect();
    let state = find_in(&ctx.path_dirs, "busctl")
        .and_then(|b| (ctx.run)(&b, &args).ok())
        .filter(|o| o.ok)
        .map(|o| o.text.trim().to_string());
    match state.as_deref() {
        Some("b true") => "Erişilebilirlik: açık".into(),
        Some("b false") => format!(
            "Erişilebilirlik KAPALI; arayüz ağacı için açık olmalı: busctl --user set-property {} b true",
            PROP.join(" ")
        ),
        _ => "Erişilebilirlik durumu okunamadı (at-spi2-core kurulu ve kullanıcı D-Bus'ı açık olmalı)".into(),
    }
}

fn report(ctx: &Ctx, client: Client, wm_ok: bool) -> Result<String> {
    let mut lines = Vec::new();
    if ctx.dry_run {
        lines.push("Deneme kipi: hiçbir şey değiştirilmiyor.".to_string());
    }
    match client {
        Client::Claude => {
            lines.extend(install_claude_files(ctx)?);
            lines.extend(register(ctx, client));
        }
        Client::Codex => lines.extend(register(ctx, client)),
        Client::Print => lines.extend(manual_steps(ctx)),
    }
    if ctx.exe.components().any(|c| c.as_os_str() == "target") {
        lines.push(format!(
            "UYARI: kayıt yolu derleme klasörünü gösteriyor ({}). Önce ikiliyi ~/.local/bin'e kur, init'i oradan çalıştır.",
            ctx.exe.display()
        ));
    }
    let missing = missing_tools(&ctx.path_dirs, wm_ok);
    if missing.is_empty() {
        lines.push("İsteğe bağlı araçlar: tamam".to_string());
    } else {
        lines.push("Eksik isteğe bağlı araçlar:".to_string());
        lines.extend(missing.into_iter().map(|m| format!("  {}", m)));
    }
    lines.push(accessibility_note(ctx));
    Ok(lines.join("\n"))
}

fn run_command(program: &Path, args: &[String]) -> Result<CmdOutput> {
    let out = Command::new(program).args(args).stdin(std::process::Stdio::null()).output()?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        text.push_str(&String::from_utf8_lossy(&out.stderr));
    }
    Ok(CmdOutput { ok: out.status.success(), text })
}

/// `PATH`teki `pc-eye` çalışan ikiliyse o yol (güncellemede sabit kalır), değilse ikilinin kendisi.
fn registration_exe(path_dirs: &[PathBuf]) -> Result<PathBuf> {
    let current = std::env::current_exe().context("pc-eye'ın kendi yolu okunamadı")?;
    let on_path = find_in(path_dirs, "pc-eye")
        .filter(|p| p.is_absolute() && p.canonicalize().ok() == current.canonicalize().ok());
    Ok(on_path.unwrap_or(current))
}

pub fn run(client: Client, dry_run: bool) -> Result<()> {
    let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude")))
        .context("HOME tanımlı değil")?;
    let path_dirs: Vec<PathBuf> =
        std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    let ctx = Ctx {
        claude_dir,
        exe: registration_exe(&path_dirs)?,
        path_dirs,
        dry_run,
        stamp: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        run: &run_command,
    };
    println!("{}", report(&ctx, client, crate::session::wm_available())?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::{symlink, PermissionsExt};

    struct Temp(PathBuf);
    impl Temp {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("pc-eye-init-{}-{}", tag, std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("bin")).unwrap();
            Self(dir)
        }
        fn exe(&self, name: &str) -> PathBuf {
            let p = self.0.join("bin").join(name);
            std::fs::write(&p, "").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn no_run(_: &Path, _: &[String]) -> Result<CmdOutput> {
        Ok(CmdOutput { ok: false, text: String::new() })
    }

    fn ctx<'a>(t: &Temp, dry_run: bool, run: &'a Runner<'a>) -> Ctx<'a> {
        Ctx {
            claude_dir: t.0.join(".claude"),
            exe: t.exe("pc-eye"),
            path_dirs: vec![t.0.join("bin")],
            dry_run,
            stamp: 1000,
            run,
        }
    }

    #[test]
    fn dry_run_changes_nothing() {
        let t = Temp::new("dry");
        t.exe("claude");
        let calls = RefCell::new(Vec::new());
        let run = |_: &Path, a: &[String]| {
            calls.borrow_mut().push(a.join(" "));
            no_run(Path::new(""), a)
        };
        let out = report(&ctx(&t, true, &run), Client::Claude, true).unwrap();
        assert!(!t.0.join(".claude").exists());
        assert!(out.contains("yazılacak"), "{}", out);
        assert!(out.contains("çalıştırılacak: claude mcp add -s user pc-eye-agent -e PC_EYE_SESSION=agent"), "{}", out);
        assert!(calls.borrow().iter().all(|c| !c.starts_with("mcp add")));
    }

    #[test]
    fn install_is_idempotent_and_backs_up_changes() {
        let t = Temp::new("files");
        let c = ctx(&t, false, &no_run);
        install_claude_files(&c).unwrap();
        let skill = t.0.join(".claude/skills/pc-eye/SKILL.md");
        let text = std::fs::read_to_string(&skill).unwrap();
        assert!(text.contains(c.exe.to_str().unwrap()) && !text.contains(SKILL_BIN_PATH));
        assert!(t.0.join(".claude/agents/pc-eye-isolated.md").is_file());
        assert!(install_claude_files(&c).unwrap().iter().all(|l| l.starts_with("güncel")));

        std::fs::write(&skill, "kullanıcının sürümü").unwrap();
        install_claude_files(&c).unwrap();
        let backup = skill.with_file_name("SKILL.md.bak-1000");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "kullanıcının sürümü");
        // Aynı saniyedeki ikinci yedek ilkini ezmez.
        std::fs::write(&skill, "ikinci").unwrap();
        install_claude_files(&c).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "kullanıcının sürümü");
        assert_eq!(std::fs::read_to_string(skill.with_file_name("SKILL.md.bak-1000-1")).unwrap(), "ikinci");
    }

    #[test]
    fn symlinks_are_not_followed() {
        let t = Temp::new("link");
        let c = ctx(&t, false, &no_run);
        let outside = t.0.join("outside.md");
        std::fs::write(&outside, "dokunma").unwrap();
        std::fs::create_dir_all(t.0.join(".claude/agents")).unwrap();
        symlink(&outside, t.0.join(".claude/agents/pc-eye.md")).unwrap();
        let dir = t.0.join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(t.0.join(".claude/skills")).unwrap();
        symlink(&dir, t.0.join(".claude/skills/pc-eye")).unwrap();
        let out = install_claude_files(&c).unwrap();
        assert_eq!(out.iter().filter(|l| l.starts_with("ATLANDI")).count(), 2, "{:?}", out);
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "dokunma");
        assert!(!dir.join("SKILL.md").exists());
    }

    #[test]
    fn existing_registrations_are_kept() {
        let t = Temp::new("mcp");
        t.exe("claude");
        let c = ctx(&t, false, &no_run);
        let exe = c.exe.display().to_string();
        let same = format!("pc-eye:\n  Scope: User config\n  Command: {}\n  Args: mcp\n", exe);
        assert!(registration_matches(&c, Client::Claude, &same, None));
        assert!(!registration_matches(&c, Client::Claude, &same, Some("agent")));
        let agent = format!("{}  Environment:\n    PC_EYE_SESSION=agent\n", same);
        assert!(registration_matches(&c, Client::Claude, &agent, Some("agent")));
        assert!(!registration_matches(&c, Client::Claude, &agent, None));
        let json = format!(
            "WARNING: x\n{{\"transport\":{{\"command\":\"{}\",\"args\":[\"mcp\"],\"env\":null}}}}",
            exe
        );
        assert!(registration_matches(&c, Client::Codex, &json, None));

        let calls = RefCell::new(Vec::new());
        let run = |_: &Path, a: &[String]| {
            calls.borrow_mut().push(a.join(" "));
            Ok(CmdOutput { ok: true, text: "  Scope: User config\n  Command: /baska\n  Args: mcp\n".into() })
        };
        let out = register(&ctx(&t, false, &run), Client::Claude);
        assert!(out.iter().all(|l| l.starts_with("ATLANDI")), "{:?}", out);
        assert!(calls.borrow().iter().all(|c| c.starts_with("mcp get")));
    }

    #[test]
    fn without_client_binary_commands_are_printed() {
        let t = Temp::new("nocli");
        let out = register(&ctx(&t, false, &no_run), Client::Codex);
        assert!(out[1].contains("codex mcp add pc-eye-agent --env PC_EYE_SESSION=agent -- "), "{:?}", out);
    }

    #[test]
    fn missing_tools_name_arch_packages() {
        let t = Temp::new("tools");
        t.exe("grim");
        let out = missing_tools(&[t.0.join("bin")], false).join("\n");
        assert!(!out.contains("grim ("));
        assert!(out.contains("wl-clipboard") && out.contains("tesseract-data-tur") && out.contains("pc-eye-wm"));
    }

    #[test]
    fn quoting_keeps_spaces_together() {
        assert_eq!(quote("/a b/pc-eye"), "'/a b/pc-eye'");
        assert_eq!(quote("PC_EYE_SESSION=agent"), "PC_EYE_SESSION=agent");
    }
}
