import { useEffect } from "react";
import type { Notice as Content } from "../state/store";
import { useApp } from "./context";
import { Icon } from "./icons";

export function Notices() {
  const notice = useApp((s) => s.notice);
  const warnings = useApp((s) => s.warnings);
  return (
    <div className="notice-area" role="status" aria-live="polite">
      {[...warnings, ...(notice ? [notice] : [])].map((n) => (
        <Notice key={n.id} notice={n} />
      ))}
    </div>
  );
}

function Notice({ notice }: { notice: Content }) {
  const dismiss = useApp((s) => s.dismiss);
  useEffect(() => {
    // Errors stay until read.
    if (notice.tone !== "ok") return;
    const t = setTimeout(() => dismiss(notice.id), 4500);
    return () => clearTimeout(t);
  }, [notice, dismiss]);
  return (
    <div className="notice" data-tone={notice.tone}>
      <p>{notice.text}</p>
      <button className="icon-button" aria-label="Fechar aviso" onClick={() => dismiss(notice.id)}>
        <Icon name="close" size={16} />
      </button>
    </div>
  );
}
