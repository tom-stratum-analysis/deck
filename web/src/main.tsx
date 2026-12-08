import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./index.css";
import { AuthProvider } from "./auth";
import { App } from "./App";

const rootEl = document.getElementById("root");
if (!rootEl) throw new Error("missing #root element");

createRoot(rootEl).render(
  <StrictMode>
    <AuthProvider>
      <App />
    </AuthProvider>
  </StrictMode>,
);

// C10a: register the service worker (PWA shell + Web Push receiver).
// Production only: in dev the app runs under Vite's dev server where a
// scope-"/" service worker fights the HMR proxy, so it never registers
// there. Registration failure (insecure origin, SW disabled) is
// non-fatal — the app is fully usable without push; the Settings modal
// reports "push unavailable here" in that case.
if (import.meta.env.PROD && "serviceWorker" in navigator) {
  window.addEventListener("load", () => {
    navigator.serviceWorker
      .register("/sw.js", { scope: "/" })
      .catch((err) => {
        console.debug("service worker registration failed:", err);
      });
  });
}
