"""Local runner. All changes to environment variables are scoped to child processes."""
import argparse
import csv
import ctypes as ct
from ctypes import wintypes as wt
import hashlib
import json
import msvcrt
import os
import re
from pathlib import Path
import shutil
import subprocess as sp
import sys
import time
import uuid
import winsound
import zipfile

from measure import analyze
import checkpoint

LAB=Path(__file__).resolve().parents[1]
STATE=LAB/"state"
PS=Path(os.environ["SystemRoot"])/"System32/WindowsPowerShell/v1.0/powershell.exe"
SEED=LAB/"evidence/save-332.zip"
SEED_HASH="8bbbb2033bb036b83f6a44a7950681cab3b1b2cac8eb7c1498707793163c6f61"
BASIC_CACHE_DIRS = ("shaders", "pipelines")
SCENE_PROBE_VARIANTS = ("housebvhscene", "housebvhscene2", "housebvhformats", "housebvhtargeted",
                        "housebvhvalidate", "housebvhcopyextent", "housebvhcoverage", "housebvhalias",
                        "housebvhdynamic", "housebvhcopymem", "housebvhexport", "housebvhbuildercopy",
                        "housebvhcopyorigin", "housebvhsourcecensus", "housebvhbudget", "housebvhinflight",
                        "housebvhcopypriority", "housebvhintent", "housebvhcopybudget",
                        "housebvhcopyheaders", "housebvhheaderdetail", "housebvhallocations",
                        "housebvhliveheaders", "housebvhdependencies", "housebvhfresh", "housebvhraymeter",
                        "housebvhcopyproof", "housebvhbatchproof", "housebvhcompactslots", "housebvhadmission",
                        "housebvhcompactroom", "housebvhmaskcoverage", "housebvhscratchreuse", "housebvhpassmaskaudit",
                        "housebvhscenepublish", "housebvhcompactlive", "housebvhrequestindex", "housebvhcompactupdates",
                        "housebvhpassbinds", "housebvhscenetargets", "housebvhdualprep", "housebvhsceneorigin", "housebvhtargetcadence", "housebvhbudgetwork", "housebvhonescene", "housebvhqueued")
GPU_PROBE_VARIANTS = ("housebvhgpu", "housebvhbuild", "housebvhtlas", *SCENE_PROBE_VARIANTS)
VARIANTS = ("control", "diagnostics", "candidate", "wavefix", "framefix", "cpufix",
            "fullrender", "bvhloads", "rtmemory", "rtnode", "gpuqueue", "memroute", "framecapture",
            "commandprep", "packageintegration", "housefast", "housemasks", "housepipeline", "housepool", "househalf",
            "housegeometry", "houselandbatch", "housefrontfuse", "houseplan", "housefloat", "houseremap", "housewatch",
            "housememo", "housewave", "housesplitfix", "houserawviews", "housebvh64", "housecombinedrt",
            "houseplaypack", *GPU_PROBE_VARIANTS)
GPU_PROBE_COMPILER = LAB / "tools/dxc-v1.8.2505.1/dxcompiler.dll"
HOUSE_WALK_KEYS = (
    ("S", 1.5, 0.5), ("D", 1.2, 2.2), ("W", 1.5, 3.6), ("A", 1.2, 5.3),
    ("S", 1.5, 7.0), ("D", 1.2, 8.7), ("W", 1.5, 10.1), ("A", 1.2, 11.8),
)

def digest(p):
    with p.open("rb") as f: return hashlib.file_digest(f,"sha256").hexdigest()
def write(p,obj):
    p.write_text(json.dumps(obj,indent=2,ensure_ascii=False),encoding="utf-8")

def cache_manifest(root):
    files = {}
    for part in BASIC_CACHE_DIRS:
        folder = root / part
        if not folder.is_dir():
            raise ValueError("Не найден подготовленный кэш: " + part)
        for path in sorted(folder.rglob("*")):
            if path.is_symlink() or path.is_junction():
                raise ValueError("Связанная папка или файл кэша")
            if path.is_file() and path.suffix != ".lock":
                files[path.relative_to(root).as_posix()] = digest(path)
        if not any(name.startswith(part + "/") for name in files):
            raise ValueError("Пустой раздел кэша: " + part)
    return files

def copy_baseline_cache(destination, source):
    expected = json.loads((source / "manifest.json").read_text(encoding="utf-8"))
    for part in BASIC_CACHE_DIRS:
        shutil.copytree(source / part, destination / part)
    if cache_manifest(destination) != expected:
        raise ValueError("Контрольная копия кэша изменилась")
    return digest(source / "manifest.json")

def seed(to):
    if digest(SEED)!=SEED_HASH: raise ValueError("Изменился архив сохранения")
    with zipfile.ZipFile(SEED) as z:
        for entry in z.infolist():
            parts=Path(entry.filename).parts
            if not parts or parts[0]!="saves" or entry.is_dir(): continue
            dest=to/"7952987A"/entry.filename
            if not dest.resolve().is_relative_to(to.resolve()): raise ValueError("Путь сохранения")
            dest.parent.mkdir(parents=True,exist_ok=True)
            with dest.open("xb") as out,z.open(entry) as source: shutil.copyfileobj(source,out)

def foreground(exe):
    user=ct.windll.user32
    kernel=ct.windll.kernel32
    user.GetForegroundWindow.restype=wt.HWND
    win=user.GetForegroundWindow()
    pid=wt.DWORD()
    user.GetWindowThreadProcessId(wt.HWND(win),ct.byref(pid))
    kernel.OpenProcess.restype=wt.HANDLE
    handle=kernel.OpenProcess(0x1000,False,pid.value)
    if not handle: return None
    try:
        size=wt.DWORD(32768)
        buf=ct.create_unicode_buffer(size.value)
        ok=kernel.QueryFullProcessImageNameW(wt.HANDLE(handle),0,buf,ct.byref(size))
        return (pid.value,win) if ok and Path(buf.value)==exe else None
    finally: kernel.CloseHandle(wt.HANDLE(handle))

def profile_check(cfg,variant):
    repo=LAB/variant
    build="diag" if variant in ("diagnostics", "framecapture") else "release"
    binary=repo/"target"/build/"victory.exe"
    title=Path(cfg["game"])
    vendor=LAB/"tools/Streamline/bin/x64"
    checks={title:cfg["game_hash"],binary:cfg["builds"][variant]["sha256"],LAB/"tools/PresentMon-2.6.0-x64.exe":cfg["presentmon"]}
    checks.update({vendor/k:v for k,v in cfg["nvidia"].items()})
    checks.update({title.parent/k:v for k,v in cfg["game_dlls"].items()})
    if set(p.name for p in title.parent.glob("*.dll"))!=set(cfg["game_dlls"]): raise ValueError("Изменился набор DLL игры")
    for p,h in checks.items():
        if digest(p)!=h: raise ValueError("Изменился файл: "+p.name)
    rev=sp.check_output([cfg["git"],"-C",repo,"rev-parse","HEAD"],text=True).strip()
    if rev!=cfg["builds"][variant]["revision"] or sp.check_output([cfg["git"],"-C",repo,"status","--porcelain","--untracked-files=no"],text=True).strip():
        raise ValueError("Исходники изменились с момента сборки")
    archives=list(title.parent.rglob("*.rpf"))
    if len(archives)!=22: raise ValueError("Состав архивов изменился")
    for p in archives:
        with p.open("rb") as f:
            if f.read(4)!=b"9FPR": raise ValueError("Повреждён заголовок "+p.name)
    return binary,build,rev

def native_bvh_input_coverage(log):
    snapshots = {}
    with log.open(encoding="utf-8", errors="replace") as contents:
        for line in contents:
            if "native BVH input coverage" not in line:
                continue
            fields = dict(re.findall(r'\b([a-z_]+)="?(\w+)"?', line))
            source = fields.pop("source", "")
            if source not in ("build", "rehydrate"):
                continue
            stats = {key: int(value) for key, value in fields.items() if value.isascii() and value.isdigit()}
            if stats.get("descriptions", 0) > snapshots.get(source, {}).get("descriptions", 0):
                snapshots[source] = stats
    return snapshots

def gpu_probe_status(log):
    samples = []
    skipped = 0
    stages = {}
    scenes = []
    batches = []
    publications = []
    requested_builds = 0
    budgets_reached = {}
    address_copies = []
    builder_copies = []
    generated_rays = []
    native_stage_times = []
    compact_extents = []
    compact_batches = []
    missing_copy_chains = []
    missing_build_origins = []
    provisional_model_origins = []
    if log.is_file():
        with log.open(encoding="utf-8", errors="replace") as contents:
            for line in contents:
                if "bvh GPU decoder probe completed" in line:
                    fields = {k: int(v) for k, v in re.findall(r'\b(status|indices|vertices|native_bytes)=(\d+)', line)}
                    if {"status", "indices", "vertices"} <= fields.keys():
                        samples.append(fields)
                elif "bvh GPU decoder probe skipped" in line:
                    skipped += 1
                    stage = re.search(r'\bstage="?(\w[\w-]*)', line)
                    if stage:
                        name = stage[1]
                        stages[name] = stages.get(name, 0) + 1
                elif "bvh generated live scene rays completed" in line:
                    counts = re.findall(r'\b(rays|hits|material_candidates)=(\d+)', line)
                    if len(counts) == 3:
                        generated_rays.append({name: int(count) for name, count in counts})
                elif "bvh compact destination read after copy" in line:
                    fields = re.findall(r'\b(mode|kind|bytes|reason|updateable|had_ticket|confirmed)=(\d+|true|false)', line)
                    if len(fields) >= 6:
                        compact_extents.append({k: v == "true" if v in ("true", "false") else int(v) for k, v in fields})
                elif "bvh compact extent batch recorded" in line:
                    match = re.search(r'\bcount=(\d+)', line)
                    if match:
                        compact_batches.append(int(match[1]))
                elif "native RT" in line and " us each)" in line:
                    timing = re.search(
                        r'pipeline\s+(\d+\.\d+) ms a frame in\s+(\d+\.\d+) bindings \(\s*(\d+\.\d+) us each\): (native RT .+)$',
                        line.rstrip())
                    if timing:
                        native_stage_times.append({"stage": timing[4], "ms_per_frame": float(timing[1]),
                                                   "calls_per_frame": float(timing[2]), "us_per_call": float(timing[3])})
                elif "bvh missing copy chain" in line:
                    counters = re.findall(r'\b(copy|copy_frame|mode)=(\d+)', line)
                    tags = re.findall(r'\b(scene_tag|producer|age|reason|generation_lost)=Some\((\w+)\)', line)
                    flags = re.findall(r'\b(stale|aliased|active_at_destination|newer_direct)=(true|false)', line)
                    if len(counters) >= 2:
                        missing_copy_chains.append({
                            **{key: int(value) for key, value in counters},
                            **{key: int(value) if value.isdigit() else value for key, value in tags},
                            **{key: value == "true" for key, value in flags},
                        })
                elif "bvh missing build origins at scene submission" in line:
                    counts = re.findall(
                        r'\b(distinct_misses|known|replaced|budgeted|budgeted_replaced|budgeted_copied)=(\d+)', line)
                    tags = re.findall(r'\bscene_tag=Some\((\d+)\)', line)
                    flags = re.findall(r'\bstale=(true|false)', line)
                    if len(counts) == 6:
                        origin = {key: int(value) for key, value in counts}
                        if tags:
                            origin["scene_tag"] = int(tags[0])
                        if flags:
                            origin["stale"] = flags[0] == "true"
                        missing_build_origins.append(origin)
                elif "bvh provisional model origins" in line:
                    counts = re.findall(r'\b(clone|compact|other)=(\d+)', line)
                    tags = re.findall(r'\bscene_tag=Some\((\d+)\)', line)
                    flags = re.findall(r'\bstale=(true|false)', line)
                    if len(counts) == 3:
                        origin = {key: int(value) for key, value in counts}
                        if tags:
                            origin["scene_tag"] = int(tags[0])
                        if flags:
                            origin["stale"] = flags[0] == "true"
                        provisional_model_origins.append(origin)
                elif "bvh native scene checked" in line:
                    fields = dict(re.findall(
                        r'\b(instances|matched|missing|unverified|stale|native_bytes|complete|mapped_models|exact_ranges'
                        r'|used_models|changed_models|used_changes'
                        r'|header_unavailable|header_invalid|header_packed|header_expanded|header_live_updateable'
                        r'|header_zero|header_other_type|header_size|header_updatable|header_compressed|header_kdop|header_remap|header_layout'
                        r'|sampled_ready|sampled_pending|sampled_interior|sampled_absent|sampled_copy_destination'
                        r'|sampled_copy_aliased|sampled_copy_sources_missing|source_unseen|source_limited'
                        r'|source_batch_full|source_budget_spent|source_compaction_busy|source_registry_full|missing_mask|unverified_mask'
                        r'|missing_aligned|missing_unreadable|missing_unaligned|missing_wide|missing_opaque_mask|unverified_opaque_mask'
                        r'|sampled_unique|sampled_largest_repeat|sampled_nonzero'
                        r'|source_batch_limit|source_budget_limit|source_in_flight_limit|source_ledger_limit'
                        r'|source_geometry_rejected|source_record_failed|source_submitted|history_at_capacity)=(\d+|true|false)', line))
                    if {"instances", "matched", "missing", "stale", "native_bytes", "complete"} <= fields.keys():
                        scenes.append({k: v == "true" if v in ("true", "false") else int(v) for k, v in fields.items()})
                elif "bvh native scene input batches" in line:
                    fields = dict(re.findall(
                        r'\b(rehydrate|count|parsed|have_extent|answered_extents|size_words|size_zeroes|alias_addresses|alias_extents|tops|builds|compaction_candidates)'
                        r'=(\d+|true|false)', line))
                    if {"rehydrate", "count", "parsed", "have_extent", "tops", "builds"} <= fields.keys():
                        batches.append({k: v == "true" if v in ("true", "false") else int(v) for k, v in fields.items()})
                elif "bvh native models published" in line:
                    fields = dict(re.findall(r'\b(published|exact_ranges)=(\d+)', line))
                    if len(fields) == 2:
                        publications.append({k: int(v) for k, v in fields.items()})
                elif "bvh scene requested models rebuilt" in line:
                    number = re.search(r'\bcount=(\d+)', line)
                    if number:
                        requested_builds = max(requested_builds, int(number[1]))
                elif "bvh scene build budget reached" in line:
                    budget = re.search(r'\brehydrate=(true|false)\s+budget=(\d+)', line)
                    if budget:
                        budgets_reached["rehydrate" if budget[1] == "true" else "batched"] = int(budget[2])
                elif "bvh native address copies" in line:
                    counts = dict(re.findall(r'\b(copies|aliases)=(\d+)', line))
                    if len(counts) == 2:
                        address_copies.append({name: int(count) for name, count in counts.items()})
                elif "bvh builder structure copies" in line:
                    counts = re.findall(r'\b(copies|mapped_sources|unique)=(\d+)', line)
                    if len(counts) == 3:
                        builder_copies.append({name: int(count) for name, count in counts})
    result = {"samples": samples, "passed": sum(row["status"] == 0 for row in samples), "skipped": skipped, "stages": stages}
    if scenes:
        result["scenes"] = scenes
    if batches:
        result["batches"] = batches
    if publications:
        result["publications"] = publications
    if requested_builds:
        result["requested_builds_at_least"] = requested_builds
    if budgets_reached:
        result["build_budgets_reached"] = budgets_reached
    if address_copies:
        result["address_copies"] = address_copies
    if builder_copies:
        result["builder_structure_copies_at_least"] = builder_copies[-1]
    if generated_rays:
        result["generated_rays"] = generated_rays
    if native_stage_times:
        result["native_stage_times"] = native_stage_times
    if compact_extents:
        result["compact_extents"] = compact_extents
    if compact_batches:
        result["compact_batches"] = compact_batches
    if missing_copy_chains:
        result["missing_copy_chains"] = missing_copy_chains
    if missing_build_origins:
        result["missing_build_origins"] = missing_build_origins
    if provisional_model_origins:
        result["provisional_model_origins"] = provisional_model_origins
    return result

def prepared_cache(cfg, variant, gpu):
    # The probe adds a separate compute shader and does not change the
    # game's translated shaders or pipeline-cache keys.
    owner = "housebvh64" if variant in GPU_PROBE_VARIANTS else variant
    if variant in ("houselandbatch", "housefrontfuse", "housewatch", "housememo", "housesplitfix", "houserawviews",
                   "housecombinedrt", "houseplaypack"):
        owner = "housegeometry"
    source = STATE / (owner + "-prepared")
    receipt = json.loads((source / "receipt.json").read_text(encoding="utf-8"))
    if receipt["build_sha256"] != cfg["builds"][owner]["sha256"] or receipt["system_gpu"] != gpu:
        raise ValueError("Подготовленный кэш относится к другой сборке или драйверу")
    return source, receipt

def gpu_identity():
    return sp.check_output([str(Path(os.environ["SystemRoot"])/"System32/nvidia-smi.exe"),
                            "--query-gpu=name,driver_version","--format=csv,noheader"],text=True).strip()

def record_frame(folder, process):
    """Ask the upstream recorder for a frame and wait for its final notes."""
    (folder / "go").touch(exist_ok=False)
    deadline = time.monotonic() + 240
    while True:
        for item in folder.glob("capture-*"):
            if (item / "failed.txt").is_file():
                return {"recorded": False, "issue": str(item / "failed.txt")}
            if (item / "frame.bin").is_file() and (item / "notes.txt").is_file():
                return {"recorded": True, "capture": item.relative_to(folder.parent).as_posix()}
        if process.poll() is not None or time.monotonic() >= deadline:
            break
        time.sleep(.2)
    (folder / "go").unlink(missing_ok=True)
    return {"recorded": False, "issue": "Запись не завершилась за отведённое время."}

def main():
    parser=argparse.ArgumentParser()
    parser.add_argument("mode",choices=["check","play","bench","auto","warm"])
    parser.add_argument("--fg",choices=["on","off"])
    parser.add_argument("--dlss", choices=["quality", "off"], default="quality")
    parser.add_argument("--baseline", action="store_true", help="Use the frozen warm cache and confirmed save for a manual bench")
    parser.add_argument("--full-graphics", action="store_true", help="Restore stock graphics passes and use the upstream 20-thread tuning")
    parser.add_argument("--gpu-profile", action="store_true", help="Measure individual GPU pipelines and retain the cache from this run")
    parser.add_argument("--keep-ray-miss", action="store_true", help="Keep the sky contribution in ray-traced reflections")
    parser.add_argument("--prepared-cache", action="store_true", help="Use the offline-prepared cache for this build")
    parser.add_argument("--record-frame", action="store_true", help="Record one frame after manual F8 and warmup")
    parser.add_argument("--checkpoint", choices=checkpoint.PROFILES, default="active", help="Select a saved benchmark scene")
    parser.add_argument("--prepare-quiet", action="store_true", help="Open an isolated save copy for choosing a quieter scene")
    parser.add_argument("--seconds", type=int, choices=(15, 25, 60), default=60)
    parser.add_argument("--warmup", type=int, choices=(0, 30), default=30,
                        help="Seconds from the scene-ready marker to measurement")
    parser.add_argument("--variant",choices=VARIANTS,default="control")
    parser.add_argument("--one-authorized-run",action="store_true")
    parser.add_argument("--drive-input", action="store_true", help="Expose the isolated run's scripted keyboard input")
    parser.add_argument("--route", choices=["house-walk-v1"], help="Run the fixed movement sequence after the house scene is ready")
    parser.add_argument("--test-reserve", action="store_true", help="Test a 512 MiB early address reservation for this play session")
    parser.add_argument("--house-descriptor-test", action="store_true",
                        help="Test a larger transient descriptor pool at the house checkpoint")
    parser.add_argument("--house-fixed-windows", action="store_true",
                        help="Reuse fixed buffer windows in the housepool benchmark")
    parser.add_argument("--submit-tuning", action="store_true",
                        help="Test the four submission settings from NVIDIA PR #3809 on the control build")
    parser.add_argument("--submit-followup", action="store_true",
                        help="Add the guarded writes and list scheduling settings from the RTX 5090 follow-up")
    parser.add_argument("--native-single-scene", action="store_true",
                        help="Try the validated hardware traversal for one exact scene")
    parser.add_argument("--native-single-scene-sync", action="store_true",
                        help="Use the original synchronous-queue diagnostic")
    parser.add_argument("--native-single-scene-timing", action="store_true",
                        help="Compare timestamp samples of active stock and hardware passes")
    parser.add_argument("--stock-rt-size-audit", action="store_true",
                        help="Log stock builder size and allocation alignment counts")
    parser.add_argument("--paced-native-builds", action="store_true",
                        help="Offer bounded private builds after the dynamic startup allocation is spent")
    parser.add_argument("--prioritized-native-builds", action="store_true",
                        help="Trace missing builds and related copy chains")
    parser.add_argument("--verify-clone-extents", action="store_true",
                        help="Verify provisional typed clones through the fenced copy census")
    parser.add_argument("--range-memo", choices=["on", "off"],
                        help="Choose the exact-range copy memo in the moving benchmark")
    args=parser.parse_args()
    if args.native_single_scene_sync and not args.native_single_scene:
        parser.error("--native-single-scene-sync requires the single-scene benchmark")
    if args.native_single_scene and not (args.variant in ("housebvhonescene", "housebvhqueued", "housecombinedrt") and args.mode == "bench"
                                         and args.house_descriptor_test):
        parser.error("--native-single-scene requires the isolated single-scene benchmark")
    if args.native_single_scene_timing and not (args.native_single_scene
                                                and args.variant in ("housebvhqueued", "housecombinedrt")
                                                and not args.native_single_scene_sync):
        parser.error("--native-single-scene-timing requires the asynchronous single-scene benchmark")
    if args.stock_rt_size_audit and not (args.variant == "housebvhqueued" and args.mode == "bench"
                                        and not args.native_single_scene):
        parser.error("--stock-rt-size-audit requires the stock-path scene benchmark")
    if args.paced_native_builds and not (args.variant == "housebvhqueued" and args.mode == "bench"
                                         and args.full_graphics and args.house_descriptor_test
                                         and not (args.native_single_scene or args.stock_rt_size_audit)):
        parser.error("--paced-native-builds requires the isolated stock-output scene benchmark")
    if args.prioritized_native_builds and not args.paced_native_builds:
        parser.error("--prioritized-native-builds requires the paced private build trial")
    if args.verify_clone_extents and not args.prioritized_native_builds:
        parser.error("--verify-clone-extents requires the isolated census trial")
    if args.submit_tuning and not (args.mode == "auto" and args.house_descriptor_test
                                   and args.variant in ("housegeometry", "housewatch", "housememo", "housewave",
                                                        "housesplitfix", "houserawviews", "housecombinedrt", "houseplaypack")):
        parser.error("--submit-tuning requires the native house comparison")
    if args.submit_followup and (not args.submit_tuning or args.variant != "housesplitfix"):
        parser.error("--submit-followup requires the revised split candidate and its control settings")
    if (args.variant == "housememo") != (args.range_memo is not None) or (args.range_memo and args.route != "house-walk-v1"):
        parser.error("housememo and --range-memo require each other and the moving benchmark")
    if args.drive_input and not (args.one_authorized_run and args.mode in ("bench", "auto")):
        parser.error("--drive-input requires an authorized isolated run")
    driven_bench = args.mode == "auto" and args.drive_input
    if args.route and not (driven_bench and args.baseline and args.checkpoint == "boat"
                           and args.full_graphics and args.dlss == args.fg == "off"
                           and (args.warmup, args.seconds) == (0, 15)
                           and args.variant not in GPU_PROBE_VARIANTS):
        parser.error("--route requires the authorized 15-second native house benchmark with DLSS and FG off")
    if (args.warmup, args.seconds) == (0, 15):
        if not (driven_bench and args.baseline):
            parser.error("The 15-second window requires an authorized driven baseline run")
    elif args.warmup == 0 or args.seconds == 15:
        parser.error("The 15-second window and --warmup 0 must be used together")
    scene_probe = args.variant in SCENE_PROBE_VARIANTS or args.native_single_scene
    gpu_probe = args.variant in GPU_PROBE_VARIANTS or scene_probe
    house_rt_variants = ("housegeometry", "houselandbatch", "housefrontfuse", "houseplan", "housefloat", "houseremap",
                         "housewatch", "housememo", "housewave", "housesplitfix", "houserawviews", "housebvh64", "housecombinedrt",
                         "houseplaypack", *GPU_PROBE_VARIANTS)
    if args.house_descriptor_test and not (args.variant in ("housefast", "housepipeline", "housepool", "househalf", *house_rt_variants) and args.baseline
                                          and args.prepared_cache and args.checkpoint == "boat"
                                          and args.dlss == "off" and args.fg == "off"):
        parser.error("--house-descriptor-test requires the native house benchmark and its prepared cache")
    house_present_queue = args.variant in ("housepipeline", "housepool", "househalf", *house_rt_variants) and args.house_descriptor_test
    house_native_half = args.variant == "househalf" and args.house_descriptor_test
    house_pool = args.variant == "housepool" and args.house_descriptor_test
    if args.house_fixed_windows and not house_pool:
        parser.error("--house-fixed-windows requires the housepool benchmark")
    if args.test_reserve and args.mode != "play":
        parser.error("--test-reserve is for manual play only")
    if args.baseline and args.mode not in ("bench", "auto"):
        parser.error("--baseline is for isolated benchmark runs")
    if args.full_graphics and not args.baseline:
        parser.error("--full-graphics requires --baseline")
    if args.variant in house_rt_variants and args.mode in ("bench", "auto") and not (house_present_queue and args.keep_ray_miss):
        parser.error("RT candidates require the native house benchmark with the reflections pass")
    if gpu_probe and args.mode != "check" and not (args.mode == "bench" and house_present_queue and args.keep_ray_miss):
        parser.error("GPU decoding probe requires the isolated native house profile")
    if args.keep_ray_miss and not args.full_graphics:
        parser.error("--keep-ray-miss requires --full-graphics")
    if args.gpu_profile and not args.full_graphics:
        parser.error("--gpu-profile requires --full-graphics")
    if args.prepared_cache and not args.full_graphics:
        parser.error("--prepared-cache requires --full-graphics")
    if args.record_frame and (args.variant != "framecapture" or not args.prepared_cache or args.dlss != "off"):
        parser.error("--record-frame requires framecapture, a prepared cache and native 1440p")
    if args.checkpoint != "active" and not args.baseline:
        parser.error("A named checkpoint requires a manual baseline benchmark")
    if args.prepare_quiet and (args.variant != "memroute" or not args.prepared_cache or args.dlss != "off"
                              or args.checkpoint != "active" or args.gpu_profile):
        parser.error("--prepare-quiet requires the native memroute baseline and current city save")
    if args.seconds != 60 and not args.baseline:
        parser.error("The short measurement requires --baseline")
    if args.dlss == "off" and (not args.baseline or args.fg == "on"):
        parser.error("Native 1440p is available in baseline mode with frame generation off")
    cfg=json.loads((STATE/"rig.json").read_text(encoding="utf-8-sig"))
    binary,build,revision=profile_check(cfg,args.variant)
    if gpu_probe:
        for name, expected in cfg["builds"][args.variant]["dxc"].items():
            if digest(GPU_PROBE_COMPILER.with_name(name)) != expected:
                raise ValueError("Изменился файл: " + name)
    if args.mode=="check":
        if digest(SEED)!=SEED_HASH: raise ValueError("Архив сохранения изменился")
        if gpu_probe:
            source, _ = prepared_cache(cfg, args.variant, gpu_identity())
            if cache_manifest(source) != json.loads((source / "manifest.json").read_text(encoding="utf-8")):
                raise ValueError("Подготовленный кэш изменился")
            if not checkpoint.marker(STATE, "boat").is_file():
                raise ValueError("Не найдено подтверждённое сохранение у дома")
        print("OK: версия, исполняемые файлы, 22 архива, NVIDIA, сохранение, PresentMon.")
        return
    auto=args.mode=="auto"
    if auto and not args.one_authorized_run: raise ValueError("Для автономного запуска нужна отдельная команда на один прогон")
    warming=args.mode=="warm"
    bench=args.mode in ("bench","auto")
    fg=args.fg=="on" if args.fg else not bench
    run=LAB/"results"/(time.strftime("%Y%m%d-%H%M%S")+"-"+args.mode+"-"+uuid.uuid4().hex[:6])
    run.mkdir(parents=True)
    record_dir = None
    if args.record_frame:
        if shutil.disk_usage(run).free < 20 * 1024**3:
            raise ValueError("Для записи кадра требуется 20 ГиБ свободного места на диске стенда")
        record_dir = run / "recording"
        record_dir.mkdir()
    home=run/"home" if bench else STATE/"play"
    data=home/"data"
    home.mkdir(parents=True,exist_ok=True)
    cache=home/"cache"
    seed_id=SEED_HASH
    scene="Gapfels #332 / Continue / static"
    confirmed=False
    cache_id = None
    cache_receipt = None
    before_quiet = None
    system_gpu=gpu_identity()
    if bench:
        if checkpoint.marker(STATE, args.checkpoint).exists():
            selected = checkpoint.load(STATE, data, args.checkpoint)
            seed_id,scene,confirmed=selected["sha256"],selected["scene"],True
            if args.prepare_quiet:
                before_quiet = checkpoint.manifest(data / "7952987A")
        elif args.baseline:
            raise ValueError("Не найдено подтверждённое сохранение")
        else: seed(data)
        if args.baseline:
            source = STATE / "baseline-cache"
            if args.prepared_cache:
                source, cache_receipt = prepared_cache(cfg, args.variant, system_gpu)
            cache_id = copy_baseline_cache(cache, source)
    elif not warming and (data/"7952987A/saves").exists():
        folder=STATE/"backups"; folder.mkdir(exist_ok=True)
        with zipfile.ZipFile(folder/(run.name+".zip"),"x",zipfile.ZIP_DEFLATED) as z:
            for part in ["saves","storage"]:
                for p in (data/"7952987A"/part).rglob("*"):
                    if p.is_file(): z.write(p,p.relative_to(data/"7952987A"))
    env={k:v for k,v in os.environ.items() if not k.upper().startswith(("VICTORY_","GTA6_","VFG_","RUST_LOG"))}
    env.update(VICTORY_HOME=str(home),VICTORY_DATA_DIR=str(data),VICTORY_CACHE_DIR=str(cache),VICTORY_GAME_DIR=str(Path(cfg["game"]).parent),VICTORY_STREAMLINE_DIR=str(LAB/"tools/Streamline/bin/x64"),VICTORY_LOG="info")
    flags={"VICTORY_BVH_BUILDER":"1","VICTORY_MNK":"1","VICTORY_LOG_FILE":str(run/"engine.log")}
    if args.variant == "housebvhpassmaskaudit":
        shaders = run / "private-rt-shaders"
        shaders.mkdir()
        flags["VICTORY_RT_MASK_CAPTURE_DIR"] = str(shaders)
    if args.drive_input:
        keys = run / "input.txt"
        keys.touch(exist_ok=False)
        flags["VICTORY_KEYS_FILE"] = str(keys)
    if bench and not args.prepare_quiet and not gpu_probe:
        flags["VICTORY_BENCH_CSV"] = str(run/"frames.csv")
        if not args.baseline:
            flags.update(VICTORY_MEMORY_TRACE="1", VICTORY_SUBMISSION_TIMING="1")
    if args.baseline:
        flags.update(VICTORY_LOW_EARLY_MB="512", VICTORY_PIPELINE_WORKERS="2")
    if args.full_graphics:
        # Empty -More value removes the upstream launcher's graphics exclusions.
        flags.update(VICTORY_LEAVE_OUT="", VICTORY_WATER_LIGHT="1", VICTORY_NATIVE_SIZE="2560x1440",
                     VICTORY_THIN_THREADS="12",
                     VICTORY_UNDER_THREADS="8", VICTORY_LAND_THREADS="6")
        if args.variant in ("memroute", "framecapture", "commandprep", "packageintegration",
                            "housefast", "housemasks", "housepipeline", "housepool", "househalf", *house_rt_variants):
            flags["VICTORY_WINDOWS_BAR_MB"] = "2048"
    if args.keep_ray_miss:
        flags["VICTORY_RAYMISS_KEEP"] = "1"
    if args.variant in house_rt_variants:
        flags["VICTORY_BVH_GEOMETRY_READY"] = "1"
    if args.variant == "housefloat":
        flags["VICTORY_FLOAT_GUARDS"] = "1"
    if args.variant == "housebvh64":
        flags["VICTORY_BVH_NATIVE_CENSUS"] = "1"
    if args.variant == "houselandbatch":
        flags["VICTORY_LAND_BATCH"] = "1"
    if gpu_probe:
        flags.update(VICTORY_BVH_GPU_PROBE="1", VICTORY_DXC=str(GPU_PROBE_COMPILER))
        if scene_probe:
            flags["VICTORY_BVH_NATIVE_SCENE"] = "1"
    if args.native_single_scene:
        flags["VICTORY_BVH_NATIVE_DRAW"] = "1"
    if args.native_single_scene_sync:
        flags["VICTORY_LATE_WAIT"] = "0"
    if args.native_single_scene_timing:
        flags["VICTORY_BVH_NATIVE_TIMING"] = "1"
    if args.stock_rt_size_audit:
        flags["VICTORY_BVH_STOCK_SIZE_AUDIT"] = "1"
    if args.paced_native_builds:
        flags["VICTORY_BVH_PACED_BUILDS"] = "1"
    if args.prioritized_native_builds:
        flags["VICTORY_BVH_PRIORITIZED_BUILDS"] = "1"
    if args.verify_clone_extents:
        flags["VICTORY_BVH_VERIFY_CLONE"] = "1"
    if args.range_memo:
        flags["VICTORY_RANGE_MEMO"] = "1" if args.range_memo == "on" else "0"
    if args.house_descriptor_test:
        flags["VICTORY_DYNAMIC_SLOTS"] = "458752"
    if house_present_queue:
        flags["VICTORY_PRESENT_QUEUE"] = "1"
        if args.gpu_profile:
            flags["VICTORY_PRESENT_TRACE"] = str(run / "present-queue.csv")
    if house_native_half:
        flags["VICTORY_F16_IN_F32"] = "0"
    if house_pool:
        flags.update(VICTORY_WINDOW_GROW="0" if args.house_fixed_windows else "1",
                     VICTORY_WINDOWS_POOLED="1" if args.house_fixed_windows else "0")
    if record_dir is not None:
        flags.update(VICTORY_RECORD=str(record_dir), VICTORY_RECORD_FRAMES="1")
    if args.gpu_profile:
        flags["VICTORY_CARD_METER_PIPELINES"] = "1"
    if args.variant=="diagnostics": flags.update(VICTORY_GPU_TIMING="1",VICTORY_RELAY_TIMING="1")
    submit_tuning = {}
    if args.submit_tuning:
        submit_tuning = dict(VICTORY_SUBMIT_SPLIT="1", VICTORY_LAZY_COMPARE_MB="64",
                             VICTORY_LAZY_NARROW="1", VICTORY_TABLE_SAME="1")
        if args.submit_followup:
            submit_tuning.update(VICTORY_COPY_BESIDE="1", VICTORY_STORE_BESIDE="1",
                                 VICTORY_SEND_FREE_FIRST="1", VICTORY_THIN_COALESCE="1")
        flags.update(submit_tuning)
    cmd=[str(PS),"-NoProfile","-File",str(LAB/args.variant/"scripts/play-foxhound.ps1"),"-Exe",cfg["game"],"-Build",build,"-Res","1440","-Dlss",args.dlss,"-FgType","dlss","-FrameGenX","2","-NoMenu","-More",",".join(k+"="+v for k,v in flags.items())]
    if not bench and args.fg is None:
        cmd.remove("-NoMenu")
        # Persistent play preferences start from this rig's defaults and remain editable in F1.
        prefs=home/"victory-settings.txt"
        if not prefs.exists():
            with prefs.open("x",encoding="ascii") as f:
                f.write("VICTORY_BVH_BUILDER=1\nVICTORY_MNK=1\nVICTORY_MENU_CONSOLE=series-x\nVICTORY_MENU_RES=1440\nVICTORY_MENU_DLSS=quality\nVICTORY_MENU_FRAMEGEN=2\nVICTORY_MENU_FG_TYPE=dlss\n")
        cmd[cmd.index("-More")+1]="VICTORY_LOG_FILE="+str(run/"engine.log")
    if args.test_reserve:
        cmd[cmd.index("-More")+1] += ",VICTORY_LOW_EARLY_MB=512"
        if args.fg is not None:
            # -NoMenu skips the play profile's two-worker setting during this comparison.
            cmd[cmd.index("-More")+1] += ",VICTORY_PIPELINE_WORKERS=2"
    if warming:
        cmd.append("-WarmUsed")
        cmd[cmd.index("-More")+1] += ",VICTORY_PRELOAD_JOBS=2"
    if fg: cmd.append("-FrameGen")
    meta=dict(variant=args.variant,revision=revision,build_sha256=cfg["builds"][args.variant]["sha256"],fg=fg,scene=scene,checkpoint_confirmed=confirmed,recipe="1440-quality-series-x-rt1-mnk1/static30+60/v1",seed_sha256=seed_id if bench else None,cache="empty per run" if bench else "persistent",profile=cmd,system_gpu=system_gpu,nvidia=cfg["nvidia"])
    if args.drive_input:
        meta["scripted_input"] = True
    if args.baseline:
        meta.update(dlss=args.dlss, recipe=f"1440-series-x-rt1-mnk1-reserve512-workers2/static{args.warmup}+{args.seconds}/v1",
                    cache="frozen shader and pipeline cache", cache_sha256=cache_id,
                    driver_cache="shared Windows driver cache")
    if args.full_graphics:
        meta["recipe"] += "/all-passes-upstream-cpu-tuning"
    if submit_tuning:
        meta["submit_tuning_requested"] = submit_tuning
        meta["recipe"] += "/submit-tuning-3809"
        if args.submit_followup:
            meta["recipe"] += "/submit-followup"
    if args.keep_ray_miss:
        meta["ray_miss_keep_requested"] = True
        meta["recipe"] += "/keep-ray-miss"
    if args.house_descriptor_test:
        meta["descriptor_dynamic_slots_requested"] = 458752
        meta["recipe"] += "/dynamic-descriptors-458752"
    if house_present_queue:
        meta["present_queue_requested"] = True
    if args.variant in house_rt_variants:
        meta["bvh_geometry_ready_requested"] = True
    if args.variant == "housefloat":
        meta["float_guards_requested"] = True
    if args.variant == "housebvh64":
        meta["native_bvh_input_census_requested"] = True
        meta["recipe"] += "/native-bvh-input-census"
    if gpu_probe:
        recipe = "native-bvh-scene-probe" if scene_probe else "native-bvh-gpu-probe"
        meta.update(recipe=f"1440-series-x-rt1/{recipe}", fps_measurement=False)
    if args.native_single_scene:
        meta["native_single_scene_requested"] = True
        meta["synchronous_submissions_requested"] = args.native_single_scene_sync
        meta["recipe"] += "/single-scene-native-trial"
    if args.native_single_scene_timing:
        meta["recipe"] += "/active-dispatch-timing"
    if args.stock_rt_size_audit:
        meta["recipe"] += "/stock-builder-alignment"
    if args.paced_native_builds:
        meta["recipe"] += "/paced-private-builds"
    if args.prioritized_native_builds:
        meta["recipe"] += "/copy-chain-priority"
    if args.verify_clone_extents:
        meta["recipe"] += "/clone-extent-proof"
    if args.range_memo:
        meta["range_memo"] = args.range_memo == "on"
        meta["recipe"] += f"/range-memo-{args.range_memo}"
    if house_native_half:
        meta["native_half_requested"] = True
    if house_pool:
        meta["buffer_windows_requested"] = {"grow": not args.house_fixed_windows,
                                            "shared_pool": args.house_fixed_windows}
    if args.gpu_profile:
        meta["recipe"] += "/gpu-pipeline-profiling"
    if record_dir is not None:
        meta["recipe"] += "/single-frame-capture"
    if args.prepare_quiet:
        meta["recipe"] += "/quiet-checkpoint-preparation"
    if bench:
        meta["checkpoint_profile"] = args.checkpoint
    if args.route:
        meta["recipe"] += "/" + args.route
        meta["route"] = args.route
    if cache_receipt is not None:
        meta.update(cache="offline-prepared per build", cache_preparation=cache_receipt)
    write(run/"session.json",meta)
    print("Папка результата:",run,flush=True)
    if gpu_probe:
        print("Загрузите Gone Fishing. Когда появится управление у дома, подождите 10 секунд и закройте игру. F8 не нужна.", flush=True)
    elif args.prepare_quiet:
        print("Выберите тихое место, вручную сохранитесь в новый слот и закройте игру. F8 не нужна.", flush=True)
    elif driven_bench:
        print("Ожидание отметки готовности сцены.", flush=True)
    elif args.checkpoint == "boat":
        print("Загрузите Gone Fishing и дождитесь управления у дома. Оставьте персонажа и камеру как при появлении. Нажмите F8 и дождитесь двух сигналов.", flush=True)
    elif bench:
        print("Загрузите открытый мир. Встаньте на месте и нажмите F8 в игре. После двух сигналов закройте игру.",flush=True)
    with (run/"launcher.log").open("w",encoding="utf-8") as out:
        proc=sp.Popen(cmd,cwd=LAB/args.variant,env=env,stdout=out,stderr=sp.STDOUT)
        if gpu_probe:
            code = proc.wait()
            report = gpu_probe_status(run / "engine.log")
            write(run / "exit.json", {"exit": code})
            if args.variant == "housebvhtlas":
                report["native_builds"] = sum(row["status"] == 0 and row.get("native_bytes", 0) > 0 for row in report["samples"])
            write(run / "gpu-probe.json", report)
            if scene_probe:
                scenes = report.get("scenes", [])
                complete = sum(scene["complete"] for scene in scenes)
                print(f"Проверено сцен: {len(scenes)}. Полностью подтверждено: {complete}.", flush=True)
            else:
                print(f"Проверка GPU: {report['passed']} успешных из {len(report['samples'])}, пропущено {report['skipped']}.", flush=True)
            if "native_builds" in report:
                print(f"Подтверждено аппаратных построений: {report['native_builds']}.", flush=True)
            if code:
                raise RuntimeError("Ошибка запуска. Журнал: " + str(run / "launcher.log"))
            return
        if args.prepare_quiet:
            code = proc.wait()
            write(run / "exit.json", {"exit": code})
            if code:
                raise RuntimeError("Ошибка запуска. Журнал: " + str(run / "launcher.log"))
            after = checkpoint.manifest(data / "7952987A")
            changed = checkpoint.changed_save_slots(before_quiet, after)
            write(run / "quiet-stage.json", {"saved": bool(changed), "slots": changed,
                                             "sha256": checkpoint.fingerprint(after)})
            if not changed:
                raise ValueError("Запись игрового слота не обнаружена. Сохранитесь вручную в мире.")
            print("Сохранение записано в копию профиля. Городской профиль сохранён.", flush=True)
            return
        if not bench:
            print("Подготовка графики. Дождитесь сообщения о завершении." if warming else "F1 — настройки. После выхода здесь появится результат.",flush=True)
            code=proc.wait()
            write(run/"exit.json",{"exit":code})
            if code: raise RuntimeError("Ошибка запуска. Журнал: "+str(run/"launcher.log"))
            if warming: print("Подготовка завершена.",flush=True)
            return
        deadline=time.monotonic()+1800
        window=None
        marked=None
        samples=[]
        while proc.poll() is None and time.monotonic()<deadline:
            active=foreground(binary)
            scene_ready = auto and (run/"scene-ready").is_file()
            if active and (scene_ready or (not driven_bench and ct.windll.user32.GetAsyncKeyState(0x77)&0x8000)):
                # The script launcher starts cmd, which owns the actual game host.
                owner_script=f"$p={active[0]}; for($i=0;$i -lt 6 -and $p;$i++){{if($p -eq {proc.pid}){{exit 0}}; $p=(Get-CimInstance Win32_Process -Filter ('ProcessId='+$p)).ParentProcessId}}; exit 1"
                if sp.run([PS,"-NoProfile","-Command",owner_script],creationflags=sp.CREATE_NO_WINDOW).returncode:
                    continue
                marked=active
                break
            time.sleep(.08)
        if record_dir is not None:
            frame = {"recorded": False, "issue": "Сцена не подтверждена."}
            if marked:
                winsound.MessageBeep()
                print("30 секунд прогрева, затем запись кадра. Игра может ненадолго замереть.", flush=True)
                until = time.monotonic() + 30
                while time.monotonic() < until and proc.poll() is None:
                    time.sleep(.15)
                if proc.poll() is None:
                    frame = record_frame(record_dir, proc)
            write(run / "recording.json", frame)
            winsound.Beep(660,160); winsound.Beep(880,200)
            print("Кадр записан. Закройте игру." if frame["recorded"] else "Запись прервалась. Закройте игру.",flush=True)
            code = proc.wait()
            write(run / "exit.json", {"exit": code})
            if not frame["recorded"] or code:
                raise ValueError("Проверьте запись в " + str(run))
            return
        if marked:
            ready=time.time()
            start=ready+args.warmup
            finish=start+args.seconds
            window=[start,finish]
            write(run/"window.json",window)
            winsound.MessageBeep()
            while time.time()<start and proc.poll() is None: time.sleep(.15)
            if proc.poll() is None:
                if args.route:
                    started = time.time()
                    with (run/"input.txt").open("a", encoding="ascii") as moves:
                        moves.writelines(f"{key} {hold:g} {after:g}\n" for key, hold, after in HOUSE_WALK_KEYS)
                    write(run/"route.json", {"id": args.route, "sent_unix_seconds": started, "keys": HOUSE_WALK_KEYS})
                pm=LAB/"tools/PresentMon-2.6.0-x64.exe"
                sensor_task=[PS,"-NoProfile","-File",Path(__file__).with_name("sensors.ps1"),
                             "-Target",str(marked[0]),"-OutputFile",run/"sensors.csv","-Seconds",str(args.seconds)]
                if args.baseline:
                    sensor_task += ["-ThreadsFile", run/"threads.csv"]
                with (run/"tools.log").open("w") as log:
                    for task in ([pm,"--process_id",str(marked[0]),"--v2_metrics","--track_frame_type","--timed",str(args.seconds),"--terminate_after_timed","--session_name","Victory-"+run.name,"--output_file",str(run/"presentmon.csv"),"--no_console_stats"],sensor_task):
                        samples.append(sp.Popen(task,stdout=log,stderr=log,creationflags=sp.CREATE_NO_WINDOW))
                    while time.time()<finish+3 and proc.poll() is None: time.sleep(.2)
                    for p in samples:
                        try: p.wait(timeout=10)
                        except sp.TimeoutExpired: p.terminate(); p.wait()
                try:
                    capture=analyze(run,window,fg,args.dlss)
                except (OSError,ValueError,KeyError,StopIteration) as error:
                    capture={"issues":[str(error)]}
                write(run/"capture.json",capture)
                winsound.Beep(660,160); winsound.Beep(880,200)
                print("Замер завершён. Закройте игру обычным способом.",flush=True)
                if auto and not args.drive_input and foreground(binary)==marked:
                    ct.windll.user32.PostMessageW(wt.HWND(marked[1]),0x10,0,0)
        elif proc.poll() is None:
            print("Истекло время ожидания сцены. Закройте игру.",flush=True)
        code=proc.wait()
    write(run/"exit.json", {"exit": code})
    result=dict(exit=code,accepted=False,issues=[])
    try:
        if not window: raise ValueError("Сцена не подтверждена")
        result.update(analyze(run,window,fg,args.dlss))
        if args.route:
            result["route"] = args.route
            if not (run/"route.json").is_file():
                result["issues"].append("Команды маршрута не отправлены")
        if args.house_descriptor_test:
            heap = result["descriptor_heap"] or {}
            if heap.get("dynamic_slots") != meta["descriptor_dynamic_slots_requested"]:
                result["issues"].append("Размер временной таблицы графики не подтверждён журналом")
            if result["descriptor_overflow_highest_slot"] is not None:
                result["issues"].append("Игра обратилась к слотам за пределами таблицы графики")
            if result["descriptor_binds_dropped_reported"] != 0:
                result["issues"].append("Журнал не подтвердил отсутствие пропусков из-за таблицы графики")
        if house_native_half and result["host_native16_supported"] is not True:
            result["issues"].append("Журнал не подтвердил поддержку нативных 16-битных операций видеокартой")
        if house_present_queue and (not result["present_queue_ready"] or result["present_queue_errors"]):
            result["issues"].append("Журнал не подтвердил работу отдельной очереди вывода без ошибок")
        if args.variant == "housebvh64":
            coverage = native_bvh_input_coverage(run / "engine.log")
            result["native_bvh_input_coverage"] = coverage
            if not coverage:
                result["issues"].append("Журнал не записал ни одного отчёта о геометрии BVH")
        if result.get("displayed_fps") is None and not fg:
            result["display_note"]="Off: no independent display measurement. See tools.log for ETW permissions."
        if code: result["issues"].append("Игра завершилась с ошибкой")
        if not (run/"sensors.csv").is_file(): result["issues"].append("Нет показаний датчиков")
        if args.baseline:
            thread_file = run/"threads.csv"
            if not thread_file.is_file() or thread_file.stat().st_size == 0:
                result["issues"].append("Нет замеров потоков ЦП")
        if driven_bench and (not (run/"scene-verified").is_file() or (run/"scene-disqualified.json").is_file()):
            result["issues"].append("Обычная игровая камера на всём отрезке не подтверждена")
        result["accepted"]=not result["issues"]
    except (OSError,ValueError,KeyError,StopIteration) as error: result["issues"].append(str(error))
    result["cache_after"] = {"files":0,"bytes":0}
    cache_root=(run/"home/cache")
    if cache_root.exists() and cache_root.resolve()==cache_root and run.resolve().parent==LAB/"results":
        for item in cache_root.rglob("*"):
            if item.is_file():
                result["cache_after"]["files"]+=1
                result["cache_after"]["bytes"]+=item.stat().st_size
        # Keep the recipes needed to investigate pipeline failures offline.
        keep_cache = args.gpu_profile or (args.prepared_cache and
                     (not result["accepted"] or result.get("host_pipeline_failures", 0) > 0
                      or result.get("pipeline_compile_deferrals_at_least", 0) > 0))
        removable = not keep_cache and code==0 and not any(p.is_symlink() or p.is_junction() for p in cache_root.rglob("*"))
    else:
        removable = False
    write(run/"summary.json",result)
    if removable:
        try:
            shutil.rmtree(cache_root)
        except OSError as error:
            print("Замер сохранён. Очистка кэша: "+str(error), file=sys.stderr)
    print(json.dumps(result,ensure_ascii=False,indent=2))
    if not result["accepted"]: raise ValueError("Прогон требует проверки: "+str(run))
if __name__=="__main__":
    try:
        STATE.mkdir(exist_ok=True)
        if sys.argv[1:2]==["check"]:
            main()
        else:
            with (STATE/"session.lock").open("a+b") as lock:
                lock.seek(0)
                try: msvcrt.locking(lock.fileno(),msvcrt.LK_NBLCK,1)
                except OSError as exc: raise RuntimeError("Уже открыта игра или идёт работа с сохранениями.") from exc
                main()
    except (OSError,ValueError,RuntimeError,sp.SubprocessError) as error:
        print("Остановлено:",error,file=sys.stderr)
        sys.exit(1)
