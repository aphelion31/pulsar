// Chatwoot-style ReplyBox: Reply / Private Note tabs, Markdown toolbar, "/" Canned, "@" Mentions, Emoji Picker, KB Article insert, Voice Recorder, Attachments, Captain AI.
import {
  BookOpen,
  FileText,
  Image as ImageIcon,
  LayoutTemplate,
  ListChecks,
  Maximize2,
  Mic,
  Minimize2,
  Paperclip,
  Send,
  Slash,
  Smile,
  Sparkles,
  Square,
  X,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import Avatar from "~/components/next/Avatar";
import { RichTextEditor } from "~/components/next/RichTextEditor";
import { acct, api, type Agent, type Canned, type CannedFile, type Conversation, type Inbox, type Message } from "~/lib/api";
import {
  adaptCannedResponse,
  CANNED_VISIBILITY,
  getCannedAttachments,
  groupCannedResponses,
  type AttachmentChannel,
  type CannedPreviewFile,
} from "~/lib/cannedResponseHelper";
import { bytes } from "~/lib/format";
import { t } from "~/lib/i18n";
import { renderSafeMarkdown } from "~/lib/markdown";
import {
  ReplyOptionsEditor,
  ReplyWindowBanner,
  TemplateSender,
  useReplyWindow,
  useTypingIndicator,
} from "~/components/next/conversation/WhatsappExtras";

const EMOJI_GROUPS: Array<{ name: string; emojis: string[] }> = [
  { name: "Smileys", emojis: ["😀", "😄", "😊", "😉", "😍", "🥳", "🤔", "😅", "🙏", "👍", "👏", "❤️", "🎉", "🔥", "✨", "✅"] },
  { name: "Support", emojis: ["👋", "💬", "📩", "📞", "📎", "🔎", "🛠️", "⚡", "🚀", "📦", "🧾", "💳", "⏰", "📅", "🔒", "💡"] },
];

type PortalSummary = { slug: string; name: string };
type ArticleSummary = { id: number; title: string; slug: string; description?: string | null };

export function ReplyBox({
  base,
  accountId,
  conversationDisplayId,
  inboxId,
  inbox,
  conversation,
  inReplyTo,
  onClearReplyTo,
  onSent,
  onCaptainSummary,
}: {
  base: string;
  accountId: number;
  conversationDisplayId: number;
  inboxId?: number;
  inbox?: Inbox;
  conversation?: Conversation;
  inReplyTo?: Message | null;
  onClearReplyTo?: () => void;
  onSent: (m: Message) => void;
  onCaptainSummary?: (summary: string) => void;
}) {
  const [text, setText] = useState("");
  const [note, setNote] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [files, setFiles] = useState<File[]>([]);
  const [signedAttachments, setSignedAttachments] = useState<CannedFile[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  // WhatsApp: 24-hour reply window, templates, reply options, typing indicator
  const win = useReplyWindow(conversation);
  const typing = useTypingIndicator(base);
  const isWhatsapp = inbox?.channel_type === "Channel::Whatsapp";
  const replyLocked = !note && win.windowed && !win.open;
  const [templateOpen, setTemplateOpen] = useState(false);
  const [options, setOptions] = useState<string[] | null>(null);
  const [listLabel, setListLabel] = useState(() => t("PULSAR_WHATSAPP.OPTIONS_LIST_LABEL_DEFAULT"));
  const filledOptions = (options ?? []).map((o) => o.trim()).filter(Boolean);

  // Captain AI
  const [aiOpen, setAiOpen] = useState(false);
  const [aiBusy, setAiBusy] = useState(false);
  const [agentNote, setAgentNote] = useState("");
  const [noReplyReason, setNoReplyReason] = useState<string | null>(null);
  const activeReplyRequestRef = useRef<string | null>(null);
  const replyTimeoutRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Popups: emoji, canned responses, agent mentions, help center articles
  const [showEmoji, setShowEmoji] = useState(false);
  const [emojiSearch, setEmojiSearch] = useState("");
  const [cannedList, setCannedList] = useState<Canned[]>([]);
  const [cannedOpen, setCannedOpen] = useState(false);
  const [cannedFilter, setCannedFilter] = useState("");
  const [hoveredCannedId, setHoveredCannedId] = useState<number | null>(null);
  const [agents, setAgents] = useState<Agent[]>([]);
  const [mentionOpen, setMentionOpen] = useState(false);
  const [mentionFilter, setMentionFilter] = useState("");
  const [articleOpen, setArticleOpen] = useState(false);
  const [articles, setArticles] = useState<Array<ArticleSummary & { portalSlug: string }>>([]);
  const [articleQuery, setArticleQuery] = useState("");

  // Voice recording
  const [recording, setRecording] = useState(false);
  const [recordSecs, setRecordSecs] = useState(0);
  const recorderRef = useRef<MediaRecorder | null>(null);
  const chunksRef = useRef<Blob[]>([]);

  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const fileInput = useRef<HTMLInputElement>(null);

  useEffect(() => {
    let live = true;
    api<Canned[]>(`${acct(accountId)}/canned_responses`)
      .then((res) => { if (live && Array.isArray(res)) setCannedList(res); })
      .catch(() => {});
    api<Agent[]>(`${acct(accountId)}/agents`)
      .then((res) => { if (live && Array.isArray(res)) setAgents(res); })
      .catch(() => {});
    return () => { live = false; };
  }, [accountId]);

  useEffect(() => {
    if (!recording) return;
    const t = setInterval(() => setRecordSecs((s) => s + 1), 1000);
    return () => clearInterval(t);
  }, [recording]);

  async function toggleAudioRecorder() {
    if (recording) {
      recorderRef.current?.stop();
      setRecording(false);
      return;
    }
    setError("");
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      const rec = new MediaRecorder(stream);
      chunksRef.current = [];
      rec.ondataavailable = (ev) => {
        if (ev.data.size > 0) chunksRef.current.push(ev.data);
      };
      rec.onstop = () => {
        stream.getTracks().forEach((t) => t.stop());
        const blob = new Blob(chunksRef.current, { type: "audio/webm" });
        const f = new File([blob], `voice-${Date.now()}.webm`, { type: "audio/webm" });
        setFiles((prev) => [...prev, f]);
        setRecordSecs(0);
      };
      recorderRef.current = rec;
      rec.start();
      setRecording(true);
    } catch {
      setError("Microphone access unavailable");
    }
  }

  async function openArticles() {
    setArticleOpen((v) => !v);
    setShowEmoji(false);
    setAiOpen(false);
    if (articles.length > 0) return;
    try {
      const pRes = await api<PortalSummary[] | { payload: PortalSummary[] }>(`${acct(accountId)}/portals`);
      const portals = Array.isArray(pRes) ? pRes : pRes.payload ?? [];
      if (!portals.length) return;
      const slug = portals[0].slug;
      const aRes = await api<{ payload: ArticleSummary[] }>(`${acct(accountId)}/portals/${slug}/articles`);
      setArticles((aRes.payload ?? []).map((a) => ({ ...a, portalSlug: slug })));
    } catch {
      // ignore if no portal
    }
  }

  function insertText(snippet: string) {
    const el = textareaRef.current;
    if (!el) {
      setText((prev) => prev + snippet);
      return;
    }
    const pos = el.selectionStart ?? text.length;
    const next = text.slice(0, pos) + snippet + text.slice(pos);
    setText(next);
    setTimeout(() => {
      el.focus();
      el.setSelectionRange(pos + snippet.length, pos + snippet.length);
    }, 0);
  }

  function handleTextChange(val: string) {
    setText(val);
    if (!note && val.trim()) typing.ping();
    const pos = textareaRef.current?.selectionStart ?? val.length;
    const before = val.slice(0, pos);

    const cannedMatch = before.match(/(?:^|\s)\/([a-zA-Z0-9_-]*)$/);
    if (cannedMatch) {
      setCannedFilter(cannedMatch[1].toLowerCase());
      setCannedOpen(true);
      setMentionOpen(false);
      return;
    }
    setCannedOpen(false);

    if (note) {
      const mentionMatch = before.match(/(?:^|\s)@([a-zA-Z0-9_.-]*)$/);
      if (mentionMatch) {
        setMentionFilter(mentionMatch[1].toLowerCase());
        setMentionOpen(true);
        return;
      }
    }
    setMentionOpen(false);
  }

  const attachmentChannel: AttachmentChannel | null = useMemo(() => {
    const channelType = inbox?.channel_type;
    const tiktokCaps = conversation?.additional_attributes?.tiktok_capabilities as
      | { image_send?: boolean }
      | undefined;
    if (!note && channelType === "Channel::Tiktok" && tiktokCaps?.image_send === false) {
      return null;
    }
    if (note) {
      return { channelType: "Context::PrivateNote", isOnPrivateNote: true };
    }
    if (!channelType) {
      return { channelType: "Channel::WebWidget" };
    }
    return {
      channelType,
      medium: inbox?.medium,
      isInstagramChannel: channelType === "Channel::Instagram",
      isOnPrivateNote: false,
    };
  }, [inbox, conversation, note]);

  function pickCanned(c: Canned) {
    const pos = textareaRef.current?.selectionStart ?? text.length;
    const before = text.slice(0, pos).replace(/(?:^|\s)\/[a-zA-Z0-9_-]*$/, (m) => (m.startsWith(" ") ? " " : ""));
    const after = text.slice(pos);
    const adapted = adaptCannedResponse(c, attachmentChannel);
    setText(before + adapted.content + after);
    if (attachmentChannel && adapted.attachments.length) {
      setSignedAttachments((prev) => {
        const seen = new Set(prev.map((x) => x.signed_id));
        const next = [...prev];
        for (const f of adapted.attachments) {
          if (!seen.has(f.signed_id) && files.length + next.length < 15) {
            seen.add(f.signed_id);
            next.push(f);
          }
        }
        return next;
      });
    }
    setCannedOpen(false);
    setHoveredCannedId(null);
    setTimeout(() => textareaRef.current?.focus(), 0);
  }

  function pickMention(a: Agent) {
    const pos = textareaRef.current?.selectionStart ?? text.length;
    const before = text.slice(0, pos).replace(/(?:^|\s)@[a-zA-Z0-9_.-]*$/, (m) => (m.startsWith(" ") ? " " : ""));
    const after = text.slice(pos);
    const label = `@${a.available_name || a.name} `;
    setText(before + label + after);
    setMentionOpen(false);
    setTimeout(() => textareaRef.current?.focus(), 0);
  }

  useEffect(() => {
    const clearPending = () => {
      if (replyTimeoutRef.current) {
        clearTimeout(replyTimeoutRef.current);
        replyTimeoutRef.current = null;
      }
      activeReplyRequestRef.current = null;
    };
    const onCable = (ev: Event) => {
      const ce = (ev as CustomEvent<{ event?: string; data?: Record<string, unknown> }>).detail;
      if (ce?.event !== "captain.reply_suggestion.ready" || !ce.data) return;
      const data = ce.data;
      if (data.conversation_id !== conversationDisplayId) return;
      if (!activeReplyRequestRef.current || data.request_id !== activeReplyRequestRef.current) return;
      clearPending();
      setAiBusy(false);
      if (typeof data.error === "string" && data.error) {
        setError(data.error);
        return;
      }
      if (typeof data.no_reply_reason === "string") {
        setNoReplyReason(data.no_reply_reason);
        setAgentNote("");
        return;
      }
      if (typeof data.message === "string" && data.message) {
        setText(data.message);
        setNoReplyReason(null);
        setAgentNote(typeof data.note_for_agent === "string" ? data.note_for_agent : "");
      }
    };
    const onDisconnect = () => {
      if (activeReplyRequestRef.current) {
        clearPending();
        setAiBusy(false);
        setError("Connection lost while generating reply suggestion.");
      }
    };
    window.addEventListener("pulsar:cable-event", onCable);
    window.addEventListener("pulsar:cable-reconnect", onDisconnect);
    return () => {
      window.removeEventListener("pulsar:cable-event", onCable);
      window.removeEventListener("pulsar:cable-reconnect", onDisconnect);
      clearPending();
    };
  }, [conversationDisplayId]);

  async function runCaptainTask(kind: "reply_suggestion" | "rewrite" | "summarize") {
    setAiBusy(true);
    setAiOpen(false);
    setError("");
    setNoReplyReason(null);
    setAgentNote("");
    let waitingAsync = false;
    try {
      if (kind === "rewrite") {
        if (!text.trim()) throw new Error("Type a draft first to rewrite");
        const res = await api<{ message: string }>(`${acct(accountId)}/captain/tasks/rewrite`, {
          method: "POST",
          json: {
            content: text,
            operation: "improve",
            conversation_display_id: conversationDisplayId,
            private_note: note,
          },
        });
        if (res.message) setText(res.message);
      } else if (kind === "reply_suggestion") {
        const res = await api<{
          request_id?: string;
          message?: string;
          no_reply_reason?: string;
          note_for_agent?: string;
        }>(`${acct(accountId)}/captain/tasks/reply_suggestion`, {
          method: "POST",
          json: { conversation_display_id: conversationDisplayId, inbox_id: inboxId, async: true },
        });
        if (res.request_id) {
          waitingAsync = true;
          activeReplyRequestRef.current = res.request_id;
          if (replyTimeoutRef.current) clearTimeout(replyTimeoutRef.current);
          replyTimeoutRef.current = setTimeout(() => {
            if (activeReplyRequestRef.current === res.request_id) {
              activeReplyRequestRef.current = null;
              setAiBusy(false);
              setError("Captain reply suggestion timed out after 90 seconds.");
            }
          }, 90_000);
          return;
        }
        if (res.no_reply_reason !== undefined) {
          setNoReplyReason(res.no_reply_reason);
        } else if (res.message) {
          setText(res.message);
          if (res.note_for_agent) setAgentNote(res.note_for_agent);
        }
      } else {
        const res = await api<{ message: string }>(`${acct(accountId)}/captain/tasks/summarize`, {
          method: "POST",
          json: { conversation_display_id: conversationDisplayId },
        });
        onCaptainSummary?.(res.message || "");
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : "Captain AI failed");
    } finally {
      if (!waitingAsync) setAiBusy(false);
    }
  }

  async function send() {
    const content = text;
    if (!content.trim() && files.length === 0 && signedAttachments.length === 0) return;
    if (replyLocked) {
      setError(t("PULSAR_WHATSAPP.WINDOW_CLOSED"));
      return;
    }
    typing.stop();
    setBusy(true);
    setError("");
    setText("");
    try {
      const echo_id = crypto.randomUUID();
      let m: Message;
      if (files.length) {
        const fd = new FormData();
        if (content.trim()) fd.append("content", content);
        fd.append("private", String(note));
        fd.append("echo_id", echo_id);
        if (inReplyTo?.id) fd.append("content_attributes[in_reply_to]", String(inReplyTo.id));
        files.forEach((f) => fd.append("attachments[]", f));
        signedAttachments.forEach((f) => fd.append("attachments[]", f.signed_id));
        m = await api<Message>(`${base}/messages`, { method: "POST", body: fd });
      } else {
        m = await api<Message>(`${base}/messages`, {
          method: "POST",
          json: {
            content,
            private: note,
            echo_id,
            ...(signedAttachments.length ? { attachments: signedAttachments.map((f) => f.signed_id) } : {}),
            ...(!note && filledOptions.length
              ? {
                  content_type: "input_select",
                  content_attributes: {
                    items: filledOptions.map((title) => ({ title, value: title })),
                    ...(filledOptions.length > 3 && listLabel.trim() ? { button_label: listLabel.trim() } : {}),
                    ...(inReplyTo?.id ? { in_reply_to: inReplyTo.id } : {}),
                  },
                }
              : inReplyTo?.id
                ? { content_attributes: { in_reply_to: inReplyTo.id } }
                : {}),
          },
        });
      }
      onSent(m);
      setFiles([]);
      setSignedAttachments([]);
      setNoReplyReason(null);
      setAgentNote("");
      setOptions(null);
      onClearReplyTo?.();
    } catch (e) {
      setText(content);
      setError(e instanceof Error ? e.message : "Could not send");
    } finally {
      setBusy(false);
    }
  }

  const { items: filteredCanned, defaultSelectedIndex } = useMemo(() => {
    const matched = cannedList
      .filter(
        (c) =>
          !cannedFilter ||
          c.short_code.toLowerCase().includes(cannedFilter) ||
          c.content.toLowerCase().includes(cannedFilter)
      )
      .slice(0, 8)
      .map((c) => {
        const previewFiles: CannedPreviewFile[] = !attachmentChannel
          ? []
          : (() => {
              const { attachments, blockedFiles } = getCannedAttachments(c, attachmentChannel);
              return [
                ...attachments,
                ...blockedFiles.map((f) => ({ ...f, isBlocked: true })),
              ];
            })();
        return { ...c, previewFiles };
      });
    return groupCannedResponses(matched, cannedFilter);
  }, [cannedList, cannedFilter, attachmentChannel]);

  const activeCanned = useMemo(
    () =>
      filteredCanned.find((c) => c.id === hoveredCannedId) ??
      filteredCanned[defaultSelectedIndex] ??
      filteredCanned[0] ??
      null,
    [filteredCanned, hoveredCannedId, defaultSelectedIndex]
  );

  const filteredAgents = useMemo(
    () =>
      agents
        .filter(
          (a) =>
            !mentionFilter ||
            (a.available_name || a.name).toLowerCase().includes(mentionFilter) ||
            a.email.toLowerCase().includes(mentionFilter)
        )
        .slice(0, 8),
    [agents, mentionFilter]
  );

  const filteredArticles = useMemo(() => {
    const q = articleQuery.trim().toLowerCase();
    return articles
      .filter((a) => !q || a.title.toLowerCase().includes(q))
      .slice(0, 8);
  }, [articles, articleQuery]);

  return (
    <div className="shrink-0 bg-n-background px-3 pb-3 pt-1">
      <div
        className={`relative mx-auto max-w-4xl rounded-xl border transition-colors ${
          note
            ? "border-n-amber-6/50 bg-n-solid-amber"
            : "border-n-weak bg-n-solid-1 shadow-xs"
        }`}
      >
        {/* Popovers anchored above composer */}
        {cannedOpen && filteredCanned.length > 0 && (
          <div className="absolute bottom-full left-3 mb-2 z-40 flex w-[36rem] max-w-[92vw] overflow-hidden rounded-xl border border-n-weak bg-n-solid-1 shadow-xl">
            <div className="w-60 shrink-0 max-h-64 overflow-y-auto border-r border-n-weak p-1.5">
              <div className="px-2 py-1 text-[11px] font-medium uppercase tracking-wider text-n-slate-10">
                Canned Responses
              </div>
              {filteredCanned.map((c, idx) => {
                const prev = idx > 0 ? filteredCanned[idx - 1] : null;
                const isPersonal = c.visibility === CANNED_VISIBILITY.PERSONAL;
                const prevPersonal = prev?.visibility === CANNED_VISIBILITY.PERSONAL;
                const showGroup = idx === 0 || isPersonal !== prevPersonal;
                return (
                  <div key={c.id}>
                    {showGroup && (
                      <div className="px-2 py-1 text-[10px] font-semibold uppercase tracking-wider text-n-slate-10">
                        {isPersonal ? t("CANNED_MGMT.TABS.PERSONAL") : t("CANNED_MGMT.TABS.SHARED")}
                      </div>
                    )}
                    <button
                      type="button"
                      onMouseEnter={() => setHoveredCannedId(c.id)}
                      onFocus={() => setHoveredCannedId(c.id)}
                      onClick={() => pickCanned(c)}
                      className={`flex w-full flex-col rounded-lg px-2.5 py-1.5 text-left ${
                        activeCanned?.id === c.id ? "bg-n-alpha-2" : "hover:bg-n-alpha-2"
                      }`}
                    >
                      <div className="flex w-full items-center justify-between gap-2">
                        <span className="font-mono text-xs font-medium text-n-blue-11">/{c.short_code}</span>
                        {c.previewFiles.some((file) => !file.isBlocked) && (
                          <Paperclip className="size-3 shrink-0 text-n-slate-10" />
                        )}
                      </div>
                      <span className="truncate text-xs text-n-slate-11">{c.content}</span>
                    </button>
                  </div>
                );
              })}
            </div>
            {activeCanned && (
              <div className="flex min-w-0 flex-1 flex-col justify-between max-h-64 overflow-y-auto p-3">
                <div
                  className="prose prose-sm max-w-none text-xs text-n-slate-12"
                  dangerouslySetInnerHTML={{ __html: renderSafeMarkdown(activeCanned.content || "") }}
                />
                {activeCanned.previewFiles.length > 0 && (
                  <ul className="sticky bottom-0 -mx-3 -mb-3 mt-3 flex flex-wrap gap-1.5 border-t border-n-weak bg-n-solid-1 px-3 py-2">
                    {activeCanned.previewFiles.map((file) => {
                      const title = file.isBlocked
                        ? t("CANNED_MGMT.PREVIEW.CHANGES.FILE_BLOCKED", { fileName: file.filename })
                        : file.filename;
                      const isImage = file.content_type?.startsWith("image/");
                      return (
                        <li
                          key={file.signed_id}
                          title={title}
                          className={`inline-flex max-w-44 items-center gap-1.5 rounded-md border border-n-weak bg-n-solid-2 px-2 py-1 text-[11px] text-n-slate-12 ${
                            file.isBlocked ? "opacity-50" : ""
                          }`}
                        >
                          {isImage ? (
                            <ImageIcon className="size-3 shrink-0 text-n-slate-10" />
                          ) : (
                            <FileText className="size-3 shrink-0 text-n-slate-10" />
                          )}
                          <span className={`truncate max-w-40 ${file.isBlocked ? "line-through" : ""}`}>
                            {file.filename}
                          </span>
                        </li>
                      );
                    })}
                  </ul>
                )}
              </div>
            )}
          </div>
        )}

        {mentionOpen && filteredAgents.length > 0 && (
          <div className="absolute bottom-full left-3 mb-2 z-40 w-72 max-h-56 overflow-y-auto rounded-xl border border-n-weak bg-n-solid-1 p-1.5 shadow-xl">
            <div className="px-2 py-1 text-[11px] font-medium uppercase tracking-wider text-n-slate-10">
              Mention Agent
            </div>
            {filteredAgents.map((a) => (
              <button
                key={a.id}
                type="button"
                onClick={() => pickMention(a)}
                className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs hover:bg-n-alpha-2"
              >
                <Avatar size={20} name={a.available_name || a.name} />
                <span className="truncate font-medium text-n-slate-12">{a.available_name || a.name}</span>
                <span className="ml-auto truncate text-n-slate-10">{a.role}</span>
              </button>
            ))}
          </div>
        )}

        {showEmoji && (
          <div className="absolute bottom-full left-3 mb-2 z-40 w-72 rounded-xl border border-n-weak bg-n-solid-1 p-2.5 shadow-xl">
            <input
              value={emojiSearch}
              onChange={(e) => setEmojiSearch(e.target.value)}
              placeholder="Pick an emoji..."
              className="mb-2 h-8 w-full rounded-lg border border-n-weak bg-n-alpha-black2 px-2.5 text-xs text-n-slate-12 focus:outline-none focus:border-n-brand"
            />
            {EMOJI_GROUPS.map((g) => (
              <div key={g.name} className="mb-2 last:mb-0">
                <div className="mb-1 text-[10px] font-medium uppercase text-n-slate-10">{g.name}</div>
                <div className="grid grid-cols-8 gap-1">
                  {g.emojis.map((em) => (
                    <button
                      key={em}
                      type="button"
                      onClick={() => {
                        insertText(em);
                        setShowEmoji(false);
                      }}
                      className="grid size-7 place-items-center rounded text-base hover:bg-n-alpha-2"
                    >
                      {em}
                    </button>
                  ))}
                </div>
              </div>
            ))}
          </div>
        )}

        {articleOpen && (
          <div className="absolute bottom-full left-20 mb-2 z-40 w-80 rounded-xl border border-n-weak bg-n-solid-1 p-2 shadow-xl">
            <div className="mb-1.5 flex items-center justify-between px-1">
              <span className="text-xs font-medium text-n-slate-12">Insert Help Center Article</span>
              <button type="button" onClick={() => setArticleOpen(false)} className="text-n-slate-10 hover:text-n-slate-12">
                <X className="size-3.5" />
              </button>
            </div>
            <input
              value={articleQuery}
              onChange={(e) => setArticleQuery(e.target.value)}
              placeholder="Search articles..."
              className="mb-2 h-8 w-full rounded-lg border border-n-weak bg-n-alpha-black2 px-2.5 text-xs text-n-slate-12 focus:outline-none"
            />
            <div className="max-h-44 space-y-1 overflow-y-auto">
              {filteredArticles.length === 0 ? (
                <p className="py-3 text-center text-xs text-n-slate-10">No articles found</p>
              ) : (
                filteredArticles.map((a) => (
                  <button
                    key={a.id}
                    type="button"
                    onClick={() => {
                      insertText(`[${a.title}](/hc/${a.portalSlug}/articles/${a.slug})`);
                      setArticleOpen(false);
                    }}
                    className="block w-full truncate rounded-lg px-2 py-1.5 text-left text-xs text-n-slate-12 hover:bg-n-alpha-2"
                  >
                    {a.title}
                  </button>
                ))
              )}
            </div>
          </div>
        )}

        {/* Top header strip: Reply / Private Note tabs + Captain + Expand */}
        <div className="flex items-center justify-between border-b border-n-weak px-3">
          <div role="tablist" className="flex items-center gap-4">
            <button
              type="button"
              role="tab"
              aria-selected={!note}
              onClick={() => setNote(false)}
              className={`-mb-px border-b-2 py-2.5 text-xs font-medium transition-colors ${
                !note
                  ? "border-n-brand text-n-slate-12"
                  : "border-transparent text-n-slate-10 hover:text-n-slate-12"
              }`}
            >
              Reply
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={note}
              onClick={() => setNote(true)}
              className={`-mb-px border-b-2 py-2.5 text-xs font-medium transition-colors ${
                note
                  ? "border-n-amber-9 text-n-amber-11"
                  : "border-transparent text-n-slate-10 hover:text-n-slate-12"
              }`}
            >
              Private Note
            </button>
          </div>

          <div className="relative flex items-center gap-1">
            <div className="relative">
              <button
                type="button"
                disabled={aiBusy}
                onClick={() => setAiOpen((v) => !v)}
                aria-label="Captain AI"
                className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-xs font-medium text-n-iris-11 hover:bg-n-alpha-2 disabled:opacity-50"
              >
                <Sparkles className="size-3.5" />
                <span className="hidden sm:inline">{aiBusy ? "Thinking..." : "Copilot"}</span>
              </button>
              {aiOpen && (
                <div className="absolute right-0 bottom-full mb-1 z-40 w-44 rounded-xl border border-n-weak bg-n-solid-1 p-1 shadow-xl">
                  <button
                    type="button"
                    onClick={() => void runCaptainTask("reply_suggestion")}
                    className="block w-full rounded-lg px-2.5 py-1.5 text-left text-xs text-n-slate-12 hover:bg-n-alpha-2"
                  >
                    Suggest reply
                  </button>
                  <button
                    type="button"
                    disabled={!text.trim()}
                    onClick={() => void runCaptainTask("rewrite")}
                    className="block w-full rounded-lg px-2.5 py-1.5 text-left text-xs text-n-slate-12 hover:bg-n-alpha-2 disabled:opacity-40"
                  >
                    Improve draft
                  </button>
                  <button
                    type="button"
                    onClick={() => void runCaptainTask("summarize")}
                    className="block w-full rounded-lg px-2.5 py-1.5 text-left text-xs text-n-slate-12 hover:bg-n-alpha-2"
                  >
                    Summarize thread
                  </button>
                </div>
              )}
            </div>
            <button
              type="button"
              onClick={() => setExpanded((v) => !v)}
              aria-label={expanded ? "Collapse editor" : "Expand editor"}
              className="grid size-7 place-items-center rounded-md text-n-slate-10 hover:bg-n-alpha-2 hover:text-n-slate-12"
            >
              {expanded ? <Minimize2 className="size-3.5" /> : <Maximize2 className="size-3.5" />}
            </button>
          </div>
        </div>

        {!note && (
          <ReplyWindowBanner
            win={win}
            neverWrote={conversation?.messaging_window_ends_at == null}
            onSendTemplate={isWhatsapp && inboxId ? () => setTemplateOpen(true) : undefined}
          />
        )}

        {/* Quoted Reply-To Preview */}
        {inReplyTo && (
          <div className="mx-3 mt-2.5 flex items-center justify-between gap-2 rounded-lg border border-n-weak bg-n-alpha-1 px-2.5 py-1.5 text-xs">
            <div className="min-w-0">
              <span className="font-medium text-n-slate-11">
                Replying to {inReplyTo.sender?.name || "message"}:{" "}
              </span>
              <span className="truncate text-n-slate-10">{inReplyTo.content || "Attachment"}</span>
            </div>
            <button
              type="button"
              onClick={onClearReplyTo}
              aria-label="Cancel reply"
              className="shrink-0 text-n-slate-10 hover:text-n-slate-12"
            >
              <X className="size-3.5" />
            </button>
          </div>
        )}

        {/* Captain no-reply reason or agent note banner */}
        {noReplyReason !== null && (
          <div
            data-testid="copilot-no-reply-note"
            className="mx-3 mt-2 flex items-start justify-between gap-2 rounded-lg bg-n-amber-3 px-2.5 py-2 text-xs text-n-amber-11"
          >
            <span className="flex-1">
              <span className="font-medium">
                {t("INTEGRATION_SETTINGS.OPEN_AI.AGENT_NOTE_LABEL")}{" "}
              </span>
              {t("INTEGRATION_SETTINGS.OPEN_AI.NO_REPLY_NEEDED", {
                reason: noReplyReason,
              })}
            </span>
            <button
              type="button"
              onClick={() => setNoReplyReason(null)}
              aria-label="Close"
              className="shrink-0 text-n-amber-11 hover:opacity-80"
            >
              <X className="size-3.5" />
            </button>
          </div>
        )}
        {agentNote && noReplyReason === null && (
          <div className="mx-3 mt-2 flex items-start justify-between gap-2 rounded-lg bg-n-iris-2 px-2.5 py-2 text-xs text-n-iris-11">
            <span className="flex-1">
              <span className="font-medium">
                {t("INTEGRATION_SETTINGS.OPEN_AI.AGENT_NOTE_LABEL")}{" "}
              </span>
              {agentNote}
            </span>
            <button
              type="button"
              onClick={() => setAgentNote("")}
              aria-label="Close"
              className="shrink-0 text-n-iris-11 hover:opacity-80"
            >
              <X className="size-3.5" />
            </button>
          </div>
        )}

        {/* Dual-mode Rich WYSIWYG + Markdown Editor */}
        <div className="px-3 pt-2">
          <RichTextEditor
            value={text}
            onChange={handleTextChange}
            compact
            allowSplit
            ariaLabel={note ? "Private note" : "Reply"}
            rows={expanded ? 9 : 3}
            minHeightClass={expanded ? "min-h-[168px]" : "min-h-[76px]"}
            textareaRef={textareaRef}
            placeholder={
              note
                ? "Write a private note... Type @ to mention teammates or / for canned responses"
                : "Shift + Enter for new line. Start with '/' to select a Canned Response."
            }
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
                e.preventDefault();
                void send();
              } else if (e.key === "Escape") {
                setCannedOpen(false);
                setMentionOpen(false);
                setShowEmoji(false);
                setArticleOpen(false);
              }
            }}
          />

          {options && !note && (
            <ReplyOptionsEditor
              options={options}
              listLabel={listLabel}
              onChange={setOptions}
              onListLabelChange={setListLabel}
              onRemove={() => setOptions(null)}
            />
          )}

          {(files.length > 0 || signedAttachments.length > 0) && (
            <ul className="mb-2 flex flex-wrap gap-2">
              {files.map((f, i) => (
                <li
                  key={`${f.name}-${i}`}
                  className="flex items-center gap-2 rounded-lg border border-n-weak bg-n-solid-2 px-2.5 py-1 text-xs text-n-slate-12"
                >
                  <Paperclip className="size-3 text-n-slate-10" />
                  <span className="max-w-44 truncate">{f.name}</span>
                  <span className="font-mono text-n-slate-10">{bytes(f.size)}</span>
                  <button
                    type="button"
                    aria-label={`Remove ${f.name}`}
                    className="text-n-slate-10 hover:text-n-slate-12"
                    onClick={() => setFiles(files.filter((_, j) => j !== i))}
                  >
                    <X className="size-3.5" />
                  </button>
                </li>
              ))}
              {signedAttachments.map((f) => (
                <li
                  key={f.signed_id}
                  className="flex items-center gap-2 rounded-lg border border-n-weak bg-n-solid-2 px-2.5 py-1 text-xs text-n-slate-12"
                >
                  <Paperclip className="size-3 text-n-slate-10" />
                  <span className="max-w-44 truncate">{f.filename}</span>
                  <span className="font-mono text-n-slate-10">{bytes(f.byte_size)}</span>
                  <button
                    type="button"
                    aria-label={`Remove ${f.filename}`}
                    className="text-n-slate-10 hover:text-n-slate-12"
                    onClick={() =>
                      setSignedAttachments(signedAttachments.filter((x) => x.signed_id !== f.signed_id))
                    }
                  >
                    <X className="size-3.5" />
                  </button>
                </li>
              ))}
            </ul>
          )}

          {error && (
            <p role="alert" className="mb-2 text-xs text-n-ruby-11">
              {error}
            </p>
          )}
        </div>

        {/* Bottom Actions Bar */}
        <div className="flex items-center justify-between px-3 pb-2.5 pt-1">
          <div className="flex items-center gap-1">
            <input
              ref={fileInput}
              type="file"
              multiple
              hidden
              onChange={(e) => setFiles([...files, ...Array.from(e.target.files ?? [])])}
            />
            <button
              type="button"
              onClick={() => { setShowEmoji((v) => !v); setArticleOpen(false); }}
              aria-label="Emoji picker"
              className="grid size-7 place-items-center rounded-lg text-n-slate-11 hover:bg-n-alpha-2 hover:text-n-slate-12"
            >
              <Smile className="size-4" />
            </button>
            <button
              type="button"
              onClick={() => fileInput.current?.click()}
              aria-label="Attach files"
              className="grid size-7 place-items-center rounded-lg text-n-slate-11 hover:bg-n-alpha-2 hover:text-n-slate-12"
            >
              <Paperclip className="size-4" />
            </button>
            <button
              type="button"
              onClick={() => {
                setCannedOpen((v) => !v);
                setCannedFilter("");
              }}
              title="Canned responses (/)"
              aria-label="Insert canned response"
              className="grid size-7 place-items-center rounded-lg text-n-slate-11 hover:bg-n-alpha-2 hover:text-n-slate-12"
            >
              <Slash className="size-4" />
            </button>
            {isWhatsapp && !note && files.length === 0 && (
              <button
                type="button"
                onClick={() => setOptions((o) => (o ? null : ["", ""]))}
                title={t("PULSAR_WHATSAPP.OPTIONS_ADD")}
                aria-label={t("PULSAR_WHATSAPP.OPTIONS_ADD")}
                className={`grid size-7 place-items-center rounded-lg hover:bg-n-alpha-2 hover:text-n-slate-12 ${
                  options ? "text-n-blue-11" : "text-n-slate-11"
                }`}
              >
                <ListChecks className="size-4" />
              </button>
            )}
            {!note && isWhatsapp && inboxId && (
              <button
                type="button"
                onClick={() => setTemplateOpen(true)}
                title={t("PULSAR_WHATSAPP.SEND_TEMPLATE")}
                aria-label={t("PULSAR_WHATSAPP.SEND_TEMPLATE")}
                className="grid size-7 place-items-center rounded-lg text-n-slate-11 hover:bg-n-alpha-2 hover:text-n-slate-12 focus-visible:outline-2 focus-visible:outline-n-brand"
              >
                <LayoutTemplate className="size-4" />
              </button>
            )}
            <button
              type="button"
              onClick={() => void openArticles()}
              title="Insert Help Center article"
              aria-label="Insert article"
              className="grid size-7 place-items-center rounded-lg text-n-slate-11 hover:bg-n-alpha-2 hover:text-n-slate-12"
            >
              <BookOpen className="size-4" />
            </button>
            <button
              type="button"
              onClick={() => void toggleAudioRecorder()}
              title={recording ? "Stop recording" : "Record voice note"}
              aria-label={recording ? "Stop recording" : "Record voice note"}
              className={`inline-flex h-7 items-center gap-1 rounded-lg px-1.5 text-xs ${
                recording
                  ? "bg-n-ruby-3 text-n-ruby-11"
                  : "text-n-slate-11 hover:bg-n-alpha-2 hover:text-n-slate-12"
              }`}
            >
              {recording ? <Square className="size-3.5 fill-current" /> : <Mic className="size-4" />}
              {recording && <span className="font-mono">{recordSecs}s</span>}
            </button>
          </div>

          <button
            type="button"
            onClick={() => void send()}
            disabled={busy || replyLocked || (!text.trim() && files.length === 0 && signedAttachments.length === 0)}
            className={`inline-flex h-8 items-center gap-1.5 rounded-lg px-3 text-xs font-medium text-white shadow-xs transition disabled:opacity-40 ${
              note
                ? "bg-n-amber-9 hover:bg-n-amber-10"
                : "bg-n-brand hover:bg-n-blue-10"
            }`}
          >
            <Send className="size-3.5" />
            <span>{note ? "Add Note" : "Send"}</span>
            <span className="hidden text-[10px] opacity-80 sm:inline">(⌘ + ↵)</span>
          </button>
        </div>
      </div>
      {templateOpen && inboxId && (
        <TemplateSender
          accountId={accountId}
          inboxId={inboxId}
          base={base}
          onSent={onSent}
          onClose={() => setTemplateOpen(false)}
        />
      )}
    </div>
  );
}
