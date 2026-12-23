import { useApp } from "./context";

/** Everything the main area shows while no drive is open. */
export function Welcome() {
  const drives = useApp((s) => s.drives);
  const driveId = useApp((s) => s.driveId);
  const opening = useApp((s) => s.opening);
  const error = useApp((s) => s.openError);
  const openDrive = useApp((s) => s.openDrive);

  if (opening)
    return (
      <Scene state="opening" title="Abrindo o drive">
        <p>Se o computador pedir, digite a senha de administrador. Ela autoriza o acesso direto ao disco.</p>
      </Scene>
    );
  if (error && driveId)
    return (
      <Scene state="error" title="Não foi possível abrir o drive">
        <p role="alert">{error}</p>
        <button className="button primary" onClick={() => void openDrive(driveId)}>
          Tentar de novo
        </button>
      </Scene>
    );
  if (drives?.length)
    return (
      <Scene state="ready" title={drives.length === 1 ? "Seu drive está pronto" : "Escolha um drive"}>
        {drives.length === 1 ? (
          <button className="button primary" onClick={() => void openDrive(drives[0]!.id)}>
            Abrir {drives[0]!.name || "o drive"}
          </button>
        ) : (
          <p>Os drives conectados estão na lista ao lado.</p>
        )}
      </Scene>
    );
  return (
    <Scene state="waiting" title="Conecte um SSD ou HD em formato NTFS">
      <p>Ele aparece aqui em alguns segundos. Depois é só arrastar os arquivos para esta janela.</p>
    </Scene>
  );
}

type SceneState = "waiting" | "ready" | "opening" | "error";

function Scene({ state, title, children }: { state: SceneState; title: string; children?: React.ReactNode }) {
  return (
    <section className="welcome" data-state={state}>
      <Connector />
      <h2>{title}</h2>
      {children}
    </section>
  );
}

/** A USB-C plug that slides into the drive once one is connected. */
function Connector() {
  return (
    <svg className="connector" viewBox="0 0 360 140" aria-hidden="true">
      <g className="plug">
        <path className="cable" d="M-60 70h112" />
        <rect className="grip" x="48" y="46" width="62" height="48" rx="10" />
        <rect className="tip" x="110" y="55" width="30" height="30" rx="9" />
      </g>
      <g>
        <rect className="case" x="196" y="16" width="150" height="108" rx="16" />
        <rect className="port" x="196" y="52" width="10" height="36" rx="4" />
        {Array.from({ length: 12 }, (_, i) => (
          <rect
            key={i}
            className="cell"
            style={{ animationDelay: `${i * 90}ms` }}
            x={230 + (i % 4) * 25}
            y={36 + Math.floor(i / 4) * 24}
            width="17"
            height="16"
            rx="3"
          />
        ))}
      </g>
    </svg>
  );
}
