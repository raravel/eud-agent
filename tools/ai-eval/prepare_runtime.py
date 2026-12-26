import hashlib
import json
import shutil
from pathlib import Path

BUNDLE = "sc4j-0.1.9+scr-v0.1.10-eud.4"
ENGINE = "b630981225b892014041acd61b52ed2f08557aab3a369c9a889b422dba40578e"
JARS = {
    "scr.jar": "0e820a1a0be7cea5d5dae9d016b0417da5bbefce68f333cde7f23a235f4e616a",
    "eud-runner.jar": "9a04b051d4dfc3ed5cfbdefff35ce2752c0941254fa79ab41ecfc11e3879c673",
    "scr-enhanced-script.jar": "002ccc73d23d882236d81e373550155e78e3cccf6de75df28baea5e484b92c6a",
    "rhino-1.8.1.jar": "98a06d42bdd69da15bf9c2a7812b4cfe648ca9e64fe8baaeb502a32b0ed2c8ac",
}


def prepare(base: Path, installed: Path, runner: Path):
    target = base / "eud-agent" / "maptest" / BUNDLE
    if (target / ".maptest-install.json").is_file():
        return
    for marker in installed.glob("sc4j-*/.maptest-install.json"):
        info = json.loads(marker.read_bytes())
        if info["engineSha256"] != ENGINE:
            continue
        jars = {name: marker.parent / name for name in JARS}
        if hashlib.sha256(jars["eud-runner.jar"].read_bytes()).hexdigest() != JARS["eud-runner.jar"]:
            jars["eud-runner.jar"] = runner
        if not all(p.is_file() and hashlib.sha256(p.read_bytes()).hexdigest() == JARS[n]
                   for n, p in jars.items()):
            continue
        target.mkdir(parents=True, exist_ok=True)
        shutil.copytree(marker.parent / "engine", target / "engine", dirs_exist_ok=True)
        for name, path in jars.items():
            shutil.copyfile(path, target / name)
        info["bundle"] = BUNDLE
        info["jarSha256"] = list(JARS.values())
        for entry in info["files"]:
            if entry["path"] in jars:
                entry["bytes"] = jars[entry["path"]].stat().st_size
        (target / marker.name).write_text(json.dumps(info), encoding="utf-8")
        return
    raise SystemExit("SC4J 평가 번들이 필요합니다. tools/ai-eval/README.md를 확인하세요.")
