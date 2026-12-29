import { describe, expect, it } from "vitest";
import { driveBlocks } from "./blocks";
import { clickSelection, crumbs, filterEntries, joinPath, nameProblem, parentPath, sortEntries } from "./entries";
import { explain, toAppError } from "./errors";
import { formatBytes, formatDate, formatRemaining, plural } from "./format";
import type { Entry } from "./types";

const entry = (name: string, over: Partial<Entry> = {}): Entry => ({
  name, kind: "file", size: 0, modifiedMs: 0, hidden: false, ...over,
});
const names = (list: Entry[]) => list.map((e) => e.name);

describe("sorting and filtering", () => {
  const list = [
    entry("foto 10.jpg", { size: 1 }),
    entry("Foto 2.jpg", { size: 3 }),
    entry("água.txt", { size: 2 }),
    entry("zebra", { kind: "dir" }),
  ];
  it("puts folders first and orders names naturally", () => {
    expect(names(sortEntries(list, { key: "name", descending: false }))).toEqual(["zebra", "água.txt", "Foto 2.jpg", "foto 10.jpg"]);
    expect(names(sortEntries(list, { key: "size", descending: true }))).toEqual(["zebra", "Foto 2.jpg", "água.txt", "foto 10.jpg"]);
  });
  it("ignores accents and hides system items", () => {
    const all = [entry("Relatório.pdf"), entry("$RECYCLE.BIN", { hidden: true })];
    expect(names(filterEntries(all, "relatorio", false))).toEqual(["Relatório.pdf"]);
    expect(filterEntries(all, "", false)).toHaveLength(1);
    expect(filterEntries(all, "", true)).toHaveLength(2);
  });
});

describe("paths", () => {
  it("joins, climbs and splits", () => {
    expect(joinPath("/", "a")).toBe("/a");
    expect(joinPath("/a", "b")).toBe("/a/b");
    expect(parentPath("/a/b")).toBe("/a");
    expect(parentPath("/a")).toBe("/");
    expect(crumbs("/a/b")).toEqual([{ name: "a", path: "/a" }, { name: "b", path: "/a/b" }]);
  });
});

describe("names", () => {
  it.each(["a:b", "a?", "fim.", "fim ", "CON", "nul.txt", "com1", " ", "x".repeat(256)])("refuses %j", (n) => {
    expect(nameProblem(n)).not.toBeNull();
  });
  it.each([".gitignore", "console.log", "Relatório 2026.pdf", "com10"])("accepts %j", (n) => {
    expect(nameProblem(n)).toBeNull();
  });
});

describe("selection", () => {
  const all = ["a", "b", "c", "d"];
  const click = (selected: string[], anchor: string | null, name: string, mods = {}) =>
    [...clickSelection(all, new Set(selected), anchor, name, { toggle: false, range: false, ...mods }).selected].sort();
  it("replaces, toggles and extends", () => {
    expect(click(["a"], "a", "b")).toEqual(["b"]);
    expect(click(["a"], "a", "b", { toggle: true })).toEqual(["a", "b"]);
    expect(click(["a", "b"], "a", "b", { toggle: true })).toEqual(["a"]);
    expect(click(["c"], "c", "a", { range: true })).toEqual(["a", "b", "c"]);
    expect(click(["a"], "gone", "c", { range: true })).toEqual(["c"]);
  });
});

describe("capacity blocks", () => {
  const count = (blocks: string[], kind: string) => blocks.filter((b) => b === kind).length;
  it("is proportional, but never lies at the ends", () => {
    expect(count(driveBlocks(100, 1000, 500), "used")).toBe(50);
    expect(count(driveBlocks(100, 1e12, 1), "used")).toBe(1);
    expect(count(driveBlocks(100, 1e12, 1e12 - 1), "free")).toBe(1);
    expect(count(driveBlocks(100, 0, 0), "free")).toBe(100);
  });
  it("always shows data arriving", () => {
    expect(count(driveBlocks(100, 1e12, 5e11, 1), "incoming")).toBe(1);
    expect(count(driveBlocks(100, 1000, 500, 200), "incoming")).toBe(20);
  });
});

describe("wording", () => {
  it("formats sizes, dates and time left", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(1500)).toBe("2 KB");
    expect(formatBytes(1.55e9)).toBe("1,6 GB");
    expect(formatBytes(999_999)).toBe("1 MB");
    const now = new Date(2026, 11, 23, 15, 0);
    expect(formatDate(new Date(2026, 11, 23, 9, 5).getTime(), now)).toBe("Hoje, 09:05");
    expect(formatDate(new Date(2026, 11, 22, 9, 5).getTime(), now)).toBe("Ontem, 09:05");
    expect(formatRemaining(130)).toBe("faltam 3 min");
    expect(plural(1, "item", "itens")).toBe("1 item");
  });
  it("explains every engine error in plain words", () => {
    const codes = ["denied", "busy", "bitlocker", "not_ntfs", "disconnected", "no_space", "read_only", "not_found", "exists", "bad_name", "special_file", "wrong_kind", "into_itself", "transfer_running", "unsaved", "open_elsewhere"];
    for (const code of codes) expect(explain({ code, detail: "x" })).not.toContain("Detalhe");
    // Losing the last files is not the same as pulling out an idle drive.
    expect(explain({ code: "unsaved", detail: "" })).toContain("incompletos");
    expect(explain({ code: "disconnected", detail: "" })).not.toContain("incompletos");
    expect(explain(toAppError(new Error("boom")))).toContain("boom");
    // With two connected, pulling out the wrong one would do more harm.
    const about = (name?: string) => explain({ code: "unsaved", detail: "" }, name);
    expect(about("Viagem")).toMatch(/^O drive “Viagem” parou/);
    expect(about("")).toMatch(/^O drive sem nome parou/);
    expect(about()).toMatch(/^O drive parou/);
  });
});
