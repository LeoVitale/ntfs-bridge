import { useEffect, useRef, useState } from "react";
import { clickSelection, joinPath, type SortKey } from "../domain/entries";
import { formatBytes, formatDate } from "../domain/format";
import type { Entry } from "../domain/types";
import { useApp } from "./context";
import { Icon } from "./icons";

const ROW = 40;
const OVERSCAN = 12;

const COLUMNS: { key: SortKey; label: string }[] = [
  { key: "name", label: "Nome" },
  { key: "modified", label: "Modificado" },
  { key: "size", label: "Tamanho" },
];

interface Props {
  entries: Entry[];
  disabled: boolean;
  onRename: () => void;
  onDelete: () => void;
}

export function FileTable({ entries, disabled, onRename, onDelete }: Props) {
  const path = useApp((s) => s.path);
  const query = useApp((s) => s.query);
  const readOnly = useApp((s) => s.info?.readOnly);
  const selected = useApp((s) => s.selected);
  const select = useApp((s) => s.select);
  const sort = useApp((s) => s.sort);
  const sortBy = useApp((s) => s.sortBy);
  const openFolder = useApp((s) => s.openFolder);
  const goUp = useApp((s) => s.goUp);
  const notify = useApp((s) => s.notify);

  const scroller = useRef<HTMLDivElement>(null);
  const anchor = useRef<string | null>(null);
  const [cursor, setCursor] = useState(0);
  const [view, setView] = useState({ top: 0, height: 800 });
  const names = entries.map((e) => e.name);

  // Only the rows on screen exist, so folders with thousands of files scroll well.
  const first = Math.max(0, Math.floor(view.top / ROW) - OVERSCAN);
  const last = Math.min(entries.length, Math.ceil((view.top + view.height) / ROW) + OVERSCAN);

  useEffect(() => {
    const el = scroller.current!;
    const measure = () => setView({ top: el.scrollTop, height: el.clientHeight || 800 });
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const reveal = (i: number) => {
    const el = scroller.current!;
    if (i * ROW < el.scrollTop) el.scrollTop = i * ROW;
    else if ((i + 1) * ROW > el.scrollTop + el.clientHeight) el.scrollTop = (i + 1) * ROW - el.clientHeight;
  };

  // A new folder starts at the top, or at the item it was left through.
  useEffect(() => {
    const at = Math.max(0, names.findIndex((n) => selected.has(n)));
    setCursor(at);
    anchor.current = names[at] ?? null;
    scroller.current!.scrollTop = 0;
    if (at) reveal(at);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [path]);

  const pick = (name: string, mods: { toggle: boolean; range: boolean }) => {
    const next = clickSelection(names, selected, anchor.current, name, mods);
    anchor.current = next.anchor;
    setCursor(names.indexOf(name));
    select(next.selected);
  };

  // Fingers cannot double-click: a tap opens a folder or selects a file, and
  // tapping icons builds a larger selection.
  const tap = (e: Entry, ev: React.MouseEvent) => {
    if (disabled) return;
    const native = ev.nativeEvent as PointerEvent;
    const touch = native.pointerType ? native.pointerType === "touch" : !!window.matchMedia?.("(pointer: coarse)").matches;
    if (!touch) return pick(e.name, { toggle: ev.ctrlKey || ev.metaKey, range: ev.shiftKey });
    const onIcon = (ev.target as Element).closest(".icon") !== null;
    if (e.kind === "dir" && !onIcon) open(e);
    else pick(e.name, { toggle: onIcon, range: false });
  };

  const open = (e: Entry) => {
    if (disabled) return;
    if (e.kind === "dir") void openFolder(joinPath(path, e.name));
    else if (e.kind === "file") notify("ok", "Para abrir o arquivo, copie-o antes para o computador.");
    else notify("error", "Este item só pode ser aberto no Windows.");
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (disabled) return;
    const command = e.ctrlKey || e.metaKey;
    const go = (to: number) => {
      const i = Math.max(0, Math.min(entries.length - 1, to));
      if (!names[i]) return;
      pick(names[i], { toggle: false, range: e.shiftKey });
      setCursor(i);
      reveal(i);
    };
    const page = Math.max(1, Math.floor(view.height / ROW) - 1);
    const current = entries[cursor];
    if (e.key === "ArrowUp" && command) void goUp();
    else if (e.key === "ArrowDown" && command && current) open(current);
    else if (e.key === "ArrowDown") go(selected.size ? cursor + 1 : cursor);
    else if (e.key === "ArrowUp") go(cursor - 1);
    else if (e.key === "PageDown") go(cursor + page);
    else if (e.key === "PageUp") go(cursor - page);
    else if (e.key === "Home") go(0);
    else if (e.key === "End") go(entries.length - 1);
    else if (e.key === "Enter" && current && selected.has(current.name)) open(current);
    else if (e.key === " " && current) pick(current.name, { toggle: true, range: false });
    else if (e.key === "a" && command) select(names);
    else if (e.key === "Escape") select([]);
    else if (e.key === "F2") onRename();
    else if (e.key === "Delete" || (e.key === "Backspace" && command)) onDelete();
    else if (e.key === "Backspace") void goUp();
    else return;
    e.preventDefault();
  };

  return (
    <div className="files" aria-busy={disabled}>
      <div className="files-head" role="row">
        {COLUMNS.map((c) => (
          <div key={c.key} role="columnheader" className={`col-${c.key}`} aria-sort={sort.key === c.key ? (sort.descending ? "descending" : "ascending") : "none"}>
            <button onClick={() => sortBy(c.key)}>
              {c.label}
              {sort.key === c.key && <Icon name="chevron" size={12} />}
            </button>
          </div>
        ))}
      </div>
      <div
        ref={scroller}
        className="files-scroll"
        role="listbox"
        aria-label="Arquivos"
        aria-multiselectable="true"
        aria-activedescendant={entries[cursor] && cursor >= first && cursor < last ? `row-${cursor}` : undefined}
        tabIndex={0}
        onKeyDown={onKeyDown}
        onScroll={(e) => setView({ top: e.currentTarget.scrollTop, height: e.currentTarget.clientHeight || 800 })}
        onClick={(e) => e.target === e.currentTarget && select([])}
      >
        {entries.length === 0 ? (
          <Empty query={query} readOnly={!!readOnly} root={path === "/"} />
        ) : (
          <div style={{ height: entries.length * ROW, position: "relative" }}>
            {entries.slice(first, last).map((e, n) => {
              const i = first + n;
              return (
                <div
                  key={e.name}
                  id={`row-${i}`}
                  role="option"
                  aria-selected={selected.has(e.name)}
                  className="row"
                  data-kind={e.kind}
                  data-hidden={e.hidden || undefined}
                  data-cursor={i === cursor || undefined}
                  style={{ transform: `translateY(${i * ROW}px)` }}
                  onClick={(ev) => tap(e, ev)}
                  onDoubleClick={() => open(e)}
                >
                  <span className="col-name" title={e.name}>
                    <Icon name={e.kind === "dir" ? "folder" : e.kind} size={20} />
                    <span>{e.name}</span>
                  </span>
                  <span className="col-modified">{formatDate(e.modifiedMs)}</span>
                  <span className="col-size">{e.kind === "file" ? formatBytes(e.size) : ""}</span>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}

function Empty({ query, readOnly, root }: { query: string; readOnly: boolean; root: boolean }) {
  if (query) return <p className="empty">Nada nesta pasta corresponde a “{query}”.</p>;
  if (readOnly) return <p className="empty">Esta pasta está vazia.</p>;
  return (
    <p className="empty">
      <strong>{root ? "O drive está vazio" : "Pasta vazia"}</strong>
      Arraste arquivos ou pastas para cá.
    </p>
  );
}
