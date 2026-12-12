"""Choose Sleep in the Olo menu of the built Deskbar on a private desktop,
whose system bus is the test's own (sleep.rs)."""

import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import time

HANG_GUARD = 75
root = Path(os.environ["TSESSION_DIR"])
home = root / "home"
deskbar = Path(sys.argv[1])
tool = Path(__file__).resolve().parents[3] / "tools/dev/tsession"
bus = os.environ["DBUS_SYSTEM_BUS_ADDRESS"]
assert bus == f"unix:path={root}/system-bus", "never the computer's logind: Sleep would suspend it"
assert root == Path(os.environ["TMPDIR"]) and home == Path.home()
home.mkdir()


def session(action, *args):
    return subprocess.run([sys.executable, "-I", tool, action, "s", *map(str, args)],
                          check=True, timeout=HANG_GUARD, capture_output=True, text=True).stdout


def wait(what, read):
    deadline = time.monotonic() + HANG_GUARD
    while time.monotonic() < deadline:
        if result := read():
            return result
        time.sleep(0.02)
    raise AssertionError(f"waiting for {what}")


def request(path, /, **msg):
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(HANG_GUARD)
        stream.connect(str(path))
        stream.sendall(json.dumps(msg).encode() + b"\n")
        return json.loads(stream.makefile().readline())


def bar_on_screen():
    """A row of the screen's top is one flat colour, not the desktop's."""
    path = root / "shot.rgba"
    assert request(server, type="screenshot", path=str(path), format="rgba")["type"] == "ok"
    pixels = path.read_bytes()
    width = int.from_bytes(pixels[:4], "little")

    def pixel(x, y):
        at = 8 + 4 * (y * width + x)
        return pixels[at:at + 4]

    row = {pixel(x, 10) for x in range(300, 900)}
    return len(row) == 1 and pixel(300, 100) not in row


def node(name, role):
    path = Path(info["XDG_RUNTIME_DIR"]) / f"olo-menus-{pid}.sock"
    if not path.exists():
        return None
    return next((n for tree in request(path, tree=True) for n in tree["nodes"]
                 if n["role"] == role and n.get("name") == name), None)


session("start", "1280x800", "--scale", 1, "--owner", os.getpid(), "--home", home)
try:
    info = json.loads((root / "desks/s/env.json").read_text())
    server = info["OLO_SOCKET"]
    # A row along the top, so the Olo menu opens at a known place under it.
    settings = request(server, type="get_settings")["settings"]
    settings["deskbar"]["place"] = "top"
    assert request(server, type="set_settings", settings=settings)["type"] == "ok"
    pid = int(re.search(r"\bpid (\d+)", session("run", deskbar))[1])

    def on_the_tests_bus():
        environ = Path(f"/proc/{pid}/environ").read_bytes().split(b"\0")
        return f"DBUS_SYSTEM_BUS_ADDRESS={bus}".encode() in environ

    # Checked on the running Deskbar itself before anything is clicked.
    wait("Deskbar on the test's bus", on_the_tests_bus)
    wait("the Olo menu's tile", lambda: node("Olo", "Button"))
    # The tree lists the tile before the bar's first frame, and a click
    # sent then lands on the desktop.
    wait("the bar on screen", bar_on_screen)
    session("click", 20, 15)
    item = wait("Sleep in the Olo menu", lambda: node("Sleep", "MenuItem"))
    session("click", 72, int(30 + item["y"] + item["height"] / 2))
    wait("logind to be asked", (root / "asked").exists)
finally:
    session("stop")
