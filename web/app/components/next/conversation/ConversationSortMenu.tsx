import { ArrowUpDown, Check } from "lucide-react";
import { useRef, useState } from "react";
import { conversationSortSections, conversationStatuses } from "~/lib/conversationFilters";

type Filters = { status: string; order_by: string };

export function ConversationSortMenu({ filters, lastMessage, onChange }: {
  filters: Filters;
  lastMessage: boolean;
  onChange: (filters: Filters) => void;
}) {
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const close = () => { setOpen(false); trigger.current?.focus(); };
  return (
    <div className="relative" onBlur={(event) => {
      if (!event.currentTarget.contains(event.relatedTarget)) setOpen(false);
    }} onKeyDown={(event) => {
      if (open && event.key === "Escape") { event.stopPropagation(); close(); }
    }}>
      <button ref={trigger} type="button" aria-label="Sort conversations" aria-expanded={open}
        className="grid size-8 place-items-center rounded-lg border border-n-weak text-n-slate-12 hover:bg-n-alpha-2"
        onClick={() => setOpen(!open)}>
        <ArrowUpDown className="size-4" />
      </button>
      {open && (
        <div className="absolute right-0 top-full z-40 mt-1 max-h-[min(24rem,60dvh)] w-64 overflow-auto rounded-xl border border-n-weak bg-n-solid-1 p-2 text-xs shadow-lg">
          <label className="mb-1 flex items-center justify-between gap-2 px-2 py-1 text-n-slate-11">
            Status
            <select value={filters.status} className="rounded-md border border-n-weak bg-n-solid-1 p-1 capitalize text-n-slate-12"
              onChange={(event) => onChange({ ...filters, status: event.target.value })}>
              {conversationStatuses.map((status) => <option key={status} value={status}>{status}</option>)}
            </select>
          </label>
          {conversationSortSections(lastMessage).map(({ title, options }) => (
            <div key={title} role="group" aria-label={title} className="border-t border-n-weak py-1">
              <p className="px-2 py-1 font-medium text-n-slate-11">{title}</p>
              {options.map(([value, label]) => (
                <button key={value} type="button" aria-label={`${title}: ${label}`} aria-pressed={filters.order_by === value}
                  className="flex w-full items-center justify-between gap-2 rounded-md px-2 py-1.5 text-left hover:bg-n-alpha-2 aria-pressed:bg-n-alpha-2"
                  onClick={() => { onChange({ ...filters, order_by: value }); close(); }}>
                  {label}{filters.order_by === value && <Check aria-hidden="true" className="size-4 text-n-blue-11" />}
                </button>
              ))}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
