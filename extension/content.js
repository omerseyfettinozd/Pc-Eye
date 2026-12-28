(() => {
  "use strict";
  if (window.__pcEyeBridge) return;
  if (window !== window.top) {
    let sameOrigin = false;
    try {
      sameOrigin = Boolean(window.parent.document);
    } catch (_) {
      sameOrigin = false;
    }
    // Aynı kaynaklı alt çerçeveyi üst çerçevenin betiği contentDocument ile zaten yürür.
    if (sameOrigin) return;
  }
  window.__pcEyeBridge = true;

  // ---- Durum ve DOM gözlemcisi ----
  let version = 0;
  let lastMutAt = Date.now();
  let nextRefId = 1;
  const elToRef = new WeakMap();
  const refToEl = new Map();
  const mutWaiters = new Set();
  const observedRoots = new WeakSet();

  const mutObs = new MutationObserver(() => {
    version++;
    lastMutAt = Date.now();
    for (const fn of mutWaiters) fn();
  });

  function observeRoot(root) {
    if (!root || observedRoots.has(root)) return;
    observedRoots.add(root);
    try {
      mutObs.observe(root, { childList: true, subtree: true, attributes: true, characterData: true });
    } catch (_) {}
  }
  observeRoot(document);

  // ---- Genel yardımcılar ----
  const SKIP_TAGS = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "HEAD", "META", "LINK", "TITLE"]);
  const INTERACTIVE_ROLES = new Set([
    "button", "link", "textbox", "searchbox", "combobox", "listbox", "option",
    "checkbox", "radio", "switch", "tab", "menuitem", "menuitemcheckbox",
    "menuitemradio", "slider", "spinbutton", "treeitem", "draggable", "file", "img"
  ]);
  const BLOCK_TEXT_TAGS = new Set(["P", "LI", "BLOCKQUOTE", "PRE", "FIGCAPTION", "DT", "DD"]);
  const LIVE_ROLES = new Set(["alert", "status", "dialog", "alertdialog"]);

  const errText = (e) => (e && typeof e === "object" && e.message ? String(e.message) : String(e));
  const numOr = (v, def) => (v === undefined || v === null || v === "" || !Number.isFinite(Number(v)) ? def : Number(v));
  // Denetim karakterleri de (ör. U+0085) satır kırabildiği için boşluğa çevrilir.
  const norm = (s) => (s ? String(s).replace(/[\s\u0000-\u001f\u007f-\u009f]+/g, " ").trim() : "");
  const clip = (s, max = 80) => {
    const t = norm(s);
    return t.length > max ? t.slice(0, max - 1) + "…" : t;
  };
  const qStr = (s, max = 80) => '"' + clip(s, max).replace(/\\/g, "\\\\").replace(/"/g, '\\"') + '"';

  function isConnectedDeep(el) {
    if (!el || !el.isConnected) return false;
    let doc = el.ownerDocument;
    while (doc && doc !== document) {
      const win = doc.defaultView;
      if (!win || !win.frameElement || !win.frameElement.isConnected) return false;
      doc = win.frameElement.ownerDocument;
    }
    return doc === document;
  }

  function getRef(el) {
    let r = elToRef.get(el);
    if (!r) {
      r = "e" + nextRefId++;
      elToRef.set(el, r);
      refToEl.set(r, new WeakRef(el));
    }
    return r;
  }

  function resolveRef(ref) {
    if (typeof ref !== "string" || !ref) throw new Error("geçersiz ref: " + ref);
    // Ref biçiminde değilse CSS seçici sayılır (ajanlar sık sık seçiciyle dener).
    if (!/^e\d+$/.test(ref)) {
      let found = null;
      try {
        found = document.querySelector(ref);
      } catch (_) {
        found = null;
      }
      if (!found) throw new Error("eleman bulunamadı: " + ref + " (ref ya da CSS seçici verin)");
      return found;
    }
    const wr = refToEl.get(ref);
    const el = wr ? wr.deref() : null;
    if (!isConnectedDeep(el)) {
      if (wr && !el) refToEl.delete(ref);
      throw new Error("ref bulunamadı: " + ref + " (yeni snapshot alın)");
    }
    return el;
  }

  function deepActiveElement() {
    let cur = document.activeElement;
    while (cur) {
      if (cur.shadowRoot && cur.shadowRoot.activeElement) {
        cur = cur.shadowRoot.activeElement;
        continue;
      }
      if (cur.tagName === "IFRAME" || cur.tagName === "FRAME") {
        try {
          const inner = cur.contentDocument && cur.contentDocument.activeElement;
          if (inner) {
            cur = inner;
            continue;
          }
        } catch (_) {}
      }
      break;
    }
    return cur && cur !== document.body && cur !== document.documentElement ? cur : null;
  }

  // ---- Geometri ve görünürlük ----
  function topViewportRect(el) {
    const r = el.getBoundingClientRect();
    let left = r.left;
    let top = r.top;
    let doc = el.ownerDocument;
    while (doc && doc !== document) {
      const fe = doc.defaultView && doc.defaultView.frameElement;
      if (!fe) break;
      const fr = fe.getBoundingClientRect();
      left += fr.left + (fe.clientLeft || 0);
      top += fr.top + (fe.clientTop || 0);
      doc = fe.ownerDocument;
    }
    return { left, top, right: left + r.width, bottom: top + r.height, width: r.width, height: r.height };
  }

  function isOffscreen(tr) {
    return tr.bottom <= 0 || tr.top >= window.innerHeight || tr.right <= 0 || tr.left >= window.innerWidth;
  }

  function scrollInfo() {
    const root = document.documentElement || document.body;
    const sh = root ? root.scrollHeight : 0;
    return {
      y: Math.round(window.scrollY || (root ? root.scrollTop : 0) || 0),
      max: Math.max(0, Math.round(sh - window.innerHeight))
    };
  }

  // ---- Güvenlik ve metin çıkarımı ----
  // Gizli bir kabın torunları da gizlidir: metin düğümü alt elemanda dursa da aynı değerdir.
  function isSecretField(el) {
    for (let n = el; n; n = n.assignedSlot || n.parentNode || n.host) {
      if (n.nodeType === 1 && isOwnSecret(n)) return true;
    }
    return false;
  }

  function isOwnSecret(el) {
    if (el.tagName === "INPUT" && (el.type || "").toLowerCase() === "password") return true;
    const ac = (el.getAttribute("autocomplete") || "").toLowerCase().trim();
    if (ac && ac.split(/\s+/).some((t) =>
      t.startsWith("cc-") || t === "current-password" || t === "new-password" || t === "one-time-code"
    )) {
      return true;
    }
    // CSS ile maskelenen alanlar da gizli sayılır; maliyet için yalnız yazılabilir elemanlarda denenir.
    if (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.isContentEditable) {
      try {
        const cs = (el.ownerDocument.defaultView || window).getComputedStyle(el);
        const ts = (cs.getPropertyValue("-webkit-text-security") || cs.webkitTextSecurity || "").trim();
        if (ts && ts !== "none") return true;
        if ((cs.fontFamily || "").toLowerCase().includes("text-security")) return true;
      } catch (_) {}
    }
    return false;
  }

  const MAYBE_SECRET = "textarea, [autocomplete], [contenteditable], [contenteditable] *";

  function hasSecretInside(el) {
    if (!el.querySelectorAll) return false;
    for (const s of el.querySelectorAll(MAYBE_SECRET)) {
      if (isSecretField(s)) return true;
    }
    return false;
  }

  // Gizli alt ağaçları atlayarak metin toplar. innerText'ten gizli dizeyi silmek biçim farkında
  // sızdırır, kısa değerde de ilgisiz harfleri yok ederdi.
  function textWithoutSecrets(node, rendered) {
    if (node.nodeType === 3) return node.nodeValue.replace(/\s+/g, " ");
    if (node.nodeType !== 1 || isOwnSecret(node) || node.tagName === "INPUT" || SKIP_TAGS.has(node.tagName)) return "";
    let block = false;
    if (rendered) {
      const cs = (node.ownerDocument.defaultView || window).getComputedStyle(node);
      if (cs.display === "none" || cs.visibility === "hidden") return "";
      block = !cs.display.startsWith("inline") && cs.display !== "contents";
    }
    let out = "";
    for (const c of node.childNodes) out += textWithoutSecrets(c, rendered);
    return block || node.tagName === "BR" ? "\n" + out + "\n" : out;
  }

  function safeInnerText(el) {
    if (!el || isSecretField(el)) return "";
    if (el.tagName === "INPUT" || el.tagName === "TEXTAREA") return el.value || "";
    if (hasSecretInside(el)) return textWithoutSecrets(el, true).replace(/\n{2,}/g, "\n").trim();
    return el.innerText || "";
  }

  // Ad türetme için: görünür metin boşsa textContent'e düşer, gizli alt ağaçlar yine atlanır.
  function safeNameText(el) {
    if (isSecretField(el)) return "";
    return safeInnerText(el) || (hasSecretInside(el) ? textWithoutSecrets(el, false) : el.textContent);
  }

  // Bağlantı sorgu dizelerindeki belirteç, anahtar ve yüksek entropili gizli değerleri maskeler.
  function redactUrl(u) {
    try {
      if (!u || typeof u !== "string") return u;
      // Tarayıcı bunları yok sayar; baştaki boşluk kimlik bilgisi maskesini atlatıyordu.
      u = u.replace(/[\t\n\r]+/g, "").trim();
      const h = u.indexOf("#");
      let base = h < 0 ? u : u.slice(0, h);
      let frag = h < 0 ? "" : u.slice(h + 1);
      base = base.replace(/^([a-z][a-z0-9+.-]*:\/\/|\/\/)[^\/?]*@/i, "$1***@");
      const q = base.indexOf("?");
      if (q >= 0) base = base.slice(0, q + 1) + redactParams(base.slice(q + 1));
      if (h < 0) return base;
      // OAuth ve SPA belirteçleri parçada da taşınır (`#access_token=..`, `#/yol?token=..`).
      const fq = frag.indexOf("?");
      if (fq >= 0) frag = redactParams(frag.slice(0, fq)) + "?" + redactParams(frag.slice(fq + 1));
      else if (frag.length >= 32 && /^[A-Za-z0-9_.%-]+$/.test(frag) && /[a-z]/.test(frag) &&
               /[A-Z]/.test(frag) && /\d/.test(frag)) frag = "REDACTED";
      else frag = redactParams(frag);
      return base + "#" + frag;
    } catch (_) {
      // Ayrıştırılamayan adres ham verilmez.
      return "REDACTED";
    }
  }

  function redactParams(query) {
    return query.split("&").map((part) => {
      const eq = part.indexOf("=");
      if (eq < 0) return part;
      const name = part.slice(0, eq);
      const val = part.slice(eq + 1);
      const low = name.toLowerCase();
      const hitName = /(token|secret|passw|apikey|api_key|auth|session|sessid|signature|jwt|otp)/.test(low) ||
        low === "code" || low === "key" || low === "sig" || low.endsWith("_key");
      const hitVal = val.length >= 24 && /^[A-Za-z0-9_\-.%]+$/.test(val) &&
        /[A-Za-z]/.test(val) && /\d/.test(val);
      return hitName || hitVal ? name + "=REDACTED" : part;
    }).join("&");
  }

  function labelNodeText(label) {
    // TreeWalker süzgeci kök düğüme uygulanmaz; kök ayrıca denetlenir.
    if (!label || isSecretField(label)) return "";
    let out = "";
    const w = label.ownerDocument.createTreeWalker(label, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT, {
      acceptNode(n) {
        if (n.nodeType === 1) {
          const t = n.tagName;
          if (isOwnSecret(n)) return NodeFilter.FILTER_REJECT;
          if (t === "INPUT" || t === "SELECT" || t === "TEXTAREA" || t === "SCRIPT" || t === "STYLE") {
            return NodeFilter.FILTER_REJECT;
          }
          return NodeFilter.FILTER_SKIP;
        }
        return NodeFilter.FILTER_ACCEPT;
      }
    });
    let cur;
    while ((cur = w.nextNode())) out += " " + cur.nodeValue;
    return norm(out);
  }

  function accName(el, role) {
    const doc = el.ownerDocument || document;
    const lblBy = el.getAttribute("aria-labelledby");
    if (lblBy) {
      const parts = lblBy.trim().split(/\s+/).map((id) => {
        const ref = doc.getElementById(id);
        return ref ? labelNodeText(ref) : "";
      }).filter(Boolean);
      if (parts.length) return clip(parts.join(" "));
    }
    const ariaLbl = norm(el.getAttribute("aria-label"));
    if (ariaLbl) return clip(ariaLbl);

    let lblTxt = "";
    if (el.labels && el.labels.length) {
      lblTxt = Array.from(el.labels).map(labelNodeText).filter(Boolean).join(" ");
    } else if (el.closest) {
      const wrap = el.closest("label");
      if (wrap) lblTxt = labelNodeText(wrap);
    }
    if (lblTxt) return clip(lblTxt);

    const ph = norm(el.getAttribute("placeholder"));
    if (ph) return clip(ph);
    const title = norm(el.getAttribute("title"));
    if (title) return clip(title);
    const alt = norm(el.getAttribute("alt"));
    if (alt) return clip(alt);

    // Gizli elemanın içeriği (değer, metin, alt resim) ada dönüşemez; yalnız öznitelik adları kalır.
    const secret = isSecretField(el);
    let textName = "";
    if (secret) {
      textName = "";
    } else if (el.tagName === "INPUT") {
      const tp = (el.type || "").toLowerCase();
      if (tp === "button" || tp === "submit" || tp === "reset") textName = clip(el.value || tp);
    } else if (el.tagName !== "SELECT" && el.tagName !== "TEXTAREA" && !el.isContentEditable) {
      const txt = norm(safeNameText(el));
      if (txt) textName = clip(txt);
    }
    if (textName) return textName;
    if (INTERACTIVE_ROLES.has(role)) return fallbackAccName(el, doc);
    const img = !secret && el.querySelector && el.querySelector("img[alt]");
    return img && !isSecretField(img) ? clip(img.getAttribute("alt")) : "";
  }

  // Adı boş kalan etkileşimli elemanlar için son çare ad türetme.
  function fallbackAccName(el, doc) {
    const descBy = el.getAttribute("aria-describedby");
    if (descBy) {
      const parts = descBy.trim().split(/\s+/).map((id) => {
        const ref = doc.getElementById(id);
        return ref ? labelNodeText(ref) : "";
      }).filter(Boolean);
      if (parts.length) return clip(parts.join(" "), 60);
    }
    const secret = isSecretField(el);
    const svgTitle = !secret && el.querySelector && el.querySelector("svg title");
    if (svgTitle && !isSecretField(svgTitle)) {
      const t = norm(svgTitle.textContent);
      if (t) return clip(t, 60);
    }
    if (!secret && el.querySelectorAll) {
      for (const img of el.querySelectorAll("img[alt]")) {
        if (isSecretField(img)) continue;
        const a = norm(img.getAttribute("alt"));
        if (a) return clip(a, 60);
      }
    }
    const tip = norm(el.getAttribute("data-tooltip")) || norm(el.getAttribute("data-title"));
    if (tip) return clip(tip, 60);
    const nm = norm(el.getAttribute("name"));
    if (nm) return clip(nm, 60);
    const id = norm(el.getAttribute("id"));
    const digits = id ? (id.match(/\d/g) || []).length : 0;
    if (id && id.length < 30 && /[a-z]/i.test(id) && !/\d{4,}/.test(id) && digits <= id.length / 2) {
      return clip(id, 60);
    }
    return "";
  }

  // ---- Rol belirleme ve satır biçimi ----
  function resolveRole(el) {
    const explicit = (el.getAttribute("role") || "").toLowerCase().trim().split(/\s+/)[0];
    // Rol adı satıra tırnaksız yazılır: yalnız rol biçimindeki değer kabul edilir.
    if (/^[a-z][a-z-]{0,29}$/.test(explicit)) return explicit;
    const tag = el.tagName;
    if ((tag === "A" || tag === "AREA") && el.hasAttribute("href")) return "link";
    if (tag === "BUTTON" || tag === "SUMMARY") return "button";
    if (tag === "SELECT") return "combobox";
    if (tag === "TEXTAREA") return "textbox";
    if (tag === "INPUT") {
      const tp = (el.type || "text").toLowerCase();
      if (tp === "hidden") return "";
      // Dosya girişi düğme gibi görünürse ajan tıklamaya ya da ayrıca aramaya yönelir.
      if (tp === "file") return "file";
      if (tp === "button" || tp === "submit" || tp === "reset" || tp === "image") return "button";
      if (tp === "checkbox") return "checkbox";
      if (tp === "radio") return "radio";
      if (tp === "range") return "slider";
      if (tp === "search") return "searchbox";
      if (tp === "number") return "spinbutton";
      return "textbox";
    }
    if (el.isContentEditable && (!el.parentElement || !el.parentElement.isContentEditable)) return "textbox";
    if (/^H[1-6]$/.test(tag)) return "heading";
    if (tag === "TR") return "row";
    if (el.hasAttribute("onclick")) return "button";
    // Sürüklenebilir kartlar çoğu sitede rolsüzdür; ref alsınlar ki `drag` ile taşınabilsinler.
    if (el.getAttribute("draggable") === "true") return "draggable";
    // Anlamlı resimler (alt metni olan ya da büyük) ref alır: üzerine gelinir, tıklanır.
    if (tag === "IMG" && (norm(el.getAttribute("alt")) || (el.width >= 64 && el.height >= 64)) &&
        !(el.closest && el.closest("a[href],button,[role=button],[role=link]"))) return "img";
    return "";
  }

  function statusFlags(el, role, tr) {
    const flags = [];
    if (el.disabled || el.getAttribute("aria-disabled") === "true") flags.push("[disabled]");
    if (role === "checkbox" || role === "radio" || role === "switch" ||
        role === "menuitemcheckbox" || role === "menuitemradio") {
      if (el.checked || el.getAttribute("aria-checked") === "true") flags.push("[checked]");
    }
    if (el.getAttribute("aria-expanded") === "true" ||
        (el.tagName === "SUMMARY" && el.parentElement && el.parentElement.open)) {
      flags.push("[expanded]");
    }
    // Seçim/basım/geçerli sayfa/açılır menü durumları ajanın sayfayı doğru okuması için eklenir.
    if (el.getAttribute("aria-selected") === "true" ||
        (el.tagName === "OPTION" && el.selected)) {
      flags.push("[selected]");
    }
    if (el.getAttribute("aria-pressed") === "true") flags.push("[pressed]");
    const ariaCurrent = el.getAttribute("aria-current");
    if (ariaCurrent !== null && ariaCurrent !== "false") flags.push("[current]");
    const ariaPopup = el.getAttribute("aria-haspopup");
    if (ariaPopup !== null && ariaPopup !== "false") flags.push("[popup]");
    // Kapalı menü açık sanılmasın diye ayrı bayrak verilir.
    if (el.getAttribute("aria-expanded") === "false") flags.push("[collapsed]");
    if (el.required || el.getAttribute("aria-required") === "true") flags.push("[required]");
    if (el.getAttribute("aria-invalid") === "true" ||
        (el.validity && !el.validity.valid && !el.validity.valueMissing)) {
      flags.push("[invalid]");
    }
    if (el.readOnly || el.getAttribute("aria-readonly") === "true") flags.push("[readonly]");
    if (isSecretField(el)) flags.push("[secret]");
    if (isOffscreen(tr)) flags.push("[offscreen]");
    return flags;
  }

  function rowText(el) {
    const cells = [];
    for (const ch of el.children) {
      const r = (ch.getAttribute("role") || "").toLowerCase();
      if (ch.tagName === "TD" || ch.tagName === "TH" || r === "cell" || r === "columnheader" || r === "rowheader") {
        const t = clip(safeInnerText(ch), 60);
        if (t) cells.push(t);
      }
    }
    return cells.join(" | ");
  }

  // Sorguyla tek satır döndüğünde sütun adları kaybolmasın: "Ürün kodu: X | Stok: 12".
  const tableHeads = new WeakMap();
  function labeledRowText(el) {
    const table = el.closest ? el.closest("table,[role=table],[role=grid]") : null;
    if (!table) return rowText(el);
    let heads = tableHeads.get(table);
    if (heads === undefined) {
      const hr = table.querySelector("tr");
      heads = hr && hr.querySelector("th,[role=columnheader]")
        ? Array.from(hr.children).map((c) => clip(safeInnerText(c), 30))
        : null;
      tableHeads.set(table, heads);
    }
    const cells = Array.from(el.children).filter((ch) => {
      const r = (ch.getAttribute("role") || "").toLowerCase();
      return ch.tagName === "TD" || ch.tagName === "TH" || r === "cell" || r === "rowheader";
    });
    if (!heads || heads.length !== cells.length || el.querySelector("th,[role=columnheader]")) return rowText(el);
    return cells.map((c, i) => {
      const v = clip(safeInnerText(c), 60);
      return heads[i] ? heads[i] + ": " + v : v;
    }).join(" | ");
  }

  function formatInteractive(el, role, tr) {
    const ref = getRef(el);
    const name = accName(el, role);
    const secret = isSecretField(el);
    let val = "";
    let extra = "";
    if (!secret) {
      if (el.tagName === "SELECT") {
        const sel = Array.from(el.selectedOptions || []).map((o) => clip(o.text, 40)).filter(Boolean);
        val = sel.join(", ");
        const allOpts = Array.from(el.options || []);
        const opts = allOpts.slice(0, 12).map((o) => clip(o.text, 30)).filter(Boolean);
        // Kesilen seçenek sayısı yazılır ki liste eksik sanılmasın.
        if (allOpts.length > 12) opts.push("+" + (allOpts.length - 12));
        if (opts.length) extra += " {" + opts.join("|") + "}";
      } else if (role === "textbox" || role === "searchbox" || role === "spinbutton" || role === "slider") {
        val = el.isContentEditable ? clip(safeInnerText(el), 80) : clip(el.value, 80);
      }
    }
    let href = "";
    if (role === "link") {
      // Boşluklar kodlanır: adres içinden sahte durum bayrağı yazılamasın.
      href = clip(redactUrl(el.getAttribute("href") || ""), 80).replace(/ (?!$)/g, "%20");
      if (href) extra += " -> " + href;
    }
    const flags = statusFlags(el, role, tr);
    let line = `[${ref}] ${role || "group"}`;
    if (name) line += " " + qStr(name);
    if (val) line += " = " + qStr(val);
    line += extra;
    if (flags.length) line += " " + flags.join(" ");
    return { line, role, name, href, search: `${role} ${name} ${secret ? "" : val} ${href}`.toLowerCase() };
  }

  // ---- Snapshot toplama ----
  function opSnapshot(args) {
    const max = Math.max(1, numOr(args.max, 150));
    const query = typeof args.query === "string" && args.query.trim() ? args.query.trim().toLowerCase() : "";
    // "a|b" birden çok seçenek demektir.
    const queryAlts = query.split("|").map((x) => x.trim()).filter(Boolean);
    const qHit = (s) => queryAlts.some((x) => s.includes(x));
    const viewportOnly = Boolean(args.viewport);
    const all = Boolean(args.all);
    // Kapsam verilirse yürüyüş o kökten başlar; ref (e12) ya da CSS seçici kabul edilir.
    const scope = typeof args.scope === "string" && args.scope.trim() ? args.scope.trim() : "";
    let scopeEl = null;
    if (scope) {
      if (/^e\d+$/.test(scope)) {
        try {
          scopeEl = resolveRef(scope);
        } catch (_) {
          throw new Error("scope bulunamadı: " + scope);
        }
      } else {
        try {
          scopeEl = document.querySelector(scope);
        } catch (_) {
          throw new Error("geçersiz scope seçicisi: " + scope);
        }
        if (!scopeEl) throw new Error("scope bulunamadı: " + scope);
      }
    }
    const lines = [];
    let truncated = false;
    let prev = null;
    let prevNode = null;

    // Sorgu bir başlıkla eşleşirse o başlığın bölümündeki satırlar da gelir ("X bölümünde ne var" tek çağrı).
    // Bölüm: başlığın küçük bir kabı varsa o kap; yoksa aynı/üst düzey sonraki başlığa kadar olan satırlar.
    let sectionLvl = 0;
    let sectionRoot = null;
    let sectionLeft = 0;
    let curNode = null;
    const pushLine = (entry, tr) => {
      if (viewportOnly && isOffscreen(tr)) return true;
      if (query) {
        const hit = qHit(entry.search);
        if (entry.headingLevel && sectionLvl && entry.headingLevel <= sectionLvl) sectionLvl = 0;
        if (hit && entry.headingLevel) {
          const par = curNode ? curNode.parentElement : null;
          const boxed = par && par !== document.body && par.tagName !== "MAIN" && par.tagName !== "HTML" &&
            par.querySelectorAll("*").length <= 60;
          sectionRoot = boxed ? par : null;
          sectionLvl = boxed ? 0 : entry.headingLevel;
          sectionLeft = 25;
        } else if (!hit) {
          const inSection = sectionRoot ? Boolean(curNode && sectionRoot.contains(curNode)) : sectionLvl > 0;
          if (!inSection || sectionLeft <= 0) return true;
          sectionLeft--;
        }
      }
      // Ardışık aynı rol+adlı satırlarda hedefsiz veya aynı hedefli yinelemeyi ele.
      // Yalnız iç içe elemanlar (bağlantı içindeki düğme vb.); aynı adlı kardeşler ayrı elemanlardır.
      if (prev && entry.role && entry.name && prev.role === entry.role && prev.name === entry.name &&
          prevNode && curNode && prevNode.contains(curNode)) {
        if (!prev.href && entry.href) {
          lines[lines.length - 1] = entry.line;
          prev = entry;
          prevNode = curNode;
          return true;
        }
        if (!entry.href || prev.href === entry.href) return true;
      }
      if (lines.length >= max) {
        truncated = true;
        return false;
      }
      lines.push(entry.line);
      prev = entry;
      prevNode = curNode;
      return true;
    };

    function walk(node, skipText) {
      if (truncated || !node || node.nodeType !== 1) return;
      if (SKIP_TAGS.has(node.tagName)) return;
      curNode = node;
      if (node.getAttribute("aria-hidden") === "true") return;

      const win = node.ownerDocument.defaultView || window;
      const cs = win.getComputedStyle(node);
      if (!cs || cs.display === "none") return;

      const selfVisible = cs.visibility !== "hidden" && cs.visibility !== "collapse";
      const tr = topViewportRect(node);
      const hasBox = tr.width > 0 && tr.height > 0;
      const role = resolveRole(node);
      // Gizli alt ağacın düz metni dökülmez, sorguyla da aranamaz.
      let nextSkipText = skipText || isSecretField(node);

      if (selfVisible && hasBox && role) {
        if (INTERACTIVE_ROLES.has(role)) {
          if (!pushLine(formatInteractive(node, role, tr), tr)) return;
          nextSkipText = true;
        } else if (role === "heading") {
          const m = /^H([1-6])$/.exec(node.tagName);
          // Sayfanın verdiği değer satıra yazılmaz; yalnız 1-9 tam sayı kabul edilir.
          const raw = node.getAttribute("aria-level") || "";
          const lvl = Number(/^[1-9]$/.test(raw) ? raw : (m ? m[1] : 2));
          const t = accName(node, role);
          if (t && !pushLine({ line: `heading(${lvl}) ${qStr(t, 120)}`, search: `heading ${t}`.toLowerCase(), headingLevel: lvl }, tr)) return;
          nextSkipText = true;
        } else if (role === "row") {
          const rt = query ? labeledRowText(node) : rowText(node);
          if (rt && !pushLine({ line: `row ${qStr(rt, 160)}`, search: `row ${rt}`.toLowerCase() }, tr)) return;
          nextSkipText = true;
        } else if (node.hasAttribute("tabindex") && node.tabIndex >= 0) {
          // Rolü etkileşimli olmasa da odaklanabilen kaplar (bırakma hedefi, özel bileşen) ref alır.
          if (!pushLine(formatInteractive(node, role, tr), tr)) return;
        } else if (LIVE_ROLES.has(role)) {
          const t = role === "dialog" || role === "alertdialog"
            ? (accName(node, role) || clip(safeInnerText(node), 120))
            : clip(safeInnerText(node), 120);
          if (t && !pushLine({ line: `${role} ${qStr(t, 120)}`, search: `${role} ${t}`.toLowerCase() }, tr)) return;
        }
      }

      if (all && selfVisible && hasBox && !nextSkipText && BLOCK_TEXT_TAGS.has(node.tagName)) {
        const hasSubBlock = node.querySelector("p,li,blockquote,pre,h1,h2,h3,h4,h5,h6,table,div");
        if (!hasSubBlock) {
          const t = clip(safeInnerText(node), 120);
          if (t && !pushLine({ line: `text ${qStr(t, 120)}`, search: `text ${t}`.toLowerCase() }, tr)) return;
          nextSkipText = true;
        }
      }

      // Rolsüz kaplardaki düz metin: `all` ile dökülür; sorguyla eşleşirse ref de alır (tıklanabilir, bırakma hedefi olabilir).
      if ((all || query) && selfVisible && hasBox && !nextSkipText && !role &&
          !BLOCK_TEXT_TAGS.has(node.tagName) && node.tagName !== "LABEL") {
        let own = "";
        for (const c of node.childNodes) if (c.nodeType === 3) own += c.nodeValue;
        own = norm(own);
        if (own.length >= 2) {
          const hit = query && qHit(own.toLowerCase());
          if (all || hit) {
            const line = hit ? `[${getRef(node)}] text ${qStr(own, 120)}` : `text ${qStr(own, 120)}`;
            if (!pushLine({ line, search: `text ${own}`.toLowerCase() }, tr)) return;
          }
        }
      }

      if (node.tagName === "SVG" && !INTERACTIVE_ROLES.has(role)) return;

      if (node.shadowRoot) {
        observeRoot(node.shadowRoot);
        for (const ch of node.shadowRoot.children) {
          walk(ch, nextSkipText);
          if (truncated) return;
        }
      }
      if (node.tagName === "IFRAME" || node.tagName === "FRAME") {
        try {
          const idoc = node.contentDocument;
          if (idoc && (idoc.body || idoc.documentElement)) {
            observeRoot(idoc);
            const fname = norm(node.getAttribute("name") || node.getAttribute("title") || node.id || "");
            if (all && fname && !pushLine({ line: `frame ${qStr(fname)}`, search: `frame ${fname}`.toLowerCase() }, tr)) return;
            walk(idoc.body || idoc.documentElement, false);
            if (truncated) return;
          }
        } catch (_) {}
      }
      for (const ch of node.children) {
        walk(ch, nextSkipText);
        if (truncated) return;
      }
    }

    const root = scopeEl || document.body || document.documentElement;
    // İzleme pikseli gibi görünmez alt çerçeveler özeti kirletmesin.
    const tinyFrame = window !== window.top && (window.innerWidth < 40 || window.innerHeight < 40);
    if (root && !tinyFrame) walk(root, false);

    const active = deepActiveElement();
    const focused = active && elToRef.has(active) ? elToRef.get(active) : null;
    const res = {
      url: location.href,
      title: document.title || "",
      version,
      scroll: scrollInfo(),
      count: lines.length,
      truncated,
      focused,
      lines
    };
    if (scope) res.scope = scope;
    if (document.readyState !== "complete") res.ready = document.readyState;
    // Yalnız düz metinden oluşan sayfa (çerçeve kümesi, sonuç sayfası) boş görünmesin: metinle yeniden al.
    if (!lines.length && !all && !query && !scope && document.readyState !== "loading") {
      return opSnapshot(Object.assign({}, args, { all: true }));
    }
    return res;
  }

  // ---- Eylem ve olay yardımcıları ----
  function settleDom(quietMs = 150, maxMs = 1500) {
    const t0 = Date.now();
    return new Promise((resolve) => {
      let timer = null;
      const check = () => {
        const now = Date.now();
        const sinceMut = now - Math.max(t0, lastMutAt);
        const elapsed = now - t0;
        if (sinceMut >= quietMs || elapsed >= maxMs) {
          mutWaiters.delete(onMut);
          clearTimeout(timer);
          resolve();
          return;
        }
        clearTimeout(timer);
        timer = setTimeout(check, Math.max(10, Math.min(quietMs - sinceMut, maxMs - elapsed)));
      };
      const onMut = () => check();
      mutWaiters.add(onMut);
      timer = setTimeout(check, quietMs);
    });
  }

  let busyBeforeAction = false;
  async function finishAction(v0) {
    // Arka plan sekmesinde setTimeout >=1 sn'ye kısıldığından sakinleşmeyi background yürütür.
    if (document.hidden) {
      return {
        ok: true,
        url: location.href,
        title: document.title || "",
        version,
        navigated: false,
        changed: version !== v0,
        settle: "background"
      };
    }
    await settleDom(150, 1500);
    // Eylem bir yükleme göstergesi başlattıysa sonuç o bitince oluşur: bitmesini bekle (en çok 6 sn),
    // böylece eylemin döndürdüğü değişiklikler asıl sonucu içerir ve ajan ayrıca beklemez.
    if (!busyBeforeAction && pageBusy()) {
      const tBusy = Date.now();
      while (Date.now() - tBusy < 6000 && pageBusy()) await new Promise((r) => setTimeout(r, 100));
      await settleDom(150, 800);
    }
    return {
      ok: true,
      url: location.href,
      title: document.title || "",
      version,
      navigated: false,
      changed: version !== v0
    };
  }

  function elemCenter(el) {
    const r = el.getBoundingClientRect();
    return { cx: r.left + r.width / 2, cy: r.top + r.height / 2 };
  }

  // Tıklama noktasını örten farklı bir eleman varsa kısa açıklamasını döndürür; örtülme yoksa null.
  function coveringElement(el, cx, cy) {
    if (!el || el.ownerDocument !== document) return null;
    if (cx < 0 || cy < 0 || cx >= window.innerWidth || cy >= window.innerHeight) return null;
    let hit = document.elementFromPoint(cx, cy);
    let steps = 0;
    // Gölge kökünde gerçek hedefe inmek için en fazla 10 adım ilerle.
    while (hit && hit.shadowRoot && typeof hit.shadowRoot.elementFromPoint === "function" && steps < 10) {
      const inner = hit.shadowRoot.elementFromPoint(cx, cy);
      if (!inner || inner === hit) break;
      hit = inner;
      steps++;
    }
    if (!hit) return null;
    if (hit === el || el.contains(hit) || hit.contains(el)) return null;
    let root = hit.getRootNode ? hit.getRootNode() : null;
    while (root && root !== document && root.host) {
      if (root.host === el || el.contains(root.host)) return null;
      root = root.host.getRootNode ? root.host.getRootNode() : null;
    }
    if (el.tagName === "INPUT") {
      const lbl = hit.closest ? hit.closest("label") : null;
      if (lbl && lbl.control === el) return null;
    }
    const tag = hit.tagName ? hit.tagName.toLowerCase() : "?";
    const text = clip(safeInnerText(hit), 40);
    return tag + (text ? ' "' + text + '"' : "");
  }

  function fireMouse(el, type, cx, cy, bubbles = true, buttons = 0) {
    const win = el.ownerDocument.defaultView || window;
    const init = {
      bubbles,
      cancelable: bubbles,
      composed: true,
      view: win,
      clientX: cx,
      clientY: cy,
      button: 0,
      buttons
    };
    const isPtr = type.startsWith("pointer") && typeof win.PointerEvent === "function";
    const ev = isPtr
      ? new win.PointerEvent(type, Object.assign(init, { pointerId: 1, pointerType: "mouse", isPrimary: true }))
      : new win.MouseEvent(type, init);
    return el.dispatchEvent(ev);
  }

  const KEY_CODES = {
    Enter: 13, Escape: 27, Tab: 9, Backspace: 8, Delete: 46,
    ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40,
    Home: 36, End: 35, PageUp: 33, PageDown: 34, " ": 32
  };

  function fireKeySequence(el, keyName) {
    const win = el.ownerDocument.defaultView || window;
    const code = keyName === " " ? "Space"
      : (/^[a-z]$/i.test(keyName) ? "Key" + keyName.toUpperCase() : keyName);
    const keyCode = KEY_CODES[keyName] || (keyName.length === 1 ? keyName.toUpperCase().charCodeAt(0) : 0);
    const base = {
      key: keyName, code, keyCode, which: keyCode,
      bubbles: true, cancelable: true, composed: true, view: win
    };
    const okDown = el.dispatchEvent(new win.KeyboardEvent("keydown", base));
    if (keyName === "Enter" || keyName.length === 1) {
      el.dispatchEvent(new win.KeyboardEvent("keypress", Object.assign({}, base, { charCode: keyCode })));
    }
    el.dispatchEvent(new win.KeyboardEvent("keyup", base));
    return okDown;
  }

  function setNativeValue(el, val) {
    const win = el.ownerDocument.defaultView || window;
    const proto = el.tagName === "TEXTAREA"
      ? win.HTMLTextAreaElement.prototype
      : el.tagName === "SELECT" ? win.HTMLSelectElement.prototype : win.HTMLInputElement.prototype;
    const desc = Object.getOwnPropertyDescriptor(proto, "value");
    if (desc && desc.set) desc.set.call(el, val);
    else el.value = val;
  }

  function emitInputChange(el, text) {
    const win = el.ownerDocument.defaultView || window;
    try {
      el.dispatchEvent(new win.InputEvent("input", { bubbles: true, composed: true, inputType: "insertText", data: text }));
    } catch (_) {
      el.dispatchEvent(new win.Event("input", { bubbles: true }));
    }
    el.dispatchEvent(new win.Event("change", { bubbles: true }));
  }

  // ---- Sayfa op'ları ----
  async function opClick(args) {
    const el = resolveRef(args.ref);
    const v0 = version;
    el.scrollIntoView({ block: "center", inline: "nearest" });
    // Kutusu olmayan hedeflerde tıklama yine gönderilir ama ajan etkisiz olabileceği konusunda uyarılır.
    const noBox = el.getClientRects().length === 0;
    const { cx, cy } = elemCenter(el);
    // Örtülme denetimi tıklamadan önce yapılır; tıklama yine gönderilir, sonuca not düşülür.
    const coveredBy = coveringElement(el, cx, cy);
    fireMouse(el, "pointerdown", cx, cy, true, 1);
    const mdOk = fireMouse(el, "mousedown", cx, cy, true, 1);
    if (mdOk && typeof el.focus === "function") el.focus({ preventScroll: true });
    fireMouse(el, "pointerup", cx, cy, true, 0);
    fireMouse(el, "mouseup", cx, cy, true, 0);
    fireMouse(el, "click", cx, cy, true, 0);
    const res = await finishAction(v0);
    if (noBox) res.warning = "eleman görünür değil (kutusu yok); tıklama etkisiz olabilir";
    if (coveredBy) res.covered_by = coveredBy;
    return res;
  }

  // ref verilmezse odaktaki alana yazılır (ör. arama kutusuna tıkladıktan sonra `type`).
  function focusedEditable() {
    const el = deepActiveElement();
    const ok = el && (el.isContentEditable || el.tagName === "TEXTAREA" ||
      (el.tagName === "INPUT" && !/^(button|submit|reset|checkbox|radio|file|image|hidden)$/i.test(el.type)));
    if (!ok) throw new Error("ref verilmedi ve odakta yazılabilir alan yok (ref ya da name verin)");
    return el;
  }

  async function opType(args) {
    const el = args.ref ? resolveRef(args.ref) : focusedEditable();
    if (el.disabled) throw new Error("eleman devre dışı");
    const text = args.text === undefined || args.text === null ? "" : String(args.text);
    const clear = args.clear !== false;
    const v0 = version;
    const valOf = () => (el.isContentEditable ? safeInnerText(el) : (el.value || ""));
    const before = valOf();
    // Eylem alanı DOM'dan koparabilir: gizlilik önceden de sorulur.
    const wasSecret = isSecretField(el);
    el.scrollIntoView({ block: "center", inline: "nearest" });
    el.focus({ preventScroll: true });

    if (el.isContentEditable) {
      const doc = el.ownerDocument;
      const sel = doc.getSelection();
      const range = doc.createRange();
      range.selectNodeContents(el);
      if (!clear) range.collapse(false);
      sel.removeAllRanges();
      sel.addRange(range);
      const ok = clear && text === ""
        ? doc.execCommand("delete", false)
        : doc.execCommand("insertText", false, text);
      if (!ok) {
        el.textContent = clear ? text : (el.textContent || "") + text;
        emitInputChange(el, text);
      }
    } else if (el.tagName === "INPUT" && /^(date|time|datetime-local|month|week|color|range)$/.test((el.type || "").toLowerCase())) {
      // Tarih, saat, renk ve aralık alanlarında ekleme/temizleme yerine doğrudan biçimli değer atanır.
      const tp = (el.type || "").toLowerCase();
      setNativeValue(el, text);
      emitInputChange(el, text);
      if (!el.value || (tp !== "range" && el.value !== text)) {
        throw new Error("geçersiz değer: " + text + " (" + tp + " alanı; örn. date için YYYY-MM-DD)");
      }
    } else if (el.tagName === "INPUT" || el.tagName === "TEXTAREA") {
      setNativeValue(el, clear ? text : (el.value || "") + text);
      emitInputChange(el, text);
    } else {
      throw new Error("yazılabilir eleman değil: " + args.ref);
    }

    if (args.submit) {
      const notPrevented = fireKeySequence(el, "Enter");
      if (notPrevented && el.form) {
        if (typeof el.form.requestSubmit === "function") el.form.requestSubmit();
        else el.form.submit();
      }
    }
    // Değer değişimi DOM mutasyonu üretmeyebileceğinden sonucu önceki değerle karşılaştır.
    const res = await finishAction(v0);
    const after = valOf();
    if (after !== before) res.changed = true;
    if (!wasSecret && !isSecretField(el)) res.value = after;
    return res;
  }

  async function opSelect(args) {
    const el = resolveRef(args.ref);
    if (el.tagName !== "SELECT") throw new Error("select elemanı değil: " + args.ref);
    if (el.disabled) throw new Error("eleman devre dışı");
    const target = String(args.option ?? "");
    const tNorm = target.trim().toLowerCase();
    const opts = Array.from(el.options || []);
    const opt = opts.find((o) => o.value === target || o.text.trim() === target.trim())
      || opts.find((o) => o.value.toLowerCase() === tNorm || o.text.trim().toLowerCase() === tNorm);
    if (!opt) {
      let msg = "seçenek bulunamadı: " + target;
      if (!isSecretField(el)) {
        const avail = opts.slice(0, 15).map((o) => clip(o.text, 30)).filter(Boolean);
        if (avail.length) {
          msg += " — mevcut: " + avail.join(" | ") + (opts.length > 15 ? " | +" + (opts.length - 15) : "");
        }
      }
      throw new Error(msg);
    }
    if (opt.disabled) throw new Error("seçenek devre dışı: " + target);
    const v0 = version;
    const beforeVal = el.value;
    const beforeIdx = el.selectedIndex;
    el.focus({ preventScroll: true });
    setNativeValue(el, opt.value);
    opt.selected = true;
    emitInputChange(el, opt.value);
    // Seçim değişimi DOM mutasyonu üretmeyebileceğinden önceki seçimle karşılaştır.
    const res = await finishAction(v0);
    if (el.value !== beforeVal || el.selectedIndex !== beforeIdx) res.changed = true;
    if (!isSecretField(el)) res.value = el.value;
    return res;
  }

  async function opCheck(args) {
    const el = resolveRef(args.ref);
    if (el.disabled) throw new Error("eleman devre dışı");
    const isNative = el.tagName === "INPUT" && (el.type === "checkbox" || el.type === "radio");
    if (!isNative) {
      const role = (el.getAttribute("role") || "").toLowerCase();
      if (role !== "checkbox" && role !== "switch" && role !== "radio") {
        throw new Error("onay kutusu elemanı değil: " + args.ref);
      }
    }
    const isChecked = () => (isNative ? Boolean(el.checked) : el.getAttribute("aria-checked") === "true");
    const before = isChecked();
    const on = Boolean(args.on);
    const v0 = version;
    el.scrollIntoView({ block: "center", inline: "nearest" });
    if (isChecked() !== on) {
      if (isNative && el.type === "radio" && !on) {
        el.checked = false;
        emitInputChange(el, "");
      } else {
        // Karışık durum tıklamayla beklenmedik sonuç verebildiğinden önce temizlenir.
        if (isNative && el.type === "checkbox" && el.indeterminate) el.indeterminate = false;
        el.click();
      }
    }
    // İşaret değişimi DOM mutasyonu üretmeyebileceğinden önceki durumla karşılaştır.
    const res = await finishAction(v0);
    const after = isChecked();
    if (after !== before) res.changed = true;
    if (after !== on) res.warning = "onay durumu değişmedi (site tıklamayı yok saymış olabilir)";
    if (!isSecretField(el)) res.value = after;
    return res;
  }

  // Yapay fare olayları CSS `:hover` kurallarını tetiklemez (açılır menü, üzerine gelince çıkan
  // bilgi). Bu yüzden elemanla eşleşen `:hover` kurallarının bildirimleri hedeflere satır içi
  // uygulanır; bir sonraki hover'da geri alınır. Dönüş: kaç hedefin stili değişti.
  const hoverEmu = new Map();
  function clearHoverEmulation() {
    for (const [t, css] of hoverEmu) {
      try {
        t.style.cssText = css;
      } catch (_) {}
    }
    hoverEmu.clear();
  }
  function emulateCssHover(el) {
    clearHoverEmulation();
    if (el.ownerDocument !== document) return 0;
    let scanned = 0;
    const apply = (rule) => {
      for (const sel of rule.selectorText.split(",")) {
        const i = sel.indexOf(":hover");
        if (i < 0) continue;
        let subject = null;
        let targets = [];
        try {
          subject = el.closest(sel.slice(0, i).trim() || "*");
          if (!subject) continue;
          targets = Array.from(document.querySelectorAll(sel.replace(/:hover/g, "")))
            .filter((t) => t === subject || subject.contains(t));
        } catch (_) {
          continue;
        }
        for (const t of targets.slice(0, 50)) {
          if (!hoverEmu.has(t)) hoverEmu.set(t, t.style.cssText);
          for (const prop of Array.from(rule.style)) {
            t.style.setProperty(prop, rule.style.getPropertyValue(prop), "important");
          }
        }
      }
    };
    const scan = (rules) => {
      for (const rule of rules) {
        if (++scanned > 20000) return;
        if (rule.selectorText) {
          if (rule.selectorText.includes(":hover")) apply(rule);
        } else if (rule.cssRules) {
          let ok = true;
          try {
            if (rule.media && rule.media.mediaText) ok = window.matchMedia(rule.media.mediaText).matches;
          } catch (_) {}
          if (ok) scan(rule.cssRules);
        }
      }
    };
    for (const sheet of Array.from(document.styleSheets)) {
      let rules = null;
      try {
        rules = sheet.cssRules;
      } catch (_) {
        continue;  // çapraz kaynaklı stil sayfası okunamaz
      }
      if (rules) scan(rules);
    }
    return hoverEmu.size;
  }

  async function opHover(args) {
    const el = resolveRef(args.ref);
    const v0 = version;
    el.scrollIntoView({ block: "center", inline: "nearest" });
    const { cx, cy } = elemCenter(el);
    fireMouse(el, "pointerover", cx, cy, true, 0);
    fireMouse(el, "mouseover", cx, cy, true, 0);
    fireMouse(el, "pointerenter", cx, cy, false, 0);
    fireMouse(el, "mouseenter", cx, cy, false, 0);
    fireMouse(el, "pointermove", cx, cy, true, 0);
    fireMouse(el, "mousemove", cx, cy, true, 0);
    const revealed = emulateCssHover(el);
    const res = await finishAction(v0);
    if (revealed) res.changed = true;
    return res;
  }

  // Görünen metni ya da aria-label'ı verilen dizeyle eşleşen elemanı bulur (tam eşleşme önce).
  function findByLabel(text) {
    const want = norm(text).toLowerCase();
    if (!want || !document.body) return null;
    let best = null;
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT);
    for (let n = walker.nextNode(); n; n = walker.nextNode()) {
      if (SKIP_TAGS.has(n.tagName)) continue;
      const al = norm(n.getAttribute("aria-label") || "").toLowerCase();
      let own = "";
      if (!isSecretField(n)) for (const c of n.childNodes) if (c.nodeType === 3) own += c.nodeValue;
      own = norm(own).toLowerCase();
      if (al === want || own === want) return n;
      if (!best && (al.includes(want) || own.includes(want))) best = n;
    }
    return best;
  }

  async function opDrag(args) {
    const src = resolveRef(args.ref);
    if (!args.to) throw new Error("to gerekli (hedef ref)");
    // Bırakma hedefi çoğu zaman rolsüz bir kaptır: ref yoksa CSS seçici de kabul edilir.
    let dst;
    if (/^e\d+$/.test(String(args.to))) {
      dst = resolveRef(args.to);
    } else {
      try {
        dst = document.querySelector(String(args.to));
      } catch (_) {
        dst = null;
      }
      if (!dst) dst = findByLabel(String(args.to));
      if (!dst) throw new Error("hedef bulunamadı: " + args.to);
    }
    if (src.ownerDocument !== dst.ownerDocument) throw new Error("kaynak ve hedef farklı çerçevede");
    const v0 = version;
    src.scrollIntoView({ block: "center", inline: "nearest" });
    if (isOffscreen(topViewportRect(dst))) dst.scrollIntoView({ block: "center", inline: "nearest" });
    // Kaydırma iki elemanın konumunu da değiştirebilir; merkezler en son ölçülür.
    const { cx: sx, cy: sy } = elemCenter(src);
    const { cx: tx, cy: ty } = elemCenter(dst);
    fireMouse(src, "pointerdown", sx, sy, true, 1);
    fireMouse(src, "mousedown", sx, sy, true, 1);
    const win = src.ownerDocument.defaultView || window;
    const dt = new win.DataTransfer();
    const fireDrag = (el, type, x, y) => {
      try {
        const ev = new win.DragEvent(type, {
          bubbles: true,
          cancelable: true,
          composed: true,
          view: win,
          clientX: x,
          clientY: y,
          dataTransfer: dt
        });
        return el.dispatchEvent(ev);
      } catch (_) {
        return true;
      }
    };
    fireDrag(src, "dragstart", sx, sy);
    // İşaretçi tabanlı kitaplıklar ara hareket bekler; 5 adımda hedefe yaklaşılır.
    for (let i = 1; i <= 5; i++) {
      const rx = sx + ((tx - sx) * i) / 6;
      const ry = sy + ((ty - sy) * i) / 6;
      fireMouse(dst, "pointermove", rx, ry, true, 1);
      fireMouse(dst, "mousemove", rx, ry, true, 1);
      await new Promise((r) => setTimeout(r, 16));
    }
    fireDrag(dst, "dragenter", tx, ty);
    fireDrag(dst, "dragover", tx, ty);
    fireDrag(dst, "drop", tx, ty);
    fireDrag(src, "dragend", tx, ty);
    fireMouse(dst, "pointerup", tx, ty, true, 0);
    fireMouse(dst, "mouseup", tx, ty, true, 0);
    return finishAction(v0);
  }

  async function opFocus(args) {
    const el = resolveRef(args.ref);
    const v0 = version;
    el.scrollIntoView({ block: "center", inline: "nearest" });
    if (typeof el.focus === "function") el.focus({ preventScroll: true });
    return finishAction(v0);
  }

  async function opKey(args) {
    if (typeof args.key !== "string" || !args.key) throw new Error("key gerekli");
    const el = args.ref ? resolveRef(args.ref) : (deepActiveElement() || document.body || document.documentElement);
    if (!el) throw new Error("odaklanacak eleman yok");
    const v0 = version;
    if (args.ref && typeof el.focus === "function") el.focus({ preventScroll: true });
    const times = Math.max(1, Math.min(100, Math.floor(numOr(args.times, 1))));
    let notPrevented = true;
    for (let i = 0; i < times; i++) {
      notPrevented = fireKeySequence(el, args.key);
      // Yapay tuşlar kaydırıcının değerini değiştirmez: ok tuşlarının varsayılan etkisi öykünülür.
      if (notPrevented && el.tagName === "INPUT" && (el.type || "").toLowerCase() === "range") {
        const step = Number(el.step) > 0 ? Number(el.step) : 1;
        const dir = args.key === "ArrowRight" || args.key === "ArrowUp" ? 1
          : args.key === "ArrowLeft" || args.key === "ArrowDown" ? -1 : 0;
        if (dir) {
          const next = String(Number(el.value) + dir * step);
          setNativeValue(el, next);
          emitInputChange(el, next);
        }
      }
    }
    if (notPrevented && args.key === "Enter") {
      if (el.form && (el.tagName === "INPUT" || el.tagName === "SELECT")) {
        if (typeof el.form.requestSubmit === "function") el.form.requestSubmit();
        else el.form.submit();
      } else if (el.tagName === "A" || el.tagName === "BUTTON") {
        el.click();
      }
    }
    return finishAction(v0);
  }

  async function opScroll(args) {
    let container = null;
    if (args.ref && args.dy !== undefined && args.dy !== null) {
      // Elemanın içinde bulunduğu en yakın kaydırılabilir kabı hedefle.
      let cur = resolveRef(args.ref);
      const win = cur.ownerDocument.defaultView || window;
      while (cur && cur.nodeType === 1) {
        const oy = win.getComputedStyle(cur).overflowY;
        if ((oy === "auto" || oy === "scroll") && cur.scrollHeight > cur.clientHeight) {
          container = cur;
          break;
        }
        cur = cur.parentElement;
      }
      if (container) container.scrollBy(0, numOr(args.dy, 0));
      else window.scrollBy(0, numOr(args.dy, 0));
    } else if (args.ref) {
      resolveRef(args.ref).scrollIntoView({ block: "center", inline: "nearest" });
    } else if (args.to === "top") {
      window.scrollTo(window.scrollX, 0);
    } else if (args.to === "bottom") {
      const sh = (document.documentElement || document.body || {}).scrollHeight || 0;
      window.scrollTo(window.scrollX, sh);
    } else if (args.dy !== undefined && args.dy !== null) {
      window.scrollBy(0, numOr(args.dy, 0));
    }
    await new Promise((r) => setTimeout(r, 30));
    const info = scrollInfo();
    if (container) {
      info.container = {
        y: Math.round(container.scrollTop),
        max: Math.max(0, container.scrollHeight - container.clientHeight)
      };
    }
    return info;
  }

  function opText(args) {
    const max = Math.max(1, numOr(args.max, 8000));
    let el;
    if (args.ref) {
      el = resolveRef(args.ref);
    } else {
      // Ana içerik kökü yeterince metin taşıyorsa gövde yerine onu okuyup gürültüyü azalt.
      let main = null;
      let mainLen = 0;
      if (!args.all) {
        const sels = [
          "article", "main", "[role=main]", "[class*=articleBody]", "[class*=article-body]",
          "[class*=post-content]", "[class*=entry-content]", "#content", ".content"
        ];
        for (const s of sels) {
          const hits = document.querySelectorAll(s);
          if (!hits.length) continue;
          for (const h of hits) {
            const len = safeInnerText(h).length;
            if (!main || len > mainLen) {
              main = h;
              mainLen = len;
            }
          }
          break;
        }
      }
      el = main && mainLen >= 200 ? main : (document.body || document.documentElement);
    }
    let raw = safeInnerText(el);
    // Çerçeve kümesi (frameset) ya da içeriği tümüyle çerçevede olan sayfa: aynı kaynaklı çerçevelerin metni eklenir.
    if (!args.ref) {
      const collect = (doc, depth) => {
        if (depth > 4) return;
        for (const f of doc.querySelectorAll("frame, iframe")) {
          try {
            const idoc = f.contentDocument;
            if (!idoc || !idoc.body) continue;
            const t = safeInnerText(idoc.body).trim();
            if (t) raw += (raw ? "\n" : "") + "[frame " + (f.name || f.id || "") + "] " + t;
            collect(idoc, depth + 1);
          } catch (_) {}
        }
      };
      collect(el.ownerDocument || document, 0);
    }
    const query = typeof args.query === "string" ? args.query.trim() : "";
    let full = raw;
    let matches = -1;
    if (query) {
      // Eşleşen satırlar ile birer komşusu döner; yinelenen satır tek kez yazılır.
      // "a|b" birden çok seçenek demektir (ajanlar düzenli ifade gibi yazıyor).
      const qs = query.toLowerCase().split("|").map((x) => x.trim()).filter(Boolean);
      const lines = raw.split("\n").filter((l) => l.trim());
      const keep = new Set();
      matches = 0;
      for (let i = 0; i < lines.length; i++) {
        const low = lines[i].toLowerCase();
        if (!qs.some((x) => low.includes(x))) continue;
        matches++;
        keep.add(i - 1);
        keep.add(i);
        keep.add(i + 1);
      }
      const out = [];
      const seen = new Set();
      for (const i of Array.from(keep).sort((a, b) => a - b)) {
        if (i < 0 || i >= lines.length || seen.has(lines[i])) continue;
        seen.add(lines[i]);
        out.push(lines[i]);
      }
      full = out.join("\n");
    }
    const truncated = full.length > max;
    let text = full;
    if (truncated) {
      // Satır ortasından kesmemek için sınır öncesi son satır sonuna hizala.
      const nl = full.lastIndexOf("\n", max);
      text = full.slice(0, nl > 0 ? nl : max);
    }
    const res = { text, truncated };
    if (truncated) res.total = full.length;
    if (matches >= 0) res.matches = matches;
    if (!text.trim()) res.note = "metin yok: sayfa yalnız görsel/canvas içeriyor olabilir";
    return res;
  }

  function opRect(args) {
    const el = resolveRef(args.ref);
    let r = topViewportRect(el);
    const cx0 = r.left + r.width / 2;
    const cy0 = r.top + r.height / 2;
    if (isOffscreen(r) || cx0 < 0 || cy0 < 0 || cx0 >= window.innerWidth || cy0 >= window.innerHeight) {
      el.scrollIntoView({ block: "center", inline: "center" });
      r = topViewportRect(el);
    }
    const chrome_x = Math.round((window.outerWidth - window.innerWidth) / 2);
    const chrome_y = Math.round(window.outerHeight - window.innerHeight - chrome_x);
    return {
      x: Math.round(r.left),
      y: Math.round(r.top),
      w: Math.round(r.width),
      h: Math.round(r.height),
      cx: Math.round(r.left + r.width / 2),
      cy: Math.round(r.top + r.height / 2),
      chrome_x,
      chrome_y,
      dpr: window.devicePixelRatio || 1,
      zoom: 1
    };
  }

  // Yükleme göstergesi varken sayfa "durgun" sayılmaz (zamanlayıcıyla gelen içerik DOM'u değiştirmez).
  function pageBusy() {
    try {
      if (document.querySelector('[aria-busy="true"], progress, [role="progressbar"]')) return true;
      for (const el of document.querySelectorAll('img[src*="load" i], img[src*="spin" i], img[src*="ajax" i], [class*="loading" i], [class*="spinner" i], [id*="loading" i]')) {
        const r = el.getBoundingClientRect();
        if (r.width > 0 && r.height > 0) return true;
      }
      if (typeof document.getAnimations === "function" &&
          document.getAnimations().some((a) => a.playState === "running" && a.effect && a.effect.getTiming && a.effect.getTiming().iterations === Infinity)) {
        return true;
      }
    } catch (_) {}
    return false;
  }

  function opWait(args) {
    const total = Math.max(0, numOr(args.timeout_ms, 5000));
    const wantText = typeof args.text === "string" && args.text ? args.text : "";
    const wantGone = typeof args.gone === "string" && args.gone ? args.gone : "";
    const wantUrl = typeof args.url === "string" && args.url ? args.url : "";
    // Sayfa bu kadar süre hiç değişmezse beklenen şey gelmeyecektir: süre dolmadan dönülür (0 = kapalı).
    const idleMs = Math.max(0, numOr(args.idle_ms, 0));
    const t0 = Date.now();

    // Koşulsuz bekleme = sayfanın yüklenmesini bekle (yavaş sitede "hâlâ yükleniyor" durumunun çıkışı).
    const unconditional = !wantText && !wantGone && !wantUrl;
    const isMatched = () => {
      if (unconditional) return document.readyState === "complete";
      if (wantUrl && !location.href.includes(wantUrl)) return false;
      if (wantText || wantGone) {
        const body = document.body || document.documentElement;
        const txt = body ? safeInnerText(body) : "";
        if (wantText && !txt.includes(wantText)) return false;
        if (wantGone && txt.includes(wantGone)) return false;
      }
      return true;
    };

    if (isMatched() || total === 0) {
      return Promise.resolve({ matched: isMatched(), elapsed_ms: Date.now() - t0, url: location.href });
    }

    return new Promise((resolve) => {
      let done = false;
      let timer = null;
      let tick = null;
      const finish = (matched) => {
        if (done) return;
        done = true;
        mutWaiters.delete(check);
        clearTimeout(timer);
        clearInterval(tick);
        const out = { matched, elapsed_ms: Date.now() - t0, url: location.href };
        // Beklenen metnin geçtiği satır da döner: ajan ayrıca okumak zorunda kalmaz.
        if (matched && wantText) {
          const body = document.body || document.documentElement;
          const ln = (body ? safeInnerText(body) : "").split("\n").find((l) => l.includes(wantText));
          if (ln) out.line = clip(ln, 200);
        }
        resolve(out);
      };
      const check = () => {
        if (isMatched()) finish(true);
      };
      const idleCheck = () => {
        check();
        if (done || !idleMs || unconditional || document.readyState !== "complete" || pageBusy()) return;
        if (Date.now() - Math.max(t0, lastMutAt) < idleMs) return;
        done = true;
        mutWaiters.delete(check);
        clearTimeout(timer);
        clearInterval(tick);
        resolve({ matched: false, idle: true, elapsed_ms: Date.now() - t0, url: location.href });
      };
      mutWaiters.add(check);
      tick = setInterval(idleCheck, 100);
      timer = setTimeout(() => finish(isMatched()), total);
    });
  }

  // Dosya girişine DataTransfer ile dosya yerleştirip input/change olaylarını tetikler.
  async function opUpload(args) {
    const ref = args.ref;
    let el = resolveRef(ref);
    const isFileInput = (n) => Boolean(n) && n.tagName === "INPUT" && (n.type || "").toLowerCase() === "file";
    if (!isFileInput(el)) {
      // Ref bir sarmalayıcıya ya da etikete işaret ediyorsa içindeki dosya girişini bul.
      const lbl = el.closest ? el.closest("label") : null;
      const inner = (el.querySelector && el.querySelector('input[type="file"]')) ||
        (lbl && lbl.control) || null;
      if (!isFileInput(inner)) throw new Error("dosya girişi değil: " + ref);
      el = inner;
    }
    const list = Array.isArray(args.files) ? args.files : [];
    if (!list.length) throw new Error("dosya listesi boş: " + ref);
    const win = el.ownerDocument.defaultView || window;
    const dt = new win.DataTransfer();
    const names = [];
    for (const f of list) {
      const bin = atob(String((f && f.b64) || ""));
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      const file = new win.File([bytes], String((f && f.name) || "dosya"), {
        type: (f && f.type) || "application/octet-stream"
      });
      dt.items.add(file);
      names.push(file.name);
    }
    if (!el.multiple && list.length > 1) throw new Error("bu giriş tek dosya kabul eder");
    const v0 = version;
    el.files = dt.files;
    el.dispatchEvent(new win.Event("input", { bubbles: true }));
    el.dispatchEvent(new win.Event("change", { bubbles: true }));
    const res = await finishAction(v0);
    res.files = names;
    return res;
  }

  // Belge hâlâ ayrıştırılıyorsa (yavaş bir betik gövdeyi bekletiyor) özet boş çıkar: gövde gelene dek bekle.
  function domReady(maxMs = 8000) {
    if (document.readyState !== "loading") return Promise.resolve();
    return new Promise((resolve) => {
      const done = () => {
        clearTimeout(timer);
        document.removeEventListener("DOMContentLoaded", done);
        resolve();
      };
      const timer = setTimeout(done, maxMs);
      document.addEventListener("DOMContentLoaded", done);
    });
  }

  // ---- İleti yönlendirici ----
  async function dispatch(op, args) {
    if (["click", "type", "select", "check", "key", "hover", "focus", "drag", "upload"].includes(op)) {
      busyBeforeAction = pageBusy();
    }
    switch (op) {
      case "version": return version;
      case "ver": return { version, url: location.href, title: document.title || "" };
      case "snapshot": await domReady(); return opSnapshot(args);
      case "click": return opClick(args);
      case "type": return opType(args);
      case "select": return opSelect(args);
      case "check": return opCheck(args);
      case "hover": return opHover(args);
      case "drag": return opDrag(args);
      case "focus": return opFocus(args);
      case "key": return opKey(args);
      case "scroll": return opScroll(args);
      case "text": await domReady(); return opText(args);
      case "upload": return opUpload(args);
      case "rect": return opRect(args);
      case "wait": return opWait(args);
      default: throw new Error("bilinmeyen sayfa op'u: " + op);
    }
  }

  browser.runtime.onMessage.addListener((msg) => {
    if (!msg || typeof msg !== "object" || typeof msg.op !== "string") return undefined;
    const args = msg.args && typeof msg.args === "object" ? msg.args : {};
    return (async () => {
      try {
        const result = await dispatch(msg.op, args);
        return { ok: true, result };
      } catch (e) {
        return { ok: false, error: errText(e) };
      }
    })();
  });
})();
