# VIctory-NVIDIA Lab

An independent source fork of [VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA), coordinated through [PortBridge](https://github.com/akimfomin/PortBridge).

We are targeting 30 rendered FPS at native 2560×1440 with the Series X profile, ray tracing enabled, DLSS off, and frame generation off. The first test machine is an RTX 4070 Ti SUPER with a Core i5-13600KF and 32 GB RAM.

The control measured 14.61 median rendered FPS at the stationary checkpoint and 11.61 during the first scripted walking run. Both used the target graphics settings. The hardware RT branch currently verifies a private native scene alongside the original renderer. See [benchmark results and protocol](docs/BENCHMARKS.md).

## Source and contributor entry points

- [Latest development handoff](https://github.com/akimfomin/VIctory-NVIDIA-Lab/blob/codex/development-handoff/docs/HANDOFF.md) and [source archive with replay instructions](https://github.com/akimfomin/VIctory-NVIDIA-Lab/tree/codex/development-handoff/handoff)
- [Pinned upstream and patch stacks](docs/SOURCE.md)
- [Roadmap](docs/ROADMAP.md)
- [Contributing and review](CONTRIBUTING.md)
- [Open tasks](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues)
- [PortBridge Test Lab](https://akimfomin.github.io/PortBridge/#/lab) and [Skunk technical discussion](https://github.com/Pokeralho/Skunk/issues/1)

Use only data you are authorized to use. Public contributions must contain independently generated inputs, source, or aggregate measurements. Keep game content, captures, caches, credentials, and private logs out of submissions.
