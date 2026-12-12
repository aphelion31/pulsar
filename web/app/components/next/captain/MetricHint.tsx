import { ChevronDown, Info } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { t } from "~/lib/i18n";

const POINTER_REST_DELAY_MS = 220;

export function MetricHint({
  label,
  description,
  note = "",
}: {
  label: string;
  description: string;
  note?: string;
}) {
  const [hoverOpen, setHoverOpen] = useState(false);
  const [pinned, setPinned] = useState(false);
  const [pointerRested, setPointerRested] = useState(false);
  const wrapRef = useRef<HTMLSpanElement>(null);
  const restTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  const isOpen = hoverOpen || pinned;
  const noteOpen = pinned || pointerRested;

  useEffect(() => {
    if (!pinned) return;
    const onDocDown = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setPinned(false);
        setHoverOpen(false);
        setPointerRested(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setPinned(false);
        setHoverOpen(false);
        setPointerRested(false);
      }
    };
    document.addEventListener("mousedown", onDocDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDocDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [pinned]);

  function clearTimer() {
    if (restTimer.current) {
      clearTimeout(restTimer.current);
      restTimer.current = null;
    }
  }

  function schedulePointerRest() {
    if (!note || pointerRested || pinned) return;
    clearTimer();
    restTimer.current = setTimeout(() => {
      setPointerRested(true);
    }, POINTER_REST_DELAY_MS);
  }

  return (
    <span
      ref={wrapRef}
      className="relative inline-flex items-center"
      onClick={(e) => e.stopPropagation()}
      onMouseEnter={() => setHoverOpen(true)}
      onMouseLeave={() => {
        clearTimer();
        setHoverOpen(false);
        if (!pinned) setPointerRested(false);
      }}
    >
      <button
        type="button"
        aria-label={label}
        aria-expanded={isOpen}
        onClick={() => setPinned((v) => !v)}
        className={`inline-flex items-center justify-center rounded p-0.5 transition-colors ${
          isOpen ? "text-n-slate-12" : "text-n-slate-8 hover:text-n-slate-12"
        }`}
      >
        <Info className="size-3.5" />
      </button>

      {isOpen && (
        <div
          role="tooltip"
          onMouseEnter={schedulePointerRest}
          onMouseMove={schedulePointerRest}
          onClick={() => setPinned(true)}
          className="absolute left-0 top-full z-50 mt-1.5 w-72 rounded-xl border border-n-weak bg-n-solid-1 pb-3 text-left shadow-xl"
        >
          <p className="m-0 px-3.5 pt-3 text-xs leading-5 text-n-slate-11">{description}</p>
          {note && (
            <>
              <div
                className={`flex items-center gap-1 px-3.5 pt-2.5 text-xs font-medium leading-5 text-n-slate-12 ${
                  noteOpen ? "" : "cursor-pointer"
                }`}
              >
                <span>{t("CAPTAIN.OVERVIEW.HINT_DETAILS_LABEL")}</span>
                <ChevronDown
                  className={`size-3.5 shrink-0 text-n-slate-9 transition-transform duration-200 ${
                    noteOpen ? "rotate-0" : "-rotate-90"
                  }`}
                />
              </div>
              {noteOpen && (
                <p className="m-0 px-3.5 pt-1 text-xs leading-5 text-n-slate-10">{note}</p>
              )}
            </>
          )}
        </div>
      )}
    </span>
  );
}
