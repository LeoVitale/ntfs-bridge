import type { Drive, Progress } from "../src/domain/types";
import { FakeGateway, failure } from "../src/services/fake";
import type { OnProgress } from "../src/services/gateway";

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

const SAMPLES: [string, number][] = [
  ["Apresentação final.key", 86e6],
  ["Fotos do evento.zip", 3.1e9],
  ["Vídeo institucional.mov", 12.4e9],
];

/** Sample drives whose copies take a few seconds, like real ones. */
export class DemoGateway extends FakeGateway {
  free = 400e9;
  speed = 2.6e9;
  bitlocker = false;
  private cancelled = false;

  constructor(kind: "none" | "empty" | "full" = "full") {
    super();
    const second: Drive = { id: "d2", name: "Backup 2 TB", total: 2e12, free: 310e9, external: true };
    if (kind === "none") this.drives = [];
    if (kind === "full") {
      this.drives.push(second);
      this.fill();
    }
    if (kind === "empty") this.free = 999e9;
    this.sync();
  }

  private fill() {
    const day = 86_400_000;
    let age = 0;
    const put = (path: string, kind: "dir" | "file", size = 0) => {
      this.add(path, kind, size);
      this.files.get(path)!.modifiedMs = Date.now() - age++ * 0.7 * day - 3_600_000;
    };
    put("/Fotos 2026", "dir");
    put("/Clientes", "dir");
    put("/Edições de vídeo", "dir");
    put("/Contrato assinado.pdf", "file", 2.4e6);
    put("/Orçamento.xlsx", "file", 81e3);
    put("/Entrevista bruta.mov", "file", 48.2e9);
    put("/Trilha sonora.wav", "file", 312e6);
    put("/Fotos 2026/Lisboa", "dir");
    for (let i = 1; i <= 24; i++) put(`/Fotos 2026/Lisboa/DSC_${1040 + i}.jpg`, "file", 7e6 + i * 213e3);
    put("/Fotos 2026/Aniversário.jpg", "file", 5.2e6);
    put("/Clientes/Padaria Aurora", "dir");
    put("/Clientes/Padaria Aurora/Logotipo.svg", "file", 42e3);
    put("/Clientes/Proposta 2027.docx", "file", 118e3);
    put("/Edições de vídeo/Corte 1.mp4", "file", 1.9e9);
    put("/Edições de vídeo/Corte 2.mp4", "file", 2.2e9);
  }

  private sync() {
    this.drives = this.drives.map((d) => (d.id === "d1" ? { ...d, free: this.free } : d));
  }

  override async openDrive(id: string, force: boolean) {
    await wait(900);
    if (this.bitlocker) throw failure("bitlocker");
    await super.openDrive(id, force);
  }

  override async listFolder(drive: string, path: string) {
    const folder = await super.listFolder(drive, path);
    const d = this.drives.find((x) => x.id === drive)!;
    return { ...folder, info: { ...folder.info, label: d.name, total: d.total, free: d.free! } };
  }

  override async pick() {
    return SAMPLES.map(([name]) => `/exemplo/${name}`);
  }

  private pending: [string, number][] = [];

  override async copyToDrive(...args: Parameters<FakeGateway["copyToDrive"]>) {
    const [drive, sources, folder, choice, onProgress] = args;
    this.pending = sources.map((s) => {
      const name = s.split("/").pop()!;
      return [name, SAMPLES.find(([n]) => n === name)?.[1] ?? 640e6];
    });
    const at = (name: string) => `${folder === "/" ? "" : folder}/${name}`;
    if (choice === "keepBoth") {
      this.pending = this.pending.map(([n, size]) => {
        const dot = n.lastIndexOf(".");
        return [this.files.has(at(n)) ? `${n.slice(0, dot)} (2)${n.slice(dot)}` : n, size];
      });
    } else if (choice === "skip") this.pending = this.pending.filter(([n]) => !this.files.has(at(n)));
    await super.copyToDrive(drive, this.pending.map(([n]) => `/exemplo/${n}`), folder, choice === "ask" ? "ask" : "replace", onProgress);
    for (const [name, size] of this.pending) {
      const e = this.files.get(at(name))!;
      Object.assign(e, { size, modifiedMs: Date.now() });
      this.free -= size;
    }
    this.sync();
  }

  override async copyToComputer(...args: Parameters<FakeGateway["copyToComputer"]>) {
    this.pending = args[1].map((p) => [p.split("/").pop()!, this.files.get(p)?.size || 900e6]);
    await super.copyToComputer(...args);
  }

  override async deleteEntries(...args: Parameters<FakeGateway["deleteEntries"]>) {
    this.pending = [];
    for (const p of args[1]) this.free += this.files.get(p)?.size ?? 0;
    await super.deleteEntries(...args);
    this.sync();
  }

  protected override async transfer(onProgress: OnProgress) {
    this.cancelled = false;
    const total = this.pending.reduce((n, [, size]) => n + size, 0);
    // Between two and thirty seconds, whatever the size.
    const speed = Math.max(total / 30, Math.min(total / 2, this.speed));
    let done = 0;
    for (const [i, [current, size]] of this.pending.entries()) {
      const end = done + size;
      while (done < end) {
        if (this.cancelled) throw failure("cancelled");
        const p: Progress = { filesDone: i, filesTotal: this.pending.length, bytesDone: done, bytesTotal: total, current };
        onProgress(p);
        await wait(80);
        done = Math.min(end, done + speed * 0.08);
      }
    }
  }

  override async cancelTransfer() {
    this.cancelled = true;
  }

  override async ejectDrive(id: string) {
    await wait(500);
    return super.ejectDrive(id);
  }
}
