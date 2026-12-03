import { useEffect, useRef, type ReactNode } from "react";
import { X } from "lucide-react";

interface LightDismissDialogProps {
  open: boolean;
  title: string;
  description?: string;
  onClose: () => void;
  children: ReactNode;
}

export function LightDismissDialog({
  open,
  title,
  description,
  onClose,
  children,
}: LightDismissDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (open && !dialog.open) {
      dialog.showModal();
    } else if (!open && dialog.open) {
      dialog.close();
    }
  }, [open]);

  // Fallback light-dismiss for browsers without native <dialog closedby="any"> (e.g. Safari).
  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog || "closedBy" in HTMLDialogElement.prototype) return;
    const onClick = (event: MouseEvent) => {
      if (event.target !== dialog) return;
      const rect = dialog.getBoundingClientRect();
      const inside =
        rect.top <= event.clientY &&
        event.clientY <= rect.top + rect.height &&
        rect.left <= event.clientX &&
        event.clientX <= rect.left + rect.width;
      if (!inside) dialog.close();
    };
    dialog.addEventListener("click", onClick);
    return () => dialog.removeEventListener("click", onClick);
  }, []);

  return (
    <dialog
      ref={dialogRef}
      {...({ closedby: "any" } as Record<string, string>)}
      aria-label={title}
      onClose={onClose}
      className="lm-dialog"
    >
      <div className="flex items-start justify-between gap-4 border-b border-[var(--lm-border)] px-5 py-4">
        <div className="min-w-0">
          <h2 className="text-[15px] font-semibold text-[var(--lm-text)]">{title}</h2>
          {description && (
            <p className="mt-0.5 text-[12px] text-[var(--lm-text-2)]">{description}</p>
          )}
        </div>
        <button
          type="button"
          onClick={() => dialogRef.current?.close()}
          aria-label="关闭弹窗"
          className="lm-press inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--lm-text-2)] hover:bg-[var(--lm-surface-2)] hover:text-[var(--lm-text)]"
        >
          <X size={15} aria-hidden="true" />
        </button>
      </div>
      <div className="p-5">{children}</div>
    </dialog>
  );
}
