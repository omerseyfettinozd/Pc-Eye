use crate::daemon::server::{
    build_context_report, build_xray_for_target, spawn_background_collectors,
};
use crate::director::input::{
    click_at, drag_mouse, move_cursor, press_key_combo, scroll_wheel,
    type_text,
};
use crate::director::process_ctl::{
    clipboard_action_ext, freeze_process_safe, launch_application, manage_window, thaw_process,
    trigger_hyprland_bind,
};
use crate::director::sequence::{execute_sequence, SequenceStep};
use crate::director::wait::wait_for_condition;
use crate::eyes::audio_pipewire::{capture_audio_report, control_audio_and_media};
use crate::eyes::compositor::list_hyprland_binds;
use crate::eyes::logs_notify::query_recent_journal_logs;
use crate::eyes::ui_atspi::inspect_window_ui;
use crate::eyes::vision::{capture_frame_sequence, capture_vision};
use anyhow::Result;
use base64::Engine;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::sync::mpsc;
use std::time::Duration;

/// Her MCP araç çağrısının varsayılan üst süresi; `PC_EYE_TOOL_TIMEOUT_MS` ile değiştirilebilir.
const DEFAULT_TOOL_TIMEOUT_MS: u64 = 45_000;
/// Kendi `timeout_ms` argümanı olan araçlar (wait, launch) için bu argümanın üstüne eklenen pay.
const TOOL_TIMEOUT_SLACK_MS: u64 = 10_000;

/// Standart Model Context Protocol (MCP) JSON-RPC 2.0 stdio sunucusunu çalıştırır.
/// Otomatik delta için bu MCP oturumunda pencere başına son snapshot kimliği.
static LAST_SNAP: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, (u64, std::time::Instant)>>,
> = std::sync::LazyLock::new(Default::default);
const AUTO_DELTA_WINDOW: std::time::Duration = std::time::Duration::from_secs(300);

pub fn run_mcp_stdio_server() -> Result<()> {
    crate::eyes::ocr_neural::set_long_lived();
    let _bg_state = spawn_background_collectors();
    // Uzun yaşayan süreç: AT-SPI olaylarını dinleyip eleman önbelleğini geçerli tut.
    crate::eyes::a11y_events::start();
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(resp) = handle_mcp_request(&req) {
            let serialized = serde_json::to_string(&resp)?;
            writeln!(stdout, "{}", serialized)?;
            stdout.flush()?;
        }
    }
    Ok(())
}

/// Kipin izin vermediği araçlar hiç listelenmez: ajan reddedilecek çağrıya tur harcamaz.
fn visible_tools() -> Value {
    let mut tools = mcp_tools_schema();
    if let Some(list) = tools.as_array_mut() {
        list.retain(|t| crate::director::control::tool_visible(t["name"].as_str().unwrap_or_default()));
    }
    tools
}

pub fn handle_mcp_request(req: &Value) -> Option<Value> {
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let id = req.get("id").cloned();

    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id_val = id.unwrap_or(Value::Null);

    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {
                    "tools": { "listChanged": false }
                },
                "serverInfo": {
                    "name": "pc-eye",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        })),
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {}
        })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {
                "tools": visible_tools()
            }
        })),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or(Value::Null);
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            // Paylaşılan OCR sunucusu ilk araç çağrısında arka planda ısınır: hiç kullanılmayan
            // oturumlar VRAM'e dokunmaz, kullananlarda ilk OCR soğuk açılışı (~4 sn) beklemez.
            crate::eyes::ocr_neural::prewarm();

            match dispatch_tool_call_bounded(name, &args) {
                Ok(content_items) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": {
                        "content": content_items,
                        "isError": false
                    }
                })),
                Err(err) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": format!("ERROR: {}", err)
                        }],
                        "isError": true
                    }
                })),
            }
        }
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {}", method)
            }
        })),
    }
}

/// Araç çağrısının üst süresi: varsayılan (ya da ortam değişkeni) ile aracın kendi `timeout_ms`'i + payın büyüğü.
const MAX_OWN_TIMEOUT_MS: u64 = 600_000;

fn tool_call_budget(args: &Value) -> Duration {
    let base = std::env::var("PC_EYE_TOOL_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .unwrap_or(DEFAULT_TOOL_TIMEOUT_MS);
    let own = args
        .get("timeout_ms")
        .and_then(|v| v.as_u64())
        // Üst sınırsız değer aracı yıllarca bekletebilirdi.
        .map(|ms| ms.min(MAX_OWN_TIMEOUT_MS).saturating_add(TOOL_TIMEOUT_SLACK_MS))
        .unwrap_or(0);
    Duration::from_millis(base.max(own))
}

/// `dispatch_tool_call`'ı ayrı bir iş parçacığında çalıştırır; üst süre dolarsa istemciye hata döner,
/// böylece takılan tek bir araç MCP oturumunu kilitlemez. Takılan iş parçacığı arkada kendi
/// alt süreç zaman aşımlarıyla sonlanır.
fn dispatch_tool_call_bounded(name: &str, args: &Value) -> Result<Vec<Value>> {
    let (owned_name, owned_args) = (name.to_string(), args.clone());
    let started = std::time::Instant::now();
    let result = run_with_deadline(name, tool_call_budget(args), move || {
        crate::session::ensure_alive()?;
        crate::director::control::check_tool(&owned_name, &owned_args)?;
        dispatch_tool_call(&owned_name, &owned_args)
    });
    let error = result.as_ref().err().map(|e| e.to_string());
    crate::director::control::record(name, args, started.elapsed().as_millis() as u64, error.as_deref());
    // `PC_EYE_TRACE=<dosya>`: araç başına süre (hız darboğazlarını ölçmek için).
    if let Ok(path) = std::env::var("PC_EYE_TRACE") {
        let line = json!({
            "tool": name,
            "ms": started.elapsed().as_millis() as u64,
            "ok": result.is_ok(),
            "op": args.get("op").or_else(|| args.get("action")).cloned().unwrap_or(Value::Null),
            "steps": args.get("steps").and_then(|s| s.as_array()).map(|a| a.len()),
        });
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            use std::io::Write;
            let _ = writeln!(f, "{}", line);
        }
    }
    result
}

fn run_with_deadline<T, F>(name: &str, budget: Duration, work: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let cancelled = crate::director::cancel::CancelFlag::default();
    let flag = cancelled.clone();
    std::thread::Builder::new()
        .name(format!("mcp-{}", name))
        .spawn(move || {
            crate::director::cancel::bind(flag);
            let _ = tx.send(work());
        })?;
    match rx.recv_timeout(budget) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
            Err(anyhow::anyhow!(
                "`{}` aracı {} ms üst süreyi aştı; kalan girdiler iptal edildi. Önceki adımlar gerçekleşmiş olabilir: devam etmeden durumu oku",
                name,
                budget.as_millis()
            ))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(anyhow::anyhow!("`{}` aracı sonuç vermeden çöktü", name))
        }
    }
}

/// `as i32` büyük sayıyı sessizce kesip başka bir sürecin bilgisini döndürüyordu.
fn pid_arg(args: &Value) -> Result<Option<i32>> {
    match args.get("pid").filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => v
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .filter(|&n| n > 0)
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("`pid` geçerli bir süreç numarası olmalı (verilen: {})", v)),
    }
}

/// Komut dizisi: metin olmayan eleman atlanırsa başka bir komut çalışırdı.
fn command_arg(args: &Value) -> Result<Vec<String>> {
    args.get("command")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("`command` metin dizisi olmalı, ör. [\"kcalc\"]"))?
        .iter()
        .map(|x| {
            x.as_str()
                .map(str::to_string)
                .ok_or_else(|| anyhow::anyhow!("`command` yalnız metin içerebilir (verilen: {})", x))
        })
        .collect()
}

/// `pc_eye_vision` istemcide onaysız çalışabilen bir okuma aracı: var olan dosyanın üstüne yazamaz.
fn check_vision_out(path: &str) -> Result<()> {
    let p = std::path::Path::new(path);
    if !p.extension().map_or(false, |e| e.eq_ignore_ascii_case("png")) {
        anyhow::bail!("`out` .png ile bitmeli: {}", path);
    }
    if p.symlink_metadata().is_ok() {
        anyhow::bail!("`out` zaten var, üstüne yazılmaz: {}", path);
    }
    Ok(())
}

fn dispatch_tool_call(name: &str, args: &Value) -> Result<Vec<Value>> {
    crate::session::ensure_alive()?;
    let then_mode = args.get("then").and_then(|v| v.as_str()).unwrap_or("none");

    let mut items = match name {
        "pc_eye_context" => {
            let seq_since = args.get("seq_since").and_then(|v| v.as_u64());
            let rep = build_context_report(seq_since)?;
            vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rep)? })]
        }
        "pc_eye_snapshot" => {
            let win = args.get("window").and_then(|v| v.as_str());
            let max = args.get("max_elements").and_then(|v| v.as_u64()).unwrap_or(40) as usize;
            let icons = args.get("icons").and_then(|v| v.as_bool()).unwrap_or(false);
            let seq_since = args.get("seq_since").and_then(|v| v.as_u64());
            // Otomatik delta: ajanlar isteğe bağlı `since`'i kendiliğinden kullanmıyordu (ölçüm 045024).
            // Bu oturumda aynı pencereye yakın zamanda tam snapshot verildiyse yalnız değişenler döner;
            // mark'lar kararlı olduğu için ajanın elindeki önceki liste geçerli kalır. `full: true` tam liste.
            let full = args.get("full").and_then(|v| v.as_bool()).unwrap_or(false);
            let since = args.get("since").and_then(|v| v.as_u64());
            let snap = auto_snapshot(win, max, icons, seq_since, since, full)?;
            // Kompakt JSON: girintiler bu araçta yükün belirgin bir kısmı olurdu.
            vec![json!({ "type": "text", "text": serde_json::to_string(&snap)? })]
        }
        "pc_eye_ui" => {
            let win = args.get("window").and_then(|v| v.as_str());
            let query = args.get("query").and_then(|v| v.as_str());
            let max_el = args
                .get("max_elements")
                .and_then(|v| v.as_u64())
                .unwrap_or(60) as usize;
            let rep = inspect_window_ui(win, query, max_el)?;
            vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rep)? })]
        }
        "pc_eye_vision" => {
            let win = args.get("window").and_then(|v| v.as_str());
            let marks = args.get("marks").and_then(|v| v.as_bool()).unwrap_or(false);
            // Görüntü her zaman yanıta eklenir: MCP istemcisi dosya okuyamaz; tam pencere yakalamada
            // yalnız yol dönmek ajana boşa bir tur yaktırıyordu ("ekran görüntüsü dönmedi").
            let include_b64 = args.get("include_base64").and_then(|v| v.as_bool()).unwrap_or(true);
            // Geçersiz `region`/`zoom` sessizce yok sayılmasın: istenen kırpma yerine tüm ekran dönmesin.
            let region = parse_region_arg(args)?;
            let zoom = parse_zoom_arg(args)?;
            // Kare dizisi (animasyon izlenebilirliği) modu: `frames` verilirse dizi yakalanır.
            // Bozuk `frames` sessizce tek kare moduna düşmesin: anlaşılır hata dön.
            let frames = match args.get("frames") {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_u64().filter(|&n| n > 0).ok_or_else(|| {
                    anyhow::anyhow!("`frames` pozitif tam sayı olmalı (verilen: {})", v)
                })?),
            };
            if let Some(n) = frames {
                let interval_ms = args
                    .get("interval_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(100);
                let out_path = args.get("out").and_then(|v| v.as_str());
                if let Some(p) = out_path {
                    check_vision_out(p)?;
                }
                let rep = capture_frame_sequence(
                    win,
                    region,
                    zoom,
                    n as usize,
                    interval_ms,
                    out_path,
                )?;
                let mut out =
                    vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rep)? })];
                if include_b64 {
                    if let Some(p) = rep.saved_frame_path.as_deref() {
                        if let Ok(bytes) = std::fs::read(p) {
                            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                            out.push(json!({
                                "type": "image",
                                "data": b64,
                                "mimeType": "image/png"
                            }));
                        }
                    }
                }
                out
            } else {
                let rep = capture_vision(win, region, zoom, marks)?;
                let mut out =
                    vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rep)? })];
                if include_b64 {
                    if let Ok(bytes) = std::fs::read(&rep.file_path) {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                        out.push(json!({
                            "type": "image",
                            "data": b64,
                            "mimeType": "image/png"
                        }));
                    }
                }
                out
            }
        }
        "pc_eye_xray" => {
            let win = args.get("window").and_then(|v| v.as_str());
            let pid = pid_arg(args)?;
            let rep = build_xray_for_target(win, pid)?;
            vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rep)? })]
        }
        "pc_eye_processes" => {
            let query = args.get("match").and_then(|v| v.as_str());
            let port = match args.get("port").filter(|v| !v.is_null()) {
                None => None,
                Some(v) => Some(
                    v.as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .ok_or_else(|| anyhow::anyhow!("`port` 0-65535 olmalı (verilen: {})", v))?,
                ),
            };
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
            let found = crate::eyes::process_xray::find_processes(query, port, limit)?;
            vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&found)? })]
        }
        "pc_eye_logs" => {
            let pid = pid_arg(args)?;
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(30) as usize;
            let pids = pid.map(|p| vec![p]);
            let logs = query_recent_journal_logs(pids.as_deref(), limit)?;
            vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&logs)? })]
        }
        "pc_eye_audio" => {
            if let Some(op) = args.get("op").and_then(|v| v.as_str()) {
                let arg = args.get("arg").and_then(|v| v.as_str());
                let rec = control_audio_and_media(op, arg)?;
                vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rec)? })]
            } else {
                let rep = capture_audio_report()?;
                vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rep)? })]
            }
        }
        "pc_eye_click_ui" => {
            let win = args.get("window").and_then(|v| v.as_str());
            let name_q = args.get("name").and_then(|v| v.as_str());
            let mark = args
                .get("mark")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
            let btn = args
                .get("button")
                .and_then(|v| v.as_str())
                .unwrap_or("left");
            let prefer_dbus = args
                .get("prefer_dbus")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let set_text = args.get("set_text").and_then(|v| v.as_str());
            // Korumayı ajan JSON argümanıyla kaldıramaz: yalnız sunucuyu başlatan kullanıcı açabilir.
            let allow_prot = crate::director::guard::mcp_allow_protected(
                args.get("allow_protected").and_then(|v| v.as_bool()).unwrap_or(false),
            );
            let clicks = args.get("clicks").and_then(|v| v.as_u64()).unwrap_or(1).clamp(1, 3) as u32;
            let rec = crate::director::input::click_ui_element_n(
                win, name_q, mark, btn, prefer_dbus, set_text, allow_prot, clicks,
            )?;
            note_click_for_recipes(win, name_q, set_text, btn, &rec);
            vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rec)? })]
        }
        "pc_eye_input" => {
            // Koordinatla girdi yeniden oynatılamaz: tarif izi burada kopar.
            crate::director::recipes::break_trail();
            // Yanlış adlı argüman (`action`) varsayılan tıklamaya düşmesin: eylem açıkça istenmeli.
            let op = args
                .get("op")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow::anyhow!("op gerekli: click | move | drag | scroll | type | key"))?;
            let allow_prot = crate::director::guard::mcp_allow_protected(
                args.get("allow_protected").and_then(|v| v.as_bool()).unwrap_or(false),
            );
            let win = args.get("window").and_then(|v| v.as_str());
            let rec = match op {
                "click" => {
                    let x = args.get("x").and_then(|v| v.as_i64());
                    let y = args.get("y").and_then(|v| v.as_i64());
                    let btn = args
                        .get("button")
                        .and_then(|v| v.as_str())
                        .unwrap_or("left");
                    // Üst sınır yoktu ve `as u32` kesiyordu; click_ui ile aynı aralığa sıkıştırılır.
                    let clicks = args
                        .get("clicks")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(1)
                        .clamp(1, 3) as u32;
                    click_at(x, y, btn, clicks, allow_prot)?
                }
                "move" => {
                    let x = args
                        .get("x")
                        .and_then(|v| v.as_i64())
                        .ok_or_else(|| anyhow::anyhow!("x gerekli"))?;
                    let y = args
                        .get("y")
                        .and_then(|v| v.as_i64())
                        .ok_or_else(|| anyhow::anyhow!("y gerekli"))?;
                    move_cursor(x, y)?
                }
                "drag" => {
                    let x1 = args
                        .get("x")
                        .and_then(|v| v.as_i64())
                        .ok_or_else(|| anyhow::anyhow!("x gerekli"))?;
                    let y1 = args
                        .get("y")
                        .and_then(|v| v.as_i64())
                        .ok_or_else(|| anyhow::anyhow!("y gerekli"))?;
                    let x2 = args
                        .get("x2")
                        .and_then(|v| v.as_i64())
                        .ok_or_else(|| anyhow::anyhow!("x2 gerekli"))?;
                    let y2 = args
                        .get("y2")
                        .and_then(|v| v.as_i64())
                        .ok_or_else(|| anyhow::anyhow!("y2 gerekli"))?;
                    drag_mouse(x1, y1, x2, y2, "left", allow_prot)?
                }
                "scroll" => {
                    let x = args.get("x").and_then(|v| v.as_i64());
                    let y = args.get("y").and_then(|v| v.as_i64());
                    let dx = args.get("dx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    let dy = args.get("dy").and_then(|v| v.as_i64()).unwrap_or(-3) as i32;
                    scroll_wheel(x, y, dx, dy, allow_prot)?
                }
                "type" => {
                    let txt = args
                        .get("text")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow::anyhow!("text gerekli"))?;
                    let r = type_text(txt, win, allow_prot)?;
                    crate::director::input::settle_after_input();
                    r
                }
                "key" => {
                    let keys = args
                        .get("keys")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow::anyhow!("keys gerekli"))?;
                    let r = press_key_combo(keys, win, allow_prot)?;
                    crate::director::input::settle_after_input();
                    r
                }
                other => return Err(anyhow::anyhow!("Bilinmeyen input op: {}", other)),
            };
            vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rec)? })]
        }
        "pc_eye_window" => {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("focus");
            let target = args.get("window").and_then(|v| v.as_str());
            let arg = args.get("arg").and_then(|v| v.as_str());
            let rec = manage_window(action, target, arg)?;
            vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rec)? })]
        }
        "pc_eye_display" => {
            let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("list");
            let rec = crate::director::display::manage_display(
                action,
                args.get("name").and_then(|v| v.as_str()),
                args.get("mode").and_then(|v| v.as_str()),
                args.get("position").and_then(|v| v.as_str()),
                args.get("scale").and_then(|v| v.as_f64()),
            )?;
            vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rec)? })]
        }
        "pc_eye_run" => {
            let allow_prot = crate::director::guard::mcp_allow_protected(
                args.get("allow_protected").and_then(|v| v.as_bool()).unwrap_or(false),
            );
            let out = crate::director::program::run_program(&args, allow_prot)?;
            vec![json!({ "type": "text", "text": serde_json::to_string(&out)? })]
        }
        "pc_eye_launch" => {
            let cmd_arr = command_arg(args)?;
            let ws = args.get("workspace").and_then(|v| v.as_str());
            let timeout = args
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(3000);
            crate::director::launch_policy::enforce_mcp_launch_policy(&cmd_arr)?;
            if args.get("diagnose").and_then(Value::as_bool) == Some(true) {
                let watch = args.get("watch_ms").and_then(Value::as_u64).unwrap_or(crate::director::diagnose::DEFAULT_WATCH_MS);
                let rep = crate::director::diagnose::run_and_diagnose(&cmd_arr, watch)?;
                return Ok(vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rep)? })]);
            }
            let rec = launch_application(&cmd_arr, ws, timeout)?;
            vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rec)? })]
        }
        "pc_eye_wait" => {
            let event = args
                .get("event")
                .and_then(|v| v.as_str())
                .unwrap_or("visual_settle");
            let match_str = args.get("match").and_then(|v| v.as_str());
            let win = args.get("window").and_then(|v| v.as_str());
            let timeout = args
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(5000);
            let rep = wait_for_condition(event, match_str, win, timeout)?;
            vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rep)? })]
        }
        "pc_eye_events" => {
            crate::daemon::server::ensure_background_daemon();
            let a = json!({
                "since": args.get("since").and_then(|v| v.as_u64()).unwrap_or(0),
                "kinds": args.get("kinds").cloned().unwrap_or(Value::Null),
                "limit": args.get("limit").and_then(|v| v.as_u64()).unwrap_or(100),
            });
            let rep = crate::daemon::rpc::request("events", a)
                .ok_or_else(|| anyhow::anyhow!("daemon olay akışına ulaşılamadı"))?
                .map_err(|e| anyhow::anyhow!(e))?;
            // Satır başına bir olay: JSON dizisinden belirgin daha az token.
            let mut text = format!("last_seq: {}  dropped: {}\n", rep["last_seq"], rep["dropped"]);
            if rep["more"] == true {
                text.push_str(&format!("more: true — continue with since={}\n", rep["next_since"]));
            }
            for e in rep["events"].as_array().into_iter().flatten() {
                text.push_str(&format!("{} {} {}\n", e["seq"], e["kind"].as_str().unwrap_or("?"), e["payload"].as_str().unwrap_or("")));
            }
            vec![json!({ "type": "text", "text": text })]
        }
        "pc_eye_browser" => {
            let op = args
                .get("op")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow::anyhow!("op gerekli"))?;
            let mut rest = args.clone();
            if let Some(obj) = rest.as_object_mut() {
                obj.remove("op");
                obj.remove("then");
            }
            let out = crate::browser::command_with_diff(op, &rest)?;
            vec![json!({ "type": "text", "text": browser_result_text(&out) })]
        }
        "pc_eye_director" => {
            let op = args
                .get("op")
                .and_then(|v| v.as_str())
                .unwrap_or("clipboard");
            match op {
                "freeze" => {
                    let pid = args
                        .get("pid")
                        .and_then(|v| v.as_i64())
                        .ok_or_else(|| anyhow::anyhow!("pid gerekli"))?;
                    // i32 aralığı dışındaki pid sessizce kesilip başka süreci durdurmasın.
                    let pid = i32::try_from(pid)
                        .map_err(|_| anyhow::anyhow!("pid {} i32 aralığı dışında", pid))?;
                    let max_ms = args
                        .get("max_freeze_ms")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(500);
                    let rec = freeze_process_safe(pid, max_ms)?;
                    vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rec)? })]
                }
                "thaw" => {
                    let pid = args
                        .get("pid")
                        .and_then(|v| v.as_i64())
                        .ok_or_else(|| anyhow::anyhow!("pid gerekli"))?;
                    // i32 aralığı dışındaki pid sessizce kesilip başka sürece SIGCONT gitmesin.
                    let pid = i32::try_from(pid)
                        .map_err(|_| anyhow::anyhow!("pid {} i32 aralığı dışında", pid))?;
                    let rec = thaw_process(pid)?;
                    vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rec)? })]
                }
                "clipboard" => {
                    let text = args.get("text").and_then(|v| v.as_str());
                    let file = args.get("file").and_then(|v| v.as_str());
                    let restore_id = args.get("restore_id").and_then(|v| v.as_str());
                    let val = clipboard_action_ext(text, file, restore_id)?;
                    vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&val)? })]
                }
                "binds" => {
                    let binds = list_hyprland_binds()?;
                    vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&binds)? })]
                }
                "use_bind" => {
                    let combo = args.get("text").and_then(|v| v.as_str()).ok_or_else(|| {
                        anyhow::anyhow!("text içinde kısayol adı gerekli (ör. SUPER+Return)")
                    })?;
                    let rec = trigger_hyprland_bind(combo)?;
                    vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rec)? })]
                }
                "sequence" => {
                    let steps_val = args
                        .get("steps")
                        .cloned()
                        .unwrap_or_else(|| Value::Array(vec![]));
                    let steps: Vec<SequenceStep> = serde_json::from_value(steps_val)?;
                    let allow_prot = crate::director::guard::mcp_allow_protected(
                        args.get("allow_protected").and_then(|v| v.as_bool()).unwrap_or(false),
                    );
                    let rep = execute_sequence(&steps, allow_prot)?;
                    vec![json!({ "type": "text", "text": serde_json::to_string_pretty(&rep)? })]
                }
                other => return Err(anyhow::anyhow!("Bilinmeyen director op: {}", other)),
            }
        }
        other => return Err(anyhow::anyhow!("Bilinmeyen MCP aracı: {}", other)),
    };

    match then_mode {
        // Eylem sonrası durum kompakt snapshot'tır: tam `context` (~38 KB) ya da tam `ui` (~20 KB)
        // tek çağrıda bütün bir görevin taban maliyeti kadar token yiyordu (ajan ölçümü 045024).
        "context" | "ui" | "snapshot" => {
            let win = args.get("window").and_then(|v| v.as_str());
            if let Ok(snap) = after_action_snapshot(win) {
                items.push(json!({ "type": "text", "text": serde_json::to_string(&snap)? }));
            }
        }
        "full_context" => {
            if let Ok(ctx) = build_context_report(None) {
                items.push(json!({ "type": "text", "text": serde_json::to_string_pretty(&ctx)? }));
            }
        }
        "vision" | "screenshot" => {
            // Görüntünün kendisi: eskiden işaret listesi metin olarak (~27K karakter) dönüyor,
            // görüntü hiç gelmiyordu; ajan ayrıca vision çağırıyordu.
            let win = args.get("window").and_then(|v| v.as_str());
            if let Ok(vis) = capture_vision(win, None, None, false) {
                if let Ok(bytes) = std::fs::read(&vis.file_path) {
                    use base64::Engine;
                    items.push(json!({
                        "type": "image",
                        "data": base64::engine::general_purpose::STANDARD.encode(&bytes),
                        "mimeType": "image/png"
                    }));
                }
            }
        }
        "xray" => {
            let win = args.get("window").and_then(|v| v.as_str());
            let pid = pid_arg(args)?;
            if let Ok(xr) = build_xray_for_target(win, pid) {
                items.push(json!({ "type": "text", "text": serde_json::to_string_pretty(&xr)? }));
            }
        }
        _ => {}
    }

    Ok(items)
}

/// Tarayıcı sonucu: özet (`lines`) JSON dizisi yerine düz satırlar olarak döner; tırnak kaçışları ve
/// dizi sözdizimi büyük sayfalarda yükün belirgin kısmını oluşturuyordu.
fn browser_result_text(out: &Value) -> String {
    // `run` sonucu: adım özeti JSON, son sayfa özeti düz satırlar.
    if let Some(after) = out.get("after").filter(|a| a.get("changed_lines").is_some()) {
        let mut head = out.clone();
        if let Some(o) = head.as_object_mut() {
            o.remove("after");
        }
        let n = |k: &str| after.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
        let mut text = format!(
            "{}\nsame page; changed lines ({} unchanged, {} removed):\n",
            serde_json::to_string(&head).unwrap_or_default(),
            n("unchanged_lines"),
            n("removed_lines")
        );
        for l in after["changed_lines"].as_array().into_iter().flatten().filter_map(|l| l.as_str()) {
            text.push_str(l);
            text.push('\n');
        }
        return text;
    }
    if let Some(after) = out.get("after").filter(|a| a.get("lines").is_some()) {
        let mut head = out.clone();
        if let Some(o) = head.as_object_mut() {
            o.remove("after");
        }
        return format!("{}\n{}", serde_json::to_string(&head).unwrap_or_default(), browser_result_text(after));
    }
    let Some(lines) = out.get("lines").and_then(|v| v.as_array()) else {
        return serde_json::to_string(out).unwrap_or_default();
    };
    let s = |k: &str| out.get(k).and_then(|v| v.as_str()).unwrap_or("");
    // console/network/dialogs listelerinde sayfa başlığı yoktur; boş `url:` satırı basılmaz.
    let mut text = if out.get("url").is_some() {
        format!("url: {}\ntitle: {}\n", s("url"), s("title"))
    } else {
        String::new()
    };
    if let Some(tab) = out.get("tab").and_then(|v| v.as_i64()) {
        text.push_str(&format!("tab: {}", tab));
    }
    let scroll_max = out["scroll"]["max"].as_i64().unwrap_or(0);
    if scroll_max > 0 {
        text.push_str(&format!("  scroll: {}/{}", out["scroll"]["y"].as_i64().unwrap_or(0), scroll_max));
    }
    if out.get("ready").and_then(|v| v.as_str()) == Some("loading") {
        text.push_str("  (page is still loading: nothing parsed yet — call {op:\"wait\"} (no arguments = wait for load), then snapshot)");
    }
    if let Some(f) = out.get("focused").and_then(|v| v.as_str()) {
        text.push_str(&format!("  focused: {}", f));
    }
    if out.get("truncated").and_then(|v| v.as_bool()) == Some(true) {
        text.push_str("  (truncated: raise max, or narrow with query)");
    }
    text.push('\n');
    for l in lines {
        if let Some(l) = l.as_str() {
            text.push_str(l);
            text.push('\n');
        }
    }
    text
}

/// `region` argümanını `[x, y, w, h]` olarak çözer; verilmiş ama biçimi bozuksa açık hata döner.
fn parse_region_arg(args: &Value) -> Result<Option<[i64; 4]>> {
    let Some(v) = args.get("region").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let arr = v
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("`region` [x,y,w,h] tam sayı dizisi olmalı"))?;
    if arr.len() != 4 {
        return Err(anyhow::anyhow!(
            "`region` tam 4 tam sayı içermeli ([x,y,w,h]); {} eleman verildi",
            arr.len()
        ));
    }
    let mut out = [0i64; 4];
    for (i, item) in arr.iter().enumerate() {
        out[i] = item
            .as_i64()
            .ok_or_else(|| anyhow::anyhow!("`region[{}]` tam sayı değil: {}", i, item))?;
    }
    Ok(Some(out))
}

/// `zoom` argümanını `[x, y]` olarak çözer; verilmiş ama biçimi bozuksa açık hata döner.
fn parse_zoom_arg(args: &Value) -> Result<Option<[i64; 2]>> {
    let Some(v) = args.get("zoom").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let arr = v
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("`zoom` [x,y] tam sayı dizisi olmalı"))?;
    if arr.len() != 2 {
        return Err(anyhow::anyhow!(
            "`zoom` tam 2 tam sayı içermeli ([x,y]); {} eleman verildi",
            arr.len()
        ));
    }
    let x = arr[0]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("`zoom[0]` tam sayı değil: {}", arr[0]))?;
    let y = arr[1]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("`zoom[1]` tam sayı değil: {}", arr[1]))?;
    Ok(Some([x, y]))
}

fn mcp_tools_schema() -> Value {
    // Model her turda bu şemayı okur: açıklamalar kısa ve İngilizce (Türkçe karakterli metin daha
    // çok token'a bölünüyor). Ayrıntılı kullanım SKILL.md'de.
    let win = json!({ "type": "string", "description": "Window address, title or class (default: active)" });
    let then = json!({ "type": "string", "description": "After the action, also return: snapshot | vision | xray" });
    json!([
        {
            "name": "pc_eye_snapshot",
            "description": "CALL FIRST. Compact state: windows + target window's interactive elements (mark, role, name, value, states, click point `at`; terminal lines). Repeat calls return only changes (marks are stable); full=true for everything.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": { "type": "object", "properties": {
                "window": win.clone(),
                "max_elements": { "type": "integer" },
                "icons": { "type": "boolean", "description": "Include guessed icon boxes" },
                "full": { "type": "boolean" },
                "since": { "type": "integer", "description": "Delta against this snap id" },
                "seq_since": { "type": "integer", "description": "Window events after this seq" }
            } }
        },
        {
            "name": "pc_eye_run",
            "description": "Run several steps in ONE call, verifying each; stops at the first failure and returns the final state (`after`). Use for forms and multi-step flows instead of repeated click_ui; include the final submit click and its expected result. Steps: {\"click\":T}, {\"open\":T} (double-click), {\"set\":T,\"text\":\"..\"}, {\"select\":T,\"option\":\"..\"}, {\"type\":\"..\"}, {\"key\":\"ctrl+s\"}, {\"wait\":\"text\"}. T = element name or {\"mark\":N}. Dropdowns: use select with the option's visible text; no need to open it first. Any step may add \"expect\":\"text that must appear\" or {\"gone\":\"..\"} (timeout_ms, default 3000). Or replay a recipe offered by snapshot: {\"recipe\":ID,\"args\":{..}}.",
            "annotations": { "readOnlyHint": false },
            "inputSchema": { "type": "object", "properties": {
                "window": win.clone(),
                "steps": { "type": "array", "items": { "type": "object" } },
                "recipe": { "type": "string" },
                "args": { "type": "object" }
            } }
        },
        {
            "name": "pc_eye_click_ui",
            "description": "Click an element by name or mark (AT-SPI or OCR), or type into it with set_text. Off-screen elements (state `offscreen`) are scrolled into view first — no manual scrolling needed. Returns verification.visible_change; false means it probably missed.",
            "annotations": { "readOnlyHint": false, "destructiveHint": true },
            "inputSchema": { "type": "object", "properties": {
                "window": win.clone(),
                "name": { "type": "string" },
                "mark": { "type": "integer" },
                "button": { "type": "string", "description": "left | right | middle" },
                "prefer_dbus": { "type": "boolean", "description": "Invoke via D-Bus without moving the mouse" },
                "set_text": { "type": "string" },
                "clicks": { "type": "integer", "description": "2 = double-click (open a folder/file)" },
                "then": then.clone()
            } }
        },
        {
            "name": "pc_eye_input",
            "description": "Raw mouse/keyboard: click, move, drag, scroll, type (Unicode), key (e.g. ctrl+shift+p; several: \"Home Right*9\").",
            "annotations": { "readOnlyHint": false, "destructiveHint": true },
            "inputSchema": { "type": "object", "required": ["op"], "properties": {
                "op": { "type": "string", "description": "click | move | drag | scroll | type | key" },
                "x": { "type": "integer" }, "y": { "type": "integer" },
                "x2": { "type": "integer" }, "y2": { "type": "integer" },
                "dx": { "type": "integer" }, "dy": { "type": "integer" },
                "button": { "type": "string" }, "clicks": { "type": "integer" },
                "text": { "type": "string" }, "keys": { "type": "string" },
                "window": win.clone(),
                "then": then.clone()
            } }
        },
        {
            "name": "pc_eye_ui",
            "description": "Full accessibility tree of a window (bounds, states, values, D-Bus paths) or terminal PTY state. Prefer snapshot.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": { "type": "object", "properties": {
                "window": win.clone(),
                "query": { "type": "string", "description": "Name or role filter" },
                "max_elements": { "type": "integer" }
            } }
        },
        {
            "name": "pc_eye_vision",
            "description": "Screenshot of a window, region or zoom point (image included for zoom/region). marks=true draws numbered boxes; frames=N samples animation.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": { "type": "object", "properties": {
                "window": win.clone(),
                "region": { "type": "array", "items": { "type": "integer" }, "description": "[x,y,w,h]; relative to window if window is given" },
                "zoom": { "type": "array", "items": { "type": "integer" }, "description": "[x,y] center" },
                "marks": { "type": "boolean" },
                "frames": { "type": "integer" },
                "interval_ms": { "type": "integer" },
                "out": { "type": "string", "description": "Save last frame to this path" },
                "include_base64": { "type": "boolean" }
            } }
        },
        {
            "name": "pc_eye_processes",
            "description": "Find processes (also windowless) by name/command-line text or listening port: PID, command line, RAM, listening endpoints.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": { "type": "object", "properties": {
                "match": { "type": "string" },
                "port": { "type": "integer" },
                "limit": { "type": "integer" }
            } }
        },
        {
            "name": "pc_eye_xray",
            "description": "Process tree of a window or PID: open files, TCP/UDP connections, CPU/RAM history, recent errors.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": { "type": "object", "properties": {
                "window": win.clone(),
                "pid": { "type": "integer" }
            } }
        },
        {
            "name": "pc_eye_logs",
            "description": "Merged journald, launched-app stdout/stderr, coredumps (signal, pid) and desktop notifications.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": { "type": "object", "properties": {
                "pid": { "type": "integer" },
                "limit": { "type": "integer" }
            } }
        },
        {
            "name": "pc_eye_context",
            "description": "Large (~25 KB) full report: desktop, system load/GPU, audio/media, event and log history. Use only when snapshot is not enough.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": { "type": "object", "properties": {
                "seq_since": { "type": "integer" }
            } }
        },
        {
            "name": "pc_eye_wait",
            "description": "Wait without sleeping: visual_settle | ui_match (UI/OCR text appears) | log_match | port_open | openwindow | closewindow | activewindow | workspace | event: {event:\"event\", match:\"kind:text\"} waits for the background stream, e.g. match \"file:rapor.pdf\" = download finished, \"unit:failed\", \"journal:error text\". Keep timeout_ms ≤ 60000 and re-check with pc_eye_events.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": { "type": "object", "properties": {
                "event": { "type": "string" },
                "match": { "type": "string" },
                "window": win.clone(),
                "timeout_ms": { "type": "integer" }
            } }
        },
        {
            "name": "pc_eye_window",
            "description": "Window control: focus | close | workspace | movetoworkspace | fullscreen (arg on|max|off|toggle) | float | move | resize.",
            "annotations": { "readOnlyHint": false },
            "inputSchema": { "type": "object", "required": ["action"], "properties": {
                "action": { "type": "string" },
                "window": win.clone(),
                "arg": { "type": "string" },
                "then": then.clone()
            } }
        },
        {
            "name": "pc_eye_launch",
            "description": "Start an app, capture its output, return the new window. diagnose:true watches it for watch_ms (default 5000, max 25000) and returns in ONE call why it exited or crashed (exit code/signal, stack trace, last output) or, if running, its window, listening ports and error lines. Only installed desktop apps (their own options, files, http(s) URLs) and paths the user listed in ~/.config/pc-eye/launch-allow; terminals open without arguments; shells, interpreters and wrappers are refused.",
            "annotations": { "readOnlyHint": false, "destructiveHint": true },
            "inputSchema": { "type": "object", "required": ["command"], "properties": {
                "command": { "type": "array", "items": { "type": "string" } },
                "diagnose": { "type": "boolean" }, "watch_ms": { "type": "integer" },
                "workspace": { "type": "string" },
                "timeout_ms": { "type": "integer" },
                "then": then.clone()
            } }
        },
        {
            "name": "pc_eye_display",
            "description": "Virtual headless outputs isolated from the user's screens: list | create (returns workspace_id) | mode | remove.",
            "annotations": { "readOnlyHint": false },
            "inputSchema": { "type": "object", "required": ["action"], "properties": {
                "action": { "type": "string" },
                "name": { "type": "string" },
                "mode": { "type": "string", "description": "WxH or WxH@R" },
                "position": { "type": "string" },
                "scale": { "type": "number" },
                "then": then.clone()
            } }
        },
        {
            "name": "pc_eye_audio",
            "description": "Audio streams, PCM level, MPRIS media/browser URL; op: play | pause | play-pause | next | previous | stop | set-volume | mute | unmute | toggle-mute | record (arg = ms).",
            "annotations": { "readOnlyHint": false },
            "inputSchema": { "type": "object", "properties": {
                "op": { "type": "string" },
                "arg": { "type": "string" }
            } }
        },
        {
            "name": "pc_eye_browser",
            "description": "Web pages through the browser bridge (Firefox by default; launch with browser:\"chromium\" for Chrome/Chromium/Brave) (reads the DOM in ~20 ms; PREFER this over snapshot/click_ui for anything inside a browser). The bridge is normally connected: just act; only if a call reports no bridge, call `launch` (optional url). FEWEST CALLS: when you know the visible label, act by `name` with no snapshot first ({op:\"click\",name:\"Gönder\"}); several actions go in ONE `run` call. Every action (hover included) returns the page lines it changed — if it started a loading indicator, the result already includes what appeared when loading finished — (or the new page after navigation), plus — when they happen — `errors` (console.error output and exceptions raised by THIS action only — no need to clear or read the console before or after), `dialogs` and `covered_by`: never re-snapshot, read text, call console, or add a `wait` just to verify, and never wait for a text you are guessing. `snapshot` lists `[eN] role \"name\" = \"value\" [states]` in document order (an element belongs to the nearest heading above it); `file` = file input, `draggable` = can be dragged, `img` = image (hover/click it); a `ref` may also be a CSS selector. op: snapshot (query = matching lines (a|b = either), plus the whole section when it matches a heading, plus matching plain text; max, all=also plain text, viewport, scope=ref or CSS selector) | click | type (text, submit; also sets date/time/color inputs and sliders directly: text = the value) | select (option) | check (on) | key (key, times) | hover | scroll (ref | dy | to: top/bottom) | text (main content or ref text; query=only matching lines) | upload (name|ref of the `file` line, path or paths) | drag (name|ref of the source, to: visible text of the target, a ref or a CSS selector — no lookup needed) | wait (text | gone | url, timeout_ms; no condition = wait until the page has loaded; a matched text wait returns the matching line; returns early with idle:true when the page stops changing) | navigate (url, new_tab) | back | forward | reload | tabs | activate | close | eval (code) | console (history; pattern, level:\"error\", since, clear) | network (requests with status and ms; pattern, failed, since, clear) | dialogs (history; accept/text change the standing answer) | launch | status | stop. JS dialogs never block: confirm/prompt are DISMISSED by default — to accept, pass dialog:\"accept\" (prompt: dialog_text:\"..\") on the action that opens it. run: steps:[{op:\"type\",name:\"Ad\",text:\"..\"},{op:\"select\",name:\"Şehir\",option:\"..\"},{op:\"click\",name:\"Gönder\"}] stops at the first failure and returns the changed lines (after:\"full\" whole page, \"none\" nothing). Password and card fields show as [secret]; banking and password-manager sites are refused.",
            "annotations": { "readOnlyHint": false, "destructiveHint": true },
            "inputSchema": { "type": "object", "required": ["op"], "properties": {
                "op": { "type": "string" },
                "browser": { "type": "string", "enum": ["firefox", "chromium", "chrome", "brave"], "description": "launch only" },
                "tab": { "type": "integer" },
                "ref": { "type": "string", "description": "e.g. e12" },
                "name": { "type": "string", "description": "Instead of ref: visible name (no snapshot needed)" },
                "real": { "type": "boolean", "description": "click with the real pointer (sites ignoring JS clicks)" },
                "text": { "type": "string" },
                "url": { "type": "string" },
                "query": { "type": "string" },
                "option": { "type": "string" },
                "key": { "type": "string" },
                "code": { "type": "string" },
                "gone": { "type": "string" },
                "dy": { "type": "integer" },
                "max": { "type": "integer" },
                "on": { "type": "boolean" },
                "all": { "type": "boolean" },
                "viewport": { "type": "boolean" },
                "new_tab": { "type": "boolean" },
                "submit": { "type": "boolean" },
                "timeout_ms": { "type": "integer" },
                "steps": { "type": "array", "items": { "type": "object" } },
                "after": { "type": "string", "enum": ["diff", "full", "none"] },
                "scope": { "type": "string", "description": "snapshot: ref (e12) or CSS selector" },
                "dialog": { "type": "string", "enum": ["accept", "dismiss"], "description": "answer for a confirm/prompt opened by this action (default dismiss)" },
                "dialog_text": { "type": "string", "description": "text to enter into a prompt opened by this action" },
                "path": { "type": "string", "description": "upload: local file path" },
                "to": { "type": "string", "description": "scroll: top/bottom; drag: target ref, selector or visible text" },
                "paths": { "type": "array", "items": { "type": "string" } },
                "pattern": { "type": "string" },
                "times": { "type": "integer", "description": "key: repeat count" },
                "level": { "type": "string" },
                "failed": { "type": "boolean" },
                "accept": { "type": "boolean" },
                "since": { "type": "integer" },
                "limit": { "type": "integer" },
                "clear": { "type": "boolean" }
            } }
        },
        {
            "name": "pc_eye_events",
            "description": "Background event stream since `since` (seq; pass the previous last_seq, or the given next since when `more: true` — nothing is lost between calls): file (Downloads/Desktop written|deleted|moved), journal (warnings+), coredump, unit (systemd service result), network, plus window events. kinds filters, e.g. [\"file\",\"unit\"].",
            "annotations": { "readOnlyHint": true },
            "inputSchema": { "type": "object", "properties": {
                "since": { "type": "integer" },
                "kinds": { "type": "array", "items": { "type": "string" } },
                "limit": { "type": "integer" }
            } }
        },
        {
            "name": "pc_eye_director",
            "description": "freeze | thaw (watchdog) | clipboard (read; text, file or restore_id to write) | binds | use_bind | sequence (legacy; prefer pc_eye_run).",
            "annotations": { "readOnlyHint": false, "destructiveHint": true },
            "inputSchema": { "type": "object", "required": ["op"], "properties": {
                "op": { "type": "string" },
                "pid": { "type": "integer" },
                "max_freeze_ms": { "type": "integer" },
                "text": { "type": "string" },
                "file": { "type": "string" },
                "restore_id": { "type": "string" },
                "steps": { "type": "array", "items": { "type": "object" } },
                "then": then
            } }
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_commands_are_not_silently_changed() {
        assert_eq!(pid_arg(&json!({"pid": 42})).unwrap(), Some(42));
        assert_eq!(pid_arg(&json!({})).unwrap(), None);
        assert!(pid_arg(&json!({"pid": 4294967297u64})).is_err());
        assert!(pid_arg(&json!({"pid": "1"})).is_err());
        assert!(command_arg(&json!({"command": ["sh", null, "x"]})).is_err());
        assert!(command_arg(&json!({"command": "kcalc"})).is_err());
        assert!(tool_call_budget(&json!({"timeout_ms": u64::MAX})) <= Duration::from_secs(700));
        assert!(check_vision_out("/etc/passwd").is_err());
        assert!(check_vision_out("/nonexistent/x.png").is_ok());
    }
    use std::time::Instant;

    #[test]
    fn test_run_with_deadline_returns_error_when_tool_hangs() {
        let started = Instant::now();
        let res: Result<()> = run_with_deadline("slow", Duration::from_millis(100), || {
            std::thread::sleep(Duration::from_secs(5));
            Ok(())
        });
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(res.unwrap_err().to_string().contains("üst süreyi aştı"));
    }

    // "İptal edildi" denen çağrı arkada sürüyordu: süre dolduktan sonra eylem denetimi reddetmeli.
    #[test]
    fn timed_out_tool_cannot_act_afterwards() {
        let (tx, rx) = mpsc::channel();
        let res: Result<()> = run_with_deadline("slow", Duration::from_millis(50), move || {
            let before = crate::director::cancel::check().is_ok();
            std::thread::sleep(Duration::from_millis(250));
            let _ = tx.send((before, crate::director::cancel::check().is_ok()));
            Ok(())
        });
        assert!(res.is_err());
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), (true, false));
    }

    #[test]
    fn test_run_with_deadline_passes_through_fast_result() {
        let res = run_with_deadline("fast", Duration::from_secs(1), || Ok(42));
        assert_eq!(res.unwrap(), 42);
    }

    #[test]
    fn test_tool_call_budget_respects_own_timeout() {
        assert!(tool_call_budget(&json!({})) >= Duration::from_millis(1));
        let long = tool_call_budget(&json!({ "timeout_ms": 120_000 }));
        assert_eq!(long, Duration::from_millis(120_000 + TOOL_TIMEOUT_SLACK_MS));
    }

    #[test]
    fn vision_region_and_zoom_reject_malformed_arguments() {
        assert!(parse_region_arg(&json!({})).unwrap().is_none());
        assert_eq!(
            parse_region_arg(&json!({ "region": [1, 2, 30, 40] })).unwrap(),
            Some([1, 2, 30, 40])
        );
        assert!(parse_region_arg(&json!({ "region": [1, 2, 3] })).is_err());
        assert!(parse_region_arg(&json!({ "region": [1, 2, 3, "x"] })).is_err());
        assert!(parse_region_arg(&json!({ "region": "10,20,30,40" })).is_err());
        assert_eq!(
            parse_zoom_arg(&json!({ "zoom": [10, 20] })).unwrap(),
            Some([10, 20])
        );
        assert!(parse_zoom_arg(&json!({ "zoom": [10] })).is_err());
        assert!(parse_zoom_arg(&json!({ "zoom": [10, 20, 30] })).is_err());
    }
}

/// Programdan hemen sonra gelen tekil `click_ui` (ör. ayrı basılan Gönder) tarif izine eklenir.
fn note_click_for_recipes(
    win: Option<&str>,
    name_q: Option<&str>,
    set_text: Option<&str>,
    button: &str,
    rec: &crate::director::input::ActionReceipt,
) {
    let missed = rec.verification.as_ref().map_or(false, |v| !v.visible_change);
    let name = name_q.map(String::from).or_else(|| {
        let rest = rec.target.split_once("] ").map(|(_, r)| r)?;
        Some(rest.rsplit_once(" (").map_or(rest, |(n, _)| n).trim().to_string()).filter(|n| !n.is_empty())
    });
    let (Some(name), false, "left") = (name, missed, button) else {
        crate::director::recipes::break_trail();
        return;
    };
    let step = match set_text {
        Some(t) => json!({ "set": name, "text": t }),
        None => json!({ "click": name }),
    };
    // Tarif kaydı tıklamanın sonucunu beklemez: pencerenin yeniden okunması (~40 ms) ajanın
    // yanıtını geciktirmesin. Sıra korunur: kayıtlar tek iş parçacığında, geliş sırasıyla işlenir.
    let win = win.map(String::from);
    let _ = recipe_worker().send(Box::new(move || {
        let Ok(ui) = inspect_window_ui(win.as_deref(), None, 80) else { return };
        let names: Vec<String> = ui.elements.iter().map(|e| e.name.clone()).collect();
        crate::director::recipes::record(&ui.window_address, &ui.window_class, None, &[step], &names);
    }));
}

type Job = Box<dyn FnOnce() + Send>;

fn recipe_worker() -> std::sync::mpsc::Sender<Job> {
    static TX: std::sync::OnceLock<std::sync::Mutex<std::sync::mpsc::Sender<Job>>> = std::sync::OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        std::thread::spawn(move || {
            for job in rx {
                job();
            }
        });
        std::sync::Mutex::new(tx)
    })
    .lock()
    .map(|g| g.clone())
    .unwrap_or_else(|p| p.into_inner().clone())
}

/// Otomatik delta: ajanlar isteğe bağlı `since`'i kendiliğinden kullanmıyordu (ölçüm 045024). Bu
/// oturumda aynı pencereye yakın zamanda tam snapshot verildiyse yalnız değişenler döner; mark'lar
/// kararlı olduğu için ajanın elindeki önceki liste geçerli kalır. `full` tam liste.
fn auto_snapshot(
    win: Option<&str>,
    max: usize,
    icons: bool,
    seq_since: Option<u64>,
    since: Option<u64>,
    full: bool,
) -> Result<Value> {
    let window_key = win.unwrap_or("").to_string();
    let since = since.or_else(|| {
        if full {
            return None;
        }
        let last = LAST_SNAP.lock().ok()?;
        last.get(&window_key).filter(|(_, at)| at.elapsed() < AUTO_DELTA_WINDOW).map(|(id, _)| *id)
    });
    let mut snap = crate::eyes::snapshot::build_snapshot(win, max, icons, seq_since, since)?;
    crate::director::recipes::annotate_snapshot(&mut snap);
    if let (Some(id), Ok(mut last)) = (snap["snap"].as_u64(), LAST_SNAP.lock()) {
        last.insert(window_key, (id, std::time::Instant::now()));
    }
    Ok(snap)
}

/// Eylemden sonraki durum (`then: snapshot`): delta olarak (eskiden her seferinde ~3,5 KB tam liste).
/// Eylem pencereyi kapattıysa (diyalogda Tamam, sihirbazda sonraki adım) kısa süre yeni pencereyi
/// bekleyip ona bakar: ajan "pencere kayboldu" görüp ayrıca tam snapshot istiyordu.
fn after_action_snapshot(win: Option<&str>) -> Result<Value> {
    let snap = auto_snapshot(win, 40, false, None, None, false)?;
    let target_gone = snap["target"].get("error").is_some();
    if !target_gone || win.is_none() {
        return Ok(snap);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(150));
        let again = auto_snapshot(win, 40, false, None, None, true)?;
        if again["target"].get("error").is_none() {
            return Ok(again);
        }
    }
    // Aynı adla açılan pencere yok: odaktaki pencereye bak.
    let mut focused = auto_snapshot(None, 40, false, None, None, true)?;
    focused["note"] = json!("The window you acted on closed; this is the focused window now.");
    Ok(focused)
}
