//! MCP `launch` izin listesi. Kara liste (`sh -c`, `python -c`) `env -S`, `hyprctl dispatch exec`,
//! `find -exec` gibi dolaylı yollarla aşılıyordu; artık yalnız kurulu masaüstü uygulamaları ve
//! kullanıcının `~/.config/pc-eye/launch-allow` dosyasına yazdığı yollar açılır.

use anyhow::{anyhow, Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Başka program çalıştıran programlar: bir `.desktop` dosyasında geçmeleri kendilerine izin vermez
/// (yalnız o satırın tamamı aynen açılabilir).
const WRAPPERS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ksh", "mksh", "csh", "tcsh", "nu", "busybox", "toybox", "env", "sudo", "doas",
    "pkexec", "su", "run0", "nohup", "setsid", "nice", "ionice", "chrt", "taskset", "timeout", "time", "stdbuf", "xargs",
    "find", "awk", "gawk", "mawk", "sed", "vi", "vim", "nvim", "emacs", "ssh", "strace", "gdb", "script", "watch",
    "systemd-run", "systemctl", "dbus-run-session", "dbus-launch", "dbus-send", "busctl", "gdbus", "hyprctl", "swaymsg",
    "uwsm", "uwsm-app", "gtk-launch", "gio", "gapplication", "dex", "flatpak", "snap", "wine", "wine64", "winetricks",
    "steam-run", "gamescope", "gamemoderun", "mangohud", "prime-run", "java", "node", "nodejs", "deno", "bun", "npm",
    "npx", "perl", "ruby", "lua", "luajit", "php", "pwsh", "osascript", "gjs", "make", "cargo", "go", "git", "pc-eye",
    "xdg-open", "rundll32", "gvim", "neovide", "emacsclient", "jshell", "rofi", "protontricks", "protontricks-launch",
    "ld", "unshare", "bwrap", "chroot", "nsenter", "proot", "firejail",
];

/// Her uygulamada zararsız sayılan seçenekler; diğerleri için `.desktop` satırında geçmesi gerekir.
const PLAIN_OPTIONS: &[&str] = &[
    "--new-window", "--new-tab", "--new-instance", "--private-window", "--incognito", "--help", "--version",
];

#[derive(Debug, Default, Clone)]
struct DesktopEntry {
    /// `Exec=` satırları (ana + eylemler).
    execs: Vec<Vec<String>>,
    terminal_emulator: bool,
}

#[derive(Debug, Default)]
struct Policy {
    entries: Vec<DesktopEntry>,
    /// Kullanıcının izin verdiği dosya ve klasörler (kurallı yol).
    user: Vec<PathBuf>,
    path_dirs: Vec<PathBuf>,
    /// Kök kullanıcının yönettiği program ağacı (`/usr`).
    system: PathBuf,
}

fn base_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// `execvp` çalıştırma izni olmayan dosyayı atlar; denetlenen dosya ile açılan aynı olmalı.
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata().map_or(false, |m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn is_interpreter(base: &str) -> bool {
    base.starts_with("python")
        || matches!(
            base,
            "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" | "node" | "nodejs" | "perl" | "ruby" | "lua" | "php" | "deno" | "bun"
        )
}

fn is_wrapper(base: &str) -> bool {
    // `vim.gtk3`, `emacs-29`, `lua5.4` gibi sürüm ve varyant adları da aynı programdır.
    let stem = base.split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or(base);
    [base, stem].iter().any(|b| WRAPPERS.contains(b) || is_interpreter(b) || *b == "electron")
}

/// Desktop Entry `Exec` ayrıştırması: çift tırnak ve ters bölü; kapanmayan tırnak geçersizdir.
fn split_exec(line: &str) -> Option<Vec<String>> {
    // Dosya düzeyindeki kaçış önce çözülür (`\\` → `\`).
    let line = line.replace("\\\\", "\\");
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut any) = (false, false);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            '\\' if quoted => cur.push(chars.next()?),
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            c => cur.push(c),
        }
    }
    if quoted {
        return None;
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    (!out.is_empty()).then_some(out)
}

/// `%U`, `%f` çalıştırma anında dolar. Satırda tutulur: `--script %f` değer alan bir seçenektir.
fn is_field_code(t: &str) -> bool {
    t.len() == 2 && t.starts_with('%')
}

fn parse_desktop(text: &str) -> Option<DesktopEntry> {
    let mut entry = DesktopEntry::default();
    for line in text.lines().map(str::trim) {
        let Some((key, value)) = line.split_once('=') else { continue };
        match key.trim() {
            "Hidden" | "Terminal" if value.trim() == "true" => return None,
            "Exec" => entry.execs.extend(split_exec(value.trim())),
            "Categories" => entry.terminal_emulator |= value.split(';').any(|c| c == "TerminalEmulator"),
            _ => {}
        }
    }
    (!entry.execs.is_empty()).then_some(entry)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

pub fn allow_file() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home().map(|h| h.join(".config")))
        .map(|c| c.join("pc-eye").join("launch-allow"))
}

/// Satır başına bir mutlak yol (`~/` olur, `#` yorum). `/` ve ev klasörünün kendisi her şeyi açardı: yok sayılır.
fn parse_allow(text: &str, home: Option<&Path>) -> Vec<PathBuf> {
    let real_home = home.and_then(|h| h.canonicalize().ok());
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| match (l.strip_prefix("~/"), home) {
            (Some(rest), Some(h)) => Some(h.join(rest)),
            _ => Path::new(l).is_absolute().then(|| PathBuf::from(l)),
        })
        .filter_map(|p| p.canonicalize().ok())
        .filter(|p| p.parent().is_some() && Some(p) != real_home.as_ref())
        .collect()
}

impl Policy {
    fn load() -> Self {
        let mut dirs: Vec<PathBuf> = Vec::new();
        match std::env::var_os("XDG_DATA_HOME") {
            Some(d) => dirs.push(d.into()),
            None => dirs.extend(home().map(|h| h.join(".local/share"))),
        }
        let system = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
        let system = if system.is_empty() { "/usr/local/share:/usr/share".to_string() } else { system };
        dirs.extend(std::env::split_paths(&system));
        let entries = dirs
            .iter()
            .filter_map(|d| std::fs::read_dir(d.join("applications")).ok())
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().map_or(false, |x| x == "desktop"))
            .filter_map(|e| parse_desktop(&std::fs::read_to_string(e.path()).ok()?))
            .collect();
        let user = allow_file()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .map(|t| parse_allow(&t, home().as_deref()))
            .unwrap_or_default();
        let path_dirs = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
        Self { entries, user, path_dirs, system: "/usr".into() }
    }

    /// Programın gerçek dosyası (`PATH` araması dahil).
    fn locate(&self, program: &str) -> Option<PathBuf> {
        if program.contains('/') {
            return Path::new(program).canonicalize().ok().filter(|p| p.is_file());
        }
        self.path_dirs.iter().map(|d| d.join(program)).find(|p| is_executable(p)).and_then(|p| p.canonicalize().ok())
    }

    fn user_allows(&self, file: &Path) -> bool {
        self.user.iter().any(|u| file == u || (u.is_dir() && file.starts_with(u)))
    }

    /// `Exec`teki program istenen dosya mı. `firefox` ile `/usr/lib/firefox/firefox` ayrı dosyalardır:
    /// sistem klasöründeki aynı adlı sarmalayıcı da kabul edilir, ev klasöründeki sahte `firefox` edilmez.
    /// Ad, çağıranın yazdığı yoldan değil gerçek dosyadan alınır: `/tmp/gimp` → `/usr/bin/başka` bağı geçmez.
    fn same_program(&self, exec: &str, wanted: &Path) -> bool {
        let exec_base = base_name(Path::new(exec));
        !is_wrapper(&exec_base)
            && (self.locate(exec).as_deref() == Some(wanted)
                || (wanted.starts_with(&self.system) && exec_base == base_name(wanted)))
    }

    fn check(&self, cmd: &[String]) -> Result<(), String> {
        let program = cmd.first().ok_or("komut boş")?;
        let asked = base_name(Path::new(program));
        let file = self.locate(program).ok_or_else(|| format!("`{}` bulunamadı", program))?;
        let real = base_name(&file);

        if is_interpreter(&asked) || is_interpreter(&real) {
            // `python3 -u uygulama.py`: karar yorumlayıcıya değil betiğe göre verilir.
            let script = cmd[1..].iter().find(|a| !matches!(a.as_str(), "-u" | "-B"));
            if let Some(s) = script.filter(|s| !s.starts_with('-')) {
                if Path::new(s).canonicalize().map_or(false, |p| p.is_file() && self.user_allows(&p)) {
                    return Ok(());
                }
            }
        } else if self.user_allows(&file) {
            return Ok(());
        }

        // Kurulu bir uygulamanın `Exec` satırı birebir verilirse açılır (ör. `flatpak run org.x.Y`).
        let mut execs = self.entries.iter().flat_map(|e| &e.execs);
        if execs.any(|x| cmd.len() > 1 && cmd[1..].iter().eq(x[1..].iter().filter(|t| !is_field_code(t))) && self.locate(&x[0]).as_ref() == Some(&file)) {
            return Ok(());
        }
        if asked == "xdg-open" && real == asked && file.starts_with("/usr") {
            return match cmd {
                [_, url] if url.starts_with("https://") || url.starts_with("http://") => Ok(()),
                _ => Err("xdg-open yalnız tek bir http(s) adresiyle açılır".into()),
            };
        }
        if is_wrapper(&asked) || is_wrapper(&real) {
            return Err(format!("`{}` başka komut çalıştırabilen bir programdır", asked));
        }

        let mine: Vec<&DesktopEntry> =
            self.entries.iter().filter(|e| e.execs.iter().any(|x| self.same_program(&x[0], &file))).collect();
        if mine.is_empty() {
            return Err(format!("`{}` kurulu masaüstü uygulamaları arasında değil", program));
        }
        if cmd.len() > 1 && mine.iter().any(|e| e.terminal_emulator) {
            return Err(format!("`{}` bir uçbirimdir; argümansız açılır", asked));
        }
        // Ardından değer gelen seçenek (`--config x`) sayılmaz: ajan değeri değiştirebilirdi.
        let known: HashSet<&str> = mine
            .iter()
            .flat_map(|e| &e.execs)
            .filter(|x| self.same_program(&x[0], &file))
            .flat_map(|x| (1..x.len()).filter(|&i| x.get(i + 1).map_or(true, |n| n.starts_with('-'))).map(|i| x[i].as_str()))
            .filter(|a| a.starts_with('-'))
            .collect();
        for arg in &cmd[1..] {
            if arg.starts_with('-') {
                if !PLAIN_OPTIONS.contains(&arg.as_str()) && !known.contains(arg.as_str()) {
                    return Err(format!("`{}` seçeneği uygulamanın kendi tanımında yok", arg));
                }
            } else {
                plain_value(arg)?;
            }
        }
        Ok(())
    }
}

/// Dosya yolu, düz metin ya da http(s)/file adresi. `macro:///…` gibi şemalar uygulamada kod çalıştırabilir.
fn plain_value(arg: &str) -> Result<(), String> {
    // `+!komut` Vim ailesinde açılışta çalışır.
    if arg.starts_with(['-', '+']) {
        return Err(format!("`{}` seçeneği kabul edilmez", arg));
    }
    let lower = arg.trim_start().to_ascii_lowercase();
    if let Some((scheme, rest)) = lower.split_once(':') {
        let looks_scheme = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
        // Şemasız yalnız `localhost:8080` geçer: `macro:0/x` ve `vnd.sun.star.script:0/x` de port gibi görünür.
        let port = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host_port = scheme == "localhost" && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
        if looks_scheme && !host_port && !matches!(scheme, "http" | "https" | "file" | "about") {
            return Err(format!("`{}:` adresleri kabul edilmez", scheme));
        }
    }
    Ok(())
}

/// `PC_EYE_MCP_ALLOW_SHELL=1` ile sunucuyu başlatan kullanıcı denetimi kapatabilir; ajan kapatamaz.
pub fn enforce_mcp_launch_policy(cmd: &[String]) -> Result<()> {
    if std::env::var("PC_EYE_MCP_ALLOW_SHELL").as_deref() == Ok("1") {
        return Ok(());
    }
    Policy::load().check(cmd).map_err(|why| {
        anyhow!(
            "LAUNCH_REFUSED: {}. pc_eye_launch kurulu masaüstü uygulamalarını açar (süreç/port için pc_eye_processes, günlük için pc_eye_logs). Geliştirilen bir uygulama için kullanıcı, dosyanın ya da klasörünün yolunu {} dosyasına bir satır olarak ekleyebilir.",
            why,
            allow_file().map(|p| p.display().to_string()).unwrap_or_else(|| "~/.config/pc-eye/launch-allow".into())
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Fixture {
        root: PathBuf,
        policy: Policy,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// Gerçek sisteme bağlı kalmamak için sahte `PATH` ve `.desktop` kümesi.
    fn fixture(tag: &str) -> Fixture {
        let root = std::env::temp_dir().join(format!("pceye-launch-{}-{}", std::process::id(), tag));
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(root.join("proje")).unwrap();
        std::fs::create_dir_all(root.join("indirilen")).unwrap();
        for name in [
            "sh", "bash", "fish", "env", "python3", "node", "find", "awk", "hyprctl", "flatpak", "editor", "kitty", "gimp",
            "systemd-run", "busybox", "wine", "xargs", "secret-tool", "emacs-gtk", "cok",
        ] {
            let f = bin.join(name);
            std::fs::write(&f, "").unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        for f in ["proje/app.py", "proje/app", "indirilen/kotu.py", "indirilen/editor"] {
            std::fs::write(root.join(f), "").unwrap();
        }
        std::os::unix::fs::symlink(root.join("indirilen/kotu.py"), root.join("proje/baglanti.py")).unwrap();
        // Kurulu uygulama adını taşıyan bağ, sistemdeki listesiz bir programa gidiyor.
        std::os::unix::fs::symlink(bin.join("secret-tool"), root.join("indirilen/gimp")).unwrap();
        // PATH'te önde duran ama çalıştırılamayan dosya atlanır.
        std::fs::create_dir_all(root.join("once")).unwrap();
        std::fs::write(root.join("once/kitty"), "").unwrap();
        std::os::unix::fs::symlink(bin.join("bash"), root.join("indirilen/masum")).unwrap();
        let entries = [
            "[Desktop Entry]\nExec=editor --gapplication-service %U\nCategories=Utility;\n[Desktop Action yeni]\nExec=editor --new-document",
            "[Desktop Entry]\nExec=kitty\nCategories=System;TerminalEmulator;",
            "[Desktop Entry]\nExec=flatpak run org.ornek.Uygulama %u",
            "[Desktop Entry]\nExec=sh -c \"editor --ozel\"",
            "[Desktop Entry]\nExec=gimp %U",
            "[Desktop Entry]\nExec=wine",
            "[Desktop Entry]\nExec=gimp --config /usr/share/gimp.conf --tek\n[Desktop Action b]\nExec=gimp --betik %f",
            "[Desktop Entry]\nExec=awk\nTerminal=true",
            "[Desktop Entry]\nExec=emacs-gtk %F",
            "[Desktop Entry]\nExec=cok %U\n[Desktop Action x]\nExec=sh -c",
        ]
        .iter()
        .filter_map(|t| parse_desktop(t))
        .collect();
        let user = parse_allow(&format!("# yorum\n{}\n/\ngoreli/yol\n", root.join("proje").display()), None);
        let policy = Policy { entries, user, path_dirs: vec![root.join("once"), bin.clone()], system: bin };
        Fixture { root, policy }
    }

    fn run(f: &Fixture, line: &[&str]) -> Result<(), String> {
        let root = f.root.display().to_string();
        f.policy.check(&line.iter().map(|s| s.replace("@", &root)).collect::<Vec<_>>())
    }

    #[test]
    fn refuses_every_known_escape() {
        let f = fixture("ret");
        for bad in [
            &["sh", "-c", "id"][..],
            &["bash", "-lc", "id"],
            &["env", "-S", "sh -c id"],
            &["env", "bash", "-c", "id"],
            &["fish", "--command", "id"],
            &["python3", "-c", "import os"],
            &["python3", "-m", "timeit", "-s", "import os"],
            &["python3", "@/indirilen/kotu.py"],
            // İzinli klasördeki sembolik bağ dışarıyı gösteriyor.
            &["python3", "@/proje/baglanti.py"],
            &["python3", "-c", "x", "@/proje/app.py"],
            &["python3", "-X", "importtime", "@/proje/app.py"],
            &["node", "--require", "/tmp/x.js", "@/proje/app.py"],
            &["hyprctl", "dispatch", "exec", "sh"],
            &["find", ".", "-exec", "sh", ";"],
            &["awk", "BEGIN{system(\"id\")}"],
            &["busybox", "sh"],
            &["xargs", "sh"],
            &["systemd-run", "--user", "sh"],
            &["kitty", "sh", "-c", "id"],
            &["kitty", "-e", "id"],
            &["wine", "cmd.exe"],
            &["flatpak", "run", "--command=sh", "org.ornek.Uygulama"],
            &["flatpak", "run", "org.baska.Uygulama"],
            &["sh", "-c", "editor --ozel; id"],
            &["editor", "--load-plugin=/tmp/x.so"],
            &["gimp", "-b", "(system \"id\")"],
            &["gimp", "macro:///x"],
            &["gimp", "vnd.sun.star.script:Standard.Module1.Main?language=Basic"],
            &["gimp", "--config", "/tmp/x.conf"],
            &["gimp", "--betik", "/tmp/x"],
            &["gimp", "macro:0/x"],
            // Aynı adlı sahte program ve kabuğa giden bağ.
            &["@/indirilen/editor"],
            &["@/indirilen/masum"],
            &["@/indirilen/gimp"],
            &["emacs-gtk", "/home/u/x"],
            &["editor", "+!id"],
            &["cok", "-c", "id"],
            &["secret-tool", "lookup"],
            &["yok-boyle-program"],
            &[],
        ] {
            assert!(run(&f, bad).is_err(), "{:?}", bad);
        }
    }

    #[test]
    fn allows_installed_apps_and_user_paths() {
        let f = fixture("izin");
        for ok in [
            &["editor"][..],
            &["@/bin/editor", "/home/u/not.txt"],
            &["editor", "--new-window", "https://example.com:8080/a?b=c"],
            &["editor", "--new-document"],
            &["editor", "localhost:5173"],
            &["kitty"],
            &["gimp", "--tek", "/home/u/a:b.png"],
            &["flatpak", "run", "org.ornek.Uygulama"],
            &["sh", "-c", "editor --ozel"],
            &["@/proje/app", "--her", "-c", "sey"],
            &["python3", "-u", "@/proje/app.py", "--scene", "form"],
        ] {
            assert_eq!(run(&f, ok), Ok(()), "{:?}", ok);
        }
    }

    #[test]
    fn exec_lines_are_split_like_the_spec() {
        assert_eq!(split_exec("a \"b c\" %U --x=1").unwrap(), ["a", "b c", "%U", "--x=1"]);
        assert!(split_exec("a \"b").is_none());
        assert!(parse_desktop("Exec=htop\nTerminal=true").is_none());
    }
}
