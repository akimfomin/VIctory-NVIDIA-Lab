# Roadmap

## Main effort

1. Determine the provenance of missing scene references, including distinct build, rehydration and compaction paths.
2. Confirm exact instance and material behavior on deterministic tests, then require full scene coverage and current generations for each migrated pass.
3. Measure timings per program and for the complete frame. Compare the whole frame against the native 1440p control.
4. Confirm visual and performance behavior in a static scene and while moving. The target is stable 30 rendered FPS with original workload.

## Parallel tasks

- P0 [Independent NVIDIA baseline](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues/1)
- P1 [Ordered copy and generation tests](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues/2)
- P1 [Pipeline-cache stalls](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues/3)
- P1 [Comparable frame-time tests](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues/4)
- P1 [Synthetic material and hit parity](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues/5)

PortBridge provides [source discovery](https://akimfomin.github.io/PortBridge/#/sources), [Research Radar](https://akimfomin.github.io/PortBridge/#/partial), [Test Lab](https://akimfomin.github.io/PortBridge/#/lab) and provenance for cross-team reviews. [Follow the Skunk technical exchange](https://github.com/Pokeralho/Skunk/issues/1).
