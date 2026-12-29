/**
 * Main PromptInput contracts: store-driven send gating, reset/model controls,
 * `chat {text, attachments}`, and picker/drop/paste attachment drafts. The
 * instruction textarea, attachment input, and visible controls retain stable
 * Korean accessible names used below.
 */
import { describe, it, expect, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import * as transport from "@/lib/transport";
import { createPanelStore, type PanelState } from "@/state/store";
import {
  InstructionBox,
  type ChatPayload,
  type SteerPayload,
} from "@/components/InstructionBox";
import type { AutonomousRunState, SkillSummary } from "@/lib/ipc";

const SKILLS: SkillSummary[] = [
  {
    id: "luck-defense",
    title: "운빨 디펜스 제작",
    description: "Create or revise a luck-based defense game.",
  },
  {
    id: "map-capacity",
    title: "맵 용량 최적화",
    description: "Reduce MPQ block-table usage without gameplay changes.",
  },
];

type User = ReturnType<typeof userEvent.setup>;

/** Toggle one skill from the composer's "+" picker, then close the menu. */
async function toggleSkill(user: User, title: string) {
  await user.click(screen.getByRole("button", { name: "스킬 선택" }));
  await user.click(
    await screen.findByRole("menuitemcheckbox", { name: new RegExp(title) }),
  );
  await user.keyboard("{Escape}");
}

function activeSkillTitles(): string[] {
  const list = screen.queryByRole("list", { name: "사용 중인 스킬" });
  return list === null
    ? []
    : Array.from(list.querySelectorAll("li")).map((item) => item.textContent ?? "");
}

function readyState(): PanelState {
  const store = createPanelStore();
  store.wsOpen();
  store.applyStatus({ compiling: false, project: "MyMap" });
  store.applyList({
    files: [{ path: "main.eps", ftype: "CUIEps", settable: true }],
  });
  return store.getState(); // ready, canSend: true
}

const noop = () => {};

function autonomousRun(
  status: AutonomousRunState["status"],
  overrides: Partial<AutonomousRunState> = {},
): AutonomousRunState {
  return {
    schemaVersion: 1,
    id: "auto-1",
    status,
    startedAt: Date.now() - 60_000,
    updatedAt: Date.now(),
    iteration: 3,
    goal: "대규모 트리거 작업",
    requestId: "req-auto",
    clientTurnId: "11111111-1111-4111-8111-111111111111",
    projectId: "MyMap",
    projectRevision: "revision-3",
    policy: {
      maxWallTimeMillis: 14_400_000,
    },
    progress: {
      elapsedActiveMillis: 60_000,
      readActions: 17,
      writeActions: 9,
      consecutiveNoProgress: 1,
      latestBuild: {
        inputRevision: "revision-3",
        diagnosticsFingerprint: "build-fingerprint",
        errorCount: 2,
        success: false,
        consecutiveNoProgress: 1,
      },
    },
    ...overrides,
  };
}
const modelSettings = {
  provider: "codex" as const,
  models: [
    {
      provider: "codex" as const,
      model: "gpt-default",
      displayName: "GPT Default",
      description: "기본 모델",
      isDefault: true,
      capabilities: {
        vision: true,
        toolCalls: true,
        strictStructuredOutput: true,
        reasoningLevels: ["medium", "high"] as const,
        nativeCompaction: true,
        hostedWebSearch: true,
      },
    },
    {
      provider: "codex" as const,
      model: "gpt-fast",
      displayName: "GPT Fast",
      description: "빠른 모델",
      isDefault: false,
      capabilities: {
        vision: true,
        toolCalls: true,
        strictStructuredOutput: true,
        reasoningLevels: ["low"] as const,
        nativeCompaction: true,
        hostedWebSearch: true,
      },
    },
  ],
  selectedModel: "gpt-default",
  selectedReasoning: { level: "medium" },
};

describe("InstructionBox prompt predictions", () => {
  function setupPrediction() {
    const store = createPanelStore();
    store.wsOpen();
    store.applyStatus({ compiling: false, project: "MyMap" });
    store.applyList({ files: [{ path: "main.eps", ftype: "CUIEps", settable: true }] });
    store.log("you", "고쳐줘");
    store.chatSent();
    store.answerReceived("수정했어");
    const onSend = vi.fn();
    const view = () => (
      <InstructionBox state={store.getState()} onSend={onSend}
        predictionSessionId="session-a"
        modelSettings={{ ...modelSettings, selectedModel: "gpt-fast" }} />
    );
    const { rerender } = render(view());
    const input = screen.getByRole("combobox", { name: "지시 입력" });
    return { store, input, onSend, refresh: () => rerender(view()) };
  }

  it("uses the selected low-capable model and only sends the editable draft on Enter", async () => {
    const invoke = vi.spyOn(transport, "invoke").mockResolvedValue("테스트해줘");
    const { input, onSend } = setupPrediction();
    await screen.findByPlaceholderText(/테스트해줘.*Tab/);
    expect(invoke).toHaveBeenCalledWith("prompt_prediction", expect.objectContaining({
      id: "session-a", model: "gpt-fast", supportsLow: true,
      messages: [["user", "고쳐줘"], ["assistant", "수정했어"]],
    }));
    expect(input).toHaveValue("");
    fireEvent.keyDown(input, { key: "Tab", shiftKey: true });
    fireEvent.keyDown(input, { key: "Tab", keyCode: 229 });
    expect(input).toHaveValue("");
    fireEvent.keyDown(input, { key: "Tab" });
    expect(input).toHaveValue("테스트해줘");
    expect(onSend).not.toHaveBeenCalled();
    fireEvent.keyDown(input, { key: "Enter" });
    expect(onSend).toHaveBeenCalledWith(expect.objectContaining({ text: "테스트해줘" }));
    invoke.mockRestore();
  });

  it.each(["Escape", "typing"])("dismisses a prediction on %s", async (action) => {
    const invoke = vi.spyOn(transport, "invoke").mockResolvedValue("테스트해줘");
    const { input } = setupPrediction();
    await screen.findByPlaceholderText(/테스트해줘/);
    if (action === "Escape") fireEvent.keyDown(input, { key: "Escape" });
    else {
      fireEvent.change(input, { target: { value: "직접 입력" } });
      fireEvent.change(input, { target: { value: "" } });
    }
    fireEvent.keyDown(input, { key: "Tab" });
    expect(input).toHaveValue("");
    expect(invoke).toHaveBeenCalledTimes(1);
    invoke.mockRestore();
  });

  it("cancels pending generation on a new turn and ignores late results", async () => {
    let resolve!: (value: string) => void;
    const pending = new Promise<string>((done) => { resolve = done; });
    const invoke = vi.spyOn(transport, "invoke").mockResolvedValue(null).mockReturnValueOnce(pending);
    const { store, refresh, input } = setupPrediction();
    store.chatSent();
    refresh();
    expect(invoke).toHaveBeenCalledWith("cancel_prompt_prediction", {
      requestId: expect.any(String),
    });
    resolve("이전 추천");
    await pending;
    expect(input.getAttribute("placeholder")).not.toContain("이전 추천");
    invoke.mockRestore();
  });
});

describe("InstructionBox — textarea sizing", () => {
  it("grows with multiline input until the capped height, then scrolls", () => {
    render(<InstructionBox state={readyState()} onSend={noop} />);
    const textarea = screen.getByRole("combobox", { name: "지시 입력" });

    fireEvent.change(textarea, {
      target: {
        value: Array.from({ length: 80 }, (_, index) => `긴 입력 ${index + 1}`).join(
          "\n",
        ),
      },
    });

    expect(textarea).toHaveClass(
      "min-h-16",
      "max-h-48",
      "field-sizing-content",
      "overflow-y-auto",
    );
    expect(textarea).not.toHaveClass("h-16", "max-h-16", "field-sizing-fixed");
  });
});


describe("InstructionBox — send gating (v2)", () => {
  it("enables Send when connected with an open project (ready)", () => {
    render(<InstructionBox state={readyState()} onSend={noop} />);
    expect(screen.getByRole("button", { name: "실행" })).toBeEnabled();
  });

  it("enables Send for an empty-but-open project (no settable-target gate)", () => {
    const store = createPanelStore();
    store.wsOpen();
    store.applyStatus({ compiling: false, project: "MyMap" });
    store.applyList({ files: [] }); // zero files, still open
    render(<InstructionBox state={store.getState()} onSend={noop} />);
    expect(screen.getByRole("button", { name: "실행" })).toBeEnabled();
  });

  it("asks for an interview on one message, then turns the toggle off", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    render(<InstructionBox state={readyState()} onSend={onSend} />);
    const input = screen.getByRole("combobox", { name: "지시 입력" });
    expect(screen.getByRole("button", { name: "스킬 선택" })).toHaveTextContent("스킬");
    await toggleSkill(user, "인터뷰");
    expect(activeSkillTitles()).toEqual(["인터뷰"]);
    await user.click(screen.getByRole("button", { name: "인터뷰 스킬 끄기" }));
    expect(activeSkillTitles()).toEqual([]);
    await toggleSkill(user, "인터뷰");
    await user.type(input, "디펜스 맵 만들어줘");
    await user.click(screen.getByRole("button", { name: "실행" }));
    expect(onSend).toHaveBeenLastCalledWith({
      text: "디펜스 맵 만들어줘",
      attachments: [],
      mentions: [],
      executionMode: "interactive",
      clarify: true,
    });
    expect(activeSkillTitles()).toEqual([]);

    await user.type(input, "계속");
    await user.click(screen.getByRole("button", { name: "실행" }));
    expect(onSend).toHaveBeenLastCalledWith({
      text: "계속",
      attachments: [],
      mentions: [],
      executionMode: "interactive",
    });
  });

  it("disables Send when no project is open", () => {
    const store = createPanelStore();
    store.wsOpen();
    store.applyList({ error: "no project" });
    render(<InstructionBox state={store.getState()} onSend={noop} />);
    expect(screen.getByRole("button", { name: "실행" })).toBeDisabled();
  });

  it("disables Send while busy (thinking)", () => {
    const store = createPanelStore();
    store.wsOpen();
    store.applyList({
      files: [{ path: "main.eps", ftype: "CUIEps", settable: true }],
    });
    store.chatSent(); // thinking
    render(<InstructionBox state={store.getState()} onSend={noop} />);
    expect(screen.getByRole("button", { name: "실행" })).toBeDisabled();
  });

  it("disables Send while the editor is compiling", () => {
    const store = createPanelStore();
    store.wsOpen();
    store.applyList({
      files: [{ path: "main.eps", ftype: "CUIEps", settable: true }],
    });
    store.applyStatus({ compiling: true, project: "MyMap" });
    render(<InstructionBox state={store.getState()} onSend={noop} />);
    expect(screen.getByRole("button", { name: "실행" })).toBeDisabled();
  });
});


describe("InstructionBox — messages sent during a turn", () => {
  function thinkingState(): PanelState {
    const store = createPanelStore();
    store.wsOpen();
    store.applyList({ files: [] });
    store.chatSent();
    return store.getState();
  }

  it("steers the running turn instead of starting another one", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn();
    const onSteer = vi.fn<(p: SteerPayload) => void>();
    render(
      <InstructionBox state={thinkingState()} onSend={onSend} onSteer={onSteer} />,
    );
    await user.type(screen.getByRole("combobox", { name: "지시 입력" }), "빨간색으로");
    await user.click(screen.getByRole("button", { name: "작업 중인 AI에게 전달" }));
    expect(onSend).not.toHaveBeenCalled();
    expect(onSteer).toHaveBeenCalledWith({
      text: "빨간색으로",
      attachments: [],
      mentions: [],
    });
    expect(screen.getByRole("combobox", { name: "지시 입력" })).toHaveValue("");
  });

  it("keeps the per-turn toggles off while a turn runs", () => {
    render(
      <InstructionBox state={thinkingState()} onSend={noop} onSteer={noop} />,
    );
    expect(activeSkillTitles()).toEqual([]);
    expect(screen.getByRole("button", { name: "스킬 선택" })).toBeDisabled();
  });

  it("leaves a pending question to its card", () => {
    const store = createPanelStore();
    store.wsOpen();
    store.applyList({ files: [] });
    store.chatSent();
    store.askReceived("ask-1", [
      { id: "mode", question: "방식을 고르세요.", options: [{ label: "A" }], multi: false },
    ]);
    render(
      <InstructionBox state={store.getState()} onSend={noop} onSteer={noop} />,
    );
    expect(
      screen.queryByRole("button", { name: "작업 중인 AI에게 전달" }),
    ).toBeNull();
    expect(screen.getByRole("button", { name: "실행" })).toBeDisabled();
  });
});

describe("InstructionBox — persistent active-turn feedback", () => {
  it("shows the real activity stage and keeps a stop action beside the prompt", async () => {
    const user = userEvent.setup();
    const store = createPanelStore();
    store.wsOpen();
    store.applyList({ files: [] });
    store.chatSent();
    const onCancel = vi.fn();
    const view = render(
      <InstructionBox
        state={store.getState()}
        onSend={noop}
        onCancel={onCancel}
      />,
    );

    expect(screen.getByTestId("active-turn-status")).toHaveTextContent(
      "작업 준비 중",
    );

    store.agentEvent("reasoning", "확인합니다.");
    view.rerender(
      <InstructionBox
        state={store.getState()}
        onSend={noop}
        onCancel={onCancel}
      />,
    );
    expect(screen.getByTestId("active-turn-status")).toHaveTextContent("추론 중");

    store.agentEvent("tool_call", "search_docs", { callId: "search-call" });
    view.rerender(
      <InstructionBox
        state={store.getState()}
        onSend={noop}
        onCancel={onCancel}
      />,
    );
    expect(screen.getByTestId("active-turn-status")).toHaveTextContent(
      "도구 실행 중 · search_docs",
    );
    await user.click(screen.getByRole("button", { name: "작업 중단" }));
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it("restores a rewound message into the editable prompt", () => {
    render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        draft={{
          text: "수정할 요청",
          attachments: [
            {
              id: "text-1",
              name: "notes.eps",
              mime: "text/plain",
              kind: "text",
              size: 12,
            },
          ],
          mentions: [
            {
              id: "mention-region",
              label: "영역 A",
              mention: {
                kind: "map.region",
                version: 1,
                projectId: "project-a",
                sourceFileSha256: "a".repeat(64),
                mapWidth: 64,
                mapHeight: 64,
                selectionId: "region-a",
                selectionSnapshotHash: "b".repeat(64),
              },
            },
          ],
        }}
      />,
    );

    expect(screen.getByRole("combobox", { name: "지시 입력" })).toHaveValue(
      "수정할 요청",
    );
    expect(screen.getByText("notes.eps")).toBeInTheDocument();
    expect(screen.getByTestId("mention-chips")).toHaveTextContent("@영역 A");
  });
});

describe("InstructionBox — plan_review feedback channel (EUD-074)", () => {
  function planReviewState(): PanelState {
    const store = createPanelStore();
    store.wsOpen();
    store.applyStatus({ compiling: false, project: "MyMap" });
    store.applyList({
      files: [{ path: "main.eps", ftype: "CUIEps", settable: true }],
    });
    store.chatSent();
    store.planReceived("# 계획", 1);
    return store.getState(); // plan_review
  }

  it("keeps Send ENABLED during plan_review (the input is the feedback channel)", () => {
    render(<InstructionBox state={planReviewState()} onSend={noop} />);
    expect(screen.getByRole("button", { name: "실행" })).toBeEnabled();
  });

  it("offers no interview while the input is plan feedback", () => {
    render(<InstructionBox state={planReviewState()} onSend={noop} />);
    expect(screen.getByRole("button", { name: "스킬 선택" })).toBeDisabled();
    expect(activeSkillTitles()).toEqual([]);
  });

  it("switches the placeholder to the plan-feedback guidance", () => {
    render(<InstructionBox state={planReviewState()} onSend={noop} />);
    const ta = screen.getByRole("combobox", { name: "지시 입력" });
    expect(ta).toHaveAttribute(
      "placeholder",
      expect.stringContaining("계획"),
    );
  });
});

describe("InstructionBox — chat payload (v2)", () => {
  it("captures an explicit skill selection from the + picker without altering raw text", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    render(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        projectIdentity="luck-defense-test"
        skills={SKILLS}
      />,
    );

    expect(activeSkillTitles()).toEqual([]);
    await toggleSkill(user, "운빨 디펜스 제작");
    expect(activeSkillTitles()).toEqual(["운빨 디펜스 제작"]);
    expect(screen.getByRole("combobox", { name: "지시 입력" })).toHaveAttribute(
      "placeholder",
      "운빨 디펜스를 어떻게 만들까요?",
    );
    await user.type(screen.getByRole("combobox", { name: "지시 입력" }), "만들어줘");
    await user.click(screen.getByRole("button", { name: "실행" }));

    expect(onSend).toHaveBeenCalledWith({
      text: "만들어줘",
      attachments: [],
      mentions: [],
      executionMode: "interactive",
      skillSelections: { "luck-defense": true },
    });
  });

  it("lists registry skills in the picker and keeps several active at once", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    render(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        projectIdentity="multi-skill-test"
        skills={SKILLS}
      />,
    );

    await user.click(screen.getByRole("button", { name: "스킬 선택" }));
    const items = await screen.findAllByRole("menuitemcheckbox");
    expect(items.map((item) => item.textContent)).toEqual([
      "인터뷰",
      "운빨 디펜스 제작Create or revise a luck-based defense game.",
      "맵 용량 최적화Reduce MPQ block-table usage without gameplay changes.",
    ]);
    expect(items[2]).toHaveAttribute("aria-checked", "false");
    await user.click(items[2]!);
    // Picking a skill closes the menu at once.
    expect(screen.queryByRole("menuitemcheckbox")).not.toBeInTheDocument();

    expect(activeSkillTitles()).toEqual(["맵 용량 최적화"]);
    expect(screen.getByRole("combobox", { name: "지시 입력" })).toHaveAttribute(
      "placeholder",
      expect.stringContaining("무엇을 만들까요?"),
    );
    await toggleSkill(user, "운빨 디펜스 제작");
    expect(activeSkillTitles()).toEqual(["운빨 디펜스 제작", "맵 용량 최적화"]);
    await user.type(screen.getByRole("combobox", { name: "지시 입력" }), "용량 줄여줘");
    await user.click(screen.getByRole("button", { name: "실행" }));

    expect(onSend).toHaveBeenCalledWith({
      text: "용량 줄여줘",
      attachments: [],
      mentions: [],
      executionMode: "interactive",
      skillSelections: { "luck-defense": true, "map-capacity": true },
    });
  });

  it("drops the chip once the message is sent and shows it again when that message is edited", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    const view = render(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        projectIdentity="chip-after-send"
        skills={SKILLS}
      />,
    );

    await toggleSkill(user, "운빨 디펜스 제작");
    expect(activeSkillTitles()).toEqual(["운빨 디펜스 제작"]);
    await user.type(screen.getByRole("combobox", { name: "지시 입력" }), "만들어줘");
    await user.click(screen.getByRole("button", { name: "실행" }));
    expect(activeSkillTitles()).toEqual([]);

    // The skill was for that message only: the picker no longer checks it.
    await user.click(screen.getByRole("button", { name: "스킬 선택" }));
    expect(
      await screen.findByRole("menuitemcheckbox", { name: /운빨 디펜스 제작/ }),
    ).toHaveAttribute("aria-checked", "false");
    await user.keyboard("{Escape}");

    view.rerender(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        projectIdentity="chip-after-send"
        skills={SKILLS}
        draft={onSend.mock.calls[0]![0]}
      />,
    );
    expect(activeSkillTitles()).toEqual(["운빨 디펜스 제작"]);
  });

  it("opens the picker and toggles a skill from the keyboard", async () => {
    const user = userEvent.setup();
    render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        projectIdentity="keyboard-skill-test"
        skills={SKILLS}
      />,
    );

    screen.getByRole("button", { name: "스킬 선택" }).focus();
    await user.keyboard("{Enter}");
    const first = await screen.findByRole("menuitemcheckbox", {
      name: /운빨 디펜스 제작/,
    });
    first.focus();
    await user.keyboard(" ");
    expect(screen.queryByRole("menuitemcheckbox")).not.toBeInTheDocument();
    expect(activeSkillTitles()).toEqual(["운빨 디펜스 제작"]);
  });

  it("disables the picker during plan feedback", () => {
    const planReview = createPanelStore();
    planReview.wsOpen();
    planReview.applyStatus({ compiling: false, project: "MyMap" });
    planReview.applyList({
      files: [{ path: "main.eps", ftype: "CUIEps", settable: true }],
    });
    planReview.chatSent();
    planReview.planReceived("# 계획", 1);
    render(
      <InstructionBox
        state={planReview.getState()}
        onSend={noop}
        projectIdentity="plan-review-skill"
        skills={SKILLS}
      />,
    );
    expect(screen.getByRole("button", { name: "스킬 선택" })).toBeDisabled();
  });

  it("sends no hidden luck-defense ON before the registry loads", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    localStorage.setItem(
      "eud-agent:skills:unloaded-registry",
      JSON.stringify(["luck-defense", "map-capacity"]),
    );
    const view = render(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        projectIdentity="unloaded-registry"
      />,
    );

    expect(screen.getByRole("button", { name: "스킬 선택" })).toBeEnabled();
    expect(activeSkillTitles()).toEqual([]);
    await user.type(screen.getByRole("combobox", { name: "지시 입력" }), "계속");
    await user.click(screen.getByRole("button", { name: "실행" }));
    expect(onSend).toHaveBeenLastCalledWith({
      text: "계속",
      attachments: [],
      mentions: [],
      executionMode: "interactive",
    });

    view.rerender(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        projectIdentity="unloaded-registry"
        skills={SKILLS}
      />,
    );
    expect(activeSkillTitles()).toEqual([]);
  });

  it("hides and disables skills in sessions that ignore them", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    localStorage.setItem(
      "eud-agent:skills:map-session-skill",
      JSON.stringify(["luck-defense"]),
    );
    render(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        projectIdentity="map-session-skill"
        skills={SKILLS}
        skillsAvailable={false}
      />,
    );

    const picker = screen.getByRole("button", { name: "스킬 선택" });
    await user.click(picker);
    expect(await screen.findByRole("menuitemcheckbox")).toHaveTextContent("인터뷰");
    await user.keyboard("{Escape}");
    expect(activeSkillTitles()).toEqual([]);
    expect(screen.getByRole("combobox", { name: "지시 입력" })).toHaveAttribute(
      "placeholder",
      expect.stringContaining("무엇을 만들까요?"),
    );
    await user.type(screen.getByRole("combobox", { name: "지시 입력" }), "지형 수정");
    await user.click(screen.getByRole("button", { name: "실행" }));
    expect(onSend).toHaveBeenCalledWith({
      text: "지형 수정",
      attachments: [],
      mentions: [],
      executionMode: "interactive",
    });
  });

  it("drops a pending skill when the project changes", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    const view = render(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        projectIdentity="project-a-skill"
        skills={SKILLS}
      />,
    );
    await toggleSkill(user, "운빨 디펜스 제작");

    view.rerender(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        projectIdentity="project-b-skill"
        skills={SKILLS}
      />,
    );
    expect(activeSkillTitles()).toEqual([]);
    await user.type(screen.getByRole("combobox", { name: "지시 입력" }), "다른 프로젝트");
    await user.click(screen.getByRole("button", { name: "실행" }));
    expect(onSend).toHaveBeenCalledWith({
      text: "다른 프로젝트",
      attachments: [],
      mentions: [],
      executionMode: "interactive",
    });
  });

  it("sends explicit OFF once from a removed chip, then omits an unchanged OFF selection", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    render(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        projectIdentity="luck-defense-off-test"
        skills={SKILLS}
      />,
    );

    await toggleSkill(user, "운빨 디펜스 제작");
    await user.click(screen.getByRole("button", { name: "운빨 디펜스 제작 스킬 끄기" }));
    expect(activeSkillTitles()).toEqual([]);
    await user.type(screen.getByRole("combobox", { name: "지시 입력" }), "계속");
    await user.click(screen.getByRole("button", { name: "실행" }));
    await user.type(screen.getByRole("combobox", { name: "지시 입력" }), "상태 확인");
    await user.click(screen.getByRole("button", { name: "실행" }));

    expect(onSend).toHaveBeenNthCalledWith(1, {
      text: "계속",
      attachments: [],
      mentions: [],
      executionMode: "interactive",
      skillSelections: { "luck-defense": false },
    });
    expect(onSend).toHaveBeenNthCalledWith(2, {
      text: "상태 확인",
      attachments: [],
      mentions: [],
      executionMode: "interactive",
    });
  });

  it("sends a skill only with the message it was picked for, never with a later one or a new session", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    // Selections an older version kept per project are ignored.
    localStorage.setItem(
      "eud-agent:skills:one-message-skill",
      JSON.stringify(["luck-defense"]),
    );
    localStorage.setItem("eud-agent:skill:luck-defense:one-message-skill", "true");
    const box = (scope: string) => (
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        projectIdentity="one-message-skill"
        scopeIdentity={scope}
        skills={SKILLS}
      />
    );
    const send = async (text: string) => {
      await user.type(screen.getByRole("combobox", { name: "지시 입력" }), text);
      await user.click(screen.getByRole("button", { name: "실행" }));
    };
    const first = render(box("session-a"));
    await toggleSkill(user, "맵 용량 최적화");
    await send("용량 줄여줘");
    await send("왜 그렇게 했어?");
    first.rerender(box("session-b"));
    await send("새 세션 요청");
    first.unmount();
    render(box("session-c"));
    await send("다시 연 뒤 요청");

    expect(onSend.mock.calls.map(([payload]) => payload.skillSelections)).toEqual([
      { "map-capacity": true },
      undefined,
      undefined,
      undefined,
    ]);
  });

  it("keeps a captured OFF directive of a restored message", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    render(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        projectIdentity="retry-on-test"
        skills={SKILLS}
        draft={{
          text: "재시도",
          attachments: [],
          mentions: [],
          executionMode: "interactive",
          clientTurnId: "99999999-9999-4999-8999-999999999999",
          skillSelections: { "luck-defense": false },
        }}
      />,
    );

    expect(activeSkillTitles()).toEqual([]);
    await user.click(screen.getByRole("button", { name: "실행" }));

    expect(onSend).toHaveBeenCalledWith({
      text: "재시도",
      attachments: [],
      mentions: [],
      executionMode: "interactive",
      clientTurnId: "99999999-9999-4999-8999-999999999999",
      skillSelections: { "luck-defense": false },
    });
  });

  it("sends the trimmed instruction text as {text}", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    render(<InstructionBox state={readyState()} onSend={onSend} />);
    await user.type(screen.getByRole("combobox", { name: "지시 입력" }), "트리거 추가");
    await user.click(screen.getByRole("button", { name: "실행" }));
    expect(onSend).toHaveBeenCalledWith({
      text: "트리거 추가",
      attachments: [],
      mentions: [],
      executionMode: "interactive",
    });
  });

  it("does not send empty / whitespace-only text", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    render(<InstructionBox state={readyState()} onSend={onSend} />);
    await user.type(screen.getByRole("combobox", { name: "지시 입력" }), "   ");
    await user.click(screen.getByRole("button", { name: "실행" }));
    expect(onSend).not.toHaveBeenCalled();
  });
  it("sends a mention-only request with the opaque backend snapshot", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    const mention = {
      resourceKey: "map.region:region-a",
      kind: "map.region" as const,
      label: "영역 A",
      detail: "저장된 영역 · 사각형",
      mention: {
        kind: "map.region" as const,
        version: 1 as const,
        projectId: "project-a",
        sourceFileSha256: "a".repeat(64),
        mapWidth: 64,
        mapHeight: 64,
        selectionId: "region-a",
        selectionSnapshotHash: "b".repeat(64),
      },
    };
    render(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        onMentionSearch={async () => ({
          schema: "eud-mention-search/1",
          results: [mention],
          truncated: false,
        })}
      />,
    );

    await user.type(screen.getByRole("combobox", { name: "지시 입력" }), "@");
    await user.click(await screen.findByRole("option", { name: /@영역 A/ }));
    await user.click(screen.getByRole("button", { name: "실행" }));

    expect(onSend).toHaveBeenCalledWith({
      text: "",
      attachments: [],
      mentions: [
        expect.objectContaining({
          label: "영역 A",
          mention: mention.mention,
        }),
      ],
      executionMode: "interactive",
    });
  });
});


describe("InstructionBox — attachments", () => {
  const imageAttachment = {
    id: "image-1",
    name: "screenshot.png",
    mime: "image/png",
    kind: "image" as const,
    size: 4,
    previewUrl: "data:image/png;base64,iVBORw0KGgo=",
  };
  const audioAttachment = {
    id: "audio-1",
    name: "battle-theme.flac",
    mime: "audio/flac",
    kind: "audio" as const,
    size: 4 * 1024 * 1024,
  };

  it("stages a picked image, renders a removable chip, and sends it with the text", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    const onStageAttachment = vi.fn().mockResolvedValue(imageAttachment);
    const onDiscardAttachment = vi.fn().mockResolvedValue(undefined);
    render(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        onStageAttachment={onStageAttachment}
        onDiscardAttachment={onDiscardAttachment}
      />,
    );

    const file = new File(["png!"], "screenshot.png", { type: "image/png" });
    await user.upload(screen.getByLabelText("파일 첨부"), file);

    expect(onStageAttachment).toHaveBeenCalledWith(file);
    expect(screen.getByText("screenshot.png")).toBeInTheDocument();

    await user.type(screen.getByRole("combobox", { name: "지시 입력" }), "이 화면을 봐줘");
    await user.click(screen.getByRole("button", { name: "실행" }));
    expect(onSend).toHaveBeenCalledWith({
      text: "이 화면을 봐줘",
      attachments: [imageAttachment],
      mentions: [],
      executionMode: "interactive",
    });
  });

  it("attaches a project file picked from @ search through the staging path", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    const textAttachment = {
      id: "text-1",
      name: "main.eps",
      mime: "text/plain",
      kind: "text" as const,
      size: 2,
    };
    const projectFile = { workspaceId: "w", path: "src/main.eps", size: 2 };
    const read = new File(["hi"], "main.eps");
    const onStageAttachment = vi.fn().mockResolvedValue(textAttachment);
    const onReadProjectFile = vi.fn().mockResolvedValue(read);
    render(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        onStageAttachment={onStageAttachment}
        onProjectFileSearch={vi.fn().mockResolvedValue([projectFile])}
        onReadProjectFile={onReadProjectFile}
      />,
    );

    const input = screen.getByRole("combobox", { name: "지시 입력" });
    await user.type(input, "@main");
    await user.click(await screen.findByRole("option", { name: /@main\.eps/ }));

    expect(onReadProjectFile).toHaveBeenCalledWith(projectFile);
    expect(onStageAttachment).toHaveBeenCalledWith(read);
    expect(await screen.findByText("main.eps")).toBeInTheDocument();
    expect(input).toHaveValue("");
    await user.type(input, "검토해줘");
    await user.click(screen.getByRole("button", { name: "실행" }));
    expect(onSend).toHaveBeenCalledWith({
      text: "검토해줘",
      attachments: [textAttachment],
      mentions: [],
      executionMode: "interactive",
    });
  });

  it("allows an attachment-only message", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(p: ChatPayload) => void>();
    render(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        onStageAttachment={vi.fn().mockResolvedValue(imageAttachment)}
      />,
    );

    await user.upload(
      screen.getByLabelText("파일 첨부"),
      new File(["png!"], "screenshot.png", { type: "image/png" }),
    );
    await user.click(screen.getByRole("button", { name: "실행" }));

    expect(onSend).toHaveBeenCalledWith({
      text: "",
      attachments: [imageAttachment],
      mentions: [],
      executionMode: "interactive",
    });
  });

  it("accepts and sends an attachment-only audio file without an image preview", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(payload: ChatPayload) => void>();
    render(
      <InstructionBox
        state={readyState()}
        onSend={onSend}
        onStageAttachment={vi.fn().mockResolvedValue(audioAttachment)}
      />,
    );
    const picker = screen.getByLabelText("파일 첨부");
    expect(picker).toHaveAttribute("accept", expect.stringContaining("audio/*"));
    await user.upload(
      picker,
      new File(["fLaC"], "battle-theme.flac", { type: "audio/flac" }),
    );
    expect(screen.getByText("battle-theme.flac")).toBeInTheDocument();
    expect(screen.queryByRole("img")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "실행" }));
    expect(onSend).toHaveBeenCalledWith({
      text: "",
      attachments: [audioAttachment],
      mentions: [],
      executionMode: "interactive",
    });
  });

  it("rejects staged audio above the 128 MiB turn aggregate and discards it", async () => {
    const user = userEvent.setup();
    const onDiscardAttachment = vi.fn().mockResolvedValue(undefined);
    const staged = [1, 2, 3].map((index) => ({
      ...audioAttachment,
      id: `audio-${index}`,
      name: `audio-${index}.wav`,
      size: 64 * 1024 * 1024,
    }));
    const onStageAttachment = vi
      .fn()
      .mockResolvedValueOnce(staged[0])
      .mockResolvedValueOnce(staged[1])
      .mockResolvedValueOnce(staged[2]);
    render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        onStageAttachment={onStageAttachment}
        onDiscardAttachment={onDiscardAttachment}
      />,
    );
    await user.upload(screen.getByLabelText("파일 첨부"), [
      new File(["a"], "audio-1.wav", { type: "audio/wav" }),
      new File(["b"], "audio-2.wav", { type: "audio/wav" }),
      new File(["c"], "audio-3.wav", { type: "audio/wav" }),
    ]);
    expect(await screen.findByRole("alert")).toHaveTextContent("합계 128MB");
    expect(onDiscardAttachment).toHaveBeenCalledWith("audio-3");
    expect(screen.getByText("audio-1.wav")).toBeInTheDocument();
    expect(screen.getByText("audio-2.wav")).toBeInTheDocument();
    expect(screen.queryByText("audio-3.wav")).not.toBeInTheDocument();
  });

  it("accepts dropped files and pasted clipboard images", async () => {
    const stagedText = {
      id: "text-1",
      name: "notes.txt",
      mime: "text/plain",
      kind: "text" as const,
      size: 5,
    };
    const onStageAttachment = vi
      .fn()
      .mockResolvedValueOnce(stagedText)
      .mockResolvedValueOnce(imageAttachment);
    render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        onStageAttachment={onStageAttachment}
      />,
    );

    const dropFile = new File(["notes"], "notes.txt", { type: "text/plain" });
    fireEvent.drop(screen.getByTestId("prompt-drop-zone"), {
      dataTransfer: { files: [dropFile] },
    });
    await screen.findByText("notes.txt");

    const pastedImage = new File(["png!"], "clipboard.png", {
      type: "image/png",
    });
    fireEvent.paste(screen.getByRole("combobox", { name: "지시 입력" }), {
      clipboardData: { files: [pastedImage] },
    });
    await screen.findByText("screenshot.png");

    expect(onStageAttachment).toHaveBeenNthCalledWith(1, dropFile);
    expect(onStageAttachment).toHaveBeenNthCalledWith(2, pastedImage);
  });

  it("removes a staged attachment and deletes its draft", async () => {
    const user = userEvent.setup();
    const onDiscardAttachment = vi.fn().mockResolvedValue(undefined);
    render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        onStageAttachment={vi.fn().mockResolvedValue(imageAttachment)}
        onDiscardAttachment={onDiscardAttachment}
      />,
    );
    await user.upload(
      screen.getByLabelText("파일 첨부"),
      new File(["png!"], "screenshot.png", { type: "image/png" }),
    );

    await user.click(
      screen.getByRole("button", { name: "screenshot.png 첨부 제거" }),
    );

    expect(onDiscardAttachment).toHaveBeenCalledWith("image-1");
    expect(screen.queryByText("screenshot.png")).not.toBeInTheDocument();
  });
});

describe("InstructionBox — provider-bound model settings", () => {
  it("shows the model and reasoning in one control without a provider badge", () => {
    render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        modelSettings={modelSettings}
        onModelSettingsChange={noop}
      />,
    );
    expect(screen.queryByText("Codex")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "세션 모델" })).toHaveTextContent(
      "GPT Default",
    );
    expect(screen.getByRole("button", { name: "세션 모델" })).toHaveTextContent(
      "보통",
    );
  });

  it("uses the supported level when changing models", async () => {
    const onChange = vi.fn();
    render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        modelSettings={modelSettings}
        onModelSettingsChange={onChange}
      />,
    );
    await userEvent.click(screen.getByRole("button", { name: "세션 모델" }));
    await userEvent.click(screen.getByRole("button", { name: /GPT Fast/ }));
    expect(onChange).toHaveBeenCalledWith("gpt-fast", { level: "low" }, "codex");
  });

  it("distinguishes identical IDs across providers and keeps the reasoning choices open", async () => {
    const onChange = vi.fn();
    const claude = { ...modelSettings.models[0], provider: "claude-code" as const, displayName: "Claude Opus" };
    const settings = { ...modelSettings, models: [...modelSettings.models, claude] };
    const view = render(<InstructionBox state={readyState()} onSend={noop}
      modelSettings={settings} onModelSettingsChange={onChange} />);
    await userEvent.click(screen.getByRole("button", { name: "세션 모델" }));
    await userEvent.click(screen.getByRole("button", { name: /Claude Opus/ }));
    expect(onChange).toHaveBeenCalledWith("gpt-default", { level: "medium" }, "claude-code");
    view.rerender(<InstructionBox state={readyState()} onSend={noop}
      modelSettings={{ ...settings, provider: "claude-code" }} onModelSettingsChange={onChange} />);
    expect(screen.getByRole("button", { name: /Claude Opus/ })).toHaveAttribute("aria-pressed", "true");
    await userEvent.click(screen.getByRole("button", { name: "높음" }));
    expect(onChange).toHaveBeenLastCalledWith("gpt-default", { level: "high" }, "claude-code");
  });

  it("changes reasoning without changing the selected model", async () => {
    const onChange = vi.fn();
    render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        modelSettings={modelSettings}
        onModelSettingsChange={onChange}
      />,
    );
    await userEvent.click(screen.getByRole("button", { name: "세션 모델" }));
    await userEvent.click(screen.getByRole("button", { name: "높음" }));
    expect(onChange).toHaveBeenCalledWith("gpt-default", { level: "high" }, "codex");
  });

  it("accepts a direct Ollama model name in the picker", async () => {
    const onChange = vi.fn();
    const ollamaSettings = {
      provider: "ollama" as const,
      models: [
        {
          ...modelSettings.models[0],
          provider: "ollama" as const,
          model: "qwen3:8b",
          displayName: "qwen3:8b",
          capabilities: {
            ...modelSettings.models[0].capabilities,
            reasoningLevels: ["none", "low", "medium", "high", "max"] as const,
          },
        },
      ],
      selectedModel: "qwen3:8b",
      selectedReasoning: undefined,
    };
    render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        modelSettings={ollamaSettings}
        onModelSettingsChange={onChange}
      />,
    );
    await userEvent.click(screen.getByRole("button", { name: "세션 모델" }));
    const input = screen.getByRole("textbox", { name: "세션 모델" });
    await userEvent.clear(input);
    await userEvent.type(input, "gpt-oss:20b{enter}");
    expect(onChange).toHaveBeenCalledWith("gpt-oss:20b", undefined, "ollama");
  });

  it("lets the user replace a configured model missing from the live catalog", async () => {
    const onChange = vi.fn();
    render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        modelSettings={{ ...modelSettings, selectedModel: "gpt-retired" }}
        onModelSettingsChange={onChange}
        onModelSettingsReload={noop}
      />,
    );
    const modelSelect = screen.getByRole("button", { name: "세션 모델" });
    expect(modelSelect).toHaveTextContent("모델 선택");
    expect(
      screen.queryByRole("button", { name: "제공자 모델 다시 불러오기" }),
    ).not.toBeInTheDocument();

    await userEvent.click(modelSelect);
    await userEvent.click(screen.getByRole("button", { name: /GPT Default/ }));
    expect(onChange).toHaveBeenCalledWith("gpt-default", { level: "medium" }, "codex");
  });

  it("offers a provider-neutral retry control when the catalog is unavailable", async () => {
    const onReload = vi.fn();
    render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        modelSettings={null}
        onModelSettingsReload={onReload}
      />,
    );
    await userEvent.click(
      screen.getByRole("button", { name: "제공자 모델 다시 불러오기" }),
    );
    expect(onReload).toHaveBeenCalledOnce();
  });

  it("locks selectors while a settings save is in flight", () => {
    render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        modelSettings={modelSettings}
        modelSettingsBusy
        onModelSettingsChange={noop}
      />,
    );
    expect(screen.getByRole("button", { name: "세션 모델" })).toBeDisabled();
  });
});

describe("InstructionBox — 장시간 작업", () => {
  it("offers only the ordinary run action in the composer", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn<(payload: ChatPayload) => void>();
    render(<InstructionBox state={readyState()} onSend={onSend} />);
    const input = screen.getByRole("combobox", { name: "지시 입력" });

    expect(
      screen.queryByRole("button", { name: "장시간 작업 실행" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("combobox", { name: "장시간 작업 실행 한도" }),
    ).not.toBeInTheDocument();

    await user.type(input, "일반 작업");
    await user.click(screen.getByRole("button", { name: "실행" }));
    expect(onSend).toHaveBeenLastCalledWith({
      text: "일반 작업",
      attachments: [],
      mentions: [],
      executionMode: "interactive",
    });
  });

  it("shows live progress and exposes pause and stop without conflating turn cancel", async () => {
    const onPause = vi.fn();
    const onStop = vi.fn();
    const { container } = render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        autonomousRun={autonomousRun("running", {
          blocker: "현재 revision의 build_run이 필요합니다.",
        })}
        onAutonomousPause={onPause}
        onAutonomousStop={onStop}
      />,
    );

    expect(screen.getByText("장시간 작업 실행 중")).toBeInTheDocument();
    expect(screen.getByText("반복 3")).toBeInTheDocument();
    expect(screen.getByText(/읽기 17 · 쓰기 9/)).toBeInTheDocument();
    expect(screen.getByText(/최근 빌드 오류 2개/)).toBeInTheDocument();
    expect(screen.getByText(/현재 revision의 build_run/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "실행" })).toBeDisabled();
    expect(
      screen.queryByRole("button", { name: "작업 중단" }),
    ).not.toBeInTheDocument();
    const status = container.querySelector('[data-testid="active-turn-status"]');
    expect(status).toHaveClass("flex-wrap");
    expect(status).not.toHaveClass("border");
    const frame = screen.getByTestId("prompt-drop-zone");
    expect(frame).toContainElement(status as HTMLElement);
    expect(frame).toContainElement(screen.getByRole("button", { name: "실행" }));
    expect(frame).not.toHaveClass("border-t");

    await userEvent.click(
      screen.getByRole("button", { name: "장시간 작업 일시 중지" }),
    );
    await userEvent.click(
      screen.getByRole("button", { name: "장시간 작업 중단" }),
    );
    expect(onPause).toHaveBeenCalledOnce();
    expect(onStop).toHaveBeenCalledOnce();
  });

  it("offers explicit resume after restart and retains the stop action", async () => {
    const onResume = vi.fn();
    const onStop = vi.fn();
    render(
      <InstructionBox
        state={readyState()}
        onSend={noop}
        autonomousRun={autonomousRun("paused_after_restart", {
          pauseReason: "restart",
          blocker: "앱 재시작 후 명시적으로 계속해야 합니다.",
        })}
        onAutonomousResume={onResume}
        onAutonomousStop={onStop}
      />,
    );

    expect(screen.getByText("앱 재시작 후 일시 중지")).toBeInTheDocument();
    await userEvent.click(
      screen.getByRole("button", { name: "장시간 작업 계속" }),
    );
    expect(onResume).toHaveBeenCalledOnce();
    expect(
      screen.getByRole("button", { name: "장시간 작업 중단" }),
    ).toBeEnabled();
  });
});

describe("InstructionBox — session context usage", () => {
  it("shows current context and cumulative usage through the Context hover card", async () => {
    const user = userEvent.setup();
    const store = createPanelStore();
    store.wsOpen();
    store.applyList({ files: [] });
    store.contextUsageReceived({
      last: {
        inputTokens: 31_000,
        cachedInputTokens: 24_000,
        cacheWriteInputTokens: 0,
        outputTokens: 1_200,
        reasoningOutputTokens: 800,
        totalTokens: 32_200,
      },
      total: {
        inputTokens: 52_000,
        cachedInputTokens: 40_000,
        cacheWriteInputTokens: 600,
        outputTokens: 2_100,
        reasoningOutputTokens: 1_300,
        totalTokens: 54_100,
      },
      modelContextWindow: 128_000,
    });

    render(<InstructionBox state={store.getState()} onSend={noop} />);
    const trigger = screen.getByRole("button", {
      name: /컨텍스트 .* 사용/,
    });
    await user.hover(trigger);

    expect(await screen.findByText("현재 컨텍스트")).toBeInTheDocument();
    expect(screen.getByText("32.2K / 128K")).toBeInTheDocument();
    expect(screen.getByText("세션 누적")).toBeInTheDocument();
    expect(screen.getByText("캐시 입력")).toBeInTheDocument();
    expect(screen.getByText("캐시 쓰기")).toBeInTheDocument();
    expect(screen.queryByText(/Total cost/i)).not.toBeInTheDocument();
  });

  it("does not guess a percentage without a model context window", () => {
    const store = createPanelStore();
    store.contextUsageReceived({
      last: {
        inputTokens: 1,
        cachedInputTokens: 0,
        cacheWriteInputTokens: 0,
        outputTokens: 0,
        reasoningOutputTokens: 0,
        totalTokens: 1,
      },
      total: {
        inputTokens: 1,
        cachedInputTokens: 0,
        cacheWriteInputTokens: 0,
        outputTokens: 0,
        reasoningOutputTokens: 0,
        totalTokens: 1,
      },
      modelContextWindow: null,
    });

    render(<InstructionBox state={store.getState()} onSend={noop} />);
    expect(screen.getByText("1 토큰")).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /컨텍스트 .* 사용/ }),
    ).not.toBeInTheDocument();
  });
});

describe("InstructionBox — InputGroup composition (EUD-066 layout contract)", () => {
  // The InputGroup column layout depends on CSS `:has(> ...)` DIRECT-child
  // selectors (`has-[>[data-align=block-end]]:flex-col` / `:h-auto` in
  // ui/input-group.tsx). `:has(>)` is DOM-structural — a footer nested inside
  // the `display: contents` PromptInputBody does NOT match, leaving the group
  // a fixed-height flex ROW: the textarea collapses to ~24px and renders its
  // placeholder vertically (live defect, EUD-066). jsdom cannot do layout, so
  // this pins the DOM STRUCTURE the selectors require.
  it("renders the footer addon as a DIRECT child of the input group", () => {
    const { container } = render(
      <InstructionBox state={readyState()} onSend={noop} />,
    );
    const group = container.querySelector('[data-slot="input-group"]');
    expect(group).not.toBeNull();
    // Iterate direct children instead of `:scope >` (jsdom's selector engine
    // does not reliably support `:scope` with attribute compounds).
    const directAddon = Array.from(group!.children).find(
      (c) =>
        c.getAttribute("data-slot") === "input-group-addon" &&
        c.getAttribute("data-align") === "block-end",
    );
    expect(directAddon).not.toBeUndefined();
  });
});

describe("InstructionBox — RAG warmup gate", () => {
  // While the RAG model loads the store gates canSend off; the box must also
  // disable the TEXTAREA (no typing before the model is ready — user decision)
  // and explain why via the placeholder.
  function loadingState(): PanelState {
    const store = createPanelStore();
    store.wsOpen();
    store.applyList({
      files: [{ path: "main.eps", ftype: "CUIEps", settable: true }],
    });
    store.ragWarmupChanged("loading");
    return store.getState();
  }

  it("disables Send + the textarea with a guide placeholder while loading", () => {
    render(<InstructionBox state={loadingState()} onSend={noop} />);
    expect(screen.getByRole("button", { name: "실행" })).toBeDisabled();
    const textarea = screen.getByRole("combobox", { name: "지시 입력" });
    expect(textarea).toBeDisabled();
    expect(textarea).toHaveAttribute(
      "placeholder",
      expect.stringContaining("RAG 모델 준비 중"),
    );
  });

  it("re-enables once warmup completes", () => {
    const store = createPanelStore();
    store.wsOpen();
    store.applyList({
      files: [{ path: "main.eps", ftype: "CUIEps", settable: true }],
    });
    store.ragWarmupChanged("loading");
    store.ragWarmupChanged("ready");
    render(<InstructionBox state={store.getState()} onSend={noop} />);
    expect(screen.getByRole("button", { name: "실행" })).toBeEnabled();
    expect(screen.getByRole("combobox", { name: "지시 입력" })).toBeEnabled();
  });
});
