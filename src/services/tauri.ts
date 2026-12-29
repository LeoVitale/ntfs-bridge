import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import type { Progress } from "../domain/types";
import type { CloseBlocked, Gateway, LostDrive, OnProgress } from "./gateway";

function channel(onProgress: OnProgress) {
  const c = new Channel<Progress>();
  c.onmessage = onProgress;
  return c;
}

export const tauriGateway: Gateway = {
  listDrives: () => invoke("list_drives"),
  openDrive: (drive, forceWrite) => invoke("open_drive", { drive, forceWrite }),
  listFolder: (drive, path) => invoke("list_folder", { drive, path }),
  createFolder: (drive, path) => invoke("create_folder", { drive, path }),
  moveEntry: (drive, from, to) => invoke("move_entry", { drive, from, to }),
  copyToDrive: (drive, sources, folder, onConflict, onProgress) =>
    invoke("copy_to_drive", { drive, sources, folder, onConflict, onProgress: channel(onProgress) }),
  copyToComputer: (drive, sources, folder, onConflict, onProgress) =>
    invoke("copy_to_computer", { drive, sources, folder, onConflict, onProgress: channel(onProgress) }),
  deleteEntries: (drive, paths, onProgress) =>
    invoke("delete_entries", { drive, paths, onProgress: channel(onProgress) }),
  cancelTransfer: () => invoke("cancel_transfer"),
  ejectDrive: (drive) => invoke("eject_drive", { drive }),
  revealDrive: (drive) => invoke("reveal_drive", { drive }),
  forgetDrive: (drive) => invoke("forget_drive", { drive }),
  pick: (what) => invoke("pick", { what }),
};

/** Files dragged from Finder or Explorer, a blocked exit, a failed drive. */
export function listenToWindow(on: {
  dragging: (over: boolean) => void;
  dropped: (paths: string[]) => void;
  closeBlocked: (blocked: CloseBlocked) => void;
  driveLost: (lost: LostDrive) => void;
}): () => void {
  const pending = [
    getCurrentWebview().onDragDropEvent(({ payload }) => {
      if (payload.type === "enter") on.dragging(payload.paths.length > 0);
      else if (payload.type === "leave") on.dragging(false);
      else if (payload.type === "drop") {
        on.dragging(false);
        if (payload.paths.length) on.dropped(payload.paths);
      }
    }),
    listen<CloseBlocked>("close-blocked", (e) => on.closeBlocked(e.payload)),
    listen<LostDrive>("drive-lost", (e) => on.driveLost(e.payload)),
  ];
  return () => pending.forEach((p) => void p.then((stop) => stop()));
}
