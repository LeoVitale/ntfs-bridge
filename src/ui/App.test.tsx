import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { FakeGateway } from "../services/fake";
import { createAppStore } from "../state/store";
import { App, type Listen } from "./App";

function start(gateway = new FakeGateway().add("/Docs", "dir").add("/Docs/a.txt").add("/b.txt").add("/c.txt")) {
  let on!: Parameters<Listen>[0];
  const store = createAppStore(gateway);
  render(<App store={store} listen={(handlers) => ((on = handlers), () => {})} />);
  return { gateway, store, user: userEvent.setup(), window: () => on };
}

async function opened(gateway?: FakeGateway) {
  const app = start(gateway);
  await app.user.click(await screen.findByRole("button", { name: "Abrir Viagem" }));
  await screen.findByRole("listbox");
  return app;
}

const selected = () => screen.queryAllByRole("option", { selected: true }).map((o) => o.querySelector(".col-name")!.textContent);

it("tells what to do when there is no drive", async () => {
  const gateway = new FakeGateway();
  gateway.drives = [];
  start(gateway);
  expect(await screen.findByText("Conecte um SSD ou HD em formato NTFS")).toBeInTheDocument();
});

it("browses with the mouse and the keyboard", async () => {
  const { user } = await opened();
  await user.dblClick(screen.getByText("Docs"));
  expect(await screen.findByText("a.txt")).toBeInTheDocument();
  screen.getByRole("listbox").focus();
  await user.keyboard("{Backspace}");
  await screen.findByText("b.txt");
  await waitFor(() => expect(selected()).toEqual(["Docs"]));
  await user.keyboard("{ArrowDown}");
  expect(selected()).toEqual(["b.txt"]);
  await user.keyboard("{Shift>}{ArrowDown}{/Shift}");
  expect(selected()).toEqual(["b.txt", "c.txt"]);
});

it("validates a new folder name while typing", async () => {
  const { user, gateway } = await opened();
  await user.click(screen.getByRole("button", { name: "Nova pasta" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.type(dialog.getByLabelText("Nome"), "docs");
  expect(dialog.getByRole("alert")).toHaveTextContent("Já existe");
  expect(dialog.getByRole("button", { name: "Criar pasta" })).toBeDisabled();
  await user.type(dialog.getByLabelText("Nome"), " novos{Enter}");
  await waitFor(() => expect(gateway.calls).toContain("mkdir /docs novos"));
});

it("only deletes after confirmation", async () => {
  const { user, gateway } = await opened();
  await user.click(screen.getByText("b.txt"));
  await user.click(screen.getByRole("button", { name: "Excluir" }));
  await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Cancelar" }));
  expect(gateway.files.has("/b.txt")).toBe(true);
  await user.click(screen.getByRole("button", { name: "Excluir" }));
  await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Excluir" }));
  await waitFor(() => expect(gateway.files.has("/b.txt")).toBe(false));
});

it("copies dropped files and shows progress", async () => {
  const { gateway, window } = await opened();
  gateway.hold = true;
  act(() => window().dragging(true));
  expect(screen.getByText("Solte para copiar para Viagem")).toBeInTheDocument();
  act(() => {
    window().dragging(false);
    window().dropped(["/pc/filme.mp4"]);
  });
  expect(await screen.findByText("Copiando para o drive")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Ejetar Viagem" })).toBeDisabled();
  await act(async () => gateway.finish());
  expect(await screen.findByText("filme.mp4")).toBeInTheDocument();
});

it("blocks writing on an unsafe drive until the person insists", async () => {
  const gateway = new FakeGateway().add("/b.txt");
  gateway.readOnlyReason = "unclean";
  const { user } = await opened(gateway);
  expect(screen.getByRole("button", { name: "Nova pasta" })).toBeDisabled();
  await user.click(screen.getByRole("button", { name: "Gravar mesmo assim" }));
  await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Gravar mesmo assim" }));
  await waitFor(() => expect(gateway.calls).toContain("open d1 force"));
  await waitFor(() => expect(screen.getByRole("button", { name: "Nova pasta" })).toBeEnabled());
});

it("opens the drive in Finder, or in Explorer on Windows", async () => {
  const { user, gateway } = await opened();
  await user.click(screen.getByRole("button", { name: "Abrir no Finder" }));
  expect(gateway.calls).toContain("reveal d1");
  gateway.location = "E:\\";
  act(() => void window.dispatchEvent(new Event("focus")));
  expect(await screen.findByRole("button", { name: "Abrir no Explorador de Arquivos" })).toBeInTheDocument();
});

it("shows what changed in Finder when the window comes back", async () => {
  const { gateway } = await opened();
  gateway.add("/do finder.txt");
  act(() => void window.dispatchEvent(new Event("focus")));
  expect(await screen.findByText("do finder.txt")).toBeInTheDocument();
});

it("keeps the drive open when another program is using it", async () => {
  const { user, gateway } = await opened();
  gateway.failNext = { code: "busy", detail: "" };
  await user.click(screen.getByRole("button", { name: "Ejetar Viagem" }));
  expect(await screen.findByText(/Outro programa está usando o drive/)).toBeInTheDocument();
  expect(screen.getByRole("listbox")).toBeInTheDocument();
});

it("keeps the warnings about files until each is closed", async () => {
  const { user, store, window } = await opened();
  act(() => {
    window().driveLost({ drive: "d2", name: "Backup" });
    window().driveLost({ drive: "d1", name: "Viagem" });
  });
  vi.useFakeTimers();
  act(() => store.getState().notify("ok", "Drive ejetado."));
  act(() => void vi.advanceTimersByTime(60_000));
  vi.useRealTimers();
  expect(screen.queryByText("Drive ejetado.")).toBeNull();
  expect(screen.getByText(/“Backup” parou de responder/)).toBeInTheDocument();
  await user.click(screen.getAllByRole("button", { name: "Fechar aviso" })[0]!);
  expect(screen.queryByText(/“Backup”/)).toBeNull();
  expect(screen.getByText(/“Viagem” parou de responder/)).toBeInTheDocument();
});

it("says why it did not quit, not that the drive it closed is gone", async () => {
  const { gateway, window: app } = await opened();
  const focus = () => act(async () => void window.dispatchEvent(new Event("focus")));
  gateway.open.clear();
  act(() => app().closeBlocked({ why: "in_use", drive: "d2", name: "Backup", closed: ["d1"] }));
  await focus();
  expect(screen.getByText(/está usando o drive “Backup”.*antes de sair/)).toBeInTheDocument();
  expect(screen.queryByText(/desconectado/)).toBeNull();
});

it("keeps the warning about files when the app does not quit", async () => {
  const { gateway, window: app } = await opened();
  gateway.open.clear();
  act(() => app().closeBlocked({ why: "unsaved", drive: "d1", name: "Viagem", closed: [] }));
  await act(async () => void window.dispatchEvent(new Event("focus")));
  expect(screen.getByText(/“Viagem” parou de responder/)).toBeInTheDocument();
  expect(screen.queryByText(/desconectado/)).toBeNull();
});

it("offers no way around a hibernated Windows", async () => {
  const gateway = new FakeGateway();
  gateway.readOnlyReason = "hibernated";
  await opened(gateway);
  expect(screen.getByText(/desligue o PC segurando Shift/)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Gravar mesmo assim" })).toBeNull();
});

it("keeps huge folders light", async () => {
  const gateway = new FakeGateway();
  for (let i = 0; i < 5000; i++) gateway.add(`/foto ${i}.jpg`);
  await opened(gateway);
  expect(screen.getByText("5.000 itens")).toBeInTheDocument();
  expect(screen.getAllByRole("option").length).toBeLessThan(100);
});
