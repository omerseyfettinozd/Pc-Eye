//! Tarif hafızası: başarılı eylem dizilerini yeniden oynatılabilir hale getirir.
//!
//! Ajanın bir kez çözdüğü iş (formu doldur, gönder) bir dahaki sefere tek çağrı olmalı; sabit
//! işler hiç modele gitmeden `pc-eye recipe run` ile (ör. bir Hyprland kısayolundan) oynatılabilir.
//!
//! - Kayıt: başarılı `pc_eye_run` programları ve aynı pencereye hemen ardından gelen başarılı
//!   `click_ui` eylemleri bir "iz" oluşturur; iz iki adımı geçince tarif olarak saklanır.
//! - Hedefler mark yerine eleman adıyla saklanır (mark'lar oturuma bağlıdır).
//! - Yazılan değerler diske yazılmaz: `set`/`select`/`type` değerleri parametre olur.
//! - Pencere başlığı değil sınıf + gerekli eleman adları eşleşir: aynı form farklı başlıkla da tanınır.

use anyhow::{anyhow, Result};
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_RECIPES: usize = 200;
/// Bir eylemin önceki ize eklenmesi için azami ara (ajan turu + araç süresi).
const TRAIL_GAP: Duration = Duration::from_secs(120);
const MAX_TRAIL_STEPS: usize = 40;
/// Snapshot'ta gösterilen en fazla tarif sayısı.
const MAX_SUGGESTED: usize = 3;

/// `PC_EYE_RECIPES` (dosya yolu) ölçüm setinin her görevi temiz hafızayla başlatması içindir.
pub fn store_path() -> PathBuf {
    if let Ok(p) = std::env::var("PC_EYE_RECIPES") {
        return PathBuf::from(p);
    }
    let base = std::env::var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share"));
    base.join("pc-eye").join("recipes.json")
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// `recipes.json.lock` üzerinde flock tutan kilit; bırakılınca (Drop) kilidi çözer.
struct StoreLock {
    file: std::fs::File,
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        let fd = std::os::unix::io::AsRawFd::as_raw_fd(&self.file);
        unsafe { libc::flock(fd, libc::LOCK_UN) };
    }
}

/// Oku-değiştir-yaz bölgesini süreçler arası kilitler (daemon ile ayrı CLI süreçleri yarışmasın).
fn lock_store() -> Result<StoreLock> {
    let path = store_path().with_extension("json.lock");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::OpenOptions::new().create(true).write(true).open(&path)?;
    let fd = std::os::unix::io::AsRawFd::as_raw_fd(&file);
    if unsafe { libc::flock(fd, libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(StoreLock { file })
}

pub fn load() -> Vec<Value> {
    std::fs::read_to_string(store_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("recipes").and_then(Value::as_array).cloned())
        .unwrap_or_default()
}

fn save_all(mut recipes: Vec<Value>) -> Result<()> {
    if recipes.len() > MAX_RECIPES {
        // En uzun süredir kullanılmayanlar düşer.
        recipes.sort_by_key(|r| std::cmp::Reverse(r["last_used"].as_u64().unwrap_or(0)));
        recipes.truncate(MAX_RECIPES);
    }
    let path = store_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(&json!({ "version": 1, "recipes": recipes }))?;
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// FNV-1a: kimlik Rust sürümünden bağımsız kalsın (DefaultHasher kararlı değildir).
fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 0x811c9dc5;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    h
}

fn step_target(step: &Value) -> Option<(&'static str, &str)> {
    for op in ["click", "open", "set", "select"] {
        if let Some(t) = step.get(op).and_then(Value::as_str) {
            return Some((op, t));
        }
    }
    None
}

/// Somut adımlardan (gerçek değerlerle) parametreli tarif adımları çıkarır.
/// Dönüş: (adımlar, parametre adları sırasıyla).
pub fn parametrize(steps: &[Value]) -> (Vec<Value>, Vec<String>) {
    let mut params: Vec<String> = Vec::new();
    let mut values: Vec<(String, String)> = Vec::new();
    let fresh = |base: &str, params: &mut Vec<String>| {
        // Ad güvenilmeyen arayüzden gelir: süslü parantez yer tutucuyu bozardı.
        let mut name = base.replace(['{', '}'], " ").trim().to_string();
        if name.is_empty() {
            name = "text".into();
        }
        let mut n = 2;
        let root = name.clone();
        while params.contains(&name) {
            name = format!("{}_{}", root, n);
            n += 1;
        }
        params.push(name.clone());
        name
    };

    let mut out = Vec::new();
    for step in steps {
        let mut s = step.clone();
        let obj = s.as_object_mut().expect("adım nesnedir");
        let field = if obj.contains_key("set") {
            Some(("set", "text"))
        } else if obj.contains_key("select") {
            Some(("select", "option"))
        } else if obj.contains_key("type") {
            Some(("type", "type"))
        } else {
            None
        };
        if let Some((op, field)) = field {
            if let Some(val) = obj.get(field).and_then(Value::as_str).map(String::from) {
                let base = if op == "type" { "text".to_string() } else { obj[op].as_str().unwrap_or("").to_string() };
                let p = fresh(&base, &mut params);
                obj.insert(field.into(), json!(format!("{{{}}}", p)));
                values.push((p, val));
            }
        }
        out.push(s);
    }
    // Beklenen metin girilen değeri içeriyorsa ("Kaydedildi: Ali") o da parametreye bağlanır.
    for s in out.iter_mut() {
        for key in ["expect", "wait", "gone"] {
            if let Some(text) = s.get(key).and_then(Value::as_str).map(String::from) {
                s[key] = json!(bind_values(&text, &values));
            } else if let Some(o) = s.get_mut(key).and_then(Value::as_object_mut) {
                for k in ["text", "gone"] {
                    if let Some(t) = o.get(k).and_then(Value::as_str).map(String::from) {
                        o.insert(k.into(), json!(bind_values(&t, &values)));
                    }
                }
            }
        }
    }
    (out, params)
}

fn bind_values(text: &str, values: &[(String, String)]) -> String {
    let mut t = text.to_string();
    for (p, v) in values {
        if v.chars().count() >= 2 {
            t = replace_word(&t, v, &format!("{{{}}}", p));
        }
    }
    t
}

/// `needle`'ı yalnız alfasayısal olmayan sınırlarla çevrili olduğu yerlerde değiştirir; böylece
/// iki karakterlik bir değer başka bir kelimenin ortasında (`el` → `elemanı`) eşleşmez.
fn replace_word(haystack: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return haystack.to_string();
    }
    let mut out = String::with_capacity(haystack.len());
    let mut rest = haystack;
    while let Some(pos) = rest.find(needle) {
        let end = pos + needle.len();
        let bounded = rest[..pos].chars().next_back().map_or(true, |c| !c.is_alphanumeric())
            && rest[end..].chars().next().map_or(true, |c| !c.is_alphanumeric());
        if bounded {
            out.push_str(&rest[..pos]);
            out.push_str(with);
        } else {
            out.push_str(&rest[..end]);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Parametreleri yerine koyar; eksik parametre hata verir.
pub fn instantiate(recipe: &Value, args: &Map<String, Value>) -> Result<Vec<Value>> {
    let params: Vec<String> = recipe["params"]
        .as_array()
        .map(|a| a.iter().filter_map(|p| p.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let missing: Vec<&String> = params.iter().filter(|p| !args.contains_key(p.as_str())).collect();
    if !missing.is_empty() {
        return Err(anyhow!(
            "tarif `{}` için eksik args: {:?} (beklenen: {:?})",
            recipe["id"].as_str().unwrap_or("?"),
            missing,
            params
        ));
    }
    // Tek geçişli yer tutucu değiştirme: konan değer yeniden taranmaz, böylece bir parametrenin
    // değeri başka bir yer tutucu içerse bile zincirleme genişleme (yer tutucu enjeksiyonu) olmaz.
    let subst = |s: &str| {
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(start) = rest.find('{') {
            out.push_str(&rest[..start]);
            match rest[start + 1..].find('}') {
                Some(end) => {
                    let name = &rest[start + 1..start + 1 + end];
                    if let Some(i) = params.iter().position(|p| p.as_str() == name) {
                        let v = match &args[params[i].as_str()] {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        out.push_str(&v);
                    } else {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                    rest = &rest[start + 1 + end + 1..];
                }
                None => {
                    out.push_str(&rest[start..]);
                    rest = "";
                }
            }
        }
        out.push_str(rest);
        out
    };
    fn walk(v: &Value, f: &dyn Fn(&str) -> String) -> Value {
        match v {
            Value::String(s) => Value::String(f(s)),
            Value::Array(a) => Value::Array(a.iter().map(|x| walk(x, f)).collect()),
            Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), walk(x, f))).collect()),
            other => other.clone(),
        }
    }
    let steps = recipe["steps"].as_array().ok_or_else(|| anyhow!("tarifte adım yok"))?;
    // Yalnız `parametrize`ın doldurduğu alanlar: hedef adı ("Sil {Email}") parametreyle değişmesin.
    Ok(steps
        .iter()
        .map(|s| match s {
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, v)| {
                        let bound = matches!(k.as_str(), "text" | "option" | "type" | "expect" | "wait" | "gone");
                        (k.clone(), if bound { walk(v, &subst) } else { v.clone() })
                    })
                    .collect(),
            ),
            other => other.clone(),
        })
        .collect())
}

/// "set Ad Soyad → click Gönder": ajanın tarifin işine uyup uymadığına karar vermesi için.
pub fn describe_steps(steps: &[Value]) -> String {
    steps
        .iter()
        .map(|s| match step_target(s) {
            Some((op, t)) => format!("{} {}", op, t),
            None => s
                .as_object()
                .and_then(|o| o.iter().find(|(k, _)| !matches!(k.as_str(), "expect" | "timeout_ms")))
                .map(|(k, v)| format!("{} {}", k, v.as_str().unwrap_or("")))
                .unwrap_or_default(),
        })
        .collect::<Vec<_>>()
        .join(" → ")
}

/// Tarayıcı tarifi yalnız kaydedildiği sitede geçerli: genel adlar ("E-posta", "Gönder") başka bir
/// sitede de eşleşir ve oraya yazdırırdı. Diş (port) sayılmaz; yerel dosyada site `file`.
fn site_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme.eq_ignore_ascii_case("file") {
        return Some("file".into());
    }
    let secure = scheme.eq_ignore_ascii_case("https");
    if !secure && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    // Tarayıcılar `\\` karakterini de yol ayırıcısı sayar.
    let authority = rest.split(['/', '\\', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = if host.starts_with('[') { host.split(']').next()? } else { host.split(':').next()? };
    let host = host.trim_start_matches('[').trim_end_matches('.').to_lowercase();
    // Şifresiz sayfa ayrı sitedir: https tarifi araya girilebilen http kopyasında oynamasın.
    (!host.is_empty()).then(|| if secure { host } else { format!("http://{}", host) })
}

fn current_site(address: &str) -> Option<String> {
    site_of(&crate::eyes::ui_atspi::window_page_url(address)?)
}

/// Sayfa yüklenirken belge düğümü kısa süre yoktur: adres okunana dek beklenir.
pub fn site_when_loaded(address: &str, wait_ms: u64) -> Option<String> {
    let deadline = Instant::now() + std::time::Duration::from_millis(wait_ms);
    loop {
        if let Some(url) = crate::eyes::ui_atspi::window_page_url(address) {
            return site_of(&url);
        }
        if Instant::now() >= deadline || crate::director::cancel::check().is_err() {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Tarif bu pencerede oynatılabilir mi: sınıf, tarayıcıda ayrıca site tutmalı. Her adımdan önce
/// çağrılır; önceki adım sayfayı başka siteye götürmüş olabilir.
pub fn check_site(recipe: &Value, class: &str, address: &str) -> Result<()> {
    if class.is_empty() || !recipe["class"].as_str().map_or(false, |c| c.eq_ignore_ascii_case(class)) {
        return Err(anyhow!("tarif `{}` uygulamasına ait, hedef pencere `{}`: oynatılmadı", recipe["class"].as_str().unwrap_or("?"), class));
    }
    if !crate::eyes::ui_atspi::is_browser_window(class) {
        return Ok(());
    }
    let here = site_when_loaded(address, 2000);
    match (recipe["site"].as_str(), here.as_deref()) {
        (Some(want), Some(got)) if want == got => Ok(()),
        (want, got) => Err(anyhow!(
            "tarif `{}` sitesine ait, açık sayfa `{}`: oynatılmadı",
            want.unwrap_or("bilinmeyen"),
            got.unwrap_or("bilinmeyen")
        )),
    }
}

fn skeleton(class: &str, site: Option<&str>, steps: &[Value]) -> String {
    let mut s = class.to_lowercase();
    if let Some(site) = site {
        s.push('@');
        s.push_str(site);
    }
    for step in steps {
        s.push('|');
        s.push_str(&serde_json::to_string(step).unwrap_or_default());
    }
    s
}

/// Tarifin uygulanabilmesi için pencerede bulunması gereken adlar. Tercihen eylemden sonra da
/// görünen hedefler (form alanları, düğmeler): açılır liste seçenekleri gibi geçici elemanlar
/// gerekli sayılırsa tarif bir daha hiç önerilmez.
fn required_names(steps: &[Value], after_names: &[String]) -> Vec<String> {
    let lower: Vec<String> = after_names.iter().map(|n| n.to_lowercase()).collect();
    let mut targets: Vec<String> = Vec::new();
    for s in steps {
        if let Some((_, t)) = step_target(s) {
            if !t.trim().is_empty() && !t.contains('{') && !targets.iter().any(|x| x == t) {
                targets.push(t.to_string());
            }
        }
    }
    let visible: Vec<String> = targets
        .iter()
        .filter(|t| {
            let t = t.to_lowercase();
            lower.iter().any(|n| n.contains(&t))
        })
        .cloned()
        .collect();
    if !visible.is_empty() {
        return visible;
    }
    // Pencere kapandıysa: değer giren hedefler kalıcı alanlardır.
    steps
        .iter()
        .filter(|s| s.get("set").is_some() || s.get("select").is_some())
        .filter_map(|s| step_target(s).map(|(_, t)| t.to_string()))
        .collect()
}

/// Tarifi saklar ya da aynısı varsa görülme sayısını artırır. Dönüş: kimlik.
fn upsert(site: Option<&str>, class: &str, concrete: &[Value], after_names: &[String]) -> Result<String> {
    let _lock = lock_store()?;
    let (steps, params) = parametrize(concrete);
    let id = format!("r{:07x}", fnv1a(&skeleton(class, site, &steps)) & 0x0fff_ffff);
    let mut all = load();
    let t = now();
    if let Some(r) = all.iter_mut().find(|r| r["id"] == id.as_str()) {
        r["seen"] = json!(r["seen"].as_u64().unwrap_or(1) + 1);
        r["last_used"] = json!(t);
    } else {
        all.push(json!({
            "id": id,
            "name": format!("{}: {}", class, describe_steps(&steps)),
            "class": class,
            "site": site,
            "requires": required_names(&steps, after_names),
            "params": params,
            "steps": steps,
            "created": t,
            "last_used": t,
            "seen": 1,
            "runs": 0,
        }));
    }
    save_all(all)?;
    Ok(id)
}

fn remove_if_unused(id: &str) {
    let _lock = lock_store().ok();
    let mut all = load();
    let before = all.len();
    all.retain(|r| !(r["id"] == id && r["runs"].as_u64().unwrap_or(0) == 0 && r["seen"].as_u64().unwrap_or(1) <= 1));
    if all.len() != before {
        let _ = save_all(all);
    }
}

// ---------------------------------------------------------------------------
// İz: aynı pencereye art arda gelen başarılı eylemler (süreç içi)
// ---------------------------------------------------------------------------

struct Trail {
    address: String,
    class: String,
    /// Tarayıcıda izin başladığı site; site değişince iz kopar.
    site: Option<String>,
    steps: Vec<Value>,
    at: Instant,
    /// Bu izin son kaydettiği tarif; iz uzayınca kısa hali (yalnız bu izden geldiyse) silinir.
    saved: Option<String>,
    /// İz bir tarifin oynatılmasıyla başladı: o tarif silinmez.
    from_recipe: bool,
}

static TRAIL: Mutex<Option<Trail>> = Mutex::new(None);

/// Başarılı eylemleri ize ekler; iz en az iki adımsa tarif olarak saklar.
/// `after_names`: eylemden sonra pencerede görünen eleman adları.
/// `start_site`: tarayıcıda eylemden ÖNCEKİ site. Bilinmiyorsa eylem yalnız var olan izi uzatabilir;
/// yeni iz, eylemin götürdüğü sitenin adına kaydedilirdi.
pub fn record(address: &str, class: &str, start_site: Option<&str>, steps: &[Value], after_names: &[String]) -> Option<String> {
    if address.is_empty() || steps.is_empty() {
        return None;
    }
    let browser = crate::eyes::ui_atspi::is_browser_window(class);
    let here = if browser { current_site(address) } else { None };
    let mut guard = TRAIL.lock().ok()?;
    if browser && (here.is_none() || start_site.map_or(false, |s| here.as_deref() != Some(s))) {
        *guard = None;
        return None;
    }
    let continues = guard
        .as_ref()
        .map_or(false, |t| t.address == address && t.site == here && t.at.elapsed() < TRAIL_GAP);
    if !continues && browser && start_site.is_none() {
        *guard = None;
        return None;
    }
    if !continues {
        *guard = Some(Trail {
            address: address.into(),
            class: class.into(),
            site: here,
            steps: Vec::new(),
            at: Instant::now(),
            saved: None,
            from_recipe: false,
        });
    }
    let trail = guard.as_mut()?;
    trail.steps.extend(steps.iter().cloned());
    trail.at = Instant::now();
    if trail.steps.len() > MAX_TRAIL_STEPS || trail.steps.len() < 2 {
        return None;
    }
    let id = upsert(trail.site.as_deref(), &trail.class, &trail.steps, after_names).ok()?;
    if let Some(old) = trail.saved.replace(id.clone()) {
        if old != id && !trail.from_recipe {
            remove_if_unused(&old);
        }
    }
    trail.from_recipe = false;
    Some(id)
}

/// Bir tarif oynatıldı: iz o tarifin somut adımlarıyla başlar ki ardından gelen eylemler onu uzatsın.
pub fn note_replay(address: &str, class: &str, id: &str, concrete: Vec<Value>) {
    let site = if crate::eyes::ui_atspi::is_browser_window(class) { current_site(address) } else { None };
    if let Ok(mut g) = TRAIL.lock() {
        *g = Some(Trail {
            address: address.into(),
            class: class.into(),
            site,
            steps: concrete,
            at: Instant::now(),
            saved: Some(id.into()),
            from_recipe: true,
        });
    }
    let _lock = lock_store().ok();
    let mut all = load();
    if let Some(r) = all.iter_mut().find(|r| r["id"] == id) {
        r["runs"] = json!(r["runs"].as_u64().unwrap_or(0) + 1);
        r["last_used"] = json!(now());
        let _ = save_all(all);
    }
}

/// Koordinatla tıklama gibi yeniden üretilemeyen bir eylem izi koparır.
pub fn break_trail() {
    if let Ok(mut g) = TRAIL.lock() {
        *g = None;
    }
}

/// Kimlik ya da ad (parça) ile tarif bulur.
pub fn find(key: &str) -> Result<Value> {
    let all = load();
    if let Some(r) = all.iter().find(|r| r["id"] == key) {
        return Ok(r.clone());
    }
    let k = key.to_lowercase();
    let hits: Vec<&Value> = all
        .iter()
        .filter(|r| r["name"].as_str().map_or(false, |n| n.to_lowercase().contains(&k)))
        .collect();
    match hits.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(anyhow!("tarif bulunamadı: {}", key)),
        many => Err(anyhow!(
            "`{}` birden çok tarife uyuyor: {}",
            key,
            many.iter().map(|r| r["id"].as_str().unwrap_or("?")).collect::<Vec<_>>().join(", ")
        )),
    }
}

pub fn rename(id: &str, name: &str) -> Result<()> {
    let _lock = lock_store()?;
    let mut all = load();
    let r = all.iter_mut().find(|r| r["id"] == id).ok_or_else(|| anyhow!("tarif bulunamadı: {}", id))?;
    r["name"] = json!(name);
    save_all(all)
}

/// Paylaşılabilir biçim: kullanım sayıları ve zamanlar çıkar, değerler zaten parametre.
pub fn export(id: &str) -> Result<Value> {
    let r = find(id)?;
    let mut out = Map::new();
    out.insert("pc_eye_recipe".into(), json!(1));
    for k in ["name", "class", "site", "requires", "params", "steps"] {
        out.insert(k.into(), r[k].clone());
    }
    Ok(Value::Object(out))
}

fn clean(s: &str) -> bool {
    !s.is_empty() && s.chars().count() <= 300 && !s.chars().any(char::is_control)
}

/// İçe aktarılan tariften kabul edilen tuşlar: kısayollar pencerenin ya da sitenin dışına çıkarabilir.
const IMPORT_KEYS: &[&str] = &[
    "return", "enter", "tab", "shift+tab", "escape", "space", "backspace", "delete", "up", "down", "left", "right", "home", "end",
];

/// Adım tam bir eylem taşır ve fazladan alan içermez: listede görünmeyen ikinci bir eylem gizlenemez.
fn check_imported_step(step: &Value) -> Result<()> {
    const ACTIONS: &[(&str, Option<&str>)] = &[
        ("click", None), ("open", None), ("set", Some("text")), ("select", Some("option")), ("type", None), ("key", None), ("wait", None),
    ];
    let o = step.as_object().ok_or_else(|| anyhow!("adım nesne olmalı"))?;
    let found: Vec<_> = ACTIONS.iter().filter(|(a, _)| o.contains_key(*a)).collect();
    let [(action, companion)] = found[..] else {
        return Err(anyhow!("her adımda tam bir eylem olmalı"));
    };
    if companion.map_or(false, |c| !o.contains_key(c)) {
        return Err(anyhow!("`{}` adımı eksik", action));
    }
    for (k, x) in o {
        let text = x.as_str().map_or(false, clean);
        let ok = match k.as_str() {
            "timeout_ms" => x.is_u64(),
            "gone" => text,
            "expect" => {
                text || x.as_object().map_or(false, |e| {
                    !e.is_empty()
                        && e.iter().all(|(k, x)| match k.as_str() {
                            "text" | "gone" => x.as_str().map_or(false, clean),
                            "timeout_ms" => x.is_u64(),
                            _ => false,
                        })
                })
            }
            k => text && (k == *action || Some(k) == *companion),
        };
        if !ok {
            return Err(anyhow!("tarifte izin verilmeyen alan: {}", k));
        }
    }
    if let Some(k) = o.get("key").and_then(Value::as_str) {
        if !IMPORT_KEYS.contains(&k.to_lowercase().as_str()) {
            return Err(anyhow!("içe aktarılan tarifte bu tuşa izin yok: {}", k));
        }
    }
    Ok(())
}

/// Başkasından gelen tarifi doğrulayıp ekler. Yalnız bilinen adımlar kabul edilir; koordinat ya da
/// korumayı kaldıran alan taşınamaz. Oynatmadan önce `recipe show` ile okunmalıdır.
pub fn import(v: &Value) -> Result<String> {
    if v["pc_eye_recipe"] != 1 {
        return Err(anyhow!("pc-eye tarif dosyası değil"));
    }
    let class = v["class"].as_str().filter(|c| clean(c)).ok_or_else(|| anyhow!("tarifte pencere sınıfı yok"))?;
    let site = v["site"].as_str().filter(|s| clean(s));
    if crate::eyes::ui_atspi::is_browser_window(class) && site.is_none() {
        return Err(anyhow!("tarayıcı tarifinde site yok"));
    }
    let strings = |k: &str| -> Result<Vec<String>> {
        v[k].as_array()
            .ok_or_else(|| anyhow!("`{}` dizi olmalı", k))?
            .iter()
            .map(|x| x.as_str().filter(|s| clean(s)).map(String::from).ok_or_else(|| anyhow!("`{}` geçersiz", k)))
            .collect()
    };
    let (requires, params) = (strings("requires")?, strings("params")?);
    let steps = v["steps"].as_array().filter(|s| (1..=MAX_TRAIL_STEPS).contains(&s.len())).ok_or_else(|| anyhow!("adım sayısı geçersiz"))?;
    for s in steps {
        check_imported_step(s)?;
    }
    let _lock = lock_store()?;
    let id = format!("r{:07x}", fnv1a(&skeleton(class, site, steps)) & 0x0fff_ffff);
    let mut all = load();
    if !all.iter().any(|r| r["id"] == id.as_str()) {
        let t = now();
        all.push(json!({
            "id": id, "name": format!("{}: {}", class, describe_steps(steps)), "class": class, "site": site,
            "requires": requires, "params": params, "steps": steps,
            "created": t, "last_used": t, "seen": 1, "runs": 0, "imported": true,
        }));
        save_all(all)?;
    }
    Ok(id)
}

pub fn remove(id: &str) -> Result<()> {
    let _lock = lock_store()?;
    let mut all = load();
    let before = all.len();
    all.retain(|r| r["id"] != id);
    if all.len() == before {
        return Err(anyhow!("tarif bulunamadı: {}", id));
    }
    save_all(all)
}

/// Bu pencereye uyan tarifler (sınıf + gerekli adların hepsi görünür).
pub fn applicable(address: &str, class: &str, element_names: &[String]) -> Vec<Value> {
    let names: Vec<String> = element_names.iter().map(|n| crate::eyes::fold(n)).collect();
    let mut hits: Vec<Value> = load()
        .into_iter()
        .filter(|r| r["class"].as_str().map_or(false, |c| c.eq_ignore_ascii_case(class)))
        .filter(|r| {
            let req = r["requires"].as_array().cloned().unwrap_or_default();
            !req.is_empty()
                && req.iter().all(|q| {
                    let q = crate::eyes::fold(q.as_str().unwrap_or(""));
                    names.iter().any(|n| n.contains(&q))
                })
        })
        .collect();
    // Site yalnız aday varsa okunur (ağaç gezmek ~20 ms).
    if !hits.is_empty() && crate::eyes::ui_atspi::is_browser_window(class) {
        let here = current_site(address);
        hits.retain(|r| r["site"].is_string() && r["site"].as_str() == here.as_deref());
    }
    hits.sort_by_key(|r| {
        std::cmp::Reverse((r["runs"].as_u64().unwrap_or(0) + r["seen"].as_u64().unwrap_or(0), r["last_used"].as_u64().unwrap_or(0)))
    });
    hits.truncate(MAX_SUGGESTED);
    hits
}

/// Tam snapshot'a bu pencereye uyan tarifleri ekler. Ajan isteğe bağlı parametre kullanmadığı
/// için tarifler ayrı bir araçla değil, zaten aldığı ilk görüntüde önerilir.
pub fn annotate_snapshot(snap: &mut Value) {
    let target = &snap["target"];
    let (Some(class), Some(elements)) = (target["class"].as_str(), target["elements"].as_array()) else {
        return;
    };
    let names: Vec<String> = elements.iter().filter_map(|e| e["name"].as_str().map(String::from)).collect();
    let hits = applicable(target["address"].as_str().unwrap_or_default(), class, &names);
    if hits.is_empty() {
        return;
    }
    snap["recipes"] = json!(hits
        .iter()
        .map(|r| {
            let args: Map<String, Value> = r["params"]
                .as_array()
                .map(|a| a.iter().filter_map(|p| p.as_str()).map(|p| (p.to_string(), json!("…"))).collect())
                .unwrap_or_default();
            json!({
                "does": describe_steps(r["steps"].as_array().map(Vec::as_slice).unwrap_or(&[])),
                "call": { "recipe": r["id"], "args": args, "window": target["address"] },
            })
        })
        .collect::<Vec<_>>());
    // Yan alanda duran öneriyi Haiku 3/3 koşuda görmezden geldi (ölçüm 113644): tarif varken ana
    // ipucu doğrudan onu söyler ve kopyalanabilir çağrı verir.
    snap["hint"] = json!(
        "A saved recipe matches this window. If its `does` fits the task, call pc_eye_run with its `call` (fill args) — one call does the whole flow and returns the result."
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form_steps() -> Vec<Value> {
        vec![
            json!({"set": "Ad Soyad", "text": "Ali Veli"}),
            json!({"click": "Bültene abone ol"}),
            json!({"select": "Şehir", "option": "İzmir"}),
            json!({"click": "Gönder", "expect": "Kaydedildi: Ali Veli"}),
        ]
    }

    #[test]
    fn values_become_params_and_never_stay_in_steps() {
        let (steps, params) = parametrize(&form_steps());
        assert_eq!(params, vec!["Ad Soyad", "Şehir"]);
        let text = serde_json::to_string(&steps).unwrap();
        assert!(!text.contains("Ali Veli") && !text.contains("İzmir"), "{}", text);
        assert_eq!(steps[3]["expect"], "Kaydedildi: {Ad Soyad}");
    }

    #[test]
    fn instantiate_round_trips_and_reports_missing() {
        let (steps, params) = parametrize(&form_steps());
        let recipe = json!({"id": "r1", "steps": steps, "params": params});
        let mut args = Map::new();
        args.insert("Ad Soyad".into(), json!("Ayşe Kaya"));
        assert!(instantiate(&recipe, &args).unwrap_err().to_string().contains("Şehir"));
        args.insert("Şehir".into(), json!("Bursa"));
        let out = instantiate(&recipe, &args).unwrap();
        assert_eq!(out[0]["text"], "Ayşe Kaya");
        assert_eq!(out[2]["option"], "Bursa");
        assert_eq!(out[3]["expect"], "Kaydedildi: Ayşe Kaya");
    }

    #[test]
    fn transient_targets_are_not_required() {
        // Açılır liste seçeneğine doğrudan tıklanmış: eylemden sonra görünmüyor → gerekli değil.
        let steps = vec![json!({"set": "Ad", "text": "{Ad}"}), json!({"click": "İzmir"}), json!({"click": "Gönder"})];
        let req = required_names(&steps, &["Ad".into(), "Gönder".into(), "Kaydedildi".into()]);
        assert_eq!(req, vec!["Ad", "Gönder"]);
    }

    #[test]
    fn sites_are_hosts() {
        assert_eq!(site_of("https://Ornek.com:8443/a?b=http://x"), Some("ornek.com".into()));
        assert_eq!(site_of("https://kotu.dev\\@ornek.com/"), Some("kotu.dev".into()));
        assert_eq!(site_of("http://ornek.com/"), Some("http://ornek.com".into()));
        assert_eq!(site_of("javascript://ornek.com/%0a"), None);
        assert_eq!(site_of("https://ornek.com@kotu.dev/"), Some("kotu.dev".into()));
        assert_eq!(site_of("http://[::1]:80/"), Some("http://::1".into()));
        assert_eq!(site_of("file:///home/x"), Some("file".into()));
        assert_eq!(site_of("about:blank"), None);
    }

    #[test]
    fn import_rejects_unknown_or_unsafe_fields() {
        let base = json!({"pc_eye_recipe": 1, "class": "firefox", "site": "a.b", "requires": ["Ad"], "params": ["Ad"], "steps": [{"set": "Ad", "text": "{Ad}"}]});
        let with = |k: &str, v: Value| { let mut b = base.clone(); b[k] = v; b };
        assert!(import(&with("site", Value::Null)).is_err());
        assert!(import(&with("steps", json!([{"click": {"mark": 3}}]))).is_err());
        assert!(import(&with("steps", json!([{"click": "A", "allow_protected": true}]))).is_err());
        assert!(import(&with("steps", json!([{"click": "A\u{1b}[2J"}]))).is_err());
        assert!(import(&with("steps", json!([]))).is_err());
        assert!(import(&json!({"class": "x"})).is_err());
        for bad in [
            json!({"gone": "Yükleniyor", "key": "Super+Return"}),
            json!({"option": "Tamam", "type": "x"}),
            json!({"key": "ctrl+l"}),
            json!({"click": "A", "type": "x"}),
            json!({"set": "Ad"}),
            json!({"click": "A", "timeout_ms": "abc"}),
            json!({"click": "A", "expect": {"text": 1}}),
            json!({}),
        ] {
            assert!(check_imported_step(&bad).is_err(), "{}", bad);
        }
        for good in form_steps().into_iter().chain([json!({"key": "Return"}), json!({"click": "A", "expect": {"text": "x", "timeout_ms": 9}})]) {
            assert!(check_imported_step(&good).is_ok(), "{}", good);
        }
    }

    #[test]
    fn replay_needs_the_recorded_app() {
        let r = json!({"class": "gtkform", "site": null});
        assert!(check_site(&r, "Gtkform", "0x1").is_ok());
        assert!(check_site(&r, "", "").is_err());
        assert!(check_site(&json!({"class": "firefox", "site": "a.b"}), "kitty", "0x1").is_err());
    }

    #[test]
    fn repeated_params_get_suffixes() {
        let (_, params) = parametrize(&[json!({"type": "a"}), json!({"type": "b"})]);
        assert_eq!(params, vec!["text", "text_2"]);
    }

    #[test]
    fn store_trail_and_applicability() {
        let dir = std::env::temp_dir().join(format!("pceye-recipes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("PC_EYE_RECIPES", dir.join("r.json"));
        let after: Vec<String> = ["Ad Soyad", "Bültene abone ol", "Şehir", "Gönder"].iter().map(|s| s.to_string()).collect();

        // Program doldurdu, ardından ajan Gönder'e ayrıca tıkladı: tek tarif, kısa hali silinir.
        let steps = form_steps();
        let short = record("0xabc", "gtkform", None, &steps[..3], &after).unwrap();
        let long = record("0xabc", "gtkform", None, &steps[3..], &after).unwrap();
        assert_ne!(short, long);
        let all = load();
        assert_eq!(all.len(), 1, "{:?}", all);
        assert_eq!(all[0]["id"], long.as_str());

        assert_eq!(applicable("0x1", "Gtkform", &after).len(), 1);
        assert!(applicable("0x1", "gtkform", &after[..2]).is_empty());
        assert!(applicable("0x1", "kitty", &after).is_empty());

        // Aynı akış başka değerlerle: yeni tarif değil, görülme sayısı.
        break_trail();
        let mut again = form_steps();
        again[0]["text"] = json!("Can Er");
        again[3]["expect"] = json!("Kaydedildi: Can Er");
        record("0xdef", "gtkform", None, &again, &after).unwrap();
        let all = load();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0]["seen"], 2);
        std::env::remove_var("PC_EYE_RECIPES");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn value_binds_only_on_word_boundary() {
        let values = vec![("Ad".to_string(), "el".to_string())];
        assert_eq!(bind_values("Bülten elemanı kaydedildi", &values), "Bülten elemanı kaydedildi");
        assert_eq!(bind_values("Kaydedildi: el", &values), "Kaydedildi: {Ad}");
    }

    #[test]
    fn instantiate_does_not_rescan_values() {
        let recipe = json!({
            "id": "r1",
            "steps": [{"set": "A", "text": "{Ad Soyad}"}, {"set": "B", "text": "{Şehir}"}],
            "params": ["Ad Soyad", "Şehir"],
        });
        let mut args = Map::new();
        args.insert("Ad Soyad".into(), json!("Ali"));
        args.insert("Şehir".into(), json!("{Ad Soyad}"));
        let out = instantiate(&recipe, &args).unwrap();
        assert_eq!(out[0]["text"], "Ali");
        assert_eq!(out[1]["text"], "{Ad Soyad}");
    }
}
