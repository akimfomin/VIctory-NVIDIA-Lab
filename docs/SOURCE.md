# Source revisions

- Upstream source `829188e969ffd2907e5867c5d9aca29bd91cb1b6` from [v2026.11.29.01](https://github.com/trustno1-coder/VIctory-NVIDIA/tree/829188e969ffd2907e5867c5d9aca29bd91cb1b6).
- Local control tree `e660311e7f3f571e9fee64d153ec205fd183f678`.
- Local hardware RT diagnostic tree `98b744efdb4425294d314e76fd1ea02811cd685b`.
- Contributor names and revision mapping are in [AUTHORS.json](../AUTHORS.json). The RT stack retains the [TuxBox license and attribution](https://github.com/brcly/TuxBox).

The primary repository contains the reviewed patch series and collaboration material. The source branches are generated from the pinned trees. The stable branch is the control and the RT branch remains experimental. The published branches omit the upstream BCPack data file and upstream automation. The BCPack data file is expressly outside the upstream repository's license. See the upstream [asset policy](https://github.com/trustno1-coder/VIctory-NVIDIA/blob/829188e969ffd2907e5867c5d9aca29bd91cb1b6/docs/asset-policy.md).

## Reproduce from your authorized upstream checkout

Use a separate checkout at the pinned upstream commit. Apply the numbered control patches in order. For the hardware RT shadow diagnostics, apply the numbered hardware RT patches afterward.

```sh
git checkout --detach 829188e969ffd2907e5867c5d9aca29bd91cb1b6
git am /path/to/VIctory-NVIDIA-Lab/patches/control/*.patch
git rev-parse 'HEAD^{tree}'
# Expected control tree: 346a19be8dee5aa4d180e4501175938550fd2341
git am /path/to/VIctory-NVIDIA-Lab/patches/hardware-rt/*.patch
git rev-parse 'HEAD^{tree}'
# Expected experiment tree: 16ccf0765bf82e3a51d8e9a3e3bbe6401bf4fccb
```

Build in your checkout using the [upstream Windows guide](https://github.com/trustno1-coder/VIctory-NVIDIA/blob/829188e969ffd2907e5867c5d9aca29bd91cb1b6/README.md). A clean public source branch needs the separately obtained BCPack dependency in a local build checkout. Keep it out of commits.
