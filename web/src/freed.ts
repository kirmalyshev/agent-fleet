// The disk space the fleet cleared (#1715), as `GET /disk` answers it, as the Stats page reads it.
type Sum = {bytes: number; cleanups: number; largest: number};
export type Cut = Sum & {
  day: string; host: string; repo: string | null; swept: boolean;
  /** Of `bytes`, what a `disk.freed` record names a kind for. */
  kinds?: Record<string, Sum>;
  /** Of `bytes`, what no `disk.freed` accounts for. Absent from a hub from before. */
  unrecorded?: number | null;
};
export type Disk = {
  since?: string | null;
  total: number;
  cleanups: number; per_cleanup: number; days: number; per_day: number;
  /** Absent from a hub from before. */
  cuts?: Cut[];
  by_day?: Record<string, {cleanups?: number}>;
};

/** `GET /disk`: the card shows only `measured` (#2102). The rest takes each size as written. */
export type Told = {
  since?: string | null;
  cleanups: number;
  /** Absent from a hub from before. */
  measured?: Disk;
  /** The cleanups of Macs that nothing measured, by day. */
  mac_cleanups?: Record<string, number>;
};

/** A UTC day `YYYY-MM-DD` as a person reads it. */
export const dayName = (day: string, year = true) =>
  new Date(`${day}T00:00:00Z`).toLocaleDateString('en-GB', {day: 'numeric', month: 'short', year: year ? 'numeric' : undefined, timeZone: 'UTC'});

/** Whole from 10 GB on: each record in the log is rounded. */
export const size = (bytes: number) =>
  bytes >= 1e9 ? `${(bytes / 1e9).toFixed(bytes >= 1e10 ? 0 : 1)} GB` : bytes >= 1e6 ? `${Math.round(bytes / 1e6)} MB` : `${Math.round(bytes / 1e3)} KB`;
