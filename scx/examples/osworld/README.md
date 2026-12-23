# OSWorld runs, packed

Builds the dataset [m1im/osworld-verified-scx](https://huggingface.co/datasets/m1im/osworld-verified-scx)
and its viewer, [m1im/osworld-agent-runs](https://huggingface.co/spaces/m1im/osworld-agent-runs).

## Dataset

Source: `claude-4-sonnet-20250514-50steps.zip` from
[xlangai/ubuntu_osworld_verified_trajs](https://huggingface.co/datasets/xlangai/ubuntu_osworld_verified_trajs).
Unpack it so that `SRC` holds `<domain>/<task id>/step_*.png`, `traj.jsonl` and `result.txt`.

```sh
pip install "scx-codec==0.3.2" pillow numpy
scx pack SRC -o osworld-scx/claude-4-sonnet-20250514-50steps
python build_osworld.py SRC osworld-scx/claude-4-sonnet-20250514-50steps
hf upload m1im/osworld-verified-scx osworld-scx . --repo-type dataset
```

`build_osworld.py` compares every frame with its PNG, then writes `runs.jsonl` and the dataset card.

For another zip, check `osworld_tasks.json` first. It has the task texts of July 2025 (OSWorld commit
`d6f2190`), and OSWorld rewords tasks. The card also names this zip's dates and revision.

## Viewer

`viewer/` is the page and its Space card. The decoder comes from npm:

```sh
npm pack scx-codec@0.3.2 && tar xzf scx-codec-0.3.2.tgz
mkdir site && cp viewer/* package/scx.js package/scx_wasm.wasm package/LICENSE site/
python -m http.server 8000 --bind 127.0.0.1 -d site      # try it: http://127.0.0.1:8000
hf upload m1im/osworld-agent-runs site . --repo-type space
```

The page reads the dataset live. Change the dataset first, then the viewer.

Task texts are Apache-2.0, see `LICENSE-OSWorld`.
