import type { CorpusJsonRow } from "./corpusWriter.js";

// eudtrg/scr-ums-reference: a StarCraft: Remastered UMS reference published as
// JSON. Only the Korean data files below are index inputs; `data/en/*` repeats
// them in English, and dat/tbl/colors duplicate what the app's DatCatalog and
// DAT wiki already serve exactly.
export const SCR_UMS_SOURCE = "scr_ums_reference.jsonl";
export const SCR_UMS_SLUG = "eudtrg/scr-ums-reference";
export const SCR_UMS_COMMIT = "e491ba1c294e58e8e3a5412aa33f3e5bc54b197c";
export const SCR_UMS_SITE = "https://eudtrg.github.io/scr-ums-reference/";
export const SCR_UMS_PERMISSION =
  "User confirmed on 2026-12-07 that the author permitted collecting these materials " +
  "into the RAG corpus. Permission basis: user confirmation of the author's consent, " +
  "not an upstream license grant. No license is assigned.";
export const SCR_UMS_FILES = [
  "data/eud.json",
  "data/triggers.json",
  "data/chk.json",
  "data/iscript.json",
  "data/aiscript.json"
] as const;

export type ScrUmsFile = (typeof SCR_UMS_FILES)[number];

const SCOPE = "StarCraft: Remastered UMS/EUD reference";
// Long lists (keys, AI script ids, struct field tables) are split so each row
// stays one index chunk; the builder's CHUNK_CHARS is 2000 including the title.
const LIST_CHUNK_CHARS = 1600;

const PERMISSIONS: Record<string, string> = {
  "RW": "게임 값 읽기 · 쓰면 게임 반영",
  "RW*": "게임 값 읽기 · 조건부 쓰기(범위 · 유효값 · 유닛 조건 밖은 무시)",
  "RO": "게임 값 읽기 전용",
  "RO!": "게임 값 읽기 전용 · 쓰면 크래시 또는 값 파괴",
  "VAR": "게임과 분리된 저장 칸 · SetTo · Add · Subtract 정상",
  "DMY": "실제 필드 아님 · 게임 값이 안 읽히고 안 바뀜 · 마스크 없는 Add · Subtract는 준 값으로 덮어씀",
  "FIX": "게임과 이어지지 않음 · 고정값만 읽힘(쓰기 무시)",
  "N/A": "SC:R 미지원(접근하면 EUD 오류)"
};

const KINDS: Record<string, string> = {
  "named": "이름 있는 칸",
  "undefined": "뜻이 안 정해진 칸",
  "eud-internal": "게임과 이어지지 않은 EUD 칸",
  "unsupported": "SC:R에서 못 쓰는 칸",
  "legacy-unsupported": "SC:R에서 못 쓰는 칸(옛 판 전용)",
  "unknown": "알 수 없음"
};

const LOCALITY: Record<string, string> = {
  "local": "플레이어마다 값이 다를 수 있음(로컬). 이 값으로 갈라지는 공유 동작은 동기화를 깸",
  "same": "모든 플레이어가 같은 값"
};

type Json = Record<string, unknown>;

const str = (value: unknown): string =>
  value === undefined || value === null ? "" : String(value);
const list = (value: unknown): unknown[] => (Array.isArray(value) ? value : []);
const obj = (value: unknown): Json =>
  value && typeof value === "object" && !Array.isArray(value) ? (value as Json) : {};
const bullets = (items: unknown): string[] => list(items).map((item) => `- ${str(item)}`);
const hex = (value: number): string => `0x${value.toString(16).toUpperCase()}`;

export function buildScrUmsRows(
  files: Record<ScrUmsFile, string>,
  commit: string
): CorpusJsonRow[] {
  const parsed = Object.fromEntries(
    SCR_UMS_FILES.map((path) => [path, JSON.parse(files[path]) as Json])
  ) as Record<ScrUmsFile, Json>;
  const rows: CorpusJsonRow[] = [];
  for (const path of SCR_UMS_FILES) {
    const data = parsed[path];
    const footer = `기준: ${str(data.game)} · 자료 ${str(data.version)}. 원저자: eudtrg (SCR UMS Reference). Snapshot: ${commit}.`;
    const add = (key: string, title: string, lines: string[], section: string) => {
      rows.push(makeScrUmsRow({ path, key, title, lines, footer, section, commit }));
    };
    switch (path) {
      case "data/eud.json":
        eudRows(data, add);
        break;
      case "data/triggers.json":
        triggerRows(data, add);
        break;
      case "data/chk.json":
        chkRows(data, add);
        break;
      case "data/iscript.json":
        iscriptRows(data, add);
        break;
      case "data/aiscript.json":
        aiscriptRows(data, add);
        break;
    }
  }
  const ids = new Set<string>();
  for (const row of rows) {
    if (ids.has(row.id as string)) {
      throw new Error(`Duplicate SCR UMS row id: ${row.id}`);
    }
    ids.add(row.id as string);
  }
  return rows;
}

type AddRow = (key: string, title: string, lines: string[], section: string) => void;

function makeScrUmsRow(options: {
  path: ScrUmsFile; key: string; title: string; lines: string[];
  footer: string; section: string; commit: string;
}): CorpusJsonRow {
  const { path, key, title, lines, footer, section, commit } = options;
  // A unique fragment per row: the panel joins `(part i/n)` chunks by URL, so
  // rows must never share one.
  const url = `https://github.com/${SCR_UMS_SLUG}/blob/${commit}/${path}#${encodeURIComponent(key)}`;
  return {
    id: `${SCR_UMS_SLUG}:${path}#${key}`,
    title: `[SCR UMS] ${title}`,
    content: [...lines.filter((line) => line !== ""), "", footer].join("\n").trim(),
    url,
    source: SCR_UMS_SOURCE,
    commit,
    language: "ko",
    path,
    repo: SCR_UMS_SLUG,
    scope: SCOPE,
    author: "eudtrg",
    section_path: [path.replace(/^data\//, ""), section],
    original_url: SCR_UMS_SITE,
    permission_basis: SCR_UMS_PERMISSION,
    verification: "Author's reference data; not re-verified in game by this project"
  };
}

function chunkLines(header: string[], items: string[]): string[][] {
  const chunks: string[][] = [];
  let current: string[] = [];
  let size = 0;
  for (const item of items) {
    if (current.length && size + item.length + 1 > LIST_CHUNK_CHARS) {
      chunks.push(current);
      current = [];
      size = 0;
    }
    current.push(item);
    size += item.length + 1;
  }
  if (current.length) chunks.push(current);
  return chunks.map((chunk) => [...header, ...chunk]);
}

function addChunked(
  add: AddRow, key: string, title: string, header: string[], items: string[], section: string
): void {
  const chunks = chunkLines(header, items);
  chunks.forEach((lines, index) => {
    const suffix = chunks.length > 1 ? ` (${index + 1}/${chunks.length})` : "";
    add(chunks.length > 1 ? `${key}-${index + 1}` : key, `${title}${suffix}`, lines, section);
  });
}

function eudRows(data: Json, add: AddRow): void {
  const groups = new Map(list(data.groups).map((g) => [str(obj(g).id), str(obj(g).name)]));
  const entries = list(data.entries).map(obj);
  const byId = new Map(entries.map((e) => [str(e.id), e]));
  const label = (e: Json) => `${str(e.address)} ${str(e.name)}${e.ko ? ` (${str(e.ko)})` : ""}`;

  for (const e of entries) {
    const size = Number(e.size);
    const count = Number(e.count);
    const stride = Number(e.stride);
    const layout = count > 1
      ? `${size}B × ${count}칸 (간격 ${stride}B)`
      : `${size}B`;
    const lines = [
      `주소: ${str(e.address)} · 크기: ${layout}`,
      ...(e.struct ? [`구조체: ${str(e.struct)}+${hex(Number(e.offset))}`] : []),
      `권한: ${str(e.perm)} — ${PERMISSIONS[str(e.perm)] ?? "정의 없음"}`,
      ...(e.local ? [`플레이어별: ${LOCALITY[str(e.local)] ?? str(e.local)}`] : []),
      `분류: ${groups.get(str(e.group)) ?? str(e.group)} · 종류: ${KINDS[str(e.kind)] ?? str(e.kind)}`,
      ...(e.dat ? [`DAT: ${str(e.dat)}`] : []),
      ...(list(e.aliases).length ? [`다른 이름: ${list(e.aliases).map(str).join(", ")}`] : []),
      ...(e.initial ? [`초기값: ${str(e.initial)}`] : []),
      ...(e.storage === true ? ["변수 저장용으로 쓸 수 있음(초기값 0)"] : []),
      ...(e.pointer ? [`포인터: ${str(obj(e.pointer).kind)} → ${str(obj(e.pointer).target)}`] : []),
      ...(e.warning ? [`주의: ${str(e.warning)}`] : []),
      ...(e.writeNote ? [`쓸 때 조건: ${str(e.writeNote)}`] : []),
      ...(e.note ? [`설명: ${str(e.note)}`] : []),
      ...(e.info ? [`참고: ${str(e.info)}`] : []),
      ...(list(e.values).length
        ? ["값:", ...list(e.values).map((v) => `- ${str(obj(v).value)} = ${str(obj(v).name)}`)]
        : [])
    ];
    const detail = obj(e.detail);
    if (detail.summary) lines.push("", `요약: ${str(detail.summary)}`);
    if (list(detail.behavior).length) lines.push("동작:", ...bullets(detail.behavior));
    const table = obj(detail.table);
    if (list(table.rows).length) {
      lines.push(`표 (${str(table.keyLabel) || "값"}):`,
        ...list(table.rows).map((row) => `- ${list(row).map(str).join(" · ")}`));
    }
    if (list(detail.caveats).length) lines.push("주의점:", ...bullets(detail.caveats));
    if (list(detail.uses).length) lines.push("쓰임:", ...bullets(detail.uses));
    if (list(detail.related).length) {
      lines.push("관련:", ...list(detail.related).map((r) => {
        const target = byId.get(str(obj(r).id));
        const name = target ? label(target) : str(obj(r).id);
        return `- ${name}${obj(r).note ? `: ${str(obj(r).note)}` : ""}`;
      }));
    }
    add(str(e.id), label(e), lines, groups.get(str(e.group)) ?? str(e.group));
  }

  for (const s of list(data.structs).map(obj)) {
    const fields = entries
      .filter((e) => str(e.struct) === str(s.id))
      .sort((a, b) => Number(a.offset) - Number(b.offset))
      .map((e) => `- +${hex(Number(e.offset))} ${str(e.name)}${e.ko ? ` (${str(e.ko)})` : ""} · ${Number(e.size)}B · ${str(e.perm)}${e.local ? ` · ${str(e.local)}` : ""}`);
    addChunked(
      add, `struct-${str(s.id)}`, `${str(s.id)} 구조체 필드`,
      [
        `${str(s.id)}: ${str(s.note)}`,
        `시작 주소 ${str(s.base)} · 항목 ${Number(s.stride)}B × ${Number(s.count)}개. n번 항목 = ${str(s.base)} + n × ${Number(s.stride)}`,
        "필드(오프셋 · 이름 · 크기 · 권한):"
      ],
      fields, "구조체"
    );
  }

  const keys = list(data.keys).map(obj)
    .map((k) => `- ${str(k.name)}: VK ${Number(k.offset)} · ${str(k.address)} · EPD ${str(k.epd)} · mask ${str(k.mask)}`);
  addChunked(
    add, "keys", "가상 키 배열(0x596A18) 키 자리",
    [
      "Virtual Key Array(0x596A18)에서 키 하나의 자리. 오프셋은 가상 키 코드와 같고, mask는 4바이트로 읽을 때 그 키의 바이트다.",
      "키(가상 키 코드 · 주소 · EPD · mask):"
    ],
    keys, "입력"
  );
}

function argLine(a: Json): string {
  const where = a.offset !== undefined ? ` (+${Number(a.offset)}, ${Number(a.size)}B)` : "";
  const range = a.value ? `: ${str(a.value)}` : a.list ? `: 목록 ${str(a.list)}` : "";
  return `- ${str(a.name)}${where}${range}`;
}

function triggerRows(data: Json, add: AddRow): void {
  const topics = list(data.topics).map(obj);
  const topicsAt = (at: string) => topics
    .filter((t) => list(t.at).map(str).includes(at))
    .map((t) => str(t.title));

  for (const [kind, field, prefix] of [["조건", "conditions", "cond"], ["액션", "actions", "act"]] as const) {
    for (const c of list(data[field]).map(obj)) {
      const related = topicsAt(`${prefix}:${Number(c.code)}`);
      add(
        `${prefix}-${Number(c.code)}`,
        `트리거 ${kind} ${Number(c.code)} ${str(c.name)} (${str(c.ko)})`,
        [
          `${kind} 번호 ${Number(c.code)}: ${str(c.name)} / ${str(c.ko)}`,
          `하는 일: ${str(c.does)}`,
          ...(c.local === true ? ["플레이어마다 따로 일어남(로컬)"] : []),
          ...(c.wait === true ? ["대기가 걸림(이 트리거 실행이 멈춤)"] : []),
          ...(c.caution ? [`주의: ${str(c.caution)}`] : []),
          ...(list(c.args).length ? ["인자(조건·액션 안 자리):", ...list(c.args).map((a) => argLine(obj(a)))] : []),
          ...(related.length ? [`관련 주제: ${related.join(", ")}`] : [])
        ],
        kind
      );
    }
  }

  for (const [name, layout] of Object.entries(obj(data.layout))) {
    const l = obj(layout);
    add(
      `layout-${name}`,
      `트리거 ${name === "condition" ? "조건" : "액션"} 칸 배치 (${Number(l.size)}B)`,
      [
        `${name} 한 칸 ${Number(l.size)}바이트의 필드 배치:`,
        ...list(l.fields).map((f) => {
          const o = obj(f);
          return `- +${Number(o.offset)} · ${Number(o.size)}B ${str(o.name)}: ${list(o.args).map(str).join(", ")}`;
        })
      ],
      "칸 배치"
    );
  }

  for (const [name, values] of Object.entries(obj(data.valueLists))) {
    const v = obj(values);
    const items = list(v.items).map(obj).map((item) => {
      const key = item.id !== undefined
        ? str(item.id)
        : item.from !== undefined ? `${str(item.from)}~${str(item.to)}` : str(item.value);
      return `- ${key} = ${str(item.name)}`;
    });
    addChunked(add, `list-${name}`, `트리거 값 목록 ${name} (${str(v.label)})`,
      [`값 목록 ${name}: ${str(v.label)}`], items, "값 목록");
  }

  list(data.structure).map(obj).forEach((s, index) => {
    add(`structure-${index}`, `트리거 구조: ${str(s.title)}`,
      [str(s.title), ...bullets(s.lines)], "트리거 구조");
  });

  for (const t of topics) {
    const table = obj(t.table);
    add(`topic-${str(t.id)}`, `트리거 주제: ${str(t.title)}`, [
      str(t.title),
      ...bullets(t.lines),
      ...(list(table.rows).length
        ? [`표 (${list(table.head).map(str).join(" | ")}):`,
          ...list(table.rows).map((row) => `- ${list(row).map(str).join(" | ")}`)]
        : []),
      ...(list(t.tips).length ? ["팁:", ...bullets(t.tips)] : []),
      ...(list(t.at).length ? [`적용 위치: ${list(t.at).map(str).join(", ")}`] : [])
    ], "주제");
  }
}

function chkRows(data: Json, add: AddRow): void {
  for (const s of list(data.sections).map(obj)) {
    add(`chk-${str(s.id)}`, `CHK 구역 ${str(s.id)} (${str(s.description)})`, [
      `Scenario.chk 구역 ${str(s.id)}: ${str(s.description)} · 크기 ${str(s.size)} · 묶음 ${str(s.group)}`,
      ...(s.ignored === true ? ["게임이 이 구역을 읽지 않음"] : []),
      ...(list(s.fields).length
        ? ["칸:", ...list(s.fields).map((f) => {
          const o = obj(f);
          const ref = o.dat ? ` (dat ${str(o.dat)}${o.column ? `.${str(o.column)}` : ""})` : o.trigger ? ` (트리거 ${str(o.trigger)})` : "";
          return `- ${str(o.at)} · ${str(o.size)} ${str(o.name)}${o.text ? `: ${str(o.text)}` : ""}${ref}`;
        })]
        : []),
      ...(list(s.notes).length ? ["엔진이 읽는 방식:", ...bullets(s.notes)] : [])
    ], str(s.group));
  }
}

function groupedRules(data: Json, add: AddRow, keyPrefix: string, titlePrefix: string): void {
  const groups = new Map<string, string[]>();
  for (const r of list(data.rules).map(obj)) {
    const group = str(r.group);
    groups.set(group, [...(groups.get(group) ?? []), `- ${str(r.text)}`]);
  }
  [...groups.entries()].forEach(([group, lines], index) => {
    add(`${keyPrefix}-rule-${index}`, `${titlePrefix} 규칙: ${group}`, [`${titlePrefix} 규칙 (${group}):`, ...lines], "규칙");
  });
}

function iscriptRows(data: Json, add: AddRow): void {
  const argCodes = "args 낱자: B 1바이트 · W 2바이트 · L 스크립트 위치(2바이트) · N 개수(1바이트)와 그만큼의 2바이트 값";
  for (const o of list(data.opcodes).map(obj)) {
    add(`iscript-op-${Number(o.code)}`, `iscript 명령 ${str(o.name)} (0x${Number(o.code).toString(16).padStart(2, "0")})`, [
      `iscript 명령 ${str(o.name)} · 번호 ${Number(o.code)} · 묶음 ${str(o.group)}`,
      `인자: ${str(o.args) || "없음"} (${argCodes})`,
      ...(o.mark ? [`표시: ${str(o.mark)}`] : []),
      ...(list(o.refs).length
        ? [`인자 참조: ${list(o.refs).map((r) => `인자 ${str(obj(r).arg)} → ${str(obj(r).table)} 표`).join(", ")}`]
        : []),
      "엔진이 하는 일:", ...bullets(o.does)
    ], "명령");
  }
  groupedRules(data, add, "iscript", "iscript");
  add("iscript-animations", "iscript 동작(애니메이션) 번호", [
    "iscript 동작 이름. 순서가 동작 번호다:",
    ...list(data.animations).map((name, index) => `- ${index} ${str(name)}`)
  ], "동작");
}

function aiscriptRows(data: Json, add: AddRow): void {
  const argCodes = "args 낱자: B 1바이트 · W 2바이트 · D 4바이트 · L 스크립트 위치 · U 유닛 번호 · G 업그레이드 번호 · T 기술 번호 · S 0으로 끝나는 글 · X 건너뛰는 2바이트";
  for (const o of list(data.opcodes).map(obj)) {
    add(`aiscript-op-${Number(o.code)}`, `AI 스크립트 명령 ${str(o.name)} (${Number(o.code)})`, [
      `AI 스크립트 명령 ${str(o.name)} · 번호 ${Number(o.code)}`,
      `인자: ${str(o.args) || "없음"} (${argCodes})`,
      ...(o.ends === true ? ["스레드가 여기서 끝남"] : []),
      ...(o.location === true ? ["로케이션을 씀"] : []),
      ...(list(o.does).length ? ["엔진이 하는 일:", ...bullets(o.does)] : [])
    ], "명령");
  }
  groupedRules(data, add, "aiscript", "AI 스크립트");
  const scripts = list(data.scripts).map(obj).map((s) =>
    `- ${str(s.id)}: ${str(s.name)} (${str(s.file)}${s.location === true ? ", 로케이션 사용" : ""})`);
  addChunked(add, "aiscript-scripts", "AI 스크립트 목록 (Run AI Script 네 글자 id)",
    ["Run AI Script · Run AI Script At Location에 쓰는 스크립트 id와 이름:"], scripts, "스크립트");
}
