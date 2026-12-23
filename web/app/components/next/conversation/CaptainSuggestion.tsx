import { useEffect, useState } from "react";
import { acct, api } from "~/lib/api";

/** Account-gated "Suggest" control for the Captain classifier. Key it by transcript so stale results drop. */
export function useCaptainClassifier(accountId: number) {
  const [enabled, setEnabled] = useState(false);
  useEffect(() => {
    let live = true;
    api<{ features?: Record<string, boolean> }>(acct(accountId))
      .then((a) => { if (live) setEnabled(a.features?.captain_classifier === true); })
      .catch(() => {});
    return () => { live = false; };
  }, [accountId]);
  return enabled;
}

export function CaptainSuggestion<T>({
  url,
  items,
  onPick,
}: {
  url: string;
  /** Turns the response into the choices still worth applying. */
  items: (data: T) => { value: string; label: string }[];
  onPick: (value: string) => void;
}) {
  const [data, setData] = useState<T | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  async function suggest() {
    setBusy(true);
    setError("");
    try {
      setData(await api<T>(url));
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not get suggestions");
    } finally {
      setBusy(false);
    }
  }

  const choices = data === null ? [] : items(data);
  return (
    <div className="mt-1.5 flex flex-wrap items-center gap-1.5 text-xs font-normal">
      <button type="button" disabled={busy} onClick={() => void suggest()} className="text-n-blue-11 hover:underline disabled:opacity-40">
        {busy ? "Suggesting" : "Suggest"}
      </button>
      {choices.map((c) => (
        <button
          key={c.value}
          type="button"
          onClick={() => onPick(c.value)}
          className="rounded-md border border-dashed border-n-blue-7 px-2 py-0.5 text-n-blue-11 hover:bg-n-alpha-1"
        >
          Apply {c.label}
        </button>
      ))}
      {data !== null && !busy && choices.length === 0 && <span className="text-n-slate-10">No suggestions</span>}
      {error && <span role="alert" className="text-n-ruby-11">{error}</span>}
    </div>
  );
}
