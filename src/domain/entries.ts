import type { Entry } from "./types";

export type SortKey = "name" | "size" | "modified";
export interface Sort {
  key: SortKey;
  descending: boolean;
}

const collator = new Intl.Collator("pt-BR", { numeric: true, sensitivity: "base" });

/** Folders first, then by the chosen column; ties fall back to the name. */
export function sortEntries(entries: Entry[], { key, descending }: Sort): Entry[] {
  const sign = descending ? -1 : 1;
  return [...entries].sort((a, b) => {
    if ((a.kind === "dir") !== (b.kind === "dir")) return a.kind === "dir" ? -1 : 1;
    const byName = collator.compare(a.name, b.name);
    if (key === "name") return sign * byName;
    const diff = key === "size" ? a.size - b.size : a.modifiedMs - b.modifiedMs;
    return diff ? sign * diff : byName;
  });
}

const plain = (s: string) =>
  s.normalize("NFD").replace(/\p{Diacritic}/gu, "").toLocaleLowerCase("pt-BR");

/** "relatorio" finds "Relatório". */
export function filterEntries(entries: Entry[], query: string, showHidden: boolean): Entry[] {
  const q = plain(query.trim());
  return entries.filter((e) => (showHidden || !e.hidden) && (!q || plain(e.name).includes(q)));
}

export function joinPath(folder: string, name: string): string {
  return `${folder.replace(/\/+$/, "")}/${name}`;
}

export function parentPath(path: string): string {
  return path.slice(0, path.lastIndexOf("/")) || "/";
}

export function crumbs(path: string): { name: string; path: string }[] {
  const parts = path.split("/").filter(Boolean);
  return parts.map((name, i) => ({ name, path: `/${parts.slice(0, i + 1).join("/")}` }));
}

/** Why Windows would refuse this name, or null if it is fine. */
export function nameProblem(name: string): string | null {
  if (!name.trim()) return "Digite um nome.";
  if (/[<>:"/\\|?*\u0000-\u001f]/.test(name)) return 'O Windows não aceita < > : " / \\ | ? * no nome.';
  if (/[. ]$/.test(name)) return "O nome não pode terminar com ponto ou espaço.";
  if (/^(con|prn|aux|nul|com[1-9]|lpt[1-9])\s*(\.|$)/i.test(name))
    return "O Windows reserva esse nome. Escolha outro.";
  if (name.length > 255) return "O nome é longo demais (máximo de 255 caracteres).";
  return null;
}

/** What a click selects, following the desktop conventions. */
export function clickSelection(
  names: string[],
  selected: ReadonlySet<string>,
  anchor: string | null,
  name: string,
  mods: { toggle: boolean; range: boolean },
): { selected: Set<string>; anchor: string } {
  if (mods.range && anchor && names.includes(anchor)) {
    const [a, b] = [names.indexOf(anchor), names.indexOf(name)].sort((x, y) => x - y);
    const range = names.slice(a, b! + 1);
    return { selected: new Set(mods.toggle ? [...selected, ...range] : range), anchor };
  }
  if (mods.toggle) {
    const next = new Set(selected);
    if (!next.delete(name)) next.add(name);
    return { selected: next, anchor: name };
  }
  return { selected: new Set([name]), anchor: name };
}
