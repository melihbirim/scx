"""Generate varied screenshot-like HTML pages (code, docs, dashboards, terminal, grids, mixed-photo)."""
import os, sys, inspect, pydoc, random, base64, io, importlib
import numpy as np
from pygments import highlight
from pygments.lexers import PythonLexer
from pygments.formatters import HtmlFormatter
import matplotlib; matplotlib.use("Agg")
import matplotlib.pyplot as plt
from skimage import data as skdata
from PIL import Image

out = sys.argv[1]; os.makedirs(out, exist_ok=True)
random.seed(1); np.random.seed(1)
pages = []

def save(name, html, w=1920, h=1080, dpr=1):
    p = os.path.join(out, name + ".html")
    open(p, "w").write(html)
    pages.append((name, p, w, h, dpr))

# 1. code editors
mods = ["json.decoder", "argparse", "asyncio.tasks", "http.client", "email.message", "dataclasses", "pathlib", "logging"]
styles = ["monokai", "default", "github-dark", "friendly", "dracula", "solarized-light", "nord", "vs"]
for i, (m, st) in enumerate(zip(mods, styles)):
    src = inspect.getsource(importlib.import_module(m))
    src = "\n".join(src.splitlines()[200:320])
    fmt = HtmlFormatter(style=st, linenos="table", full=True, noclasses=True)
    html = highlight(src, PythonLexer(), fmt)
    html = html.replace("<body>", "<body style='margin:0;font-size:%dpx'>" % (13 + i % 3))
    save(f"code_{i}", html, dpr=2 if i % 4 == 0 else 1)

# 2. docs (pydoc)
for i, m in enumerate(["collections", "itertools", "functools", "re", "string", "textwrap"]):
    html = pydoc.HTMLDoc().page(m, pydoc.HTMLDoc().document(importlib.import_module(m)))
    save(f"docs_{i}", html, dpr=2 if i % 3 == 0 else 1)

def fig_b64(seed, kind):
    rng = np.random.default_rng(seed)
    f, ax = plt.subplots(figsize=(5, 3), dpi=100)
    x = np.arange(60)
    if kind == 0: ax.plot(x, rng.standard_normal((60, 3)).cumsum(0))
    elif kind == 1: ax.bar(range(12), rng.integers(5, 50, 12), color="#4c78a8")
    else: ax.scatter(rng.standard_normal(300), rng.standard_normal(300), s=6, alpha=.6)
    ax.grid(alpha=.3); f.tight_layout()
    b = io.BytesIO(); f.savefig(b, format="png"); plt.close(f)
    return base64.b64encode(b.getvalue()).decode()

def photo_b64(arr, w):
    im = Image.fromarray(arr).convert("RGB"); im = im.resize((w, int(im.height * w / im.width)))
    b = io.BytesIO(); im.save(b, format="PNG"); return base64.b64encode(b.getvalue()).decode()

words = "alpha beta gamma delta revenue users latency error region deploy build cache queue order invoice".split()
def table(rows, cols):
    h = "<table style='border-collapse:collapse;font:13px system-ui'>"
    h += "<tr>" + "".join(f"<th style='border:1px solid #ccc;padding:4px 8px;background:#f3f4f6'>{random.choice(words).title()}</th>" for _ in range(cols)) + "</tr>"
    for r in range(rows):
        bg = "#fff" if r % 2 else "#fafafa"
        h += f"<tr style='background:{bg}'>" + "".join(
            f"<td style='border:1px solid #e5e7eb;padding:4px 8px'>{random.choice([random.choice(words), str(random.randint(0, 99999)), f'{random.random()*100:.2f}%'])}</td>"
            for _ in range(cols)) + "</tr>"
    return h + "</table>"

# 3. dashboards
for i in range(4):
    dark = i % 2
    bg, fg, card = ("#0f172a", "#e2e8f0", "#1e293b") if dark else ("#f8fafc", "#0f172a", "#ffffff")
    cards = "".join(f"<div style='background:{card};border-radius:8px;padding:16px;margin:8px;width:200px;display:inline-block'><div style='opacity:.6'>{random.choice(words).title()}</div><div style='font-size:28px;font-weight:600'>{random.randint(1000,99999):,}</div></div>" for _ in range(6))
    charts = "".join(f"<img src='data:image/png;base64,{fig_b64(i*10+k, k%3)}' style='margin:8px;border-radius:8px'>" for k in range(3))
    html = f"<html><body style='margin:0;background:{bg};color:{fg};font-family:system-ui'><div style='display:flex'><div style='width:220px;height:1400px;background:{card};padding:16px'>" + "".join(f"<div style='padding:8px'>{w.title()}</div>" for w in words[:12]) + f"</div><div style='padding:16px'><h2>Dashboard {i}</h2>{cards}<div>{charts}</div>{table(12, 7)}</div></div></body></html>"
    save(f"dash_{i}", html, dpr=2 if i == 0 else 1)

# 4. terminal
for i in range(3):
    lines = []
    for n in range(90):
        lvl = random.choice(["INFO", "INFO", "INFO", "WARN", "ERROR", "DEBUG"])
        col = {"INFO": "#8be9fd", "WARN": "#f1fa8c", "ERROR": "#ff5555", "DEBUG": "#6272a4"}[lvl]
        lines.append(f"<span style='color:#6272a4'>2026-12-19T00:{n//60:02d}:{n%60:02d}.{random.randint(0,999):03d}Z</span> <span style='color:{col}'>{lvl:5}</span> {random.choice(words)}.{random.choice(words)} id={random.randint(100000,999999)} took={random.randint(1,900)}ms {' '.join(random.choices(words, k=random.randint(2,8)))}")
    html = "<html><body style='margin:0;background:#282a36;color:#f8f8f2'><pre style='font:14px DejaVu Sans Mono,monospace;padding:12px;margin:0'>" + "\n".join(lines) + "</pre></body></html>"
    save(f"term_{i}", html)

# 5. spreadsheet grids
for i in range(3):
    save(f"grid_{i}", f"<html><body style='margin:0'>{table(45, 14)}</body></html>", dpr=2 if i == 0 else 1)

# 6. mixed: article / shop page with photos
photos = [skdata.astronaut(), skdata.coffee(), skdata.chelsea(), skdata.rocket(), skdata.hubble_deep_field()]
lorem = ("Lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore et dolore magna aliqua " * 6)
for i in range(4):
    imgs = "".join(f"<div style='display:inline-block;width:280px;margin:10px;vertical-align:top;font:14px system-ui'><img src='data:image/png;base64,{photo_b64(photos[(i+k)%5], 280)}'><b>{random.choice(words).title()} item</b><br>${random.randint(5,500)}.99<br><button style='padding:6px 14px;margin-top:6px'>Add to cart</button></div>" for k in range(5))
    html = f"<html><body style='margin:0;font-family:Georgia,serif'><div style='background:#1d4ed8;color:white;padding:14px 24px;font:20px system-ui'>Shop {i}</div><div style='padding:24px'><h1>Featured</h1><img src='data:image/png;base64,{photo_b64(photos[i], 900)}' style='float:right;margin:0 0 10px 20px;width:700px'><p>{lorem}</p><p>{lorem}</p>{imgs}</div></body></html>"
    save(f"mixed_{i}", html, dpr=2 if i == 0 else 1)

import json
json.dump(pages, open(os.path.join(out, "pages.json"), "w"))
print(len(pages), "pages")
