const sections = [
  { title: "Last activity", options: [["last_activity_at_desc", "Most recent first"], ["last_activity_at_asc", "Least recent first"]] },
  { title: "Last message", options: [["last_message_at_desc", "Most recent first"], ["last_message_at_asc", "Least recent first"]] },
  { title: "Date created", options: [["created_at_desc", "Newest conversation first"], ["created_at_asc", "Oldest conversation first"]] },
  { title: "Priority", options: [["priority_desc", "Highest priority first"], ["priority_asc", "Lowest priority first"], ["priority_desc_created_at_asc", "Highest priority, then oldest"]] },
  { title: "Unread count", options: [["unread", "Highest first"]] },
  { title: "Pending response", options: [["waiting_since_asc", "Longest waiting first"], ["waiting_since_desc", "Shortest waiting first"]] },
] as const;

export const conversationStatuses = ["open", "resolved", "pending", "snoozed", "all"];

export function conversationSortSections(lastMessage: boolean) {
  return sections.filter(({ title }) => lastMessage || title !== "Last message");
}

export function restoreConversationFilters(settings: unknown, lastMessage: boolean) {
  const { status, order_by } = (settings ?? {}) as { status?: string; order_by?: string };
  return {
    status: status && conversationStatuses.includes(status) ? status : "open",
    order_by: order_by && conversationSortSections(lastMessage).some(({ options }) =>
      options.some(([value]) => value === order_by)) ? order_by : "last_activity_at_desc",
  };
}
