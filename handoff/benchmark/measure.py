"""Reduce one operator-marked window of a VIctory capture. Times are in milliseconds."""
import csv
import math
import re
import statistics
from collections import defaultdict
from datetime import datetime, timezone

DRAW_BUCKET_SIZE = 1000

STAMP = re.compile(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z)")
FG = re.compile(r"DLSS Frame Generation: (\d+) presents with it on, (\d+) off, (\d+) frames shown by it \(status (0x[\da-f]+)\)")
SR = re.compile(r'DLSS per frame: ([\d.]+) upscalings by DLSS, ([\d.]+) failed, ([\d.]+) left')
NATIVE_1440 = re.compile(r"(?m)^display\s+2560x1440 SDR, scene 2560x1440\s*$")
RT_BUILDER = re.compile(r"the ray-tracing structure builder runs: all of its programs have host pipelines pipelines=(\d+)")
PIPELINE_FAILURES = re.compile(r"pipeline failures: (\d+) host pipelines failed")
COMPILE_DEFERRALS = re.compile(r"memory guard: a compile is put off.*\bso_far=(\d+)")
PIPELINE_MEMORY_RETRIES = re.compile(r"host pipeline refused for want of memory:.*\bso_far=(\d+)")
VIEW_HEAP = re.compile(r"host view heap capped at (\d+) \((\d+) title \+ (\d+) dynamic slots\)")
TABLE_DROPS = re.compile(r"binds dropped for lack of contiguous slots for fresh descriptor tables: [\d.]+/frame \((\d+) direct and indirect in this interval\)")
TITLE_SLOT_OVERFLOW = re.compile(r"title slot past the host heap index=(\d+)")
SHADER_MEMORY_MISS = re.compile(r"shaders touched pages that had no copy.*?\bframe=(\d+) pages=(\d+) made=(\d+)")
EARLY_DEPTH_READ = re.compile(r"depth planes: [\d.]+ drawn from their twins per frame, \d+ times not given back to a twin, (\d+) times used before the pass")
PRESENT_REFUSAL = re.compile(r"\ba present (?:shown at once )?was refused\b")
HOST_NATIVE16 = re.compile(r"host native 16-bit float operations native16=(true|false)")
RAY_MISS_SKIPPED = "reflections' miss program left out for opaque and transparent surfaces"
PRESENT_QUEUE_READY = "the swap chain has a queue of its own: frames are drawn into stand-ins"
PRESENT_QUEUE_ERRORS = (
    "no queue of the swap chain's own",
    "no stand-in for the back buffer",
    "a frame could not be copied to the back buffer on the swap chain's queue",
    "the swap chain's queue could not signal",
    "the main queue could not signal the rendered frame",
    "the swap chain's queue could not drain for resize",
)
WINDOW_METRICS = {
    "present_wait_ms": re.compile(r"threads of the title waited [\d.]+ ms for room in the line, ([\d.]+) ms at presents"),
    "submit_thread_ms": re.compile(r"preparing per frame, the submitting thread: (\d+(?:\.\d+)?) ms"),
    "card_step_planning_ms": re.compile(r"([\d.]+) planning steps done on the card"),
    "gpu_title_present_ms": re.compile(r"card meter, read a second after the frames\): (\d+(?:\.\d+)?) ms in the title's"),
    "direct_drops": re.compile(r"dropped (\d+) draws or dispatches"),
    "indirect_drops": re.compile(r"draws or dispatches \(\d+ being made\) and (\d+) indirect"),
    "intentional_drops": re.compile(r"indirect \((\d+) of all these left out on purpose"),
    "shader_pages_without_copy_per_frame": re.compile(
        r"title memory by address: .*? ([\d.]+) pages that had no copy,"
    ),
}

def stats(values):
    ordered = sorted(values)
    if not ordered or any(not math.isfinite(v) or v <= 0 for v in ordered):
        raise ValueError("Missing or invalid frame intervals")
    def quantile(p):
        return ordered[math.ceil(len(ordered)*p)-1]
    return dict(frames=len(values), average_fps=1000/statistics.mean(values),
                median_fps=1000/statistics.median(values), low_1pct_fps=1000/statistics.mean(ordered[-math.ceil(len(ordered)*0.01):]),
                p50_ms=statistics.median(values), p95_ms=quantile(.95), p99_ms=quantile(.99),
                longest_ms=max(values), over_50ms=sum(v>50 for v in values), over_100ms=sum(v>100 for v in values))

def summarize_scene_load(frames):
    """Group rendered frame times by the logged draw count."""
    if not frames:
        return None
    groups = defaultdict(list)
    draws = []
    for duration, _, _, count in frames:
        draws.append(count)
        groups[count // DRAW_BUCKET_SIZE * DRAW_BUCKET_SIZE].append(duration)
    draws.sort()
    return {
        "draw_bucket_size": DRAW_BUCKET_SIZE,
        "draws_p50": statistics.median(draws),
        "draws_p90": draws[math.ceil(len(draws) * .9) - 1],
        "buckets": [
            {"draws_from": low, "frames": len(values), "p50_ms": statistics.median(values)}
            for low, values in sorted(groups.items())
        ],
    }


def summarize_timeline(frames, window):
    """Describe changes in rendering load in consecutive five-second intervals."""
    length = window[1] - window[0]
    block_count = math.ceil(length / 5)
    groups = defaultdict(list)
    for duration, end, _, draws in frames:
        block = min(int((end - window[0]) / 5), block_count - 1)
        groups[block].append((duration, draws))
    return [
        {
            "seconds_from": block * 5,
            "seconds_to": min((block + 1) * 5, length),
            "fps": 1000 / statistics.mean(duration for duration, _ in group),
            "draws_median": statistics.median(draws for _, draws in group),
        }
        for block, group in sorted(groups.items())
    ]


def analyze(run, window, fg, dlss="quality", *, write_diagnostics=True):
    issues=[]
    log=run/"engine.log"
    first=None
    profile=False
    reports=[]
    sr=[]
    previous=None
    evidence=[]
    pipeline_failures=0
    compile_deferrals=0
    memory_retries=0
    rt_builder_pipelines = None
    view_heap = None
    dropped_table_binds = []
    highest_overflow_slot = None
    present_queue_ready = False
    present_queue_errors = 0
    host_native16 = None
    shader_memory_misses = []
    early_depth_reads = None
    present_refusals = 0
    ray_miss_pass_skipped = False
    with log.open(encoding="utf-8",errors="replace") as stream:
        for line in stream:
            if failure := PIPELINE_FAILURES.search(line):
                pipeline_failures=max(pipeline_failures,int(failure[1]))
            if deferred := COMPILE_DEFERRALS.search(line):
                compile_deferrals=max(compile_deferrals,int(deferred[1]))
            if retry := PIPELINE_MEMORY_RETRIES.search(line):
                memory_retries=max(memory_retries,int(retry[1]))
            match=STAMP.search(line)
            if not match: continue
            t=datetime.fromisoformat(match[1]).timestamp()
            if first is None and "first frame presented" in line: first=t
            if t <= window[1] and (rt_ready := RT_BUILDER.search(line)):
                rt_builder_pipelines = int(rt_ready[1])
            if t <= window[1]:
                present_queue_ready |= PRESENT_QUEUE_READY in line
                ray_miss_pass_skipped |= RAY_MISS_SKIPPED in line
                if support := HOST_NATIVE16.search(line):
                    host_native16 = support[1] == "true"
                if any(error in line for error in PRESENT_QUEUE_ERRORS):
                    present_queue_errors += 1
                if heap := VIEW_HEAP.search(line):
                    total, title, dynamic = map(int, heap.groups())
                    if view_heap is None or title < view_heap["title_slots"]:
                        view_heap = dict(total_slots=total, title_slots=title, dynamic_slots=dynamic)
                if overflow := TITLE_SLOT_OVERFLOW.search(line):
                    slot = int(overflow[1])
                    if highest_overflow_slot is None or slot > highest_overflow_slot:
                        highest_overflow_slot = slot
            if t<=window[1] and "DLSS: upscaling recorded in place" in line:
                profile=bool(re.search(r'output=\[2560,\s*1440\]',line) and re.search(r'\bmode="?quality\b',line,re.I))
            row=FG.search(line)
            if row:
                if previous is not None and window[0]<=previous<t<=window[1]:
                    reports.append((t-previous,*map(int,row.groups()[:3]),int(row[4],16)))
                previous=t
            if window[0]<=t<=window[1]:
                if missing := SHADER_MEMORY_MISS.search(line):
                    frame, pages, restored = map(int, missing.groups())
                    shader_memory_misses.append(dict(seconds=round(t - window[0], 3), frame=frame,
                                                     pages=pages, restored=restored))
                if depth := EARLY_DEPTH_READ.search(line):
                    early_depth_reads = int(depth[1])
                if PRESENT_REFUSAL.search(line):
                    present_refusals += 1
                if drops := TABLE_DROPS.search(line):
                    dropped_table_binds.append(int(drops[1]))
                item=SR.search(line)
                if item: sr.append(tuple(map(float,item.groups())))
                if re.search(r'failed|dropped|refused|left out|copy|preparing|waiting|waited|GPU|memory sample|mesh dispatch',line,re.I):
                    evidence.append(line)
    if write_diagnostics:
        (run/"window-diagnostics.log").write_text("".join(evidence), encoding="utf-8")
    # These are medians of the engine's periodic reports, not per-frame counters.
    diagnostics = {}
    for name, pattern in WINDOW_METRICS.items():
        values = [float(match[1]) for line in evidence if (match := pattern.search(line))]
        if values:
            diagnostics[name] = {"median": statistics.median(values), "samples": len(values)}
    if first is None: raise ValueError("Missing first-frame timestamp")
    native_1440 = False
    if dlss == "quality":
        if not profile:
            issues.append("Effective DLSS Quality at 2560x1440 unconfirmed")
        if not sr or any(done<=0 or failed>0 or forwarded>0 for done,failed,forwarded in sr):
            issues.append("DLSS activity absent, incomplete or using fallback")
    else:
        launcher = (run/"launcher.log").read_text(encoding="utf-8", errors="replace")
        native_1440 = bool(NATIVE_1440.search(launcher) and not profile and not any(done > 0 for done, _, _ in sr))
        if not native_1440:
            issues.append("Native 2560x1440 with DLSS off unconfirmed")
    if not fg and any(on > 0 for _, on, _, _, _ in reports):
        issues.append("Frame generation active during an FG-off measurement")
    with (run/"frames.csv").open(newline="") as stream:
        rows=csv.DictReader(stream)
        first_row=next(rows)
        origin=first-float(first_row["elapsed_ms"])/1000
        prior=int(first_row["frame"])
        previous_end=float(first_row["elapsed_ms"])
        durations=[]
        frame_draws=[]
        frames_in_window = []
        tail=False
        for row in rows:
            index=int(row["frame"])
            elapsed=float(row["elapsed_ms"])
            duration=float(row["frame_ms"])
            if index!=prior+1 or not math.isfinite(elapsed) or elapsed<=previous_end or abs(elapsed-previous_end-duration)>.004:
                raise ValueError("Non-contiguous native frame capture")
            prior,previous_end=index,elapsed
            end=origin+elapsed/1000
            if end>window[1]:
                tail=True
                break
            if end-duration/1000>=window[0]:
                durations.append(duration)
                count = int(row["draws"])
                frame_draws.append(count)
                frames_in_window.append((duration, end, index, count))
    draws=sum(frame_draws)
    if not tail or not durations or sum(durations)<.97*(window[1]-window[0])*1000 or not draws:
        issues.append("Incomplete frame window or scene without draws")
    displayed=None
    source=None
    if fg:
        covered=sum(r[0] for r in reports)
        if covered>=.94*(window[1]-window[0]) and all(on>0 and off==0 and shown>on and status==0 for _,on,off,shown,status in reports):
            displayed=sum(r[3] for r in reports)/covered
            source="Streamline numFramesActuallyPresented"
        else: issues.append("DLSS-G x2 not confirmed through the measurement window")
    elif (run/"presentmon.csv").exists():
        with (run/"presentmon.csv").open(encoding="utf-8-sig",newline="") as f:
            rows=list(csv.DictReader(f))
        chains={r.get("SwapChainAddress") for r in rows}
        if len(chains)==1:
            values=[float(r["DisplayedTime"]) for r in rows if r.get("DisplayedTime") not in (None,"NA","0","") and float(r["DisplayedTime"])>0]
            if values and sum(values)>=.94*(window[1]-window[0])*1000 and sum(values)<=1.05*(window[1]-window[0])*1000:
                displayed=1000/statistics.mean(values)
                source="PresentMon displayed intervals"
    # The driver-reported display rate is required for FG. For FG off, ETW is supplementary.
    slowest_frames = [dict(frame=index, frame_ms=duration, draw_calls=count,
                           end_utc=datetime.fromtimestamp(end, timezone.utc).isoformat(),
                           seconds_since_window_start=round(end-window[0], 3))
                      for duration,end,index,count in sorted(frames_in_window, reverse=True)[:5]]
    return dict(issues=issues, rendered=stats(durations) if durations else None, draw_calls=draws,
                effective_native_1440p=native_1440,
                rt_builder_host_pipelines=rt_builder_pipelines,
                descriptor_heap=view_heap,
                descriptor_overflow_highest_slot=highest_overflow_slot,
                descriptor_binds_dropped_reported=sum(dropped_table_binds) if dropped_table_binds else None,
                descriptor_drop_reports=len(dropped_table_binds),
                host_native16_supported=host_native16,
                present_queue_ready=present_queue_ready,
                present_queue_errors=present_queue_errors,
                graphics_warnings=dict(shader_memory_miss_reports=len(shader_memory_misses),
                                       shader_memory_pages_reported=sum(event["pages"] for event in shader_memory_misses),
                                       shader_memory_miss_events=shader_memory_misses[:20],
                                       early_depth_reads_since_start=early_depth_reads,
                                       present_refusals_logged=present_refusals,
                                       ray_miss_pass_skipped_logged=ray_miss_pass_skipped),
                slowest_frames=slowest_frames,
                scene_load=summarize_scene_load(frames_in_window),
                scene_timeline=summarize_timeline(frames_in_window, window),
                host_pipeline_failures=pipeline_failures,
                pipeline_compile_deferrals_at_least=compile_deferrals,
                pipeline_memory_retries_at_least=memory_retries,
                median_draws_per_frame=statistics.median(frame_draws) if frame_draws else None,
                diagnostics=diagnostics,
                displayed_fps=displayed,display_source=source)
