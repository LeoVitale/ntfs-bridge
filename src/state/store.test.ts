import { beforeEach, describe, expect, it } from "vitest";
import { FakeGateway, failure } from "../services/fake";
import { createAppStore, type Store } from "./store";

let gateway: FakeGateway;
let store: Store;
const state = () => store.getState();
const warnings = () => state().warnings.map((w) => w.text);

beforeEach(async () => {
  gateway = new FakeGateway().add("/Docs", "dir").add("/Docs/a.txt").add("/b.txt");
  store = createAppStore(gateway);
  await state().refreshDrives();
  await state().openDrive("d1");
});

describe("drive lifecycle", () => {
  it("explains why a drive did not open and can retry", async () => {
    gateway.failNext = failure("bitlocker");
    await state().openDrive("d1");
    expect(state().info).toBeNull();
    expect(state().openError).toContain("BitLocker");
    await state().openDrive("d1");
    expect(state().openError).toBeNull();
    expect(state().entries).toHaveLength(2);
  });

  it("closes a drive that was pulled out", async () => {
    gateway.drives = [];
    await state().refreshDrives();
    expect(state().driveId).toBeNull();
    expect(state().notice?.text).toContain("desconectado");
    expect(gateway.calls).toContain("forget d1");
  });

  it("says that files may be incomplete when the drive failed under Finder", async () => {
    gateway.open.delete("d1");
    state().driveLost({ drive: "d1", name: "Viagem" });
    expect(state().driveId).toBeNull();
    expect(warnings()).toEqual([expect.stringMatching(/“Viagem”.*incompletos/)]);
    // and it can be opened again
    await state().openDrive("d1");
    expect(state().entries).toHaveLength(2);
  });

  it("says so too when the failed drive is no longer there", async () => {
    gateway.drives = [];
    gateway.failed = ["d1"];
    await state().refreshDrives();
    expect(state().driveId).toBeNull();
    expect(warnings()).toEqual([expect.stringMatching(/“Viagem”.*incompletos/)]);
    expect(state().notice).toBeNull();
  });

  it("does not report a drive as ejected if not everything was saved", async () => {
    gateway.failNext = failure("unsaved");
    await state().eject("d1");
    expect(state().driveId).toBeNull();
    expect(warnings()).toEqual([expect.stringMatching(/“Viagem”.*incompletos/)]);
  });

  it("notices a disconnect in the middle of a copy", async () => {
    gateway.failNext = failure("disconnected");
    await state().copyToDrive(["/pc/x"]);
    expect(state().driveId).toBeNull();
    expect(state().transfer).toBeNull();
  });

  it("does not eject during a copy", async () => {
    gateway.hold = true;
    const copy = state().copyToDrive(["/pc/x"]);
    await state().eject("d1");
    expect(gateway.calls).not.toContain("eject d1");
    gateway.finish();
    await copy;
    await state().eject("d1");
    expect(state().driveId).toBeNull();
    expect(state().notice?.text).toContain("desconectar o cabo");
  });

  it("does not promise a safe unplug while Windows still has to confirm", async () => {
    gateway.ejectDrive = async () => false;
    await state().eject("d1");
    expect(state().notice?.text).toContain("janela do Windows");
  });

  it("ignores the answer of a folder that was already left", async () => {
    let release = () => {};
    const slow = gateway.listFolder.bind(gateway);
    gateway.listFolder = async (d, p) => {
      if (p === "/Docs") await new Promise<void>((r) => (release = r));
      return slow(d, p);
    };
    const late = state().openFolder("/Docs");
    await state().openFolder("/");
    release();
    await late;
    expect(state().path).toBe("/");
  });
});

describe("two drives", () => {
  beforeEach(async () => {
    gateway.drives = [...gateway.drives, { id: "d2", name: "Backup", total: 1, free: 1, external: true }];
    await state().refreshDrives();
    await gateway.openDrive("d2", false);
    gateway.calls = [];
  });

  it.each(["unsaved", "disconnected"])("only closes the one that failed to eject (%s)", async (code) => {
    gateway.failNext = failure(code);
    await state().eject("d2");
    expect(state().driveId).toBe("d1");
    expect(gateway.calls).not.toContain("forget d1");
    expect([...gateway.open]).toEqual(["d1"]);
    expect(state().notice?.text ?? warnings()[0]).toContain("“Backup”");
    await state().openFolder("/Docs");
    expect(state().path).toBe("/Docs");
  });

  it("leaves the one on screen alone when the other fails under Finder", () => {
    state().driveLost({ drive: "d2", name: "Backup" });
    expect(state().driveId).toBe("d1");
    expect(warnings()).toEqual([expect.stringMatching(/“Backup”.*incompletos/)]);
  });

  it("keeps one warning for each that failed, whatever happens next", async () => {
    state().driveLost({ drive: "d2", name: "Backup" });
    await state().copyToDrive(["/pc/x"]);
    expect(state().notice?.tone).toBe("ok");
    await state().eject("d1");
    await state().openDrive("d1");
    state().driveLost({ drive: "d1", name: "Viagem" });
    expect(warnings()).toEqual([expect.stringContaining("“Backup”"), expect.stringContaining("“Viagem”")]);
    state().dismiss(state().warnings[0]!.id);
    expect(warnings()).toEqual([expect.stringContaining("“Viagem”")]);
  });

  it("keeps the one on screen open when another one stops the app from quitting", () => {
    state().closeBlocked({ why: "unsaved", drive: "d2", name: "Backup", closed: [] });
    expect(state().driveId).toBe("d1");
    expect(warnings()).toEqual([expect.stringMatching(/“Backup”.*incompletos/)]);
  });

  it("does not repeat itself while the first warning is still there", async () => {
    state().driveLost({ drive: "d2", name: "Backup" });
    await state().openDrive("d2");
    state().driveLost({ drive: "d2", name: "Backup" });
    expect(warnings()).toHaveLength(1);
  });

  it("still tells of lost files when the answer comes after moving on", async () => {
    gateway.failNext = failure("unsaved");
    const late = state().reload();
    await state().openDrive("d2");
    await late;
    expect(state().driveId).toBe("d2");
    expect(state().entries).toHaveLength(2);
    expect(warnings()).toEqual([expect.stringContaining("“Viagem”")]);
  });
});

describe("a failure heard of twice", () => {
  const event = () => state().driveLost({ drive: "d1", name: "Viagem" });
  const copy = async () => {
    gateway.failNext = failure("unsaved");
    await state().copyToDrive(["/pc/x"]);
  };

  const read = () => {
    expect(warnings()).toHaveLength(1);
    state().dismiss(state().warnings[0]!.id);
  };

  it("is told once when the copy says it first", async () => {
    await copy();
    read();
    event();
    expect(warnings()).toEqual([]);
  });

  it("is told once when the event comes during the copy", async () => {
    gateway.copyToDrive = async () => {
      event();
      read();
      throw failure("unsaved");
    };
    await state().copyToDrive(["/pc/x"]);
    expect(state().driveId).toBeNull();
    expect(warnings()).toEqual([]);
    expect(state().notice).toBeNull();
  });

  it("is not taken for a mere disconnect while the event is on its way", async () => {
    // The app has let go of the drive already.
    gateway.open.delete("d1");
    const forget = gateway.forgetDrive.bind(gateway);
    gateway.forgetDrive = async (id) => (event(), forget(id));
    await state().reload();
    expect(state().driveId).toBeNull();
    expect(warnings()).toHaveLength(1);
    expect(state().notice).toBeNull();
  });

  it("is told again if it happens again", async () => {
    await copy();
    read();
    await state().openDrive("d1");
    await copy();
    read();
  });
});

describe("copying", () => {
  it("reports progress and refreshes the list", async () => {
    gateway.hold = true;
    const copy = state().copyToDrive(["/pc/novo.txt"]);
    expect(state().transfer?.progress?.bytesDone).toBe(50);
    gateway.finish();
    await copy;
    expect(state().transfer).toBeNull();
    expect(state().entries.map((e) => e.name)).toContain("novo.txt");
  });

  it("asks on conflict and continues with the answer", async () => {
    await state().copyToDrive(["/pc/b.txt", "/pc/c.txt"]);
    expect(state().conflict?.names).toEqual(["b.txt"]);
    await state().answerConflict("keepBoth");
    expect(gateway.calls).toContain("copyToDrive / keepBoth");
    expect(state().conflict).toBeNull();
  });

  it("does nothing if the conflict is dismissed", async () => {
    await state().copyToDrive(["/pc/b.txt"]);
    const before = gateway.calls.length;
    await state().answerConflict(null);
    expect(gateway.calls).toHaveLength(before);
  });

  it("can be cancelled", async () => {
    gateway.hold = true;
    const copy = state().copyToDrive(["/pc/novo.txt"]);
    await state().cancelTransfer();
    await copy;
    expect(state().notice).toMatchObject({ tone: "ok", text: "Cópia cancelada" });
    expect(state().entries).toHaveLength(2);
  });

  it("refuses to write on a read-only drive until forced", async () => {
    gateway.readOnlyReason = "unclean";
    await state().openDrive("d1");
    await state().copyToDrive(["/pc/x"]);
    expect(gateway.calls.some((c) => c.startsWith("copyToDrive"))).toBe(false);
    await state().openDrive("d1", true);
    await state().copyToDrive(["/pc/x"]);
    expect(gateway.calls).toContain("copyToDrive / ask");
  });

  it("copies the selection to the chosen folder", async () => {
    gateway.picks = ["/pc/saida"];
    state().select(["b.txt"]);
    await state().copySelectionToComputer();
    expect(gateway.calls).toContain("copyToComputer /b.txt /pc/saida ask");
  });
});

describe("changing items", () => {
  it("creates, renames and selects the result", async () => {
    expect(await state().createFolder("Nova")).toBeNull();
    expect([...state().selected]).toEqual(["Nova"]);
    expect(await state().rename("Nova", "Velha")).toBeNull();
    expect([...state().selected]).toEqual(["Velha"]);
  });

  it("closes the drive if that is where it fails", async () => {
    gateway.failNext = failure("unsaved");
    expect(await state().createFolder("Nova")).toBeNull();
    expect(state().driveId).toBeNull();
    expect(warnings()).toHaveLength(1);
  });

  it("returns the reason when the drive refuses", async () => {
    gateway.failNext = failure("no_space");
    expect(await state().createFolder("Nova")).toContain("espaço");
  });

  it("deletes only the selection, inside the current folder", async () => {
    await state().openFolder("/Docs");
    state().select(["a.txt"]);
    await state().deleteSelection();
    expect(gateway.calls).toContain("delete /Docs/a.txt");
    expect(state().entries).toHaveLength(0);
    await state().goUp();
    expect([...state().selected]).toEqual(["Docs"]);
  });
});
