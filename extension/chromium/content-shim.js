"use strict";

// Yalıtılmış dünya: content.js'e `browser.runtime` sağlar ve sayfa dünyasındaki hooks.js ile
// background arasında aktarır (Chrome'da exportFunction yok, sayfa dünyasında runtime de yok).
(() => {
  if (globalThis.__pcEyeShim) return;
  globalThis.__pcEyeShim = true;

  const UP = "pc-eye-hook-up";
  const DOWN = "pc-eye-hook-down";
  const rt = chrome.runtime;

  const onMessage = {
    addListener(fn) {
      rt.onMessage.addListener((msg, sender, respond) => {
        const r = fn(msg, sender);
        if (!r || typeof r.then !== "function") return undefined;
        r.then(respond, () => respond(undefined));
        return true;
      });
    }
  };

  globalThis.browser = {
    runtime: { onMessage, sendMessage: (m) => rt.sendMessage(m), getManifest: () => rt.getManifest() }
  };

  // Aynı anda (senkron) teslim edilir: eyleme özel diyalog yanıtı eylemden önce yerine oturur.
  const push = (p) => {
    if (!p || typeof p !== "object") return;
    window.dispatchEvent(new CustomEvent(DOWN, {
      detail: JSON.stringify({ hook: "policy", accept: p.accept, text: p.text })
    }));
  };
  const hello = () => {
    try {
      rt.sendMessage({ hook: "hello" }).then(push).catch(() => {});
    } catch (e) {}
  };

  const frameLabel = () => {
    try {
      return window === window.top ? "top" : (location.origin || "frame");
    } catch (e) {
      return "frame";
    }
  };

  // Sayfa bu olayı taklit edebilir: yalnız bilinen alanlar geçer, çerçeve ve adres buradan yazılır.
  window.addEventListener(UP, (ev) => {
    let m;
    try {
      m = JSON.parse(ev.detail);
    } catch (e) {
      return;
    }
    if (!m || typeof m !== "object") return;
    if (m.hook === "hello") return hello();
    if (m.hook !== "event") return;
    try {
      rt.sendMessage({
        hook: "event",
        kind: m.kind,
        type: m.type,
        message: m.message,
        answer: m.answer,
        level: m.level,
        text: m.text,
        frame: frameLabel(),
        url: String(location.href || "").slice(0, 200)
      }).catch(() => {});
    } catch (e) {}
  }, true);

  onMessage.addListener((msg) => {
    if (msg && msg.hook === "policy") push(msg);
    return undefined;
  });
  // İki dünyanın yükleme sırası garanti değil: politika bir de buradan istenir.
  hello();
})();
