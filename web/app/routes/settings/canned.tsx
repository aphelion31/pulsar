import { Paperclip, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useOutletContext } from "react-router";
import Button from "~/components/next/Button";
import { RichTextEditor } from "~/components/next/RichTextEditor";
import { acct, api, type Canned, type CannedFile } from "~/lib/api";
import { CANNED_VISIBILITY } from "~/lib/cannedResponseHelper";
import { bytes } from "~/lib/format";
import { t } from "~/lib/i18n";
import { renderSafeMarkdown } from "~/lib/markdown";
import type { ShellCtx } from "../shell";

const MAX_CANNED_FILES = 15;

export default function CannedSettings() {
  const { accountId } = useOutletContext<ShellCtx>();
  const base = `${acct(accountId)}/canned_responses`;
  const [items, setItems] = useState<Canned[]>([]);
  const [loading, setLoading] = useState(true);
  const [search, setSearch] = useState("");
  const [activeTab, setActiveTab] = useState<"personal" | "shared" | "all">("all");
  const [descending, setDescending] = useState(false);
  const [mode, setMode] = useState<"add" | "edit" | "delete" | null>(null);
  const [selected, setSelected] = useState<Canned | null>(null);
  const [code, setCode] = useState("");
  const [content, setContent] = useState("");
  const [visibility, setVisibility] = useState<"personal" | "shared">(CANNED_VISIBILITY.PERSONAL);
  const [attachedFiles, setAttachedFiles] = useState<CannedFile[]>([]);
  const [uploading, setUploading] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const fileInputRef = useRef<HTMLInputElement>(null);

  async function load() {
    const data = await api<Canned[] | { payload: Canned[] }>(base);
    setItems(Array.isArray(data) ? data : data.payload);
  }
  useEffect(() => {
    setLoading(true);
    load()
      .catch((e) => setError(e instanceof Error ? e.message : String(e)))
      .finally(() => setLoading(false));
  }, [base]);

  function open(item?: Canned) {
    setSelected(item ?? null);
    setCode(item?.short_code ?? "");
    setContent(item?.content ?? "");
    setVisibility(
      item
        ? (item.visibility ?? CANNED_VISIBILITY.SHARED)
        : activeTab === CANNED_VISIBILITY.SHARED
          ? CANNED_VISIBILITY.SHARED
          : CANNED_VISIBILITY.PERSONAL
    );
    setAttachedFiles(item?.files ?? []);
    setError("");
    setMode(item ? "edit" : "add");
  }

  async function handleFileSelect(list: FileList | null) {
    if (!list?.length) return;
    const incoming = Array.from(list);
    if (attachedFiles.length + incoming.length > MAX_CANNED_FILES) {
      setError(`You can attach up to ${MAX_CANNED_FILES} files.`);
      return;
    }
    setUploading(true);
    setError("");
    try {
      const uploaded: CannedFile[] = [];
      for (const file of incoming) {
        const fd = new FormData();
        fd.append("attachment", file);
        const res = await api<{ file_url: string; blob_id: string }>(`${acct(accountId)}/upload`, {
          method: "POST",
          body: fd,
        });
        uploaded.push({
          signed_id: res.blob_id,
          filename: file.name,
          content_type: file.type || "application/octet-stream",
          byte_size: file.size,
          file_url: res.file_url,
        });
      }
      setAttachedFiles((prev) => [...prev, ...uploaded]);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to upload attachment");
    } finally {
      setUploading(false);
      if (fileInputRef.current) fileInputRef.current.value = "";
    }
  }

  async function save(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError("");
    try {
      await api(mode === "add" ? base : `${base}/${selected!.id}`, {
        method: mode === "add" ? "POST" : "PATCH",
        json: {
          short_code: code,
          content,
          visibility,
          files: attachedFiles.map((f) => f.signed_id),
        },
      });
      await load();
      setMode(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : t("CANNED_MGMT.ADD.API.ERROR_MESSAGE"));
    } finally {
      setBusy(false);
    }
  }

  async function remove() {
    if (!selected) return;
    setBusy(true);
    setError("");
    try {
      await api(`${base}/${selected.id}`, { method: "DELETE" });
      await load();
      setMode(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : t("CANNED_MGMT.DELETE.API.ERROR_MESSAGE"));
    } finally {
      setBusy(false);
    }
  }

  const personalItems = items.filter((item) => item.visibility === CANNED_VISIBILITY.PERSONAL);
  const sharedItems = items.filter((item) => item.visibility !== CANNED_VISIBILITY.PERSONAL);
  const tabItems =
    activeTab === CANNED_VISIBILITY.PERSONAL
      ? personalItems
      : activeTab === CANNED_VISIBILITY.SHARED
        ? sharedItems
        : items;
  const filtered = tabItems
    .filter((item) => `${item.short_code} ${item.content}`.toLowerCase().includes(search.trim().toLowerCase()))
    .sort((a, b) => (descending ? -1 : 1) * a.short_code.localeCompare(b.short_code));
  const emptyTabMessage =
    activeTab === CANNED_VISIBILITY.PERSONAL
      ? t("CANNED_MGMT.LIST.NO_PERSONAL")
      : activeTab === CANNED_VISIBILITY.SHARED
        ? t("CANNED_MGMT.LIST.NO_SHARED")
        : t("CANNED_MGMT.LIST.404");
  const section = mode === "edit" ? "EDIT" : "ADD";

  return (
    <section className="flex-1 overflow-auto p-8 text-n-slate-12">
      <header className="mb-6 flex flex-wrap justify-between gap-4">
        <div>
          <h1 className="text-xl font-medium">{t("CANNED_MGMT.HEADER")}</h1>
          <p className="mt-2 text-sm text-n-slate-11">{t("CANNED_MGMT.DESCRIPTION")}</p>
          <a
            className="text-sm text-n-blue-11"
            href="https://www.chatwoot.com/hc/user-guide/articles/1677693051-how-to-use-canned-responses"
            target="_blank"
            rel="noreferrer"
          >
            {t("CANNED_MGMT.LEARN_MORE")}
          </a>
        </div>
        <Button sm label={t("CANNED_MGMT.HEADER_BTN_TXT")} onClick={() => open()} />
      </header>
      <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
        <div role="tablist" className="inline-flex rounded-lg border border-n-weak bg-n-solid-1 p-1 text-xs">
          {(
            [
              { key: "personal", label: t("CANNED_MGMT.TABS.PERSONAL"), count: personalItems.length },
              { key: "shared", label: t("CANNED_MGMT.TABS.SHARED"), count: sharedItems.length },
              { key: "all", label: t("CANNED_MGMT.TABS.ALL"), count: items.length },
            ] as const
          ).map((tab) => (
            <button
              key={tab.key}
              type="button"
              role="tab"
              aria-selected={activeTab === tab.key}
              onClick={() => setActiveTab(tab.key)}
              className={`inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 font-medium transition-colors ${
                activeTab === tab.key
                  ? "bg-n-background text-n-slate-12 shadow-xs"
                  : "text-n-slate-11 hover:text-n-slate-12"
              }`}
            >
              <span>{tab.label}</span>
              <span className="rounded bg-n-alpha-2 px-1.5 py-0.5 text-[11px]">{tab.count}</span>
            </button>
          ))}
        </div>
        <input
          aria-label={t("CANNED_MGMT.SEARCH_PLACEHOLDER")}
          placeholder={t("CANNED_MGMT.SEARCH_PLACEHOLDER")}
          value={search}
          onChange={(e) => setSearch(e.target.value)}
          className="rounded-lg border border-n-weak bg-n-background px-3 py-2 text-sm"
        />
      </div>
      {error && !mode && (
        <p role="alert" className="text-n-ruby-11">
          {error}
        </p>
      )}
      {loading ? (
        <p>{t("CANNED_MGMT.LOADING")}</p>
      ) : !tabItems.length ? (
        <p>{emptyTabMessage}</p>
      ) : (
        <table className="w-full text-left text-sm">
          <thead>
            <tr className="border-b border-n-weak text-n-slate-11">
              <th className="p-3 font-medium">
                <button onClick={() => setDescending(!descending)}>
                  {t("CANNED_MGMT.LIST.TABLE_HEADER.SHORT_CODE")} {descending ? "↓" : "↑"}
                </button>
              </th>
              <th className="p-3 text-right font-medium">{t("CANNED_MGMT.LIST.TABLE_HEADER.ACTIONS")}</th>
            </tr>
          </thead>
          <tbody>
            {filtered.map((item) => (
              <tr className="border-b border-n-weak" key={item.id}>
                <td className="p-3">
                  <div className="flex items-center gap-2">
                    <strong className="font-medium">{item.short_code}</strong>
                    <span
                      className={`inline-flex items-center rounded px-1.5 py-0.5 text-[11px] font-medium ${
                        item.visibility === CANNED_VISIBILITY.PERSONAL
                          ? "bg-n-blue-3 text-n-blue-11"
                          : "bg-n-alpha-2 text-n-slate-11"
                      }`}
                    >
                      {item.visibility === CANNED_VISIBILITY.PERSONAL
                        ? t("CANNED_MGMT.VISIBILITY.PERSONAL.BADGE")
                        : t("CANNED_MGMT.VISIBILITY.SHARED.BADGE")}
                    </span>
                    {(item.files?.length ?? 0) > 0 && (
                      <span className="inline-flex items-center gap-1 rounded bg-n-alpha-2 px-1.5 py-0.5 text-xs text-n-slate-11">
                        <Paperclip className="size-3" />
                        {item.files!.length}
                      </span>
                    )}
                  </div>
                  <p className="mt-2 line-clamp-5 text-n-slate-11">{item.content}</p>
                </td>
                <td className="p-3">
                  <div className="flex justify-end gap-3">
                    <Button
                      sm
                      slate
                      ghost
                      icon="pencil"
                      aria-label={t("CANNED_MGMT.EDIT.BUTTON_TEXT")}
                      onClick={() => open(item)}
                    />
                    <Button
                      sm
                      slate
                      ghost
                      icon="trash-2"
                      aria-label={t("CANNED_MGMT.DELETE.BUTTON_TEXT")}
                      onClick={() => {
                        setSelected(item);
                        setError("");
                        setMode("delete");
                      }}
                    />
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {!!tabItems.length && !filtered.length && <p>{t("CANNED_MGMT.NO_RESULTS")}</p>}
      {mode && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4">
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby="canned-title"
            className={`w-full rounded-xl bg-n-background p-6 shadow-xl ${mode === "delete" ? "max-w-lg" : "max-w-4xl max-h-[90vh] overflow-y-auto"}`}
          >
            <h2 id="canned-title" className="text-lg font-medium">
              {mode === "delete"
                ? t("CANNED_MGMT.DELETE.CONFIRM.TITLE")
                : mode === "edit"
                  ? `${t("CANNED_MGMT.EDIT.TITLE")} - ${selected?.short_code}`
                  : t("CANNED_MGMT.ADD.TITLE")}
            </h2>
            {mode === "delete" ? (
              <>
                <p className="my-4">
                  {t("CANNED_MGMT.DELETE.CONFIRM.MESSAGE")} {selected?.short_code}?
                </p>
                {error && (
                  <p role="alert" className="text-n-ruby-11">
                    {error}
                  </p>
                )}
                <div className="flex justify-end gap-2">
                  <Button
                    slate
                    faded
                    label={`${t("CANNED_MGMT.DELETE.CONFIRM.NO")} ${selected?.short_code}`}
                    onClick={() => setMode(null)}
                  />
                  <Button
                    ruby
                    disabled={busy}
                    label={`${t("CANNED_MGMT.DELETE.CONFIRM.YES")} ${selected?.short_code}`}
                    onClick={remove}
                  />
                </div>
              </>
            ) : (
              <form onSubmit={save} className="mt-4 grid gap-4">
                {mode === "add" && <p className="text-sm text-n-slate-11">{t("CANNED_MGMT.ADD.DESC")}</p>}
                <div className="grid gap-4 md:grid-cols-2">
                  <div className="grid gap-4">
                    <label className="grid gap-1 text-sm">
                      {t(`CANNED_MGMT.${section}.FORM.SHORT_CODE.LABEL`)}
                      <input
                        autoFocus
                        minLength={2}
                        required
                        value={code}
                        onChange={(e) => setCode(e.target.value)}
                        placeholder={t(`CANNED_MGMT.${section}.FORM.SHORT_CODE.PLACEHOLDER`)}
                        className="rounded-lg border border-n-weak bg-n-background px-3 py-2"
                      />
                    </label>
                    <div className="grid gap-1.5 text-sm">
                      <span id="canned-visibility-label">{t("CANNED_MGMT.VISIBILITY.LABEL")}</span>
                      <div
                        role="radiogroup"
                        aria-labelledby="canned-visibility-label"
                        className="grid grid-cols-2 gap-2"
                      >
                        {(
                          [
                            {
                              value: CANNED_VISIBILITY.PERSONAL,
                              label: t("CANNED_MGMT.VISIBILITY.PERSONAL.LABEL"),
                              description: t("CANNED_MGMT.VISIBILITY.PERSONAL.DESCRIPTION"),
                            },
                            {
                              value: CANNED_VISIBILITY.SHARED,
                              label: t("CANNED_MGMT.VISIBILITY.SHARED.LABEL"),
                              description: t("CANNED_MGMT.VISIBILITY.SHARED.DESCRIPTION"),
                            },
                          ] as const
                        ).map((opt) => (
                          <label key={opt.value} className="relative cursor-pointer">
                            <input
                              type="radio"
                              name="canned-visibility"
                              value={opt.value}
                              checked={visibility === opt.value}
                              onChange={() => setVisibility(opt.value)}
                              className="peer sr-only"
                            />
                            <span className="flex h-full flex-col gap-0.5 rounded-lg border border-n-weak px-3 py-2 text-left transition-colors peer-checked:border-n-brand peer-checked:bg-n-blue-2">
                              <span className="text-xs font-medium text-n-slate-12">{opt.label}</span>
                              <span className="text-[11px] leading-snug text-n-slate-11">{opt.description}</span>
                            </span>
                          </label>
                        ))}
                      </div>
                    </div>
                    <div className="grid gap-1 text-sm">
                      <span>{t(`CANNED_MGMT.${section}.FORM.CONTENT.LABEL`)}</span>
                      <RichTextEditor
                        value={content}
                        onChange={setContent}
                        defaultMode="visual"
                        allowSplit
                        rows={7}
                        minHeightClass="min-h-[160px]"
                        ariaLabel={t(`CANNED_MGMT.${section}.FORM.CONTENT.LABEL`)}
                        placeholder={t(`CANNED_MGMT.${section}.FORM.CONTENT.PLACEHOLDER`)}
                      />
                    </div>
                    <div className="space-y-2">
                      <div className="flex items-center justify-between">
                        <span className="text-sm font-medium">
                          Attachments ({attachedFiles.length}/{MAX_CANNED_FILES})
                        </span>
                        <input
                          ref={fileInputRef}
                          type="file"
                          multiple
                          hidden
                          onChange={(e) => void handleFileSelect(e.target.files)}
                        />
                        <Button
                          type="button"
                          sm
                          slate
                          outline
                          disabled={uploading || attachedFiles.length >= MAX_CANNED_FILES}
                          label={uploading ? "Uploading..." : "Attach files"}
                          onClick={() => fileInputRef.current?.click()}
                        />
                      </div>
                      {attachedFiles.length > 0 && (
                        <ul className="flex flex-wrap gap-2">
                          {attachedFiles.map((f) => (
                            <li
                              key={f.signed_id}
                              className="flex items-center gap-2 rounded-lg border border-n-weak bg-n-solid-2 px-2.5 py-1 text-xs"
                            >
                              <Paperclip className="size-3 text-n-slate-10" />
                              <span className="max-w-40 truncate">{f.filename}</span>
                              <span className="font-mono text-n-slate-10">{bytes(f.byte_size)}</span>
                              <button
                                type="button"
                                aria-label={`Remove ${f.filename}`}
                                onClick={() =>
                                  setAttachedFiles(attachedFiles.filter((x) => x.signed_id !== f.signed_id))
                                }
                                className="text-n-slate-10 hover:text-n-ruby-11"
                              >
                                <X className="size-3.5" />
                              </button>
                            </li>
                          ))}
                        </ul>
                      )}
                    </div>
                  </div>
                  <div className="flex flex-col rounded-xl border border-n-weak bg-n-solid-1 p-4">
                    <div className="mb-3 text-xs font-medium uppercase tracking-wider text-n-slate-10">
                      Customer Preview
                    </div>
                    <div className="flex-1 space-y-3 rounded-lg border border-n-weak bg-n-background p-3">
                      {content.trim() ? (
                        <div
                          className="prose prose-sm max-w-none text-sm text-n-slate-12"
                          dangerouslySetInnerHTML={{ __html: renderSafeMarkdown(content) }}
                        />
                      ) : (
                        <p className="text-xs text-n-slate-10">Message preview will appear here...</p>
                      )}
                      {attachedFiles.length > 0 && (
                        <div className="space-y-1.5 border-t border-n-weak pt-2">
                          {attachedFiles.map((f) =>
                            f.content_type?.startsWith("image/") ? (
                              <img
                                key={f.signed_id}
                                src={f.file_url}
                                alt={f.filename}
                                className="max-h-36 rounded border border-n-weak object-contain"
                              />
                            ) : (
                              <div
                                key={f.signed_id}
                                className="inline-flex items-center gap-1.5 rounded border border-n-weak bg-n-solid-2 px-2 py-1 text-xs"
                              >
                                <Paperclip className="size-3 text-n-slate-10" />
                                <span className="truncate">{f.filename}</span>
                              </div>
                            ),
                          )}
                        </div>
                      )}
                    </div>
                  </div>
                </div>
                {error && (
                  <p role="alert" className="text-n-ruby-11">
                    {error}
                  </p>
                )}
                <div className="flex justify-end gap-2">
                  <Button
                    type="button"
                    slate
                    faded
                    label={t(`CANNED_MGMT.${section}.CANCEL_BUTTON_TEXT`)}
                    onClick={() => setMode(null)}
                  />
                  <Button
                    type="submit"
                    disabled={busy || uploading || code.trim().length < 2 || !content.trim()}
                    label={t(`CANNED_MGMT.${section}.FORM.SUBMIT`)}
                  />
                </div>
              </form>
            )}
          </div>
        </div>
      )}
    </section>
  );
}
