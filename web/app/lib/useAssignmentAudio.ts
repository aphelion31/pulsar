import { useEffect } from "react";
import { acct, api, type Profile } from "./api";
import { assignmentAlertId, pairAssignmentAlert } from "./assignmentAudio";
import type { CableEvent } from "./cable";

export function useAssignmentAudio(me: Profile, accountId: number,
  subscribe: (listener: (event: CableEvent) => void) => () => void,
  selected: { current: number | undefined }) {
  useEffect(() => {
    const settings = me.ui_settings;
    const assignment = settings?.alert_on_conversation_assignment === true;
    const types = typeof settings?.enable_audio_alerts === "string" ? settings.enable_audio_alerts.split("+") : [];
    const handoffEnabled = types.length > 0 && !types.includes("none");
    if (!assignment && !handoffEnabled) return;
    const tone = ["ding", "bell", "chime", "magic", "ping"].find((name) => name === settings?.notification_tone) ?? "ding";
    const audio = new Audio(`/app/audio/dashboard/${tone}.mp3`);
    const favicon = document.querySelector<HTMLLinkElement>('link[rel="icon"]');
    const original = favicon?.href;
    const seen = new Map();
    let timer: ReturnType<typeof setTimeout> | undefined;
    let active = true;
    const play = () => {
      audio.currentTime = 0;
      void audio.play().catch(() => {});
      if (document.hidden && favicon) favicon.href = "/app/favicon-alert.svg";
    };
    const canPlay = () => document.hidden || settings?.always_play_audio_alert === true;
    const clearBadge = () => { if (!document.hidden && favicon && original) favicon.href = original; };
    const schedule = () => {
      if (!active || settings?.alert_if_unread_assigned_conversation_exist !== true) return;
      clearTimeout(timer);
      timer = setTimeout(async () => {
        if (canPlay()) {
          const response = await api<{ data: { payload: { unread_count: number }[] } }>(
            `${acct(accountId)}/conversations?status=open&assignee_type=me`,
          ).catch(() => undefined);
          if (active && canPlay() && response?.data.payload.some((row) => row.unread_count > 0)) play();
        }
        schedule();
      }, 30000);
    };
    schedule();
    const stop = subscribe(({ event, data }) => {
      if (event === "notification.created") {
        const id = assignmentAlertId(data, settings, accountId, me.id, document.hidden, selected.current);
        if (id && !pairAssignmentAlert(seen, id, "assignment")) { play(); schedule(); }
      } else if (event === "conversation.bot_handoff" && data?.account_id === accountId && canPlay() && handoffEnabled &&
        (document.hidden || selected.current !== data.id)) {
        const assignee = data.meta?.assignee_type === "User" ? data.meta.assignee?.id : undefined;
        const matches = types.includes("all") || (assignee == null ? types.includes("unassigned") :
          assignee === me.id ? types.includes("assigned") || types.includes("mine") : types.includes("notme"));
        if (matches && (!assignment || !pairAssignmentAlert(seen, data.id, "handoff"))) {
          play();
          schedule();
        }
      }
    });
    document.addEventListener("visibilitychange", clearBadge);
    return () => {
      active = false;
      audio.pause();
      stop();
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", clearBadge);
      if (favicon && original) favicon.href = original;
    };
  }, [me.id, me.ui_settings, accountId, subscribe, selected]);
}
