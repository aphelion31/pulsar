import { useState, useEffect, useCallback, useRef } from "react";
import Button from "~/components/next/Button";
import TextArea from "~/components/next/TextArea";
import Spinner from "~/components/next/Spinner";
import Avatar from "~/components/next/Avatar";
import { api, acct } from "~/lib/api";
import { timeAgo } from "~/lib/format";
import { t } from "~/lib/i18n";

export type NoteItem = {
  id: number;
  content: string;
  account_id: number;
  contact_id: number;
  created_at: number;
  updated_at: number;
  user?: {
    id: number;
    name: string;
    email: string;
    avatar_url?: string;
  };
};

type Props = {
  accountId: number;
  contactId: number;
  currentUserId?: number;
};

type NotesPage = {
  payload: NoteItem[];
  meta: { page: number; total_pages: number };
};

export default function ContactNotes({
  accountId,
  contactId,
  currentUserId,
}: Props) {
  const [notes, setNotes] = useState<NoteItem[]>([]);
  const [content, setContent] = useState("");
  const [isLoading, setIsLoading] = useState(true);
  const [isSubmitting, setIsSubmitting] = useState(false);
  const [deletingId, setDeletingId] = useState<number | null>(null);
  const [error, setError] = useState("");
  const [page, setPage] = useState(1);
  const [totalPages, setTotalPages] = useState(1);
  const [isLoadingMore, setIsLoadingMore] = useState(false);
  const [loadMoreFailed, setLoadMoreFailed] = useState(false);
  const loadingPage = useRef(false);
  const loadMoreTarget = useRef<HTMLDivElement>(null);

  const base = `${acct(accountId)}/contacts/${contactId}/notes`;

  const fetchNotes = useCallback(async () => {
    setIsLoading(true);
    setLoadMoreFailed(false);
    try {
      const res = await api<NotesPage>(`${base}?page=1`);
      setNotes(res.payload);
      setPage(res.meta.page);
      setTotalPages(res.meta.total_pages);
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : "Failed to load notes");
    } finally {
      setIsLoading(false);
    }
  }, [base]);

  useEffect(() => {
    fetchNotes();
  }, [fetchNotes]);

  const busy = isLoading || isSubmitting || deletingId !== null;
  const loadMore = useCallback(async () => {
    if (busy || loadingPage.current || page >= totalPages) return;
    loadingPage.current = true;
    setIsLoadingMore(true);
    setLoadMoreFailed(false);
    try {
      const res = await api<NotesPage>(`${base}?page=${page + 1}`);
      setNotes((prev) => {
        const seen = new Set(prev.map(({ id }) => id));
        return [...prev, ...res.payload.filter(({ id }) => !seen.has(id))];
      });
      setPage(res.meta.page);
      setTotalPages(res.meta.total_pages);
    } catch {
      setLoadMoreFailed(true);
    } finally {
      loadingPage.current = false;
      setIsLoadingMore(false);
    }
  }, [base, busy, page, totalPages]);

  useEffect(() => {
    const target = loadMoreTarget.current;
    if (!target || busy || loadMoreFailed || isLoadingMore) return;
    const observer = new IntersectionObserver(([entry]) => {
      if (entry?.isIntersecting) void loadMore();
    }, { rootMargin: "100px 0px" });
    observer.observe(target);
    return () => observer.disconnect();
  }, [busy, loadMoreFailed, isLoadingMore, loadMore]);

  const handleAddNote = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!content.trim() || busy || loadingPage.current) return;

    setIsSubmitting(true);
    setError("");
    try {
      await api(base, {
        method: "POST",
        json: { content: content.trim() },
      });
      setContent("");
      await fetchNotes();
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : "Failed to save note");
    } finally {
      setIsSubmitting(false);
    }
  };

  const handleDeleteNote = async (noteId: number) => {
    if (busy || loadingPage.current) return;
    setDeletingId(noteId);
    try {
      await api(`${base}/${noteId}`, { method: "DELETE" });
      setNotes((prev) => prev.filter((n) => n.id !== noteId));
      // Deleting shifts later offsets. Restart before loading another page.
      await fetchNotes();
    } catch (err: unknown) {
      alert(err instanceof Error ? err.message : "Failed to delete note");
    } finally {
      setDeletingId(null);
    }
  };

  return (
    <div className="flex flex-col gap-6 px-6">
      <form onSubmit={handleAddNote} className="flex flex-col gap-2">
        <TextArea
          placeholder={t("CONTACTS_LAYOUT.SIDEBAR.NOTES.PLACEHOLDER")}
          modelValue={content}
          onModelValueChange={(v) => setContent(v)}
          autoHeight
          maxHeight="8rem"
        />
        <div className="flex justify-end">
          <Button
            type="submit"
            size="sm"
            color="blue"
            variant="solid"
            label={t("CONTACTS_LAYOUT.SIDEBAR.NOTES.SAVE")}
            isLoading={isSubmitting}
            disabled={busy || isLoadingMore || !content.trim()}
          />
        </div>
      </form>

      {error && (
        <div className="rounded-lg bg-n-ruby-9/10 border border-n-ruby-8/30 p-3 text-xs text-n-ruby-11">
          {error}
        </div>
      )}

      {isLoading ? (
        <div className="flex items-center justify-center py-8 text-n-slate-11">
          <Spinner size={24} />
        </div>
      ) : notes.length === 0 ? (
        <p className="py-8 text-sm text-center text-n-slate-11">
          {t("CONTACTS_LAYOUT.SIDEBAR.NOTES.EMPTY_STATE")}
        </p>
      ) : (
        <div className="flex flex-col gap-3">
          {notes.map((note) => {
            const author =
              note.user?.id === currentUserId
                ? t("CONTACTS_LAYOUT.SIDEBAR.NOTES.YOU")
                : note.user?.name || "Agent";
            return (
              <div
                key={note.id}
                className="flex flex-col gap-2 rounded-xl border border-n-weak bg-n-surface-1 p-3.5 shadow-2xs"
              >
                <div className="flex items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <Avatar
                      name={note.user?.name || author}
                      size={20}
                      hideOfflineStatus
                    />
                    <span className="text-xs font-medium text-n-slate-12">
                      {author}
                    </span>
                    <span className="text-xs text-n-slate-10">
                      {timeAgo(note.created_at)}
                    </span>
                  </div>
                  <Button
                    icon="i-lucide-trash"
                    variant="ghost"
                    color="slate"
                    size="xs"
                    className="p-1 hover:text-n-ruby-11"
                    isLoading={deletingId === note.id}
                    disabled={busy || isLoadingMore}
                    onClick={() => handleDeleteNote(note.id)}
                    aria-label="Delete note"
                  />
                </div>
                <p className="text-sm whitespace-pre-wrap text-n-slate-11">
                  {note.content}
                </p>
              </div>
            );
          })}
          {isLoadingMore ? (
            <div className="flex justify-center py-4" role="status" aria-label="Loading more notes">
              <Spinner size={20} />
            </div>
          ) : page < totalPages ? (
            <div ref={loadMoreFailed ? undefined : loadMoreTarget} className="flex justify-center">
              <Button type="button" size="sm" color="slate" variant="faded"
                label={t("CONTACTS_LAYOUT.LOAD_MORE")} disabled={busy} onClick={loadMore} />
            </div>
          ) : null}
        </div>
      )}
    </div>
  );
}
