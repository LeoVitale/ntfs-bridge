import { useMemo, useState } from "react";
import { crumbs, filterEntries, nameProblem, sortEntries } from "../domain/entries";
import { explainReadOnly } from "../domain/errors";
import { fileManager, plural } from "../domain/format";
import { Capacity } from "./Capacity";
import { Confirm, NameDialog } from "./Dialog";
import { useApp } from "./context";
import { FileTable } from "./FileTable";
import { Icon } from "./icons";

type Open = "newFolder" | "rename" | "delete" | "force" | null;

export function DriveView({ dragging }: { dragging: boolean }) {
  const s = useApp((x) => x);
  const info = s.info!;
  const [open, setOpen] = useState<Open>(null);
  const [addMenu, setAddMenu] = useState(false);
  const visible = useMemo(
    () => sortEntries(filterEntries(s.entries, s.query, s.showHidden), s.sort),
    [s.entries, s.query, s.showHidden, s.sort],
  );
  const selected = [...s.selected];
  const busy = s.transfer !== null;
  const canWrite = !info.readOnly && !busy;
  const taken = (name: string, except?: string) =>
    s.entries.some((e) => e.name !== except && e.name.toLowerCase() === name.toLowerCase());
  const problem = (name: string, except?: string) =>
    nameProblem(name) ?? (taken(name, except) ? "Já existe um item com esse nome aqui." : null);

  return (
    <div className="drive-view">
      <Capacity />
      {info.readOnly && <ReadOnlyBanner reason={info.readOnlyReason} onForce={() => setOpen("force")} />}

      {info.location && (
        <div className="shown-in">
          <p>
            Este drive está no {fileManager(info.location)}. Arraste, solte e edite por lá como em qualquer disco
            {fileManager(info.location) === "Finder" && ", com este app aberto"}.
          </p>
          <button className="button" onClick={() => void s.reveal()}>
            <Icon name="folder" /> Abrir no {fileManager(info.location)}
          </button>
        </div>
      )}

      <div className="bar">
        <button className="icon-button" aria-label="Pasta acima" title="Pasta acima" disabled={s.path === "/" || busy} onClick={() => void s.goUp()}>
          <Icon name="up" />
        </button>
        <nav className="crumbs" aria-label="Caminho">
          <button disabled={busy} aria-current={s.path === "/" || undefined} onClick={() => void s.openFolder("/")}>
            {info.label || "Drive"}
          </button>
          {crumbs(s.path).map((c) => (
            <span key={c.path}>
              <Icon name="chevron" size={14} />
              <button disabled={busy} aria-current={c.path === s.path || undefined} onClick={() => void s.openFolder(c.path)}>
                {c.name}
              </button>
            </span>
          ))}
        </nav>
        <label className="search">
          <Icon name="search" size={16} />
          <input
            type="search"
            placeholder="Filtrar nesta pasta"
            aria-label="Filtrar nesta pasta"
            value={s.query}
            onChange={(e) => s.setQuery(e.target.value)}
          />
        </label>
        <button className="icon-button" aria-label="Mostrar itens ocultos" title="Mostrar itens ocultos" aria-pressed={s.showHidden} onClick={s.toggleHidden}>
          <Icon name="hidden" />
        </button>
      </div>

      <div className="toolbar" role="toolbar" aria-label="Ações">
        {selected.length === 0 ? (
          <>
            <div className="split" onBlur={(e) => !e.currentTarget.contains(e.relatedTarget) && setAddMenu(false)}>
              <button className="button primary" disabled={!canWrite} onClick={() => void s.addFrom("files")}>
                <Icon name="add" /> Copiar arquivos para o drive
              </button>
              <button
                className="button primary split-more"
                disabled={!canWrite}
                aria-label="Mais opções de cópia"
                aria-expanded={addMenu}
                onClick={() => setAddMenu(!addMenu)}
                onKeyDown={(e) => e.key === "Escape" && setAddMenu(false)}
              >
                <Icon name="chevron" size={14} />
              </button>
              {addMenu && (
                <div className="menu">
                  <button
                    autoFocus
                    onKeyDown={(e) => e.key === "Escape" && setAddMenu(false)}
                    onClick={() => {
                      setAddMenu(false);
                      void s.addFrom("folders");
                    }}
                  >
                    <Icon name="folder" /> Copiar pastas inteiras
                  </button>
                </div>
              )}
            </div>
            <button className="button" disabled={!canWrite} onClick={() => setOpen("newFolder")}>
              <Icon name="newFolder" /> Nova pasta
            </button>
          </>
        ) : (
          <>
            <button className="button primary" disabled={busy} onClick={() => void s.copySelectionToComputer()}>
              <Icon name="out" /> Copiar para o computador
            </button>
            <button className="button" disabled={!canWrite || selected.length !== 1} onClick={() => setOpen("rename")}>
              <Icon name="rename" /> Renomear
            </button>
            <button className="button danger" disabled={!canWrite} onClick={() => setOpen("delete")}>
              <Icon name="trash" /> Excluir
            </button>
          </>
        )}
        <span className="count" aria-live="polite">
          {selected.length
            ? plural(selected.length, "selecionado", "selecionados")
            : plural(visible.length, "item", "itens")}
        </span>
      </div>

      <FileTable
        entries={visible}
        disabled={busy}
        onRename={() => canWrite && selected.length === 1 && setOpen("rename")}
        onDelete={() => canWrite && selected.length > 0 && setOpen("delete")}
      />

      {dragging && (
        <div className="drop" data-refused={!canWrite || undefined}>
          <strong>{canWrite ? `Solte para copiar para ${s.path === "/" ? info.label || "o drive" : crumbs(s.path).at(-1)!.name}` : busy ? "Espere a cópia atual terminar" : "Este drive está somente leitura"}</strong>
        </div>
      )}

      {open === "newFolder" && (
        <NameDialog title="Nova pasta" action="Criar pasta" initial="" problem={problem} onSubmit={s.createFolder} onClose={() => setOpen(null)} />
      )}
      {open === "rename" && selected[0] && (
        <NameDialog
          title="Renomear"
          action="Renomear"
          initial={selected[0]}
          problem={(n) => problem(n, selected[0])}
          onSubmit={(n) => s.rename(selected[0]!, n)}
          onClose={() => setOpen(null)}
        />
      )}
      {open === "delete" && (
        <Confirm
          title={selected.length === 1 ? `Excluir “${selected[0]}”?` : `Excluir ${selected.length} itens?`}
          action="Excluir"
          danger
          onConfirm={() => void s.deleteSelection()}
          onClose={() => setOpen(null)}
        >
          A exclusão é definitiva. Os arquivos não vão para a Lixeira.
        </Confirm>
      )}
      {open === "force" && (
        <Confirm
          title="Gravar sem verificar o drive?"
          action="Gravar mesmo assim"
          danger
          onConfirm={() => void s.openDrive(s.driveId!, true)}
          onClose={() => setOpen(null)}
        >
          Se houver erros no disco, gravar pode danificar arquivos que já estão nele. Copie antes o que for importante
          para o computador.
        </Confirm>
      )}
    </div>
  );
}

function ReadOnlyBanner({ reason, onForce }: { reason: string | null; onForce: () => void }) {
  const { text, canForce } = explainReadOnly(reason);
  return (
    <div className="banner" role="status">
      <p>
        <strong>Somente leitura.</strong> {text}
      </p>
      {canForce && (
        <button className="button" onClick={onForce}>
          Gravar mesmo assim
        </button>
      )}
    </div>
  );
}
