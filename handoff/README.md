# Reproducing the handoff

Start with the [project status and proposed first task](../docs/HANDOFF.md). The maintainable stable build remains [stable/control](https://github.com/akimfomin/VIctory-NVIDIA-Lab/tree/stable/control). The files here preserve the experimental work for review and replay.

## Source series

1. Follow [the pinned-source instructions](../docs/SOURCE.md) in a separate, authorized Windows checkout. The existing `patches/control` series restores №35. The existing `patches/hardware-rt` series takes it to `98b744ef`.
2. [The manifest](source-manifest.json) gives base commit, original target, expected tree ID and ordered mailbox files. Apply the new [hardware RT mailbox series](patches/hardware-rt) after `98b744ef` to reconstruct №126. If the original commit ID differs after replay, compare the tree ID.
3. Some mailboxes are kept as multiple `.partNN` files. Use the manifest's `joined_files` entry to concatenate their bytes in the listed order before running `git am`. For example, in the handoff checkout:

```python
from pathlib import Path
import json

root = Path.cwd()
manifest = json.loads((root / "handoff/source-manifest.json").read_text(encoding="utf-8"))
for path, parts in manifest["joined_files"].items():
    (root / path).write_bytes(b"".join((root / part).read_bytes() for part in parts))
```

4. Apply the [moving-performance mailbox](patches/moving-performance) to the №35 source. It contains the source change used in the best recorded moving result, №108. The run also used submission tuning. See [submission-tuning PRs](https://github.com/akimfomin/VIctory-NVIDIA-Lab/pulls?q=is%3Apr+submit+tuning) for the independent tuning work.
5. The [rejected combined branch](patches/combined-rejected) has a different base, `bff0efd2`. Start from its parent chain in the archived patches. Side experiments are individual commits with different parents. Use the manifest to select a commit and its ancestors. Split a mailbox with `git mailsplit` to select individual commits. Two source-only merge deltas are in [merge-deltas](merge-deltas). They start at each merge's first parent. The remaining manifest entry is the already-published stable source import.
6. The first three stacks were applied to temporary Git indexes and compared against their original tree IDs. The standalone RT test remains in [Lab PR #15](https://github.com/akimfomin/VIctory-NVIDIA-Lab/pull/15). The latest RTX build was compiled and unit-tested locally. The full game RT path still needs same-frame parity verification.

## Benchmark tools and public leads

- [Benchmark sources](benchmark). Run `python -m unittest test_measure` from that directory. `compare.py` accepts completed result directories, including a `--scene-load` comparison based on draw counts. The tracked launch script expects a local rig manifest and locally obtained, authorized runtime inputs.
- [Candidate register](candidates) with local observations and publicly linked reviews. Check whether resolution, quality profile, RT, upscaling and frame generation match before comparing an external result.
- [Known benchmark protocol](../docs/BENCHMARKS.md) and [issue queue](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues). The timed static window and the moving route remain separate.
