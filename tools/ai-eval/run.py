import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime

from cases import cases, GROUPS

ROOT = Path(__file__).resolve().parents[2]
MODULE = "provider_runtime::contract_tests::eud_eval::"
DEFAULT_MODEL = "gpt-6.3-astra"


def environment(model, needs_runtime):
    local = Path(os.environ["LOCALAPPDATA"]) / "eud-agent"
    config = json.loads((Path(os.environ["APPDATA"]) / "eud-agent/config.json").read_bytes())
    env = os.environ.copy()
    env.setdefault("EUD_MAPTEST_LOCAL_BASE", os.environ["LOCALAPPDATA"])
    env.update(EUD_AGENT_EUDDRAFT=config["euddraft_path"],
               EUD_EVAL_GAME=env.get("STARCRAFT_PATH") or config.get("starcraft_path") or
               r"C:\Program Files (x86)\StarCraft")
    if needs_runtime:
        installs = (Path(env["EUD_MAPTEST_LOCAL_BASE"]) / "eud-agent/maptest").glob("*/.maptest-install.json")
        if not any(installs):
            raise SystemExit("앱의 설정 → 컴파일에서 맵 실행 테스트를 켜고 설치가 끝난 뒤 다시 실행하세요.")
    if model:
        auth = local / "providers/codex/home/auth.json"
        cli = env.get("EUD_CODEX_LIVE_EXECUTABLE") or config["providers"]["codex"].get("executableOverride")
        if not cli:
            shim = Path(shutil.which("codex.cmd") or "codex.cmd").resolve()
            dist = shim.parent / "node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor"
            cli = next(dist.glob("*/bin/codex.exe"), None) or shutil.which("codex.exe")
        if not cli or not Path(cli).is_file() or not auth.is_file():
            raise SystemExit("Codex 실행 파일 또는 eud-agent 앱의 로그인 정보를 찾지 못했습니다.")
        env.update(EUD_CODEX_LIVE_AUTH_JSON=str(auth), EUD_CODEX_LIVE_MODEL=model,
                   EUD_CODEX_LIVE_EXECUTABLE=str(cli))
        for key in ("CODEX_HOME", "OPENAI_API_KEY", "CODEX_API_KEY", "OPENAI_BASE_URL"):
            env.pop(key, None)
    return env


def binary():
    result = subprocess.run(["cargo", "test", "-p", "eud-agent", "--lib", "--no-run",
                             "--message-format=json-render-diagnostics", "-j", "4"],
                            cwd=ROOT, stdout=subprocess.PIPE, check=True)
    return next(obj["executable"] for obj in map(json.loads, result.stdout.splitlines())
                if obj.get("executable") and obj["target"]["name"] == "eud_agent_lib")


def execute(exe, selected, model, inventory=False):
    env = environment(model, any(c["script"] for c in selected))
    with tempfile.TemporaryDirectory(prefix="eud-eval-") as tmp:
        work = Path(tmp)
        env.update(EUD_EVAL_DIR=tmp, EUD_EVAL_MODE="codex" if model else "reference")
        env.pop("STARCRAFT_PATH", None)
        (work / "cases.json").write_text(json.dumps(selected), encoding="utf-8")
        selector = MODULE + ("codex::check_model" if inventory else "evaluate_suite")
        result = subprocess.run([exe, "--ignored", "--exact", selector, "--nocapture"],
                                env=env, cwd=ROOT / "src-tauri", stdout=subprocess.PIPE if inventory else None,
                                timeout=600 + 120 * len(selected), check=True)
        if inventory:
            if b"1 passed" not in result.stdout:
                raise RuntimeError("모델 확인 테스트가 실행되지 않았습니다.")
            print(f"Codex model/list 확인 완료 · {model}")
            return []
        rows = [json.loads(line) for line in (work / "results.jsonl").read_bytes().splitlines()]
        if [r["id"] for r in rows] != [c["id"] for c in selected]:
            raise RuntimeError("선택한 과제와 결과가 다릅니다.")
        return rows


def main():
    parser = argparse.ArgumentParser(description="EUD 에이전트 과제 평가")
    parser.add_argument("--model", default=DEFAULT_MODEL)
    parser.add_argument("--compare", type=Path, help="같은 과제를 실행한 이전 실전 JSON")
    option = parser.add_mutually_exclusive_group()
    option.add_argument("--check-model", action="store_true")
    option.add_argument("--live", metavar="CASE_ID", help="Codex 한 과제만 실전 실행")
    option.add_argument("--only", metavar="CASE_ID", help="오프라인 단건 검사")
    option.add_argument("--list", action="store_true")
    parser.add_argument("--output", type=Path, default=ROOT / "target/ai-eval")
    args = parser.parse_args()
    suite = cases()
    if args.list:
        for row in suite:
            print(row["id"], row["prompt"])
        return
    key = args.live or args.only
    selected = [r for r in suite if not key or r["id"] == key]
    if not selected or (key and len(selected) != 1):
        parser.error("과제 ID를 확인하세요. --list")
    if args.check_model:
        execute(binary(), [], args.model, inventory=True)
        return
    from report import save
    fingerprint = hashlib.sha256(json.dumps(suite, sort_keys=True).encode()).hexdigest()
    output = args.output.resolve()
    reference = output / "reference.json"
    previous = {}
    if args.compare and not args.live:
        parser.error("--compare는 --live와 함께 사용하세요.")
    baseline = None
    if args.live:
        if not reference.exists():
            parser.error("먼저 옵션 없이 30개 오프라인 과제를 검증하세요.")
        prev = json.loads(reference.read_bytes())
        if prev["suite"] != fingerprint or [r["id"] for r in prev["cases"]] != [r["id"] for r in suite] or not all(
                r["reference"]["status"] == "passed" for r in prev["cases"]):
            parser.error("현재 과제와 일치하는 오프라인 통과 기록이 필요합니다.")
        previous = {r["id"]: r["reference"] for r in prev["cases"]}
        if args.compare:
            prior = json.loads(args.compare.read_bytes())
            match = next((c["live"] for c in prior["cases"] if c["id"] == key), None)
            if prior["suite"] != fingerprint or not match or match["status"] == "not_run":
                parser.error("비교할 과제 버전이나 실전 결과가 일치하지 않습니다.")
            baseline = {"model": prior["model"], "date": prior["date"], "id": key, "result": match}
    stamp = datetime.now().astimezone()
    model = args.model if args.live else None
    results = execute(binary(), selected, model)
    index = {r["id"]: r for r in results}
    report = {"schema": 1, "suite": fingerprint, "date": stamp.isoformat(timespec="seconds"),
              "model": model, "mode": "codex" if model else "reference", "cases": [],
              "baseline": baseline, "referenceDate": prev["date"] if model else stamp.isoformat(timespec="seconds")}
    empty = {"status": "not_run"}
    for case in suite:
        cid = case["id"]
        report["cases"].append({"id": cid, "group": GROUPS[cid.split("-")[0]], "prompt": case["prompt"],
            "reference": previous[cid] if model else index.get(cid, empty),
            "live": index.get(cid, empty) if model else empty})
    name = "reference" if not key else f"{'live' if model else 'check'}-{key}-{stamp:%Y%m%d-%H%M%S}"
    save(output, name, report)
    if not all(r["status"] == "passed" for r in results):
        sys.exit(1)


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, subprocess.SubprocessError, ValueError) as error:
        sys.exit(f"평가 중단 · {error}")
