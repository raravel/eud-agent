import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { CliUpdate, startCliUpdates } from "./CliUpdate";
import { invoke } from "@/lib/transport";

vi.mock("@/lib/transport", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ Channel: class {} }));

it("keeps preferences separate, refreshes on update and protects external CLIs", async () => {
  Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
  const user = userEvent.setup();
  const changed = vi.fn();
  window.addEventListener("cli-updated", changed);
  localStorage.setItem("cli-auto-update:codex", "false");
  vi.mocked(invoke).mockImplementation(async (_, args) => {
    const { provider, apply } = args as { provider: string; apply: boolean };
    return {
      managed: provider === "codex", current: apply ? "2.0.0" : "1.0.0",
      latest: "2.0.0", updated: apply && provider === "codex", percent: null,
    };
  });
  startCliUpdates();
  startCliUpdates();
  expect(invoke).toHaveBeenCalledTimes(1);
  expect(invoke).toHaveBeenCalledWith("provider_cli_update", expect.objectContaining({
    provider: "claude-code", automatic: true, apply: true,
  }));
  render(<><CliUpdate provider="codex" disabled={false} /><CliUpdate provider="claude-code" disabled={false} /></>);
  const toggle = await screen.findByRole("switch");
  expect(toggle).not.toBeChecked();
  await user.click(toggle);
  expect(localStorage.getItem("cli-auto-update:codex")).toBe("true");
  expect(localStorage.getItem("cli-auto-update:claude-code")).toBeNull();
  await user.click(screen.getByRole("button", { name: /지금 업데이트|Update now/ }));
  await waitFor(() => expect(changed).toHaveBeenCalledTimes(1));
  expect(changed.mock.calls[0][0].detail).toBe("codex");
  expect(screen.getAllByRole("switch")).toHaveLength(1);
  window.removeEventListener("cli-updated", changed);
  Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
  localStorage.removeItem("cli-auto-update:codex");
});
