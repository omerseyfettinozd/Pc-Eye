#!/usr/bin/env python3
"""Masaüstü rakiplerini (F13) yalnız ajan oturumunu görecek biçimde çalıştırır.

    rival_sandbox.py --session <ad> [--path <klasör>] [--setenv A=B] -- <komut> ...

Rakipler kullanıcının ev klasörünü, gerçek Wayland/Hyprland soketlerini, oturum D-Bus'ını, X11'i,
`/dev/uinput`'u ve ağı görmez. Görünenler: iç içe Hyprland'in soketleri ve oturumun erişilebilirlik
yolu. Rakiplerin çoğu o yolun adresini `org.a11y.Bus`'tan sorar; özel D-Bus'ta bunu bu betik yanıtlar.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

RUNTIME = Path(os.environ.get("XDG_RUNTIME_DIR") or f"/run/user/{os.getuid()}")
A11Y_XML = """<node><interface name="org.a11y.Bus">
<method name="GetAddress"><arg type="s" direction="out"/></method></interface>
<interface name="org.a11y.Status"><property name="IsEnabled" type="b" access="readwrite"/>
<property name="ScreenReaderEnabled" type="b" access="readwrite"/></interface></node>"""


def inner(cmd):
    """Özel D-Bus'ın içinde: org.a11y.Bus'ı sahiplenir, rakibi çalıştırır, o bitince çıkar."""
    from gi.repository import Gio, GLib
    address = os.environ["AT_SPI_BUS_ADDRESS"]
    status = {"IsEnabled": True, "ScreenReaderEnabled": False}
    loop = GLib.MainLoop()
    # Portal servisleri yolun çıktısını devralıp günlük basar; MCP kanalına (stdout) karışmasın.
    sock = RUNTIME / "bus"
    os.environ["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={sock}"
    daemon = subprocess.Popen(["dbus-daemon", "--session", "--nofork", f"--address=unix:path={sock}"],
                              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    while not sock.exists():
        if daemon.poll() is not None:
            sys.exit("rakip kum havuzu: dbus-daemon açılmadı")
        time.sleep(0.02)
    bus = Gio.bus_get_sync(Gio.BusType.SESSION)
    bus.set_exit_on_close(False)

    def call(_c, _s, _p, _i, _m, _a, invocation):
        invocation.return_value(GLib.Variant("(s)", (address,)))

    def setter(_c, _s, _p, _i, name, value):
        status[name] = value.get_boolean()
        return True

    for iface in Gio.DBusNodeInfo.new_for_xml(A11Y_XML).interfaces:
        bus.register_object("/org/a11y/bus", iface, call,
                            lambda _c, _s, _p, _i, name: GLib.Variant("b", status[name]), setter)
    code = [1]

    def owned(*_):
        # stdin/stdout MCP kanalıdır: rakip onları aynen devralır.
        proc = subprocess.Popen(cmd)

        def done(_pid, st):
            code[0] = os.waitstatus_to_exitcode(st)
            loop.quit()
        GLib.child_watch_add(GLib.PRIORITY_DEFAULT, proc.pid, done)

    Gio.bus_own_name_on_connection(bus, "org.a11y.Bus", Gio.BusNameOwnerFlags.NONE, owned,
                                   lambda *_: loop.quit())
    loop.run()
    daemon.terminate()
    sys.exit(code[0] if code[0] >= 0 else 1)


def build(info, home, cmd, paths=(), setenv=()):
    if info.get("backend") != "hyprland" or not info.get("a11y_bus"):
        raise SystemExit("rakip kum havuzu, kendi erişilebilirlik yolu olan bir Hyprland oturumu ister")
    rt = str(RUNTIME)
    wl, sig = info["wayland_display"], info["signature"]
    a11y = info["a11y_bus"].removeprefix("unix:path=")
    me = str(Path(__file__).resolve())
    real_home = str(Path.home())
    args = ["bwrap", "--die-with-parent", "--new-session", "--unshare-net", "--unshare-ipc", "--clearenv",
            "--ro-bind", "/usr", "/usr", "--ro-bind", "/etc", "/etc", "--proc", "/proc", "--dev", "/dev",
            "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib", "/lib64", "--symlink", "usr/bin", "/bin",
            "--symlink", "usr/bin", "/sbin", "--ro-bind", "/sys", "/sys", "--tmpfs", "/tmp",
            "--perms", "0700", "--tmpfs", rt,
            "--bind", f"{rt}/{wl}", f"{rt}/{wl}", "--ro-bind", f"{rt}/hypr/{sig}", f"{rt}/hypr/{sig}",
            "--bind", a11y, a11y,
            "--tmpfs", real_home, "--bind", str(home), "/tmp/home", "--ro-bind", me, me]
    for p in paths:
        args += ["--ro-bind", str(p), str(p)]
    env = {"HOME": "/tmp/home", "XDG_RUNTIME_DIR": rt, "WAYLAND_DISPLAY": wl,
           "HYPRLAND_INSTANCE_SIGNATURE": sig, "AT_SPI_BUS_ADDRESS": info["a11y_bus"],
           "XDG_CURRENT_DESKTOP": "Hyprland", "XDG_SESSION_TYPE": "wayland",
           "LANG": os.environ.get("LANG", "C.UTF-8"), "USER": "eval", "DO_NOT_TRACK": "1",
           "PATH": ":".join([str(p) for p in paths if Path(p).is_dir()] + ["/usr/bin"])}
    env.update(kv.split("=", 1) for kv in setenv)
    for k, v in env.items():
        args += ["--setenv", k, v]
    return args + ["/usr/bin/python3", "-I", me, "--inner", "--", *cmd]


def main():
    if sys.argv[1:3] == ["--inner", "--"]:
        inner(sys.argv[3:])
    ap = argparse.ArgumentParser()
    ap.add_argument("--session", required=True)
    ap.add_argument("--path", action="append", default=[])
    ap.add_argument("--setenv", action="append", default=[])
    ap.add_argument("cmd", nargs=argparse.REMAINDER)
    a = ap.parse_args()
    cmd = a.cmd[1:] if a.cmd[:1] == ["--"] else a.cmd
    info = json.loads((RUNTIME / "pc-eye/sessions" / a.session / "session.json").read_text())
    home = tempfile.mkdtemp(prefix="rival-home-")
    try:
        sys.exit(subprocess.run(build(info, home, cmd, a.path, a.setenv)).returncode)
    finally:
        shutil.rmtree(home, ignore_errors=True)


if __name__ == "__main__":
    main()
