import { useEffect, useState } from "react";
import { explain } from "../domain/errors";
import type { CloseBlocked, LostDrive } from "../services/gateway";
import type { Store } from "../state/store";
import { ConflictDialog } from "./ConflictDialog";
import { StoreContext, useApp } from "./context";
import { DriveView } from "./DriveView";
import { Notices } from "./Notice";
import { Sidebar } from "./Sidebar";
import { Welcome } from "./Welcome";

export type Listen = (on: {
  dragging: (over: boolean) => void;
  dropped: (paths: string[]) => void;
  closeBlocked: (why: CloseBlocked) => void;
  driveLost: (lost: LostDrive) => void;
}) => () => void;

const POLL_MS = 3000;

export function App({ store, listen }: { store: Store; listen: Listen }) {
  const [dragging, setDragging] = useState(false);

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout>;
    let stopped = false;
    const poll = async () => {
      // During a copy the drive has better things to do.
      if (!store.getState().transfer && !document.hidden) await store.getState().refreshDrives();
      if (!stopped) timer = setTimeout(poll, POLL_MS);
    };
    void poll();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [store]);

  useEffect(() => {
    // Files may have changed in Finder or Explorer in the meantime.
    const refresh = () => {
      const s = store.getState();
      if (s.info && !s.transfer) void s.reload();
    };
    window.addEventListener("focus", refresh);
    return () => window.removeEventListener("focus", refresh);
  }, [store]);

  useEffect(
    () =>
      listen({
        dragging: setDragging,
        dropped: (paths) => {
          const s = store.getState();
          if (s.info) void s.copyToDrive(paths);
          else s.notify("error", "Abra um drive antes de soltar os arquivos.");
        },
        closeBlocked: (why) =>
          store.getState().notify(
            "error",
            {
              in_use: "Outro programa está usando o drive. Feche os arquivos abertos nele antes de sair.",
              copying: "Há uma cópia em andamento. Espere terminar ou cancele antes de sair.",
              unsaved: explain({ code: "unsaved", detail: "" }),
            }[why],
          ),
        driveLost: (lost) => store.getState().driveLost(lost),
      }),
    [store, listen],
  );

  return (
    <StoreContext value={store}>
      <div className="app">
        <Sidebar />
        <Main dragging={dragging} />
        <ConflictDialog />
        <Notices />
      </div>
    </StoreContext>
  );
}

function Main({ dragging }: { dragging: boolean }) {
  const info = useApp((s) => s.info);
  return <main className="main">{info ? <DriveView dragging={dragging} /> : <Welcome />}</main>;
}
