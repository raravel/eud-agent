import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauri = vi.hoisted(() => ({
  invoke: vi.fn(),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
  resolveLongChat: undefined as (() => void) | undefined,
  pendingAsk: undefined as Record<string, unknown> | undefined,
  repoState: {
    available: true,
    tracked: true,
    nested: false,
    origin: "app",
    consent: "granted",
    warning: null,
  } as Record<string, unknown>,
  commits: [] as Array<Record<string, unknown>>,
  commitDetail: undefined as Record<string, unknown> | undefined,
}));

vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ label: "main" }) }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    tauri.listeners.set(name, handler);
    return () => tauri.listeners.delete(name);
  }),
}));
vi.mock("@tauri-apps/plugin-updater", () => ({ check: vi.fn(async () => null) }));
vi.mock("@tauri-apps/plugin-process", () => ({ relaunch: vi.fn(async () => undefined) }));
// The EPS viewer lazy-loads Monaco; the textarea double stands in for it.
vi.mock("@/components/MonacoEditor", async () => {
  const React = await import("react");
  function MonacoEditor({
    value = "",
    language,
    readOnly,
    ariaLabel,
  }: {
    value?: string;
    language?: string;
    readOnly?: boolean;
    ariaLabel?: string;
  }) {
    return React.createElement("textarea", {
      "aria-label": ariaLabel,
      "data-language": language,
      readOnly,
      value,
      onChange: () => {},
    });
  }
  return { default: MonacoEditor, MonacoEditor };
});

import App, { projectOpenError } from "./App";

/** Toggle luck-defense from the composer's "+" skill picker. */
async function toggleLuckDefense() {
  const trigger = screen.getByRole("button", { name: "스킬 선택" });
  await waitFor(() => expect(trigger).toBeEnabled());
  fireEvent.keyDown(trigger, { key: "Enter" });
  const item = await screen.findByRole("menuitemcheckbox", {
    name: /운빨 디펜스 제작/,
  });
  fireEvent.click(item);
  fireEvent.keyDown(item, { key: "Escape" });
  await waitFor(() =>
    expect(screen.queryByRole("menuitemcheckbox")).not.toBeInTheDocument(),
  );
}
const providerStatuses = [
  {
    provider: "codex",
    availability: "ready",
    selectedAsDefault: true,
    canInstall: true,
    experimental: false,
  },
  {
    provider: "claude-code",
    availability: "unavailable",
    selectedAsDefault: false,
    canInstall: true,
    experimental: false,
  },
  {
    provider: "antigravity",
    availability: "unavailable",
    selectedAsDefault: false,
    canInstall: false,
    experimental: true,
  },
  {
    provider: "opencode-go",
    availability: "unavailable",
    selectedAsDefault: false,
    canInstall: false,
    experimental: false,
  },
  {
    provider: "opencode-zen",
    availability: "unavailable",
    selectedAsDefault: false,
    canInstall: false,
    experimental: false,
  },
  {
    provider: "ollama",
    availability: "unavailable",
    selectedAsDefault: false,
    canInstall: false,
    experimental: false,
  },
];

const providerModel = {
  provider: "codex",
  model: "gpt-test",
  displayName: "GPT Test",
  description: "test",
  isDefault: true,
  capabilities: {
    vision: true,
    toolCalls: true,
    strictStructuredOutput: true,
    reasoningLevels: ["medium"],
    nativeCompaction: true,
    hostedWebSearch: true,
  },
};


const sessionRecords = [
  {
    id: "session-a",
    name: "Session A",
    project: "Project",
    kind: "eps",
    provider: "codex",
    model: "gpt-test",
    createdAt: 1,
    lastConversationAt: 2_000,
    providerBinding: {
      provider: "codex",
      model: "gpt-test",
      reasoning: { level: "medium" },
      conversation: { provider: "codex" },
    },
    pendingRequestIds: [],
    panelLog: {
      schemaVersion: 2,
      logSeq: 1,
      log: [{
        id: 1,
        kind: "you",
        text: "previous conversation",
        clientTurnId: "77777777-7777-4777-8777-777777777777",
      }],
    },
  },
  {
    id: "session-b",
    name: "Session B",
    project: "Project",
    kind: "eps",
    provider: "codex",
    model: "gpt-test",
    createdAt: 1,
    lastConversationAt: 1_000,
    providerBinding: {
      provider: "codex",
      model: "gpt-test",
      reasoning: { level: "medium" },
      conversation: { provider: "codex" },
    },
    pendingRequestIds: [],
    panelLog: { schemaVersion: 2, logSeq: 0, log: [] },
  },
];

function emit(name: string, payload: unknown): void {
  const listener = tauri.listeners.get(name);
  if (!listener) throw new Error(`listener ${name} is not registered`);
  listener({ payload });
}

function sessionOrder(): string[] {
  const navigation = screen.getByRole("navigation", {
    name: "현재 프로젝트 세션",
  });
  return Array.from(
    navigation.querySelectorAll<HTMLButtonElement>("li > div > button:first-child"),
    (button) => button.getAttribute("aria-label") ?? "",
  );
}

beforeEach(() => {
  localStorage.clear();
  tauri.listeners.clear();
  tauri.resolveLongChat = undefined;
  tauri.pendingAsk = undefined;
  tauri.repoState = {
    available: true,
    tracked: true,
    nested: false,
    origin: "app",
    consent: "granted",
    warning: null,
  };
  tauri.commits = [
    { sha: "a".repeat(40), subject: "마린 체력 조정", timestamp: 1_700_000_000 },
  ];
  tauri.commitDetail = {
    sha: "a".repeat(40),
    subject: "마린 체력 조정",
    body: "session: session-a\nrequest: req-1",
    timestamp: 1_700_000_000,
    files: [
      {
        path: "src/main.eps",
        insertions: 1,
        deletions: 1,
        binary: false,
        patch: ["@@ -1 +1 @@", "-old", "+new"].join("\n"),
      },
    ],
  };
  tauri.invoke.mockReset();
  let launchPending = true;
  tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    switch (command) {
      case "setup_status":
        return {
          projectPath: "C:/Project",
          projectValid: true,
          euddraftPath: "C:/euddraft/euddraft.exe",
          euddraftValid: true,
          assetsReady: true,
          defaultProvider: "codex",
          providers: providerStatuses,
          projectOpened: false,
          setupRequired: false,
        };
      case "project_take_launch_request": {
        if (!launchPending) return null;
        launchPending = false;
        return { path: "C:/Project" };
      }
      case "project_open":
        return {
          projectPath: "C:/Project",
          projectValid: true,
          projectOpened: true,
          euddraftPath: "C:/euddraft/euddraft.exe",
          euddraftValid: true,
          assetsReady: true,
          defaultProvider: "codex",
          providers: providerStatuses,
          setupRequired: false,
        };
      case "status":
        return { compiling: false, project: "Project" };
      case "list":
        return { files: [] };
      case "session_list":
        return sessionRecords.map(
          ({
            id,
            name,
            project,
            kind,
            provider,
            model,
            createdAt,
            lastConversationAt,
          }) => ({
            id,
            name,
            project,
            kind,
            provider,
            model,
            createdAt,
            lastConversationAt,
          }),
        );
      case "provider_status_list":
        return providerStatuses;
      case "skill_list":
        return [
          {
            id: "luck-defense",
            title: "운빨 디펜스 제작",
            description: "Create or revise a luck-based defense game.",
          },
          {
            id: "map-capacity",
            title: "맵 용량 최적화",
            description: "Reduce MPQ block-table usage.",
          },
        ];
      case "provider_settings": {
        const provider = String(args?.provider);
        const status =
          providerStatuses.find((candidate) => candidate.provider === provider) ??
          providerStatuses[0];
        if (provider === "ollama") {
          return {
            provider,
            status,
            models: [],
            selectedModel: null,
            selectedReasoning: null,
            baseUrl: "http://localhost:11434/v1",
            hasApiKey: false,
          };
        }
        return {
          provider: "codex",
          status,
          models: [providerModel],
          selectedModel: "gpt-test",
          selectedReasoning: { level: "medium" },
          hasApiKey: false,
        };
      }
      case "session_model_settings":
      case "session_model_settings_save":
        return {
          provider: "codex",
          models: [providerModel],
          selectedModel: "gpt-test",
          selectedReasoning: { level: "medium" },
        };
      case "session_load":
        return sessionRecords.find((record) => record.id === args?.id);
      case "session_update_log":
        return undefined;
      case "git_state":
        return tauri.repoState;
      case "game_play_state":
        return { available: false, game: null };
      case "git_consent_set":
        tauri.repoState = {
          ...tauri.repoState,
          consent: args?.granted === true ? "granted" : "declined",
        };
        return tauri.repoState;
      case "git_log":
        return tauri.commits;
      case "git_commit_detail":
        return tauri.commitDetail;
      case "git_revert":
        return { sha: "c".repeat(40), subject: "Revert", files: 1 };
      case "app_settings":
        return {
          notifications: {
            planApproval: { sound: true, osNotification: true },
            reviewRequired: { sound: true, osNotification: true },
            agentTurnComplete: { sound: true, osNotification: true },
            askResponseRequired: { sound: true, osNotification: true },
          },
          codexLargeContextModels: [],
          deepPlanning: false,
        };
      case "app_settings_save":
        return args?.settings;
      case "euddraft_settings":
        return {
          path: "C:/euddraft/euddraft.exe",
          valid: true,
          managed: true,
          installedVersion: "v0.10.2.5",
          updateAvailable: false,
        };
      case "euddraft_check_update":
        return {
          path: "C:/euddraft/euddraft.exe",
          valid: true,
          managed: true,
          installedVersion: "v0.10.2.5",
          latestVersion: "v0.11.0.1",
          updateAvailable: true,
        };
      case "euddraft_update":
        emit("progress", {
          stage: "euddraft_update",
          pct: 50,
          detail: "downloading euddraft v0.11.0.1",
        });
        return {
          path: "C:/euddraft/updated/euddraft.exe",
          valid: true,
          managed: true,
          installedVersion: "v0.11.0.1",
          latestVersion: "v0.11.0.1",
          updateAvailable: false,
        };
      case "attention_notify":
      case "notification_sound_preview":
        return undefined;
      case "workspace_list":
        // The tree is the whole project root, not just the agent documents.
        return {
          project: "Project",
          workspaceId: "a".repeat(64),
          files: [
            { path: "project.eap", size: 120 },
            { path: "src/main.eps", size: 40 },
            { path: "maps/source.scx", size: 2048 },
            { path: ".eud-agent/workspace/specs/index.md", size: 24 },
            { path: ".eud-agent/workspace/specs/combat.md", size: 32 },
          ],
        };
      case "workspace_read":
        if (typeof args?.path === "string" && args.path.endsWith(".scx")) {
          return {
            workspaceId: args?.workspaceId,
            path: args?.path,
            size: 2048,
            content: null,
            unreadable: "binary",
          };
        }
        return {
          workspaceId: args?.workspaceId,
          path: args?.path,
          size: 24,
          content: "# 문서 제목\n\n문서 본문",
        };
      case "workspace_search":
        return {
          workspaceId: args?.workspaceId,
          query: args?.query,
          files: [],
          truncated: false,
        };
      case "session_search":
        return { query: args?.query, matches: [] };
      case "ask_pending":
        return args?.sessionId === "session-a" ? (tauri.pendingAsk ?? null) : null;
      case "chat_steer":
        return "accepted";
      case "chat":
        if (args?.sessionId === "session-a") {
          return new Promise<void>((resolve) => {
            tauri.resolveLongChat = resolve;
          });
        }
        return undefined;
      case "mention_search":
        return {
          schema: "eud-mention-search/1",
          results: [
            {
              resourceKey: "map.region:region-a",
              kind: "map.region",
              label: "영역 A",
              detail: "저장된 영역 · 사각형",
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
          truncated: false,
        };
      default:
        return undefined;
    }
  });
});

describe("App project launcher", () => {
  it("opens a project while the initial provider check is pending and ignores its late reply", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    let finish!: (value: unknown) => void;
    const pending = new Promise((resolve) => { finish = resolve; });
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "project_take_launch_request") return null;
      if (command === "setup_status") return pending;
      if (command === "setup_pick_project_path") return baseInvoke?.("project_open", { path: "C:/Project" });
      return baseInvoke?.(command, args);
    });
    render(<App />);
    const open = await screen.findByRole("button", { name: /프로젝트 파일 열기/ });
    await waitFor(() => expect(open).toBeEnabled());
    fireEvent.click(open);
    expect(await screen.findByRole("button", { name: "Session A, 유휴" })).toBeInTheDocument();
    await act(async () => {
      finish({ ...await baseInvoke?.("setup_status"), projectValid: false, setupRequired: true, environmentRequired: true });
    });
    expect(screen.getByRole("button", { name: "Session A, 유휴" })).toBeInTheDocument();
  });

  it("opens the ordered E2 import dialog from the launcher without replacing E3", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "project_take_launch_request") return null;
      if (command === "project_recent_list") return [];
      if (command === "setup_pick_e2_source") return null;
      return baseInvoke?.(command, args);
    });

    render(<App />);
    expect(
      await screen.findByRole("button", { name: "E3S 프로젝트 가져오기" }),
    ).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "시작 설정" })).not.toBeInTheDocument();
    await userEvent.click(
      await screen.findByRole("button", { name: "E2 프로젝트 가져오기" }),
    );

    expect(await screen.findByRole("dialog", { name: "E2 프로젝트 가져오기" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "E2S/E2P 선택" })).toBeInTheDocument();
  });

  it("opens environment setup from the launcher without a project step", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "project_take_launch_request") return null;
      if (command === "project_recent_list") return [];
      if (command === "setup_pick_project_path") {
        return {
          projectPath: "",
          projectValid: false,
          projectOpened: false,
          euddraftPath: "",
          euddraftValid: false,
          assetsReady: false,
          defaultProvider: "codex",
          providers: providerStatuses,
          setupRequired: true,
          environmentRequired: true,
        };
      }
      if (command === "setup_pick_e2_source") return null;
      return baseInvoke?.(command, args);
    });

    render(<App />);
    await userEvent.click(await screen.findByRole("button", { name: /^프로젝트 폴더 열기/ }));
    await userEvent.click(await screen.findByRole("button", { name: "시작 설정" }));

    expect(await screen.findByRole("heading", { name: "euddraft 준비" })).toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "Native EUD 프로젝트" })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "프로젝트 선택으로 돌아가기" }));
    await userEvent.click(await screen.findByRole("button", { name: /E2 프로젝트 가져오기/ }));
    expect(await screen.findByRole("dialog", { name: "E2 프로젝트 가져오기" })).toBeInTheDocument();
  });

  it("offers required setup from the initial setup status", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "project_take_launch_request") return null;
      if (command === "project_recent_list") return [];
      if (command === "setup_status") {
        return {
          projectPath: "",
          projectValid: false,
          projectOpened: false,
          euddraftPath: "",
          euddraftValid: false,
          assetsReady: false,
          defaultProvider: "codex",
          providers: providerStatuses,
          setupRequired: true,
          environmentRequired: true,
        };
      }
      return baseInvoke?.(command, args);
    });

    render(<App />);

    expect(await screen.findByRole("button", { name: "시작 설정" })).toBeInTheDocument();
  });

  it.each([
    { models: "one", expectPicker: true },
    { models: "none", expectPicker: false },
  ])(
    "loads a connected provider's models on the setup screen ($models)",
    async ({ models, expectPicker }) => {
      const baseInvoke = tauri.invoke.getMockImplementation();
      tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
        if (command === "project_take_launch_request") return null;
        if (command === "project_recent_list") return [];
        if (command === "setup_status") {
          return {
            projectPath: "",
            projectValid: false,
            projectOpened: false,
            euddraftPath: "C:/euddraft/euddraft.exe",
            euddraftValid: true,
            assetsReady: true,
            defaultProvider: "codex",
            providers: providerStatuses,
            setupRequired: true,
            environmentRequired: true,
          };
        }
        if (command === "provider_settings" && args?.provider === "codex") {
          return {
            provider: "codex",
            status: providerStatuses[0],
            models: models === "one" ? [providerModel] : [],
            selectedModel: null,
            selectedReasoning: null,
            hasApiKey: false,
          };
        }
        return baseInvoke?.(command, args);
      });

      render(<App />);
      await userEvent.click(await screen.findByRole("button", { name: "시작 설정" }));

      await waitFor(() =>
        expect(tauri.invoke).toHaveBeenCalledWith("provider_settings", { provider: "codex" }),
      );
      if (expectPicker) {
        expect(await screen.findByLabelText("기본 모델")).toBeInTheDocument();
      } else {
        expect(
          await screen.findByText(/Codex에서 사용할 수 있는 모델 목록이 비어 있습니다/),
        ).toBeInTheDocument();
        expect(screen.queryByLabelText("기본 모델")).not.toBeInTheDocument();
      }
    },
  );

  it("mounts the ordered E2 import dialog from setup after an explicit project open", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "project_take_launch_request") return null;
      if (command === "project_recent_list") {
        return [{ name: "Setup Project", path: "C:/Setup", lastOpenedAt: 1, available: true }];
      }
      if (command === "project_open") {
        return {
          projectPath: "C:/Setup",
          projectValid: false,
          projectOpened: true,
          euddraftPath: "",
          euddraftValid: false,
          assetsReady: false,
          defaultProvider: "codex",
          providers: providerStatuses,
          setupRequired: true,
        };
      }
      return baseInvoke?.(command, args);
    });

    render(<App />);
    await userEvent.click(await screen.findByRole("button", { name: "Setup Project C:/Setup" }));
    await userEvent.click(await screen.findByRole("button", { name: "E2 프로젝트 가져오기" }));

    expect(await screen.findByRole("dialog", { name: "E2 프로젝트 가져오기" })).toBeInTheDocument();
  });

  it("mounts the ordered E2 import dialog from project settings", async () => {
    render(<App />);
    await userEvent.click(await screen.findByRole("button", { name: "설정 열기" }));
    await userEvent.click(screen.getByRole("button", { name: "프로젝트" }));
    await userEvent.click(screen.getByRole("button", { name: "E2 프로젝트 가져오기" }));

    expect(await screen.findByRole("dialog", { name: "E2 프로젝트 가져오기" })).toBeInTheDocument();
  });

  it("refreshes through read-only setup status only after E2 import completion", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "project_take_launch_request") return null;
      if (command === "project_recent_list") return [];
      if (command === "setup_status") {
        return {
          projectPath: "C:/Imported",
          projectValid: true,
          projectOpened: false,
          euddraftPath: "C:/euddraft/euddraft.exe",
          euddraftValid: true,
          assetsReady: true,
          defaultProvider: "codex",
          providers: providerStatuses,
          setupRequired: false,
        };
      }
      if (command === "setup_pick_e2_source") return "C:/Legacy/sample.e2s";
      if (command === "setup_pick_import_destination") {
        return { path: "C:/Imported", empty: true };
      }
      if (command === "setup_e2_preflight") {
        return {
          state: "ready",
          fingerprint: "e2-fingerprint",
          sourceKind: "e2s",
          features: [],
          warnings: [],
        };
      }
      if (command === "setup_import_e2") {
        return {
          state: "completed",
          importId: "e2-import-1",
          fingerprint: "e2-fingerprint",
          projectOpened: true,
          projectPath: "C:/Imported",
        };
      }
      return baseInvoke?.(command, args);
    });

    render(<App />);
    await userEvent.click(await screen.findByRole("button", { name: "E2 프로젝트 가져오기" }));
    await userEvent.click(screen.getByRole("button", { name: "E2S/E2P 선택" }));
    await userEvent.click(await screen.findByRole("button", { name: "새 작업 폴더 선택" }));
    await userEvent.click(await screen.findByRole("button", { name: "선택한 위치로 가져오기" }));

    await waitFor(() =>
      expect(tauri.invoke).toHaveBeenCalledWith("setup_status", {}),
    );
    expect(screen.queryByRole("dialog", { name: "E2 프로젝트 가져오기" })).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(tauri.invoke).not.toHaveBeenCalledWith("project_open", { path: "C:/Imported" });
  });

  it("does not transition when the read-only E2 import status names a different project", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    let statusCalls = 0;
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "project_take_launch_request") return null;
      if (command === "project_recent_list") return [];
      if (command === "setup_status" && statusCalls++ > 0) {
        return {
          projectPath: "C:/Different",
          projectValid: true,
          projectOpened: false,
          euddraftPath: "C:/euddraft/euddraft.exe",
          euddraftValid: true,
          assetsReady: true,
          defaultProvider: "codex",
          providers: providerStatuses,
          setupRequired: false,
        };
      }
      if (command === "setup_pick_e2_source") return "C:/Legacy/sample.e2s";
      if (command === "setup_pick_import_destination") {
        return { path: "C:/Imported", empty: true };
      }
      if (command === "setup_e2_preflight") {
        return {
          state: "ready",
          fingerprint: "e2-fingerprint",
          sourceKind: "e2s",
          features: [],
          warnings: [],
        };
      }
      if (command === "setup_import_e2") {
        return {
          state: "completed",
          importId: "e2-import-1",
          fingerprint: "e2-fingerprint",
          projectOpened: true,
          projectPath: "C:/Imported",
        };
      }
      return baseInvoke?.(command, args);
    });

    render(<App />);
    await userEvent.click(await screen.findByRole("button", { name: "E2 프로젝트 가져오기" }));
    await userEvent.click(screen.getByRole("button", { name: "E2S/E2P 선택" }));
    await userEvent.click(await screen.findByRole("button", { name: "새 작업 폴더 선택" }));
    await userEvent.click(await screen.findByRole("button", { name: "선택한 위치로 가져오기" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("가져온 프로젝트 상태를 확인하지 못했습니다");
    expect(screen.getByRole("heading", { name: "프로젝트 시작" })).toBeInTheDocument();
    expect(tauri.invoke).not.toHaveBeenCalledWith("project_open", { path: "C:/Imported" });
  });

  it("keeps the E2 import dialog recoverable after cancellation without opening a project", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "project_take_launch_request") return null;
      if (command === "project_recent_list") return [];
      if (command === "setup_pick_e2_source") return "C:/Legacy/sample.e2s";
      if (command === "setup_pick_import_destination") {
        return { path: "C:/Imported", empty: true };
      }
      if (command === "setup_e2_preflight") {
        return {
          state: "ready",
          fingerprint: "e2-fingerprint",
          sourceKind: "e2s",
          features: [],
          warnings: [],
        };
      }
      if (command === "setup_import_e2") {
        return {
          state: "progress",
          importId: "e2-import-1",
          fingerprint: "e2-fingerprint",
          phase: "preflight",
          completed: 0,
          total: 8,
          message: "Starting E2 import",
        };
      }
      if (command === "setup_cancel_e2_import") {
        return { state: "cancelled", importId: "e2-import-1", fingerprint: "e2-fingerprint" };
      }
      return baseInvoke?.(command, args);
    });

    render(<App />);
    await screen.findByRole("button", { name: "E2 프로젝트 가져오기" });
    tauri.invoke.mockClear();
    await userEvent.click(await screen.findByRole("button", { name: "E2 프로젝트 가져오기" }));
    await userEvent.click(screen.getByRole("button", { name: "E2S/E2P 선택" }));
    await userEvent.click(await screen.findByRole("button", { name: "새 작업 폴더 선택" }));
    await userEvent.click(await screen.findByRole("button", { name: "선택한 위치로 가져오기" }));
    await userEvent.click(await screen.findByRole("button", { name: "가져오기 취소" }));

    expect(await screen.findByRole("dialog", { name: "E2 프로젝트 가져오기" })).toBeInTheDocument();
    expect(tauri.invoke).not.toHaveBeenCalledWith("setup_status", {});
    expect(tauri.invoke).not.toHaveBeenCalledWith("project_open", { path: "C:/Imported" });
  });

  it("keeps the previous project closed until an explicit open succeeds", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    const projectPath = String.raw`\\?\E:\proj\eud\proj1\native`;
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "project_take_launch_request") return null;
      if (command === "project_recent_list") {
        return [{ name: "Project", path: projectPath, lastOpenedAt: 1, available: true }];
      }
      if (command === "setup_pick_project_path") return baseInvoke?.("setup_status");
      return baseInvoke?.(command, args);
    });
    render(<App />);
    const open = await screen.findByRole("button", { name: /프로젝트 파일 열기/ });
    await waitFor(() => expect(open).toBeEnabled());
    fireEvent.click(open);
    await waitFor(() => expect(open).toBeEnabled());
    expect(screen.getByRole("heading", { name: "프로젝트 시작" })).toBeInTheDocument();
    expect(tauri.invoke).not.toHaveBeenCalledWith("status");
    expect(tauri.invoke).not.toHaveBeenCalledWith("session_list");
    fireEvent.click(screen.getByRole("button", { name: String.raw`Project E:\proj\eud\proj1\native` }));
    expect(await screen.findByRole("button", { name: "Session A, 유휴" })).toBeInTheDocument();
    expect(tauri.invoke).toHaveBeenCalledWith("project_open", { path: projectPath });
  });

  it("says in the launcher that a project open in another window was focused there", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    const projectPath = "C:/Elsewhere";
    const message = "이미 다른 창에서 열려 있습니다. 그 창으로 이동했습니다.";
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "project_take_launch_request") return null;
      if (command === "project_recent_list") {
        return [{ name: "Elsewhere", path: projectPath, lastOpenedAt: 1, available: true }];
      }
      if (command === "project_open") {
        const status = (await baseInvoke?.("setup_status")) as Record<string, unknown>;
        return { ...status, projectOpened: false, error: `invalid_project_folder: ${message}` };
      }
      return baseInvoke?.(command, args);
    });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Elsewhere C:/Elsewhere" }));

    expect(await screen.findByText(message)).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "프로젝트 시작" })).toBeInTheDocument();
    expect(tauri.invoke).toHaveBeenCalledWith("project_open", { path: projectPath });
    expect(tauri.invoke).not.toHaveBeenCalledWith("session_list");
  });

  it("retains a file-open request during a build for explicit retry", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    let forwarded: string | null = null;
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "project_take_launch_request" && forwarded) {
        const path = forwarded;
        forwarded = null;
        return { path };
      }
      return baseInvoke?.(command, args);
    });
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    act(() => emit("status", { compiling: true, project: "Project" }));
    forwarded = "C:/Another/project.eap";
    act(() => emit("project-open-requested", null));
    expect(await screen.findByText("C:/Another/project.eap")).toBeInTheDocument();
    expect(tauri.invoke).not.toHaveBeenCalledWith("project_open", { path: "C:/Another/project.eap" });
    act(() => emit("status", { compiling: false, project: "Project" }));
    fireEvent.click(screen.getByRole("button", { name: "다시 열기" }));
    await screen.findByRole("button", { name: "Session A, 유휴" });
    expect(screen.queryByText("대기 중인 프로젝트 열기")).not.toBeInTheDocument();
    expect(tauri.invoke).toHaveBeenCalledWith("project_open", { path: "C:/Another/project.eap" });
  });
});

afterEach(() => {
  tauri.resolveLongChat?.();
  vi.clearAllMocks();
});

describe("App concurrent sessions", () => {
  it("switches a saved conversation to another ready provider and its supported reasoning", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    const status = { ...providerStatuses[1], availability: "ready" };
    const opus = {
      ...providerModel, provider: status.provider, model: "opus", displayName: "Claude Opus",
      capabilities: { ...providerModel.capabilities, reasoningLevels: ["low", "high"] },
    };
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "provider_status_list") {
        return providerStatuses.map((item) => item.provider === status.provider ? status : item);
      }
      if (command === "provider_settings" && args?.provider === status.provider) {
        return { provider: status.provider, status, models: [opus], selectedModel: "opus", hasApiKey: false };
      }
      if (command === "session_model_settings_save") {
        return { provider: args?.provider, models: [opus], selectedModel: args?.model, selectedReasoning: args?.reasoning };
      }
      return baseInvoke?.(command, args);
    });
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    const trigger = await screen.findByRole("button", { name: "세션 모델" });
    await waitFor(() => expect(trigger).toBeEnabled());
    fireEvent.click(trigger);
    expect(screen.queryByText("Antigravity")).not.toBeInTheDocument();
    fireEvent.click(await screen.findByRole("button", { name: /Claude Opus/ }));
    await waitFor(() => expect(trigger).toHaveTextContent(/Claude Opus\s*· 낮음/));
    fireEvent.click(screen.getByRole("button", { name: "높음" }));
    await waitFor(() => expect(trigger).toHaveTextContent(/Claude Opus\s*· 높음/));
    expect(tauri.invoke).toHaveBeenCalledWith("session_model_settings_save", {
      sessionId: "session-a", provider: "claude-code", model: "opus", reasoning: { level: "high" },
    });
  });

  it("invokes session B before session A's unresolved chat completes", async () => {
    render(<App />);
    await waitFor(() =>
      expect(tauri.invoke.mock.calls.map(([command]) => command)).toContain(
        "session_list",
      ),
    );
    await waitFor(() =>
      expect(tauri.invoke).toHaveBeenCalledWith("session_load", {
        id: "session-a",
      }),
    );
    await waitFor(() =>
      expect(
        screen.queryByText(/세션을 불러오지 못했습니다/),
      ).not.toBeInTheDocument(),
    );
    await screen.findByRole("button", { name: "Session A, 유휴" });
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());

    fireEvent.change(input, { target: { value: "long analysis" } });
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() => {
      expect(tauri.invoke).toHaveBeenCalledWith("chat", {
        sessionId: "session-a",
        clientTurnId: expect.any(String),
        text: "long analysis",
        attachments: [],
        mentions: [],
        executionMode: "interactive",
      });
    });
    expect(tauri.resolveLongChat).toBeTypeOf("function");

    fireEvent.click(screen.getByRole("button", { name: "Session B, 유휴" }));
    const secondInput = screen.getByRole("combobox", { name: "지시 입력" });
    fireEvent.change(secondInput, { target: { value: "short answer" } });
    fireEvent.click(screen.getByRole("button", { name: "실행" }));

    await waitFor(() => {
      expect(tauri.invoke).toHaveBeenCalledWith("chat", {
        sessionId: "session-b",
        clientTurnId: expect.any(String),
        text: "short answer",
        attachments: [],
        mentions: [],
        executionMode: "interactive",
      });
    });
    expect(tauri.resolveLongChat).toBeTypeOf("function");
  });

  it("cancels a turn that runs with write access", async () => {
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());

    fireEvent.change(input, { target: { value: "edit the trigger" } });
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() => expect(tauri.resolveLongChat).toBeTypeOf("function"));
    act(() => {
      emit("session_activity", {
        sessionId: "session-a",
        activity: "running_write",
      });
    });

    const cancel = await screen.findByRole("button", { name: "작업 중단" });
    expect(cancel).toBeEnabled();
    fireEvent.click(cancel);
    await waitFor(() =>
      expect(tauri.invoke).toHaveBeenCalledWith("cancel", {
        sessionId: "session-a",
      }),
    );
  });

  async function startLongTurn() {
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());
    fireEvent.change(input, { target: { value: "first task" } });
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() => expect(tauri.resolveLongChat).toBeTypeOf("function"));
    act(() => {
      emit("session_activity", {
        sessionId: "session-a",
        activity: "running_write",
      });
    });
    return input;
  }

  const chatTexts = () =>
    tauri.invoke.mock.calls
      .filter(([command]) => command === "chat")
      .map(([, args]) => (args as { text: string }).text);

  async function steer(input: HTMLElement, text: string): Promise<string> {
    fireEvent.change(input, { target: { value: text } });
    fireEvent.click(screen.getByRole("button", { name: "작업 중인 AI에게 전달" }));
    let steerId = "";
    await waitFor(() => {
      const call = tauri.invoke.mock.calls.find(
        ([command, args]) => command === "chat_steer" && args?.text === text,
      );
      expect(call?.[1]).toMatchObject({
        sessionId: "session-a",
        attachments: [],
        mentions: [],
      });
      steerId = (call?.[1] as { steerId: string }).steerId;
    });
    return steerId;
  }

  it("steers the running turn and shows the message where the turn received it", async () => {
    const input = await startLongTurn();
    const steerId = await steer(input, "second task");
    expect(await screen.findByTestId("pending-steer")).toHaveTextContent("second task");
    expect(chatTexts()).toEqual(["first task"]);

    act(() => {
      emit("steer", {
        sessionId: "session-a",
        kind: "applied",
        steers: [{ steerId, text: "second task" }],
      });
    });
    await waitFor(() => expect(screen.queryByTestId("pending-steer")).not.toBeInTheDocument());
    expect(screen.getByText("second task")).toBeInTheDocument();
    expect(chatTexts()).toEqual(["first task"]);
  });

  it("sends a message that found no running turn once that turn ended", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) =>
      command === "chat_steer" ? "no_turn" : baseInvoke?.(command, args),
    );
    const input = await startLongTurn();
    await steer(input, "second task");
    expect(chatTexts()).toEqual(["first task"]);

    act(() => {
      emit("answer", { sessionId: "session-a", text: "first done" });
      emit("session_activity", { sessionId: "session-a", activity: "idle" });
    });
    await waitFor(() => expect(chatTexts()).toEqual(["first task", "second task"]));
    expect(screen.queryByTestId("pending-steer")).not.toBeInTheDocument();
  });

  it("gives a message back to the composer when it found no turn after a cancel", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) =>
      command === "chat_steer" ? "no_turn" : baseInvoke?.(command, args),
    );
    const input = await startLongTurn();
    await steer(input, "second task");
    fireEvent.click(screen.getByRole("button", { name: "작업 중단" }));
    await waitFor(() =>
      expect(tauri.invoke).toHaveBeenCalledWith("cancel", { sessionId: "session-a" }),
    );
    // The cancelled turn never got it, and it must not start a turn itself.
    await waitFor(() => expect(input).toHaveValue("second task"));
    expect(chatTexts()).toEqual(["first task"]);
    expect(screen.queryByTestId("pending-steer")).not.toBeInTheDocument();
  });

  it("returns the messages a cancelled turn never received to the composer", async () => {
    const input = await startLongTurn();
    const steerId = await steer(input, "second task");
    act(() => {
      emit("steer", {
        sessionId: "session-a",
        kind: "returned",
        steers: [{ steerId, text: "second task" }],
      });
    });
    await waitFor(() => expect(input).toHaveValue("second task"));
    expect(screen.queryByTestId("pending-steer")).not.toBeInTheDocument();
  });

  it("shows the turn the engine started for messages the last turn never received", async () => {
    const input = await startLongTurn();
    const steerId = await steer(input, "second task");
    act(() => {
      emit("answer", { sessionId: "session-a", text: "first done" });
      emit("steer", {
        sessionId: "session-a",
        kind: "turn",
        clientTurnId: "turn-steer",
        steers: [{ steerId, text: "second task" }],
      });
    });
    await waitFor(() => expect(screen.queryByTestId("pending-steer")).not.toBeInTheDocument());
    expect(screen.getByText("second task")).toBeInTheDocument();
    expect(screen.getByTestId("active-turn-status")).toBeInTheDocument();
    expect(chatTexts()).toEqual(["first task"]);
  });

  it("keeps the interview and skills off while a turn runs", async () => {
    await startLongTurn();
    expect(screen.queryByRole("button", { name: "인터뷰" })).toBeNull();
    expect(screen.getByRole("button", { name: "스킬 선택" })).toBeDisabled();
  });

  it("preserves explicit skill off across a retry", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    let rejectRetry = false;
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "chat" && args?.text === "재시도" && rejectRetry) {
        rejectRetry = false;
        throw new Error("전송 실패");
      }
      return baseInvoke?.(command, args);
    });
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());

    await toggleLuckDefense();
    await toggleLuckDefense();
    fireEvent.change(input, { target: { value: "재시도" } });
    rejectRetry = true;
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() => expect(input).toHaveValue("재시도"));
    const retryCalls = tauri.invoke.mock.calls.filter(
      ([command, args]) => command === "chat" && args?.text === "재시도",
    );
    const rejectedArgs = retryCalls[0]?.[1] as Record<string, unknown> | undefined;
    expect(rejectedArgs).toMatchObject({ skillSelections: { "luck-defense": false } });
    const rejectedTurnId = rejectedArgs?.clientTurnId;

    await waitFor(() => expect(input).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() => {
      const retries = tauri.invoke.mock.calls.filter(
        ([command, args]) => command === "chat" && args?.text === "재시도",
      );
      expect(retries).toHaveLength(2);
      expect(retries[1]?.[1]).toMatchObject({
        skillSelections: { "luck-defense": false },
        clientTurnId: rejectedTurnId,
      });
    });
  });

  it("moves the session with a newly sent chat to the top", async () => {
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());
    expect(sessionOrder()).toEqual(["Session A, 유휴", "Session B, 유휴"]);

    fireEvent.click(screen.getByRole("button", { name: "Session B, 유휴" }));
    fireEvent.change(screen.getByRole("combobox", { name: "지시 입력" }), {
      target: { value: "newest conversation" },
    });
    fireEvent.click(screen.getByRole("button", { name: "실행" }));

    await waitFor(() => {
      expect(tauri.invoke).toHaveBeenCalledWith("chat", {
        sessionId: "session-b",
        clientTurnId: expect.any(String),
        text: "newest conversation",
        attachments: [],
        mentions: [],
        executionMode: "interactive",
      });
    });
    expect(sessionOrder()).toEqual(["Session B, 유휴", "Session A, 유휴"]);
  });

  it("preserves the client turn id after edit and rewind", async () => {
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "메시지 수정" }));
    await waitFor(() => expect(input).toHaveValue("previous conversation"));
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() => {
      const chat = tauri.invoke.mock.calls.find(
        ([command]) => command === "chat",
      );
      const args = chat?.[1];
      expect(args).toBeDefined();
      expect(args).toHaveProperty("clientTurnId");
      expect(args).toHaveProperty(
        "clientTurnId",
        "77777777-7777-4777-8777-777777777777",
      );
    });
  });

  it("holds a failed send for its own session instead of overwriting another session's input", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    let rejectChat: ((error: Error) => void) | undefined;
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "chat" && args?.sessionId === "session-a") {
        return new Promise((_, reject) => {
          rejectChat = reject;
        });
      }
      return baseInvoke?.(command, args);
    });
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());
    fireEvent.change(input, { target: { value: "A에 보낼 요청" } });
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() => expect(rejectChat).toBeDefined());

    fireEvent.click(screen.getByRole("button", { name: /^Session B,/ }));
    await waitFor(() => expect(input).toBeEnabled());
    fireEvent.change(input, { target: { value: "B에서 쓰던 글" } });

    await act(async () => {
      rejectChat?.(new Error("protocol error"));
    });
    expect(input).toHaveValue("B에서 쓰던 글");

    fireEvent.click(screen.getByRole("button", { name: /^Session A,/ }));
    await waitFor(() => expect(input).toHaveValue("A에 보낼 요청"));
  });

  it("restores text and mention chips after backend validation rejection", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "chat" && Array.isArray(args?.mentions) && args.mentions.length > 0) {
        throw new Error("저장 영역이 변경되었습니다");
      }
      if (command === "mention_search") {
        return {
          schema: "eud-mention-search/1",
          results: [
            {
              resourceKey: "map.region:region-a",
              kind: "map.region",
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
          truncated: false,
        };
      }
      if (command === "status") return { compiling: false, project: "Project" };
      if (command === "list") return { files: [] };
      if (command === "session_list") {
        return sessionRecords.map(
          ({
            id,
            name,
            project,
            kind,
            provider,
            model,
            createdAt,
            lastConversationAt,
          }) => ({
            id,
            name,
            project,
            kind,
            provider,
            model,
            createdAt,
            lastConversationAt,
          }),
        );
      }
      if (command === "session_load") {
        return sessionRecords.find((record) => record.id === args?.id);
      }
      if (command === "ask_pending") return null;
      if (command === "setup_status") {
        return {
          projectPath: "C:/Project",
          projectValid: true,
          euddraftPath: "C:/euddraft/euddraft.exe",
          euddraftValid: true,
          assetsReady: true,
          defaultProvider: "codex",
          providers: providerStatuses,
          projectOpened: false,
          setupRequired: false,
        };
      }
      return baseInvoke?.(command, args);
    });
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());
    fireEvent.change(input, { target: { value: "처리해 줘 @영역 A" } });
    await fireEvent.click(await screen.findByRole("option", { name: /@영역 A/ }));
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() => expect(input).toHaveValue("처리해 줘"));
    expect(screen.getAllByTestId("mention-chips")).toHaveLength(2);
    expect(screen.getAllByTestId("mention-chips").at(-1)).toHaveTextContent("@영역 A");
    await waitFor(() => {
      const autosave = tauri.invoke.mock.calls.find(
        ([command]) => command === "session_update_log",
      );
      expect(
        (
          autosave?.[1] as
            | { panelLog?: { log?: Array<{ mentions?: unknown[] }> } }
            | undefined
        )?.panelLog?.log?.some((entry) => entry.mentions?.length === 1),
      ).toBe(true);
    });
    const clientTurnIdOf = (value: unknown): string | undefined => {
      if (
        value !== null &&
        typeof value === "object" &&
        "clientTurnId" in value &&
        typeof value.clientTurnId === "string"
      ) {
        return value.clientTurnId;
      }
      return undefined;
    };
    const firstChat = tauri.invoke.mock.calls.find(
      ([command]) => command === "chat",
    )?.[1];
    await waitFor(() => expect(input).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() => {
      const chats = tauri.invoke.mock.calls.filter(
        ([command]) => command === "chat",
      );
      expect(chats).toHaveLength(2);
      expect(clientTurnIdOf(chats[1][1])).toBe(clientTurnIdOf(firstChat));
    });
  });
  it("forwards mentions through the plan-feedback channel", async () => {
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());
    await waitFor(() => expect(tauri.listeners.has("plan")).toBe(true));
    act(() => {
      emit("plan", {
        sessionId: "session-a",
        markdown: "# 계획",
        revision: 1,
      });
    });

    fireEvent.change(input, { target: { value: "@영역 A" } });
    fireEvent.click(await screen.findByRole("option", { name: /@영역 A/ }));
    fireEvent.click(screen.getByRole("button", { name: "실행" }));

    await waitFor(() => {
      expect(tauri.invoke).toHaveBeenCalledWith(
        "plan_feedback",
        expect.objectContaining({
          sessionId: "session-a",
          text: "",
          attachments: [],
          mentions: [
            expect.objectContaining({
              label: "영역 A",
              mention: expect.objectContaining({ kind: "map.region" }),
            }),
          ],
        }),
      );
    });
  });


  it("silently starts the continuation turn after a team map task settled", async () => {
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());
    await waitFor(() => expect(tauri.listeners.has("team_task")).toBe(true));
    const task = {
      id: "task-1",
      parentRequestId: "req-1",
      mapSessionId: "map-1",
      goal: "사냥터를 꾸며줘",
      layers: ["terrain", "doodads"],
      sourceMapSha256AtCreate: "a".repeat(64),
      status: { kind: "candidate_ready" },
      candidate: {
        revision: 1,
        revisionKey: "r1:abc",
        mapSha256: "b".repeat(64),
        summary: "두다드 44건",
        terrainCells: 0,
        units: 0,
        buildings: 0,
        doodads: 44,
        sprites: 0,
        locations: 0,
      },
      createdAt: 1,
      updatedAt: 2,
    };
    act(() => {
      emit("team_task", {
        sessionId: "session-a",
        task,
        continuation: {
          clientTurnId: "turn-continue",
          text: "맵 작업 결과를 확인했습니다. [map tasks] 상태를 기준으로 이어서 진행해 주세요.",
        },
      });
    });

    expect(
      await screen.findByText(/맵 에이전트가 후보 r1을 만들었습니다\. AI가 이어서 검토합니다/),
    ).toBeInTheDocument();
    expect(
      screen.queryByText("맵 작업 결과를 확인했습니다. [map tasks] 상태를 기준으로 이어서 진행해 주세요."),
    ).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "실행" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "작업 중인 AI에게 전달" })).toBeInTheDocument();
    expect(screen.getByTestId("active-turn-status")).toBeInTheDocument();
    expect(tauri.invoke.mock.calls.filter(([command]) => command === "chat")).toHaveLength(0);
  });

  it("does not autosave conversation logs for project-state refreshes", async () => {
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() => expect(tauri.listeners.has("status")).toBe(true));
    tauri.invoke.mockClear();

    act(() => {
      emit("status", { compiling: false, project: "Project" });
    });
    const delay = Promise.withResolvers<void>();
    window.setTimeout(delay.resolve, 550);
    await act(async () => {
      await delay.promise;
    });

    expect(
      tauri.invoke.mock.calls.filter(
        ([command]) => command === "session_update_log",
      ),
    ).toHaveLength(0);
  });

  it("never persists transient provider progress rows", async () => {
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() => expect(tauri.listeners.has("progress")).toBe(true));
    tauri.invoke.mockClear();

    act(() => {
      emit("progress", {
        sessionId: "session-a",
        stage: "provider",
        detail: "Ollama turn started",
      });
    });
    const delay = Promise.withResolvers<void>();
    window.setTimeout(delay.resolve, 550);
    await act(async () => {
      await delay.promise;
    });

    const autosave = tauri.invoke.mock.calls.find(
      ([command]) => command === "session_update_log",
    );
    expect(autosave).toBeDefined();
    const autosaveArgs = autosave?.[1];
    if (
      !autosaveArgs ||
      typeof autosaveArgs !== "object" ||
      !("panelLog" in autosaveArgs) ||
      !autosaveArgs.panelLog ||
      typeof autosaveArgs.panelLog !== "object" ||
      !("log" in autosaveArgs.panelLog) ||
      !Array.isArray(autosaveArgs.panelLog.log)
    ) {
      throw new Error("session_update_log payload is invalid");
    }
    expect(autosaveArgs.panelLog.log).not.toContainEqual(
      expect.objectContaining({ kind: "progress" }),
    );
  });

  it("routes interleaved events and backend activities only to addressed sessions", async () => {
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() => expect(tauri.listeners.has("session_activity")).toBe(true));

    act(() => {
      emit("answer", { sessionId: "session-b", text: "B-only answer" });
      emit("session_activity", {
        sessionId: "session-a",
        activity: "running_read",
      });
      emit("session_activity", {
        sessionId: "session-b",
        activity: "running_write",
      });
    });

    expect(screen.getByRole("button", { name: "Session A, 분석 중" })).toBeInTheDocument();
    const writingRow = screen.getByRole("button", {
      name: "Session B, 변경 중",
    });
    expect(writingRow).toBeInTheDocument();
    expect(screen.queryByText("B-only answer")).not.toBeInTheDocument();

    fireEvent.click(writingRow);
    expect(await screen.findByText("B-only answer")).toBeInTheDocument();
    expect(
      tauri.invoke.mock.calls.filter(([command]) => command === "session_open"),
    ).toHaveLength(0);
  });
  it("routes autonomous lifecycle independently from session activity", async () => {
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() => expect(tauri.listeners.has("autonomous_run")).toBe(true));

    act(() => {
      emit("session_activity", {
        sessionId: "session-a",
        activity: "running_read",
      });
      emit("autonomous_run", {
        sessionId: "session-a",
        schemaVersion: 1,
        id: "auto-a",
        status: "paused_after_restart",
        startedAt: 1,
        updatedAt: 2,
        iteration: 4,
        goal: "긴 작업",
        requestId: "request-a",
        projectId: "ExampleProject",
        clientTurnId: "11111111-1111-4111-8111-111111111111",
        projectRevision: "revision-a",
        policy: {
          maxWallTimeMillis: 14_400_000,
        },
        progress: {
          elapsedActiveMillis: 3_000,
          readActions: 12,
          writeActions: 5,
          consecutiveNoProgress: 0,
          recentFingerprints: [],
        },
        pauseReason: "restart",
        blocker: "앱 재시작 후 명시적으로 계속해야 합니다.",
      });
    });

    expect(screen.getByText("앱 재시작 후 일시 중지")).toBeInTheDocument();
    expect(screen.getByText("반복 4")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Session A, 분석 중" }),
    ).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Session B, 유휴" }));
    expect(screen.queryByText("앱 재시작 후 일시 중지")).not.toBeInTheDocument();
  });


  it("restores sessions without post-turn verification management", async () => {
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() => expect(tauri.listeners.has("session_activity")).toBe(true));

    fireEvent.click(screen.getByRole("button", { name: "Session B, 유휴" }));
    await screen.findByRole("button", { name: "Session B, 유휴" });

    expect(tauri.listeners.has("harness_job")).toBe(false);
    expect(tauri.invoke.mock.calls.some(([command]) =>
      String(command).startsWith("harness_"),
    )).toBe(false);
    expect(screen.queryByText("인게임 검증 대기")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "인게임 검증 완료" })).not.toBeInTheDocument();
  });

  it("preserves the explicit selection and client turn id after edit and rewind", async () => {
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());
    await toggleLuckDefense();
    fireEvent.change(input, { target: { value: "선택된 요청" } });
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() => {
      const chat = tauri.invoke.mock.calls.find(
        ([command, args]) => command === "chat" && args?.text === "선택된 요청",
      );
      expect(chat?.[1]).toMatchObject({ skillSelections: { "luck-defense": true } });
    });
    const firstChat = tauri.invoke.mock.calls.find(
      ([command, args]) => command === "chat" && args?.text === "선택된 요청",
    )?.[1] as Record<string, unknown> | undefined;
    act(() => {
      emit("answer", { sessionId: "session-a", text: "완료" });
      emit("session_activity", { sessionId: "session-a", activity: "idle" });
    });
    await waitFor(() => expect(input).toBeEnabled());
    const editButton = screen.getAllByRole("button", { name: "메시지 수정" }).at(-1);
    expect(editButton).toBeDefined();
    if (editButton === undefined) return;
    fireEvent.click(editButton);
    await waitFor(() => expect(input).toHaveValue("선택된 요청"));
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() => {
      const chats = tauri.invoke.mock.calls.filter(
        ([command, args]) => command === "chat" && args?.text === "선택된 요청",
      );
      expect(chats).toHaveLength(2);
      expect(chats[1]?.[1]).toMatchObject({
        skillSelections: { "luck-defense": true },
        clientTurnId: firstChat?.clientTurnId,
      });
    });
  });

  it("keeps context usage isolated to its addressed session", async () => {
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() => expect(tauri.listeners.has("context_usage")).toBe(true));

    act(() => {
      emit("context_usage", {
        sessionId: "session-b",
        turnId: "turn-b",
        tokenUsage: {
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
        },
      });
    });

    expect(
      screen.queryByRole("button", { name: /컨텍스트 .* 사용/ }),
    ).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Session B, 유휴" }));

    expect(
      screen.getByRole("button", { name: /컨텍스트 .* 사용/ }),
    ).toBeInTheDocument();
  });

  it("submits ASK answers to the blocked session without opening a new turn", async () => {
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());

    fireEvent.change(input, { target: { value: "설계를 진행해 줘" } });
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() => expect(tauri.resolveLongChat).toBeTypeOf("function"));
    await waitFor(() => expect(tauri.listeners.has("ask")).toBe(true));

    act(() => {
      emit("session_activity", {
        sessionId: "session-a",
        activity: "waiting_input",
      });
      emit("ask", {
        sessionId: "session-a",
        requestId: "ask-1",
        questions: [
          {
            id: "mode",
            question: "방식을 고르세요.",
            multi: false,
            options: [{ label: "빠르게" }, { label: "세밀하게" }],
          },
        ],
      });
    });

    expect(
      screen.getByRole("button", { name: "Session A, 응답 필요" }),
    ).toBeInTheDocument();
    fireEvent.click(screen.getByLabelText("빠르게"));
    fireEvent.click(screen.getByRole("button", { name: "답변 전달" }));

    await waitFor(() => {
      expect(tauri.invoke).toHaveBeenCalledWith("ask_response", {
        sessionId: "session-a",
        requestId: "ask-1",
        answers: { mode: { answers: ["빠르게"] } },
      });
    });
    expect(screen.queryByRole("region", { name: "AI 질문" })).not.toBeInTheDocument();
  });

  it("closes the ASK card when the backend reports the wait expired", async () => {
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());

    fireEvent.change(input, { target: { value: "설계를 진행해 줘" } });
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() => expect(tauri.resolveLongChat).toBeTypeOf("function"));
    await waitFor(() => expect(tauri.listeners.has("ask")).toBe(true));
    const questions = [
      {
        id: "mode",
        question: "방식을 고르세요.",
        multi: false,
        options: [{ label: "빠르게" }, { label: "세밀하게" }],
      },
    ];

    act(() => {
      emit("ask", {
        sessionId: "session-a",
        requestId: "ask-1",
        status: "pending",
        waitSeconds: 240,
        questions,
      });
    });
    expect(screen.getByRole("region", { name: "AI 질문" })).toHaveTextContent(
      "남은 시간",
    );

    act(() => {
      emit("ask", {
        sessionId: "session-a",
        requestId: "ask-1",
        status: "expired",
        waitSeconds: 240,
        questions,
      });
    });

    expect(screen.queryByRole("region", { name: "AI 질문" })).not.toBeInTheDocument();
    expect(screen.getByText(/240초/)).toBeInTheDocument();
    expect(tauri.invoke).not.toHaveBeenCalledWith(
      "ask_response",
      expect.anything(),
    );
  });

  it("restores a pending ASK that was emitted before the panel could display it", async () => {
    tauri.pendingAsk = {
      sessionId: "session-a",
      requestId: "ask-recovered",
      questions: [
        {
          id: "mode",
          question: "복구된 질문입니다.",
          multi: false,
          options: [{ label: "계속" }, { label: "중단" }],
        },
      ],
    };

    render(<App />);

    expect(
      await screen.findByRole("button", { name: "Session A, 응답 필요" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("region", { name: "AI 질문" }),
    ).toHaveTextContent("복구된 질문입니다.");
  });

  it("opens the plan as a center tab with the prompt underneath", async () => {
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() => {
      expect(tauri.listeners.has("plan")).toBe(true);
      expect(tauri.listeners.has("git")).toBe(true);
    });
    act(() => {
      emit("plan", { sessionId: "session-a", markdown: "# 계획\n\n계획 본문", revision: 1 });
    });
    // The plan is a virtual tab (store markdown, no workspace read) that
    // activates on arrival; the approve control lives in the tab.
    const planTab = await screen.findByRole("tab", { name: "계획 (rev 1) 문서 탭" });
    expect(planTab).toHaveAttribute("aria-selected", "true");
    const planPanel = screen.getByRole("region", { name: "계획 검토" });
    expect(within(planPanel).getByText("계획 본문")).toBeInTheDocument();
    expect(within(planPanel).getByRole("button", { name: "승인" })).toBeEnabled();
    // The conversation keeps a one-line notice; the prompt is shared under
    // every tab so feedback is typed without leaving the plan.
    expect(screen.getByTestId("plan-review-notice")).toHaveTextContent("계획안 (rev 1)");
    expect(screen.getByRole("button", { name: "실행" })).toBeInTheDocument();

    fireEvent.click(within(planPanel).getByRole("button", { name: "승인" }));
    await waitFor(() => {
      expect(tauri.invoke).toHaveBeenCalledWith("plan_approve", {
        sessionId: "session-a",
      });
    });
    // Approval keeps the tab as a read-only reference.
    expect(screen.getByRole("tab", { name: "계획 (rev 1) 문서 탭" })).toBeInTheDocument();
    expect(within(planPanel).queryByRole("button", { name: "승인" })).toBeNull();
    expect(within(planPanel).getByText("읽기 전용")).toBeInTheDocument();
    expect(screen.queryByTestId("plan-review-notice")).toBeNull();

    act(() => {
      emit("git", {
        sessionId: "session-a",
        turn: { sha: "b".repeat(40), subject: "계획대로 적용", files: 1 },
      });
    });
    // The turn's commit is a quiet conversation row, not a review surface.
    expect(await screen.findByText(/계획대로 적용/)).toBeInTheDocument();
    expect(screen.getByRole("tab", { name: "계획 (rev 1) 문서 탭" })).toBeInTheDocument();
  });

  it("keeps a closed plan tab closed across session switches and reopens it for a new revision", async () => {
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() => expect(tauri.listeners.has("plan")).toBe(true));

    act(() => {
      emit("plan", {
        sessionId: "session-a",
        markdown: "# 계획\n\n세션 전환 뒤에도 닫힌 상태여야 합니다.",
        revision: 1,
      });
    });
    const planTab = await screen.findByRole("tab", { name: "계획 (rev 1) 문서 탭" });
    expect(planTab).toHaveAttribute("aria-selected", "true");
    expect(
      screen.getByText("세션 전환 뒤에도 닫힌 상태여야 합니다."),
    ).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "계획 (rev 1) 탭 닫기" }));
    expect(screen.queryByRole("tab", { name: "계획 (rev 1) 문서 탭" })).toBeNull();
    expect(screen.getByRole("tab", { name: "대화" })).toHaveAttribute("aria-selected", "true");
    expect(
      screen.queryByText("세션 전환 뒤에도 닫힌 상태여야 합니다."),
    ).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Session B, 유휴" }));
    fireEvent.click(screen.getByRole("button", { name: "Session A, 유휴" }));
    expect(screen.queryByRole("tab", { name: "계획 (rev 1) 문서 탭" })).toBeNull();

    // The conversation notice reopens the closed tab on demand.
    fireEvent.click(screen.getByRole("button", { name: "계획 보기" }));
    expect(screen.getByRole("tab", { name: "계획 (rev 1) 문서 탭" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    fireEvent.click(screen.getByRole("button", { name: "계획 (rev 1) 탭 닫기" }));

    // A new revision reopens and activates the tab.
    act(() => {
      emit("plan", {
        sessionId: "session-a",
        markdown: "# 계획\n\n수정된 계획입니다.",
        revision: 2,
      });
    });
    const revised = await screen.findByRole("tab", { name: "계획 (rev 2) 문서 탭" });
    expect(revised).toHaveAttribute("aria-selected", "true");
    expect(screen.getByText("수정된 계획입니다.")).toBeInTheDocument();
  });

  it("keeps another session writable while the first session is in review", async () => {
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() => expect(tauri.listeners.has("session_activity")).toBe(true));

    act(() => {
      emit("session_activity", {
        sessionId: "session-a",
        activity: "review",
      });
      emit("session_activity", {
        sessionId: "session-b",
        activity: "running_write",
      });
    });

    expect(
      screen.getByRole("button", { name: "Session A, 검토 필요" }),
    ).toBeInTheDocument();
    const writingRow = screen.getByRole("button", {
      name: "Session B, 변경 중",
    });
    expect(writingRow).toBeInTheDocument();

    fireEvent.click(writingRow);
    expect(
      await screen.findByText("격리 워크스페이스에서 변경을 시작합니다."),
    ).toBeInTheDocument();
  });

  it("announces a commit of edits made outside the app", async () => {
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() => expect(tauri.listeners.has("git")).toBe(true));

    act(() => {
      emit("git", {
        sessionId: "session-a",
        external: { sha: "a".repeat(40), subject: "앱 밖 편집", files: 3 },
        turn: { sha: "b".repeat(40), subject: "마린 체력 조정", files: 1 },
      });
    });

    // A commit the user did not ask for gets a sentence naming the file count.
    expect(
      await screen.findByText(/앱 밖에서 바뀐 파일 3개/),
    ).toBeInTheDocument();
  });

  it("reports a failed record without claiming the turn failed", async () => {
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() => expect(tauri.listeners.has("git")).toBe(true));

    act(() => {
      emit("git", {
        sessionId: "session-a",
        warning: "이 턴을 기록하지 못했습니다: 저장소가 잠겼습니다.",
      });
    });

    expect(
      await screen.findByText("이 턴을 기록하지 못했습니다: 저장소가 잠겼습니다."),
    ).toBeInTheDocument();
  });
});

describe("App project history", () => {
  it("opens change history only in the project sidebar", async () => {
    render(<App />);
    const sidebar = await screen.findByRole("complementary", { name: "프로젝트 도구" });
    const tab = await within(sidebar).findByRole("tab", { name: "변경 기록" });
    expect(tauri.invoke).toHaveBeenCalledWith("git_state");
    expect(screen.queryByRole("region", { name: "변경 기록" })).toBeNull();
    expect(tauri.invoke.mock.calls.some(([cmd]) => cmd === "git_log")).toBe(false);
    fireEvent.click(tab);
    const history = within(sidebar).getByRole("region", { name: "변경 기록" });
    fireEvent.click(await within(history).findByText("마린 체력 조정"));
    expect(
      await within(history).findByTestId("commit-file-src/main.eps"),
    ).toHaveTextContent("+new");
    fireEvent.click(within(history).getByRole("button", { name: "뒤로" }));
    expect(within(history).getByRole("listitem")).toHaveTextContent("마린 체력 조정");
    fireEvent.click(within(sidebar).getByRole("tab", { name: "파일" }));
    expect(screen.queryByRole("region", { name: "변경 기록" })).toBeNull();
  });

  it("asks once before committing into a repository the user already had", async () => {
    tauri.repoState = {
      available: true,
      tracked: true,
      nested: false,
      origin: "preexisting",
      consent: "pending",
      warning: null,
    };
    render(<App />);

    const dialog = await screen.findByRole("dialog", {
      name: /git 기록에 커밋해도 될까요/,
    });
    fireEvent.click(
      within(dialog).getByRole("button", { name: "커밋을 허용합니다" }),
    );

    await waitFor(() =>
      expect(tauri.invoke).toHaveBeenCalledWith("git_consent_set", {
        granted: true,
      }),
    );
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });
});

describe("App native compaction", () => {
  it("routes an exact /compact command without starting a chat turn", async () => {
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());

    fireEvent.change(input, { target: { value: "/compact" } });
    fireEvent.click(screen.getByRole("button", { name: "실행" }));

    await waitFor(() => {
      expect(tauri.invoke).toHaveBeenCalledWith("compact", {
        sessionId: "session-a",
      });
    });
    expect(
      await screen.findByText("대화 컨텍스트를 압축했습니다."),
    ).toBeInTheDocument();
    expect(tauri.invoke).not.toHaveBeenCalledWith(
      "chat",
      expect.objectContaining({ text: "/compact" }),
    );
  });
});

describe("App notifications", () => {
  it("opens general settings and persists event channel toggles", async () => {
    render(<App />);
    const settingsButton = await screen.findByRole("button", {
      name: "설정 열기",
    });
    fireEvent.click(settingsButton);

    expect(await screen.findByRole("dialog", { name: "설정" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "알림" }));
    fireEvent.click(
      screen.getByRole("switch", { name: "계획 승인 필요 알림음" }),
    );

    await waitFor(() => {
      expect(tauri.invoke).toHaveBeenCalledWith("app_settings_save", {
        settings: {
          notifications: {
            planApproval: { sound: false, osNotification: true },
            reviewRequired: { sound: true, osNotification: true },
            agentTurnComplete: { sound: true, osNotification: true },
            askResponseRequired: { sound: true, osNotification: true },
          },
          codexLargeContextModels: [],
          deepPlanning: false,
          scmdraftPath: "",
        },
      });
    });

    fireEvent.click(screen.getByRole("button", { name: "소리 미리듣기" }));
    await waitFor(() =>
      expect(tauri.invoke).toHaveBeenCalledWith("notification_sound_preview"),
    );
  });

  it("checks and applies an euddraft update from compile settings", async () => {
    render(<App />);
    fireEvent.click(
      await screen.findByRole("button", { name: "설정 열기" }),
    );
    fireEvent.click(screen.getByRole("button", { name: "컴파일" }));

    expect(
      await screen.findByText("C:/euddraft/euddraft.exe"),
    ).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "최신 버전 확인" }));
    expect(
      await screen.findByText(/새 euddraft v0\.11\.0\.1 버전을 설치할 수 있습니다/),
    ).toBeInTheDocument();
    fireEvent.click(
      screen.getByRole("button", { name: "최신 버전으로 업데이트" }),
    );

    expect(
      await screen.findByText("C:/euddraft/updated/euddraft.exe"),
    ).toBeInTheDocument();
    expect(screen.getByRole("dialog", { name: "설정" })).toBeInTheDocument();
    expect(screen.queryByText("euddraft_update")).not.toBeInTheDocument();
    expect(screen.getByText("최신 버전을 사용 중입니다.")).toBeInTheDocument();
    expect(tauri.invoke).toHaveBeenCalledWith("euddraft_check_update");
    expect(tauri.invoke).toHaveBeenCalledWith("euddraft_update");
  });

  it("opens 설정 > 컴파일 when SCMDraft 2 has no executable yet, and launches once it does", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    let launch: { kind: "launched" | "unconfigured" } = { kind: "unconfigured" };
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "project_open_scmdraft") return launch;
      return baseInvoke?.(command, args);
    });
    render(<App />);
    const open = await screen.findByRole("button", { name: "SCMDraft 2로 열기" });
    await waitFor(() => expect(open).toBeEnabled());
    fireEvent.click(open);

    const dialog = await screen.findByRole("dialog", { name: "설정" });
    expect(within(dialog).getByRole("button", { name: "컴파일" })).toHaveAttribute(
      "aria-current",
      "page",
    );
    expect(within(dialog).getByRole("heading", { name: "SCMDraft 2" })).toBeInTheDocument();
    expect(tauri.invoke).toHaveBeenCalledWith("project_open_scmdraft");

    fireEvent.keyDown(dialog, { key: "Escape" });
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "설정" })).not.toBeInTheDocument(),
    );
    launch = { kind: "launched" };
    fireEvent.click(screen.getByRole("button", { name: "SCMDraft 2로 열기" }));
    await waitFor(() =>
      expect(tauri.invoke.mock.calls.filter(([command]) => command === "project_open_scmdraft")).toHaveLength(2),
    );
    expect(screen.queryByRole("dialog", { name: "설정" })).not.toBeInTheDocument();
  });

  it("notifies once when a new plan arrives", async () => {
    const focus = vi.spyOn(document, "hasFocus").mockReturnValue(false);
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() => expect(tauri.listeners.has("plan")).toBe(true));

    act(() => {
      emit("plan", {
        sessionId: "session-a",
        markdown: "# 계획",
        revision: 1,
      });
      emit("plan", {
        sessionId: "session-a",
        markdown: "# 계획",
        revision: 1,
      });
      emit("plan", {
        sessionId: "session-a",
        markdown: "# 수정 계획",
        revision: 2,
      });
    });

    await waitFor(() => {
      const attentionCalls = tauri.invoke.mock.calls.filter(
        ([command]) => command === "attention_notify",
      );
      expect(attentionCalls).toEqual([
        [
          "attention_notify",
          { kind: "planApproval", showOs: true, sessionId: "session-a" },
        ],
        [
          "attention_notify",
          { kind: "planApproval", showOs: true, sessionId: "session-a" },
        ],
      ]);
    });
    focus.mockRestore();
  });

  it("notifies once for a new ASK request", async () => {
    const focus = vi.spyOn(document, "hasFocus").mockReturnValue(false);
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() => expect(tauri.listeners.has("ask")).toBe(true));
    tauri.invoke.mockClear();

    const payload = {
      sessionId: "session-a",
      requestId: "ask-1",
      questions: [
        {
          id: "mode",
          question: "방식을 고르세요.",
          multi: false,
          options: [],
        },
      ],
    };
    act(() => {
      emit("ask", payload);
      emit("ask", payload);
    });

    await waitFor(() => {
      const attentionCalls = tauri.invoke.mock.calls.filter(
        ([command]) => command === "attention_notify",
      );
      expect(attentionCalls).toEqual([
        [
          "attention_notify",
          {
            kind: "askResponseRequired",
            showOs: true,
            sessionId: "session-a",
          },
        ],
      ]);
    });
    focus.mockRestore();
  });

  it("notifies when ordinary turns settle but not when review starts", async () => {
    const focus = vi.spyOn(document, "hasFocus").mockReturnValue(false);
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() =>
      expect(tauri.listeners.has("session_activity")).toBe(true),
    );
    tauri.invoke.mockClear();

    act(() => {
      emit("session_activity", {
        sessionId: "session-a",
        activity: "running_read",
      });
      emit("session_activity", {
        sessionId: "session-a",
        activity: "idle",
      });
      emit("session_activity", {
        sessionId: "session-a",
        activity: "running_read",
      });
      emit("session_activity", {
        sessionId: "session-a",
        activity: "review",
      });
      emit("session_activity", {
        sessionId: "session-a",
        activity: "running_write",
      });
      emit("session_activity", {
        sessionId: "session-a",
        activity: "error",
      });
    });

    await waitFor(() => {
      const attentionCalls = tauri.invoke.mock.calls.filter(
        ([command]) => command === "attention_notify",
      );
      expect(attentionCalls).toEqual([
        [
          "attention_notify",
          {
            kind: "agentTurnComplete",
            showOs: true,
            sessionId: "session-a",
          },
        ],
        [
          "attention_notify",
          {
            kind: "agentTurnComplete",
            showOs: true,
            sessionId: "session-a",
          },
        ],
      ]);
    });
    focus.mockRestore();
  });

  it("selects the session named by a clicked OS notification", async () => {
    render(<App />);
    await screen.findByRole("button", { name: "Session A, 유휴" });
    await waitFor(() =>
      expect(tauri.listeners.has("notification_activated")).toBe(true),
    );

    act(() => {
      emit("notification_activated", { sessionId: "session-b" });
    });

    expect(
      screen.getByRole("button", { name: "Session B, 유휴" }),
    ).toHaveAttribute("aria-current", "page");
  });
});

describe("App play window", () => {
  const held = { state: "held", tick: 24, savedTick: null, end: null };

  /** Answers these play commands for project "a", whose game is open and held by default. */
  function mockPlay(
    commands: Record<string, (args?: Record<string, unknown>) => unknown>,
  ) {
    const baseInvoke = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "status") return { compiling: false, project: "Project", projectId: "a" };
      if (command in commands) return commands[command](args);
      if (command === "game_play_state") return { available: true, game: held };
      return baseInvoke?.(command, args);
    });
  }

  it("controls the game and follows the events of its project", async () => {
    mockPlay({
      game_play_control: () => ({ available: true, game: { ...held, tick: 25 } }),
    });

    render(<App />);
    expect(await screen.findByText("틱 24")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "+1틱" }));
    expect(await screen.findByText("틱 25")).toBeInTheDocument();
    expect(tauri.invoke).toHaveBeenCalledWith("game_play_control", { action: "advance", ticks: 1 });

    act(() => emit("game-play", { projectId: "b", view: { available: false, game: null } }));
    expect(screen.getByText("틱 25")).toBeInTheDocument();
    act(() => emit("game-play", { projectId: "a", view: { available: false, game: null } }));
    expect(screen.queryByText("틱 25")).not.toBeInTheDocument();
  });

  it("drops the result of a step that the close replaced", async () => {
    let finishStep!: (value: unknown) => void;
    mockPlay({
      game_play_control: (args) =>
        args?.action === "close"
          ? { available: true, game: null }
          : new Promise((resolve) => {
              finishStep = resolve;
            }),
    });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "+100틱" }));

    const bar = screen.getByRole("region", { name: "플레이 조작" });
    fireEvent.click(within(bar).getByRole("button", { name: "게임 종료" }));
    await waitFor(() => expect(bar).not.toBeInTheDocument());
    await act(async () => finishStep({ available: true, game: held }));

    expect(screen.queryByRole("region", { name: "플레이 조작" })).not.toBeInTheDocument();
  });
});

describe("App setup payload compatibility", () => {
  it("continues to provider setup after an explicit open with nullable options", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "setup_status" || command === "project_open") {
        return {
          projectPath: "C:/Project",
          projectValid: true,
          euddraftPath: "C:/euddraft/euddraft.exe",
          euddraftValid: true,
          assetsReady: true,
          defaultProvider: null,
          providers: providerStatuses.map((status) => ({
            ...status,
            availability: "unavailable",
            selectedAsDefault: false,
            detailCode: null,
          })),
          projectOpened: command === "project_open",
          setupRequired: true,
          error: null,
        };
      }
      return baseInvoke?.(command, args);
    });

    render(<App />);
    expect(
      await screen.findByRole("combobox", { name: "기본 AI 제공자 선택" }),
    ).toBeInTheDocument();
    expect(screen.queryByText(/Unknown IPC message payload/)).not.toBeInTheDocument();
  });
});

describe("App provider login cancellation", () => {
  it("cancels the exact pending attempt and stops the waiting state", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    const firstRunStatuses = providerStatuses.map((status) => ({
      ...status,
      availability:
        status.provider === "antigravity"
          ? ("needs-authentication" as const)
          : status.availability,
      selectedAsDefault: status.provider === "antigravity",
    }));
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "setup_status" || command === "project_open") {
        return {
          projectPath: "C:/Project",
          projectValid: true,
          euddraftPath: "C:/euddraft/euddraft.exe",
          euddraftValid: true,
          assetsReady: true,
          defaultProvider: "antigravity",
          providers: firstRunStatuses,
          projectOpened: command === "project_open",
          setupRequired: true,
        };
      }
      if (command === "provider_login_start") return "attempt-antigravity";
      if (command === "provider_login_cancel") return undefined;
      if (command === "provider_login_status") {
        return firstRunStatuses.find((status) => status.provider === args?.provider);
      }
      return baseInvoke?.(command, args);
    });

    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Google 로그인" }));
    fireEvent.click(await screen.findByRole("button", { name: "로그인 취소" }));

    await waitFor(() =>
      expect(tauri.invoke).toHaveBeenCalledWith("provider_login_cancel", {
        provider: "antigravity",
        attemptId: "attempt-antigravity",
      }),
    );
    expect(await screen.findByRole("button", { name: "Google 로그인" })).toBeInTheDocument();
    expect(screen.getByText("연결 작업이 취소되었습니다.")).toBeInTheDocument();
  });
});

describe("App project tools sidebar", () => {
  it("closes and reopens the tabbed sidebar with one header toggle", async () => {
    render(<App />);

    expect(
      await screen.findByRole("complementary", { name: "프로젝트 도구" }),
    ).toBeInTheDocument();
    expect(screen.getByRole("tab", { name: "DAT 위키" })).toBeInTheDocument();
    expect(screen.queryByRole("tab", { name: "메모리" })).not.toBeInTheDocument();
    expect(screen.getByRole("tab", { name: "파일" })).toBeInTheDocument();
    expect(
      within(screen.getByRole("complementary", { name: "프로젝트 도구" })).queryByRole(
        "button",
        { name: /닫기/ },
      ),
    ).not.toBeInTheDocument();

    fireEvent.click(
      screen.getByRole("button", { name: "프로젝트 도구 닫기" }),
    );
    expect(
      screen.queryByRole("complementary", { name: "프로젝트 도구" }),
    ).not.toBeInTheDocument();

    fireEvent.click(
      screen.getByRole("button", { name: "프로젝트 도구 열기" }),
    );
    expect(
      screen.getByRole("complementary", { name: "프로젝트 도구" }),
    ).toBeInTheDocument();
  });
});

describe("App center document tabs", () => {
  it("opens workspace files as center tabs and returns to the conversation", async () => {
    render(<App />);

    // The file tree is the default right-panel tab and loads with the project.
    const sidebar = await screen.findByRole("complementary", {
      name: "프로젝트 도구",
    });
    expect(screen.getByRole("tab", { name: "파일" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    // The root lists the real project layout, folders first.
    expect(within(sidebar).getByRole("button", { name: /project\.eap/ })).toBeInTheDocument();
    for (const folder of [".eud-agent", "workspace", "specs"]) {
      fireEvent.click(
        await within(sidebar).findByRole("button", { name: `${folder} 폴더 펼치기` }),
      );
    }
    fireEvent.click(
      await within(sidebar).findByRole("button", { name: /combat\.md/ }),
    );

    // A center tab opens with the document body; the tree keeps its place.
    const documentTab = await screen.findByRole("tab", {
      name: "combat.md 문서 탭",
    });
    expect(documentTab).toHaveAttribute("aria-selected", "true");
    await screen.findByText(".eud-agent/workspace/specs/combat.md");
    expect(screen.getByText(/문서 본문/)).toBeInTheDocument();
    expect(screen.getByText("검토 대상 문서")).toBeInTheDocument();
    expect(
      within(sidebar).getByRole("button", { name: /combat\.md/ }),
    ).toHaveAttribute("aria-current", "page");

    // An EPS source is a plain project file shown in the read-only Monaco
    // viewer with the TypeScript grammar; a map opens as a notice, not text.
    fireEvent.click(await within(sidebar).findByRole("button", { name: "src 폴더 펼치기" }));
    fireEvent.click(await within(sidebar).findByRole("button", { name: /main\.eps/ }));
    await screen.findByText("src/main.eps");
    expect(screen.getByText("프로젝트 파일")).toBeInTheDocument();
    const epsEditor = await screen.findByRole("textbox", { name: "src/main.eps 소스" });
    expect(epsEditor).toHaveAttribute("data-language", "typescript");
    expect(epsEditor).toHaveAttribute("readonly");
    fireEvent.click(await within(sidebar).findByRole("button", { name: "maps 폴더 펼치기" }));
    fireEvent.click(await within(sidebar).findByRole("button", { name: /source\.scx/ }));
    await screen.findByRole("tab", { name: "source.scx 문서 탭" });
    expect(await screen.findByRole("status")).toHaveTextContent(/바이너리 · 2 KB/);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("tab", { name: "combat.md 문서 탭" }));

    // The conversation tab still exists and reactivates without refetching.
    fireEvent.click(screen.getByRole("tab", { name: "대화" }));
    expect(screen.getByRole("tab", { name: "대화" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    expect(documentTab).toHaveAttribute("aria-selected", "false");

    // Closing the document tab removes it and returns to the conversation.
    fireEvent.click(
      screen.getByRole("button", { name: "combat.md 탭 닫기" }),
    );
    expect(
      screen.queryByRole("tab", { name: "combat.md 문서 탭" }),
    ).not.toBeInTheDocument();
    expect(screen.getByRole("tab", { name: "대화" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
  });

  it("closes the active document tab with Ctrl+W", async () => {
    render(<App />);
    const sidebar = await screen.findByRole("complementary", {
      name: "프로젝트 도구",
    });
    for (const folder of [".eud-agent", "workspace", "specs"]) {
      fireEvent.click(
        await within(sidebar).findByRole("button", { name: `${folder} 폴더 펼치기` }),
      );
    }
    fireEvent.click(
      await within(sidebar).findByRole("button", { name: "combat.md" }),
    );
    await screen.findByRole("tab", { name: "combat.md 문서 탭" });

    fireEvent.keyDown(window, { key: "w", ctrlKey: true });
    expect(
      screen.queryByRole("tab", { name: "combat.md 문서 탭" }),
    ).not.toBeInTheDocument();
    expect(screen.getByRole("tab", { name: "대화" })).toHaveAttribute(
      "aria-selected",
      "true",
    );

    // Ctrl+W never closes the pinned conversation tab.
    fireEvent.keyDown(window, { key: "w", ctrlKey: true });
    expect(screen.getByRole("tab", { name: "대화" })).toBeInTheDocument();
  });

  it("opens a project file by name from Quick Open (Ctrl+P)", async () => {
    render(<App />);
    const sidebar = await screen.findByRole("complementary", {
      name: "프로젝트 도구",
    });
    await within(sidebar).findByRole("button", { name: "src 폴더 펼치기" });

    // Under the Korean IME the key is the jamo; the physical key still matches.
    fireEvent.keyDown(window, { key: "ㅔ", code: "KeyP", ctrlKey: true });
    const input = await screen.findByPlaceholderText("파일 이름으로 검색");
    fireEvent.change(input, { target: { value: "main" } });
    fireEvent.keyDown(input, { key: "Enter" });

    expect(
      await screen.findByRole("tab", { name: "main.eps 문서 탭" }),
    ).toHaveAttribute("aria-selected", "true");
    await waitFor(() =>
      expect(screen.queryByPlaceholderText("파일 이름으로 검색")).not.toBeInTheDocument(),
    );
  });

  it("does not repeat the file tree's content search when the file list refreshes", async () => {
    render(<App />);
    const sidebar = await screen.findByRole("complementary", {
      name: "프로젝트 도구",
    });
    await within(sidebar).findByRole("button", { name: "src 폴더 펼치기" });
    const searches = () =>
      tauri.invoke.mock.calls.filter(([command]) => command === "workspace_search").length;
    const lists = () =>
      tauri.invoke.mock.calls.filter(([command]) => command === "workspace_list").length;

    fireEvent.change(within(sidebar).getByRole("searchbox", { name: "내용 검색" }), {
      target: { value: "main" },
    });
    await waitFor(() => expect(searches()).toBe(1));
    const listed = lists();
    fireEvent.click(within(sidebar).getByRole("button", { name: "워크스페이스 새로 고침" }));
    await waitFor(() => expect(lists()).toBe(listed + 1));
    await new Promise((resolve) => setTimeout(resolve, 300));
    expect(searches()).toBe(1);
  });
});

describe("App document tab cap", () => {
  it("replaces the active document tab instead of growing past the cap", async () => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    const files = Array.from({ length: 12 }, (_, index) => ({
      path: `specs/doc-${index}.md`,
      size: 16,
    }));
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "workspace_list") {
        return { project: "Project", workspaceId: "a".repeat(64), files };
      }
      return baseInvoke?.(command, args);
    });

    render(<App />);
    const sidebar = await screen.findByRole("complementary", {
      name: "프로젝트 도구",
    });
    fireEvent.click(
      await within(sidebar).findByRole("button", { name: "specs 폴더 펼치기" }),
    );

    // Open more files than the cap allows.
    for (const { path } of files) {
      const leaf = path.slice(path.lastIndexOf("/") + 1);
      fireEvent.click(
        await within(sidebar).findByRole("button", {
          name: new RegExp(`^${leaf.replace(".", "\\.")}$`),
        }),
      );
    }

    const strip = screen.getByRole("tablist", { name: "열린 문서" });
    await waitFor(() => {
      // 1 pinned 대화 tab + at most 8 document tabs.
      expect(within(strip).getAllByRole("tab").length).toBeLessThanOrEqual(9);
    });
    // The newest file is active; the previously active tab was replaced, so
    // the earliest opened tabs survive (preview-reuse, not FIFO eviction).
    expect(
      screen.getByRole("tab", { name: "doc-11.md 문서 탭" }),
    ).toHaveAttribute("aria-selected", "true");
    expect(
      screen.queryByRole("tab", { name: "doc-10.md 문서 탭" }),
    ).not.toBeInTheDocument();
    expect(
      screen.getByRole("tab", { name: "doc-0.md 문서 탭" }),
    ).toBeInTheDocument();
  });
});

describe("App split panes", () => {
  const worker = (status: Record<string, unknown>) => ({
    id: "worker-1",
    childSessionId: "worker-session",
    parentRequestId: "req-1",
    title: "트리거 정리",
    goal: "트리거 파일을 정리해 줘",
    status,
    commits: [],
    changedFiles: [],
    reported: false,
    createdAt: 1,
    updatedAt: 2,
  });

  async function openProject() {
    render(<App />);
    const input = await screen.findByRole("combobox", { name: "지시 입력" });
    await waitFor(() => expect(input).toBeEnabled());
    await screen.findByRole("region", { name: "Session A 대화 창 (선택됨)" });
    const expandSidebar = screen.queryByRole("button", { name: "세션 사이드바 펼치기" });
    if (expandSidebar) fireEvent.click(expandSidebar);
    return input;
  }

  it.each([
    [undefined, "작업자"],
    ["research", "코드·문서 조사"],
    ["map_research", "맵 조사"],
    ["implementation", "구현"],
  ])("opens a pane for a %s worker the model started and records its turn", async (profile, label) => {
    await openProject();
    await waitFor(() => expect(tauri.listeners.has("worker")).toBe(true));
    act(() => {
      emit("worker", {
        sessionId: "session-a",
        worker: { ...worker({ kind: "queued" }), ...(profile ? { profile } : {}) },
        session: {
          id: "worker-session",
          name: "트리거 정리",
          project: "Project",
          kind: "eps",
          provider: "codex",
          model: "gpt-test",
          createdAt: 3,
          lastConversationAt: 3_000,
          workerParent: "session-a",
        },
        clientTurnId: "turn-worker",
        text: "[background worker]\n\n[goal]\n트리거 파일을 정리해 줘",
      });
    });

    const pane = await screen.findByRole("region", { name: "트리거 정리 대화 창" });
    expect(within(pane).getByTitle(`${label} · Session A`)).toHaveTextContent(`${label} ·Session A`);
    expect(within(pane).getByText("대기")).toBeInTheDocument();
    expect(within(pane).getByText(/트리거 파일을 정리해 줘/)).toBeInTheDocument();
    // The parent keeps focus; the worker is listed with its badge.
    expect(
      screen.getByRole("region", { name: "Session A 대화 창 (선택됨)" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: /^트리거 정리, 작업자, / }),
    ).toBeInTheDocument();

    act(() => {
      emit("worker", { sessionId: "session-a", worker: { ...worker({ kind: "running" }), ...(profile ? { profile } : {}) } });
    });
    expect(await within(pane).findByText("실행 중")).toBeInTheDocument();
    expect(tauri.invoke.mock.calls.filter(([command]) => command === "chat")).toHaveLength(0);

    const nestedWorkers = screen.getByRole("list", { name: "Session A 작업자" });
    const childButton = within(nestedWorkers).getByRole("button", { name: /^트리거 정리, 작업자, / });
    fireEvent.click(childButton);
    await screen.findByRole("region", { name: "트리거 정리 대화 창 (선택됨)" });
    act(() => {
      emit("worker", { sessionId: "session-a", worker: worker({ kind: "settled" }) });
    });
    expect(screen.queryByRole("region", { name: /트리거 정리 대화 창/ })).not.toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Session A 대화 창 (선택됨)" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^트리거 정리, 작업자, / })).not.toBeInTheDocument();
    expect(screen.queryByRole("list", { name: "Session A 작업자" })).not.toBeInTheDocument();
    act(() => {
      emit("worker", { sessionId: "session-a", worker: worker({ kind: "settled" }) });
    });
    expect(screen.queryByRole("region", { name: /트리거 정리 대화 창/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^트리거 정리, 작업자, / })).not.toBeInTheDocument();
  });

  it.each([
    { kind: "settled" }, { kind: "failed", reason: "provider failed" },
    { kind: "cancelled" }, { kind: "interrupted", reason: "restart" },
  ])("keeps restored $kind workers out of navigation and focuses a main thread", async (status) => {
    const baseInvoke = tauri.invoke.getMockImplementation();
    const child = {
      ...sessionRecords[0], id: "worker-session", name: "트리거 정리",
      lastConversationAt: 4_000, workerParent: "session-a",
    };
    tauri.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "session_list") return [child, ...sessionRecords];
      if (command === "session_load" && args?.id === "worker-session") return child;
      if (command === "session_load" && args?.id === "session-a") {
        return { ...sessionRecords[0], workers: [worker(status)] };
      }
      return baseInvoke?.(command, args);
    });
    await openProject();
    expect(screen.queryByRole("button", { name: /^트리거 정리, 작업자, / })).not.toBeInTheDocument();
    expect(screen.queryByRole("region", { name: /트리거 정리 대화 창/ })).not.toBeInTheDocument();
  });

  it.each([false, true])("preserves ASK answers when a worker pane closes (collapsed=%s)", async (collapsed) => {
    await openProject();
    await waitFor(() => expect(tauri.listeners.has("worker")).toBe(true));
    act(() => {
      emit("worker", {
        sessionId: "session-a",
        worker: worker({ kind: "running" }),
        session: {
          id: "worker-session", name: "트리거 정리", project: "Project", kind: "eps",
          provider: "codex", model: "gpt-test", createdAt: 3, lastConversationAt: 3_000, workerParent: "session-a",
        },
        clientTurnId: "turn-worker-ask", text: "트리거를 조사합니다.",
      });
    });
    await screen.findByRole("region", { name: "트리거 정리 대화 창" });
    act(() => {
      emit("ask", {
        sessionId: "session-a", requestId: "ask-with-worker",
        questions: [
          { id: "mode", header: "방식", question: "방식을 고르세요.", multi: false, options: [{ label: "빠르게" }] },
          { id: "details", header: "상세", question: "필요한 내용을 알려 주세요.", multi: true, options: [{ label: "로그" }] },
        ],
      });
    });
    expect(screen.getByRole("region", { name: "트리거 정리 대화 창" })).toBeInTheDocument();
    fireEvent.click(screen.getByLabelText("빠르게"));
    fireEvent.click(screen.getByRole("button", { name: "다음 질문" }));
    fireEvent.click(screen.getByLabelText("로그"));
    fireEvent.change(screen.getByLabelText("기타 입력"), { target: { value: "작성 중인 추가 내용" } });
    if (collapsed) fireEvent.click(screen.getByRole("button", { name: "질문 접기" }));

    act(() => {
      emit("worker", { sessionId: "session-a", worker: worker({ kind: "settled" }) });
    });

    expect(screen.queryByRole("region", { name: /트리거 정리 대화 창/ })).not.toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Session A 대화 창 (선택됨)" })).toBeInTheDocument();
    if (collapsed) fireEvent.click(screen.getByRole("button", { name: "질문 펼치기" }));
    expect(screen.getByRole("tab", { name: /상세/ })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByLabelText("기타 입력")).toHaveValue("작성 중인 추가 내용");
    expect(screen.getByLabelText("로그")).toBeChecked();
    fireEvent.click(screen.getByRole("tab", { name: /방식/ }));
    expect(screen.getByLabelText("빠르게")).toBeChecked();
    fireEvent.click(screen.getByRole("tab", { name: /상세/ }));
    fireEvent.click(screen.getByRole("button", { name: "답변 전달" }));
    await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("ask_response", {
      sessionId: "session-a", requestId: "ask-with-worker",
      answers: { mode: { answers: ["빠르게"] }, details: { answers: ["로그", "작성 중인 추가 내용"] } },
    }));
  });

  it("targets a worker from the composer, restores the split, and folds the result", async () => {
    const input = await openProject();
    const user = userEvent.setup();
    await waitFor(() => expect(tauri.listeners.has("worker")).toBe(true));
    act(() => {
      for (const id of ["1", "2", "3"]) {
        emit("worker", {
          sessionId: "session-a",
          worker: {
            ...worker({ kind: "running" }), id, childSessionId: "worker-" + id, title: "작업 " + id,
          },
          session: {
            id: "worker-" + id, name: "작업 " + id, project: "Project", kind: "eps",
            provider: "codex", model: "gpt-test", createdAt: 3, lastConversationAt: 3_000, workerParent: "session-a",
          },
          clientTurnId: "turn-" + id, text: "코드를 조사합니다.",
        });
      }
    });
    const target = await screen.findByRole("button", { name: "전송 대상" });
    expect(target).toHaveTextContent("Session A");
    await user.click(target);
    await user.click(await screen.findByRole("menuitemradio", { name: "작업 2" }));
    expect(target).toHaveTextContent("작업 2");
    const selected = screen.getByRole("region", { name: "작업 2 대화 창 (선택됨)" });
    fireEvent.click(within(selected).getByRole("button", { name: "창 확대" }));
    expect(screen.queryByRole("region", { name: "Session A 대화 창" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "분할 보기로 복원" }));
    expect(screen.getByRole("region", { name: "Session A 대화 창" })).toBeInTheDocument();
    fireEvent.change(input, { target: { value: "이 파일도 확인해 줘" } });
    fireEvent.click(screen.getByRole("button", { name: "작업 중인 AI에게 전달" }));
    await waitFor(() => expect(tauri.invoke).toHaveBeenCalledWith("chat_steer",
      expect.objectContaining({ sessionId: "worker-2", text: "이 파일도 확인해 줘" })));
    act(() => emit("worker", {
      sessionId: "session-a",
      worker: {
        ...worker({ kind: "settled" }), id: "2", childSessionId: "worker-2",
        title: "작업 2", summary: "코드 확인 완료",
      },
    }));
    expect(target).toHaveTextContent("Session A");
    await user.click(screen.getByRole("button", { name: "작업 2 결과 보기" }));
    expect(await screen.findByRole("dialog")).toHaveTextContent("코드 확인 완료");
  });

  it("silently starts the parent's continuation turn after a worker settled", async () => {
    await openProject();
    await waitFor(() => expect(tauri.listeners.has("worker")).toBe(true));
    act(() => {
      emit("worker", {
        sessionId: "session-a",
        worker: worker({ kind: "settled" }),
        continuation: {
          clientTurnId: "turn-continue",
          text: "작업자 결과를 확인했습니다. [workers] 상태를 기준으로 이어서 진행해 주세요.",
        },
      });
    });
    const parent = screen.getByRole("region", { name: "Session A 대화 창 (선택됨)" });
    expect(
      within(parent).queryByText(
        "작업자 결과를 확인했습니다. [workers] 상태를 기준으로 이어서 진행해 주세요.",
      ),
    ).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "작업 중인 AI에게 전달" })).toBeInTheDocument();
    expect(tauri.invoke.mock.calls.filter(([command]) => command === "chat")).toHaveLength(0);
  });

  it("splits, moves focus by click and Alt+Arrow, and sends to the focused pane", async () => {
    const input = await openProject();
    const first = screen.getByRole("region", { name: "Session A 대화 창 (선택됨)" });
    fireEvent.click(within(first).getByRole("button", { name: "좌우 분할" }));

    // The new pane holds a fresh draft and takes focus.
    await screen.findByRole("region", { name: "새 대화 대화 창 (선택됨)" });
    expect(screen.getByRole("region", { name: "Session A 대화 창" })).toBeInTheDocument();

    fireEvent.keyDown(window, { key: "ArrowLeft", altKey: true });
    await screen.findByRole("region", { name: "Session A 대화 창 (선택됨)" });
    fireEvent.keyDown(window, { key: "ArrowRight", altKey: true });
    await screen.findByRole("region", { name: "새 대화 대화 창 (선택됨)" });

    fireEvent.mouseDown(screen.getByRole("region", { name: "Session A 대화 창" }));
    await screen.findByRole("region", { name: "Session A 대화 창 (선택됨)" });

    fireEvent.change(input, { target: { value: "pane message" } });
    fireEvent.click(screen.getByRole("button", { name: "실행" }));
    await waitFor(() =>
      expect(tauri.invoke).toHaveBeenCalledWith("chat", {
        sessionId: "session-a",
        clientTurnId: expect.any(String),
        text: "pane message",
        attachments: [],
        mentions: [],
        executionMode: "interactive",
      }),
    );

    // Closing the empty draft's pane leaves one pane and drops the draft.
    const draft = screen.getByRole("region", { name: "새 대화 대화 창" });
    fireEvent.click(within(draft).getByRole("button", { name: "창 닫기" }));
    await waitFor(() =>
      expect(screen.queryByRole("region", { name: "새 대화 대화 창" })).not.toBeInTheDocument(),
    );
    expect(
      within(screen.getByRole("region", { name: "Session A 대화 창 (선택됨)" })).queryByRole(
        "button",
        { name: "창 닫기" },
      ),
    ).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "전송 대상" })).not.toBeInTheDocument();
  });
});

describe("projectOpenError", () => {
  it("shows a worded refusal as it is, in either language", () => {
    expect(projectOpenError("이미 다른 창에서 열려 있습니다.")).toBe("이미 다른 창에서 열려 있습니다.");
    expect(projectOpenError("Error: No project is open. Open a project first.")).toBe(
      "No project is open. Open a project first.",
    );
  });

  it("wraps a raw protocol code in the generic failure", () => {
    const message = projectOpenError("invalid_project: manifest_missing");
    expect(message).not.toBe("manifest_missing");
    expect(message).toContain("manifest_missing");
  });
});
