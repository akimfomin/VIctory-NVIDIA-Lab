# Benchmark protocol and results

Use native internal and output 2560×1440, Series X, RT on, DLSS off and frame generation off. Keep the original rendering workload. Confirm render resolution in the renderer log. Use an isolated copy of your own checkpoint and an independently warmed shader cache. Record shader compilation and camera readiness outside the measured interval.

The initial scene is a stationary outdoor checkpoint with the stock camera. Capture 15 seconds after confirming the world and camera. Exclude the idle cinematic camera and menu. Record a moving run separately. Retain frame-time data locally and publish aggregates. Compare average, median, 1% low, p95 and p99 frame time, and note anomalies and comparable scene load.

## RTX 4070 Ti SUPER, i5-13600KF, 32 GB, Windows 11

Both control runs used NVIDIA driver 617.14 and the same authorized outdoor checkpoint. The source release corresponds to local revision `e660311e`. [Control source release](https://github.com/akimfomin/VIctory-NVIDIA-Lab/releases/tag/v2026.11.30-control)

| Revision | Scene | Frames | Average FPS | Median FPS | 1% low FPS | p95 | p99 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `e660311e` | Stationary control | 218 | 14.60 | 14.61 | 7.70 | 100.97 ms | 124.24 ms |
| `e660311e` | Scripted house walk | 165 | 11.05 | 11.61 | 3.68 | 161.00 ms | 253.46 ms |
| `dbd4ca6a` | Stationary command preparation candidate | — | 13.06 | 13.88 | 5.58 | 122.40 ms | — |

Each row has one accepted 15-second run. These are rendered frame counts from the layer. An independent displayed-frame count was unavailable. The stationary candidate was slower across five comparable command-count bands and remains separate. Scene objects and camera load can vary between runs.

### Scripted house walk

Start from the stationary porch checkpoint with the normal camera and controls, then schedule these keys at the given delays after the measurement starts. Use an isolated checkpoint copy and leave the mouse still. Confirm the player moves and the normal camera remains in use.

| Key | Hold (s) | Delay (s) |
| --- | ---: | ---: |
| S | 1.5 | 0.5 |
| D | 1.2 | 2.2 |
| W | 1.5 | 3.6 |
| A | 1.2 | 5.3 |
| S | 1.5 | 7.0 |
| D | 1.2 | 8.7 |
| W | 1.5 | 10.1 |
| A | 1.2 | 11.8 |

During this run, submission-thread timing had a 60.0 ms median over 14 samples. Keep it alongside frame time as a separate overlapping interval. The control has one accepted motion run so far. Record further runs with the same initial view, cache conditions and key sequence.

### Hardware RT experiment

A current private scene linked 4,456 of 4,870 instance references, including 1,050 provisional aliases. The source branch tracks backing-allocation retirement and checks extent observations. The renderer still uses its original path. [Scene work](https://github.com/akimfomin/VIctory-NVIDIA-Lab/pull/7) · [Generated material test](https://github.com/akimfomin/VIctory-NVIDIA-Lab/pull/15)

### Submission settings from NVIDIA #3809

The same `e660311e` binary, checkpoint and prepared shader snapshot were used for both conditions. The candidate adds `VICTORY_SUBMIT_SPLIT=1`, `VICTORY_LAZY_COMPARE_MB=64`, `VICTORY_LAZY_NARROW=1` and `VICTORY_TABLE_SAME=1`. Both runs used the scripted 15-second house walk, native 2560×1440, Series X, original RT on, DLSS off and FG off. [Upstream discussion and independent result](https://github.com/trustno1-coder/VIctory-NVIDIA/pull/3809#issuecomment-7272592769)

| Settings | Rendered frames | Average FPS | Median FPS | 1% low FPS | p95 | p99 | Frames over 100 ms | Median draws per frame |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Control | 165 | 11.05 | 11.61 | 3.68 | 161.00 ms | 253.46 ms | 58 | 8,178 |
| NVIDIA #3809 | 183 | 12.27 | 13.42 | 3.77 | 137.09 ms | 261.07 ms | 48 | 8,558 |

One accepted run per condition. The higher median and lower p95 are preliminary. The slowest 1% still includes large spikes. Keep the settings opt-in while testing a longer moving route and output parity. The 30 FPS objective remains open.
