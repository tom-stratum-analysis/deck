// C11: voice huddles — audio-only, one huddle per channel.
//
// Decision — OUT-OF-BAND, the same way as Web Push: audio flows directly
// browser <-> LiveKit container (LiveKit's own WebSocket signal + WebRTC
// media), NOT through Deck's WS lane, so machine.ts / client.ts have no
// huddle state to model (see the note in machine.ts). Deck's server only
// tells us voice is configured (GET /huddle/status) and mints the join
// token (POST /channels/:id/huddle/token, member-gated).
//
// Decision — `livekit-client` is a large WebRTC dependency (hundreds of
// KB). It is imported DYNAMICALLY on join (mirroring the dynamic
// @tauri-apps/api import in desktop-bridge.ts), and vite.config.ts pins
// it to its own chunk, so it never inflates the main bundle. The
// `import type` below is erased at compile time and counts as no static
// import.

import { useCallback, useEffect, useRef, useState } from "react";
import type { Room as LkRoom, RemoteParticipant } from "livekit-client";
import { useAuth } from "../auth";
import { Avatar } from "./Avatar";
import { CloseIcon, MicIcon, MicOffIcon } from "./icons";

/** One row of the huddle participant list. */
interface HuddleParticipant {
  /** Deck user id (the JWT identity) — stable across re-joins. */
  id: string;
  /** Display name (from the JWT; the server set it at mint time). */
  name: string;
  self: boolean;
  /** Mic muted, or no audio track published. */
  muted: boolean;
  speaking: boolean;
}

/** Join budget: the huddle room lives on the tailnet — if the voice
 * server is unreachable within 10 s we say so instead of hanging on
 * "Joining…". */
const CONNECT_TIMEOUT_MS = 10_000;

/** Race a promise against a friendly timeout (the LiveKit connect budget). */
function withTimeout<T>(p: Promise<T>, ms: number, label: string): Promise<T> {
  let timer: number | undefined;
  const timeout = new Promise<never>((_, reject) => {
    timer = window.setTimeout(() => reject(new Error(label)), ms);
  });
  return Promise.race([p, timeout]).finally(() => {
    if (timer !== undefined) window.clearTimeout(timer);
  });
}

export function HuddleModal({
  channelId,
  channelName,
  onClose,
}: {
  channelId: string;
  channelName: string;
  onClose: () => void;
}) {
  const { api, user } = useAuth();
  const [status, setStatus] = useState<"joining" | "live" | "failed">("joining");
  const [error, setError] = useState<string | null>(null);
  /** Mic permission denied / capture failed — we stay in the room and
   * listen; a banner offers a retry. */
  const [micDenied, setMicDenied] = useState(false);
  const [micMuted, setMicMuted] = useState(false);
  const [reconnecting, setReconnecting] = useState(false);
  const [participants, setParticipants] = useState<HuddleParticipant[]>([]);
  const roomRef = useRef<LkRoom | null>(null);
  /** Guards against double-join (Retry while a join is in flight). */
  const joiningRef = useRef(false);
  /** Set on explicit Leave before disconnect(), so the disconnected
   * handler doesn't report it as a failure. */
  const leavingRef = useRef(false);

  /** Rebuild the participant list from the current room state. */
  const rebuild = useCallback(() => {
    const room = roomRef.current;
    if (!room || !user) return;
    const list: HuddleParticipant[] = [
      {
        id: user.id,
        name: user.display_name,
        self: true,
        muted: !room.localParticipant.isMicrophoneEnabled,
        speaking: room.localParticipant.isSpeaking,
      },
    ];
    for (const p of room.remoteParticipants.values() as Iterable<RemoteParticipant>) {
      list.push({
        id: p.identity,
        name: p.name ?? p.identity,
        self: false,
        muted: !p.isMicrophoneEnabled,
        speaking: p.isSpeaking,
      });
    }
    setParticipants(list);
  }, [user]);

  /** Disconnect the room (no-op when already out) and drop the ref. */
  const teardown = useCallback(() => {
    const room = roomRef.current;
    if (!room) return;
    roomRef.current = null;
    // disconnect() also stops our local tracks by default — no separate
    // getUserMedia cleanup needed.
    room.disconnect().catch(() => {
      // already disconnected
    });
  }, []);

  const join = useCallback(async () => {
    if (roomRef.current || joiningRef.current) return;
    joiningRef.current = true;
    leavingRef.current = false;
    setStatus("joining");
    setError(null);
    setMicDenied(false);
    try {
      // Member-gated at the server: a fresh token per join (1 h TTL).
      const t = await api.huddleToken(channelId);
      // Dynamic import: keeps this dependency out of the main bundle.
      const lk = await import("livekit-client");
      const lkRoom = new lk.Room();
      roomRef.current = lkRoom;
      const onListChange = () => rebuild();
      lkRoom.on("reconnecting", () => setReconnecting(true));
      lkRoom.on("reconnected", () => setReconnecting(false));
      lkRoom.on("disconnected", () => {
        if (leavingRef.current) return; // explicit Leave: the modal closes
        setError("disconnected from the huddle");
        setStatus("failed");
        teardown();
      });
      lkRoom.on("participantConnected", onListChange);
      lkRoom.on("participantDisconnected", onListChange);
      lkRoom.on("trackMuted", onListChange);
      lkRoom.on("trackUnmuted", onListChange);
      lkRoom.on("activeSpeakersChanged", onListChange);

      // 10 s budget for the LiveKit connect (WebSocket signal + WebRTC).
      await withTimeout(
        lkRoom.connect(t.livekit_url, t.token),
        CONNECT_TIMEOUT_MS,
        "could not reach the voice server",
      );

      setStatus("live");
      rebuild();

      // Audio capture: setMicrophoneEnabled(true) does the getUserMedia
      // capture and publishes the mic track. On a permission denial we
      // stay in the room and listen — the banner offers a retry.
      try {
        await lkRoom.localParticipant.setMicrophoneEnabled(true);
      } catch (err) {
        setMicDenied(
          err instanceof DOMException &&
            (err.name === "NotAllowedError" || err.name === "PermissionDeniedError"),
        );
      }
      setMicMuted(!lkRoom.localParticipant.isMicrophoneEnabled);
      rebuild();
    } catch (err) {
      setError(err instanceof Error ? err.message : "could not join the huddle");
      setStatus("failed");
      teardown();
    } finally {
      joiningRef.current = false;
    }
  }, [api, channelId, rebuild, teardown]);

  const leave = useCallback(() => {
    leavingRef.current = true;
    teardown();
    onClose();
  }, [onClose, teardown]);

  const toggleMic = useCallback(async () => {
    const room = roomRef.current;
    if (!room) return;
    try {
      const next = !room.localParticipant.isMicrophoneEnabled;
      await room.localParticipant.setMicrophoneEnabled(next);
      if (next) setMicDenied(false);
      setMicMuted(!room.localParticipant.isMicrophoneEnabled);
      rebuild();
    } catch {
      setMicDenied(true);
    }
  }, [rebuild]);

  // Auto-join on open.
  useEffect(() => {
    void join();
  }, [join]);

  // Clean teardown on unmount (channel switch, Escape, X): never leave a
  // WebRTC session open invisibly.
  useEffect(() => {
    return () => {
      teardown();
    };
  }, [teardown]);

  // Escape leaves the huddle.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") leave();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [leave]);

  return (
    // z-50: above the bell panel (z-30). The backdrop deliberately does
    // NOT close the modal — a stray click must not kill the audio
    // session; Leave / Escape / X are explicit.
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4">
      <div
        role="dialog"
        aria-modal="true"
        aria-label={`Huddle in #${channelName}`}
        className="w-full max-w-sm overflow-hidden rounded-2xl border border-shell-600/50 bg-shell-850 shadow-2xl"
      >
        <div className="flex items-center justify-between border-b border-shell-600/40 px-4 py-3">
          <div className="min-w-0">
            <h2 className="flex items-center gap-2 text-sm font-semibold text-ink-100">
              <MicIcon className="h-4 w-4 text-brand-300" />
              Huddle
              <span className="text-brand-300">#</span>
              <span className="truncate">{channelName}</span>
            </h2>
            <p className="mt-0.5 text-[11px] text-ink-700">
              {reconnecting
                ? "Reconnecting to the voice server…"
                : "Audio only — one huddle per channel"}
            </p>
          </div>
          <button
            type="button"
            onClick={leave}
            title="Leave huddle"
            className="rounded-md p-1.5 text-ink-500 transition-colors hover:bg-shell-750 hover:text-ink-300"
          >
            <CloseIcon className="h-4 w-4" />
          </button>
        </div>

        <div className="px-4 py-3">
          {status === "joining" && (
            <div className="flex items-center justify-center gap-2 py-6 text-sm text-ink-500">
              <span className="h-2 w-2 animate-pulse rounded-full bg-brand-400" />
              Joining the huddle…
            </div>
          )}

          {status === "failed" && (
            <div className="flex flex-col items-center gap-3 py-6 text-center">
              <p className="text-sm text-danger-300">{error ?? "Could not join the huddle."}</p>
              <button
                type="button"
                onClick={() => void join()}
                className="rounded-lg bg-brand-500 px-4 py-1.5 text-xs font-medium text-shell-950 transition-colors hover:bg-brand-400"
              >
                Try again
              </button>
            </div>
          )}

          {status === "live" && (
            <>
              {micDenied && (
                <div className="mb-3 flex items-center justify-between gap-2 rounded-lg border border-warn-400/30 bg-warn-400/10 px-3 py-2">
                  <p className="text-[11px] text-warn-300">
                    Microphone unavailable — you are listening only.
                  </p>
                  <button
                    type="button"
                    onClick={() => void toggleMic()}
                    className="shrink-0 rounded-md px-2 py-1 text-[11px] font-medium text-warn-300 hover:bg-warn-400/20"
                  >
                    Retry
                  </button>
                </div>
              )}
              <ul className="flex flex-col gap-1.5">
                {participants.map((p) => (
                  <li key={p.id} className="flex items-center gap-2.5 rounded-lg px-2 py-1.5">
                    <span
                      className={`rounded-full ${
                        p.speaking ? "ring-2 ring-brand-400/70" : "ring-1 ring-shell-600/40"
                      }`}
                    >
                      <Avatar id={p.id} name={p.name} size="sm" />
                    </span>
                    <span
                      className={`min-w-0 flex-1 truncate text-xs ${
                        p.speaking ? "font-medium text-ink-100" : "text-ink-300"
                      }`}
                    >
                      {p.name}
                      {p.self && <span className="text-ink-700"> (you)</span>}
                    </span>
                    {p.muted && <MicOffIcon className="h-3.5 w-3.5 shrink-0 text-danger-300" />}
                  </li>
                ))}
              </ul>
              <div className="mt-4 flex items-center justify-between">
                <button
                  type="button"
                  onClick={() => void toggleMic()}
                  title={micMuted ? "Unmute microphone" : "Mute microphone"}
                  className={`rounded-lg p-2 transition-colors ${
                    micMuted
                      ? "bg-danger-400/20 text-danger-300 hover:bg-danger-400/30"
                      : "bg-shell-750 text-ink-300 hover:bg-shell-700"
                  }`}
                >
                  {micMuted ? <MicOffIcon className="h-5 w-5" /> : <MicIcon className="h-5 w-5" />}
                </button>
                <button
                  type="button"
                  onClick={leave}
                  className="rounded-lg border border-shell-600/50 px-4 py-1.5 text-xs font-medium text-ink-300 transition-colors hover:bg-shell-750"
                >
                  Leave
                </button>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
