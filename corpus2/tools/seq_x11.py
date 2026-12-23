"""Agent-like X11 sessions under Xvfb + openbox: one screen grab after every action.

usage: python3 seq_x11.py WORK OUTDIR
term_agent : xterm at 1920x1080, an agent typing shell commands and reading output
calc_agent : LibreOffice Calc at 1920x1080, an agent filling cells
"""
import os, sys, subprocess, time
WORK, OUT = sys.argv[1], sys.argv[2]

def screen(w, h, d=":77"):
    x = subprocess.Popen(["Xvfb", d, "-screen", "0", f"{w}x{h}x24", "-nolisten", "tcp"],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(1)
    env = dict(os.environ, DISPLAY=d, LANG="C.UTF-8")
    wm = subprocess.Popen(["openbox", "--config-file", os.path.join(WORK, "rc.xml")], env=env,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(0.5)
    return x, wm, env

def session(name, w, h, launch, wait, actions, disp=":77"):
    d = os.path.join(OUT, name); os.makedirs(d, exist_ok=True)
    x, wm, env = screen(w, h, disp)
    app = subprocess.Popen(launch, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    time.sleep(wait)
    for i, (kind, arg, pause) in enumerate(actions):
        if kind == "type":
            subprocess.run(["xdotool", "type", "--delay", "8", arg], env=env)
        elif kind == "key":
            subprocess.run(["xdotool", "key"] + arg.split(), env=env)
        time.sleep(pause)
        subprocess.run(["import", "-window", "root", "-depth", "8", os.path.join(d, f"{i:03d}.png")], env=env)
    print(name, len(actions), "frames", flush=True)
    for p in (app,):
        try: os.killpg(p.pid, 9)
        except Exception: pass
    wm.kill(); x.kill()

src = "/home/user/codec-research/scx/scx-core/src"
cmds = ["ls -la", "cd /home/user/codec-research/scx && git status 2>&1 | head", "ls scx-core/src",
        f"wc -l {src}/*.rs", f"grep -n 'fn pick_litn' -A12 {src}/lib.rs", "cargo build --release 2>&1 | tail -3",
        "./target/release/scx enc ../corpus2/shots/term2_ls_0.png /tmp/x.scx", "ls -la /tmp/x.scx",
        f"sed -n 1,40p {src}/photo.rs", "clear", "python3 -c 'print(sum(range(10**6)))'", "df -h | head", "uptime"]
acts = [("type", "", 0.5)]
for c in cmds:
    acts.append(("type", c[: len(c) // 2], 0.3))          # agent mid-typing
    acts.append(("type", c[len(c) // 2:], 0.3))
    acts.append(("key", "Return", 2.5 if "cargo" in c else 0.8))  # result on screen
term = ["xterm", "-maximized", "-fa", "JetBrains Mono", "-fs", "11", "-bg", "#1e1e1e", "-fg", "#d4d4d4", "+sb"]
session("term_agent", 1920, 1080, term, 2, acts)

acts = [("key", "ctrl+Home", 1.0)]
rows = [("Region", "Q1", "Q2", "Q3"), ("North", "120", "135", "150"), ("South", "98", "101", "97"),
        ("East", "143", "160", "171"), ("West", "88", "92", "110"), ("Total", "=SUM(B2:B5)", "=SUM(C2:C5)", "=SUM(D2:D5)")]
for r in rows:
    for j, v in enumerate(r):
        acts.append(("type", v, 0.25))
        acts.append(("key", "Tab" if j < len(r) - 1 else "Return", 0.35))
acts += [("key", "ctrl+Home", 0.5), ("key", "shift+ctrl+End", 0.5), ("key", "ctrl+b", 0.6), ("key", "ctrl+Home", 0.6)]
session("calc_agent", 1920, 1080, ["soffice", "--norestore", "--nologo", "--calc"], 14, acts, ":78")
