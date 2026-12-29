import type { Drive, Folder, OnConflict, Progress } from "../domain/types";

export type PickKind = "files" | "folders" | "destination";
export type OnProgress = (p: Progress) => void;

/** Why the app does not quit: a copy, another program, or a failed save. */
export type CloseBlocked =
  | { why: "copying" }
  /** `closed` are the drives it had let go of before it got to this one. */
  | { why: "in_use" | "unsaved"; drive: string; name: string; closed: string[] };

/** A drive that failed, maybe while only Finder was using it. It is closed. */
export interface LostDrive {
  drive: string;
  name: string;
}

/** Everything the interface needs from the outside world. */
export interface Gateway {
  listDrives(): Promise<Drive[]>;
  openDrive(drive: string, forceWrite: boolean): Promise<void>;
  listFolder(drive: string, path: string): Promise<Folder>;
  createFolder(drive: string, path: string): Promise<void>;
  moveEntry(drive: string, from: string, to: string): Promise<void>;
  copyToDrive(drive: string, sources: string[], folder: string, onConflict: OnConflict, onProgress: OnProgress): Promise<void>;
  copyToComputer(drive: string, sources: string[], folder: string, onConflict: OnConflict, onProgress: OnProgress): Promise<void>;
  deleteEntries(drive: string, paths: string[], onProgress: OnProgress): Promise<void>;
  cancelTransfer(): Promise<void>;
  /** False when the system still has to confirm it in its own window. */
  ejectDrive(drive: string): Promise<boolean>;
  /** Opens the drive in Finder or Explorer. */
  revealDrive(drive: string): Promise<void>;
  /** Fails only if the last files on it may be incomplete. */
  forgetDrive(drive: string): Promise<void>;
  pick(what: PickKind): Promise<string[]>;
}
