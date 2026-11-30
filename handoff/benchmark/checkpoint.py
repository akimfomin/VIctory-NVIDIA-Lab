"""Keep a content-addressed snapshot of an operator-confirmed free-roam save."""
from pathlib import Path
import argparse
import hashlib
import json
import msvcrt
import shutil
import uuid

PROFILES = ("active", "quiet", "boat")

def marker(state, profile):
    if profile not in PROFILES:
        raise ValueError("Unknown checkpoint profile")
    return state / "checkpoints" / (profile + ".json")

def manifest(root):
    values={}
    for folder in ("saves","storage"):
        for p in sorted((root/folder).rglob("*")):
            if p.is_symlink() or p.is_junction(): raise ValueError("Linked save input")
            if p.is_file():
                with p.open("rb") as f: values[p.relative_to(root).as_posix()]=hashlib.file_digest(f,"sha256").hexdigest()
    if not any(k.startswith("saves/") and k.endswith("/manifest") for k in values): raise ValueError("No save containers")
    return values

def fingerprint(items):
    return hashlib.sha256(json.dumps(items,sort_keys=True).encode()).hexdigest()

def changed_save_slots(before, after):
    slots = set()
    for name, digest in after.items():
        parts = Path(name).parts
        if len(parts) >= 6 and parts[0] == "saves" and parts[-3].startswith("SARC"):
            if before.get(name) != digest:
                slots.add(parts[-3].split("~", 1)[0])
    return sorted(slots)

def freeze(state, scene, *, source=None, profile="active", expected=None):
    active = marker(state, profile)
    src = source if source is not None else state / "play/data/7952987A"
    items=manifest(src)
    key = fingerprint(items)
    if expected is not None and key != expected:
        raise ValueError("Quiet save changed since the setup run")
    seeds=state/"checkpoints";seeds.mkdir(exist_ok=True)
    folder=seeds/key
    if not folder.exists():
        tmp=seeds/uuid.uuid4().hex
        tmp.mkdir()
        for path in items:
            dest=tmp/path;dest.parent.mkdir(parents=True,exist_ok=True);shutil.copyfile(src/path,dest)
        if manifest(tmp)!=items or manifest(src)!=items: raise ValueError("Save changed during snapshot")
        tmp.rename(folder)
    if manifest(folder)!=items: raise ValueError("Checkpoint has changed")
    new=seeds/(uuid.uuid4().hex+".json")
    new.write_text(json.dumps(dict(scene=scene,sha256=key),ensure_ascii=False),encoding="utf-8")
    new.replace(active)
    return key

def load(state, to, profile="active"):
    info=json.loads(marker(state, profile).read_text(encoding="utf-8"))
    root=state/"checkpoints"/info["sha256"]
    if root.resolve().parent!=(state/"checkpoints").resolve(): raise ValueError("Invalid checkpoint")
    dest=to/"7952987A"
    shutil.copytree(root,dest)
    key = fingerprint(manifest(dest))
    if key!=info["sha256"]: raise ValueError("Copied checkpoint changed")
    return info

def freeze_quiet(state, run, scene):
    run = run.resolve(strict=True)
    if run.parent != (state.parent / "results").resolve():
        raise ValueError("Select a quiet-scene run from the results folder")
    receipt = json.loads((run / "quiet-stage.json").read_text(encoding="utf-8"))
    if not receipt["saved"]:
        raise ValueError("The quiet-scene run did not record a save")
    source = run / "home/data/7952987A"
    if not source.resolve().is_relative_to(run):
        raise ValueError("Quiet save points outside the run")
    return freeze(state, scene, source=source, profile="quiet", expected=receipt["sha256"])

if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--confirmed-free-roam",required=True,help="Name the slot, mission, landmark and camera direction")
    parser.add_argument("--from-quiet-run", type=Path, help="Freeze a confirmed save from the quiet-scene setup run")
    args=parser.parse_args()
    state=Path(__file__).resolve().parents[1]/"state"
    with (state/"session.lock").open("a+b") as lock:
        lock.seek(0);msvcrt.locking(lock.fileno(),msvcrt.LK_NBLCK,1)
        if args.from_quiet_run:
            print(freeze_quiet(state, args.from_quiet_run, args.confirmed_free_roam))
        else:
            print(freeze(state,args.confirmed_free_roam))
