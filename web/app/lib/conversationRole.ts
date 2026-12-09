import type { Conversation } from "~/lib/api";

/** Matches server ConversationPolicy custom role filtering (#16976). */
export function applyConversationRoleFilter(
  conversation: Pick<Conversation, "meta">,
  permissions: string[],
  currentUserId: number,
): boolean {
  if (permissions.includes("conversation_manage")) return true;

  const assigneeId = conversation.meta?.assignee?.id;
  const isUnassigned = assigneeId === undefined || assigneeId === null;
  const isAssignedToUser = assigneeId === currentUserId;
  const participantIds = conversation.meta?.participant_ids ?? [];
  const isParticipant = participantIds.includes(currentUserId);

  const canManageUnassigned =
    permissions.includes("conversation_unassigned_manage") && (isUnassigned || isAssignedToUser);
  const canManageParticipating =
    permissions.includes("conversation_participating_manage") && (isAssignedToUser || isParticipant);

  return canManageUnassigned || canManageParticipating;
}
