//! Eylem programı (`pc_eye_run`): beklentili adım dizisi tek çağrıda.
//!
//! Ajan her adımda modele dönüp "şimdi ne yapayım" diye sormak yerine bir kez planlar: adımları
//! ve her adımdan sonra görmesi gerekeni (`expect`) yazar. Yürütücü adımları sırayla çalıştırır,
//! her birini doğrular ve ilk sapmada durup o anki kompakt durumu döner. Ölçüm: form doldurma
//! 7–14 tur sürüyordu; program ile bir planlama + bir doğrulama turu.

use crate::director::input::{click_ui_element_ext, press_key_combo, type_text};
use crate::director::recipes;
use crate::director::wait::wait_for_condition;
use crate::eyes::a11y_events::with_fresh_reads;
use crate::eyes::ui_atspi::inspect_window_ui;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::thread;
use std::time::{Duration, Instant};

const DEFAULT_EXPECT_MS: u64 = 3000;
const MAX_STEPS: usize = 40;

/// Hedef: `"Gönder"` (ad) ya da `{"mark": 7}` / `{"name": "Gönder"}`.
fn target(v: &Value) -> Result<(Option<String>, Option<usize>)> {
    match v {
        Value::String(name) => Ok((Some(name.clone()), None)),
        Value::Object(o) => Ok((
            o.get("name").and_then(Value::as_str).map(String::from),
            o.get("mark").and_then(Value::as_u64).map(|m| m as usize),
        )),
        _ => Err(anyhow!("hedef ad (metin) ya da {{\"mark\": N}} olmalı")),
    }
    .and_then(|(n, m)| {
        if n.is_none() && m.is_none() {
            Err(anyhow!("hedefte name ya da mark yok"))
        } else {
            Ok((n, m))
        }
    })
}

fn describe(name: &Option<String>, mark: Option<usize>) -> String {
    match (name, mark) {
        (Some(n), _) => n.clone(),
        (None, Some(m)) => format!("#{}", m),
        _ => String::new(),
    }
}

/// Penceredeki eleman adları (taze okuma): beklenen metnin yerine ne çıktığını görmek için.
fn visible_names(window: Option<&str>) -> Option<std::collections::BTreeSet<String>> {
    visible_names_capped(window).map(|(names, _)| names)
}

/// Adlar ve listenin 150 sınırında kesilip kesilmediği. Kesilme ham eleman sayısından anlaşılır:
/// adsız ve yinelenen elemanlar kümede kaybolduğu için kümenin boyu yanıltıyordu.
fn visible_names_capped(window: Option<&str>) -> Option<(std::collections::BTreeSet<String>, bool)> {
    with_fresh_reads(|| inspect_window_ui(window, None, 150)).ok().map(|ui| {
        let capped = ui.elements.len() >= 140;
        (ui.elements.into_iter().map(|e| e.name).filter(|n| !n.is_empty()).collect(), capped)
    })
}

/// Beklenen metni filtreli taze okumayla tüm ağaçta arar: `visible_names` ilk 150 elemanla
/// sınırlı olduğu için uzun listelerde metin kaçıyordu (`wait` adımı da filtreyle arıyor).
fn text_visible(window: Option<&str>, text: &str) -> bool {
    let needle = crate::eyes::fold(text);
    with_fresh_reads(|| inspect_window_ui(window, Some(text), 10))
        .map(|ui| ui.elements.iter().any(|e| crate::eyes::fold(&e.name).contains(&needle)))
        .unwrap_or(false)
}

/// Değişim oturduktan sonra bu kadar beklenir; beklenen metin hâlâ yoksa erken bırakılır.
const SETTLED_FAIL_MS: u64 = 1200;

/// Metin görünene ya da kaybolana kadar taze okumayla bekler. Ekran değişip durulduğu hâlde metin
/// gelmediyse süreyi doldurmadan biter ve yerine çıkan metni söyler ("Hata: Telefon 10 haneli
/// olmalı"): başarısız beklenti her seferinde tam 3 sn sürüyor, ajan nedenini ayrıca arıyordu.
fn wait_text_with_baseline(
    window: Option<&str>,
    text: &str,
    timeout_ms: u64,
    baseline: Option<&std::collections::BTreeSet<String>>,
) -> Result<u64> {
    let start = Instant::now();
    let needle = crate::eyes::fold(text);
    let mut last_names = baseline.cloned();
    let mut last_change: Option<Instant> = None;
    loop {
        let read = visible_names_capped(window);
        let capped = read.as_ref().map_or(true, |(_, capped)| *capped);
        let names = read.map(|(names, _)| names);
        if let Some(n) = &names {
            if n.iter().any(|x| crate::eyes::fold(x).contains(&needle)) {
                return Ok(start.elapsed().as_millis() as u64);
            }
            if last_names.as_ref() != Some(n) {
                if last_names.is_some() {
                    last_change = Some(Instant::now());
                }
                last_names = Some(n.clone());
            }
        }
        // Liste 150 sınırına dayandıysa metin kesilen kısımda olabilir: yalnız o zaman filtreli
        // ikinci okuma yapılır (her yoklamada ek okuma beklentiyi yavaşlatırdı).
        if capped && text_visible(window, text) {
            return Ok(start.elapsed().as_millis() as u64);
        }
        // Çağıran açıkça daha uzun süre istediyse erken "duruldu" çıkışı beklemeyi kesmesin.
        let settled = timeout_ms <= DEFAULT_EXPECT_MS
            && last_change.map_or(false, |t| t.elapsed() >= Duration::from_millis(SETTLED_FAIL_MS));
        if settled || start.elapsed() >= Duration::from_millis(timeout_ms) {
            let appeared: Vec<String> = match (baseline, &last_names) {
                (Some(b), Some(n)) => n.difference(b).take(6).cloned().collect(),
                _ => Vec::new(),
            };
            return Err(if appeared.is_empty() {
                anyhow!("`{}` {} ms içinde görünmedi", text, start.elapsed().as_millis())
            } else {
                anyhow!("`{}` görünmedi; bunun yerine çıkan: {:?}", text, appeared)
            });
        }
        thread::sleep(Duration::from_millis(120));
    }
}

/// Hedef pencere hâlâ açık mı: `gone` beklentisinde okuma hatası "pencere kapandı" demek olabilir.
fn window_open(window: Option<&str>) -> bool {
    let Some(addr) = window else { return true };
    let Ok(desktop) = crate::eyes::compositor::capture_desktop_state() else { return true };
    crate::eyes::compositor::resolve_window_ref(addr, &desktop.windows).is_ok()
}

/// Metin görünene ya da kaybolana kadar taze okumayla bekler.
fn wait_text(window: Option<&str>, text: &str, gone: bool, timeout_ms: u64) -> Result<u64> {
    let start = Instant::now();
    if !gone {
        wait_for_condition("ui_match", Some(text), window, timeout_ms)?;
        return Ok(start.elapsed().as_millis() as u64);
    }
    let needle = crate::eyes::fold(text);
    // `timeout_ms: 0` bile en az bir yoklama yapsın (wait_for_condition da en az 100 ms bekliyor).
    while start.elapsed() < Duration::from_millis(timeout_ms.max(100)) {
        let present = match with_fresh_reads(|| inspect_window_ui(window, Some(text), 10)) {
            Ok(ui) => ui.elements.iter().any(|e| crate::eyes::fold(&e.name).contains(&needle)),
            // Hedef pencere kapandıysa metin de onunla gitti: kaybolmuş sayılır, süre beklenmez.
            Err(_) if !window_open(window) => return Ok(start.elapsed().as_millis() as u64),
            Err(_) => true,
        };
        if !present {
            return Ok(start.elapsed().as_millis() as u64);
        }
        thread::sleep(Duration::from_millis(150));
    }
    Err(anyhow!("`{}` {} ms içinde kaybolmadı", text, timeout_ms))
}

/// Adımın beklentisi: `"Kaydedildi"` | `{"text": ".."}` | `{"gone": ".."}` (+ `timeout_ms`).
fn check_expect(
    window: Option<&str>,
    step: &Value,
    baseline: Option<&std::collections::BTreeSet<String>>,
) -> Result<Option<String>> {
    let top_gone;
    let exp = match step.get("expect") {
        Some(e) => e,
        // Beklenti yanlışlıkla adımın üst düzeyine yazılırsa (`{"click":"Tamam","gone":".."}`)
        // sessizce yutulmasın: `expect` yerine değerlendirilir.
        None => match step.get("gone") {
            Some(g) => {
                top_gone = json!({ "gone": g.as_str().ok_or_else(|| anyhow!("gone metin olmalı"))? });
                &top_gone
            }
            None => return Ok(None),
        },
    };
    let timeout = step
        .get("timeout_ms")
        .or_else(|| exp.get("timeout_ms"))
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_EXPECT_MS);
    let (text, gone) = match exp {
        Value::String(t) => (t.as_str(), false),
        Value::Object(o) => match (o.get("text").and_then(Value::as_str), o.get("gone").and_then(Value::as_str)) {
            // İkisi birlikte verilirse hangisinin geçerli olduğu belirsiz: sessizce birini seçme.
            (Some(_), Some(_)) => return Err(anyhow!("expect: text ve gone birlikte verilemez")),
            (Some(t), _) => (t, false),
            (None, Some(g)) => (g, true),
            _ => return Err(anyhow!("expect: text ya da gone gerekli")),
        },
        _ => return Err(anyhow!("expect metin ya da nesne olmalı")),
    };
    let ms = if gone { wait_text(window, text, true, timeout)? } else { wait_text_with_baseline(window, text, timeout, baseline)? };
    Ok(Some(format!("{} `{}` ({} ms)", if gone { "kayboldu" } else { "göründü" }, text, ms)))
}

/// Makbuzdaki `[mark] ad (rol)` hedefinden eleman adı: tarif mark'la değil adla saklanır.
fn receipt_name(target: &str) -> Option<String> {
    let rest = target.split_once("] ").map(|(_, r)| r)?;
    let name = rest.rsplit_once(" (").map_or(rest, |(n, _)| n).trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Adımın tarife yazılacak hali: mark yerine çözülmüş ad (çözülemezse `None`: iz kopar).
fn portable_target(name: &Option<String>, r: &crate::director::input::ActionReceipt) -> Option<String> {
    name.clone().or_else(|| receipt_name(&r.target))
}

/// `label` adlı denetimin şu anki değeri `option` mı?
fn shows_value(window: Option<&str>, label: &str, option: &str) -> bool {
    let want = crate::eyes::fold(option);
    crate::eyes::ui_atspi::inspect_window_ui(window, Some(label), 20)
        .map_or(false, |ui| ui.elements.iter().any(|e| e.value.as_deref().map_or(false, |v| crate::eyes::fold(v) == want)))
}

struct StepOutcome {
    op: String,
    target: String,
    note: String,
    /// Tarif için taşınabilir adım; `None` ise bu program tarif olarak saklanmaz.
    portable: Option<Value>,
}

fn run_step(window: Option<&str>, step: &Value, allow_protected: bool) -> Result<StepOutcome> {
    let note_of = |r: &crate::director::input::ActionReceipt| match &r.verification {
        Some(v) if !v.visible_change => "görünür değişiklik yok".to_string(),
        _ => "ok".to_string(),
    };
    let done = |op: &str, target: String, note: String, portable: Option<Value>| StepOutcome {
        op: op.into(),
        target,
        note,
        portable,
    };
    if let Some(t) = step.get("click") {
        let (name, mark) = target(t)?;
        let r = click_ui_element_ext(window, name.as_deref(), mark, "left", false, None, allow_protected)?;
        let portable = portable_target(&name, &r).map(|n| json!({ "click": n }));
        return Ok(done("click", describe(&name, mark), note_of(&r), portable));
    }
    if let Some(t) = step.get("open") {
        let (name, mark) = target(t)?;
        let r = crate::director::input::click_ui_element_n(window, name.as_deref(), mark, "left", false, None, allow_protected, 2)?;
        let portable = portable_target(&name, &r).map(|n| json!({ "open": n }));
        return Ok(done("open", describe(&name, mark), note_of(&r), portable));
    }
    if let Some(t) = step.get("set") {
        let (name, mark) = target(t)?;
        let text = step.get("text").and_then(Value::as_str).ok_or_else(|| anyhow!("set için text gerekli"))?;
        let r = click_ui_element_ext(window, name.as_deref(), mark, "left", false, Some(text), allow_protected)?;
        let portable = portable_target(&name, &r).map(|n| json!({ "set": n, "text": text }));
        let note = match (note_of(&r), &name) {
            (n, Some(label)) if n != "ok" && shows_value(window, label, text) => "ok".into(),
            (n, _) => n,
        };
        return Ok(done("set", describe(&name, mark), note, portable));
    }
    if let Some(t) = step.get("select") {
        let (name, mark) = target(t)?;
        let option = step.get("option").and_then(Value::as_str).ok_or_else(|| anyhow!("select için option gerekli"))?;
        // Ad bir etikete denk geliyorsa (GTK4 DropDown'un adı seçili değeridir) yanındaki seçici açılır.
        let chooser = match (&name, mark) {
            (Some(n), None) => crate::director::input::resolve_chooser(window, n),
            _ => None,
        };
        let opened = match chooser {
            Some(m) => click_ui_element_ext(window, None, Some(m), "left", false, None, allow_protected)?,
            None => click_ui_element_ext(window, name.as_deref(), mark, "left", false, None, allow_protected)?,
        };
        // Açılır liste ayrı bir açılır yüzeyde belirir; seçenek görünene kadar bekle.
        wait_for_condition("ui_match", Some(option), window, 2000)?;
        let r = click_ui_element_ext(window, Some(option), None, "left", false, None, allow_protected)?;
        let portable = portable_target(&name, &opened).map(|n| json!({ "select": n, "option": option }));
        // Liste kapanınca yalnız bir iki sözcük değişir ve görüntü farkı bunu kaçırabilir: değere bak.
        let note = match (note_of(&r), &name) {
            (n, Some(label)) if n != "ok" && shows_value(window, label, option) => "ok".into(),
            (n, _) => n,
        };
        return Ok(done("select", format!("{} → {}", describe(&name, mark), option), note, portable));
    }
    if let Some(text) = step.get("type").and_then(Value::as_str) {
        type_text(text, window, allow_protected)?;
        crate::director::input::settle_after_input();
        return Ok(done("type", String::new(), "ok".into(), Some(json!({ "type": text }))));
    }
    if let Some(keys) = step.get("key").and_then(Value::as_str) {
        press_key_combo(keys, window, allow_protected)?;
        crate::director::input::settle_after_input();
        return Ok(done("key", keys.to_string(), "ok".into(), Some(json!({ "key": keys }))));
    }
    if let Some(text) = step.get("wait").and_then(Value::as_str) {
        let timeout = step.get("timeout_ms").and_then(Value::as_u64).unwrap_or(DEFAULT_EXPECT_MS);
        let ms = wait_text(window, text, false, timeout)?;
        return Ok(done("wait", text.to_string(), format!("{} ms", ms), Some(json!({ "wait": text }))));
    }
    Err(anyhow!("bilinmeyen adım: click | open | set | select | type | key | wait bekleniyor"))
}

/// Programı yürütür. Dönüş: adım özetleri, ilk hata (varsa) ve son kompakt durum.
pub fn run_program(program: &Value, allow_protected: bool) -> Result<Value> {
    let window = program.get("window").and_then(Value::as_str);
    // `recipe` + `args`: kayıtlı bir akışı yeniden oynat.
    let mut pinned = None;
    let replay = match program.get("recipe").and_then(Value::as_str) {
        Some(key) => {
            let recipe = recipes::find(key)?;
            let desktop = crate::eyes::compositor::capture_desktop_state()?;
            let address = match window {
                Some(w) => crate::eyes::compositor::resolve_window_ref(w, &desktop.windows)?,
                None => desktop.active_window_address.clone().unwrap_or_default(),
            };
            let class = desktop.windows.iter().find(|w| w.address == address).map(|w| w.class.as_str());
            let class = class.unwrap_or_default().to_string();
            recipes::check_site(&recipe, &class, &address)?;
            let empty = serde_json::Map::new();
            let args = program.get("args").and_then(Value::as_object).unwrap_or(&empty);
            let steps = recipes::instantiate(&recipe, args)?;
            let id = recipe["id"].as_str().unwrap_or(key).to_string();
            pinned = Some((recipe, class, address));
            Some((id, steps))
        }
        None => None,
    };
    // Tarif, denetlenen pencerede oynar: odak ya da başlık değişse de hedef kaymaz.
    let window = pinned.as_ref().map(|(_, _, a)| a.as_str()).or(window);
    let start_site = if replay.is_none() { browser_site(window) } else { None };
    let steps = match &replay {
        Some((_, steps)) => steps,
        None => program
            .get("steps")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("program: steps (ya da recipe) gerekli"))?,
    };
    if steps.len() > MAX_STEPS {
        return Err(anyhow!("en fazla {} adım", MAX_STEPS));
    }

    let started = Instant::now();
    let mut results = Vec::new();
    let mut failure = None;
    let mut portable: Option<Vec<Value>> = Some(Vec::new());
    for (i, step) in steps.iter().enumerate() {
        let step_started = Instant::now();
        // Beklentili adımda önceki durum: beklenen metin yerine ne çıktığını söyleyebilmek için.
        let baseline = step.get("expect").and_then(|_| visible_names(window));
        let allowed = match &pinned {
            Some((recipe, class, address)) if step.get("wait").is_none() => recipes::check_site(recipe, class, address),
            _ => Ok(()),
        };
        let outcome = allowed
            .and_then(|_| run_step(window, step, allow_protected))
            .and_then(|o| Ok((o, check_expect(window, step, baseline.as_ref())?)));
        let ms = step_started.elapsed().as_millis() as u64;
        match outcome {
            Ok((o, expect)) => {
                let mut r = json!({ "step": i + 1, "op": o.op, "ok": true, "ms": ms });
                if !o.target.is_empty() {
                    r["target"] = json!(o.target);
                }
                if o.note != "ok" {
                    r["note"] = json!(o.note);
                }
                if let Some(e) = expect {
                    r["expect"] = json!(e);
                }
                results.push(r);
                // Iskalamış olabilecek bir tıklama tarife girmez.
                portable = match (portable, o.portable, o.note.starts_with("görünür değişiklik yok")) {
                    (Some(mut acc), Some(mut p), false) => {
                        for k in ["expect", "gone", "timeout_ms"] {
                            if let Some(v) = step.get(k) {
                                p[k] = v.clone();
                            }
                        }
                        acc.push(p);
                        Some(acc)
                    }
                    _ => None,
                };
            }
            Err(e) => {
                results.push(json!({ "step": i + 1, "ok": false, "ms": ms, "error": e.to_string() }));
                failure = Some(i + 1);
                break;
            }
        }
    }

    let mut out = json!({
        "ok": failure.is_none(),
        "completed": results.iter().filter(|r| r["ok"] == true).count(),
        "total": steps.len(),
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "steps": results,
    });
    if let Some(i) = failure {
        out["failed_step"] = json!(i);
        out["hint"] = json!("Program durdu; aşağıdaki durumdan devam et (kalan adımları yeni programla gönder).");
    }
    // Son durum her zaman eklenir: ajanın ayrı bir snapshot turuna ihtiyacı kalmasın.
    if let Ok(snap) = crate::eyes::snapshot::build_snapshot(window, 40, false, None, None) {
        if failure.is_none() {
            learn(&snap, replay.as_ref(), portable, start_site.as_deref());
        }
        out["after"] = snap;
    }
    if let Some((id, _)) = &replay {
        out["recipe"] = json!(id);
    }
    Ok(out)
}

/// Hedef bir tarayıcı penceresiyse açık sayfanın sitesi.
fn browser_site(window: Option<&str>) -> Option<String> {
    let desktop = crate::eyes::compositor::capture_desktop_state().ok()?;
    let address = match window {
        Some(w) => crate::eyes::compositor::resolve_window_ref(w, &desktop.windows).ok()?,
        None => desktop.active_window_address.clone()?,
    };
    let win = desktop.windows.iter().find(|w| w.address == address)?;
    if !crate::eyes::ui_atspi::is_browser_window(&win.class) {
        return None;
    }
    recipes::site_when_loaded(&address, 1000)
}

/// Başarılı programı tarif hafızasına işler (ya da oynatılan tarifin kullanımını sayar).
fn learn(after: &Value, replay: Option<&(String, Vec<Value>)>, portable: Option<Vec<Value>>, start_site: Option<&str>) {
    let target = &after["target"];
    let (Some(address), Some(class)) = (target["address"].as_str(), target["class"].as_str()) else {
        return;
    };
    match (replay, portable) {
        (Some((id, concrete)), _) => recipes::note_replay(address, class, id, concrete.clone()),
        (None, Some(steps)) => {
            let names: Vec<String> = target["elements"]
                .as_array()
                .map(|a| a.iter().filter_map(|e| e["name"].as_str().map(String::from)).collect())
                .unwrap_or_default();
            recipes::record(address, class, start_site, &steps, &names);
        }
        (None, None) => recipes::break_trail(),
    }
}

#[cfg(test)]
mod tests {
    use super::{check_expect, receipt_name};

    #[test]
    fn receipt_name_strips_mark_and_role() {
        assert_eq!(receipt_name("[7] Gönder (push button)").as_deref(), Some("Gönder"));
        assert_eq!(receipt_name("[3] Ad (Soyad) (entry)").as_deref(), Some("Ad (Soyad)"));
        assert_eq!(receipt_name("[3]  (entry)"), None);
    }

    // `text` ve `gone` birlikte verilirse hangisinin geçerli olduğu belirsiz: hata dönmeli.
    #[test]
    fn expect_rejects_text_and_gone_together() {
        let step = serde_json::json!({ "click": "Tamam", "expect": { "text": "A", "gone": "B" } });
        assert!(check_expect(None, &step, None).is_err());
    }
}
