/**
 * Header (features/06 ## Behaviors → Status visibility): title, project name
 * (from status), connection-state transitions (연결 중 → 연결됨 → 재연결 중),
 * and RAG model state with elapsed seconds while loading. Korean labels.
 *
 * Contract (Step B implements `@/components/Header`):
 *   export type RagState = "idle" | "loading" | "ready" | "unavailable";
 *   export interface HeaderProps {
 *     project: string;        // "" when no project / unknown
 *     connected: boolean;     // store.connected (derived)
 *     phase: Phase;           // for connecting/retry wording
 *     rag?: { state: RagState; elapsedSec?: number };  // RAG visibility
 *   }
 *   export function Header(props): JSX.Element;
 *
 * Connection wording (Korean): connected → "연결됨"; phase "retry" →
 * "재연결 중…"; otherwise (connecting) → "연결 중…".
 * RAG wording: loading → "RAG: 로드 중 {n}초" (elapsed via progress.formatElapsed);
 * ready → "RAG: 준비됨"; unavailable → "RAG: 불가"; idle → no RAG pill.
 */
import { describe, it, expect, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Header } from "@/components/Header";

describe("Header — title + project + connection", () => {
  it("shows the app title in Korean", () => {
    render(<Header project="" connected={false} phase="connecting" />);
    expect(screen.getByText("EUD 에이전트")).toBeInTheDocument();
  });

  it("shows the project name from status when present", () => {
    render(<Header project="MyMap" connected={true} phase="ready" />);
    expect(screen.getByText("MyMap")).toBeInTheDocument();
  });

  it("shows '연결됨' when connected", () => {
    render(<Header project="MyMap" connected={true} phase="ready" />);
    expect(screen.getByText("연결됨")).toBeInTheDocument();
  });

  it("shows '재연결 중…' in the retry phase", () => {
    render(<Header project="" connected={false} phase="retry" />);
    expect(screen.getByText("재연결 중…")).toBeInTheDocument();
  });

  it("shows '연결 중…' while connecting", () => {
    render(<Header project="" connected={false} phase="connecting" />);
    expect(screen.getByText("연결 중…")).toBeInTheDocument();
  });
});

describe("Header — native project status", () => {
  it("appends '· 프로젝트 없음' when native storage is available without a project", () => {
    render(
      <Header
        project=""
        connected={true}
        phase="ready"
        projectAvailable={true}
        hasProject={false}
      />,
    );
    expect(screen.getByText("연결됨 · 프로젝트 없음")).toBeInTheDocument();
  });

  it("shows plain '연결됨' when a native project is open", () => {
    render(
      <Header
        project="MyMap"
        connected={true}
        phase="ready"
        projectAvailable={true}
        hasProject={true}
      />,
    );
    expect(screen.getByText("연결됨")).toBeInTheDocument();
    expect(screen.queryByText(/프로젝트 없음/)).not.toBeInTheDocument();
  });

  it("leaves project unavailability to the dedicated notice", () => {
    render(
      <Header
        project=""
        connected={true}
        phase="ready"
        projectAvailable={false}
        hasProject={false}
      />,
    );
    expect(screen.getByText("연결됨")).toBeInTheDocument();
    expect(screen.queryByText(/프로젝트 없음/)).not.toBeInTheDocument();
  });
});

describe("Header — RAG state visibility", () => {
  it("shows no RAG pill when idle (or rag prop omitted)", () => {
    render(<Header project="" connected={true} phase="ready" />);
    expect(screen.queryByText(/RAG/)).not.toBeInTheDocument();
  });

  it("shows the elapsed seconds while RAG is loading", () => {
    render(
      <Header
        project=""
        connected={true}
        phase="ready"
        rag={{ state: "loading", elapsedSec: 7 }}
      />,
    );
    const pill = screen.getByText(/RAG/);
    expect(pill.textContent).toContain("로드 중");
    expect(pill.textContent).toContain("7");
  });

  it("shows '준비됨' when RAG is ready", () => {
    render(
      <Header
        project=""
        connected={true}
        phase="ready"
        rag={{ state: "ready" }}
      />,
    );
    expect(screen.getByText(/준비됨/)).toBeInTheDocument();
  });

  it("shows '불가' when RAG is unavailable", () => {
    render(
      <Header
        project=""
        connected={true}
        phase="ready"
        rag={{ state: "unavailable" }}
      />,
    );
    expect(screen.getByText(/불가/)).toBeInTheDocument();
  });
});


describe("Header — project tools sidebar", () => {
  it("renders one toggle for the sidebar and calls its handler", async () => {
    const onProjectPanelToggle = vi.fn();
    render(
      <Header
        project="MyMap"
        connected={true}
        phase="ready"
        projectPanelOpen={true}
        onProjectPanelToggle={onProjectPanelToggle}
      />,
    );

    const button = screen.getByRole("button", {
      name: "프로젝트 도구 닫기",
    });
    expect(button).toHaveAttribute("aria-pressed", "true");
    expect(
      screen.queryByRole("button", { name: "프로젝트 워크스페이스" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "dat 편집 위키" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "메모리" }),
    ).not.toBeInTheDocument();

    await userEvent.click(button);
    expect(onProjectPanelToggle).toHaveBeenCalledTimes(1);
  });
});

describe("Header — project switch", () => {
  it("sits in the right-hand action group, after every other action", async () => {
    const onProjectSwitch = vi.fn();
    render(
      <Header
        project="MyMap"
        connected={true}
        phase="ready"
        projectAvailable={true}
        hasProject={true}
        onOpenMapAgent={vi.fn()}
        onSettingsOpen={vi.fn()}
        onProjectSwitch={onProjectSwitch}
      />,
    );
    const mapAgent = screen.getByRole("button", { name: "맵 에이전트" });
    const switchButton = screen.getByRole("button", { name: "프로젝트 전환" });
    // Same group as the actions — it no longer floats between the identity tile
    // and them — and last in it, so it is pinned at the header's right edge.
    expect(switchButton.parentElement).toBe(mapAgent.parentElement);
    expect(switchButton.parentElement?.lastElementChild).toBe(switchButton);

    await userEvent.click(switchButton);
    expect(onProjectSwitch).toHaveBeenCalledTimes(1);
  });

  it("opens another project in a new window next to the switch action", async () => {
    const onOpenNewWindow = vi.fn();
    render(
      <Header
        project="MyMap"
        connected={true}
        phase="ready"
        projectAvailable={true}
        hasProject={true}
        onProjectSwitch={vi.fn()}
        onOpenNewWindow={onOpenNewWindow}
      />,
    );
    const newWindow = screen.getByRole("button", { name: "새 창에서 열기" });
    const switchButton = screen.getByRole("button", { name: "프로젝트 전환" });
    expect(newWindow.parentElement).toBe(switchButton.parentElement);

    await userEvent.click(newWindow);
    expect(onOpenNewWindow).toHaveBeenCalledTimes(1);
  });

  it("offers 폰 연결 even without a readable project", async () => {
    const onPhoneConnect = vi.fn();
    render(
      <Header
        project=""
        connected={true}
        phase="ready"
        projectAvailable={false}
        hasProject={false}
        onProjectBuild={vi.fn()}
        onPhoneConnect={onPhoneConnect}
      />,
    );
    const phone = screen.getByRole("button", { name: "폰 연결" });
    expect(phone).toBeEnabled();
    expect(phone.parentElement).toBe(
      screen.getByRole("button", { name: "프로젝트 빌드" }).parentElement,
    );
    await userEvent.click(phone);
    expect(onPhoneConnect).toHaveBeenCalledTimes(1);
  });
});

describe("Header — Map Agent window", () => {
  it("opens only when a native project is available", async () => {
    const onOpenMapAgent = vi.fn();
    const { rerender } = render(
      <Header
        project=""
        connected={true}
        phase="ready"
        projectAvailable={false}
        hasProject={false}
        onOpenMapAgent={onOpenMapAgent}
      />,
    );
    expect(screen.getByRole("button", { name: "맵 에이전트" })).toBeDisabled();
    rerender(
      <Header
        project="MyMap"
        connected={true}
        phase="ready"
        projectAvailable={true}
        hasProject={true}
        onOpenMapAgent={onOpenMapAgent}
      />,
    );
    const button = screen.getByRole("button", { name: "맵 에이전트" });
    expect(button).toBeEnabled();
    await userEvent.click(button);
    expect(onOpenMapAgent).toHaveBeenCalledTimes(1);
  });

  it("hands the source map to SCMDraft 2 only when a native project is open", async () => {
    const onOpenScmdraft = vi.fn();
    const { rerender } = render(
      <Header
        project=""
        connected={true}
        phase="ready"
        projectAvailable={false}
        hasProject={false}
        onOpenScmdraft={onOpenScmdraft}
      />,
    );
    expect(screen.getByRole("button", { name: "SCMDraft 2로 열기" })).toBeDisabled();
    rerender(
      <Header
        project="MyMap"
        connected={true}
        phase="ready"
        projectAvailable={true}
        hasProject={true}
        onOpenScmdraft={onOpenScmdraft}
      />,
    );
    const button = screen.getByRole("button", { name: "SCMDraft 2로 열기" });
    expect(button).toBeEnabled();
    await userEvent.click(button);
    expect(onOpenScmdraft).toHaveBeenCalledTimes(1);
  });

  it("builds only when a native project is open, and never twice at once", async () => {
    const onProjectBuild = vi.fn();
    const { rerender } = render(
      <Header
        project=""
        connected={true}
        phase="ready"
        projectAvailable={false}
        hasProject={false}
        onProjectBuild={onProjectBuild}
      />,
    );
    expect(screen.getByRole("button", { name: "프로젝트 빌드" })).toBeDisabled();
    rerender(
      <Header
        project="MyMap"
        connected={true}
        phase="ready"
        projectAvailable={true}
        hasProject={true}
        onProjectBuild={onProjectBuild}
      />,
    );
    const button = screen.getByRole("button", { name: "프로젝트 빌드" });
    expect(button).toBeEnabled();
    await userEvent.click(button);
    expect(onProjectBuild).toHaveBeenCalledTimes(1);

    rerender(
      <Header
        project="MyMap"
        connected={true}
        phase="ready"
        projectAvailable={true}
        hasProject={true}
        projectBuilding={true}
        onProjectBuild={onProjectBuild}
      />,
    );
    expect(screen.getByRole("button", { name: "빌드 중…" })).toBeDisabled();
  });

  it("plays only an open, idle project and not while a game opens or is open", async () => {
    const onPlay = vi.fn();
    const header = (props: Partial<Parameters<typeof Header>[0]>) => (
      <Header
        project="MyMap"
        connected={true}
        phase="ready"
        projectAvailable={true}
        hasProject={true}
        {...props}
      />
    );
    const { rerender } = render(header({}));
    expect(screen.queryByRole("button", { name: "플레이" })).not.toBeInTheDocument();

    for (const blocked of [
      { hasProject: false },
      { projectBuilding: true },
      { playOpening: true },
      { playDisabled: true },
    ]) {
      rerender(header({ onPlay, ...blocked }));
      expect(screen.getByRole("button", { name: "플레이" })).toBeDisabled();
    }

    rerender(header({ onPlay }));
    await userEvent.click(screen.getByRole("button", { name: "플레이" }));
    expect(onPlay).toHaveBeenCalledTimes(1);
  });

  it("opens 맵 속성 only when a native project is open", async () => {
    const onOpenMapProperties = vi.fn();
    const { rerender } = render(
      <Header
        project=""
        connected={true}
        phase="ready"
        projectAvailable={false}
        hasProject={false}
        onOpenMapProperties={onOpenMapProperties}
      />,
    );
    expect(screen.getByRole("button", { name: "맵 속성" })).toBeDisabled();
    rerender(
      <Header
        project="MyMap"
        connected={true}
        phase="ready"
        projectAvailable={true}
        hasProject={true}
        onOpenMapProperties={onOpenMapProperties}
      />,
    );
    const button = screen.getByRole("button", { name: "맵 속성" });
    expect(button).toBeEnabled();
    await userEvent.click(button);
    expect(onOpenMapProperties).toHaveBeenCalledTimes(1);
  });
});
