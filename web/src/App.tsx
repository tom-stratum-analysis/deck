import { useAuth } from "./auth";
import { Shell } from "./components/Shell";
import { LoginPage } from "./components/LoginPage";
import { ChangePassword } from "./components/ChangePassword";
import { LogoMark } from "./components/icons";

export function App() {
  const { user, ready } = useAuth();

  if (!ready) {
    return (
      <div className="flex h-full items-center justify-center bg-shell-950">
        <div className="flex flex-col items-center gap-3 text-ink-500">
          <LogoMark className="h-10 w-10 animate-pulse text-brand-400" />
          <span className="text-sm font-medium tracking-widest uppercase">Deck</span>
        </div>
      </div>
    );
  }

  if (!user) return <LoginPage />;
  // C6: invited accounts must pick a real password before seeing the app.
  if (user.must_change_password) return <ChangePassword />;
  return <Shell />;
}
