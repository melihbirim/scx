# OSWorld runs, packed

Builds the dataset [m1im/osworld-verified-scx](https://huggingface.co/datasets/m1im/osworld-verified-scx)
and its viewer, [m1im/osworld-agent-runs](https://huggingface.co/spaces/m1im/osworld-agent-runs).

## Dataset

Source: all of `claude-4-sonnet-20250514-50steps.zip` and the runs with 60 or more screenshots of `claude-4-sonnet-20250514-100steps.zip`, from
[xlangai/ubuntu_osworld_verified_trajs](https://huggingface.co/datasets/xlangai/ubuntu_osworld_verified_trajs).
For each archive, unpack it so that `SRC` holds `<domain>/<task id>/step_*.png`, `traj.jsonl` and `result.txt`.

```sh
pip install "scx-codec==0.5.1" pillow numpy
scx pack SRC -o osworld-scx/ARCHIVE                # ARCHIVE: the zip's name without .zip
python build_osworld.py SRC osworld-scx/ARCHIVE    # keeps the runs of other archives
hf upload m1im/osworld-verified-scx osworld-scx . --repo-type dataset
```

`build_osworld.py` compares every frame with its PNG, then writes `runs.jsonl` and the dataset card.

For another zip, check `osworld_tasks.json` first. It has the task texts of July 2025 (OSWorld commit
`d6f2190`), and OSWorld rewords tasks. The card also names the runs' dates and the revision.

## Viewer

`viewer/` is the page and its Space card. The decoder comes from npm:

```sh
npm pack scx-codec@0.5.1 && tar xzf scx-codec-0.5.1.tgz
mkdir site && cp viewer/* package/scx.js package/scx_wasm.wasm package/LICENSE site/
python -m http.server 8000 --bind 127.0.0.1 -d site      # try it: http://127.0.0.1:8000
hf upload m1im/osworld-agent-runs site . --repo-type space
```

The page reads the dataset live. If the file format changes, upload the viewer first.

Task texts are Apache-2.0, see `LICENSE-OSWorld`.
