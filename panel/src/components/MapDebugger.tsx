import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { invoke } from "@/lib/transport";

type Line = { id: number; frame: number; file: string; line: number; locals: Record<string, unknown>; stack: string[] };
type Sample = { frame: number; units: number; hash: string; memory: Record<string, number>; key?: number; text?: string[] };
type Report = {
  runtime: { status: string; error?: string; firstDifference?: unknown; where?: string };
  debug: {
    timeline: Sample[]; lines: Line[]; branches: Sample[]; checkpoint?: Sample; rewound?: Sample;
    baseline?: Sample; final?: Sample; firstDifference?: unknown; replay?: { matches: boolean; firstDifferentSample?: number };
    recorded?: boolean; inputCount?: number; snapshotUnavailable?: string; saveError?: string; players?: number;
  };
};

const parts = (s: string) => s.split(/[,\s]+/).filter(Boolean);
const numbers = (s: string) => parts(s).map(Number);
const field = "w-full rounded-md border border-border bg-background px-2 py-1 text-sm text-foreground";
const data = "max-h-56 overflow-auto whitespace-pre-wrap break-all rounded-md bg-muted p-2 text-xs";

export function MapDebugger() {
  const { i18n } = useTranslation();
  const label = (ko: string, en: string) => i18n.language.startsWith("ko") ? ko : en;
  const [mode, setMode] = useState("branch");
  const [frames, setFrames] = useState(600);
  const [at, setAt] = useState(300);
  const [players, setPlayers] = useState(2);
  const [keys, setKeys] = useState("0, 65, 66");
  const [memory, setMemory] = useState("");
  const [script, setScript] = useState("");
  const [breaks, setBreaks] = useState("");
  const [watch, setWatch] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [paused, setPaused] = useState<Line | null>(null);
  const [report, setReport] = useState<Report>();
  const [index, setIndex] = useState(0);
  const js = mode === "script";
  const branch = mode === "branch";
  const result = report?.debug;
  const sample = result?.timeline[index];

  useEffect(() => {
    if (!busy || !js) return;
    let active = true;
    const timer = window.setInterval(() => {
      void invoke<Line | null>("map_debug_control", { action: "poll", id: 0 })
        .then(value => { if (active) setPaused(value); })
        .catch(e => { if (active) setError(String(e)); });
    }, 250);
    return () => { active = false; window.clearInterval(timer); };
  }, [busy, js]);

  async function resume(action: string) {
    if (!paused) return;
    try {
      await invoke("map_debug_control", { action, id: paused.id });
      setPaused(null);
    } catch (e) { setError(String(e)); }
  }

  async function run(step = false, checkpoint = at, replayBranch = false) {
    setError("");
    setReport(undefined);
    setBusy(true);
    try {
      const options = {
        memory: numbers(memory),
        ...((branch || replayBranch) && { checkpoint, keys: numbers(keys) }),
        ...(js && { breakpoints: numbers(breaks), watch: parts(watch), record: true, step }),
        replay: mode === "replay",
      };
      if ([...numbers(memory), ...numbers(js ? breaks : branch ? keys : "")].some(n => !Number.isInteger(n))) {
        throw new Error(label("숫자는 쉼표로 구분하세요.", "Enter comma-separated numbers."));
      }
      const value = await invoke<Report>("map_debug_run", {
        script: js ? script : "", frames: mode === "replay" ? 24000 : frames, players: mode === "sync" ? players : 1, options,
      });
      setReport(value);
      setIndex(Math.max(0, value.debug.timeline.length - 1));
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); setPaused(null); }
  }

  const showLine = (line: Line) => <div className="space-y-1">
    <strong>{line.file}:{line.line} · {label("프레임", "Frame")} {line.frame}</strong>
    <div>{line.stack.join(" → ")}</div>
    <pre className={data}>{JSON.stringify(line.locals, null, 2)}</pre>
  </div>;

  return <details className="mt-3 border-t border-border pt-3 text-sm">
    <summary className="cursor-pointer font-medium">{label("맵 디버거", "Map debugger")}</summary>
    <p className="my-2 text-xs text-muted-foreground">{label("현재 프로젝트의 마지막 빌드를 실행합니다. 스냅샷은 실행 종료 시 폐기됩니다.", "Runs the last build of this project. Snapshots expire when the run ends.")}</p>
    <fieldset disabled={busy} className="grid grid-cols-2 gap-3">
      <select className={field + " col-span-2"} value={mode} aria-label={label("디버그 모드", "Debug mode")}
        onChange={e => { setMode(e.target.value); setReport(undefined); setError(""); }}>
        <option value="branch">{label("되감기 및 분기 비교", "Rewind and compare branches")}</option>
        <option value="script">{label("JavaScript 디버깅 및 입력 기록", "Debug JavaScript and record inputs")}</option>
        <option value="replay">{label("최근 입력 재생", "Replay latest recording")}</option>
        <option value="sync">{label("멀티플레이 동기화 분석", "Multiplayer sync analysis")}</option>
      </select>
      {(branch || mode === "sync") && <label>{label("종료 프레임", "End frame")}
        <input className={field} type="number" min={1} max={24000} value={frames} onChange={e => setFrames(+e.target.value)} /></label>}
      {mode === "sync" && <label>{label("플레이어 수", "Players")}<input className={field} type="number" min={2} max={8} value={players} onChange={e => setPlayers(+e.target.value)} /></label>}
      {branch && <>
        <label>{label("복원 프레임", "Checkpoint")}<input className={field} type="number" min={0} max={frames} value={at} onChange={e => setAt(+e.target.value)} /></label>
      </>}
      {(branch || mode === "replay") && <label className="col-span-2">{label("분기별 키 코드 (0 대기, 65 A, 66 B)", "Branch keys (0 idle, 65 A, 66 B)")}<input className={field} value={keys} onChange={e => setKeys(e.target.value)} /></label>}
      {js && <>
        <label className="col-span-2">{label("테스트 경로", "Test path")}<input className={field} placeholder="tests/main.test.js" value={script} onChange={e => setScript(e.target.value)} /></label>
        <label>{label("중단점 줄 번호", "Breakpoint lines")}<input className={field} placeholder="3, 10" value={breaks} onChange={e => setBreaks(e.target.value)} /></label>
        <label>{label("감시 변수", "Watch variables")}<input className={field} placeholder="score, hp" value={watch} onChange={e => setWatch(e.target.value)} /></label>
      </>}
      <label className="col-span-2">{label("감시할 메모리 주소", "Memory addresses")}<input className={field} placeholder="0x58A364" value={memory} onChange={e => setMemory(e.target.value)} /></label>
      <Button type="button" disabled={busy || (js && !script.trim())} onClick={() => void run()}>{busy ? label("실행 중", "Running") : label("실행", "Run")}</Button>
      {js && <Button type="button" variant="outline" disabled={busy || !script.trim()} onClick={() => void run(true)}>{label("첫 줄에서 중단", "Break on entry")}</Button>}
    </fieldset>
    {paused && <div className="mt-3 space-y-2" role="status">{showLine(paused)}
      <div className="flex flex-wrap gap-2">
        <Button type="button" onClick={() => void resume("step")}>{label("한 줄 실행", "Step")}</Button>
        <Button type="button" variant="outline" onClick={() => void resume("continue")}>{label("계속", "Continue")}</Button>
        <Button type="button" variant="outline" onClick={() => void resume("finish")}>{label("끝까지 실행", "Run to end")}</Button>
      </div>
    </div>}
    {error && <p role="alert" className="mt-2 text-destructive">{error}</p>}
    {report && result && <div className="mt-3 space-y-2">
      <strong>{report.runtime.status} {report.runtime.error} {report.runtime.where}</strong>
      {result.recorded && <p>{label("저장한 입력 수", "Recorded inputs")} {result.inputCount}</p>}
      {result.replay && <p>{result.replay.matches ? label("최종 상태 일치", "Final state matched") : label("최종 상태 불일치", "Final state differed")} · {label("첫 차이 표본", "First different sample")} {result.replay.firstDifferentSample ?? "—"}</p>}
      {result.snapshotUnavailable && <p>{result.snapshotUnavailable}</p>}
      {result.saveError && <p role="alert">{result.saveError}</p>}
      {sample && <>
        <label className="block">{label("프레임", "Frame")} {sample.frame}
          <input className="w-full" type="range" min={0} max={result.timeline.length-1} value={index} onChange={e => setIndex(+e.target.value)} /></label>
        <pre className={data}>{JSON.stringify(sample, null, 2)}</pre>
        {branch && sample.frame < frames && <Button type="button" variant="outline" onClick={() => { setAt(sample.frame); void run(false, sample.frame); }}>{label("이 지점에서 다시 분기", "Branch again here")}</Button>}
        {mode === "replay" && result.players === 1 && sample.frame < (result.final?.frame ?? 0) &&
          <Button type="button" variant="outline" onClick={() => void run(false, sample.frame, true)}>{label("여기까지 입력 재생 후 분기", "Replay up to here and branch")}</Button>}
      </>}
      {result.rewound && <p>{label("복원 프레임", "Restored frame")} {result.rewound.frame} · {result.rewound.hash === result.checkpoint?.hash ? label("상태 일치", "State matched") : label("상태 불일치", "State differed")}</p>}
      {result.baseline && <details><summary>{label("기준 실행 결과", "Baseline result")}</summary><pre className={data}>{JSON.stringify(result.baseline, null, 2)}</pre></details>}
      {result.branches.map((row, i) => <details key={i}><summary>{label("키", "Key")} {row.key} · {row.units} {label("유닛", "units")} · {row.hash === result.baseline?.hash ? label("기준과 동일", "Same as baseline") : label("기준과 다름", "Changed")}</summary><pre className={data}>{JSON.stringify(row, null, 2)}</pre></details>)}
      {result.lines.length > 0 && <details><summary>{label("실행 줄과 변수", "Lines and variables")}</summary><div className="max-h-64 overflow-auto">{result.lines.map(line => <div key={line.id}>{showLine(line)}</div>)}</div></details>}
      {!!(result.firstDifference || report.runtime.firstDifference) && <pre className={data}>{JSON.stringify(result.firstDifference || report.runtime.firstDifference, null, 2)}</pre>}
    </div>}
  </details>;
}
