import { useEffect, useId, useRef, useState, type ReactNode } from "react";

export function Dialog({ title, onClose, children }: { title: string; onClose: () => void; children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
  const id = useId();
  useEffect(() => {
    const el = ref.current!;
    const before = document.activeElement as HTMLElement | null;
    if (!el.open) el.showModal();
    el.querySelector<HTMLElement>("[data-initial-focus]")?.focus();
    return () => {
      el.close();
      before?.focus?.();
    };
  }, []);
  return (
    <dialog
      ref={ref}
      aria-labelledby={id}
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
    >
      <h2 id={id}>{title}</h2>
      {children}
    </dialog>
  );
}

export function Confirm(props: {
  title: string;
  action: string;
  danger?: boolean;
  children: ReactNode;
  onConfirm: () => void;
  onClose: () => void;
}) {
  return (
    <Dialog title={props.title} onClose={props.onClose}>
      <p>{props.children}</p>
      <div className="dialog-actions">
        <button className="button" data-initial-focus onClick={props.onClose}>
          Cancelar
        </button>
        <button
          className={props.danger ? "button danger solid" : "button primary"}
          onClick={() => {
            props.onClose();
            props.onConfirm();
          }}
        >
          {props.action}
        </button>
      </div>
    </Dialog>
  );
}

export function NameDialog(props: {
  title: string;
  action: string;
  initial: string;
  problem: (name: string) => string | null;
  onSubmit: (name: string) => Promise<string | null>;
  onClose: () => void;
}) {
  const [name, setName] = useState(props.initial);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const help = useId();

  useEffect(() => {
    // Select "foto" in "foto.jpg": the extension rarely changes.
    const dot = props.initial.lastIndexOf(".");
    input.current!.focus();
    input.current!.setSelectionRange(0, dot > 0 ? dot : props.initial.length);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    const wrong = props.problem(name);
    if (wrong) return setError(wrong);
    setSaving(true);
    const failed = await props.onSubmit(name);
    setSaving(false);
    if (failed) setError(failed);
    else props.onClose();
  };

  return (
    <Dialog title={props.title} onClose={props.onClose}>
      <form onSubmit={submit}>
        <input
          ref={input}
          aria-label="Nome"
          aria-invalid={!!error}
          aria-describedby={help}
          value={name}
          spellCheck={false}
          autoComplete="off"
          onChange={(e) => {
            setName(e.target.value);
            setError(e.target.value ? props.problem(e.target.value) : null);
          }}
        />
        <p id={help} className="field-error" role="alert">
          {error}
        </p>
        <div className="dialog-actions">
          <button type="button" className="button" onClick={props.onClose}>
            Cancelar
          </button>
          <button type="submit" className="button primary" disabled={saving || !name || !!error}>
            {props.action}
          </button>
        </div>
      </form>
    </Dialog>
  );
}
