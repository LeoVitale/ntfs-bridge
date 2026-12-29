import { createStore, type StoreApi } from "zustand/vanilla";
import { joinPath, parentPath, type Sort, type SortKey } from "../domain/entries";
import { explain, toAppError } from "../domain/errors";
import { plural } from "../domain/format";
import type { Drive, Entry, OnConflict, Progress, VolumeInfo } from "../domain/types";
import type { CloseBlocked, Gateway, LostDrive, OnProgress } from "../services/gateway";

export type TransferKind = "toDrive" | "toComputer" | "delete";

export interface Transfer {
  kind: TransferKind;
  progress: Progress | null;
  startedAt: number;
  cancelling: boolean;
}

export interface Conflict {
  names: string[];
  retry: (choice: OnConflict) => Promise<void>;
}

export interface Notice {
  id: number;
  tone: "ok" | "error";
  text: string;
}

/** Files on this drive may be incomplete. */
export interface Warning extends Notice {
  drive: string;
}

export interface State {
  drives: Drive[] | null;
  driveId: string | null;
  opening: boolean;
  openError: string | null;
  info: VolumeInfo | null;
  path: string;
  entries: Entry[];
  selected: ReadonlySet<string>;
  sort: Sort;
  query: string;
  showHidden: boolean;
  transfer: Transfer | null;
  conflict: Conflict | null;
  /** The latest one takes the place of the one before. */
  notice: Notice | null;
  /** Each stays until the person closes it. */
  warnings: Warning[];

  refreshDrives(): Promise<void>;
  openDrive(id: string, forceWrite?: boolean): Promise<void>;
  openFolder(path: string): Promise<void>;
  goUp(): Promise<void>;
  reload(select?: string[]): Promise<void>;
  select(names: Iterable<string>): void;
  sortBy(key: SortKey): void;
  setQuery(q: string): void;
  toggleHidden(): void;
  /** Both return a message for the person, or null when it worked. */
  createFolder(name: string): Promise<string | null>;
  rename(from: string, to: string): Promise<string | null>;
  addFrom(what: "files" | "folders"): Promise<void>;
  copyToDrive(sources: string[], onConflict?: OnConflict): Promise<void>;
  copySelectionToComputer(): Promise<void>;
  deleteSelection(): Promise<void>;
  cancelTransfer(): Promise<void>;
  answerConflict(choice: OnConflict | null): Promise<void>;
  eject(id: string): Promise<void>;
  reveal(): Promise<void>;
  driveLost(lost: LostDrive): void;
  closeBlocked(blocked: CloseBlocked): void;
  notify(tone: Notice["tone"], text: string): void;
  /** Closes a notice or a warning. */
  dismiss(id: number): void;
}

export type Store = StoreApi<State>;

const closed = {
  driveId: null,
  info: null,
  path: "/",
  entries: [],
  selected: new Set<string>(),
  query: "",
  opening: false,
  openError: null,
};

const LOST = ["disconnected", "not_open", "unsaved"];

export function createAppStore(gateway: Gateway, now: () => number = Date.now): Store {
  let noticeId = 0;
  // Answers that arrive after the person moved on are dropped.
  let visit = 0;
  // A failed save may reach us through a command, the event, or both. These
  // drives were already reported since they were last opened.
  const told = new Set<string>();
  // As last listed: one that was pulled out is not in the list any more.
  const names = new Map<string, string>();

  return createStore<State>()((set, get) => {
    /** Closes the view, if it shows this drive. */
    const leave = (id: string) => {
      if (get().driveId !== id) return;
      visit++;
      set(closed);
    };

    const warn = (drive: string) => {
      leave(drive);
      if (told.has(drive)) return;
      told.add(drive);
      const text = explain({ code: "unsaved", detail: "" }, names.get(drive));
      const warning: Warning = { id: ++noticeId, tone: "error", text, drive };
      const others = get().warnings.filter((w) => w.drive !== drive || w.text !== text);
      set({ warnings: [...others, warning] });
    };

    /** `id` is the drive it happened on, which may not be the one on screen. */
    const fail = async (e: unknown, id?: string) => {
      const error = toAppError(e);
      if (error.code === "cancelled") return;
      if (id && LOST.includes(error.code)) {
        if (error.code === "unsaved") warn(id);
        else leave(id);
        // Letting go of it may be what shows that files are incomplete.
        await gateway.forgetDrive(id).catch((e) => toAppError(e).code === "unsaved" && warn(id));
        if (told.has(id)) return;
      }
      get().notify("error", explain(error, id && names.get(id)));
    };

    /** The person moved on, and nothing is missing on the drive they left. */
    const stale = (mine: number, e: unknown) => mine !== visit && toAppError(e).code !== "unsaved";

    /** What a dialog shows, unless it goes away together with the drive. */
    const refused = async (e: unknown, id: string): Promise<string | null> => {
      const error = toAppError(e);
      if (!LOST.includes(error.code)) return explain(error);
      await fail(e, id);
      return null;
    };

    const run = async (
      id: string,
      kind: TransferKind,
      work: (onProgress: OnProgress) => Promise<void>,
      retry?: (choice: OnConflict) => Promise<void>,
    ): Promise<boolean> => {
      if (get().transfer) {
        get().notify("error", explain({ code: "transfer_running", detail: "" }));
        return false;
      }
      set({ transfer: { kind, progress: null, startedAt: now(), cancelling: false } });
      let ok = false;
      try {
        await work((progress) =>
          set((s) => (s.transfer ? { transfer: { ...s.transfer, progress } } : s)),
        );
        ok = true;
      } catch (e) {
        const error = toAppError(e);
        if (error.code === "exists" && retry) {
          set({ conflict: { names: error.detail.split("\n"), retry } });
        } else if (error.code === "cancelled") {
          get().notify("ok", kind === "delete" ? "Exclusão interrompida" : "Cópia cancelada");
        } else {
          await fail(e, id);
        }
      } finally {
        set({ transfer: null });
      }
      return ok;
    };

    return {
      ...closed,
      drives: null,
      sort: { key: "name", descending: false },
      showHidden: false,
      transfer: null,
      conflict: null,
      notice: null,
      warnings: [],

      async refreshDrives() {
        try {
          const drives = await gateway.listDrives();
          drives.forEach((d) => names.set(d.id, d.name));
          set({ drives });
          const { driveId, transfer, opening } = get();
          if (driveId && !transfer && !opening && !drives.some((d) => d.id === driveId)) {
            await fail({ code: "disconnected", detail: "" }, driveId);
          }
        } catch (e) {
          if (get().drives === null) {
            set({ drives: [] });
            await fail(e);
          }
        }
      },

      async openDrive(id, forceWrite = false) {
        if (get().transfer) return;
        const mine = ++visit;
        told.delete(id);
        set({ ...closed, driveId: id, opening: true });
        try {
          await gateway.openDrive(id, forceWrite);
          const { info, entries } = await gateway.listFolder(id, "/");
          if (mine === visit) set({ info, entries, opening: false });
        } catch (e) {
          if (toAppError(e).code === "unsaved") await fail(e, id);
          else if (mine === visit) set({ opening: false, openError: explain(toAppError(e)) });
        }
      },

      async openFolder(path) {
        const { driveId, transfer } = get();
        if (!driveId || transfer) return;
        const mine = ++visit;
        try {
          const { info, entries } = await gateway.listFolder(driveId, path);
          if (mine === visit) set({ info, entries, path, selected: new Set(), query: "" });
        } catch (e) {
          if (!stale(mine, e)) await fail(e, driveId);
        }
      },

      async goUp() {
        const { path, openFolder, select } = get();
        if (path === "/") return;
        const from = path.slice(path.lastIndexOf("/") + 1);
        await openFolder(parentPath(path));
        select([from]);
      },

      async reload(select) {
        const { driveId, path } = get();
        if (!driveId) return;
        const mine = ++visit;
        try {
          const { info, entries } = await gateway.listFolder(driveId, path);
          if (mine !== visit) return;
          const names = new Set(entries.map((e) => e.name));
          const keep = select ?? [...get().selected];
          set({ info, entries, selected: new Set(keep.filter((n) => names.has(n))) });
        } catch (e) {
          if (stale(mine, e)) return;
          // The folder itself may be gone.
          if (toAppError(e).code === "not_found" && path !== "/") await get().openFolder("/");
          else await fail(e, driveId);
        }
      },

      select: (names) => set({ selected: new Set(names) }),
      sortBy: (key) =>
        set(({ sort }) => ({ sort: { key, descending: sort.key === key ? !sort.descending : key !== "name" } })),
      setQuery: (query) => set({ query, selected: new Set() }),
      toggleHidden: () => set((s) => ({ showHidden: !s.showHidden, selected: new Set() })),

      async createFolder(name) {
        const { driveId, path, reload } = get();
        if (!driveId) return null;
        try {
          await gateway.createFolder(driveId, joinPath(path, name));
          await reload([name]);
          return null;
        } catch (e) {
          return refused(e, driveId);
        }
      },

      async rename(from, to) {
        const { driveId, path, reload } = get();
        if (!driveId || from === to) return null;
        try {
          await gateway.moveEntry(driveId, joinPath(path, from), joinPath(path, to));
          await reload([to]);
          return null;
        } catch (e) {
          return refused(e, driveId);
        }
      },

      async addFrom(what) {
        try {
          const sources = await gateway.pick(what);
          if (sources.length) await get().copyToDrive(sources);
        } catch (e) {
          await fail(e);
        }
      },

      async copyToDrive(sources, onConflict = "ask") {
        const { driveId, path, info } = get();
        if (!driveId || !info) return;
        if (info.readOnly) return fail({ code: "read_only", detail: "" });
        const ok = await run(
          driveId,
          "toDrive",
          (p) => gateway.copyToDrive(driveId, sources, path, onConflict, p),
          (choice) => get().copyToDrive(sources, choice),
        );
        if (get().conflict || get().driveId !== driveId) return;
        await get().reload();
        if (ok) get().notify("ok", `${plural(sources.length, "item copiado", "itens copiados")} para o drive`);
      },

      async copySelectionToComputer() {
        const { driveId, path, selected } = get();
        if (!driveId || !selected.size) return;
        let folder: string | undefined;
        try {
          [folder] = await gateway.pick("destination");
        } catch (e) {
          await fail(e);
        }
        if (!folder) return;
        const target = folder;
        const sources = [...selected].map((n) => joinPath(path, n));
        const copy = async (choice: OnConflict): Promise<void> => {
          const ok = await run(driveId, "toComputer", (p) => gateway.copyToComputer(driveId, sources, target, choice, p), copy);
          if (ok)
            get().notify("ok", `${plural(sources.length, "item copiado", "itens copiados")} para o computador`);
        };
        await copy("ask");
      },

      async deleteSelection() {
        const { driveId, path, selected } = get();
        if (!driveId || !selected.size) return;
        const paths = [...selected].map((n) => joinPath(path, n));
        const ok = await run(driveId, "delete", (p) => gateway.deleteEntries(driveId, paths, p));
        if (get().driveId !== driveId) return;
        await get().reload();
        if (ok) get().notify("ok", plural(paths.length, "item excluído", "itens excluídos"));
      },

      async cancelTransfer() {
        set((s) => (s.transfer ? { transfer: { ...s.transfer, cancelling: true } } : s));
        await gateway.cancelTransfer().catch((e) => fail(e));
      },

      async answerConflict(choice) {
        const { conflict } = get();
        set({ conflict: null });
        if (choice) await conflict?.retry(choice);
      },

      async eject(id) {
        if (get().transfer) return get().notify("error", explain({ code: "transfer_running", detail: "" }));
        try {
          const done = await gateway.ejectDrive(id);
          leave(id);
          get().notify(
            "ok",
            done
              ? "Drive ejetado. Já pode desconectar o cabo."
              : "Escolha o drive na janela do Windows para terminar de ejetar.",
          );
        } catch (e) {
          // Still in use: nothing happened, so the drive stays open.
          if (toAppError(e).code !== "busy") leave(id);
          await fail(e, id);
        }
        await get().refreshDrives();
      },

      async reveal() {
        const { driveId } = get();
        if (driveId) await gateway.revealDrive(driveId).catch((e) => fail(e, driveId));
      },

      driveLost({ drive, name }) {
        if (name) names.set(drive, name);
        warn(drive);
      },

      closeBlocked(blocked) {
        if (blocked.why === "copying")
          return get().notify("error", "Há uma cópia em andamento. Espere terminar ou cancele antes de sair.");
        const { why, drive, name, closed } = blocked;
        // Asking for them again would only find them closed, and hide the reason.
        closed.forEach(leave);
        if (why === "unsaved") return get().driveLost({ drive, name });
        get().notify(
          "error",
          `Outro programa está usando o drive${name && ` “${name}”`}. Feche os arquivos abertos nele antes de sair.`,
        );
      },

      notify: (tone, text) => set({ notice: { id: ++noticeId, tone, text } }),
      dismiss: (id) =>
        set(({ notice, warnings }) => ({
          notice: notice?.id === id ? null : notice,
          warnings: warnings.filter((w) => w.id !== id),
        })),
    };
  });
}
