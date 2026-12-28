"""trycua/cua'nın kendi temel görevleri (cua-bench-basic) için uyarlayıcı.

Görev metni, sayfa ve denetim kodu değiştirilmeden onların `main.py` ve `gui/index.html`
dosyalarından gelir; burada yalnız `cua_bench` çatısının kullanılan küçük bölümü taklit edilir.
Sayfa onların webview penceresi yerine Firefox'ta açılır. Kaynak dosyalar depoya kopyalanmaz.
"""
import asyncio
import http.server
import json
import queue
import sys
import threading
import types
from pathlib import Path

DIR = Path.home() / ".local/share/pc-eye/rivals/cua-bench-basic"
# Uzun yoklama: denetim, görev bittikten sonra sayfanın kendi değişkenlerini okur.
AGENT_JS = """<script>(async()=>{for(;;){try{const r=await fetch('/__poll');if(r.status!==200)continue;
let v=null;try{v=(0,eval)(await r.text())}catch(e){}
await fetch('/__result',{method:'POST',body:JSON.stringify(v===undefined?null:v)})}
catch(e){await new Promise(s=>setTimeout(s,500))}}})()</script>"""


class Task:
    def __init__(self, description, metadata, computer=None):
        self.description, self.metadata, self.computer = description, metadata, computer


class PageSession:
    """`cb.DesktopSession` yerine: pencereyi yerel sunucudan açtırır, ifadeleri sayfada çalıştırır."""

    def __init__(self):
        self.asked, self.answers = queue.Queue(), queue.Queue()
        self.html = self.title = self.server = None

    async def launch_window(self, html, title, **_size):
        self.html, self.title = html, title
        return 1

    async def execute_javascript(self, _pid, expr):
        self.asked.put(expr)
        return self.answers.get(timeout=10)

    def serve(self):
        session = self
        page = (f"<!doctype html><meta charset=utf-8><title>{self.title}</title>" + self.html + AGENT_JS).encode()

        class Handler(http.server.BaseHTTPRequestHandler):
            def reply(self, code, body=b"", kind="text/plain"):
                self.send_response(code)
                self.send_header("Content-Type", f"{kind}; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                if self.path != "/__poll":
                    return self.reply(200, page, "text/html")
                try:
                    self.reply(200, session.asked.get(timeout=20).encode())
                except queue.Empty:
                    self.reply(204)

            def do_POST(self):
                session.answers.put(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
                self.reply(204)

            def log_message(self, *_):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        return f"http://127.0.0.1:{self.server.server_address[1]}/"


def _stub():
    cb = types.ModuleType("cua_bench")
    images = types.ModuleType("cua_bench.images")
    images.image = lambda name: name
    cb.Task, cb.DesktopSession, cb.images = Task, PageSession, images
    for role in ("tasks_config", "setup_task", "evaluate_task", "solve_task"):
        setattr(cb, role, lambda split, role=role: lambda fn: setattr(fn, "cb_role", role) or fn)
    return {"cua_bench": cb, "cua_bench.images": images}


def open_task(name, rng):
    """(görev, oturum, adres, denetle()) döner; `denetle` onların `evaluate` sonucunu verir."""
    path = DIR / name / "main.py"
    if not path.exists():
        raise RuntimeError(f"cua-bench-basic yok: {path}")
    sys.modules.update(_stub())
    ns = {"__name__": f"cua_basic_{name}", "__file__": str(path)}
    exec(compile(path.read_text("utf-8"), str(path), "exec"), ns)
    roles = {f.cb_role: f for f in ns.values() if hasattr(f, "cb_role")}
    task = rng.choice(roles["tasks_config"]())
    session = PageSession()
    asyncio.run(roles["setup_task"](task, session))

    def evaluate():
        try:
            score = asyncio.run(roles["evaluate_task"](task, session))[0]
        except queue.Empty:
            return False, "sayfa yanıt vermedi"
        return score == 1.0, "ok" if score == 1.0 else "cua denetimi: 0.0"
    return task, session, session.serve(), evaluate
