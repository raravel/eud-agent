"""Stage reviewable SC4J tests outside the input project. No sources are overwritten."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import textwrap

LINES = r'game.messages.getLines().map(line => line.replace(/[\x00-\x1f\x7f-\x9f]/g, ""))'


def key(name):
    if re.fullmatch("[A-Z]", name):
        return "Key" + name
    if re.fullmatch("[0-9]", name):
        return "Digit" + name
    if re.fullmatch("F([1-9]|1[0-2])", name):
        return name
    keys = {"SPACE": "Space", "ENTER": "Enter", "ESC": "Escape", "ESCAPE": "Escape",
            "SHIFT": "ShiftLeft", "CTRL": "ControlLeft", "ALT": "AltLeft", "TAB": "Tab"}
    keys.update({d.upper(): "Arrow" + d for d in ("Left", "Right", "Up", "Down")})
    if name not in keys:
        raise ValueError("unknown key " + name)
    return keys[name]


def mtest(line):
    if match := re.fullmatch(r"view\s+(\d+),(\d+)", line):
        return f"view.centerOn({int(match[1])}, {int(match[2])});"
    if line.startswith("#"):
        return "//" + line[1:]
    if match := re.fullmatch(r"wait\s+([1-9]\d*)", line):
        return f"await control.advance({match[1]});"
    if match := re.fullmatch(r"shot\s+([\w-]+)", line):
        return f'await control.screenshot("{match[1]}");'
    if match := re.fullmatch(r"key\s+(\w+)(?:\s+([1-9]\d*))?", line):
        return f'await control.press("{key(match[1])}", {{ticks: {match[2] or 8}}});'
    if match := re.fullmatch(r"key(down|up)\s+(\w+)", line):
        method = "pressKey" if match[1] == "down" else "releaseKey"
        return f'await control.{method}("{key(match[2])}");'
    if match := re.fullmatch(r"click\s+(\d+),(\d+)", line):
        pos = f"{int(match[1])}, {int(match[2])}"
        return (f"{{ view.centerOn({pos}); const p = view.toWindow({pos}); "
                'await control.click(p.x, p.y, {button: "left", ticks: 8}); }')
    if match := re.fullmatch(r'expect text (not )?contains (".*")', line):
        value = json.dumps(json.loads(match[2]), ensure_ascii=False)
        negate = ".not" if match[1] else ""
        return f'expect({LINES}.join("\\n")){negate}.toContain({value});'
    raise ValueError("unsupported mtest command")


def convert_js(source):
    match = re.fullmatch(
        r"\s*((?://[^\n]*\n\s*)*)function\s*\*\s*test\s*\(\s*t\s*\)\s*\{(.*)\}\s*", source, re.S)
    if not match:
        raise ValueError("custom JS entry point or helper")
    header, body = match.groups()
    players = re.search(r"//\s*@players\s+([^\n]+)", header)
    count = 1
    files = {}
    if players:
        spec = players[1].strip()
        if spec.isdecimal():
            count = int(spec)
        elif re.fullmatch(r"P[1-8]:[^,]+(?:,\s*P[1-8]:[^,]+)+", spec):
            count = len(spec.split(","))
            files["setup.js"] = f"// @players {spec}\n"
        else:
            raise ValueError("invalid player declaration")
        if not 2 <= count <= 8:
            raise ValueError("invalid player count")
        header = header.replace(players[0], "")
    rows = [[] for _ in range(count)]
    left = set()
    first = True
    for n, raw in enumerate(textwrap.dedent(body).splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("//"):
            continue
        if match := re.fullmatch(r"yield\s+t\.wait\(([1-9]\d*)\);?", line):
            ticks = int(match[1]) - int(first)
            first = False
            for i, lines in enumerate(rows, 1):
                if i not in left and ticks:
                    lines.append(f"await control.advance({ticks});")
            continue
        if first:
            raise ValueError("legacy JS starts at tick 1; review the first action")
        if match := re.fullmatch(r"t\.player\((\d+)\)\.leave\(\);?", line):
            i = int(match[1])
            if i not in range(2, count + 1) or i in left:
                raise ValueError(f"line {n}: invalid departure")
            rows[i - 1].append("await control.quit();")
            left.add(i)
            continue
        if match := re.fullmatch(r"""t\.shot\((['"])([\w-]+)\1\);?""", line):
            rows[0].append(f'await control.screenshot("{match[2]}");')
            continue
        if match := re.fullmatch(r"""yield\s+t\.key\((['"])(\w+)\1(?:,\s*(\d+))?\);?""", line):
            ticks = int(match[3] or 8)
            rows[0].append(f'await control.press("{key(match[2])}", {{ticks: {ticks}}});')
            for i in range(2, count + 1):
                if i not in left:
                    rows[i - 1].append(f"await control.advance({ticks});")
            continue
        match = re.fullmatch(
            r"""t\.(expect|require)\(t\.(?:player\((\d+)\)\.)?(memory\([0-9a-fA-Fx*+() /-]+\)|units\(\)|text\(\)(?:\.join\(["'][^"']*["']\))?)\)(\.not)?\.(toBe|toContain|atLeast|atMost|above|below)\((-?\d+|"[^"]*"|'[^']*')\);?""",
            line)
        if not match:
            raise ValueError(f"line {n}: needs manual JS conversion")
        check, player, expr, neg, compare, value = match.groups()
        i = int(player or 1)
        if i not in range(1, count + 1) or i in left:
            raise ValueError(f"line {n}: player unavailable")
        if expr.startswith("memory("):
            expr = "memory.read" + expr[6:]
        elif expr == "units()":
            expr = "game.units.count()"
        else:
            expr = expr.replace("text()", LINES)
            if not ".join(" in expr:
                expr += r'.join("\n")'
        fn = "expect.required" if check == "require" else "expect"
        rows[i - 1].append(f"{fn}({expr}){neg or ''}.{compare}({value});")
    for i, lines in enumerate(rows, 1):
        if not lines:
            raise ValueError("empty player script")
        files[f"p{i}.js"] = (header.strip() + "\n" + "\n".join(lines)).lstrip() + "\n"
    return files


def convert_generator(source):
    if not re.search(r"(?m)^\s*function\s*\*\s*test\s*\(\s*t\s*\)", source):
        raise ValueError("unsupported entry point")
    if re.search(r"(?m)^\s*//\s*@players\b", source):
        raise ValueError("split multiplayer actions between clients")
    if "// SC4J generator adapter" in source:
        raise ValueError("already converted")
    api = Path(__file__).with_name("control.js").read_text(encoding="utf8")
    parser = Path(__file__).with_name("generator.cjs")
    parsed = subprocess.run(["node", str(parser)], input=source, capture_output=True, encoding="utf8")
    if parsed.returncode:
        raise ValueError(parsed.stderr.strip()[:240] or "generator conversion failed")
    return {"p1.js": "// SC4J generator adapter\n" + parsed.stdout.rstrip() + "\n\n" + api + "\n"}


def stage(project, output):
    project, output = project.resolve(), output.resolve()
    if output == project or output.is_relative_to(project):
        raise ValueError("use a staging directory outside the source project")
    sources = project / "tests"
    if not sources.is_dir() or sources.is_symlink():
        raise ValueError("expected a project with a tests directory")
    report = []
    for path in sorted(sources.iterdir()):
        if not path.name.endswith((".mtest", ".test.js")) or not path.is_file():
            continue
        if path.is_symlink():
            raise ValueError("refusing symlink " + path.name)
        raw = path.read_bytes()
        row = {"source": path.name, "sha256": hashlib.sha256(raw).hexdigest()}
        report.append(row)
        try:
            source = raw.decode("utf-8-sig").replace("\r\n", "\n")
            if path.suffix == ".mtest":
                name = path.stem
                lines = []
                first = True
                for line in map(str.strip, source.splitlines()):
                    if not line:
                        continue
                    if first and not line.startswith("#"):
                        wait = re.fullmatch(r"wait\s+([1-9]\d*)", line)
                        if not wait or int(wait[1]) < 2:
                            raise ValueError("legacy mtest starts at tick 0; review the first action")
                        first = False
                        if int(wait[1]) == 2:
                            continue
                        line = f"wait {int(wait[1]) - 2}"
                    lines.append(mtest(line))
                if not any(not line.startswith("//") for line in lines):
                    raise ValueError("empty test")
                files = {"p1.js": "\n".join(lines) + "\n"}
            else:
                name = path.name[:-len(".test.js")]
                if source.startswith("// SC4J generator adapter\n") or not re.search(r"function\s*\*\s*test\s*\(|yield\s+t\.", source):
                    row["status"] = "unchanged"
                    continue
                try:
                    files = convert_js(source)
                except ValueError:
                    files = convert_generator(source)
                    row["adapter"] = True
            if not name or name in (".", ".."):
                raise ValueError("invalid name")
            targets = {(Path(name, f) if len(files) > 1 else Path(name + ".test.js")):
                       code.encode("utf8") for f, code in files.items()}
            for relative, data in targets.items():
                target = output / "tests" / relative
                if not target.resolve().is_relative_to(output) or target.is_symlink():
                    raise ValueError("invalid output path")
                if target.exists() and target.read_bytes() != data:
                    raise ValueError("destination collision")
            row["files"] = {}
            for relative, data in targets.items():
                target = output / "tests" / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                if not target.exists():
                    with target.open("xb") as file:
                        file.write(data)
                row["files"][relative.as_posix()] = hashlib.sha256(data).hexdigest()
            row["status"] = "staged"
        except (ValueError, OSError) as error:
            row.update(status="review", reason=str(error))
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", type=Path)
    parser.add_argument("output", type=Path)
    options = parser.parse_args()
    result = stage(options.project, options.output)
    print(json.dumps(result, ensure_ascii=False, indent=2))
    raise SystemExit(1 if any(r["status"] == "review" for r in result) else 0)
