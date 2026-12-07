import { describe, expect, it } from "vitest";
import { buildScrUmsRows, SCR_UMS_SOURCE, type ScrUmsFile } from "./scrUmsReference.js";

const header = { version: "2026-12-05", game: "SC:R 1.23.10.13515 x86" };
const files: Record<ScrUmsFile, string> = {
  "data/eud.json": JSON.stringify({
    ...header,
    groups: [{ id: "screen", name: "화면·글자" }],
    structs: [{ id: "CUnit", base: "0x59CCA8", stride: 336, count: 1700, note: "유닛 구조체 배열" }],
    entries: [
      {
        id: "eud-640b60", address: "0x640B60", size: 218, count: 13, stride: 218,
        group: "screen", name: "Display Text", ko: "화면 글자", kind: "named", perm: "RW",
        local: "local",
        detail: { summary: "로컬 문자열 버퍼", caveats: ["멀티에서 갈라짐"], related: [{ id: "unit-08", note: "무관" }] }
      },
      {
        id: "unit-08", address: "0x59CCB0", size: 4, count: 1700, stride: 336, group: "screen",
        struct: "CUnit", offset: 8, name: "HP", ko: "체력", kind: "named", perm: "RO!"
      }
    ],
    keys: [{ offset: 8, name: "Backspace", address: "0x596A20", epd: 12719, mask: "0x000000FF" }]
  }),
  "data/triggers.json": JSON.stringify({
    ...header,
    conditions: [],
    actions: [{
      code: 10, name: "Center View", ko: "화면 이동", does: "화면을 옮김", local: true,
      args: [{ name: "Location", offset: 0, size: 4, value: "로케이션 1~255" }]
    }],
    layout: {}, valueLists: {}, structure: [],
    topics: [{ id: "screen", title: "화면 액션이 보이는 곳", lines: ["현재 플레이어만"], table: {}, tips: [], at: ["act:10"] }]
  }),
  "data/chk.json": JSON.stringify({ ...header, sections: [] }),
  "data/iscript.json": JSON.stringify({ ...header, animations: ["Init"], opcodes: [], rules: [] }),
  "data/aiscript.json": JSON.stringify({ ...header, opcodes: [], rules: [], scripts: [] })
};

describe("SCR UMS reference rows", () => {
  const rows = buildScrUmsRows(files, "c".repeat(40));
  const byId = (suffix: string) => rows.find((row) => String(row.id).endsWith(suffix))!;

  it("puts permission and locality up front, where the search preview shows them", () => {
    const row = byId("#eud-640b60");
    expect(row.source).toBe(SCR_UMS_SOURCE);
    const lines = String(row.content).split("\n");
    expect(lines[1]).toBe("권한: RW — 게임 값 읽기 · 쓰면 게임 반영");
    expect(lines[2]).toContain("플레이어마다 값이 다를 수 있음");
    expect(row.content).toContain("- 0x59CCB0 HP (체력): 무관");
    expect(row.content).toContain("SC:R 1.23.10.13515 x86");
  });

  it("lists struct fields by offset and links actions to their topics", () => {
    expect(byId("#struct-CUnit").content).toContain("- +0x8 HP (체력) · 4B · RO!");
    const action = byId("triggers.json#act-10");
    expect(action.content).toContain("플레이어마다 따로 일어남(로컬)");
    expect(action.content).toContain("관련 주제: 화면 액션이 보이는 곳");
  });

  it("gives every row its own URL so split chunks never join across rows", () => {
    expect(new Set(rows.map((row) => row.url)).size).toBe(rows.length);
  });
});
