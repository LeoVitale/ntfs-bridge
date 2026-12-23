import "@fontsource-variable/schibsted-grotesk";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { listenToWindow, tauriGateway } from "./services/tauri";
import { createAppStore } from "./state/store";
import "./styles/app.css";
import { App } from "./ui/App";

const store = createAppStore(tauriGateway);

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App store={store} listen={listenToWindow} />
  </StrictMode>,
);
