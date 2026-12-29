import type { AppError, Drive, Entry, OnConflict } from "../domain/types";
import type { Gateway, OnProgress } from "./gateway";

export const failure = (code: string, detail = ""): AppError => ({ code, detail });

/** An in-memory drive with the behaviour of the real engine, for tests. */
export class FakeGateway implements Gateway {
  drives: Drive[] = [{ id: "d1", name: "Viagem", total: 1000e9, free: 400e9, external: true }];
  files = new Map<string, Entry>();
  picks: string[] = [];
  readOnlyReason: string | null = null;
  location: string | null = "/Users/ana/NTFS Bridge/Viagem";
  failNext: AppError | null = null;
  /** Closed drives answer nothing. */
  open = new Set<string>();
  /** Refused to save what they had accepted. */
  failed: string[] = [];
  calls: string[] = [];
  /** When set, a copy waits for finish() or cancelTransfer(). */
  hold = false;
  finish: () => void = () => {};
  private abort: () => void = () => {};

  add(path: string, kind: Entry["kind"] = "file", size = 10) {
    const name = path.slice(path.lastIndexOf("/") + 1);
    this.files.set(path, { name, kind, size, modifiedMs: 0, hidden: name.startsWith("$") });
    return this;
  }

  private step(call: string) {
    this.calls.push(call);
    const e = this.failNext;
    this.failNext = null;
    if (e) throw e;
  }

  async listDrives() {
    return this.drives;
  }
  async openDrive(id: string, forceWrite: boolean) {
    this.step(`open ${id}${forceWrite ? " force" : ""}`);
    if (forceWrite) this.readOnlyReason = null;
    this.open.add(id);
  }
  async listFolder(id: string, path: string) {
    this.step(`list ${path}`);
    if (!this.open.has(id)) throw failure("not_open", id);
    const prefix = path === "/" ? "/" : `${path}/`;
    const entries = [...this.files]
      .filter(([p]) => p.startsWith(prefix) && !p.slice(prefix.length).includes("/"))
      .map(([, e]) => e);
    const readOnly = this.readOnlyReason !== null;
    return {
      entries,
      info: { label: "Viagem", total: 1000e9, free: 400e9, readOnly, readOnlyReason: this.readOnlyReason, location: this.location },
    };
  }
  async createFolder(_: string, path: string) {
    this.step(`mkdir ${path}`);
    this.add(path, "dir");
  }
  async moveEntry(_: string, from: string, to: string) {
    this.step(`move ${from} ${to}`);
    const e = this.files.get(from)!;
    this.files.delete(from);
    this.add(to, e.kind, e.size);
  }
  protected async transfer(onProgress: OnProgress) {
    onProgress({ filesDone: 0, filesTotal: 2, bytesDone: 50, bytesTotal: 100, current: "a/b.txt" });
    if (this.hold)
      await new Promise<void>((resolve, reject) => {
        this.finish = resolve;
        this.abort = () => reject(failure("cancelled"));
      });
  }
  async copyToDrive(_: string, sources: string[], folder: string, onConflict: OnConflict, onProgress: OnProgress) {
    this.step(`copyToDrive ${folder} ${onConflict}`);
    const target = (s: string) => `${folder === "/" ? "" : folder}/${s.split("/").pop()}`;
    const clash = sources.filter((s) => this.files.has(target(s)));
    if (clash.length && onConflict === "ask")
      throw failure("exists", clash.map((s) => s.split("/").pop()).join("\n"));
    await this.transfer(onProgress);
    sources.forEach((s) => this.add(target(s)));
  }
  async copyToComputer(_: string, sources: string[], folder: string, onConflict: OnConflict, onProgress: OnProgress) {
    this.step(`copyToComputer ${sources.join(",")} ${folder} ${onConflict}`);
    await this.transfer(onProgress);
  }
  async deleteEntries(_: string, paths: string[], onProgress: OnProgress) {
    this.step(`delete ${paths.join(",")}`);
    await this.transfer(onProgress);
    paths.forEach((p) => this.files.delete(p));
  }
  async cancelTransfer() {
    this.calls.push("cancel");
    this.abort();
  }
  async ejectDrive(id: string) {
    // After any other failure it is closed all the same.
    if (this.failNext?.code !== "busy") this.open.delete(id);
    this.step(`eject ${id}`);
    this.drives = this.drives.filter((d) => d.id !== id);
    return true;
  }
  async revealDrive(id: string) {
    this.step(`reveal ${id}`);
  }
  async forgetDrive(id: string) {
    this.calls.push(`forget ${id}`);
    if (this.open.delete(id) && this.failed.includes(id)) throw failure("unsaved");
  }
  async pick() {
    return this.picks;
  }
}
