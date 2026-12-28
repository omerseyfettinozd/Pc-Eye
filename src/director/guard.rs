use crate::eyes::compositor::{capture_desktop_state, resolve_window_ref};
use crate::protocol::types::{DesktopState, WindowInfo};
use anyhow::{anyhow, Result};

/// K5 Kuralı: Asla dondurulamayacak (`SIGSTOP` atılamayacak) kritik sistem ve masaüstü süreçleri.
const FREEZE_DENYLIST: &[&str] = &[
    "hyprland",
    "hyprlock",
    "pipewire",
    "pipewire-pulse",
    "wireplumber",
    "dbus-daemon",
    "dbus-broker",
    "systemd",
    "waybar",
    "xdg-desktop-portal",
    "xdg-desktop-portal-hyprland",
    "xdg-desktop-portal-gtk",
    "polkitd",
    "pc-eye",
    "antigravity",
    "claude",
];

/// K6 Kuralı: Girdi enjeksiyonu öncesi AuthGuard (polkit/pinentry/kilit ekranı) ve Korumalı Pencere kontrolü.
pub fn enforce_action_guard(target_window_addr: Option<&str>, allow_protected: bool) -> Result<()> {
    guard_target(target_window_addr, allow_protected).map(|_| ())
}

/// Denetim ve hedef aynı masaüstü görüntüsünden çıkar: başlıkla verilen hedef iki kez çözülürse
/// arada değişip denetlenmemiş bir pencereye dönüşebilirdi. Hedef yoksa odaktaki pencere döner.
pub fn guard_target(
    target_window_addr: Option<&str>,
    allow_protected: bool,
) -> Result<Option<String>> {
    crate::director::cancel::check()?;
    // Her girdi eylemi buradan geçer: eleman önbellekleri (daemon/MCP) eylemden sonra taze okusun.
    crate::eyes::a11y_events::bump_action_epoch();
    check_desktop(&capture_desktop_state()?, target_window_addr, allow_protected)
}

/// Kapalı-başarısız: hedef çözülemiyorsa (kapanmış pencere, belirsiz başlık) izin değil hata döner;
/// yoksa girdi o an odakta ne varsa ona giderdi.
fn check_desktop(desktop: &DesktopState, target: Option<&str>, allow_protected: bool) -> Result<Option<String>> {
    if desktop.auth_guard_tripped {
        return Err(anyhow!(
            "AUTH_GUARD_REFUSED: {} — güvenlik politikası gereği girdi enjeksiyonu reddedildi",
            desktop.auth_guard_reason.as_deref().unwrap_or_default()
        ));
    }
    let address = match target {
        Some(t) => resolve_window_ref(t, &desktop.windows)?,
        None => match &desktop.active_window_address {
            Some(a) => a.clone(),
            None if crate::director::control::scoped() => {
                return Err(anyhow!("OUT_OF_SCOPE: odakta pencere yok; kapsamdaki pencereyi `window` ile belirt"));
            }
            // Odakta pencere yok (boş çalışma alanı): korunacak hedef de yok.
            None => return Ok(None),
        },
    };
    if crate::director::control::scoped() {
        let win = desktop.windows.iter().find(|w| w.address == address);
        crate::director::control::check_class(win.map(|w| w.class.as_str()).unwrap_or_default())?;
    }
    if allow_protected {
        return Ok(Some(address));
    }
    match desktop.windows.iter().find(|w| w.address == address) {
        Some(win) if win.protected_window => Err(anyhow!(
            "PROTECTED_WINDOW_REFUSED: Hedef pencere (`{}` - `{}`) korumalı listededir (AI öz-koruma / şifre yöneticisi). Zorlamak için `--allow-protected` gerekir.",
            win.class,
            win.title
        )),
        Some(_) => Ok(Some(address)),
        None => Err(anyhow!("TARGET_UNKNOWN: odaktaki pencere ({}) listede yok; girdi gönderilmedi, tekrar dene", address)),
    }
}

/// MCP yolunda `allow_protected` yalnız sunucu `PC_EYE_MCP_ALLOW_PROTECTED=1` ile başlatıldıysa geçerlidir;
/// korumayı kaldırma yetkisi ajanın JSON argümanında değil, sunucuyu başlatan kullanıcıda olmalıdır.
pub fn mcp_allow_protected(requested: bool) -> bool {
    requested && std::env::var("PC_EYE_MCP_ALLOW_PROTECTED").as_deref() == Ok("1")
}

/// (x, y) noktasını içeren görünür ve korumalı pencere (saf mantık: masaüstü yakalamadan test edilir).
fn protected_window_at<'a>(
    windows: &'a [WindowInfo],
    active_workspaces: &[i64],
    x: i64,
    y: i64,
) -> Option<&'a WindowInfo> {
    windows.iter().find(|w| {
        w.protected_window
            && w.mapped
            && !w.hidden
            && active_workspaces.contains(&w.workspace_id)
            && x >= w.x
            && x < w.x + w.width
            && y >= w.y
            && y < w.y + w.height
    })
}

fn protected_top(win: &WindowInfo) -> Result<()> {
    if win.protected_window {
        return Err(anyhow!("PROTECTED_WINDOW_REFUSED: en üstteki pencere (`{}`) korumalı", win.class));
    }
    Ok(())
}

/// Odaktaki pencere korumasız olsa da tıklanan (x, y) noktası korumalı bir pencerenin üzerinde olabilir.
pub fn enforce_point_guard(x: i64, y: i64, allow_protected: bool) -> Result<()> {
    crate::director::cancel::check()?;
    let scoped = crate::director::control::scoped();
    let desktop = capture_desktop_state()?;
    // Hedef denetiminden sonra açılmış bir parola/kilit penceresi de girdi almasın.
    if desktop.auth_guard_tripped {
        return Err(anyhow!("AUTH_GUARD_REFUSED: {}", desktop.auth_guard_reason.as_deref().unwrap_or_default()));
    }
    if allow_protected && !scoped {
        return Ok(());
    }
    let active_ws: Vec<i64> = desktop
        .monitors
        .iter()
        .map(|m| m.active_workspace_id)
        .collect();
    if scoped {
        // Yığın sırası bilinmiyor: noktadaki her görünür pencere kapsamda olmalı, en az biri de bulunmalı.
        let mut under = desktop.windows.iter().filter(|w| {
            w.mapped
                && !w.hidden
                && active_ws.contains(&w.workspace_id)
                && (w.x..w.x + w.width).contains(&x)
                && (w.y..w.y + w.height).contains(&y)
        });
        // pc-eye-wm odaklanan pencereyi en üste çıkarır: nokta ondaysa altta kalanlar girdi almaz.
        if crate::wm_backend::active() {
            if let Some(top) = under.clone().find(|w| w.focused) {
                crate::director::control::check_class(&top.class)?;
                return if allow_protected { Ok(()) } else { protected_top(top) };
            }
        }
        let first = under.next().ok_or_else(|| anyhow!("OUT_OF_SCOPE: ({}, {}) noktasında pencere yok", x, y))?;
        for w in std::iter::once(first).chain(under) {
            crate::director::control::check_class(&w.class)?;
        }
    }
    if allow_protected {
        return Ok(());
    }
    if let Some(win) = protected_window_at(&desktop.windows, &active_ws, x, y) {
        return Err(anyhow!(
            "PROTECTED_WINDOW_REFUSED: ({}, {}) noktası korumalı pencere (`{}` - `{}`) üzerindedir (AI öz-koruma / şifre yöneticisi). Zorlamak için `--allow-protected` gerekir.",
            x,
            y,
            win.class,
            win.title
        ));
    }
    Ok(())
}

/// K5 Kuralı: Bir sürecin `SIGSTOP` ile dondurulmasının güvenli olup olmadığını denetler.
pub fn verify_freeze_target_safe(pid: i32, comm_or_cmdline: &str) -> Result<()> {
    if pid <= 1 || pid == std::process::id() as i32 {
        return Err(anyhow!(
            "FREEZE_DENIED: PID {} dondurulamaz (çekirdek veya pc-eye süreci)",
            pid
        ));
    }

    let lower = comm_or_cmdline.to_ascii_lowercase();
    for &denied in FREEZE_DENYLIST {
        if lower.contains(denied) {
            return Err(anyhow!(
                "FREEZE_DENIED: `{}` (PID {}) kritik masaüstü/sistem koruma listesindedir (`{}`), masaüstü kilitlenmesini önlemek için reddedildi",
                comm_or_cmdline,
                pid,
                denied
            ));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_freeze_denylist_protection() {
        assert!(verify_freeze_target_safe(1, "systemd").is_err());
        assert!(verify_freeze_target_safe(std::process::id() as i32, "pc-eye").is_err());
        assert!(verify_freeze_target_safe(1234, "/usr/bin/Hyprland").is_err());
        assert!(verify_freeze_target_safe(1235, "pipewire-pulse").is_err());
        assert!(verify_freeze_target_safe(1236, "xdg-desktop-portal-hyprland").is_err());
        assert!(verify_freeze_target_safe(9999, "/usr/bin/gedit").is_ok());
    }

    #[test]
    fn mcp_allow_protected_never_trusts_agent_alone() {
        // Sunucu ortam değişkeni ne olursa olsun ajanın `false` demesi korumayı açmaz.
        assert!(!mcp_allow_protected(false));
    }

    fn win(protected: bool, workspace: i64, geometry: [i64; 4]) -> WindowInfo {
        WindowInfo {
            address: "0x1".to_string(),
            class: "1password".to_string(),
            title: "Vault".to_string(),
            pid: 42,
            workspace_id: workspace,
            workspace_name: workspace.to_string(),
            monitor: 0,
            x: geometry[0],
            y: geometry[1],
            width: geometry[2],
            height: geometry[3],
            floating: true,
            fullscreen: 0,
            xwayland: false,
            mapped: true,
            hidden: false,
            focused: false,
            protected_window: protected,
        }
    }

    #[test]
    fn unresolved_target_is_refused() {
        let mut desk = DesktopState {
            timestamp_ms: 0,
            cursor_x: 0,
            cursor_y: 0,
            active_window_address: None,
            active_window_class: None,
            active_window_title: None,
            active_window_pid: None,
            auth_guard_tripped: false,
            auth_guard_reason: None,
            monitors: vec![],
            workspaces: vec![],
            windows: vec![win(false, 1, [0, 0, 10, 10])],
            layers: vec![],
        };
        desk.active_window_address = Some("0x1".into());
        assert!(check_desktop(&desk, None, false).is_ok());
        assert!(check_desktop(&desk, Some("Vault"), false).is_ok());
        // Kapanmış pencere ve olmayan başlık: korumalı girdi izni verilse bile hedefsiz yazılmaz.
        assert!(check_desktop(&desk, Some("0xdead"), false).is_err());
        assert!(check_desktop(&desk, Some("yok"), true).is_err());
        desk.active_window_address = Some("0x2".into());
        assert!(check_desktop(&desk, None, false).is_err());
        desk.windows[0].protected_window = true;
        assert!(check_desktop(&desk, Some("0x1"), false).is_err());
        assert!(check_desktop(&desk, Some("0x1"), true).is_ok());
    }

    #[test]
    fn point_guard_finds_any_protected_window_under_point() {
        let windows = vec![
            win(false, 1, [0, 0, 800, 600]),
            win(true, 1, [900, 100, 400, 300]),
            win(true, 2, [0, 0, 500, 500]),
        ];
        let active = [1i64];
        assert!(protected_window_at(&windows, &active, 1000, 200).is_some());
        assert!(protected_window_at(&windows, &active, 100, 100).is_none());
        // Etkin çalışma alanı değişince aynı nokta korumalı olabilir.
        assert!(protected_window_at(&windows, &[2i64], 100, 100).is_some());
        assert!(protected_window_at(&windows, &active, 5000, 5000).is_none());
    }
}
