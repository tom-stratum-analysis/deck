import { useCallback, useRef, useState } from "react";
import { ApiError, type Api } from "../api";
import { MAX_UPLOAD_MB, type FileAttachment } from "../types";

export type AttachmentPhase = "uploading" | "done" | "error";

/** One attachment in the composer's pending list (C5). */
export interface PendingAttachment {
  key: string;
  name: string;
  size: number;
  phase: AttachmentPhase;
  /** 0..1 upload progress (meaningful while uploading). */
  progress: number;
  /** Server object, present once the upload succeeded. */
  file: FileAttachment | null;
  /** Human-readable reason, present only when phase === "error". */
  error: string | null;
}

/**
 * C5: composer attachment state. Uploads run in the background — the user
 * may hit Send before they finish, so the caller gates the send button on
 * `inFlight` reaching zero (or the user cancels/drops the failed ones).
 * Oversized files are rejected client-side before any network I/O.
 */
export interface AttachmentManager {
  items: PendingAttachment[];
  /** Uploads still in flight. */
  inFlight: number;
  /** Completed attachments, in the order they were added. */
  ready: FileAttachment[];
  start: (files: ArrayLike<File>, api: Api) => void;
  /** Abort an in-flight upload and drop the chip. */
  cancel: (key: string) => void;
  /** Drop a finished (done or error) chip. */
  remove: (key: string) => void;
  clear: () => void;
}

let keyCounter = 0;
function nextKey(): string {
  keyCounter += 1;
  return `att-${Date.now()}-${keyCounter}`;
}

export function useAttachments(): AttachmentManager {
  const [items, setItems] = useState<PendingAttachment[]>([]);
  const abortsRef = useRef<Map<string, () => void>>(new Map());

  const patch = useCallback((key: string, p: Partial<PendingAttachment>) => {
    setItems((list) => list.map((it) => (it.key === key ? { ...it, ...p } : it)));
  }, []);

  const start = useCallback(
    (files: ArrayLike<File>, api: Api) => {
      const capBytes = MAX_UPLOAD_MB * 1024 * 1024;
      for (const file of Array.from(files)) {
        const key = nextKey();
        if (file.size > capBytes) {
          // Fast client-side reject: visible error chip, zero bytes sent
          // (the server enforces its own cap while streaming as backstop).
          setItems((list) => [
            ...list,
            {
              key,
              name: file.name,
              size: file.size,
              phase: "error",
              progress: 0,
              file: null,
              error: `over the ${MAX_UPLOAD_MB} MB limit`,
            },
          ]);
          continue;
        }
        setItems((list) => [
          ...list,
          { key, name: file.name, size: file.size, phase: "uploading", progress: 0, file: null, error: null },
        ]);
        const { promise, abort } = api.uploadFile(file, (f) => patch(key, { progress: f }));
        abortsRef.current.set(key, abort);
        void promise
          .then((f) => patch(key, { phase: "done", progress: 1, file: f }))
          .catch((e: unknown) => {
            patch(key, {
              phase: "error",
              error: e instanceof ApiError ? e.message : "upload failed",
            });
          })
          .finally(() => {
            abortsRef.current.delete(key);
          });
      }
    },
    [patch],
  );

  const cancel = useCallback((key: string) => {
    abortsRef.current.get(key)?.();
    abortsRef.current.delete(key);
    setItems((list) => list.filter((it) => it.key !== key));
  }, []);

  const remove = useCallback((key: string) => {
    setItems((list) => list.filter((it) => it.key !== key));
  }, []);

  const clear = useCallback(() => {
    for (const abort of abortsRef.current.values()) abort();
    abortsRef.current.clear();
    setItems([]);
  }, []);

  const inFlight = items.reduce((n, it) => n + (it.phase === "uploading" ? 1 : 0), 0);
  const ready = items.flatMap((it) => (it.phase === "done" && it.file ? [it.file] : []));

  return { items, inFlight, ready, start, cancel, remove, clear };
}
