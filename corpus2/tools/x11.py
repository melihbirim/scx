"""Capture native X11 apps (xterm programs, vim, LibreOffice) under Xvfb + openbox.

usage: python3 x11.py OUTDIR WORKDIR
Real font rendering (Xft, optional subpixel AA), real toolkit UI. Each shot is a
full-screen grab of one maximised window at a given screen size.
"""
import os, sys, subprocess, time, random, shutil

OUT, WORK = sys.argv[1], sys.argv[2]
os.makedirs(OUT, exist_ok=True); os.makedirs(WORK, exist_ok=True)
SRC = "/home/user/codec-research/scx/scx-core/src"
random.seed(7)

def fontconf(rgba):
    p = os.path.join(WORK, f"fonts_{rgba}.conf")
    open(p, "w").write(f"""<?xml version="1.0"?><!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig><include ignore_missing="yes">/etc/fonts/fonts.conf</include>
<match target="font"><edit name="rgba" mode="assign"><const>{rgba}</const></edit>
<edit name="lcdfilter" mode="assign"><const>lcddefault</const></edit>
<edit name="hintstyle" mode="assign"><const>hintslight</const></edit></match></fontconfig>""")
    return p

def rcxml():
    p = os.path.join(WORK, "rc.xml")
    rc = open("/etc/xdg/openbox/rc.xml").read()
    rule = '<applications><application class="*"><maximized>yes</maximized></application></applications>'
    rc = rc.replace("<applications>", rule + "<!--", 1).replace("</applications>", "-->", 1) if "<applications>" in rc \
        else rc.replace("</openbox_config>", rule + "</openbox_config>")
    open(p, "w").write(rc); return p

class Screen:
    def __init__(self, w, h, rgba="none"):
        self.d = ":%d" % random.randint(20, 90)
        self.x = subprocess.Popen(["Xvfb", self.d, "-screen", "0", f"{w}x{h}x24", "-nolisten", "tcp"],
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(1)
        self.env = dict(os.environ, DISPLAY=self.d, FONTCONFIG_FILE=fontconf(rgba), LANG="C.UTF-8")
        self.wm = subprocess.Popen(["openbox", "--config-file", rcxml()], env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(0.5)
    def run(self, cmd, wait):
        p = subprocess.Popen(cmd, env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                             start_new_session=True)
        time.sleep(wait)
        return p
    def grab(self, name):
        subprocess.run(["import", "-window", "root", "-depth", "8", os.path.join(OUT, name + ".png")], env=self.env)
        print("shot", name, flush=True)
    def close(self):
        for p in (self.wm, self.x): p.kill()

def kill(p):
    try: os.killpg(p.pid, 9)
    except Exception: pass

THEMES = {  # bg, fg, colour16 (vim/ls use these)
    "dark":  ("#1e1e1e", "#d4d4d4"), "light": ("#ffffff", "#1f2328"),
    "solar": ("#002b36", "#93a1a1"), "black": ("#000000", "#cccccc"),
}
FONTS = ["JetBrains Mono", "DejaVu Sans Mono", "FreeMono"]

def xterm(theme, font, fs, cmd):
    bg, fg = THEMES[theme]
    return ["xterm", "-maximized", "-fa", font, "-fs", str(fs), "-bg", bg, "-fg", fg, "-b", "4",
            "+sb", "-xrm", "XTerm*colorBDMode:false", "-e", "bash", "-c", cmd + "; sleep 60"]

# ---- terminal content ----
open(os.path.join(WORK, "vimrc"), "w").write("syntax on\nset number\nset cursorline\nset laststatus=2\n")
lib = os.path.join(SRC, "lib.rs")
TERM = [
    ("ls",      "ls -la --color=always /usr/lib /usr/bin | head -400"),
    ("git",     f"cd {WORK}/repo && git log --graph --decorate --color=always --stat | head -400"),
    ("vim",     f"vim -u {WORK}/vimrc +{{line}} {lib}"),
    ("vimsplit", f"vim -u {WORK}/vimrc -O +{{line}} {SRC}/photo.rs {SRC}/fastphoto.rs"),
    ("man",     "MANPAGER='less -R' man --nh --nj ls 2>/dev/null || man ls"),
    ("top",     "top -b -n1 -w 200 | head -100"),
    ("hexdump", "hexdump -C /usr/bin/ls | head -300"),
    ("json",    "python3 -m json.tool /home/user/codec-research/results.json | head -300"),
    ("diff",    f"diff -u --color=always {SRC}/photo.rs {SRC}/fastphoto.rs | head -300"),
    ("cargo",   "cd /home/user/codec-research/scx && cargo tree --color=always 2>/dev/null; cargo test --release --color=always 2>&1 | tail -80"),
    ("ps",      "ps auxf | head -200"),
    ("grep",    f"grep -rn --color=always 'fn \\|let ' {SRC} | head -300"),
]
SIZES = [(1920, 1080, 1), (2560, 1440, 1.3), (1366, 768, 0.9), (3840, 2160, 2)]

def main():
    if not os.path.exists(os.path.join(WORK, "repo")):
        subprocess.run(["git", "clone", "-q", "--depth", "300", "https://github.com/rust-lang/log", os.path.join(WORK, "repo")])
    n = 0
    for i, (tag, cmd) in enumerate(TERM):
        for j in range(2):  # two variants per program
            w, h, sc = SIZES[(i + j) % len(SIZES)]
            theme = list(THEMES)[(i + 2 * j) % 4]
            font = FONTS[(i + j) % 3]
            rgba = "rgb" if (i + j) % 3 == 0 else "none"
            fs = round(random.choice([10, 11, 12, 13]) * sc)
            s = Screen(w, h, rgba)
            c = cmd.replace("{line}", str(random.randint(100, 1500)))
            if tag.startswith("vim") and theme == "light":
                c = c.replace("vim -u", "vim -c 'set bg=light' -u")
            p = s.run(xterm(theme, font, fs, c), 4 if tag != "cargo" else 25)
            s.grab(f"xterm_{tag}_{j}"); kill(p); s.close(); n += 1
    office(n)

def office(n):
    import openpyxl
    from openpyxl.styles import Font, PatternFill
    from openpyxl.chart import BarChart, Reference
    words = "north south east west retail online wholesale partner direct export".split()
    for k in range(3):
        wb = openpyxl.Workbook(); ws = wb.active
        hdr = ["Region", "Channel"] + [f"Q{q} {2024 + y}" for y in range(2) for q in range(1, 5)] + ["Total", "Growth"]
        ws.append(hdr)
        for c in ws[1]: c.font = Font(bold=True, color="FFFFFF"); c.fill = PatternFill("solid", fgColor="305496")
        for r in range(2, 120):
            vals = [random.randint(1000, 99999) for _ in range(8)]
            ws.append([random.choice(words).title(), random.choice(words)] + vals +
                      [f"=SUM(C{r}:J{r})", f"=J{r}/C{r}-1"])
            ws[f"L{r}"].number_format = "0.0%"
            if r % 2: [setattr(c, "fill", PatternFill("solid", fgColor="DDEBF7")) for c in ws[r]]
        if k == 1:
            ch = BarChart(); ch.add_data(Reference(ws, min_col=3, max_col=6, min_row=1, max_row=12), titles_from_data=True)
            ws.add_chart(ch, "N3")
        p = os.path.join(WORK, f"sheet{k}.xlsx"); wb.save(p)
        w, h, _ = SIZES[k]
        s = Screen(w, h, "rgb" if k == 0 else "none")
        q = s.run(["soffice", "--norestore", "--nologo", "--calc", p], 14)
        s.grab(f"office_calc_{k}"); kill(q); s.close()
    # Writer: a docs-like HTML converted to odt
    html = os.path.join(WORK, "doc.html")
    import pydoc, importlib
    open(html, "w").write(pydoc.HTMLDoc().page("x", pydoc.HTMLDoc().document(importlib.import_module("textwrap"))))
    subprocess.run(["soffice", "--headless", "--convert-to", "odt", "--outdir", WORK, html],
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for k in range(2):
        w, h, _ = SIZES[k]
        s = Screen(w, h)
        q = s.run(["soffice", "--norestore", "--nologo", "--writer", os.path.join(WORK, "doc.odt")], 14)
        s.grab(f"office_writer_{k}"); kill(q); s.close()

main()
