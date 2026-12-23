import { useEffect } from "react";
import { useApp } from "./context";
import { Icon } from "./icons";

export function Notice() {
  const notice = useApp((s) => s.notice);
  const dismiss = useApp((s) => s.dismissNotice);
  useEffect(() => {
    // Errors stay until read.
    if (notice?.tone !== "ok") return;
    const t = setTimeout(dismiss, 4500);
    return () => clearTimeout(t);
  }, [notice, dismiss]);
  return (
    <div className="notice-area" role="status" aria-live="polite">
      {notice && (
        <div key={notice.id} className="notice" data-tone={notice.tone}>
          <p>{notice.text}</p>
          <button className="icon-button" aria-label="Fechar aviso" onClick={dismiss}>
            <Icon name="close" size={16} />
          </button>
        </div>
      )}
    </div>
  );
}
