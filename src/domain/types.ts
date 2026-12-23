export interface Drive {
  id: string;
  name: string;
  total: number;
  free: number | null;
  external: boolean;
}

export interface VolumeInfo {
  label: string;
  total: number;
  free: number;
  readOnly: boolean;
  readOnlyReason: string | null;
  /** Where Finder or Explorer shows the drive, if it does. */
  location: string | null;
}

export type Kind = "file" | "dir" | "special";

export interface Entry {
  name: string;
  kind: Kind;
  size: number;
  modifiedMs: number;
  hidden: boolean;
}

export interface Folder {
  info: VolumeInfo;
  entries: Entry[];
}

export interface Progress {
  filesDone: number;
  filesTotal: number;
  bytesDone: number;
  bytesTotal: number;
  current: string;
}

export type OnConflict = "ask" | "replace" | "keepBoth" | "skip";

export interface AppError {
  code: string;
  detail: string;
}
