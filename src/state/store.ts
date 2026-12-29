import { createStore, type StoreApi } from "zustand/vanilla";
import { joinPath, parentPath, type Sort, type SortKey } from "../domain/entries";
import { explain, toAppError } from "../domain/errors";
import { plural } from "../domain/format";
import type { AppError, Drive, Entry, OnConflict, Progress, VolumeInfo } from "../domain/types";
import type { Gateway, OnProgress } from "../services/gateway";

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
  notice: Notice | null;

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
  notify(tone: Notice["tone"], text: string): void;
  dismissNotice(): void;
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

export function createAppStore(gateway: Gateway, now: () => number = Date.now): Store {
  let noticeId = 0;
  // Answers that arrive after the person moved on are dropped.
  let visit = 0;

  return createStore<State>()((set, get) => {
    const fail = (e: unknown) => {
      const error = toAppError(e);
      if (error.code === "cancelled") return;
      if (["disconnected", "not_open", "unsaved"].includes(error.code)) void lose();
      get().notify("error", explain(error));
    };

    /** Returns why files may be incomplete, if they may. */
    const lose = async (): Promise<AppError | null> => {
      const id = get().driveId;
      if (!id) return null;
      visit++;
      set(closed);
      return gateway.forgetDrive(id).then(() => null, toAppError);
    };

    const run = async (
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
          fail(e);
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

      async refreshDrives() {
        try {
          const drives = await gateway.listDrives();
          set({ drives });
          const { driveId, transfer, opening } = get();
          if (driveId && !transfer && !opening && !drives.some((d) => d.id === driveId)) {
            const problem = await lose();
            get().notify("error", explain(problem ?? { code: "disconnected", detail: "" }));
          }
          // Finder may have run into it without anybody noticing here.
          const failed = await gateway.failedDrives();
          if (failed.includes(get().driveId ?? "")) void lose();
          if (failed.length) get().notify("error", explain({ code: "unsaved", detail: "" }));
        } catch (e) {
          if (get().drives === null) {
            set({ drives: [] });
            fail(e);
          }
        }
      },

      async openDrive(id, forceWrite = false) {
        if (get().transfer) return;
        const mine = ++visit;
        set({ ...closed, driveId: id, opening: true });
        try {
          await gateway.openDrive(id, forceWrite);
          const { info, entries } = await gateway.listFolder(id, "/");
          if (mine === visit) set({ info, entries, opening: false });
        } catch (e) {
          if (mine === visit) set({ opening: false, openError: explain(toAppError(e)) });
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
          if (mine === visit) fail(e);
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
          if (mine !== visit) return;
          // The folder itself may be gone.
          if (toAppError(e).code === "not_found" && path !== "/") await get().openFolder("/");
          else fail(e);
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
          return explain(toAppError(e));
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
          return explain(toAppError(e));
        }
      },

      async addFrom(what) {
        try {
          const sources = await gateway.pick(what);
          if (sources.length) await get().copyToDrive(sources);
        } catch (e) {
          fail(e);
        }
      },

      async copyToDrive(sources, onConflict = "ask") {
        const { driveId, path, info } = get();
        if (!driveId || !info) return;
        if (info.readOnly) return fail({ code: "read_only", detail: "" });
        const ok = await run(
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
          fail(e);
        }
        if (!folder) return;
        const target = folder;
        const sources = [...selected].map((n) => joinPath(path, n));
        const copy = async (choice: OnConflict): Promise<void> => {
          const ok = await run("toComputer", (p) => gateway.copyToComputer(driveId, sources, target, choice, p), copy);
          if (ok)
            get().notify("ok", `${plural(sources.length, "item copiado", "itens copiados")} para o computador`);
        };
        await copy("ask");
      },

      async deleteSelection() {
        const { driveId, path, selected } = get();
        if (!driveId || !selected.size) return;
        const paths = [...selected].map((n) => joinPath(path, n));
        const ok = await run("delete", (p) => gateway.deleteEntries(driveId, paths, p));
        if (get().driveId !== driveId) return;
        await get().reload();
        if (ok) get().notify("ok", plural(paths.length, "item excluído", "itens excluídos"));
      },

      async cancelTransfer() {
        set((s) => (s.transfer ? { transfer: { ...s.transfer, cancelling: true } } : s));
        await gateway.cancelTransfer().catch(fail);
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
          if (get().driveId === id) {
            visit++;
            set(closed);
          }
          get().notify(
            "ok",
            done
              ? "Drive ejetado. Já pode desconectar o cabo."
              : "Escolha o drive na janela do Windows para terminar de ejetar.",
          );
        } catch (e) {
          // Still in use: nothing happened, so the drive stays open.
          if (get().driveId === id && toAppError(e).code !== "busy") {
            visit++;
            set(closed);
          }
          fail(e);
        }
        await get().refreshDrives();
      },

      async reveal() {
        const { driveId } = get();
        if (driveId) await gateway.revealDrive(driveId).catch(fail);
      },

      notify: (tone, text) => set({ notice: { id: ++noticeId, tone, text } }),
      dismissNotice: () => set({ notice: null }),
    };
  });
}
