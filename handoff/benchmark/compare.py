"""Compare accepted runs of a confirmed benchmark scene."""
import argparse
import json
from pathlib import Path
from measure import analyze

MIN_FRAMES_PER_LOAD = 15
SCENE_KEYS = ("fg", "dlss", "seed_sha256", "scene", "system_gpu", "nvidia")

def read(folder,name):
    return json.loads((Path(folder)/name).read_text(encoding="utf-8"))
def compare(paths):
    if len(paths)!=4: raise ValueError("Укажите четыре папки в порядке A/B/B/A")
    rows=[(read(p,"session.json"),read(p,"summary.json")) for p in paths]
    if len(set(Path(p).resolve() for p in paths))!=4: raise ValueError("Повтор папки")
    if not all(s.get("accepted") and m.get("checkpoint_confirmed") for m,s in rows):
        raise ValueError("Нужны принятые прогоны из подтверждённого сохранения")
    a,b,c,d=[m["build_sha256"] for m,_ in rows]
    if a!=d or b!=c or a==b: raise ValueError("Ожидается порядок сборок A/B/B/A")
    for key in ("fg","dlss","seed_sha256","scene","cache","cache_sha256","system_gpu","nvidia","recipe"):
        if any(row[0].get(key)!=rows[0][0].get(key) for row in rows): raise ValueError("Разные условия: "+key)
    for name in ("average_fps","median_fps","low_1pct_fps","p95_ms","p99_ms","longest_ms"):
        values=[s["rendered"][name] for _,s in rows]
        base=(values[0]+values[3])/2; candidate=(values[1]+values[2])/2
        print(f"{name:16} A {base:.2f}   B {candidate:.2f}   {(candidate/base-1)*100:+.1f}%")
def benchmark_recipe(meta):
    recipe = meta["recipe"]
    if slots := meta.get("descriptor_dynamic_slots_requested"):
        return recipe.removesuffix(f"/dynamic-descriptors-{slots}")
    return recipe


def comparable_loads(left, right):
    """Return common draw groups and overlap of their frame distributions."""
    size = left["draw_bucket_size"]
    if size != right["draw_bucket_size"]:
        raise ValueError("Разные интервалы группировки команд отрисовки")
    buckets_left = {bucket["draws_from"]: bucket for bucket in left["buckets"]}
    buckets_right = {bucket["draws_from"]: bucket for bucket in right["buckets"]}
    frames_left = sum(bucket["frames"] for bucket in buckets_left.values())
    frames_right = sum(bucket["frames"] for bucket in buckets_right.values())
    if not frames_left or not frames_right:
        raise ValueError("Нет кадров для сравнения нагрузки")
    rows = []
    overlap = 0.0
    for low in sorted(buckets_left.keys() & buckets_right.keys()):
        a, b = buckets_left[low], buckets_right[low]
        overlap += min(a["frames"] / frames_left, b["frames"] / frames_right)
        if min(a["frames"], b["frames"]) >= MIN_FRAMES_PER_LOAD:
            rows.append((low, low + size - 1, a, b))
    return rows, min(overlap, 1.0)


def reflection_profile(meta, *, keep):
    """Remove per-run log paths and verify the reflection switch before comparing launch arguments."""
    profile = list(meta["profile"])
    more = profile.index("-More") + 1
    flags = profile[more].split(",")
    reflection = [flag for flag in flags if flag.startswith("VICTORY_RAYMISS_KEEP=")]
    expected = ["VICTORY_RAYMISS_KEEP=1"] if keep else []
    if reflection != expected:
        raise ValueError("Параметр прохода отражений не совпадает с профилем замера")
    run_flags = ("VICTORY_LOG_FILE=", "VICTORY_BENCH_CSV=", "VICTORY_RAYMISS_KEEP=")
    profile[more] = ",".join(flag for flag in flags if not flag.startswith(run_flags))
    return profile


def check_reflection_pair(base, candidate):
    if base.get("ray_miss_keep_requested") or candidate.get("ray_miss_keep_requested") is not True:
        raise ValueError("Сначала укажите замер №29, затем №34 с проходом отражений")
    for key in ("build_sha256", "revision", "cache_sha256", "descriptor_dynamic_slots_requested", "checkpoint_profile"):
        if not base.get(key) or base[key] != candidate.get(key):
            raise ValueError("Разные или неизвестные условия: " + key)
    if benchmark_recipe(candidate) != benchmark_recipe(base) + "/keep-ray-miss":
        raise ValueError("Совпасть должны все настройки замера, кроме прохода отражений")
    if reflection_profile(base, keep=False) != reflection_profile(candidate, keep=True):
        raise ValueError("Команды запуска различаются кроме прохода отражений и путей журналов")


def compare_scene(paths, *, reflection_check=False):
    if len(paths) != 2 or Path(paths[0]).resolve() == Path(paths[1]).resolve():
        raise ValueError("Нужны две разные папки замера")
    runs = [(Path(path), read(path, "session.json"), read(path, "summary.json")) for path in paths]
    _, base, _ = runs[0]
    _, candidate, _ = runs[1]
    if not all(meta.get("checkpoint_confirmed") and result.get("accepted") for _, meta, result in runs):
        raise ValueError("Нужны принятые замеры из подтверждённого сохранения")
    for key in SCENE_KEYS:
        if key not in base or key not in candidate or base[key] != candidate[key]:
            raise ValueError("Разные или неизвестные условия: " + key)
    if not base["seed_sha256"]:
        raise ValueError("Неизвестна контрольная сумма сохранения")
    if reflection_check:
        check_reflection_pair(base, candidate)
    elif benchmark_recipe(base) != benchmark_recipe(candidate):
        raise ValueError("Разные профили замера")
    loads = []
    captures = []
    for folder, meta, result in runs:
        capture = result
        checks = capture.get("graphics_warnings", {})
        has_graphics_report = "shader_memory_pages_reported" in checks and "ray_miss_pass_skipped_logged" in checks
        log_inputs = ("engine.log", "window.json", "frames.csv", "launcher.log")
        needs_log = (
            not has_graphics_report
            or capture.get("scene_timeline") is None
            or "card_step_planning_ms" not in capture.get("diagnostics", {})
        )
        if capture.get("scene_load") is None or (
            needs_log and all((folder / name).is_file() for name in log_inputs)
        ):
            capture = analyze(folder, read(folder, "window.json"), meta["fg"], meta["dlss"],
                              write_diagnostics=False)
        if capture["scene_load"] is None:
            raise ValueError("Нет кадров: " + str(folder))
        loads.append(capture["scene_load"])
        captures.append(capture)
    common, overlap = comparable_loads(*loads)
    print(f"Сцена — {base['scene']}")
    if reflection_check:
        print("Сравнение стоимости прохода неба в отражениях.")
        for key, label in (("average_fps", "Средние FPS"), ("p50_ms", "Медиана кадра, мс"),
                           ("p99_ms", "99-й процентиль кадра, мс"), ("over_100ms", "Кадров дольше 100 мс")):
            values = [summary["rendered"][key] for _, _, summary in runs]
            print(f"{label}: {values[0]:.2f} -> {values[1]:.2f}")
        if not captures[0].get("graphics_warnings", {}).get("ray_miss_pass_skipped_logged"):
            print("В базовом журнале нет подтверждения пропуска прохода отражений.")
        restored_warning = captures[1].get("graphics_warnings", {}).get("ray_miss_pass_skipped_logged")
        if restored_warning is False:
            print("В журнале №34 пропуск прохода не зарегистрирован. Картинку проверяем отдельно.")
        elif restored_warning is None:
            print("В журнале №34 нет доступных данных для проверки пропуска.")
    for index, ((folder, meta, summary), load, capture) in enumerate(zip(runs, loads, captures), 1):
        fps = summary["rendered"]["average_fps"]
        print(f"{index}. {folder.name}, {meta['revision'][:8]} — {fps:.2f} FPS")
        if heap := capture.get("descriptor_heap"):
            print(f"   Временных слотов графических таблиц: {heap['dynamic_slots']}")
        if (drops := capture.get("descriptor_binds_dropped_reported")) is not None:
            print(f"   Пропусков из-за временных графических таблиц: {drops}")
        warnings = capture.get("graphics_warnings", {})
        if warnings.get("ray_miss_pass_skipped_logged"):
            print("   В журнале отмечен пропуск прохода неба в отражениях.")
        if (pages := warnings.get("shader_memory_pages_reported")) is not None:
            reports = warnings["shader_memory_miss_reports"]
            print(f"   Страниц GPU без копии по предупреждениям: {pages} ({reports} отчётов)")
        diagnostics = capture.get("diagnostics", {})
        if planning := diagnostics.get("card_step_planning_ms"):
            print(f"   Планирование операций перед отправкой на GPU: {planning['median']:.2f} мс")
        memory_rate = diagnostics.get("shader_pages_without_copy_per_frame")
        if memory_rate:
            print(f"   Без копии на кадр: {memory_rate['median']:.2f} по {memory_rate['samples']} сводкам")
        print(f"   Команд на кадр: медиана {load['draws_p50']:.0f}, 90-й процентиль {load['draws_p90']}")
        if timeline := capture.get("scene_timeline"):
            blocks = ", ".join(f"{row['seconds_from']:g}–{row['seconds_to']:g}: {row['fps']:.1f}"
                               for row in timeline)
            print(f"   FPS по 5 секундам: {blocks}")
    if not base.get("cache_sha256") or base.get("cache_sha256") != candidate.get("cache_sha256"):
        print("Снимки кэша различаются или не подтверждены.")
    print(f"Совпадение распределения команд по группам — {overlap:.0%}.")
    print(f"Сопоставимые группы с {MIN_FRAMES_PER_LOAD} или более кадрами в каждом замере")
    for low, high, a, b in common:
        print(f"  {low}–{high} команд: {a['p50_ms']:.1f} -> {b['p50_ms']:.1f} мс "
              f"({a['frames']} и {b['frames']} кадров)")
    if not common:
        print("  Недостаточно кадров в общих группах.")
    print("Число команд не отражает их состав. Страницы без копии могут повторяться в отчётах.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--scene-load", action="store_true", help="Compare two runs by draw count")
    mode.add_argument("--reflection-check", action="store_true", help="Compare No. 29 and No. 34 with only the reflection switch different")
    parser.add_argument("paths", nargs="+")
    args = parser.parse_args()
    try:
        if args.scene_load or args.reflection_check:
            compare_scene(args.paths, reflection_check=args.reflection_check)
        else:
            compare(args.paths)
    except (OSError, ValueError, KeyError, StopIteration) as error:
        parser.exit(1, f"{error}\n")
