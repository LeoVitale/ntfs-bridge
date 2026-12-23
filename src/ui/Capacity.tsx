import { driveBlocks } from "../domain/blocks";
import { formatBytes, formatRemaining, plural } from "../domain/format";
import type { Transfer } from "../state/store";
import { useApp } from "./context";

const COLUMNS = 48;
const ROWS = 3;

/** The drive as memory blocks. During a copy they fill up as data arrives. */
export function Capacity() {
  const info = useApp((s) => s.info)!;
  const transfer = useApp((s) => s.transfer);
  const cancel = useApp((s) => s.cancelTransfer);
  const used = info.total - info.free;
  const incoming = transfer?.kind === "toDrive" ? (transfer.progress?.bytesDone ?? 0) : 0;
  const blocks = driveBlocks(COLUMNS * ROWS, info.total, used, incoming);

  return (
    <section className="capacity" aria-label="Espaço do drive">
      <div className="capacity-head">
        <h2>{info.label || "Sem nome"}</h2>
        {transfer ? (
          <TransferStatus transfer={transfer} onCancel={() => void cancel()} />
        ) : (
          <p>
            <strong>{formatBytes(info.free)}</strong> livres de {formatBytes(info.total)}
          </p>
        )}
      </div>
      <div
        className="blocks"
        data-active={incoming > 0 || undefined}
        role="img"
        aria-label={`${Math.round((used / info.total) * 100)}% ocupado`}
      >
        {blocks.map((b, i) => (
          <i key={i} data-block={b} style={{ gridColumn: Math.floor(i / ROWS) + 1, gridRow: (i % ROWS) + 1 }} />
        ))}
      </div>
    </section>
  );
}

const DOING = {
  toDrive: "Copiando para o drive",
  toComputer: "Copiando para o computador",
  delete: "Excluindo",
} as const;

function TransferStatus({ transfer, onCancel }: { transfer: Transfer; onCancel: () => void }) {
  const { progress: p, kind, cancelling, startedAt } = transfer;
  const byBytes = p && p.bytesTotal > 0;
  const ratio = !p ? 0 : byBytes ? p.bytesDone / p.bytesTotal : p.filesTotal ? p.filesDone / p.filesTotal : 0;
  const elapsed = (Date.now() - startedAt) / 1000;
  const remaining = ratio > 0 && elapsed > 2 ? formatRemaining((elapsed / ratio) * (1 - ratio)) : "";
  const finishing = ratio >= 1;

  return (
    <div className="transfer">
      <div>
        <p>
          <strong>{cancelling ? "Cancelando" : finishing ? "Finalizando a gravação" : DOING[kind]}</strong>
          {p && !finishing && <span className="transfer-file">{p.current.split("/").pop()}</span>}
        </p>
        <p className="transfer-detail">
          {p
            ? [
                byBytes ? `${formatBytes(p.bytesDone)} de ${formatBytes(p.bytesTotal)}` : null,
                p.filesTotal > 1 ? `${p.filesDone} de ${plural(p.filesTotal, "item", "itens")}` : null,
                finishing ? "não desconecte o cabo" : remaining,
              ]
                .filter(Boolean)
                .join(", ")
            : "Preparando a lista de arquivos"}
        </p>
        <progress aria-label="Progresso" value={ratio} max={1} />
      </div>
      <button className="button" disabled={cancelling || finishing} onClick={onCancel}>
        Cancelar
      </button>
    </div>
  );
}
