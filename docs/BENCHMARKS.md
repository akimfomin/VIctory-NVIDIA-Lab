# Benchmark protocol and results

Use native internal and output 2560×1440, Series X, RT on, DLSS off and frame generation off. Keep the original rendering workload. Confirm render resolution in the renderer log. Use an isolated copy of your own checkpoint and an independently warmed shader cache. Record shader compilation and camera readiness outside the measured interval.

The initial scene is a stationary outdoor checkpoint with the stock camera. Capture 15 seconds after confirming the world and camera. Exclude the idle cinematic camera and menu. Record a moving run separately. Retain frame-time data locally and publish aggregates. Compare average, median, 1% low, p95 and p99 frame time, and note anomalies and comparable scene load.

## RTX 4070 Ti SUPER, i5-13600KF, 32 GB, Windows 11

| Revision | Role | Average rendered FPS | Median FPS | 1% low FPS | p95 frame time |
| --- | --- | ---: | ---: | ---: | ---: |
| `e660311e` | Control | 14.60 | 14.61 | 7.70 | 100.97 ms |
| `dbd4ca6a` | Command preparation candidate | 13.06 | 13.88 | 5.58 | 122.40 ms |

One run per row, 15 seconds in the static scene. The candidate was slower across the five comparable command-count bands and remains separate. Command counts approximate workload volume. Similar counts can still contain different work. The faster control recorded resource-memory warnings. These measurements have yet to establish visual parity or moving-scene performance.

Hardware RT diagnostic `98b744ef` matched 3,396 of 4,891 instance references in its final current scene snapshot. It completed zero of nine full-scene checks. The original renderer remained active. This is a coverage measurement.
