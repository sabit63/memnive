import { createContext, useContext } from "react";

/**
 * Names a Scope by its ID. A Scope the list does not hold has no name: its
 * ID tells a reader nothing, so callers leave the Scope out.
 */
const ScopeNames = createContext<
  (scopeId: string, label?: "pair") => string | undefined
>(() => undefined);
export const ScopeNamesProvider = ScopeNames.Provider;
export const useScopeName = () => useContext(ScopeNames);
