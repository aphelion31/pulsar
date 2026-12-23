import { useState } from "react";
import Button from "~/components/next/Button";
import { t } from "~/lib/i18n";

export const hasAppSecret = (config?: Record<string, unknown>) => !!(config?.app_secret || config?.app_secret_configured);

/** Write-only: the saved secret is never put back into the page, only whether one exists. */
export function WhatsappAppSecret({ saved, busy, onSave }: { saved: boolean; busy: boolean; onSave: (secret: string) => Promise<void> }) {
  const [secret, setSecret] = useState("");
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void onSave(secret.trim()).then(() => setSecret(""));
      }}
      className="grid gap-2"
    >
      <label htmlFor="wa-app-secret" className="font-medium">
        {t("PULSAR_WHATSAPP.SECRET_TITLE")}
      </label>
      <p id="wa-app-secret-help" className="text-sm text-n-slate-11">
        {t("PULSAR_WHATSAPP.SECRET_HELP")}
      </p>
      <p className={`text-sm ${saved ? "text-n-slate-11" : "text-n-amber-11"}`}>{t(saved ? "PULSAR_WHATSAPP.SECRET_SET" : "PULSAR_WHATSAPP.SECRET_MISSING")}</p>
      <input
        id="wa-app-secret"
        aria-describedby="wa-app-secret-help"
        type="password"
        autoComplete="new-password"
        required
        value={secret}
        onChange={(e) => setSecret(e.target.value)}
        className="w-full rounded-lg border border-n-weak bg-n-background px-3 py-2 focus-visible:outline-2 focus-visible:outline-n-brand"
      />
      <div>
        <Button type="submit" disabled={busy || !secret.trim()} label={t("PULSAR_WHATSAPP.SECRET_SAVE")} />
      </div>
    </form>
  );
}
