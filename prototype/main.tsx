import "@fontsource-variable/schibsted-grotesk";
import { useEffect, useMemo, useState } from "react";
import { createRoot } from "react-dom/client";
import { createAppStore, type State } from "../src/state/store";
import "../src/styles/app.css";
import { App, type Listen } from "../src/ui/App";
import { DemoGateway } from "./demo";
import "./prototype.css";

interface Scene {
  id: string;
  name: string;
  gateway: () => DemoGateway;
  play?: (s: () => State) => Promise<void>;
}

const open = async (s: () => State) => {
  await s().refreshDrives();
  await s().openDrive("d1");
};
const readOnly = (reason: string) => () => Object.assign(new DemoGateway(), { readOnlyReason: reason });

const SCENES: Scene[] = [
  { id: "arquivos", name: "Arquivos do drive", gateway: () => new DemoGateway(), play: open },
  { id: "sem-drive", name: "Nenhum drive conectado", gateway: () => new DemoGateway("none") },
  {
    id: "drive-pronto",
    name: "Drive recém-conectado",
    gateway: () => {
      const g = new DemoGateway();
      g.drives = g.drives.slice(0, 1);
      return g;
    },
  },
  { id: "drive-vazio", name: "Drive vazio", gateway: () => new DemoGateway("empty"), play: open },
  {
    id: "copiando",
    name: "Cópia em andamento",
    gateway: () => Object.assign(new DemoGateway(), { speed: 0.5e9 }),
    play: async (s) => {
      await open(s);
      void s().addFrom("files");
    },
  },
  {
    id: "ja-existe",
    name: "Arquivo que já existe",
    gateway: () => new DemoGateway().add("/Fotos do evento.zip", "file", 3.1e9).add("/Apresentação final.key", "file", 80e6),
    play: async (s) => {
      await open(s);
      await s().addFrom("files");
    },
  },
  { id: "removido-sem-ejetar", name: "Drive removido sem ejetar", gateway: readOnly("unclean"), play: open },
  { id: "preso-no-windows", name: "Drive preso no Windows", gateway: readOnly("hibernated"), play: open },
  {
    id: "erro-ao-abrir",
    name: "Erro ao abrir (BitLocker)",
    gateway: () => Object.assign(new DemoGateway(), { bitlocker: true }),
    play: open,
  },
];

const fromHash = () => SCENES.find((s) => `#${s.id}` === location.hash) ?? SCENES[0]!;

/** Files dragged onto the page stand in for the ones dragged onto the app. */
const listen: Listen = (on) => {
  const stop = new AbortController();
  const add = (type: string, fn: (e: DragEvent) => void) =>
    window.addEventListener(type, (e) => (e.preventDefault(), fn(e as DragEvent)), { signal: stop.signal });
  add("dragover", () => {});
  add("dragenter", () => on.dragging(true));
  add("dragleave", (e) => !e.relatedTarget && on.dragging(false));
  add("drop", (e) => {
    on.dragging(false);
    const files = [...(e.dataTransfer?.files ?? [])].map((f) => `/exemplo/${f.name}`);
    if (files.length) on.dropped(files);
  });
  return () => stop.abort();
};

function Prototype() {
  const [scene, setScene] = useState(fromHash);
  const [run, setRun] = useState(0);
  const store = useMemo(() => createAppStore(scene.gateway()), [scene, run]);

  useEffect(() => {
    void scene.play?.(store.getState);
  }, [store]);
  useEffect(() => {
    const follow = () => setScene(fromHash());
    window.addEventListener("hashchange", follow);
    return () => window.removeEventListener("hashchange", follow);
  }, []);

  const index = SCENES.indexOf(scene);
  const go = (i: number) => {
    const next = SCENES[(i + SCENES.length) % SCENES.length]!;
    setScene(next);
    history.replaceState(null, "", `#${next.id}`);
  };

  return (
    <div className="prototype">
      <App key={`${scene.id}-${run}`} store={store} listen={listen} />
      <footer className="scenes">
        <button aria-label="Tela anterior" onClick={() => go(index - 1)}>
          <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M15 5l-7 7 7 7" /></svg>
        </button>
        <label>
          <span>Protótipo com dados de exemplo</span>
          <select id="scene" value={scene.id} onChange={(e) => go(SCENES.findIndex((s) => s.id === e.target.value))}>
            {SCENES.map((s) => (
              <option key={s.id} value={s.id}>{s.name}</option>
            ))}
          </select>
        </label>
        <button aria-label="Próxima tela" onClick={() => go(index + 1)}>
          <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M9 5l7 7-7 7" /></svg>
        </button>
        <button className="restart" onClick={() => setRun(run + 1)}>Recomeçar tela</button>
      </footer>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<Prototype />);
