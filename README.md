# VIctory-NVIDIA Lab

An independent source fork of [VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA), coordinated through [PortBridge](https://github.com/akimfomin/PortBridge).

We are targeting 30 rendered FPS at native 2560×1440 with the Series X profile, ray tracing enabled, DLSS off, and frame generation off. The first test machine is an RTX 4070 Ti SUPER with a Core i5-13600KF and 32 GB RAM.

The control reference measured 14.60 average and 14.61 median FPS in one static scene. The hardware RT branch currently checks a private native scene alongside the existing renderer. It has yet to demonstrate full scene coverage or a performance gain. See [benchmark results and protocol](docs/BENCHMARKS.md).

## Source and contributor entry points

- [Pinned upstream and patch stacks](docs/SOURCE.md)
- [Roadmap](docs/ROADMAP.md)
- [Contributing and review](CONTRIBUTING.md)
- [Open tasks](https://github.com/akimfomin/VIctory-NVIDIA-Lab/issues)
- [PortBridge Test Lab](https://akimfomin.github.io/PortBridge/#/lab) and [Skunk technical discussion](https://github.com/Pokeralho/Skunk/issues/1)

Use only data you are authorized to use. Public contributions must contain independently generated inputs, source, or aggregate measurements. Keep game content, captures, caches, credentials, and private logs out of submissions.
