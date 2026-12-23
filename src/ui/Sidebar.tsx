import { formatBytes } from "../domain/format";
import type { Drive } from "../domain/types";
import { useApp } from "./context";
import { Icon } from "./icons";

export function Sidebar() {
  const drives = useApp((s) => s.drives);
  return (
    <aside className="sidebar">
      <h1>NTFS Bridge</h1>
      <nav aria-label="Drives NTFS">
        {drives?.length ? (
          <ul>
            {drives.map((d) => (
              <DriveItem key={d.id} drive={d} />
            ))}
          </ul>
        ) : (
          <p className="sidebar-empty">{drives ? "Nenhum drive NTFS conectado" : "Procurando drives…"}</p>
        )}
      </nav>
    </aside>
  );
}

function DriveItem({ drive }: { drive: Drive }) {
  const current = useApp((s) => s.driveId === drive.id);
  const info = useApp((s) => (s.driveId === drive.id ? s.info : null));
  const busy = useApp((s) => s.transfer !== null);
  const openDrive = useApp((s) => s.openDrive);
  const eject = useApp((s) => s.eject);
  const free = info?.free ?? drive.free;
  const name = drive.name || "Sem nome";

  return (
    <li className={current ? "drive current" : "drive"}>
      <button
        className="drive-open"
        aria-current={current || undefined}
        disabled={busy && !current}
        onClick={() => !current && void openDrive(drive.id)}
      >
        <span className="drive-name">{name}</span>
        <span className="drive-size">
          {free === null ? formatBytes(drive.total) : `${formatBytes(free)} livres de ${formatBytes(drive.total)}`}
        </span>
      </button>
      <button
        className="icon-button"
        aria-label={`Ejetar ${name}`}
        title="Ejetar"
        disabled={busy}
        onClick={() => void eject(drive.id)}
      >
        <Icon name="eject" />
      </button>
    </li>
  );
}
