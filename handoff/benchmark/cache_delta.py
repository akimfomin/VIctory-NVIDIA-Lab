"""Keep benchmark-generated cache changes and a recipe for identical seed files."""

import argparse
import json
import shutil
from pathlib import Path

from launch import LAB, STATE, digest, write


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def regular_under(root, name):
    path = root / name
    if not path.is_file() or path.resolve() != path or not path.is_relative_to(root):
        return None
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path)
    parser.add_argument("prepared", type=Path)
    parser.add_argument("--apply", action="store_true")
    parser.add_argument("--restore", action="store_true")
    args = parser.parse_args()

    run = args.run.absolute()
    prepared = args.prepared.absolute()
    if run.parent != LAB / "results" or run.resolve() != run:
        parser.error("The run must be an ordinary directory directly under results")
    if prepared.parent != STATE or not prepared.name.endswith("-prepared") or prepared.resolve() != prepared:
        parser.error("The seed must be an ordinary prepared cache directly under state")
    if read(run / "exit.json").get("exit") != 0:
        parser.error("The benchmark must have exited successfully")
    cache = run / "home" / "cache"
    if not cache.is_dir() or cache.resolve() != cache:
        parser.error("The run must have an ordinary cache directory")
    manifest = prepared / "manifest.json"
    identity = digest(manifest)
    session = read(run / "session.json")
    if not session.get("cache_preparation") or session.get("cache_sha256") != identity:
        parser.error("The source manifest does not match the run")
    originals = read(manifest)
    recipe = run / "cache-delta.json"
    if args.restore:
        receipt = read(recipe)
        if receipt["seed_manifest_sha256"] != identity:
            parser.error("The recipe belongs to another seed manifest")
        for name, sha in receipt["unchanged"].items():
            source = regular_under(prepared, name)
            destination = cache / name
            if source is None or originals.get(name) != sha or digest(source) != sha:
                raise ValueError(f"Changed seed file: {name}")
            if destination.resolve() != destination or not destination.is_relative_to(cache):
                raise ValueError(f"Unsafe destination: {name}")
            if destination.exists():
                if digest(destination) != sha:
                    raise ValueError(f"Unexpected cache file: {name}")
            elif args.apply:
                destination.parent.mkdir(parents=True, exist_ok=True)
                staged = destination.with_name(destination.name + ".restore")
                if staged.exists() or staged.is_symlink():
                    raise ValueError(f"Temporary file already exists: {name}")
                try:
                    shutil.copy2(source, staged)
                    if digest(staged) != sha:
                        raise ValueError(f"Restored file does not match: {name}")
                    staged.replace(destination)
                finally:
                    staged.unlink(missing_ok=True)
        print(f"Verified cache restore entries: {len(receipt['unchanged'])}")
        return

    if recipe.exists():
        parser.error("This run already has a cache recipe")
    unchanged = {}
    bytes_saved = 0
    for name, sha in originals.items():
        source = regular_under(prepared, name)
        destination = regular_under(cache, name)
        if source is None or destination is None or source.stat().st_size != destination.stat().st_size:
            continue
        if digest(destination) == digest(source) == sha:
            unchanged[name] = sha
            bytes_saved += destination.stat().st_size
    if args.apply and unchanged:
        receipt = {"seed_manifest_sha256": identity, "seed": prepared.name, "unchanged": unchanged}
        staged = recipe.with_suffix(".pending")
        write(staged, receipt)
        staged.replace(recipe)
        for name in unchanged:
            destination = regular_under(cache, name)
            if destination is not None and digest(destination) == unchanged[name]:
                destination.unlink()
    print(f"{run.name}: {len(unchanged)} identical files, {bytes_saved / 2**20:.1f} MiB")


if __name__ == "__main__":
    main()
