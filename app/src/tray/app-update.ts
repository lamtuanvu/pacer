import { useEffect, useState } from "preact/hooks";
import { readAppUpdate, watchAppUpdate } from "../data/desktop";
import type { TrayAppUpdate } from "./model";

/** Follows the shell's updater. An announced state is newer than the first read's answer. */
export function followAppUpdate(change: (state: TrayAppUpdate) => void, read = readAppUpdate, watch = watchAppUpdate): () => void {
  let active = true, announced = false, stop: (() => void) | undefined;
  void watch(state => { announced = true; if (active) change(state); })
    .then(unlisten => { if (active) stop = unlisten; else unlisten(); }, () => { /* the first read still answers */ });
  void read().then(state => { if (active && !announced) change(state); });
  return () => { active = false; stop?.(); };
}
export function useTrayAppUpdate(): TrayAppUpdate {
  const [state, setState] = useState<TrayAppUpdate>("loading");
  useEffect(() => followAppUpdate(setState), []);
  return state;
}
