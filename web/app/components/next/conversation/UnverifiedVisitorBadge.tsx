import { ShieldAlert } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { t } from "~/lib/i18n";

export function UnverifiedVisitorBadge({ isUnverified }: { isUnverified: boolean }) {
  const [hoverOpen, setHoverOpen] = useState(false);
  const [pinned, setPinned] = useState(false);
  const wrapRef = useRef<HTMLSpanElement>(null);
  const open = hoverOpen || pinned;

  useEffect(() => {
    if (!pinned) return;
    const onDocDown = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setPinned(false);
        setHoverOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setPinned(false);
        setHoverOpen(false);
      }
    };
    document.addEventListener("mousedown", onDocDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDocDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [pinned]);

  if (!isUnverified) return null;

  return (
    <span
      ref={wrapRef}
      className="relative inline-flex shrink-0 items-center"
      onMouseEnter={() => setHoverOpen(true)}
      onMouseLeave={() => setHoverOpen(false)}
    >
      <button
        type="button"
        onClick={(e) => {
          e.stopPropagation();
          setPinned((prev) => !prev);
        }}
        onFocus={() => setHoverOpen(true)}
        onBlur={() => {
          if (!pinned) setHoverOpen(false);
        }}
        aria-expanded={open}
        aria-label={t("CONVERSATION.UNVERIFIED_VISITOR.TITLE")}
        className="inline-flex items-center gap-1 rounded-full bg-n-amber-3 px-2 py-0.5 text-[11px] font-medium text-n-amber-11"
      >
        <ShieldAlert className="size-3 shrink-0" />
        <span>{t("CONVERSATION.UNVERIFIED_VISITOR.BADGE")}</span>
      </button>

      {open && (
        <div
          role="tooltip"
          onClick={() => setPinned(true)}
          className="absolute left-0 top-full z-50 mt-1.5 w-72 rounded-xl border border-n-weak bg-n-solid-1 p-3 text-left shadow-xl transition duration-150"
        >
          <p className="text-xs font-semibold text-n-slate-12">
            {t("CONVERSATION.UNVERIFIED_VISITOR.TITLE")}
          </p>
          <p className="mt-1 text-xs leading-relaxed text-n-slate-11">
            {t("CONVERSATION.UNVERIFIED_VISITOR.DESCRIPTION")}
          </p>
          <p className="mt-1.5 text-xs font-medium leading-relaxed text-n-amber-11">
            {t("CONVERSATION.UNVERIFIED_VISITOR.ADVICE")}
          </p>
        </div>
      )}
    </span>
  );
}
