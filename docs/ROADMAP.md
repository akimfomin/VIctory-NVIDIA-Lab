# Roadmap

## Main effort

1. Determine the provenance of missing scene references, including distinct build, rehydration and compaction paths.
2. Confirm exact instance and material behavior on deterministic tests, then require full scene coverage and current generations for each migrated pass.
3. Measure timings per program and for the complete frame. Compare the whole frame against the native 1440p control.
4. Confirm visual and performance behavior in a static scene and while moving. The target is stable 30 rendered FPS with original workload.

The first scripted-walk control run is recorded in [the benchmark protocol](BENCHMARKS.md). The immediate RT work is compacted-copy generation and extent verification, plus matching geometry and material results on full passes.

## Parallel tasks

- P0 [Independent NVIDIA baseline](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues/1)
- P1 [Ordered copy and generation tests](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues/2)
- P1 [Pipeline-cache stalls](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues/3)
- P1 [Comparable frame-time tests](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues/4)
- P1 [Synthetic material and hit parity](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues/5)

- P1 [Multi-queue RT lifetime](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues/8)
- P1 [Native RT timing](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues/9)
- P1 [Discrete GPU copy bridges](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues/16)

PortBridge provides [source discovery](https://akimfomin.github.io/PortBridge/#/sources), [Research Radar](https://akimfomin.github.io/PortBridge/#/partial), [Test Lab](https://akimfomin.github.io/PortBridge/#/lab) and provenance for cross-team reviews. [Follow the Skunk technical exchange](https://github.com/Pokeralho/Skunk/issues/1).
