type GroupableMessage = {
  message_type: number;
  created_at: number;
  private: boolean;
  sender?: { id: number; type: string };
};

export function groupWithNext(current: GroupableMessage, next?: GroupableMessage) {
  return Boolean(next && current.sender && next.sender && current.sender.id === next.sender.id &&
    current.sender.type === next.sender.type && current.message_type === next.message_type &&
    current.private === next.private && Math.floor(current.created_at / 60) === Math.floor(next.created_at / 60));
}
