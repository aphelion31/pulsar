//! ActionCable-compatible websocket at /cable with optional multi-node Postgres LISTEN/NOTIFY fan-out.
use crate::tenant::Db;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::Response,
};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::common::AppState;

type Tx = UnboundedSender<String>;

#[derive(Clone)]
pub struct Hub {
    /// stream name -> list of (conn id, sender, identifier json)
    streams: Arc<Mutex<HashMap<String, Vec<(u64, Tx, String)>>>>,
    db: Option<PgPool>,
    node_id: String,
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            streams: Arc::new(Mutex::new(HashMap::new())),
            db: None,
            node_id: uuid::Uuid::new_v4().simple().to_string(),
        }
    }
}

/// (account_id, user_id) -> last heartbeat. Contacts: (account_id, -contact_id).
static PRESENCE: LazyLock<Mutex<HashMap<(i64, i64), Instant>>> = LazyLock::new(Default::default);
const PRESENCE_TTL: Duration = Duration::from_secs(20);
const CONTACT_PRESENCE_TTL: Duration = Duration::from_secs(90);
const MAX_SUBSCRIPTIONS: usize = 32;
const MAX_IDENTIFIER_BYTES: usize = 4096;
const MAX_PRESENCE_ENTRIES: usize = 100_000;

fn subscription_allowed(count: usize, ident: &str, duplicate: bool) -> bool {
    !ident.is_empty()
        && ident.len() <= MAX_IDENTIFIER_BYTES
        && count < MAX_SUBSCRIPTIONS
        && !duplicate
}

fn prune_presence(entries: &mut HashMap<(i64, i64), Instant>, now: Instant) {
    entries.retain(|(_, id), seen| {
        now.saturating_duration_since(*seen)
            < if *id < 0 {
                CONTACT_PRESENCE_TTL
            } else {
                PRESENCE_TTL
            }
    });
}

fn insert_presence(
    entries: &mut HashMap<(i64, i64), Instant>,
    key: (i64, i64),
    now: Instant,
    limit: usize,
) {
    prune_presence(entries, now);
    if entries.contains_key(&key) || entries.len() < limit {
        entries.insert(key, now);
    }
}

fn record_presence(key: (i64, i64)) {
    insert_presence(
        &mut PRESENCE.lock().unwrap(),
        key,
        Instant::now(),
        MAX_PRESENCE_ENTRIES,
    );
}

/// account_id -> model -> cache key (epoch ms). Bumped by `Hub::invalidate_cache`.
static CACHE_KEYS: LazyLock<Mutex<HashMap<i64, HashMap<String, i64>>>> =
    LazyLock::new(Default::default);
static BOOT_MS: LazyLock<i64> = LazyLock::new(|| chrono::Utc::now().timestamp_millis());

pub fn cache_keys(account_id: i64) -> Value {
    let m = CACHE_KEYS.lock().unwrap();
    let get = |k: &str| {
        m.get(&account_id)
            .and_then(|h| h.get(k))
            .copied()
            .unwrap_or(*BOOT_MS)
    };
    json!({ "label": get("label"), "inbox": get("inbox"), "team": get("team") })
}

pub struct PresenceSnapshot(HashMap<(i64, i64), Instant>);
impl PresenceSnapshot {
    pub fn is_online(&self, account_id: i64, user_id: i64) -> bool {
        self.0
            .get(&(account_id, user_id))
            .is_some_and(|t| t.elapsed() < PRESENCE_TTL)
    }
    /// Contacts with a live widget session (OnlineStatusTracker.get_available_contact_ids). Contacts are keyed by negative id.
    pub fn online_contact_ids(&self, account_id: i64) -> Vec<i64> {
        self.0
            .iter()
            .filter(|((a, id), t)| {
                *a == account_id && *id < 0 && t.elapsed() < CONTACT_PRESENCE_TTL
            })
            .map(|((_, id), _)| -id)
            .collect()
    }
}
pub fn presence_snapshot() -> PresenceSnapshot {
    let mut entries = PRESENCE.lock().unwrap();
    prune_presence(&mut entries, Instant::now());
    PresenceSnapshot(entries.clone())
}

impl Hub {
    pub fn with_db(db: PgPool) -> Self {
        Self {
            db: Some(db),
            ..Self::default()
        }
    }

    fn notify_peers(&self, msg: Value) {
        let Some(db) = self.db.clone() else {
            return;
        };
        let Ok(payload) = serde_json::to_string(&msg) else {
            return;
        };
        // PostgreSQL NOTIFY hard limit is 8000 bytes; guard at 7500.
        if payload.len() > 7500 {
            return;
        }
        tokio::spawn(async move {
            let _ = sqlx::query("SELECT pg_notify('pulsar_cable_events', $1)")
                .bind(payload)
                .execute(&db)
                .await;
        });
    }

    fn broadcast_local(&self, streams: &[String], event: &str, data: &Value) {
        let map = self.streams.lock().unwrap();
        let mut seen = std::collections::HashSet::new();
        for s in streams {
            for (cid, tx, ident) in map.get(s).into_iter().flatten() {
                if seen.insert((*cid, ident.clone())) {
                    let msg =
                        json!({ "identifier": ident, "message": { "event": event, "data": data } });
                    let _ = tx.send(msg.to_string());
                }
            }
        }
    }

    /// Send `{event, data}` to every subscriber of each stream (pubsub tokens or `account_{id}`).
    pub fn broadcast(&self, streams: &[String], event: &str, data: Value) {
        self.broadcast_local(streams, event, &data);
        self.notify_peers(json!({
            "node": self.node_id,
            "kind": "broadcast",
            "streams": streams,
            "event": event,
            "data": data,
        }));
    }

    /// Broadcast to all agents of an account (stream `account_{id}`).
    pub fn to_account(&self, account_id: i64, event: &str, data: Value) {
        // contact.*, inbox.*, notification.* etc. also feed the async listeners (webhooks, automation).
        if !event.starts_with("account.") && !event.starts_with("presence.") {
            crate::events::publish(event, account_id, data.clone(), None);
        }
        self.broadcast(&[format!("account_{account_id}")], event, data);
    }

    /// Bump a cacheable model key (label|inbox|team) and notify dashboards.
    pub fn invalidate_cache(&self, account_id: i64, model: &str) {
        CACHE_KEYS
            .lock()
            .unwrap()
            .entry(account_id)
            .or_default()
            .insert(model.to_string(), chrono::Utc::now().timestamp_millis());
        self.notify_peers(json!({
            "node": self.node_id,
            "kind": "cache",
            "account_id": account_id,
            "model": model,
        }));
        self.to_account(
            account_id,
            "account.cache_invalidated",
            json!({ "cache_keys": cache_keys(account_id) }),
        );
    }

    /// Pubsub tokens of agents that are members of the inbox, plus account admins.
    pub async fn inbox_tokens(&self, db: &Db, account_id: i64, inbox_id: i64) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT DISTINCT u.pubsub_token FROM users u
             WHERE u.pubsub_token IS NOT NULL AND (
               u.id IN (SELECT user_id FROM inbox_members WHERE inbox_id = $2)
               OR u.id IN (SELECT user_id FROM account_users WHERE account_id = $1 AND role = 1))",
        )
        .bind(account_id)
        .bind(inbox_id)
        .fetch_all(db)
        .await
        .unwrap_or_default()
    }

    /// Conversation/message event to inbox agents + the contact's widget session.
    pub async fn to_inbox(
        &self,
        db: &Db,
        account_id: i64,
        inbox_id: i64,
        contact_inbox_id: Option<i64>,
        event: &str,
        data: Value,
    ) {
        let mut tokens = self.inbox_tokens(db, account_id, inbox_id).await;
        if let Some(ci) = contact_inbox_id {
            if let Ok(Some(t)) = sqlx::query_scalar::<_, Option<String>>(
                "SELECT pubsub_token FROM contact_inboxes WHERE id=$1",
            )
            .bind(ci)
            .fetch_one(db)
            .await
            {
                tokens.push(t);
            }
        }
        self.broadcast(&tokens, event, data);
    }

    /// Conversation/message event scoped by custom-role permissions (#16900) and slim contact payloads (#16908).
    #[allow(clippy::too_many_arguments)]
    pub async fn to_conversation(
        &self,
        db: &Db,
        account_id: i64,
        conv_id: i64,
        inbox_id: i64,
        contact_inbox_id: Option<i64>,
        assignee_id: Option<i64>,
        assignee_bot_id: Option<i64>,
        event: &str,
        data: Value,
        changed: Option<&Value>,
    ) {
        let agents: Vec<(i64, String, i32, Option<Vec<String>>)> = sqlx::query_as(
            "SELECT DISTINCT u.id::bigint, u.pubsub_token, au.role, CASE WHEN au.custom_role_id IS NULL THEN NULL ELSE COALESCE(cr.permissions::text[], ARRAY[]::text[]) END
             FROM users u
             JOIN account_users au ON au.user_id = u.id AND au.account_id = $1
             LEFT JOIN custom_roles cr ON cr.id = au.custom_role_id AND cr.account_id = au.account_id
             WHERE u.pubsub_token IS NOT NULL AND (
               au.role = 1 OR u.id IN (SELECT user_id FROM inbox_members WHERE inbox_id = $2)
             )",
        )
        .bind(account_id)
        .bind(inbox_id)
        .fetch_all(db)
        .await
        .unwrap_or_default();

        let participant_ids: std::collections::HashSet<i64> = sqlx::query_scalar::<_, i64>(
            "SELECT user_id::bigint FROM conversation_participants WHERE conversation_id = $1 AND account_id = $2",
        )
        .bind(conv_id)
        .bind(account_id)
        .fetch_all(db)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();

        let prev_assignee = (event == "assignee.changed")
            .then_some(changed)
            .flatten()
            .filter(|c| c.get("previous_assignee_id").is_some())
            .map(|c| c.get("previous_assignee_id").and_then(Value::as_i64));

        let mut mentioned_ids = std::collections::HashSet::new();
        if event == "message.created"
            && data["private"].as_bool() == Some(true)
            && let Some(content) = data["content"].as_str()
            && content.contains("mention://")
        {
            for uid in crate::listeners::notifications::mention_ids(content, "user") {
                mentioned_ids.insert(uid);
            }
            let tids = crate::listeners::notifications::mention_ids(content, "team");
            if !tids.is_empty() {
                let team_uids: Vec<i64> = sqlx::query_scalar(
                    "SELECT tm.user_id::bigint FROM team_members tm
                     JOIN teams t ON t.id = tm.team_id
                     WHERE t.account_id = $1 AND tm.team_id = ANY($2)",
                )
                .bind(account_id)
                .bind(&tids)
                .fetch_all(db)
                .await
                .unwrap_or_default();
                mentioned_ids.extend(team_uids);
            }
        }

        let mut agent_tokens = Vec::new();
        for (uid, tok, role, perms) in &agents {
            let perms_slice = perms.as_deref();
            let is_participant = participant_ids.contains(uid);
            let allowed_now = agent_permitted_for_conversation(
                perms_slice,
                *role,
                *uid,
                assignee_id,
                assignee_bot_id,
                is_participant,
            );
            let revoked_access = !allowed_now
                && prev_assignee.is_some_and(|prev| {
                    agent_permitted_for_conversation(
                        perms_slice,
                        *role,
                        *uid,
                        prev,
                        assignee_bot_id,
                        is_participant,
                    )
                });
            let joins_via_mention = !allowed_now
                && mentioned_ids.contains(uid)
                && agent_permitted_for_conversation(
                    perms_slice,
                    *role,
                    *uid,
                    assignee_id,
                    assignee_bot_id,
                    true,
                );
            if (allowed_now || revoked_access || joins_via_mention) && !agent_tokens.contains(tok) {
                agent_tokens.push(tok.clone());
            }
        }
        if !agent_tokens.is_empty() {
            self.broadcast(&agent_tokens, event, data.clone());
        }

        let Some(ci) = contact_inbox_id else { return };
        let Some(contact_data) = contact_event_payload(event, &data) else {
            return;
        };
        let contact_tokens = contact_session_tokens(db, account_id, ci, event).await;
        if !contact_tokens.is_empty() {
            self.broadcast(&contact_tokens, event, contact_data);
        }
    }

    pub async fn presence_payload(db: &Db, account_id: i64) -> Value {
        let snap = presence_snapshot();
        let rows: Vec<(i64, i32)> =
            sqlx::query_as("SELECT user_id, availability FROM account_users WHERE account_id = $1")
                .bind(account_id)
                .fetch_all(db)
                .await
                .unwrap_or_default();
        let users: serde_json::Map<String, Value> = rows
            .into_iter()
            .filter(|(uid, _)| snap.is_online(account_id, *uid))
            .map(|(uid, a)| (uid.to_string(), json!(crate::auth::availability_name(a))))
            .collect();
        let contacts: serde_json::Map<String, Value> = snap
            .0
            .iter()
            .filter(|((a, id), t)| {
                *a == account_id && *id < 0 && t.elapsed() < CONTACT_PRESENCE_TTL
            })
            .map(|((_, id), _)| ((-id).to_string(), json!("online")))
            .collect();
        json!({ "account_id": account_id, "users": users, "contacts": contacts })
    }

    pub async fn broadcast_presence(&self, db: &Db, account_id: i64) {
        let data = Self::presence_payload(db, account_id).await;
        self.to_account(account_id, "presence.update", data);
    }

    fn subscribe(&self, stream: String, cid: u64, tx: Tx, ident: String) -> bool {
        let mut streams = self.streams.lock().unwrap();
        let subscribers = streams.entry(stream).or_default();
        if subscribers.iter().any(|(c, _, i)| *c == cid && *i == ident) {
            return false;
        }
        subscribers.push((cid, tx, ident));
        true
    }

    fn unsubscribe(&self, cid: u64, ident: &str) {
        let mut streams = self.streams.lock().unwrap();
        streams
            .values_mut()
            .for_each(|v| v.retain(|(c, _, i)| *c != cid || i != ident));
        streams.retain(|_, v| !v.is_empty());
    }

    fn drop_conn(&self, cid: u64) {
        let mut m = self.streams.lock().unwrap();
        m.values_mut().for_each(|v| v.retain(|(c, _, _)| *c != cid));
        m.retain(|_, v| !v.is_empty());
    }
}

/// Listen for remote node broadcasts/presence/cache events over PostgreSQL `LISTEN/NOTIFY`.
pub fn spawn_pg_fanout(hub: Hub, db: PgPool) {
    tokio::spawn(async move {
        loop {
            let Ok(mut listener) = sqlx::postgres::PgListener::connect_with(&db).await else {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            };
            if listener.listen("pulsar_cable_events").await.is_err() {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            while let Ok(notif) = listener.recv().await {
                let Ok(v) = serde_json::from_str::<Value>(notif.payload()) else {
                    continue;
                };
                if v["node"].as_str() == Some(&hub.node_id) {
                    continue;
                }
                match v["kind"].as_str() {
                    Some("broadcast") => {
                        let streams: Vec<String> = v["streams"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|s| s.as_str().map(str::to_string))
                            .collect();
                        if let Some(event) = v["event"].as_str() {
                            hub.broadcast_local(&streams, event, &v["data"]);
                        }
                    }
                    Some("presence") => {
                        if let (Some(a), Some(eid)) =
                            (v["account_id"].as_i64(), v["entity_id"].as_i64())
                        {
                            record_presence((a, eid));
                        }
                    }
                    Some("cache") => {
                        if let (Some(a), Some(model)) =
                            (v["account_id"].as_i64(), v["model"].as_str())
                        {
                            CACHE_KEYS
                                .lock()
                                .unwrap()
                                .entry(a)
                                .or_default()
                                .insert(model.to_string(), chrono::Utc::now().timestamp_millis());
                        }
                    }
                    _ => {}
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub async fn ws_handler(State(st): State<AppState>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(64 * 1024)
        .max_frame_size(64 * 1024)
        .protocols(["actioncable-v1-json", "actioncable-unsupported"])
        .on_upgrade(move |socket| conn(st, socket))
}

/// Resolved subscriber: an agent (user) or a widget contact.
enum Who {
    User { id: i64, account: Option<i64> },
    Contact { id: i64, account: i64 },
}

async fn conn(st: AppState, socket: WebSocket) {
    let cid = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if sink.send(Message::Text(m.into())).await.is_err() {
                break;
            }
        }
    });
    let _ = tx.send(json!({ "type": "welcome" }).to_string());
    let ping_tx = tx.clone();
    let pinger = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if ping_tx
                .send(
                    json!({ "type": "ping", "message": chrono::Utc::now().timestamp() })
                        .to_string(),
                )
                .is_err()
            {
                break;
            }
        }
    });

    let mut subs: HashMap<String, Who> = HashMap::new();
    while let Some(Ok(msg)) = stream.next().await {
        let text = match msg {
            Message::Text(text) => text,
            Message::Close(_) => break,
            _ => continue,
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let ident = v["identifier"].as_str().unwrap_or_default().to_string();
        if ident.len() > MAX_IDENTIFIER_BYTES {
            continue;
        }
        let params: Value = serde_json::from_str(&ident).unwrap_or_default();
        match v["command"].as_str() {
            Some("subscribe")
                if !subscription_allowed(subs.len(), &ident, subs.contains_key(&ident)) =>
            {
                let _ = tx.send(
                    json!({ "identifier": ident, "type": "reject_subscription" }).to_string(),
                );
            }
            Some("subscribe") => match resolve(&st.db, &params).await {
                Some(who) => {
                    let token = params["pubsub_token"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    st.hub.subscribe(token, cid, tx.clone(), ident.clone());
                    if let Who::User {
                        account: Some(a), ..
                    } = who
                    {
                        st.hub
                            .subscribe(format!("account_{a}"), cid, tx.clone(), ident.clone());
                    }
                    let _ = tx.send(
                        json!({ "identifier": ident, "type": "confirm_subscription" }).to_string(),
                    );
                    heartbeat(&st, &who, &params).await;
                    subs.insert(ident, who);
                }
                None => {
                    let _ = tx.send(
                        json!({ "identifier": ident, "type": "reject_subscription" }).to_string(),
                    );
                }
            },
            Some("message") => {
                if let Some(who) = subs.get(&ident) {
                    let data: Value = serde_json::from_str(v["data"].as_str().unwrap_or("{}"))
                        .unwrap_or_default();
                    if data["action"] == "update_presence" {
                        heartbeat(&st, who, &params).await;
                    }
                }
            }
            Some("unsubscribe") => {
                subs.remove(&ident);
                st.hub.unsubscribe(cid, &ident);
            }
            _ => {}
        }
    }
    st.hub.drop_conn(cid);
    pinger.abort();
    writer.abort();
}

async fn resolve(db: &Db, p: &Value) -> Option<Who> {
    let token = p["pubsub_token"].as_str()?;
    let as_i64 = |v: &Value| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    };
    if let Some(uid) = as_i64(&p["user_id"]) {
        let account = as_i64(&p["account_id"]);
        // A user's personal stream spans accounts, including subscriptions without account_id.
        sqlx::query_scalar::<_, i64>(
            "SELECT u.id::bigint FROM users u WHERE u.pubsub_token=$1 AND u.id=$2
             AND ($3::bigint IS NULL OR EXISTS (
                 SELECT 1 FROM account_users WHERE user_id=u.id AND account_id=$3))
             AND (u.otp_required_for_login IS TRUE OR NOT EXISTS (
                 SELECT 1 FROM account_users au JOIN accounts a ON a.id=au.account_id
                 WHERE au.user_id=u.id AND a.settings->>'enforce_mfa'='true'))",
        )
        .bind(token)
        .bind(uid)
        .bind(account)
        .fetch_optional(db)
        .await
        .ok()??;
        Some(Who::User { id: uid, account })
    } else {
        let (cid, account): (i64, i64) = sqlx::query_as(
            "SELECT c.id::bigint, c.account_id::bigint FROM contact_inboxes ci JOIN contacts c ON c.id = ci.contact_id WHERE ci.pubsub_token=$1",
        )
        .bind(token)
        .fetch_optional(db)
        .await
        .ok()??;
        Some(Who::Contact { id: cid, account })
    }
}

async fn heartbeat(st: &AppState, who: &Who, params: &Value) {
    let (key, account) = match who {
        Who::User {
            id,
            account: Some(a),
        } => ((*a, *id), *a),
        Who::Contact { id, account } => ((*account, -*id), *account),
        _ => return,
    };
    record_presence(key);
    st.hub.notify_peers(json!({
        "node": st.hub.node_id,
        "kind": "presence",
        "account_id": account,
        "entity_id": key.1,
    }));
    let mut data = Hub::presence_payload(&st.db, account).await;
    if let Who::User { id, .. } = who {
        let wp: Option<(bool, bool)> = sqlx::query_as(&format!(
            "SELECT {} FROM account_users au WHERE user_id=$1 AND account_id=$2",
            crate::common::work_pref_cols("au")
        ))
        .bind(id)
        .bind(account)
        .fetch_optional(&st.db)
        .await
        .ok()
        .flatten();
        if let Some((c, k)) = wp {
            data["work_preferences"] = json!({ "accepts_conversations": c, "accepts_calls": k });
        }
    } else {
        data.as_object_mut().unwrap().remove("contacts");
    }
    let token = params["pubsub_token"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    st.hub.broadcast(&[token], "presence.update", data);
}

/// Checks whether an agent (or custom-role agent) may receive realtime events for a conversation.
pub(crate) fn agent_permitted_for_conversation(
    perms: Option<&[String]>,
    role: i32,
    user_id: i64,
    assignee_id: Option<i64>,
    assignee_bot_id: Option<i64>,
    is_participant: bool,
) -> bool {
    if role == 1 {
        return true;
    }
    let Some(p) = perms else {
        return true;
    };
    let has = |k: &str| p.iter().any(|x| x == k);
    if has("conversation_manage") || assignee_id == Some(user_id) {
        return true;
    }
    if has("conversation_unassigned_manage") && assignee_id.is_none() && assignee_bot_id.is_none() {
        return true;
    }
    has("conversation_participating_manage") && is_participant
}

fn pick_fields(src: &Value, keys: &[&str]) -> Value {
    let mut out = serde_json::Map::new();
    for key in keys {
        if let Some(val) = src.get(*key) {
            out.insert((*key).to_string(), val.clone());
        }
    }
    Value::Object(out)
}

/// Builds the contact-safe realtime payload, hiding internal notes, activity messages, and internal conversation fields.
pub(crate) fn contact_event_payload(event: &str, data: &Value) -> Option<Value> {
    if event.starts_with("message.") {
        if data["private"].as_bool() == Some(true) || data["message_type"].as_i64() == Some(2) {
            return None;
        }
        return Some(pick_fields(
            data,
            &[
                "id",
                "content",
                "account_id",
                "conversation_id",
                "inbox_id",
                "message_type",
                "content_type",
                "content_attributes",
                "created_at",
                "attachments",
                "sender",
                "echo_id",
            ],
        ));
    }
    if matches!(
        event,
        "conversation.updated" | "assignee.changed" | "team.changed"
    ) {
        return None;
    }
    if event.starts_with("conversation.") {
        return Some(pick_fields(
            data,
            &[
                "id",
                "account_id",
                "inbox_id",
                "status",
                "timestamp",
                "created_at",
                "contact_last_seen_at",
                "agent_last_seen_at",
                "unread_count",
            ],
        ));
    }
    Some(data.clone())
}

async fn contact_session_tokens(
    db: &Db,
    account_id: i64,
    contact_inbox_id: i64,
    event: &str,
) -> Vec<String> {
    let row: Option<(i64, Option<String>, Option<bool>, Option<String>)> = sqlx::query_as(
        "SELECT ci.contact_id::bigint, ci.pubsub_token, pulsar_session_verified(ci.verified_identifier, ci.hmac_verified, c.identifier, c.verified_attributes), i.channel_type
         FROM contact_inboxes ci
         JOIN inboxes i ON i.id = ci.inbox_id
         LEFT JOIN contacts c ON c.id = ci.contact_id
         WHERE ci.id = $1 AND i.account_id = $2",
    )
    .bind(contact_inbox_id)
    .bind(account_id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    let Some((contact_id, token, hmac_verified, channel_type)) = row else {
        return Vec::new();
    };
    if event == "conversation.updated" && channel_type.as_deref() == Some("Channel::WebWidget") {
        return Vec::new();
    }
    if hmac_verified == Some(true) {
        return sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT ci.pubsub_token
             FROM contact_inboxes ci
             JOIN inboxes i ON i.id = ci.inbox_id
             JOIN contacts c ON c.id = ci.contact_id AND c.account_id = i.account_id
             WHERE ci.contact_id = $1 AND pulsar_session_verified(ci.verified_identifier, ci.hmac_verified, c.identifier, c.verified_attributes) AND ci.pubsub_token IS NOT NULL
               AND i.account_id = $2",
        )
        .bind(contact_id)
        .bind(account_id)
        .fetch_all(db)
        .await
        .unwrap_or_else(|_| token.into_iter().collect());
    }
    token.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_role_permission_checks() {
        let unassigned_only = vec!["conversation_unassigned_manage".to_string()];
        assert!(agent_permitted_for_conversation(
            Some(&unassigned_only),
            0,
            7,
            None,
            None,
            false
        ));
        assert!(!agent_permitted_for_conversation(
            Some(&unassigned_only),
            0,
            7,
            Some(9),
            None,
            false
        ));
        assert!(agent_permitted_for_conversation(
            Some(&unassigned_only),
            0,
            7,
            Some(7),
            None,
            false
        ));
        assert!(agent_permitted_for_conversation(
            Some(&unassigned_only),
            1,
            7,
            Some(9),
            None,
            false
        ));

        let participating = vec!["conversation_participating_manage".to_string()];
        assert!(agent_permitted_for_conversation(
            Some(&participating),
            0,
            7,
            Some(9),
            None,
            true
        ));
        assert!(!agent_permitted_for_conversation(
            Some(&participating),
            0,
            7,
            Some(9),
            None,
            false
        ));
    }

    #[test]
    fn empty_custom_role_has_no_unassigned_access() {
        assert!(!agent_permitted_for_conversation(
            Some(&[]),
            0,
            7,
            None,
            None,
            false
        ));
        assert!(agent_permitted_for_conversation(
            None, 0, 7, None, None, false
        ));
    }

    #[tokio::test]
    #[ignore = "requires a disposable PORTAL_TEST_DATABASE_URL"]
    async fn realtime_respects_account_mfa() -> anyhow::Result<()> {
        let db = crate::tenant::Db::new(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(1)
                .connect(&std::env::var("PORTAL_TEST_DATABASE_URL")?)
                .await?,
            false,
        );
        sqlx::raw_sql(
            r#"
            CREATE TEMP TABLE users(id bigint, pubsub_token text, otp_required_for_login bool);
            CREATE TEMP TABLE accounts(id bigint, settings jsonb);
            CREATE TEMP TABLE account_users(user_id bigint, account_id bigint);
            INSERT INTO users VALUES (1, 'fixture', false);
            INSERT INTO accounts VALUES (2, '{"enforce_mfa":true}');
            INSERT INTO account_users VALUES (1,2);
        "#,
        )
        .execute(&db)
        .await?;
        let mut p = json!({"pubsub_token":"fixture", "user_id":1, "account_id":2});
        assert!(resolve(&db, &p).await.is_none());
        p["account_id"] = Value::Null;
        assert!(resolve(&db, &p).await.is_none());
        sqlx::query("UPDATE pg_temp.users SET otp_required_for_login = true")
            .execute(&db)
            .await?;
        p["account_id"] = json!(2);
        assert!(resolve(&db, &p).await.is_some());
        p["account_id"] = json!(3);
        assert!(resolve(&db, &p).await.is_none());
        Ok(())
    }

    #[test]
    fn subscription_limits_and_unsubscribe_remove_streams() {
        let hub = Hub::default();
        let (tx, _) = unbounded_channel();
        assert!(hub.subscribe("token".into(), 1, tx.clone(), "one".into()));
        assert!(!hub.subscribe("token".into(), 1, tx.clone(), "one".into()));
        hub.unsubscribe(1, "one");
        assert!(hub.streams.lock().unwrap().is_empty());
        assert!(hub.subscribe("token".into(), 1, tx, "one".into()));
        assert!(!subscription_allowed(MAX_SUBSCRIPTIONS, "next", false));
        assert!(!subscription_allowed(
            0,
            &"a".repeat(MAX_IDENTIFIER_BYTES + 1),
            false
        ));
        assert!(!subscription_allowed(0, "duplicate", true));
        assert!(subscription_allowed(0, "valid", false));
    }

    #[test]
    fn presence_prunes_expired_entries() {
        let now = Instant::now();
        let mut entries = HashMap::from([
            ((1, 1), now - PRESENCE_TTL - Duration::from_secs(1)),
            ((1, -2), now - CONTACT_PRESENCE_TTL - Duration::from_secs(1)),
            ((1, 3), now),
        ]);
        prune_presence(&mut entries, now);
        assert_eq!(entries.len(), 1);
        assert!(entries.contains_key(&(1, 3)));
    }

    #[test]
    fn presence_cap_allows_existing_heartbeat_but_not_new_entries() {
        let now = Instant::now();
        let mut entries = HashMap::from([((1, 1), now - Duration::from_secs(1))]);
        insert_presence(&mut entries, (1, 2), now, 1);
        assert!(!entries.contains_key(&(1, 2)));
        insert_presence(&mut entries, (1, 1), now, 1);
        assert_eq!(entries[&(1, 1)], now);
    }

    #[test]
    fn contact_event_payload_hides_private_and_internal_fields() {
        assert!(
            contact_event_payload(
                "message.created",
                &json!({"id": 1, "private": true, "message_type": 1, "content": "secret"})
            )
            .is_none()
        );
        assert!(
            contact_event_payload(
                "message.created",
                &json!({"id": 2, "private": false, "message_type": 2, "content": "assigned"})
            )
            .is_none()
        );
        let pub_msg = contact_event_payload(
            "message.created",
            &json!({"id": 3, "private": false, "message_type": 1, "content": "hi", "internal_note": "x"}),
        )
        .unwrap();
        assert_eq!(pub_msg["id"], 3);
        assert!(pub_msg.get("internal_note").is_none());

        assert!(contact_event_payload("conversation.updated", &json!({"id": 9})).is_none());
        let status_ev = contact_event_payload(
            "conversation.status_changed",
            &json!({"id": 9, "status": "resolved", "meta": {"assignee": {"id": 1}}, "labels": ["vip"]}),
        )
        .unwrap();
        assert_eq!(status_ev["status"], "resolved");
        assert!(status_ev.get("meta").is_none());
        assert!(status_ev.get("labels").is_none());
    }
}
