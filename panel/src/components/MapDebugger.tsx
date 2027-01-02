import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { invoke } from "@/lib/transport";

type Sample = { frame: number; units: number; hash: string; memory: Record<string, number>; key?: number; text?: string[] };
type Report = {
  runtime: { status: string; error?: string; firstDifference?: unknown; where?: string };
  debug: {
    timeline: Sample[]; branches: Sample[]; checkpoint?: Sample; rewound?: Sample;
    baseline?: Sample; final?: Sample; firstDifference?: unknown; replay?: { matches: boolean; firstDifferentSample?: number };
    recorded?: boolean; inputCount?: number; snapshotUnavailable?: string; saveError?: string; players?: number;
  };
};

const numbers = (s: string) => s.split(/[,\s]+/).filter(Boolean).map(Number);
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
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [report, setReport] = useState<Report>();
  const [index, setIndex] = useState(0);
  const js = mode === "script";
  const branch = mode === "branch";
  const result = report?.debug;
  const sample = result?.timeline[index];

  async function run(checkpoint = at, replayBranch = false) {
    setError("");
    setReport(undefined);
    setBusy(true);
    try {
      const options = {
        memory: numbers(memory),
        ...((branch || replayBranch) && { checkpoint, keys: numbers(keys) }),
        ...(js && { record: true }),
        replay: mode === "replay",
      };
      if ([...numbers(memory), ...numbers(branch ? keys : "")].some(n => !Number.isInteger(n))) {
        throw new Error(label("숫자는 쉼표로 구분하세요.", "Enter comma-separated numbers."));
      }
      const value = await invoke<Report>("map_debug_run", {
        script: js ? script : "", frames: mode === "replay" ? 24000 : frames, players: mode === "sync" ? players : 1, options,
      });
      setReport(value);
      setIndex(Math.max(0, value.debug.timeline.length - 1));
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }

  return <details className="mt-3 border-t border-border pt-3 text-sm">
    <summary className="cursor-pointer font-medium">{label("맵 디버거", "Map debugger")}</summary>
    <p className="my-2 text-xs text-muted-foreground">{label("현재 프로젝트의 마지막 빌드를 실행합니다. 스냅샷은 실행 종료 시 폐기됩니다.", "Runs the last build of this project. Snapshots expire when the run ends.")}</p>
    <fieldset disabled={busy} className="grid grid-cols-2 gap-3">
      <select className={field + " col-span-2"} value={mode} aria-label={label("디버그 모드", "Debug mode")}
        onChange={e => { setMode(e.target.value); setReport(undefined); setError(""); }}>
        <option value="branch">{label("되감기 및 분기 비교", "Rewind and compare branches")}</option>
        <option value="script">{label("JavaScript 테스트 실행 및 입력 기록", "Run a JavaScript test and record inputs")}</option>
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
      </>}
      <label className="col-span-2">{label("감시할 메모리 주소", "Memory addresses")}<input className={field} placeholder="0x58A364" value={memory} onChange={e => setMemory(e.target.value)} /></label>
      <Button type="button" disabled={busy || (js && !script.trim())} onClick={() => void run()}>{busy ? label("실행 중", "Running") : label("실행", "Run")}</Button>
    </fieldset>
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
        {branch && sample.frame < frames && <Button type="button" variant="outline" onClick={() => { setAt(sample.frame); void run(sample.frame); }}>{label("이 지점에서 다시 분기", "Branch again here")}</Button>}
        {mode === "replay" && result.players === 1 && sample.frame < (result.final?.frame ?? 0) &&
          <Button type="button" variant="outline" onClick={() => void run(sample.frame, true)}>{label("여기까지 입력 재생 후 분기", "Replay up to here and branch")}</Button>}
      </>}
      {result.rewound && <p>{label("복원 프레임", "Restored frame")} {result.rewound.frame} · {result.rewound.hash === result.checkpoint?.hash ? label("상태 일치", "State matched") : label("상태 불일치", "State differed")}</p>}
      {result.baseline && <details><summary>{label("기준 실행 결과", "Baseline result")}</summary><pre className={data}>{JSON.stringify(result.baseline, null, 2)}</pre></details>}
      {result.branches.map((row, i) => <details key={i}><summary>{label("키", "Key")} {row.key} · {row.units} {label("유닛", "units")} · {row.hash === result.baseline?.hash ? label("기준과 동일", "Same as baseline") : label("기준과 다름", "Changed")}</summary><pre className={data}>{JSON.stringify(row, null, 2)}</pre></details>)}
      {!!(result.firstDifference || report.runtime.firstDifference) && <pre className={data}>{JSON.stringify(result.firstDifference || report.runtime.firstDifference, null, 2)}</pre>}
    </div>}
  </details>;
}
