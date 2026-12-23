import { createContext, useContext } from "react";
import { useStore } from "zustand";
import type { State, Store } from "../state/store";

export const StoreContext = createContext<Store | null>(null);

export function useApp<T>(pick: (s: State) => T): T {
  const store = useContext(StoreContext);
  if (!store) throw new Error("StoreContext is missing");
  return useStore(store, pick);
}
