# Scalar-buffer byte offset carry

This generated check covers the address rule addressed by [VIctory-NVIDIA #3894](https://github.com/trustno1-coder/VIctory-NVIDIA/pull/3894), authored by eleboucher. RDNA2 clears the low two bits of the final SMEM address. The order matters when an SGPR and immediate add cross a dword boundary.

Use an existing Windows build of the upstream source at `844200e93b0b3b57c07793747a4771b30de34ff8` or a revision with the same fix. From that repository root, apply the fixture and run the WARP check:

```powershell
git apply --check <path-to-patch>
git apply <path-to-patch>
cargo test --locked -p victory-shader emit::tests::scalar_buffer_load_aligns_after_adding_dynamic_and_immediate_offsets -- --ignored --exact
```

The fixture is ignored in the normal suite so it can be applied to branches where the alignment fix is still pending.

The test uses original generated instruction words and data. SGPR offsets 2, 3, 4, 7 and 11 combine with immediate 1. The expected word index is the final byte offset divided by four. Each offset runs through both the original constant-buffer route and the raw descriptor twin.

The fixture applied cleanly to the exact upstream PR head. All ten WARP dispatches passed on the Lab backport with the same alignment change. This is a shader correctness check. Device-loss behavior is tracked in [VIctory-NVIDIA #3706](https://github.com/trustno1-coder/VIctory-NVIDIA/pull/3706).
