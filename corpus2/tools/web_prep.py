"""Build HTML pages + pages.json for web.js.

usage: python3 web_prep.py WORKDIR OLDHTML   (OLDHTML = output dir of ../gen_pages.py)
Sources: GitHub READMEs (github-markdown-css, light/dark), rustdoc (3 themes, source view),
synthetic app UIs (chat, mail, kanban, settings), and the old pages re-shot at
fractional DPR, phone size and full-page height.
"""
import os, sys, json, random, subprocess, urllib.request, io, base64, html, glob
import markdown
import numpy as np
from PIL import Image
from skimage import data as skdata

WORK, OLD = sys.argv[1], sys.argv[2]
H = os.path.join(WORK, "html"); os.makedirs(H, exist_ok=True)
random.seed(3)
shots = []  # dicts: name, url, w, h, dpr, dark, full, theme

def add(name, path, w=1920, h=1080, dpr=1, dark=False, full=False, theme=None, maxh=None):
    shots.append(dict(name=name, url="file://" + os.path.abspath(path), w=w, h=h, dpr=dpr,
                      dark=dark, full=full, theme=theme, maxh=maxh))

# 1. GitHub READMEs
css_dir = os.path.join(WORK, "gmc")
if not os.path.exists(css_dir):
    os.makedirs(css_dir); subprocess.run(["tar", "xzf", os.path.join(WORK, "github-markdown-css-5.9.0.tgz"), "-C", css_dir])
css = os.path.abspath(os.path.join(css_dir, "package", "github-markdown.css"))
REPOS = ["BurntSushi/ripgrep", "tokio-rs/tokio", "serde-rs/serde", "sharkdp/bat", "astral-sh/ruff",
         "pallets/flask", "psf/requests", "expressjs/express", "denoland/deno", "facebook/zstd"]
for i, repo in enumerate(REPOS):
    try:
        md = urllib.request.urlopen(f"https://raw.githubusercontent.com/{repo}/HEAD/README.md", timeout=30).read().decode()
    except Exception as e:
        print("skip", repo, e); continue
    body = markdown.markdown(md, extensions=["fenced_code", "tables"])
    dark = i % 3 == 1
    page = f"""<!doctype html><html><head><meta charset=utf-8><link rel=stylesheet href="file://{css}">
<style>body{{margin:0;background:{'#0d1117' if dark else '#fff'}}}.markdown-body{{box-sizing:border-box;max-width:980px;margin:0 auto;padding:45px}}
img{{display:none}}</style></head><body><article class="markdown-body">{body}</article></body></html>"""
    p = os.path.join(H, f"readme_{i}.html"); open(p, "w").write(page)
    w, h, dpr = [(1920, 1080, 1), (1440, 900, 2), (1536, 864, 1.25), (2560, 1440, 1)][i % 4]
    add(f"web_readme_{i}", p, w, h, dpr, dark=dark, full=(i % 5 == 4), maxh=6000)

# 2. rustdoc of the `log` crate (cloned by x11.py)
repo = os.path.join(WORK, "repo")
subprocess.run(["cargo", "doc", "--no-deps", "-q"], cwd=repo, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
doc = os.path.join(repo, "target", "doc", "log")
pages = ["index.html", "macro.info.html", "trait.Log.html", "struct.Record.html", "enum.Level.html"]
srcs = sorted(glob.glob(os.path.join(repo, "target", "doc", "src", "log", "*.rs.html")))
for i, pg in enumerate(pages + srcs[:3]):
    p = pg if os.path.isabs(pg) else os.path.join(doc, pg)
    if not os.path.exists(p): print("missing", p); continue
    theme = ["light", "dark", "ayu"][i % 3]
    w, h, dpr = [(1920, 1080, 1), (2560, 1440, 1), (1440, 900, 2), (1680, 1050, 1.5)][i % 4]
    add(f"web_rustdoc_{i}", p, w, h, dpr, theme=theme)

# 3. synthetic app UIs
def b64(arr, size):
    im = Image.fromarray(arr).convert("RGB").resize(size)
    b = io.BytesIO(); im.save(b, "PNG"); return "data:image/png;base64," + base64.b64encode(b.getvalue()).decode()
faces = [skdata.astronaut(), skdata.chelsea(), skdata.coffee(), skdata.rocket(), skdata.cat()]
avat = [b64(f[:min(f.shape[:2]), :min(f.shape[:2])], (72, 72)) for f in faces]
names = ["Ada", "Linus", "Grace", "Ken", "Barbara", "Dennis", "Margaret", "Guido"]
lorem = ("the build is green again after the cache fix, can you review the migration before we cut the "
         "release tomorrow morning? latency dropped from 240ms to 90ms on p99 and the error budget looks "
         "fine. I'll update the dashboard and ping the on-call channel").split()
def sent(n): return " ".join(random.choice(lorem) for _ in range(n)).capitalize() + "."
BASE = "<!doctype html><html><head><meta charset=utf-8><style>body{margin:0;font:14px Inter,system-ui;color:%s;background:%s}%s</style></head><body>%s</body></html>"

for k, dark in enumerate([False, True]):
    fg, bg, side = ("#1d1c1d", "#fff", "#3f0e40") if not dark else ("#d1d2d3", "#1a1d21", "#19171d")
    msgs = "".join(f"""<div class=m><img src="{random.choice(avat)}"><div><b>{random.choice(names)}</b>
<span class=t>{random.randint(9,17)}:{random.randint(10,59)}</span><p>{sent(random.randint(6,40))}</p>
{'<pre>cargo test --release\\nok. 8 passed</pre>' if random.random()<.15 else ''}</div></div>""" for _ in range(30))
    chans = "".join(f"<li># {w}</li>" for w in "general random deploys incidents design backend frontend ml-infra".split())
    st = f""".s{{position:fixed;left:0;top:0;bottom:0;width:260px;background:{side};color:#ccc;padding:16px;box-sizing:border-box}}
.s li{{list-style:none;padding:5px 0}}.c{{margin-left:260px;padding:16px}}.m{{display:flex;gap:10px;margin:10px 0}}
.m img{{width:36px;height:36px;border-radius:6px}}.m p{{margin:2px 0}}.t{{color:#888;font-size:12px;margin-left:6px}}
pre{{background:{'#222529' if dark else '#f8f8f8'};border:1px solid #8884;padding:8px;border-radius:4px}}"""
    p = os.path.join(H, f"chat_{k}.html")
    open(p, "w").write(BASE % (fg, bg, st, f"<div class=s><h3>acme-eng</h3><ul>{chans}</ul></div><div class=c>{msgs}</div>"))
    add(f"web_chat_{k}", p, [1920, 2560][k], [1080, 1440][k], [1, 1][k])

rows = "".join(f"""<tr class='{'u' if random.random()<.3 else ''}'><td><input type=checkbox></td><td>{random.choice(names)}</td>
<td>{sent(5)[:60]} <span class=g>— {sent(10)[:70]}</span></td><td>Dec {random.randint(1,20)}</td></tr>""" for _ in range(45))
st = ".u{font-weight:600}td{padding:7px 10px;border-bottom:1px solid #eee;white-space:nowrap;overflow:hidden}.g{color:#666}table{border-collapse:collapse;width:100%}"
p = os.path.join(H, "mail.html"); open(p, "w").write(BASE % ("#202124", "#fff", st, f"<table>{rows}</table>"))
add("web_mail_0", p, 1920, 1080, 1); add("web_mail_1", p, 1440, 900, 2)

cols = "".join(f"""<div class=col><h4>{t}</h4>{''.join(f'<div class=card><span class=tag style="background:hsl({random.randint(0,360)},70%,85%)">{random.choice(["bug","feature","infra","docs"])}</span><p>{sent(random.randint(4,12))}</p><img src="{random.choice(avat)}"></div>' for _ in range(random.randint(4,8)))}</div>"""
               for t in ["Backlog", "To do", "In progress", "Review", "Done"])
st = ".b{display:flex;gap:14px;padding:16px;background:#f4f5f7}.col{flex:1;background:#ebecf0;border-radius:8px;padding:8px}.card{background:#fff;border-radius:6px;padding:8px;margin:8px 0;box-shadow:0 1px 2px #0003}.card img{width:24px;border-radius:50%}.tag{font-size:11px;padding:2px 6px;border-radius:4px}"
p = os.path.join(H, "kanban.html"); open(p, "w").write(BASE % ("#172b4d", "#f4f5f7", st, f"<div class=b>{cols}</div>"))
add("web_kanban_0", p, 1920, 1080, 1); add("web_kanban_1", p, 2560, 1440, 1.5)

form = "".join(f"""<div class=r><div><b>{sent(3)[:-1]}</b><div class=g>{sent(12)}</div></div>
{random.choice(['<input type=checkbox checked>', '<select><option>Automatic</select>', '<input value="'+random.choice(lorem)+'">', '<button>Change</button>'])}</div>""" for _ in range(22))
st = ".w{max-width:760px;margin:30px auto}.r{display:flex;justify-content:space-between;align-items:center;padding:14px 0;border-bottom:1px solid #8883}.g{color:#888;font-size:13px}input,select,button{font:inherit}"
for k, dark in enumerate([False, True]):
    p = os.path.join(H, f"settings_{k}.html")
    open(p, "w").write(BASE % ((("#222", "#fafafa") if not dark else ("#e8eaed", "#202124")) + (st, f"<div class=w><h2>Settings</h2>{form}</div>")))
    add(f"web_settings_{k}", p, 1920, 1080, [1.25, 1][k], dark=dark)

# 4. old pages at new geometries
old = sorted(glob.glob(os.path.join(OLD, "*.html")))
for i, p in enumerate(old):
    v = i % 4
    if v == 0: add(f"web_old_{os.path.basename(p)[:-5]}_dpr125", p, 1536, 864, 1.25)
    if v == 1: add(f"web_old_{os.path.basename(p)[:-5]}_phone", p, 390, 844, 3)
    if v == 2: add(f"web_old_{os.path.basename(p)[:-5]}_full", p, 1440, 900, 1, full=True, maxh=8000)
    if v == 3: add(f"web_old_{os.path.basename(p)[:-5]}_dpr15", p, 1280, 720, 1.5)

json.dump(shots, open(os.path.join(WORK, "web.json"), "w"), indent=1)
print(len(shots), "pages")
