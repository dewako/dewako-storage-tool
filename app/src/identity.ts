import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";

/** The product, version and where it runs, as the backend reports them. */
export type Identity = {
  product: string;
  version: string;
  edition: string;
  winpe: boolean;
  /** The folder for journals and logs, or why there is none (WinPE before one is chosen). */
  data_dir: { Ok?: string; Err?: string };
};

let cached: Promise<Identity> | null = null;

export function identity(): Promise<Identity> {
  cached ??= invoke<Identity>("app_identity");
  return cached;
}

export function useIdentity(): Identity | null {
  const [id, setId] = useState<Identity | null>(null);
  useEffect(() => { identity().then(setId).catch(() => setId(null)); }, []);
  return id;
}
