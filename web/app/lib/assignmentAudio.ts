export function assignmentAlertId(
  data: { account_id?: number; notification?: { notification_type?: string; primary_actor?: { id?: number }; user?: { id?: number } } },
  settings: Record<string, unknown> | undefined,
  accountId: number,
  userId: number,
  hidden: boolean,
  selected?: number,
) {
  const notification = data.notification;
  const id = notification?.primary_actor?.id;
  if (settings?.alert_on_conversation_assignment !== true || data.account_id !== accountId ||
    notification?.notification_type !== "conversation_assignment" || notification.user?.id !== userId || !id) return;
  if (!hidden && (settings.always_play_audio_alert !== true || selected === id)) return;
  return id;
}

type AlertKind = "assignment" | "handoff";
export function pairAssignmentAlert(seen: Map<number, { kind: AlertKind; at: number }>, id: number, kind: AlertKind, now = Date.now()) {
  for (const [key, event] of seen) if (now - event.at >= 10000) seen.delete(key);
  const previous = seen.get(id);
  seen.set(id, { kind, at: now });
  return !!previous && previous.kind !== kind;
}
