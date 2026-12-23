# Corpus v2: 90 screenshots, 319 Mpx

More varied than the first set (28 Chromium pages). Built in this container; no real user screenshots.

| Category | Files | Source |
|---|---|---|
| term2 | 24 | Real xterm under Xvfb + openbox: ls, git log, vim (+split), man, top, ps, hexdump, json, diff, cargo, grep. Themes dark, light, solarized, black. Fonts JetBrains Mono, DejaVu Sans Mono, FreeMono. 1 in 3 with subpixel (RGB) antialiasing. Screens 1366×768 to 3840×2160. Window title bar included. |
| office | 5 | LibreOffice Calc (3 sheets, one with a chart) and Writer, real toolbars. |
| readme | 9 | GitHub READMEs (ripgrep, tokio, serde, bat, ruff, flask, requests, deno, zstd) with github-markdown-css, light and dark, DPR 1, 1.25, 2; two full-page captures. External images hidden. |
| rustdoc | 8 | `cargo doc` of the `log` crate: item pages and source view, themes light, dark, ayu, DPR 1, 1.5, 2. |
| app | 8 | Synthetic app UIs: chat (light/dark, avatars), mail list, kanban board, settings form. |
| webold | 28 | The first set's pages re-shot at DPR 1.25 / 1.5, phone size (390×844 at DPR 3) and full-page height. |
| desk | 8 | Full desktops: 2–4 windows cropped (not rescaled) from the other shots, drop shadows, menu bar, dock, over a gradient or a photo wallpaper with added grain. |

## Rebuild
```
W=<workdir>
python3 tools/x11.py shots $W              # term2, office (needs Xvfb, openbox, xdotool, LibreOffice)
python3 ../gen_pages.py $W/oldhtml
(cd $W && npm pack github-markdown-css)
python3 tools/web_prep.py $W $W/oldhtml    # needs `pip install markdown`, cargo
node tools/web.js $W/web.json shots
bash tools/rename.sh shots
python3 tools/desktop.py shots 8
```


## Caveats
- The desktop wallpapers use synthetic Gaussian grain (σ = 3). Real wallpapers are decoded JPEGs; this may be harsher than reality and it dominates the `desk` size.
- Full-page captures give a few very large images (readme_9 is 28 Mpx), which weigh heavily in "ALL".
- Still not real user screenshots: no real apps such as browsers with real sites, IDEs, games or video.
