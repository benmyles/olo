#!/usr/bin/python3
"""Rex's demo, its Activity list scrolled, a row right-clicked: the row's menu opens under the row where it
is NOW, and what is chosen from it there is what was meant (Ben, 2026-11-29: "i right clicked the kn-3 screen
row in the sidebar and the context menu appeared way below that row").

    scrolled_menu.py [BIN]   BIN: another build of olo-rex to try; else this tree's dev build
                             (REX_TREE_TARGET: where this tree's builds are, when not in its target/)

Each row had kept where it was painted and its menu was put under that; a list moves its rows as it scrolls
without painting them again, so the menu opened where the row had been: by the list's whole scroll below it.
The window is tiled into the top of a tall screen, so the list scrolls and a menu has room under any row; one
wheel notch; the row under the pointer right-clicked; "Keep It Going" clicked where the menu must be (under
the row as the window's tree now gives it); the menu opened again has it ticked. With the menu elsewhere the
click lands on another item, or on none.
"""
import json, os, socket, subprocess, sys, time

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
NAME = os.environ.get("REX_TREE_NAME", "rex-scrolled-menu")
SCRATCH = os.environ.get("REX_TREE_DIR", "/var/tmp/olo-rex-scrolled-menu")
TARGET = os.environ.get("REX_TREE_TARGET", f"{ROOT}/target")
BIN = sys.argv[1] if len(sys.argv) > 1 else f"{TARGET}/debug/olo-rex"
ENV = {k: v for k, v in os.environ.items() if k not in ("WAYLAND_DISPLAY", "DISPLAY")} | {"CARGO_TARGET_DIR": TARGET}
ok = True


def ts(*a):
    return subprocess.run(["/usr/bin/python3", f"{ROOT}/tools/dev/tsession", *a], capture_output=True, text=True, env=ENV).stdout


def check(what, passed, shown):
    global ok
    ok = ok and bool(passed)
    print(("ok   " if passed else "FAIL ") + what + ":", repr(shown)[:300], flush=True)


def windows():
    try:
        return json.loads(ts("ipc", NAME, '{"type":"list_windows"}') or "{}").get("windows", [])
    except ValueError:
        return []


def nodes(pid, within=3.0):
    """What agents read of the app's windows; None if it doesn't answer in time."""
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(within)
    try:
        s.connect(f"/run/user/{os.getuid()}/olo-menus-{pid}.sock")
        s.sendall(b'{"tree":true}\n')
        tree = json.loads(s.makefile().readline() or "[]")
    except (OSError, ValueError):
        return None
    finally:
        s.close()
    out = []

    def walk(v):
        if isinstance(v, dict):
            if "role" in v:
                out.append(v)
            for x in v.values():
                walk(x)
        elif isinstance(v, list):
            for x in v:
                walk(x)

    walk(tree)
    return out


def wait(what, within=8.0, every=0.1):
    until = time.monotonic() + within
    while time.monotonic() < until:
        got = what()
        if got:
            return got
        time.sleep(every)
    return None


def rows(pid):
    return [n for n in nodes(pid) or [] if n.get("role") == "ListItem"]


def main():
    os.makedirs(f"{SCRATCH}/home", exist_ok=True)
    ts("stop", NAME)
    ts("start", NAME, "1280x800", "--light", "--scale", "1", "--home", f"{SCRATCH}/home", "--owner", "none")
    try:
        ts("run", NAME, "OLO_REX_DEMO=1", "RUST_BACKTRACE=1", BIN)
        win = wait(lambda: next((w for w in windows() if w.get("title") == "Rex" and w["content"]["width"] > 0), None), 25)
        if not win:
            return check("Rex's window", False, [w.get("title") for w in windows()])
        pid = win["pid"]
        tab = wait(lambda: next((n for n in nodes(pid) or [] if str(n.get("name") or "") == "Activity"), None), 10)
        if not tab:
            return check("Rex's window is drawn", False, None)
        at = win["content"]
        ts("click", NAME, str(int(at["x"] + tab["x"] + tab["width"] / 2)), str(int(at["y"] + tab["y"] + tab["height"] / 2)))
        if not wait(lambda: len(rows(pid)) >= 4, 8):
            return check("Activity lists its rows", False, [n.get("name") for n in rows(pid)])
        # Into the top of the screen: the list scrolls, and a menu has the rest of the screen under it.
        ts("ipc", NAME, json.dumps({"type": "arrange", "windows": [{"id": win["id"], "x": 0.0, "y": 0.0, "w": 1.0, "h": 0.36}]}))
        time.sleep(2.0)
        at = next(w for w in windows() if w["id"] == win["id"])["content"]
        before = rows(pid)
        second = before[1]
        spot = int(at["x"] + second["x"] + 150), int(at["y"] + second["y"] + 12)
        ts("move", NAME, str(spot[0]), str(spot[1]))
        ts("wheel", NAME, "1")
        moved = wait(lambda: (lambda r: r if r and r[1]["y"] != second["y"] else None)(rows(pid)), 5)
        if not moved:
            return check("the list scrolls in a short window", False, [(n.get("name"), n["y"]) for n in rows(pid)])
        row = next((n for n in moved if n["y"] <= spot[1] - at["y"] < n["y"] + n["height"]), None)
        if not row:
            return check("a row under the pointer once scrolled", False, [(n.get("name"), n["y"]) for n in moved])
        # (Where the menu must open: under the row as it is now, at the pointer's x, 12 points in at least.)
        menu_at = max(spot[0], at["x"] + row["x"] + 12), at["y"] + row["y"] + row["height"] + 2

        def ticked():
            ts("click", NAME, str(spot[0]), str(spot[1]), "right")
            it = wait(lambda: next((n for n in nodes(pid) or [] if n.get("role") == "MenuItem" and n.get("name") == "Keep It Going"), None), 5)
            ts("key", NAME, "1")  # (Escape, by its key code)
            wait(lambda: (lambda f: f is not None and not any(n.get("role") == "MenuItem" for n in f))(nodes(pid)), 3)
            return it and bool(it.get("checked"))

        was = ticked()
        ts("click", NAME, str(spot[0]), str(spot[1]), "right")
        item = wait(lambda: next((n for n in nodes(pid) or [] if n.get("role") == "MenuItem" and n.get("name") == "Keep It Going"), None), 5)
        if not item:
            return check("the row's menu has Keep It Going", False, [n.get("name") for n in nodes(pid) or [] if n.get("role") == "MenuItem"])
        ts("click", NAME, str(int(menu_at[0] + item["x"] + 20)), str(int(menu_at[1] + item["y"] + item["height"] / 2)))
        time.sleep(0.5)
        ts("key", NAME, "1")  # (A menu left open by a click that missed it: put away.)
        time.sleep(0.3)
        now = ticked()
        check(
            f"a scrolled row's menu opens under the row ({row.get('name')}, scrolled {int(second['y'] - moved[1]['y'])} points): Keep It Going, clicked there, is ticked",
            was is False and now is True,
            {"ticked before": was, "after": now, "menu expected at": [int(v) for v in menu_at]},
        )
    finally:
        ts("stop", NAME)


main()
print("ALL OK" if ok else "SOMETHING FAILED")
sys.exit(0 if ok else 1)
