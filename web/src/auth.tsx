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
  /** C7a: LDAP/AD login (same session handling as password login). */
  ldapLogin: (user: string, password: string) => Promise<void>;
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

  // Boot: an OIDC SSO return lands here with the fresh pair in the URL
  // fragment (`/#token=<access>&refresh=<refresh>`). Consume it exactly
  // like a login response, then clear the fragment via replaceState —
  // BEFORE the Shell can render (ready stays false until this finishes)
  // — so the tokens never survive in the address bar or history.
  // Otherwise: if a refresh token is stored, rotate it (gets a fresh
  // access token) then GET /me to re-fetch the user from the DB (a
  // renamed account shows fresh). A dead refresh token drops the session.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      let fragmentPair: { access: string; refresh: string } | null = null;
      const hash = window.location.hash;
      if (hash.startsWith("#token=")) {
        const params = new URLSearchParams(hash.slice("#token=".length));
        const access = params.get("token");
        const refresh = params.get("refresh");
        // replaceState (not push): the credentials-bearing URL must not
        // linger as a history entry; strip the fragment either way.
        window.history.replaceState(
          window.history.state,
          "",
          window.location.pathname + window.location.search,
        );
        if (access && refresh) fragmentPair = { access, refresh };
      }
      if (fragmentPair) {
        tokenRef.current = fragmentPair.access;
        storeRefreshToken(fragmentPair.refresh);
        try {
          const fresh = await api.me();
          if (!cancelled) setUser(fresh);
        } catch {
          // Malformed/expired pair — drop the session (LoginPage next).
          if (!cancelled) {
            tokenRef.current = null;
            clearRefreshToken();
          }
        }
      } else if (loadRefreshToken()) {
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

  const ldapLogin = useCallback(
    async (user: string, password: string) => {
      const pair = await api.ldapLogin(user, password);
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
      ldapLogin,
      register,
      changePassword,
      logout,
      clearSession,
    }),
    [user, ready, api, login, ldapLogin, register, changePassword, logout, clearSession],
  );

  return <AuthContext.Provider value={value}>{children}</AuthContext.Provider>;
}
