import csv
from datetime import datetime,timezone
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from compare import comparable_loads
from measure import analyze, stats, summarize_scene_load

class CaptureTests(unittest.TestCase):
    def test_known_distribution(self):
        s=stats([10.0]*99+[100.0])
        self.assertEqual(s["low_1pct_fps"],10)
        self.assertEqual(s["p99_ms"],10)
        self.assertAlmostEqual(s["average_fps"],100000/1090)
    def test_draw_load_buckets_and_overlap(self):
        def frames(groups):
            return [(duration, 0, 0, count) for count, duration, size in groups for _ in range(size)]

        left = summarize_scene_load(frames([(999, 10, 15), (1000, 20, 15), (2000, 30, 10)]))
        right = summarize_scene_load(frames([(0, 11, 20), (1999, 18, 10), (3000, 30, 10)]))
        self.assertEqual([row["draws_from"] for row in left["buckets"]], [0, 1000, 2000])
        self.assertEqual(left["draws_p50"], 1000)
        self.assertEqual(left["draws_p90"], 2000)
        matching, overlap = comparable_loads(left, right)
        self.assertEqual([(lo, hi) for lo, hi, _, _ in matching], [(0, 999)])
        self.assertEqual(matching[0][2]["p50_ms"], 10)
        self.assertEqual(matching[0][3]["p50_ms"], 11)
        self.assertAlmostEqual(overlap, .625)
        self.assertIsNone(summarize_scene_load([]))

    def test_seeded_fg_and_missing_tail(self):
        with TemporaryDirectory() as d:
            run=Path(d)
            start=1700000000
            def stamp(t): return datetime.fromtimestamp(start+t,timezone.utc).isoformat().replace("+00:00","Z")
            lines=[stamp(0)+" first frame presented",stamp(0)+' DLSS: upscaling recorded in place output=[2560, 1440] mode="quality"']
            for i in range(66):
                lines.extend([stamp(i)+" DLSS Frame Generation: 50 presents with it on, 0 off, 100 frames shown by it (status 0x0)",stamp(i)+" DLSS per frame: 1.00 upscalings by DLSS, 0.00 failed, 0.00 left"])
            (run/"engine.log").write_text("\n".join(lines))
            with (run/"frames.csv").open("w",newline="") as f:
                w=csv.writer(f);w.writerow(["frame","elapsed_ms","frame_ms","draws"])
                for i in range(1,3300): w.writerow([i,i*20,20,100])
            r=analyze(run,[start+1,start+61],True)
            self.assertEqual(r["issues"],[])
            self.assertAlmostEqual(r["displayed_fps"],100)
            self.assertAlmostEqual(r["rendered"]["average_fps"],50)
            r=analyze(run,[start+55,start+115],True)
            self.assertTrue(r["issues"]);self.assertIsNone(r["displayed_fps"])

    def test_native_requires_effective_resolution_and_no_fg(self):
        with TemporaryDirectory() as d:
            run = Path(d)
            first = 1700000000
            engine = run / "engine.log"
            launcher = run / "launcher.log"
            start = datetime.fromtimestamp(first, timezone.utc).isoformat().replace("+00:00", "Z")
            later = datetime.fromtimestamp(first + 5, timezone.utc).isoformat().replace("+00:00", "Z")
            engine.write_text(start + " first frame presented\n"
                              + start + " host view heap capped at 1000000 (541247 title + 458752 dynamic slots)\n"
                              + start + " the swap chain has a queue of its own: frames are drawn into stand-ins\n"
                              + start + " host native 16-bit float operations native16=true\n"
                              + later + " threads of the title waited 0.0 ms for room in the line, 7.2 ms at presents\n"
                              + later + " the main queue could not signal the rendered frame\n"
                              + later + " a present was refused (logged once)\n"
                              + later + " shaders touched pages that had no copy frame=25 pages=4 made=2\n"
                              + later + " depth planes: 2.1 drawn from their twins per frame, "
                              + "39 times not given back to a twin, 3 times used before the pass\n"
                              + later + " title slot past the host heap index=550001 count=541247 for_draw=true\n"
                              + later + " binds dropped for lack of contiguous slots for fresh descriptor tables: "
                              + "3.00/frame (73 direct and indirect in this interval)\n")
            with (run / "frames.csv").open("w", newline="") as stream:
                writer = csv.writer(stream)
                writer.writerow(["frame", "elapsed_ms", "frame_ms", "draws"])
                elapsed = 0
                for index in range(1, 650):
                    duration = 210 if index == 36 else 100
                    elapsed += duration
                    writer.writerow([index, elapsed, duration, 800 if index == 36 else 100])
            window = [first + 1, first + 61]
            launcher.write_text("display        2560x1440 SDR, scene 2560x1440\n")
            initial = analyze(run, window, False, "off")
            self.assertFalse(initial["issues"])
            self.assertTrue(initial["effective_native_1440p"])
            self.assertEqual(initial["descriptor_heap"], dict(total_slots=1_000_000,
                                                               title_slots=541_247,
                                                               dynamic_slots=458_752))
            self.assertEqual(initial["descriptor_overflow_highest_slot"], 550_001)
            self.assertEqual(initial["descriptor_binds_dropped_reported"], 73)
            self.assertEqual(initial["descriptor_drop_reports"], 1)
            self.assertTrue(initial["present_queue_ready"])
            self.assertIs(initial["host_native16_supported"], True)
            self.assertEqual(initial["present_queue_errors"], 1)
            self.assertEqual(initial["graphics_warnings"], {
                "shader_memory_miss_reports": 1,
                "shader_memory_pages_reported": 4,
                "shader_memory_miss_events": [dict(seconds=4.0, frame=25, pages=4, restored=2)],
                "early_depth_reads_since_start": 3,
                "present_refusals_logged": 1,
                "ray_miss_pass_skipped_logged": False,
            })
            self.assertEqual(initial["diagnostics"]["present_wait_ms"], {"median": 7.2, "samples": 1})
            self.assertEqual(initial["scene_load"]["draws_p50"], 100)
            self.assertEqual(initial["scene_load"]["buckets"][0]["frames"], initial["rendered"]["frames"])
            self.assertEqual(initial["slowest_frames"][0]["frame"], 36)
            self.assertEqual(initial["slowest_frames"][0]["frame_ms"], 210)
            self.assertEqual(initial["slowest_frames"][0]["draw_calls"], 800)
            self.assertEqual(initial["slowest_frames"][0]["seconds_since_window_start"], 2.61)
            with engine.open("a") as stream:
                stream.write("pipeline failures: 3 host pipelines failed (3 mesh 0x8007000e)\n")
                stream.write("memory guard: a compile is put off (it is made again later; the process goes on) what=\"key\" so_far=16\n")
                stream.write("memory guard: a compile is put off (it is made again later; the process goes on) what=\"key\" so_far=8\n")
                stream.write("host pipeline refused for want of memory: it is tried again 1000 ms later, its draws are dropped until then shaders=[compute test] so_far=4 tries=1\n")
            result = analyze(run, window, False, "off")
            self.assertEqual(result["host_pipeline_failures"], 3)
            self.assertEqual(result["pipeline_compile_deferrals_at_least"], 16)
            self.assertEqual(result["pipeline_memory_retries_at_least"], 4)
            launcher.write_text("display        2560x1440 SDR, scene 1920x1080\n")
            self.assertIn("Native 2560x1440 with DLSS off unconfirmed", analyze(run, window, False, "off")["issues"])
            launcher.write_text("display        2560x1440 SDR, scene 2560x1440\n")
            with engine.open("a") as stream:
                for second in (2, 3):
                    stamp = datetime.fromtimestamp(first + second, timezone.utc).isoformat().replace("+00:00", "Z")
                    stream.write(stamp + " DLSS Frame Generation: 10 presents with it on, 0 off, 20 frames shown by it (status 0x0)\n")
            self.assertIn("Frame generation active during an FG-off measurement", analyze(run, window, False, "off")["issues"])
if __name__=="__main__": unittest.main()
