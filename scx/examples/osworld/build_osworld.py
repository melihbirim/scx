"""Finish the packed OSWorld dataset: check every frame, write runs.jsonl and the card.

    scx pack SRC -o OUT/NAME        # first
    python build_osworld.py SRC OUT/NAME

SRC is the source tree with the original names: SRC/<domain>/<task id>/step_*.png, and per run
traj.jsonl and result.txt when they were fetched. osworld_tasks.json holds the task texts (task id
-> text), from the OSWorld repository at the commit named in the card. Nothing is uploaded.
"""
import json
import shutil
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import numpy as np
import scx
from PIL import Image

CARD = """---
license:
- mit
- apache-2.0
pretty_name: OSWorld-Verified trajectories, packed with SCX
source_datasets:
- xlangai/ubuntu_osworld_verified_trajs
tags:
- computer-use
- gui-agent
- screenshots
configs:
- config_name: runs
  data_files: runs.jsonl
---

# OSWorld-Verified trajectories, packed

Screenshots of {runs} computer-use agent runs, one file per run. Lossless.

| | |
|---|---|
| Runs | {runs} |
| Screenshots | {frames:,} |
| Original PNGs | {png:,.1f} MB |
| This dataset | {packed:,.1f} MB, {ratio:.1f}x smaller |

Every screenshot was decoded and compared with its PNG: same pixels. PNG metadata is not kept.

## Source

[xlangai/ubuntu_osworld_verified_trajs](https://huggingface.co/datasets/xlangai/ubuntu_osworld_verified_trajs),
`{name}.zip`, revision `{rev}`. MIT, as stated on its card.{subset}
Not made or endorsed by the OSWorld authors. They do not recommend these runs as training data.

Task texts: [OSWorld](https://github.com/xlang-ai/OSWorld), commit `d6f2190`, the published version when
these runs were made (22 and 23 July 2025). Apache-2.0, copy in `LICENSE-OSWorld`. Some tasks were reworded later.

Screens and logs show public web pages, test accounts and names from the tasks, as in the source.

## Files

- `runs.jsonl`: one line per run, with its domain, task id, task text, number of screenshots, sizes{score}.
- `{name}/<domain>/<task id>.scxq`: the screenshots.
- `{name}/<domain>/<task id>.scxq.json`: which frame is which original PNG.
{files}
## Load

```sh
pip install "scx-codec==0.3.2" huggingface_hub
```

```python
{example}```

Any frame, in any order. The first one decodes its group of up to 60 frames and keeps it in memory
(about 370 MB at 1080p), the rest come from there.

SCX is at 0.x. A later version may not read these files, so keep the version pinned. The original
PNGs stay available at the source.

## Citation

Please cite the original dataset:

```bibtex
@article{{osworld_verified,
  title = {{Introducing OSWorld-Verified}},
  author = {{Tianbao Xie and Mengqi Yuan and Danyang Zhang and Xinzhuang Xiong and Zhennan Shen and Zilong Zhou and Xinyuan Wang and Yanxu Chen and Jiaqi Deng and Junda Chen and Bowen Wang and Haoyuan Wu and Jixuan Chen and Junli Wang and Dunjie Lu and Hao Hu and Tao Yu}},
  journal = {{xlang.ai}},
  year = {{2025}},
  month = {{July}},
  url = "https://xlang.ai/blog/osworld-verified"
}}
```
"""

HEAD = """import json
from pathlib import Path

import scx
from huggingface_hub import snapshot_download

root = Path(snapshot_download("m1im/osworld-verified-scx", repo_type="dataset"))
row = json.loads((root / "runs.jsonl").read_text().splitlines()[0])
run = root / row["run"]                                   # <name>/<domain>/<task id>
print(row["task"])

images = json.loads(Path(f"{run}.scxq.json").read_text())["images"]
files = {i["file"]: scx.SequenceReader(run.parent / i["file"]) for i in images}
where = {i["name"]: (files[i["file"]], i["frame"]) for i in images}

"""
SHOTS = """for name, (reader, frame) in where.items():               # in step order
    pixels = reader[frame]                                # numpy array: height, width, channels
    print(name, pixels.shape)
"""
STEPS = """for line in (run / "traj.jsonl").read_text().splitlines():
    step = json.loads(line)
    reader, frame = where[step["screenshot_file"]]
    pixels = reader[frame]                                # numpy array: height, width, channels
    print(step["step_num"], pixels.shape, str(step["action"])[:80])
"""
LOGS = """- `{name}/<domain>/<task id>/traj.jsonl` and `result.txt`: the agent's actions and the score, unchanged.

The screen recordings and `runtime.log` files of the source are not included.
"""
NO_LOGS = "\nThe actions, scores and screen recordings of the source are not included.\n"


TASKS = json.loads(Path(__file__).with_name("osworld_tasks.json").read_text())


def check(src, out, index):
    """Compare one run with its PNGs; return its row for runs.jsonl."""
    run = index.relative_to(out).as_posix().removesuffix(".scxq.json")
    images = json.loads(index.read_text())["images"]
    pngs = {p.name for p in (src / run).glob("*.png")}
    assert pngs == {i["name"] for i in images} and len(pngs) == len(images), f"{run}: names differ"
    files = {f: scx.SequenceReader(index.parent / f) for f in {i["file"] for i in images}}
    for i in images:
        want = np.asarray(Image.open(src / run / i["name"]))
        assert np.array_equal(files[i["file"]][i["frame"]], want), f"{run}/{i['name']}: pixels differ"
    domain, task = run.split("/")
    row = {"run": f"{out.name}/{run}", "domain": domain, "task_id": task, "task": TASKS[task],
           "screenshots": len(images),
           "height": want.shape[0], "width": want.shape[1],
           "png_bytes": sum((src / run / n).stat().st_size for n in pngs),
           "scxq_bytes": sum((index.parent / f).stat().st_size for f in files)}
    if (src / run / "traj.jsonl").exists():
        log = [json.loads(x) for x in (src / run / "traj.jsonl").read_text().splitlines()]
        lost = {s["screenshot_file"] for s in log} - pngs
        assert not lost, f"{run}: the log names missing screenshots {sorted(lost)[:3]}"
        (out / run).mkdir(exist_ok=True)
        for n in ("traj.jsonl", "result.txt"):
            shutil.copyfile(src / run / n, out / run / n)
        row["score"] = float((out / run / "result.txt").read_text())
    return row


def main(src, out, rev="5473c39e42a538a187a9b2c2b499db59d560fd8c", total=361):
    src, out = Path(src), Path(out)
    runs = {p.parent.relative_to(src).as_posix() for p in src.rglob("*.png")}
    index = sorted(out.rglob("*.scxq.json"))
    packed = {p.relative_to(out).as_posix().removesuffix(".scxq.json") for p in index}
    assert runs == packed, f"runs differ: {sorted(runs ^ packed)[:3]}"
    with ThreadPoolExecutor(4) as ex:                     # each run holds up to 60 frames twice
        rows = list(ex.map(lambda p: check(src, out, p), index))
    logs = ["score" in r for r in rows]
    assert all(logs) or not any(logs), "some runs have no log"
    (out.parent / "runs.jsonl").write_text("".join(json.dumps(r, ensure_ascii=False) + "\n" for r in rows))
    shutil.copyfile(Path(__file__).with_name("LICENSE-OSWorld"), out.parent / "LICENSE-OSWorld")
    size = sum(p.stat().st_size for p in out.rglob("*") if p.is_file())
    png, name = sum(r["png_bytes"] for r in rows), out.name
    (out.parent / "README.md").write_text(CARD.format(
        runs=len(rows), frames=sum(r["screenshots"] for r in rows), png=png / 1e6, packed=size / 1e6,
        ratio=png / size, name=name, rev=rev, files=LOGS.format(name=name) if all(logs) else NO_LOGS,
        example=HEAD + (STEPS if all(logs) else SHOTS),
        score=" and score" if all(logs) else "", subset="" if len(rows) == total else
        f"\n{len(rows)} of its {total} runs: 3 random ones with 10 or more steps from each of 10 domains."))
    print(f"{len(rows)} runs, {sum(r['screenshots'] for r in rows)} screenshots equal their PNGs, "
          f"{png / 1e6:.1f} MB -> {size / 1e6:.1f} MB, action logs: {all(logs)}")


if __name__ == "__main__":
    main(*sys.argv[1:])
