// hooks.js bu sarmalayıcının içine aynen konur; Firefox'a özgü adlar yerel karşılıklarla verilir.
// `window` gölgelenir ki sayfaya görünür genel ad bırakılmasın.
((real) => {
  const MARK = Symbol.for("pc-eye.hooks");
  if (real[MARK]) return;
  Object.defineProperty(real, MARK, { value: true });

  // Sayfa sonradan bu adları değiştirse de kayıt sürsün.
  const add = real.addEventListener.bind(real);
  const dispatch = real.dispatchEvent.bind(real);
  const Ev = real.CustomEvent;
  const stringify = real.JSON.stringify.bind(real.JSON);
  const parse = real.JSON.parse.bind(real.JSON);

  const window = {
    get top() { return real.top === real ? window : real.top; },
    addEventListener: add,
    wrappedJSObject: real
  };
  const browser = {
    runtime: {
      onMessage: {
        addListener(fn) {
          add("pc-eye-hook-down", (ev) => {
            try { fn(parse(ev.detail)); } catch (e) {}
          }, true);
        }
      },
      sendMessage(msg) {
        try { dispatch(new Ev("pc-eye-hook-up", { detail: stringify(msg) })); } catch (e) {}
      }
    }
  };
  const exportFunction = (fn, target, opts) => { target[opts.defineAs] = fn; };

  ((window, browser, exportFunction) => {
