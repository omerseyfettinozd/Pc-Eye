//! AT-SPI için yerel D-Bus istemcisi (zbus).
//!
//! Eski yol her özellik için ayrı bir `busctl` süreci başlatıyordu (çağrı başına ~3,6 ms,
//! Firefox penceresinde yüzlerce çağrı → 1,4–1,9 s). Burada süreç başına tek bağlantı açılır ve
//! bir ağaç seviyesindeki tüm istekler aynı anda gönderilir: gidiş-dönüş beklemesi
//! düğüm sayısıyla değil ağaç derinliğiyle ölçeklenir.

use crate::eyes::ui_atspi::{decode_atspi_states, resolve_atspi_bus_address};
use anyhow::{anyhow, Result};
use std::time::Duration;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::Connection;

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const COMPONENT: &str = "org.a11y.atspi.Component";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

pub const COORD_SCREEN: u32 = 0;
pub const COORD_WINDOW: u32 = 1;

static CONNECTION: std::sync::Mutex<Option<Connection>> = std::sync::Mutex::new(None);

async fn build_with_timeout(addr: &str) -> Option<Connection> {
    // method_timeout yalnız bağlantı sonrası çağrıları sınırlar.
    use std::future::Future;
    let mut build = Box::pin(async move {
        zbus::connection::Builder::address(addr)
            .ok()?
            .method_timeout(Duration::from_secs(2))
            .build()
            .await
            .ok()
    });
    let mut timer = Box::pin(async_io::Timer::after(Duration::from_secs(2)));
    std::future::poll_fn(|cx| {
        if let std::task::Poll::Ready(conn) = build.as_mut().poll(cx) {
            return std::task::Poll::Ready(conn);
        }
        if let std::task::Poll::Ready(_) = timer.as_mut().poll(cx) {
            return std::task::Poll::Ready(None);
        }
        std::task::Poll::Pending
    })
    .await
}

/// Süreç ömrü boyunca paylaşılan AT-SPI veri yolu bağlantısı (MCP sunucusunda her çağrıda yeniden açılmaz).
/// Kurulamayan ya da kapanmış bağlantı önbellekte tutulmaz: sonraki çağrı yeniden bağlanmayı dener.
pub fn connection() -> Result<Connection> {
    let mut slot = CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(conn) = slot.as_ref() {
        if !conn.is_closed() {
            return Ok(conn.clone());
        }
    }
    *slot = None;
    // Adres çözümündeki süreç sonsuz bekleyebilir; ayrı iş parçacığında sınırla.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(resolve_atspi_bus_address());
    });
    let addr = rx
        .recv_timeout(Duration::from_secs(2))
        .ok()
        .flatten()
        .ok_or_else(|| anyhow!("AT-SPI veri yoluna bağlanılamadı"))?;
    // Yanıt vermeyen uygulamada method çağrısı süresiz beklemesin: her çağrıya 2 sn üst sınır.
    let conn = async_io::block_on(build_with_timeout(&addr))
        .ok_or_else(|| anyhow!("AT-SPI veri yoluna bağlanılamadı"))?;
    *slot = Some(conn.clone());
    Ok(conn)
}

pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
    async_io::block_on(future)
}

async fn call<B, R>(conn: &Connection, service: &str, path: &str, iface: &str, method: &str, body: &B) -> Option<R>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'de> serde::Deserialize<'de> + zbus::zvariant::Type,
{
    let msg = conn
        .call_method(Some(service), path, Some(iface), method, body)
        .await
        .ok()?;
    msg.body().deserialize::<R>().ok()
}

async fn property(conn: &Connection, service: &str, path: &str, iface: &str, prop: &str) -> Option<OwnedValue> {
    call::<_, OwnedValue>(conn, service, path, PROPERTIES, "Get", &(iface, prop)).await
}

pub async fn role_name(conn: &Connection, service: &str, path: &str) -> Option<String> {
    call(conn, service, path, ACCESSIBLE, "GetRoleName", &()).await
}

pub async fn name(conn: &Connection, service: &str, path: &str) -> Option<String> {
    property(conn, service, path, ACCESSIBLE, "Name").await.and_then(|v| String::try_from(v).ok())
}

pub async fn description(conn: &Connection, service: &str, path: &str) -> Option<String> {
    property(conn, service, path, ACCESSIBLE, "Description")
        .await
        .and_then(|v| String::try_from(v).ok())
        .filter(|d| !d.is_empty())
}

pub async fn states(conn: &Connection, service: &str, path: &str) -> Vec<String> {
    match call::<_, Vec<u32>>(conn, service, path, ACCESSIBLE, "GetState", &()).await {
        Some(bits) if bits.len() >= 2 => decode_atspi_states(bits[0], bits[1]),
        _ => Vec::new(),
    }
}

/// Belge düğümünün adresi: Firefox `DocURL`, Chromium `URI` özniteliğiyle verir.
pub async fn document_url(conn: &Connection, service: &str, path: &str) -> Option<String> {
    for key in ["DocURL", "URI"] {
        let url: Option<String> = call(conn, service, path, "org.a11y.atspi.Document", "GetAttributeValue", &(key,)).await;
        if url.as_deref().map_or(false, |u| !u.is_empty()) {
            return url;
        }
    }
    None
}

pub async fn children(conn: &Connection, service: &str, path: &str) -> Vec<(String, String)> {
    call::<_, Vec<(String, OwnedObjectPath)>>(conn, service, path, ACCESSIBLE, "GetChildren", &())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(s, p)| (s, p.as_str().to_string()))
        .collect()
}

pub async fn extents(conn: &Connection, service: &str, path: &str, coord_type: u32) -> Option<[i64; 4]> {
    call::<_, (i32, i32, i32, i32)>(conn, service, path, COMPONENT, "GetExtents", &(coord_type,))
        .await
        .map(|(x, y, w, h)| [x as i64, y as i64, w as i64, h as i64])
}

/// Metin kutusu içeriği ya da sayısal kontrol değeri. Şifre alanları ÇAĞIRAN tarafından elenir.
pub async fn text_or_value(conn: &Connection, service: &str, path: &str) -> Option<String> {
    if let Some(txt) = call::<_, String>(conn, service, path, "org.a11y.atspi.Text", "GetText", &(0i32, -1i32)).await {
        // Chromium alt düğümlerin yerine U+FFFC koyar: yalnız ondan oluşan metin içerik değildir.
        if !txt.is_empty() && !txt.chars().all(|c| c == '\u{fffc}') {
            return Some(txt);
        }
    }
    property(conn, service, path, "org.a11y.atspi.Value", "CurrentValue")
        .await
        .and_then(|v| f64::try_from(v).ok())
        .map(|n| format!("{:.2}", n))
}

pub async fn service_pid(conn: &Connection, service: &str) -> Option<i32> {
    call::<_, u32>(
        conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetConnectionUnixProcessID",
        &(service,),
    )
    .await
    .map(|p| p as i32)
}

pub async fn do_action(conn: &Connection, service: &str, path: &str, index: i32) -> Option<bool> {
    call(conn, service, path, "org.a11y.atspi.Action", "DoAction", &(index,)).await
}

/// Eylem arayüzündeki en fazla 10 eylemin adını indeks sırasıyla okur.
pub async fn action_names(conn: &Connection, service: &str, path: &str) -> Vec<String> {
    let count = property(conn, service, path, "org.a11y.atspi.Action", "NActions")
        .await
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(0)
        .clamp(0, 10);
    let mut names = Vec::with_capacity(count as usize);
    for i in 0..count {
        let name: String = call(conn, service, path, "org.a11y.atspi.Action", "GetName", &(i,))
            .await
            .unwrap_or_default();
        names.push(name);
    }
    names
}

/// Elemanı görünür alana kaydırır (`Component.ScrollTo`, 6 = ANYWHERE).
pub async fn scroll_to(conn: &Connection, service: &str, path: &str) -> bool {
    call::<_, bool>(conn, service, path, COMPONENT, "ScrollTo", &(6u32,)).await.unwrap_or(false)
}

pub async fn current_value(conn: &Connection, service: &str, path: &str) -> Option<f64> {
    property(conn, service, path, "org.a11y.atspi.Value", "CurrentValue")
        .await
        .and_then(|v| f64::try_from(v).ok())
}

pub async fn set_current_value(conn: &Connection, service: &str, path: &str, value: f64) -> bool {
    let v = zbus::zvariant::Value::from(value);
    conn.call_method(Some(service), path, Some(PROPERTIES), "Set", &("org.a11y.atspi.Value", "CurrentValue", v))
        .await
        .is_ok()
}

/// Metin, imleç konumu ve (varsa) ilk seçim; karakter (kod noktası) cinsinden.
pub async fn text_state(conn: &Connection, service: &str, path: &str) -> Option<(String, i32, Option<(i32, i32)>)> {
    let text: String = call(conn, service, path, "org.a11y.atspi.Text", "GetText", &(0i32, -1i32)).await?;
    let caret = property(conn, service, path, "org.a11y.atspi.Text", "CaretOffset")
        .await
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(text.chars().count() as i32);
    let n: i32 = call(conn, service, path, "org.a11y.atspi.Text", "GetNSelections", &()).await.unwrap_or(0);
    let selection = if n > 0 {
        call::<_, (i32, i32)>(conn, service, path, "org.a11y.atspi.Text", "GetSelection", &(0i32,))
            .await
            .filter(|(a, b)| b > a)
    } else {
        None
    };
    Some((text, caret, selection))
}

pub async fn set_caret(conn: &Connection, service: &str, path: &str, offset: i32) -> bool {
    call::<_, bool>(conn, service, path, "org.a11y.atspi.Text", "SetCaretOffset", &(offset,)).await.unwrap_or(false)
}

pub async fn set_text_contents(conn: &Connection, service: &str, path: &str, text: &str) -> Option<bool> {
    call(conn, service, path, "org.a11y.atspi.EditableText", "SetTextContents", &(text,)).await
}
