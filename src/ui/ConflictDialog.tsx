import { useApp } from "./context";
import { Dialog } from "./Dialog";

const SHOWN = 4;

export function ConflictDialog() {
  const conflict = useApp((s) => s.conflict);
  const answer = useApp((s) => s.answerConflict);
  if (!conflict) return null;
  const { names } = conflict;
  const one = names.length === 1;
  return (
    <Dialog title={one ? `“${names[0]}” já existe no destino` : `${names.length} itens já existem no destino`} onClose={() => void answer(null)}>
      {!one && (
        <ul className="conflict-names">
          {names.slice(0, SHOWN).map((n) => (
            <li key={n}>{n}</li>
          ))}
          {names.length > SHOWN && <li>e mais {names.length - SHOWN}</li>}
        </ul>
      )}
      <p>Ao substituir uma pasta, os arquivos de mesmo nome são trocados e o resto dela continua lá.</p>
      <div className="dialog-actions">
        <button className="button" onClick={() => void answer(null)}>
          Cancelar
        </button>
        {!one && (
          <button className="button" onClick={() => void answer("skip")}>
            Pular
          </button>
        )}
        <button className="button" onClick={() => void answer("replace")}>
          Substituir
        </button>
        <button className="button primary" data-initial-focus onClick={() => void answer("keepBoth")}>
          Manter os dois
        </button>
      </div>
    </Dialog>
  );
}
