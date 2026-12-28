"use strict";

// background.js Firefox'un `browser.*` arayüzüyle yazılı; yasak liste, çerçeve ve diyalog
// kuralları ikiye ayrılmasın diye dosya aynen kullanılır, farklar yalnız burada kapatılır.
(() => {
  const c = chrome;

  // Firefox dinleyicisi Promise döndürür; Chrome sendResponse + `true` bekler.
  const onMessage = {
    addListener(fn) {
      c.runtime.onMessage.addListener((msg, sender, respond) => {
        const r = fn(msg, sender);
        if (!r || typeof r.then !== "function") return undefined;
        r.then(respond, () => respond(undefined));
        return true;
      });
    }
  };

  function connectNative(name) {
    const p = c.runtime.connectNative(name);
    const port = {
      error: null,
      onMessage: p.onMessage,
      postMessage: (m) => p.postMessage(m),
      onDisconnect: {
        addListener(fn) {
          p.onDisconnect.addListener(() => {
            port.error = c.runtime.lastError || null;
            fn();
          });
        }
      }
    };
    return port;
  }

  // Firefox'un `originUrl` alanı Chrome'da `initiator`; yasak sayfanın istekleri yine gizlenmeli.
  const requestEvent = (ev) => ({
    addListener(fn, filter) {
      ev.addListener((d) => { fn(d.initiator ? Object.assign({ originUrl: d.initiator }, d) : d); }, filter);
    }
  });

  // Hata ayıklayıcı yalnız iş süresince bağlanır; aynı sekmede iki bağlantı çakışmasın diye sırayla.
  let queue = Promise.resolve();
  function withDebugger(tabId, work) {
    const run = async () => {
      const target = { tabId };
      await c.debugger.attach(target, "1.3");
      try {
        return await work((method, params) => c.debugger.sendCommand(target, method, params));
      } finally {
        await c.debugger.detach(target).catch(() => {});
      }
    };
    const out = queue.then(run, run);
    queue = out.catch(() => {});
    return out;
  }

  // MV3 metinden kod çalıştırmaya izin vermez. Firefox'taki gibi yalıtılmış dünyada (sayfanın CSP'si
  // ve değişkenleri dışında) çalışır.
  const evalIsolated = (tabId, code) => withDebugger(tabId, async (send) => {
    const tree = await send("Page.getFrameTree");
    const world = await send("Page.createIsolatedWorld",
      { frameId: tree.frameTree.frame.id, worldName: "pc-eye-eval" });
    const r = await send("Runtime.evaluate", {
      expression: code,
      contextId: world.executionContextId,
      returnByValue: true,
      awaitPromise: true,
      timeout: 9000
    });
    if (r.exceptionDetails) {
      const x = r.exceptionDetails.exception;
      throw new Error(String((x && (x.description || x.value)) || r.exceptionDetails.text).split("\n")[0]);
    }
    return r.result.value;
  });

  // `tabs.goBack` kullanıcı dokunuşu görmemiş girdileri atlar (ajanın gezindiği her sayfa öyle):
  // geçmiş girdisine doğrudan gidilir. Girdi yoksa Firefox gibi sessizce yerinde kalınır.
  const historyStep = (tabId, delta) => withDebugger(tabId, async (send) => {
    const h = await send("Page.getNavigationHistory");
    const e = h.entries[h.currentIndex + delta];
    if (e) await send("Page.navigateToHistoryEntry", { entryId: e.id });
  });

  async function executeScript(tabId, d) {
    if (typeof d.code === "string") return [await evalIsolated(tabId, d.code)];
    const hooks = d.file === "hooks.js";
    return c.scripting.executeScript({
      target: { tabId, allFrames: !!d.allFrames },
      files: hooks ? ["hooks-main.js"] : ["content-shim.js", d.file],
      world: hooks ? "MAIN" : "ISOLATED",
      injectImmediately: true
    });
  }

  const bind = (obj, names) => Object.fromEntries(names.map((n) => [n, obj[n].bind(obj)]));

  globalThis.browser = {
    runtime: {
      onMessage,
      connectNative,
      getManifest: () => c.runtime.getManifest()
    },
    tabs: Object.assign(
      bind(c.tabs, ["query", "get", "create", "update", "remove", "reload", "sendMessage"]),
      {
        onRemoved: c.tabs.onRemoved,
        // Chrome süzgeç argümanı kabul etmez ve hata atar.
        onUpdated: { addListener: (fn) => c.tabs.onUpdated.addListener(fn) },
        executeScript,
        goBack: (tabId) => historyStep(tabId, -1),
        goForward: (tabId) => historyStep(tabId, 1)
      }
    ),
    windows: c.windows,
    webNavigation: c.webNavigation,
    webRequest: {
      onBeforeRequest: requestEvent(c.webRequest.onBeforeRequest),
      onCompleted: requestEvent(c.webRequest.onCompleted),
      onErrorOccurred: requestEvent(c.webRequest.onErrorOccurred)
    }
  };
})();
