import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { Api, clearRefreshToken, loadRefreshToken, storeRefreshToken } from "./api";
import type { TokenPair, User } from "./types";

interface AuthContextValue {
  user: User | null;
  /** True once boot session-restore finished (loading or not). */
  ready: boolean;
  api: Api;
  /** Current in-memory access token (or null) — for the WS client. */
  getAccessToken: () => string | null;
  login: (email: string, password: string) => Promise<void>;
  register: (email: string, password: string, displayName: string) => Promise<void>;
  /** C6: forced password change — adopts the fresh pair (all other sessions
   * are invalidated server-side). */
  changePassword: (current: string, next: string) => Promise<void>;
  logout: () => Promise<void>;
  /** C6: drop the local session without a server call (account deactivated:
   * the WS was closed 4403 and every credential is already gone). */
  clearSession: () => void;
}

const AuthContext = createContext<AuthContextValue | null>(null);

export function useAuth(): AuthContextValue {
  const ctx = useContext(AuthContext);
  if (!ctx) throw new Error("useAuth outside <AuthProvider>");
  return ctx;
}

export function AuthProvider({ children }: { children: ReactNode }) {
  const [user, setUser] = useState<User | null>(null);
  const [ready, setReady] = useState(false);
  const tokenRef = useRef<string | null>(null);

  const api = useMemo(
    () =>
      new Api({
        accessToken: () => tokenRef.current,
        onRotated: (pair: TokenPair) => {
          tokenRef.current = pair.access_token;
          setUser(pair.user);
        },
        onSessionLost: () => {
          tokenRef.current = null;
          clearRefreshToken();
          setUser(null);
        },
      }),
    [],
  );

  const applySession = useCallback((pair: TokenPair) => {
    tokenRef.current = pair.access_token;
    storeRefreshToken(pair.refresh_token);
    setUser(pair.user);
  }, []);

  // Boot: if a refresh token is stored, rotate it (gets a fresh access
  // token) then GET /me to re-fetch the user from the DB (a renamed
  // account shows fresh). A dead refresh token drops the session.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      if (loadRefreshToken()) {
        try {
          const pair = await api.refresh();
          if (cancelled) return;
          tokenRef.current = pair.access_token;
          storeRefreshToken(pair.refresh_token);
          const fresh = await api.me();
          if (!cancelled) setUser(fresh);
        } catch {
          if (!cancelled) {
            clearRefreshToken();
            tokenRef.current = null;
          }
        }
      }
      if (!cancelled) setReady(true);
    })();
    return () => {
      cancelled = true;
    };
  }, [api]);

  const login = useCallback(
    async (email: string, password: string) => {
      const pair = await api.login(email, password);
      applySession(pair);
    },
    [api, applySession],
  );

  const register = useCallback(
    async (email: string, password: string, displayName: string) => {
      const pair = await api.register(email, password, displayName);
      applySession(pair);
    },
    [api, applySession],
  );

  const changePassword = useCallback(
    async (current: string, next: string) => {
      const pair = await api.changePassword(current, next);
      applySession(pair);
    },
    [api, applySession],
  );

  const logout = useCallback(async () => {
    await api.logout();
    tokenRef.current = null;
    clearRefreshToken();
    setUser(null);
  }, [api]);

  const clearSession = useCallback(() => {
    tokenRef.current = null;
    clearRefreshToken();
    setUser(null);
  }, []);

  const value = useMemo(
    () => ({
      user,
      ready,
      api,
      getAccessToken: () => tokenRef.current,
      login,
      register,
      changePassword,
      logout,
      clearSession,
    }),
    [user, ready, api, login, register, changePassword, logout, clearSession],
  );

  return <AuthContext.Provider value={value}>{children}</AuthContext.Provider>;
}
