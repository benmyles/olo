#!/usr/bin/python3
"""Rex's demo with screens in Activity (`OLO_REX_DEMO_ACTIVITY=screens`): a screen's row right-clicked, its
list scrolled first: the menu opens under the row where it is now (a screen's row is the one Ben met the
misplaced menu on, 2026-11-29), and Archive Screen is there: off for a screen that runs, on for a stopped one,
whose row leaves Activity once it is chosen ("i should be able to right click and archive agent screens from
within rex itself").

    screen_menu.py [BIN]     as scrolled_menu.py, whose session, folder and helpers this uses
"""
import json, os, shutil, sys, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import scrolled_menu as rig
from scrolled_menu import ts, nodes, wait, windows, rows, check, NAME, SCRATCH, OWN, BIN


def menu_items(pid):
    return [n for n in nodes(pid) or [] if n.get("role") == "MenuItem"]


def main():
    for d in ("home", "state", "cache", "data"):
        os.makedirs(f"{SCRATCH}/{d}", exist_ok=True)
    ts("start", NAME, "1280x800", "--light", "--scale", "1", "--home", f"{SCRATCH}/home", "--owner", str(os.getpid()))
    try:
        ts("run", NAME, *[f"{k}={v}" for k, v in OWN.items()], "OLO_REX_DEMO=1", "OLO_REX_DEMO_ACTIVITY=screens", "RUST_BACKTRACE=1", BIN)
        win = wait(lambda: next((w for w in windows() if w.get("title") == "Olo Rex Client" and w["content"]["width"] > 0), None), 25)
        if not win:
            return check("Rex's window", False, [w.get("title") for w in windows()])
        pid = win["pid"]
        tab = wait(lambda: next((n for n in nodes(pid) or [] if str(n.get("name") or "") == "Activity"), None), 10)
        if not tab:
            return check("Rex's window is drawn", False, None)
        at = win["content"]
        ts("click", NAME, str(int(at["x"] + tab["x"] + tab["width"] / 2)), str(int(at["y"] + tab["y"] + tab["height"] / 2)))
        stopped = lambda: [n for n in rows(pid) if "Stopped" in str(n.get("value") or "")]
        running = lambda: [n for n in rows(pid) if "Running" in str(n.get("value") or "") or "× " in str(n.get("value") or "") and "Stopped" not in str(n.get("value") or "")]
        if not wait(stopped, 8):
            return check("the demo's Activity lists a stopped screen", False, [(n.get("name"), n.get("value")) for n in rows(pid)][:20])
        # Into the top of the screen, so the list scrolls and a menu has room under any row.
        ts("ipc", NAME, json.dumps({"type": "arrange", "windows": [{"id": win["id"], "x": 0.0, "y": 0.0, "w": 1.0, "h": 0.5}]}))
        at = wait(lambda: next((w["content"] for w in windows() if w["id"] == win["id"] and w["content"]["height"] < 480), None), 8)
        if not at:
            return check("the window tiled into the top of the screen", False, [w.get("content") for w in windows()])
        time.sleep(0.5)
        first = rows(pid)[1]
        ts("move", NAME, str(int(at["x"] + first["x"] + 150)), str(int(at["y"] + first["y"] + 12)))
        who = stopped()[0].get("name")
        row_now = lambda: next((n for n in rows(pid) if n.get("name") == who), None)
        before = row_now()

        def in_sight(r):
            return r and at["height"] - 60 > r["y"] > 150

        # Scrolled until the stopped screen's row is in sight (and at least one notch).
        for _ in range(12):
            ts("wheel", NAME, "1")
            time.sleep(0.4)
            if in_sight(row_now()) and row_now()["y"] != before["y"]:
                break
        row = row_now()
        if not in_sight(row) or row["y"] == before["y"]:
            return check(f"{who}'s row scrolled into sight", False, {"before": before and before["y"], "now": row and row["y"], "window": at})
        spot = int(at["x"] + row["x"] + 150), int(at["y"] + row["y"] + 12)
        menu_at = max(spot[0], at["x"] + row["x"] + 12), at["y"] + row["y"] + row["height"] + 2
        ts("click", NAME, str(spot[0]), str(spot[1]), "right")
        items = wait(lambda: (lambda m: m if any(i.get("name") == "Archive Screen" for i in m) else None)(menu_items(pid)), 5)
        if not items:
            return check("a screen's row has Archive Screen", False, [i.get("name") for i in menu_items(pid)])
        item = next(i for i in items if i.get("name") == "Archive Screen")
        check(f"Archive Screen is on for a stopped screen ({who})", item.get("enabled") is not False, {k: item.get(k) for k in ("enabled", "y")})
        # Clicked where the menu must be, under the row as it is now: chosen, the row leaves Activity.
        ts("click", NAME, str(int(menu_at[0] + item["x"] + 20)), str(int(menu_at[1] + item["y"] + item["height"] / 2)))
        # (One reading that has its neighbours and not it: a reading that failed is not "gone".)
        gone = wait(lambda: (lambda r: bool(r) and len(r) > 3 and not any(n.get("name") == who for n in r))(rows(pid)), 6)
        ts("key", NAME, "1")
        check(f"a scrolled screen row's menu opens under the row (scrolled {int(before['y'] - row['y'])} points): Archive Screen, clicked there, archives {who}", bool(gone), {"still listed": bool(row_now()), "menu expected at": [int(v) for v in menu_at]})
        # Copy Reference on a screen's row: what is on the clipboard names that screen, in one word.
        ref_row = next((n for n in rows(pid) if "×" in str(n.get("value") or "") and at["height"] - 60 > n["y"] > 150), None)
        if ref_row:
            rx, ry = int(at["x"] + ref_row["x"] + 150), int(at["y"] + ref_row["y"] + 12)
            ts("click", NAME, str(rx), str(ry), "right")
            it = wait(lambda: next((i for i in menu_items(pid) if i.get("name") == "Copy Reference"), None), 5)
            if it:
                ts("click", NAME, str(int(max(rx, at["x"] + ref_row["x"] + 12) + it["x"] + 20)), str(int(at["y"] + ref_row["y"] + ref_row["height"] + 2 + it["y"] + it["height"] / 2)))
                time.sleep(0.6)
            ts("key", NAME, "1")
            env = dict(rig.ENV)
            for line in ts("env", NAME).splitlines():
                line = line.removeprefix("export ").strip()
                if "=" in line:
                    k, v = line.split("=", 1)
                    env[k] = v.strip("'\"")
            import subprocess
            got = subprocess.run([f"{rig.TARGET}/debug/olo-pbpaste"], env=env, capture_output=True, text=True, timeout=20).stdout.strip()
            check(f"Copy Reference on a screen's row ({ref_row.get('name')}): the clipboard holds its reference", got.startswith("rex-screen://") and " " not in got and "/" in got[len("rex-screen://"):], got[:160])
        # A screen that runs: Archive Screen is there, and off.
        run = next((n for n in rows(pid) if "Stopped" not in str(n.get("value") or "") and "×" in str(n.get("value") or "") and at["height"] - 60 > n["y"] > 150), None)
        if run:
            ts("click", NAME, str(int(at["x"] + run["x"] + 150)), str(int(at["y"] + run["y"] + 12)), "right")
            it = wait(lambda: next((i for i in menu_items(pid) if i.get("name") == "Archive Screen"), None), 5)
            ts("key", NAME, "1")
            check(f"Archive Screen is off for a screen that runs ({run.get('name')})", bool(it) and it.get("enabled") is False, it and {k: it.get(k) for k in ("name", "enabled")})
        else:
            check("a running screen's row in sight", False, [(n.get("name"), n.get("value"), n["y"]) for n in rows(pid)][:20])
    finally:
        ts("stop", NAME)
        shutil.rmtree(SCRATCH, ignore_errors=True)


main()
print("ALL OK" if rig.ok else "SOMETHING FAILED")
sys.exit(0 if rig.ok else 1)
