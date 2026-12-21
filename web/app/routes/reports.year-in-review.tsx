import { ArrowLeft, Bot, Copy, Download } from "lucide-react";
import { useEffect, useState } from "react";
import { Link, useOutletContext } from "react-router";
import Button from "~/components/next/Button";
import { REVIEW_YEAR, reviewStats, storedReview } from "~/lib/yearInReview";
import type { ShellCtx } from "./shell";

const themes = ["bg-n-violet-3", "bg-n-teal-3", "bg-n-amber-3", "bg-n-blue-3"];

function ShareCard({ stats }: { stats: ReturnType<typeof reviewStats> }) {
  const [message, setMessage] = useState("");
  async function share(copy: boolean) {
    setMessage("");
    try {
      const canvas = document.createElement("canvas");
      canvas.width = 1120;
      canvas.height = 160 + stats.length * 66;
      const ctx = canvas.getContext("2d");
      if (!ctx) throw new Error("Canvas unavailable");
      ctx.fillStyle = "#efe7ff";
      ctx.fillRect(0, 0, canvas.width, canvas.height);
      ctx.fillStyle = "#241348";
      ctx.font = "bold 54px system-ui";
      ctx.fillText(`Your ${REVIEW_YEAR}, wrapped`, 60, 100);
      ctx.font = "32px system-ui";
      stats.forEach(({ label, value }, i) => {
        const y = 176 + i * 66;
        ctx.textAlign = "left";
        ctx.fillText(label, 60, y);
        ctx.textAlign = "right";
        ctx.fillText(value, 1060, y);
      });
      const blob = await new Promise<Blob>((resolve, reject) => canvas.toBlob((png) => png ? resolve(png) : reject(new Error("PNG unavailable"))));
      if (copy) {
        await navigator.clipboard.write([new ClipboardItem({ "image/png": blob })]);
        setMessage("Image copied");
      } else {
        const url = URL.createObjectURL(blob);
        const link = document.createElement("a");
        link.href = url;
        link.download = `pulsar-wrapped-${REVIEW_YEAR}.png`;
        link.click();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
        setMessage("Image downloaded");
      }
    } catch {
      setMessage(copy ? "Could not copy the image. Try downloading it instead." : "Could not download the image.");
    }
  }
  return <>
    <dl className="grid gap-3 sm:grid-cols-2">
      {stats.map((stat) => <div key={stat.id} className="rounded-xl border border-n-weak bg-n-solid-1 p-4"><dt className="text-sm text-n-slate-11">{stat.label}</dt><dd className="text-2xl font-semibold">{stat.value}</dd></div>)}
    </dl>
    <div className="flex flex-wrap items-center gap-2">
      <Button sm outline slate onClick={() => void share(false)}><Download size={16} /> Download image</Button>
      <Button sm outline slate onClick={() => void share(true)}><Copy size={16} /> Copy image</Button>
      <p role="status" className="text-sm">{message}</p>
    </div>
  </>;
}

export default function YearInReviewReport() {
  const { me, accountId } = useOutletContext<ShellCtx>();
  return <Wrapped key={accountId} me={me} accountId={accountId} />;
}

function Wrapped({ me, accountId }: Pick<ShellCtx, "me" | "accountId">) {
  const data = storedReview(me.ui_settings, accountId);
  const stats = data ? reviewStats(data) : [];
  const slides = [
    { id: "intro", label: me.available_name ? `Look back, ${me.available_name}` : "Look back on your year", value: `${REVIEW_YEAR}` },
    ...stats,
    { id: "summary", label: "Your year at a glance", value: "Wrapped" },
  ];
  const [index, setIndex] = useState(0);
  const last = slides.length - 1;
  const current = slides[Math.min(index, last)];
  useEffect(() => {
    if (!data) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
      if ((event.target as HTMLElement | null)?.closest("input,textarea,select,[contenteditable=true]")) return;
      if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
        event.preventDefault();
        setIndex((i) => Math.max(0, Math.min(last, i + (event.key === "ArrowRight" ? 1 : -1))));
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [data, last]);

  return <div className="h-full overflow-auto bg-n-background p-6 text-n-slate-12">
    <div className="mx-auto max-w-3xl space-y-5">
      <header className="flex items-center gap-3">
        <Link to={`/accounts/${accountId}/dashboard`} aria-label="Back to dashboard" className="rounded-lg p-2 hover:bg-n-alpha-1 focus-visible:outline"><ArrowLeft size={18} /></Link>
        <h1 className="font-inter-display text-xl font-semibold">Your {REVIEW_YEAR}, wrapped</h1>
      </header>
      {!data ? <p>No prebuilt review is available for this account.</p> : <>
        <div aria-live="polite" className={`flex min-h-64 flex-wrap items-center justify-center gap-5 rounded-2xl p-6 sm:p-10 ${themes[current.id === "summary" ? 0 : index % themes.length]}`}>
          <Bot aria-hidden className="size-16 shrink-0 text-n-slate-12 sm:size-24" strokeWidth={1.25} />
          <div className="min-w-0 rounded-2xl rounded-bl-sm bg-n-solid-1 p-5 sm:p-7">
            <p className="text-sm font-medium text-n-slate-11">{current.label}</p>
            <h2 className="break-words font-inter-display text-4xl font-bold sm:text-5xl">{current.value}</h2>
            {"detail" in current && current.detail && <p className="mt-2 text-sm">{current.detail}</p>}
          </div>
        </div>
        <nav aria-label="Wrapped slides" className="flex flex-wrap items-center justify-between gap-3">
          <Button sm outline slate disabled={index === 0} onClick={() => setIndex((i) => Math.max(0, i - 1))}>Previous</Button>
          <div className="flex flex-wrap">
            {slides.map((slide, i) => <button key={slide.id} type="button" aria-label={slide.label} aria-current={index === i ? "step" : undefined} onClick={() => setIndex(i)} className="rounded-lg px-1.5 py-3 focus-visible:outline"><span className={`block h-1.5 w-3 rounded-full ${i === index ? "bg-n-brand" : "bg-n-slate-7"}`} /></button>)}
          </div>
          <Button sm solid blue disabled={index >= last} onClick={() => setIndex((i) => Math.min(last, i + 1))}>Next</Button>
        </nav>
        {current.id === "summary" && <ShareCard stats={stats} />}
      </>}
    </div>
  </div>;
}
