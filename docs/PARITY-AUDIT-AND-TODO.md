# Chatwoot -> Pulsar Parity Audit & TODO

> Audit baseline: `pulsar` `develop` vs reference `/Users/beyondb/Halim/Projects/CEG/prjtss/references/chatwoot` (`be0edf5b33`, post-`v4.21.0`, schema `20261215125127`).
> Shipped frontend verification via REA CLI (`rea analyze-javascript-application web/build/client --json`).

---

## 1. Audit Evidence & Codebase Metrics

### REA Static Bundle Evidence (`web/build/client`)

- **Evidence ID**: `ev_4c9ebee020db319425de2f645d9a55be2241098d381ee574461c4470869af5aa`
- **Container SHA-256**: `e316afd2e109141ab76e1ce4bc1f9291566ddcb2f0e108fe39ccd5b72720b632`
- **Provider**: `rea-javascript-application` (`v1`)
- **Measured bundle statistics**:
  - `155` relevant files inspected (`154` JS chunks + `sdk.js`, plus `index.html`)
  - `2,546,626` text bytes read, `458,810` AST nodes visited
  - `0` parse failures, `0` skipped JS files, `0` invalid UTF-8 files, `0` integrity contradictions
- **Explicit REA limitations**: CommonJS/ESM bindings were recovered statically from inert text; bundle bootstrap code was never executed, and unavailable facts remain explicit rather than treated as absence.

### Codebase Size Breakdown (Raw vs Production Code)

| Layer | Chatwoot (Reference) | Pulsar (Rewrite) | Ratio & Notes |
| --- | --- | --- | --- |
| **Backend total** | `3,722` files · `301,161` LOC (`.rb`/`.erb`/`.jbuilder`/`.rake`) | `65` files · `48,298` LOC (`src/*.rs`) | **6.2x** raw LOC (`511` Axum `.route()` calls / `508` unique patterns / ~`1,411` verb bindings) |
| **Backend non-test, non-migration** | `2,282` files · `119,006` LOC (excl. `1,212` `spec/` files = `176,176` LOC & `228` `db/` files = `5,979` LOC) | `65` files · `48,298` LOC (`src/` includes unit tests + SQL + handlers + serializers) | **2.46x** production LOC |
| **Frontend total** | `2,541` files · `334,067` LOC (`.vue`/`.js`/`.ts`/`.scss`/`.css` in `app/javascript`) | `155` files · `25,797` LOC (`.ts`/`.tsx`/`.css` in `web/app`) | **12.9x** raw LOC |
| **Frontend non-test, non-storybook** | `1,813` files · `230,814` LOC (excl. `631` tests/specs = `96,092` LOC & `97` Storybook = `7,161` LOC; includes `183` legacy components + `226` Vuex/API clients) | `155` files · `25,797` LOC (`92` routes = `17,266` LOC, `53` components = `7,243` LOC, `6` lib = `435` LOC, `4` root = `853` LOC; `167` `route()` entries) | **8.9x** non-test LOC (single unified React UI vs Vue dual legacy + Next + Vuex SFCs) |
| **Locale JSON files** | `2,648` files (`57` languages) | `47` `en/` modules + `56` synced non-English runtime bundles (`57` total incl. `5` RTL: `ar`, `fa`, `he`, `ur`, `ur_IN`) | Synced via `tools/sync-locales.mjs` -> `web/public/i18n/` + `web/app/lib/locales.generated.ts` |

---

## 2. Sudah Diconvert (Done Inventory)

### 2.1 Auth, Sessions, MFA, SAML SSO, Onboarding & Accounts

- **Rust (`src/`)**:
  - `src/auth.rs` (`1,210` LOC): `devise_token_auth` sessions (`/auth/sign_in`, `/auth/sign_out`, `/auth/validate_token`), `bcrypt` parity, `api_access_token`, feature flag bitmasks, `/api/v1/profile`, notifications & availability.
  - `src/mfa.rs` (`488` LOC): TOTP RFC-6238 enrollment/verification, encrypted secrets, YAML backup codes.
  - `src/saml.rs` (`405` LOC): IdP XML metadata parsing, `/api/v1/accounts/{id}/saml_settings`, `/auth/saml_login`.
  - `src/registration.rs` (`552` LOC): `/auth` signup, confirmation, resend confirmation, password reset (`/auth/password`).
  - `src/account_more.rs` (`469` LOC): account CRUD, branded email layout, `/api/v1/accounts/{id}` settings.
- **React Router (`web/app/`)**:
  - `routes/login.tsx` (email/password + inline MFA + SAML SSO button), `routes/login.sso.tsx`, `routes/auth.signup.tsx`, `routes/auth.confirmation.tsx`, `routes/auth.verify-email.tsx`, `routes/auth.reset.tsx`, `routes/auth.password-edit.tsx`, `routes/installation.onboarding.tsx`, `routes/r2/onboarding.tsx`, `routes/r2/onboarding-inbox-setup.tsx`, `routes/settings/account.tsx`, `routes/settings/profile.tsx`, `routes/settings/r1/security*.tsx`, `routes/settings/r1/profile-mfa.tsx`, `routes/settings/r1/suspended.tsx`, `routes/settings/r1/no-accounts.tsx`, `components/next/AuthShell.tsx`.

### 2.2 Conversations, Messages, Drafts, Attachments, Search & Realtime

- **Rust (`src/`)**:
  - `src/conversations.rs` (`3,017` LOC): conversation list/meta/filters/search, labels, assignments, participants, snooze/resolve/mute, toggle priority/typing, transcript email, drafts (`migrations/0004_pulsar_draft_messages.sql`), messages/attachments, translate hooks.
  - `src/cable.rs` (`367` LOC): `/cable` ActionCable-compatible WebSocket hub & presence tracking.
  - `src/storage.rs` (`869` LOC): Rails ActiveStorage-compatible disk storage, signed IDs & direct uploads.
  - `src/events.rs` (`158` LOC): durable async dispatcher (`migrations/0005_pulsar_events.sql`).
- **React Router (`web/app/`)**:
  - `routes/inbox.tsx`, `routes/inbox-view.tsx`, `routes/r2/custom-view.tsx`, `routes/r2/search.tsx`.
  - `components/next/RichTextEditor.tsx` (dual-mode zero-dependency WYSIWYG `contentEditable` + Markdown + Split editor with `htmlToMarkdown` <-> `renderSafeMarkdown` sync), `components/next/conversation/ReplyBox.tsx` (`/` canned responses, `@` mentions, emoji picker, Help Center article insert, browser `MediaRecorder` audio note, Reply/Private Note tabs, AI Copilot), `components/next/conversation/ConversationSidebar.tsx` (Accordion panels, macro execute, integration cards), `components/next/CommandBar.tsx` (`⌘K`), `components/next/KeyboardShortcutsModal.tsx` (`?`), `components/next/sidebar/*` (`Sidebar.tsx`, `SidebarAccountSwitcher.tsx`, `SidebarProfileMenu.tsx`).

### 2.3 Contacts, Companies, Custom Attributes & Filters

- **Rust (`src/`)**:
  - `src/contacts.rs` (`2,110` LOC): CRUD, filter, search, active presence, merge (`actions/contact_merges`), labels, notes, attachments, contact inboxes, custom attributes.
  - `src/companies.rs` (`1,581` LOC): companies CRUD, notes, contacts/conversations links, enrichments.
- **React Router (`web/app/`)**:
  - `routes/contacts.tsx`, `routes/contacts.detail.tsx`, `routes/companies.tsx`, `routes/companies.detail.tsx`, `routes/settings/attributes.tsx`, `routes/settings/r1/custom-filters` views.

### 2.4 All 12 Messaging Channels & Inbound/Outbound Listeners

- **Rust (`src/`)**:
  - Website Widget: `src/widget.rs` (`1,704` LOC) + `/sdk.js` + `/widget` + `/api/v1/widget/*`.
  - API Inbox: `src/public_api.rs` (`519` LOC) + `src/inboxes.rs` (`2,010` LOC) + `src/inbox_actions.rs` (`864` LOC).
  - Email (IMAP + SMTP + OAuth): `src/email_inbound.rs` (`546` LOC), `src/listeners/email_outbound.rs` (`191` LOC), `src/mailer.rs` (`93` LOC), `src/channels/social_oauth.rs` (`/google/*`, `/microsoft/*`).
  - WhatsApp Cloud & Calling: `src/channels/whatsapp.rs` (`1,192` LOC) + embedded signup / manual setup / access requests / outbound listener + `src/voice.rs` WhatsApp calls.
  - Twilio SMS & WhatsApp: `src/channels/twilio.rs` (`796` LOC) + `src/listeners/twilio_outbound.rs` (`152` LOC).
  - Bandwidth SMS: `src/channels/sms.rs` (`482` LOC) + `src/listeners/sms_outbound.rs` (`94` LOC).
  - Facebook Messenger: `src/channels/facebook.rs` (`569` LOC) (`/bot` webhook + outbound listener).
  - Instagram: `src/channels/instagram.rs` (`463` LOC) (`/webhooks/instagram` + OAuth + outbound listener).
  - Telegram: `src/channels/telegram.rs` (`535` LOC) + `src/listeners/telegram_outbound.rs` (`130` LOC).
  - LINE: `src/channels/line.rs` (`368` LOC) + `src/listeners/line_outbound.rs` (`99` LOC).
  - TikTok & Twitter/X: `src/channels/social_oauth.rs` (`714` LOC) (`/webhooks/tiktok`, `/webhooks/twitter`, OAuth & outbound listeners).
  - Voice / Twilio Voice: `src/voice.rs` (`1,362` LOC) (`/calls`, `/conference`, TwiML, announcements, routing, WhatsApp call hours/permissions).
- **React Router (`web/app/`)**:
  - `routes/settings/inboxes.tsx`, `routes/settings/inbox-new.tsx` (13 channel setup flows: website, facebook, whatsapp, sms, email, api, telegram, line, instagram, tiktok, twitter, voice, whatsapp_call), `routes/calls.tsx`.

### 2.5 Automation, Macros, SLA, Policies, CSAT, Campaigns, Webhooks, Notifications & Scheduler

- **Rust (`src/`)**:
  - `src/automation.rs` (`568` LOC) + `src/listeners/automation.rs` (`1,466` LOC): CRUD & async condition/action evaluator.
  - `src/sla.rs` (`1,037` LOC), `src/assignment_policies.rs` (`237` LOC), `src/capacity_policies.rs` (`619` LOC).
  - `src/bots.rs` (`710` LOC): campaigns (incl. analytics metrics/contacts), agent bots, dashboard apps.
  - `src/listeners/csat.rs` (`162` LOC), `src/listeners/webhooks.rs` (`244` LOC), `src/listeners/notifications.rs` (`547` LOC, in-app notifications + `conversation_participants` + agent email notifications), `src/listeners/dialogflow.rs` (`111` LOC).
  - `src/scheduler.rs` (`315` LOC): snooze reopen, auto-resolve, SLA evaluation, scheduled campaigns.
  - `src/settings.rs` (`1,791` LOC): canned responses, teams, labels, custom roles, audit logs, working hours, notification settings, integrations apps.
- **React Router (`web/app/`)**:
  - `routes/settings/{automation,macros,macro-editor,sla,capacity-policy,webhooks,agent-bots,canned,labels,teams,team-editor,agents,custom-roles,auditlogs,templates}.tsx`, `routes/r3/assignment-policy.tsx`, `routes/campaigns.tsx`, `routes/campaigns.whatsapp.tsx`, `routes/r2/campaigns-one-off.tsx`, `routes/survey.responses.tsx`.

### 2.6 Help Center Portals

- **Rust (`src/`)**: `src/help_center.rs` (`1,747` LOC) — portals, categories, locales, articles, `.md`, `/hc/{portal}/sitemap.xml`, public `/hc/{portal}/{locale}/*`, public API `/public/api/v1/portals/*`, bulk translate & article actions.
- **React Router (`web/app/`)**: `routes/help-center/index.tsx`, `routes/help-center/article-editor.tsx`.

### 2.7 Captain AI & Conversation Monitors

- **Rust (`src/`)**: `src/captain.rs` (`4,024` LOC) — assistants, inboxes, scenarios, documents (`pgvector`), responses, FAQ suggestions, bulk actions, message reports, agent sessions, copilot threads/messages/runs, custom tools, MCP servers, tools manifests, writing tasks, Firecrawl webhook; `src/monitors.rs` (`590` LOC).
- **React Router (`web/app/`)**: `routes/captain/{assistants,assistant-detail,documents,responses,tools,preferences,nav}.tsx`, `routes/reports.monitors.tsx`, `routes/reports.monitor-detail.tsx`.

### 2.8 Third-Party Integrations

- **Rust (`src/`)**: `src/integrations/{mod,linear,notion,stripe}.rs`, `src/slack.rs` (`480` LOC, incl. `/slack_uploads`), `src/shopify.rs` (`1,110` LOC), `src/dyte.rs` (`631` LOC), `src/conversations.rs` (Google Translate).
- **React Router (`web/app/`)**: `routes/settings/integrations/{slack,linear,stripe,notion,shopify,google-translate,hook-detail}.tsx`, `routes/settings/r1/integrations.tsx`, `routes/settings/r1/dashboard-apps.tsx`, `routes/shopify.select-account.tsx`.

### 2.9 Reports v2 & Live Reports

- **Rust (`src/`)**: `src/reports.rs` (`1,608` LOC) — `/api/v2/accounts/{id}/reports/*`, summary reports, live reports, `year_in_review`.
- **React Router (`web/app/`)**: `routes/reports.tsx`, `routes/reports.sla.tsx`, `components/next/reports/Live.tsx` (+ siblings), `components/next/charts/BarChart.tsx`.

### 2.10 Public API, Platform API, Widget, Data Imports/Exports, Super Admin

- **Rust (`src/`)**: `src/public_api.rs`, `src/platform.rs` (`647` LOC, incl. `email_channel_migrations`), `src/data_imports.rs` (`774` LOC), `src/data_exports.rs` (`322` LOC + `migrations/0006_data_exports.sql`), `src/super_admin.rs` (`1,855` LOC), `src/web.rs` (`126` LOC), `src/ar_encryption.rs` (`284` LOC), `src/main.rs` (`679` LOC, incl. `.well-known` Android/Apple links & enterprise limits).
- **React Router (`web/app/`)**: `routes/widget.tsx` (`641` LOC), `routes/r3/data-imports.tsx`, `routes/r3/data-import-detail.tsx`, `routes/super-admin/{sign-in,layout,dashboard,accounts,users,configs,resources,instance-status}.tsx`, `routes/settings/billing.tsx`.

---

## 3. TODO — Parity Status

### P0 — Core Runtime Listeners & Horizontal Scaling

- [x] **Port `reporting_event_listener` (`INSERT INTO reporting_events`)**: Implemented in `src/listeners/reporting_events.rs` recording `first_response`, `reply_time`, `conversation_resolved`, `conversation_bot_resolved`, and `conversation_bot_handoff` on live `message.created` and `conversation.status_changed` events.
- [x] **Port `agent_bot_listener` webhook dispatcher**: Implemented in `src/listeners/agent_bots.rs` reusing SSRF-safe signed webhook delivery (`src/listeners/webhooks.rs`) for active bots in `agent_bot_inboxes`.
- [x] **Port `captain_listener` auto-reply dispatcher**: Implemented in `src/listeners/captain.rs` answering incoming unassigned messages via linked Captain assistants & Knowledge Base FAQs, with `[HANDOFF]` escalation to `open`.
- [x] **Multi-node WebSocket, presence & rate-limit backend**: Implemented PostgreSQL `LISTEN/NOTIFY` ActionCable fan-out (`pulsar_cable_events` in `src/cable.rs`) and atomic `pulsar_rate_limits` window counter (`PULSAR_MULTI_NODE=1` in `src/auth.rs`, `migrations/0007_parity_extras.sql`).

### P1 — Channel, Delivery & Auth Parity

- [x] **Inbound Email HTTP webhooks (`app/mailboxes/*`)**: Implemented ActionMailbox webhook routes for Mailgun, SendGrid, Postmark, Mandrill, generic relay, and Amazon SES/SNS in `src/email_inbound.rs`.
- [x] **Web Push + FCM push delivery + Service Worker**: Implemented native RFC 8291 (`aes128gcm`) & RFC 8292 (VAPID ES256) Web Push encryption (`src/web_push.rs`), `/api` `vapid_public_key` derivation, `/sw.js` push Service Worker (`web/public/sw.js` mounted in `src/main.rs`), `PushManager` subscribe/unsubscribe in `web/app/routes/settings/profile.tsx`, endpoint-aware `DELETE /api/v1/notification_subscriptions`, and 404/410 stale subscription pruning in `src/listeners/notifications.rs`.
- [x] **SLA policy attachment (`add_sla` automation & conversation `sla_policy_id`) & real `muted` state**: Populated `sla_policy_id` and contact-backed `muted` across `conv_json` / `convs_json_batch`, added `sla_policy_id` updates & `add_sla` automation action (`src/conversations.rs`, `src/listeners/automation.rs`), and added `previous_assignee_id` + team member mention scope in `src/listeners/notifications.rs`.
- [x] **Agent confirmation resend (`POST /api/v1/profile/resend_confirmation`)**: Generates fresh `confirmation_token`, stamps `confirmation_sent_at`, and dispatches confirmation email for unconfirmed accounts (`src/auth.rs` + `src/registration.rs`).
- [x] **Agent Google / OmniAuth login (`devise_overrides/omniauth_callbacks`)**: Implemented `/omniauth/google_oauth2` and `/omniauth/google_oauth2/callback` (`src/auth.rs`), `ALLOWED_LOGIN_METHODS`/`google_oauth_enabled` (`src/web.rs`), and Google sign-in button (`web/app/routes/login.tsx`).
- [x] **Bandwidth SMS inbound media download**: Wired `webhooks::safe_fetch_bytes` into `src/channels/sms.rs` downloading MMS `media` URLs via `storage::attach_to_message`.
- [x] **24-hour messaging window (`can_reply?`) enforcement**: Implemented `conversations::within_messaging_window` gating automated CSAT survey (`src/listeners/csat.rs`) and auto-resolve messages (`src/scheduler.rs`).
- [x] **Agent invite onboarding email**: Updated `src/inboxes.rs` + `src/mailer.rs` to generate password-setup tokens (`auth::reset_digest`) and send invitation emails on new agent creation and bulk onboarding.
- [x] **Platform API SSO link & populated account deletion**: Implemented single-use `pulsar_sso_tokens` (`GET /platform/api/v1/users/{id}/login` -> `POST /auth/sso_exchange`) and transaction-safe cascading `account_delete` in `src/platform.rs` & `src/auth.rs`.
- [x] **Widget `identifier_hash` HMAC contact identity binding**: Unified `PATCH /api/v1/widget/contact` and `PATCH /api/v1/widget/contact/set_user` in `src/widget.rs` to enforce HMAC-SHA256 verification and persist `hmac_verified` & `contacts.identifier`.

### P2 — Frontend React Router Parity

- [x] **One-off / SMS campaign creation UI**: Implemented SMS creation modal (SMS/Twilio inbox selector, label audience checkboxes, optional schedule time) and shared channel tabs (`Live Chat`, `SMS`, `WhatsApp`) across `web/app/routes/r2/campaigns-one-off.tsx`, `campaigns.tsx`, and `campaigns.whatsapp.tsx`.
- [x] **Remaining Web Widget sub-views (`web/app/routes/widget.tsx`)**: Implemented `?view=unread-messages` drawer, proactive campaign banner preview/trigger, inline Help Center portal article search & Markdown reader, and Dyte video call join action.
- [x] **Year in Review UI**: Implemented `web/app/routes/reports.year-in-review.tsx` consuming `GET /api/v2/accounts/{id}/year_in_review` and wired into `routes.ts`, `reports.tsx`, and `Sidebar.tsx`.
- [x] **Dedicated Data Export detail route**: Implemented `web/app/routes/r3/data-export-detail.tsx` (`/settings/data/exports/:dataExportId`) and linked export rows in `web/app/routes/r3/data-imports.tsx`.
- [x] **Multi-language i18n translations & locale switcher**: Synced all 57 Chatwoot MIT locales (`56` non-English runtime bundles + `en`) via `tools/sync-locales.mjs`, generated `web/app/lib/locales.generated.ts`, added on-demand loader, English fallback, 5 RTL locales (`ar`, `fa`, `he`, `ur`, `ur_IN` setting `dir="rtl"`), `useLocale()`, and profile menu switcher in `SidebarProfileMenu.tsx`.
- [x] **Dual Rich WYSIWYG + Markdown + Split Editor**: Built zero-dependency `RichTextEditor.tsx` (`contentEditable` visual WYSIWYG <-> `htmlToMarkdown` <-> `renderSafeMarkdown` in `web/app/lib/markdown.ts`, supporting headings, bold, italic, strikethrough, code, links, blockquotes, and ordered/unordered lists) and integrated into `ReplyBox.tsx` and `article-editor.tsx`.

### P3 — Open Source Enterprise Core, Reports, Audio AI, Hardening & Test Suite

- [x] **Open Source Enterprise core edition**: Enabled self-hosted enterprise & core features (`custom_roles`, `sla`, `audit_logs`, `saml`, `captain_*`, `conversation_monitors`, `advanced_assignment`, `inbox_view`, etc.) in `features.json`, set `IS_ENTERPRISE: true` and `INSTALLATION_PRICING_PLAN: "open-source-enterprise"` (`src/web.rs`, `installation_defaults.json`), and `"Open Source Enterprise"` billing summary default (`src/main.rs`).
- [x] **Audio & Voice Call AI transcription (`audio_transcription_job`, `call_transcription_job`)**: Implemented `POST /conversations/{id}/messages/{message_id}/transcribe` and `POST /calls/{id}/transcribe` in `src/voice.rs` + `storage::read_first_audio_blob` via Whisper `/audio/transcriptions`.
- [x] **Custom domains & Cloudflare SSL checks (`ee/custom_domains`, `cloudflare_verification_job`)**: Implemented `/custom_domains` CRUD + `/verify` in `src/custom_domains.rs` (`pulsar_custom_domains` table, Cloudflare API & DNS-over-HTTPS TXT verification).
- [x] **Reports v2 parity & complete Reports UI (`drilldown`, `matrix`, `FRT`, `outgoing`)**: Implemented paginated `reports_drilldown` (`src/reports.rs`) and full drilldown + tabbed Matrix/FRT/Outgoing UI in `web/app/routes/reports.tsx`, alongside `bot_resolutions_count`, `bot_handoffs_count`, `summary_reports_channel`, `inbox_label_matrix`, `first_response_time_distribution`, and `outgoing_messages_count`.
- [x] **Set-based conversation serialization & 100% `ponytail:` cleanups**: Replaced N+1 conversation list queries with batched `convs_json_batch`, wired real ActiveStorage removal on `DELETE /contacts/{id}/avatar` (`src/contacts.rs`), added widget transcript per-account rate limit (`src/widget.rs`), upgraded `bcrypt_cached` to bounded FIFO (`src/auth.rs`), and cleaned all remaining stale stubs/comments.
- [x] **OpenAPI `/swagger`, RFC 8291 unit tests, Wave 6/7/8 & Bun suites**: Verified `/swagger`, `web_push` RFC 8291/8292 crypto tests (`cargo test --locked`), Bun tests/build, live integration `wave6-parity-todos.sh`, `wave7-enterprise-polish.sh`, and `wave8-100-parity.sh`.
- [ ] **Hosted Cloud SaaS Stripe checkout (`enterprise_checkout_stub`)**: Intentionally out of scope for self-hosted Open Source Enterprise deployments (`stripe_integration: false`).

### P4 — Chatwoot `v4.20.1` Upstream Sync (`1c5d15ff30`, schema `20261125100456`)

- [x] **Schema & Feature Flags (`migrations/0008_chatwoot_4_20.sql`, `features.json`)**: Added `conversations.last_message_at` + backfill, `captain_mcp_tools.review_state`, `channel_instagram.auth_type`/`configuration_id`/nullable `expires_at`, `channel_sms.secret`/`callback_auth_enforced`, dropped `captain_mcp_servers.tools_changed_at` & `vector_idx_knowledge_entries_embedding`, added 7 new indexes, and added `last_message_sort` (`feature_flags_ext_1` bit `131072`).
- [x] **Conversations `last_message_at`, Sort & Rate Limits (`src/conversations.rs`, `src/auth.rs`)**: Monotonic `last_message_at` updates on non-private messages, `last_message_at_asc`/`last_message_at_desc` sort gated on `last_message_sort`, and per-user per-account 60s window rate limits on `index` & `filter` returning `429` + `Retry-After`.
- [x] **Captain Scenarios & MCP Tool Review (`src/captain.rs`)**: Added `POST /captain/assistants/{id}/scenarios/tool_suggestions` & `POST /captain/mcp_servers/{id}/approve_tool`; replaced `tools_changed_at` with `review_state`/`approved_digest`/`needs_review` + `mcp_definition_digest`.
- [x] **Help Center & Data Imports (`src/help_center.rs`, `src/listeners/webhooks.rs`, `src/data_imports.rs`)**: Enforced 50,000 Unicode char article limit, added `/preview_token` + `?preview_token=` + `X-Robots-Tag: noindex`, `article.created`/`article.updated`/`article.deleted` webhooks, and `GET /data_imports/{id}/rejected_rows`.
- [x] **Channels & Integrations (`src/channels/sms.rs`, `src/channels/instagram.rs`, `src/shopify.rs`, `src/bots.rs`, `src/reports.rs`)**: Enforced Bandwidth SMS Basic Auth (`chatwoot:<secret>`), added Instagram unified login `/instagram/accounts` + `/instagram/connections`, added `/integrations/shopify_storefront_widget`, removed Cloud-only `/whatsapp/access_request`, exposed system agent bots cleanly, filtered `reports_bot_metrics` to bot senders, and added `document.hidden` polling guard in `Live.tsx`.
- [ ] **Cloud-only SaaS skips**: Billing `legal_compliance`, Shopify theme-app-extension packaging, and mailer `app` route scope remain intentionally excluded for self-hosted Pulsar.

### P5 — Chatwoot `v4.20.2`+ Upstream Sync (`d96d81a0b8`, no schema change)

- [x] **Version, Messages & Facebook Auth (`src/web.rs`, `src/conversations.rs`, `src/channels/facebook.rs`)**: Bumped `APP_VERSION` to `4.20.2`, enforced string-only `message_type` names + `Channel::Api` guard for `incoming` (`#16887`), and added `/me?fields=id` Facebook page access token ownership verification (`#16822`).
- [x] **Configurable CSAT Response Window (`src/inboxes.rs`, `src/widget.rs`, `src/public_api.rs`, `web/app/routes/widget.tsx`)**: Validated and persisted `csat_config.response_window_days`, enforced elapsed-second window checks with `csat_survey_expired` (`422`), and locked expired widget CSAT ratings (`#16789`).
- [x] **Shopify Admin GraphQL Orders & Safe Links (`src/shopify.rs`, `web/app/lib/format.ts`, `web/app/components/next/conversation/ConversationSidebar.tsx`)**: Migrated `orders` from REST to Admin GraphQL (`CustomerOrders`, `#16842`) and guarded external URLs with `isSafeHttpLink` (`#16877`, `#16899`).
- [x] **Help Center Layout, Canonical & Sitemap (`src/help_center.rs`, `web/app/routes/help-center/index.tsx`)**: Changed default portal `layout` to `"documentation"` (`#16804`), added `canonical_url` + `Link: rel="canonical"`, `X-Robots-Tag: noindex` on search/noindex articles, and filtered `sitemap.xml` by `public_locale_codes` and `noindex` (`#16818`).
- [x] **Captain Prompt Hardening, Message Timestamps & Google/Dialogflow Validation (`src/captain.rs`, `src/listeners/captain.rs`, `src/account_more.rs`, `src/listeners/dialogflow.rs`, `web/app/routes/inbox.tsx`)**: Added sanitized delimited attribute context + anti-injection rule (`#16872`, `#16875`), hover `exactTimestamp` tooltips (`#16830`), strict Google service account credential allowlists, and Dialogflow regional endpoints + `languageCode` fix (`wave10-chatwoot-4-20-2.sh`).
- [x] **One-Pass Conversation Page Message Summary Loader (`src/conversations.rs`, `src/contacts.rs`, `src/companies.rs`)**: Consolidated latest-message, latest-non-activity-message, and capped `unread_count` into a single index-backed `load_message_summaries` query + primary-key message fetch (`convs_json_batch`) across all 5 conversation list endpoints (`index`, `search`, `filter`, `contacts/{id}/conversations` with `?conversation_id=` neighbours + permission scoping, and `companies/{id}/conversations`, `#16825`).

### P6 — Chatwoot Upstream Security & Copilot Sync (`1d5c836c8f`, no schema change)

- [x] **Custom-role search, realtime, and notification gating (`src/common.rs`, `src/cable.rs`, `src/settings.rs`, `web/app/routes/inbox-view.tsx`)**: Combined `conversation_unassigned_manage` and `conversation_participating_manage` via `OR` (`#15895`), filtered ActionCable conversation broadcasts by custom role/mentions/revoked access (`#16900`), slimmed contact broadcast payloads (`#16908`), gated notifications with `available` status (`#16895`), and matched email subjects, transcriptions, and message-less conversations in search (`#15895`).
- [x] **Mail SSRF, attachments, push & LeadSquared guards (`src/email_inbound.rs`, `src/listeners/email_outbound.rs`, `src/inboxes.rs`, `src/web_push.rs`, `src/account_more.rs`, `src/listeners/notifications.rs`)**: Added standalone email attachments (`#16912`), `resolve_mail_host` public-IP guard behind `PULSAR_ENFORCE_PUBLIC_MAIL_SERVER=1` (`#16911`), browser push endpoint allowlist + cleanup (`#16892`), LeadSquared HTTPS host allowlist (`#16885`), and escaped notification email previews (`#16906`).
- [x] **Tenant boundary & widget sanitization (`src/inboxes.rs`, `src/widget.rs`, `src/storage.rs`, `src/conversations.rs`, `src/help_center.rs`, `web/app/lib/format.ts`, `web/app/lib/markdown.ts`, `web/app/routes/widget.tsx`)**: Scoped inbox `portal_id` & slimmed widget portal (`#16891`), scoped reused signed blob attachments/logos via `find_account_blob` (`#16882`), blocked cross-account SAML invitations (`#16880`), and bounded `cw_image_width`/`cw_image_height` inline styles (`#16907`).
- [x] **Copilot administrator settings (`src/auth.rs`, `src/captain.rs`, `web/app/routes/settings/copilot.tsx`, `web/app/routes.ts`, `Sidebar.tsx`)**: Validated and deep-merged `settings.copilot`, enriched `/captain/assistants` with `approved_responses_count` and `inbox_ids`, and added `/settings/copilot` General & Tools tabs (`#16816`, `wave11-chatwoot-security-copilot.sh`).

### P7 — Chatwoot `v4.20.3` Upstream Sync (`1d5c836c8f..12923dfe7b`, schema `20261124153923`)

- [x] **Version & Idempotent Schema Delta (`migrations/0009_chatwoot_4_20_3.sql`, `src/main.rs`, `src/web.rs`, `src/inboxes.rs`, `src/platform.rs`)**: Bumped `APP_VERSION` to `4.20.3`, added `contact_identity_signing_keys` table + cascade deletes, added `contacts.verified_attributes` (`jsonb DEFAULT '{}' NOT NULL`), and normalized legacy mixed-case `companies.domain` values idempotently (`#16778`, `#16747`).
- [x] **Company Domain Normalization & CSV Import Linking (`src/companies.rs`, `src/data_imports.rs`, `src/contacts.rs`, `web/public/downloads/import-contacts-sample.csv`)**: Validated & lowercased `companies.domain`, linked contacts to companies by domain (extracting URL hostnames & deriving names) or case-insensitive name during CSV import when `companies` is enabled, adjusted `contacts_count`, preserved blank cells, generated downloadable `rejected-rows.csv` (`failed_records` blob) for invalid company domains, and added `company_domain` to sample CSV (`#16747`).
- [x] **Cross-Conversation Incoming Replies & Messages Endpoint Performance (`src/conversations.rs`, `src/storage.rs`, `src/public_api.rs`)**: Kept `in_reply_to_external_id` on incoming messages when quoting a message in another conversation while clearing `in_reply_to` and outgoing stale ids (`#16851`); added unified `preload_message_payloads` batching, deduplicated sender serialization, and deterministic `created_at DESC, id DESC` tiebreaker ordering (`#16914`, `#16915`).
- [x] **Help Center Custom Footer & Canned Response Attachments (`src/help_center.rs`, `src/settings.rs`, `src/storage.rs`, `web/app/routes/help-center/index.tsx`, `web/app/routes/settings/canned.tsx`, `web/app/components/next/conversation/ReplyBox.tsx`)**: Validated and exposed `footer_text` & `footer_columns` (max 4 cols, 8 `http(s)` links each, `#16918`), added account-scoped `files` attachments (max 15) to canned responses API & rich editor + customer preview + `ReplyBox` attachment insertion (`#16840`, `#16841`), and synced 57 translations (`#16909`, `wave12-chatwoot-4-20-3.sh`).

### P8 — Chatwoot Post-4.20.3 Upstream Sync (`12923dfe7b..c9204f1e84`, no schema change)

- [x] **Contact Identity Signed JWT Strategy Foundation (`src/contact_identity.rs`, `src/main.rs`)**: Ported `ContactIdentity::Proof`, `ContactIdentity::Verifier`, `ContactIdentity::Strategies::JwtStrategy` (HS256 verification across up to 2 `contact_identity_signing_keys`, numeric `exp`/`nbf` type checks, integer/string `identifier`, `ATTRIBUTE_CLAIMS` allowlist), and `FOR UPDATE` inbox lock on key creation (`#16779`), while keeping `DEFAULT_STRATEGIES` HMAC-only so widget/public API endpoints stay isolated (`wave13-chatwoot-jwt-heatmap.sh`).
- [x] **Traffic Heatmap Drill-Downs & Timezone-Aware Hourly Buckets (`src/reports.rs`, `web/app/components/next/reports/Live.tsx`, `web/app/routes/reports.tsx`)**: Added `timezone_offset`-shifted `date_trunc` across timeseries queries, switched `resolutions_count` timeseries to `reporting_events` (`conversation_resolved`), updated `drilldown_bounds` to half-open `[bucket_start, bucket_end)` filtering, and added administrator-gated Conversation & Resolution Traffic heatmaps + drawer (`showNavigation: false`, `AbortController`) to Reports -> Overview (`#16953`).
- [x] **Captain Document Sync Failure Tooltip (`src/captain.rs`, `web/app/lib/captainSyncStatus.ts`, `web/app/routes/captain/documents.tsx`)**: Exposed `error_code` from `captain_documents.metadata` and displayed the unwrapped `CAPTAIN.DOCUMENTS.SYNC_ERRORS.*` reason in the failed sync status tooltip (`#16956`).
- [x] **Upstream Ruby `bundle-audit` lockfile (`#16954`)**: Inspected (`Gemfile.lock` Ruby gems only: `grpc`, `image_processing`, `oauth2`, `rack`); not applicable to Pulsar's Rust/Bun stack.

### P9 — Chatwoot Post-4.20.3 Upstream Sync (`c9204f1e84..ca93631bf9`, schema `20261202172547`)

- [x] **Conversation & Contact Data Exports (`migrations/0010_chatwoot_exports_shopify.sql`, `src/data_exports/`, `src/storage.rs`, `src/contacts.rs`, `src/scheduler.rs`, `src/reports.rs`, `web/app/routes/r3/{data-imports,data-export-detail}.tsx`)**: Added `data_export_batches` table & partial indexes (`20261202172411`, `20261202172547`), async `Admission` capacity control (`LIMIT = 2` per account across types), option/filter validation (20 base + `sla` + `captain_integration` gated columns, strict RFC 3339 `created_at`, `"none"` ↔ `null`), `POST /data_exports/preview`, `POST /data_exports/{id}/retry`, `POST /contacts/export` wiring, chunked staging + `StreamingZipWriter` (`conversations.csv`, redacted/allowlisted `messages.jsonl`, `manifest.json`), expiring private `GET /download` URLs, hourly recovery/cleanup & 30-day artifact expiration (`#16930`).
- [x] **Shopify Expiring Offline Access Tokens (`migrations/0010_chatwoot_exports_shopify.sql`, `src/shopify.rs`)**: Added `integrations_hooks.shopify_refresh_token` (`20261130091705`), `expiring: 1` OAuth token exchange, per-shop PG advisory lock, 60s refresh window, and atomic encrypted token rotation under `FOR UPDATE` (`#16881`).
- [x] **Configurable Billing Help Card (`installation_defaults.json`, `src/super_admin.rs`, `src/main.rs`, `web/app/routes/settings/billing.tsx`, `web/app/routes/super-admin/configs.tsx`, `web/app/i18n/en/settings.json`)**: Added Super Admin `internal` category + `BILLING_HELP` JSON locale-map validation, admin-gated `/enterprise/api/v1/accounts/{id}/legal_compliance` returning `billing_help` (`users.ui_settings->>'locale'` → `"en"`, gated by `custom_attributes.billing_help_enabled === true`), and Billing page card (`#16952`).
- [x] **Canned Response Picker Attached Files (`web/app/lib/cannedResponseHelper.ts`, `web/app/components/next/conversation/ReplyBox.tsx`, `web/app/routes/inbox.tsx`)**: Added channel-aware inline-image extraction & MIME/size filtering, split preview pane, sticky file chips with blocked-file indicators, and filtered attachment insertion (`#16951`).
- [x] **Help Center UGC Links & WebSocket Hardening (`src/help_center.rs`, `web/app/lib/markdown.ts`, `src/cable.rs`)**: Added `HELPCENTER_URL` fallback + optional `followedHosts` `rel="nofollow ugc"` in markdown links (`#16961`), and capped ActionCable WS frame/message sizes to 64 KiB with explicit `Close` termination (`#16977` Rust equivalent).
- [x] **Audited N/A Upstream Commits**: `#16972` (Captain inactivity auto-resolve job not implemented in Pulsar), `#16975` (`ai-agents` Ruby gem multi-agent handoff runtime not implemented in Pulsar), `#16923` (Pulsar already immune — no `SwitchLocale` host-derived `@portal`; every Help Center query scopes by `account_id`, covered in `wave14`), `#16893` (Pulsar's minimal `sdk.js` and `widget.tsx` have no `postMessage` / popout window paths).

### P10 — Chatwoot Security, Auth Throttles, Participant Visibility & Unverified UI Sync (`ca93631bf9..829c3ab282`, no schema change)

- [x] **Participating Agent Conversation Visibility (`src/conversations.rs`, `web/app/lib/api.ts`, `web/app/lib/conversationRole.ts`)**: Preloaded `meta.participant_ids` in `convs_json_batch` (propagating to list, show, contact/company conversations, realtime events, and webhook payloads) and ported `applyConversationRoleFilter` OR logic (`#16976`).
- [x] **Unverified Visitor Badge & Link Warning Prompt (`web/app/components/next/conversation/{UnverifiedVisitorBadge,UnverifiedLinkPrompt,ConversationSidebar}.tsx`, `web/app/routes/inbox.tsx`, `web/app/lib/unverifiedVisitor.ts`)**: Added hover/focus "Unverified" badge popover on WebWidget conversations when `meta.hmac_verified` is false (`#16992`) and external link confirmation dialog (with misleading-text-host detection & persisted `ui_settings.trusted_link_hosts`) for incoming messages, quoted replies, and contact custom attributes (`#16997`).
- [x] **Auth/MFA Throttle Hardening, Signed Webhooks, Inbox Advisory Lock & Captain Auto-Translate (`src/main.rs`, `src/common.rs`, `src/auth.rs`, `src/mfa.rs`, `src/registration.rs`, `src/super_admin.rs`, `src/inboxes.rs`, `src/events.rs`)**: Added `OptionalPeerIp` + right-to-left `extract_remote_ip` (`#16889`), query-before-body auth param parsing & shared `non-string-email` throttle key (`#16890`), per-user `mfa_login/user` throttling (`#16820`), `pg_advisory_xact_lock` serializing per-account inbox creation (`#16902`), sensitive event/job argument redaction (`#16904`), verified raw-body webhook handlers (`#16886`), and Captain auto-translate guard skipping Google language detection (`#16982`, `wave15-chatwoot-security-unverified.sh`).
- [x] **Help Center Table Cell Lists & Single-Pass Literal Embeds (`web/app/lib/markdown.ts`, `web/app/routes/widget.tsx`)**: Added Markdown pipe table support with `allowTableCellLists` unescaping bare `<ul>`/`<ol>`/`<li>` while keeping escaped `\<ul>` literal (`#16693`), and single-pass `substituteEmbedTemplate` (`#16979`).
- [x] **Audited N/A Upstream Commits (`ca93631bf9..829c3ab282`)**: `#16980` (Vue `vue-letter`/`lettersanitizer` bump — Pulsar renders escaped/sanitized HTML directly without Vue dependencies), `#16995` (Rails `GlobalConfig` Redis `SCAN` avoidance — Pulsar stores config in PostgreSQL without Redis), `#16996` (Langfuse LLM prompt-cache token breakdown — Pulsar does not integrate Langfuse telemetry).

### P11 — Chatwoot WhatsApp Templates, Messaging Account Switch, Article Bulk & Captain Sync (`829c3ab282..f2f360b049`, no schema change)

- [x] **Automation `send_whatsapp_template` Action (`src/automation.rs`, `src/listeners/automation.rs`, `web/app/routes/settings/automation.tsx`, `web/app/lib/whatsappTemplate.ts`)**: Added `send_whatsapp_template` validation against approved inbox templates and required body/header variables, inbox-scoped execution with Liquid drop rendering and blank-value skip guard, and UI template parameter form (`#16767`).
- [x] **WhatsApp Messaging Account Confirmation & WABA Switch (`src/channels/whatsapp.rs`, `src/inboxes.rs`, `src/voice.rs`)**: Confirmed `messaging_account_id` via Meta `debug_token` `whatsapp_business_messaging` scope with TTL denial cache (`#16814`), attached `messaging_account_id` to outbound Cloud API messages and `/calls` payloads, and switched `business_account_id` on template sync error subcode `2388339` after verifying paginated `/phone_numbers` ownership (`#16871`).
- [x] **Help Center Select-All Matching Bulk Actions (`src/help_center.rs`, `web/app/routes/help-center/index.tsx`, `web/app/lib/articleBulk.ts`)**: Added `select_all` + `filters` async bulk status/category/delete (`202 Accepted` + `article.bulk_action_completed` broadcast), unpublished draft-edit skip/publish guard, and matching-count UI banner (`#16703`).
- [x] **Captain Channel Formatting, Verbatim Translation, Auto-Sync Toggle & Two-Layer Metric Hints (`src/captain.rs`, `src/conversations.rs`, `web/app/components/next/captain/MetricHint.tsx`, `web/app/components/next/conversation/UnverifiedVisitorBadge.tsx`, `web/app/routes/captain/assistant-detail.tsx`)**: Enforced channel-specific Copilot formatting rules including `private_note` (`#16926`), preserved verbatim entities/spans in language detection & translation (`#16984`), added per-assistant `feature_document_auto_sync` (`#16963`), and added two-layer hover/click-to-pin `MetricHint` + `UnverifiedVisitorBadge` (`#17029`).
- [x] **Inbound Email, Auth & SSRF Hardening (`src/email_inbound.rs`, `src/auth.rs`, `src/listeners/webhooks.rs`)**: Selected topmost header on repeated `X-Forwarded-For`/`X-Original-From`/`Auto-Submitted`/`X-Autoreply`/`X-Failed-Recipients` (`#17050`), returned `401` for non-string sign-in `email` before header fallback (`#17025`), connected directly by default unless `SAFE_FETCH_ALLOW_PRIVATE_NETWORK=true`, and blocked reserved IPv6 ranges (`#16929`).
- [x] **Audited N/A Upstream Commits (`829c3ab282..f2f360b049`)**: `#16704` (legacy Vue `@chatwoot/ninja-keys` removal — Pulsar already uses a custom React `CommandBar`), `#16924` (Ruby `addressable` gem bump — Pulsar uses Rust `url`).

### P12 — Personal Canned Responses (`dfe7458ae8`, schema `20261207084607`)

- [x] **Canned Response Visibility Schema & API (`migrations/0011_canned_response_visibility.sql`, `src/settings.rs`, `src/inboxes.rs`, `src/platform.rs`, `src/super_admin.rs`)**: Added `visibility` (`shared=0`, `personal=1`) and `created_by_id` to `canned_responses`, scoped `index`/`update`/`destroy` to `shared` or creator's `personal` items (returning `404` for other users' personal items and updating `created_by_id` on visibility changes), preserved account-wide `short_code` uniqueness, and cleaned up personal canned responses + attachments when removing an `account_user` (`#16985`, `wave17-canned-visibility.sh`).
- [x] **Personal Canned Responses UI & `/` Picker (`web/app/routes/settings/canned.tsx`, `web/app/components/next/conversation/ReplyBox.tsx`, `web/app/lib/cannedResponseHelper.ts`, `web/app/i18n/en/cannedMgmt.json`)**: Added `My responses` / `Shared` / `All` tabs, visibility radio selector in dialog, table visibility badges, and personal-first grouping with exact-shortcode default highlight in ReplyBox `/` picker.

### P13 — Article Version History, Slack OAuth State, Email Check, WhatsApp Mutex Fallback & 2026 Wrapped (`dfe7458ae8..2cb744ae27`, schema `20261208064609`)

- [x] **Help Center Article Version History & Version Diff (`migrations/0012_article_versions.sql`, `features.json`, `src/help_center.rs`, `web/app/routes/help-center/article-editor.tsx`, `web/app/lib/articleVersionDiff.ts`)**: Added `article_versions` table (`MAX_VERSIONS = 20`), `article_version_history` premium feature flag, `GET .../versions`, `GET .../versions/{id}`, `POST .../versions/{id}/restore` (draft restore on published articles without touching `updated_at`), and slide-over UI comparing each version against the immediately preceding version (`#17015`, `#17076`).
- [x] **Slack OAuth State Validation & Parameter Redaction (`src/slack.rs`, `src/events.rs`, `web/app/routes/settings/integrations/slack.tsx`)**: Replaced static `integrations/apps/slack` authorize URL with `POST /integrations/slack/auth` issuing a single-use 64-hex `state` (15-min TTL, scoped to account & user), validated/consumed in `POST /integrations/slack`, and filtered `code`/`state`/`files` in `redact_sensitive_value` (`#17023`).
- [x] **Email Inbox Pre-Save Connection Check (`src/inboxes.rs`)**: Validated IMAP/SMTP connections before opening DB transactions on `PATCH /inboxes/:id` so failed checks preserve existing inbox/channel settings, and disabled STARTTLS when both `smtp_enable_ssl_tls` and `smtp_enable_starttls_auto` are false (`#16913`).
- [x] **WhatsApp Webhook Sender Mutex Exhaustion Fallback (`src/channels/whatsapp.rs`)**: Added per-`(inbox, sender)` mutex with bounded timeout falling back to `existing_conversation_only` processing instead of dropping webhooks, releasing the in-flight dedup guard if conversation creation needs the lock (`#17062`).
- [x] **2026 Wrapped Pre-Build & Timeout Resilience (`src/reports.rs`, `web/app/routes/reports.year-in-review.tsx`)**: Added UTC 2026 Wrapped metrics (`replies_sent`, `private_notes_sent`, `resolved_conversations`, `busiest_day`, `busiest_hour`, `avg_first_response_seconds`, `csat`), `POST /year_in_review/build` background pre-builder with `FOR UPDATE` locking, and PostgreSQL `57014` query-canceled timeout skipping (`#17075`, `#17077`, `wave18-chatwoot-article-versions-slack-wrapped.sh`).
- [x] **Audited N/A Upstream Commit (`dfe7458ae8..2cb744ae27`)**: `#17074` (`INSTAGRAM_API_VERSION` Ruby spec cleanup — Pulsar has no Rails test suite).

### P14: Agent Name Lock Across Accounts and Browser-Bound Google Sign In (`2cb744ae27..69a4c3ad06`)

- [x] **Agent Rename Across Shared Accounts (`src/inboxes.rs`, `web/app/routes/settings/agents.tsx`)**: `PATCH/PUT /agents/{id}` returns `422` with Chatwoot's `shared_name_update` message when the request changes the name of an agent who belongs to another account, before any write, so role and availability are not applied either. Unchanged names still update account-user attributes, single-account agents can be renamed, and the agent form only sends `name` when it changed (`#16927`, `69a4c3ad06`).
- [x] **Google Sign In State Bound To The Starting Browser (`src/auth.rs`, `src/super_admin.rs`)**: The signed `state` from `GET /omniauth/google_oauth2` is also set as an `HttpOnly`, `SameSite=Lax`, path-scoped cookie for ten minutes. The callback accepts a `code` only when the `state` parameter matches that cookie as well as its signature, and always clears the cookie. Pulsar keeps its GET redirect instead of upstream's POST form, so the binding is cookie-based rather than OmniAuth-session-based (`#16878`, `2f3b619555`).
- [x] **Integration Test (`tools/wave19-chatwoot-agents-google-state.sh`)**: Runs both fixes against a temporary database and binary with 14 HTTP checks (422 rename with nothing applied, unchanged-name update, single-account rename, Google state with missing, foreign and matching cookies).
- [x] **Audited N/A Upstream Commits (`2cb744ae27..69a4c3ad06`)**: `dcb1e798d2` (frontend Vitest 4 migration) and `3a340816f0` (`cross-spawn`/`shell-quote` pins) touch the Chatwoot Vue app's dev tooling, and Pulsar's `web/` uses `bun test` with no `cross-spawn` or `shell-quote` in its lockfile. `34b59c1fcd` is a Ruby spec cleanup, and `c0f82f3041`, `5d0f055461`, `44afbcd56b`, `a88b10718a`, `39a9ad6dee`, `1aeb07ef98`, `2cb744ae27` were already ported in P13.

### P15 — Portal Password Protection, JWT Verifiable Attributes, Captain Agent Reply Draft & Security Fixes (`69a4c3ad06..1f36012cb5`, schema `20261214130124`)

- [x] **Portal Password Protection & Same-Portal Links (`migrations/0013_portal_password_protection.sql`, `src/help_center.rs`, `src/inboxes.rs`, `src/widget.rs`, `web/app/routes/help-center/index.tsx`, `web/app/i18n/en/helpCenter.json`)**: Added `portals.password_digest` (`20261214130124`) and `20261210130727` schema migration parity (`#16159`, `#17037`), admin-only `private_with_password` visibility + password hashing/rotation cookie invalidation, `POST /hc/{portal}/unlock` (10 req / 5 min IP+portal throttle, open-redirect guard, `HttpOnly; SameSite=Lax`, `X-Robots-Tag: noindex, nofollow`, `Cache-Control: no-store`), inbox link conflict guards, Help Center Access UI, and `422` same-portal category/article validation (`#16835`).
- [x] **JWT Verifiable Contact Attributes, Merge Session Clearing & `verified_identify` (`src/contact_identity.rs`, `src/contacts.rs`, `src/widget.rs`)**: Added `VERIFIABLE_ATTRIBUTES` SHA-256 digest tracking (`#16780`), verified-wins-unverified contact merge precedence + session `hmac_verified` clearing when merging into a token-identified contact (`#17002`), `verified_identify` with `pg_advisory_xact_lock(-2, ...)` clash resolution (`#17003`), and visitor overwrite protection on verified contact attributes.
- [x] **Captain Agent Reply Draft, Saved/Past Replies & Async `202` Flow (`features.json`, `src/captain.rs`, `web/app/routes/shell.tsx`, `web/app/components/next/conversation/ReplyBox.tsx`, `web/app/i18n/en/integrations.json`)**: Added `captain_agent_reply_draft` flag (`#16801`), structured `{reply_needed, reply, note_for_agent}` drafting with timestamped transcripts, 50k-capped saved replies (`#16803`) + past replies search, `202 Accepted` async job + `captain.reply_suggestion.ready` user-scoped ActionCable event (`#16802`), and ReplyBox note/timeout handling.
- [x] **Webhook, CSAT, Attachments, `message_type` & IMAP Streaming Fixes (`src/slack.rs`, `src/public_api.rs`, `src/conversations.rs`, `src/storage.rs`, `src/email_inbound.rs`)**: Rejected unsigned Slack webhooks with `401` when `SLACK_SIGNING_SECRET` is empty (`#16653`), limited public CSAT JSON to `{rating, feedback_message}` (`#17079`), included rejected `message_type` and allowed names (`outgoing, incoming`) / API-inbox error strings (`#17095`), suppressed `thumb_url` on TIFF/BMP/ICO/PSD (`#17093`), and ingested each IMAP message immediately during fetch before downloading the next (`#16823`).
- [x] **Integration Test (`tools/wave20-chatwoot-portal-jwt-captain.sh`)**: Covers `#16653`, `#17079`, `#17095`, `#16835`, `#16159`, `#16780`/`#17002`, and `#16801`/`#16802` against a temporary PostgreSQL database and live server.
- [x] **Audited N/A Upstream Commits (`69a4c3ad06..1f36012cb5`)**: `#17040` (`vue-i18n` v11 migration), `#17064` (Vue Forward email modal), `#17042` (`eslint-plugin-vue-i18n`), `#17070` (Histoire -> Showcase Storybook), `#17096` (non-English locale churn), `#14532` (Playwright/Vue deps), `#16955` (`dompurify` npm bump — Pulsar uses Rust `ammonia` + DOMPurify check), `#17034` (`datadog` Ruby gem), `#16901` (Omnibus Linux installer script), `#17067` (Langfuse Ruby telemetry sampling).

### P16 — Chatwoot v4.21.0 Sync: Security Guards, Contact JWT Sessions, Notes Paging, Captain, 2026 Wrapped & Dashboard (`1f36012cb5..d372548ec7`, schema `20261215125127`)

#### Security (PLR-119)

- [x] **Browser-bound OAuth (`a46c93becf`)**: Google and Microsoft inboxes, Instagram, TikTok, and Notion require a provider-specific 15-minute browser cookie (`src/common.rs`, `src/channels/{social_oauth,instagram}.rs`, `src/integrations/notion.rs`). Start from the `FRONTEND_URL` host and restart connections pending at rollout.
- [x] **Agent membership (`19461e4255`, `4909fbca56`)**: Removal already retains the user, including super admins. Agent create/update resolves custom roles within the account before mutating records (`src/inboxes.rs`). SAML does not apply custom-role mappings in Pulsar.
- [x] **Inbox and visitor guards (`72d6ab4a8e`, `79afc7ac8d`)**: WhatsApp CSAT template create/analyze require an admin; widget/public message updates require an eligible non-private input message (`src/{inbox_actions,conversations,widget,public_api}.rs`).
- [x] **Installation and platform access (`b25169535c`, `296e7595f0`)**: Disable onboarding once a super admin exists; only add new account memberships for users managed by the calling platform app (`src/{super_admin,platform}.rs`).
- [x] **Secret status (`d6f0cb058a`)**: Boot warning and super admin instance metric flag placeholders without exposing the secret (`src/{common,main,super_admin}.rs`, `web/app/routes/super-admin/instance-status.tsx`). Rails asset-build changes do not apply.
- [x] **N/A (`a425e28838`)**: Dashboard app settings store frame configuration, but Pulsar does not render the conversation dashboard-app iframe.
- [x] **Regression checks**: Rust unit tests in `src/common.rs`, plus `tools/wave21-security-guards.py` for HTTP checks against an empty `pulsar_wt_*` database on localhost.

#### Contact JWT sessions, notes and Help Center links (PLR-120)

- [x] `ab12f9b707` (`#17121`): Store the proven identifier per session, preserve session rows on merge, clear legacy HMAC flags on token-identified contacts, and compute the public `hmac_verified` field without serializing proof values. Orbit must embed and apply `migrations/0014_contact_inbox_verified_identifier.sql` (`20261215125127`) before using the new queries.
- [x] `228f932d8f` (`#17031`): Contact notes return `{payload, meta}` with 20 notes per page, newest first. The React notes view loads additional pages near the end of the list and offers manual retry after a failed page.
- [x] `e4021ad10a` (`#17081`): Reject missing article, parent, and associated category references. Reject invalid category links before inserting the category and preserve edits to existing stale links.
- [x] HTTP characterization: `tools/check-plr120.py` against a seeded, disposable localhost database.

#### Captain & 2026 Wrapped (PLR-121)

- [x] **Captain (`src/captain.rs`, `web/app/routes/captain/assistant-detail.tsx`, `web/app/lib/scenarioToolReview.ts`)**: `d372548ec7` (#16998) reviews suggested links before saving playground drafts. `4c7227b6f1` (#17153) locks documents before deleting their dependent FAQs, including bulk deletes. Pulsar has no document FAQ-generation job to patch. `9bcb9ed56a` (#17144) is N/A: Captain has no label or priority mutation tools.
- [x] **Wrapped (`src/reports.rs`, `src/main.rs`, `web/app/routes/reports.year-in-review.tsx`, sidebar)**: `48b6953849` (#17080) and `5bbfbf81fa` (#17120) replace the background HTTP build with `pulsar year-in-review build 2026 [FROM_ACCOUNT_ID]` for active self-hosted accounts and `pulsar year-in-review stats 2026`. Run the build before announcing Wrapped, preferably off peak; it overwrites the named year's cache per member. The dashboard opens from profile data without a report request. The legacy GET reads only prebuilt results (404 when absent). Peak hour is local, slides omit ineligible stats, and summary exports a PNG. Pulsar keeps its route and visual primitives instead of porting the Vue modal and art verbatim.
- [x] **N/A**: `6af96185fb` (#16323) adds Stripe trials only for Chatwoot Cloud; ADR-005 keeps self-hosted limits unlimited.
- [x] **Checks**: `tools/wave21-captain-wrapped.sh` exercises tool suggestions, FAQ deletion, operator rebuild/resume/stats, and read-only Wrapped over HTTP with a throwaway localhost database. Bun tests cover review state, eligibility, compact counts, and local peak hour.

#### Dashboard (PLR-122)

- [x] **Assignment audio alert (`f092a15c1e`, `#17135`)**: Profile audio preferences, user/account-scoped realtime alerts, favicon badge, optional unread reminders, handoff deduplication and stale assignee event rejection (`web/app/routes/{shell,inbox-view,settings/profile}.tsx`, `web/app/lib/{assignmentAudio,useAssignmentAudio}.ts`, `src/{conversations,listeners/notifications}.rs`). Browser autoplay policies can block audio until the user interacts with the page.
- [x] **Grouped sort menu (`4cf4584068`, `#17138`)**: Sectioned menu with active checkmark, status control, profile persistence, feature-gated Last message sorts and priority/age/unread orders (`ConversationSortMenu.tsx`, `conversationFilters.ts`, `inbox.tsx`, `src/conversations.rs`).
- [x] **AltGr, reply grouping and email contrast (`99bbfb8323` `#15271`, `53305e4faa` `#17150`, `8d2733860c` `#17020`)**: Ignore Windows AltGraph before dashboard shortcuts; same-minute footer grouping respects private/public boundaries; sanitized email markup (DOMPurify) recalculates text contrast from sender colors on theme change (`color2k`), remote images and email stylesheets excluded.
- [x] **Checks**: `web/app/lib/dashboardParity.test.ts` (6 characterization tests) and 2 Rust tests in `src/listeners/notifications.rs`.

#### Audited N/A upstream commits

- `a425e28838` (`#17000`): Pulsar does not render the conversation dashboard-app iframe. `9bcb9ed56a` (`#17144`): Captain has no label/priority tools. `6af96185fb` (`#16323`): Chatwoot Cloud Stripe trials, out of ADR-005 scope.
- `6c6f47b476` (`#17033`, Vue widget/survey Tailwind entrypoints), deps bumps `33c7149e11` (Vite 6; Pulsar is on Vite 8), `405157bc48` (`markdown-it` unused), `3b092c6078` / `2fc2b74090` (Chatwoot Playwright workspace), `54cf5656bf` / `0a3eaf7ced` (pnpm overrides; Pulsar uses Bun), `bdab148b70` (Turbo unused), `d3f8bf1915` (Tailwind v3 PostCSS override; Pulsar uses Tailwind v4), `01da73a49a` / `b5325c3405` (cwctl + Ruby Docker libvips; Pulsar uses Rust storage), `e89f79392e` / `825696659a` (Chatwoot version metadata).

### P17 — Captain Stripe: Billing Reads, Settings and Confirmed Refunds (`d372548ec7..be0edf5b33`)

Orbit must embed and apply `migrations/0016_captain_state.sql` (`pulsar_captain_state`, expiring state Chatwoot keeps in Redis) before using this code. All of it needs the account features `captain_stripe` and `stripe_integration`, a Stripe app client ID and secret, an enabled Stripe connection and an admin turning Captain on.

- [x] `765f3a5d43` (`#17126`): read tools for the customer who verified an email by one-time code, and `GET/PATCH /captain/stripe_settings` (admin only, validated, audited). Adds the email verification and the bounded tool loop Pulsar did not have (`src/captain_stripe/`, `src/listeners/captain.rs`). Assistants without tools reply as before.
- [ ] `49135e8754` (`#17127`): Stripe settings page (`web/`), delivered on its own branch.
- [x] `be0edf5b33` (`#17128`): full refunds after the customer confirms (widget buttons or typed list and yes), with rules checked against Stripe, a request marker, a per-customer lock and an idempotency key. The widget needs to render `input_select` for the buttons (`web/`).
- Differences from upstream: a sent refund with an unknown outcome stays blocked for 24 hours (upstream 10 minutes). Prompts are also bound to the conversation status and Stripe connection they were asked under. Captain's answers are English only. There is no response credit accounting, scenario routing or playground execution for these tools.
- [x] Checks: unit tests in `src/captain_stripe/` and `tools/captain-stripe-test.py` (mock Stripe, LLM and SMTP against a throwaway database).


### P18 — Chatwoot Device Verification, Split Emails & Numeric Message Types (`611e861c3c..1c3094e974`, no schema change)

- [x] `1c3094e974` (`#17253`): emailed code for password sign-ins from an unrecognized device, now that upstream allows it on self-hosted installations (`src/device_verification.rs`, `web/app/routes/login.tsx`). Off by default; `DEVICE_VERIFICATION_ENABLED` and `DEVICE_VERIFICATION_EXEMPT_EMAILS` are in the super admin general settings. Unlike upstream, it cannot be turned on without SMTP, and a mail failure is reported at sign-in. Clearing trusted devices now works.
- [x] `d3f491fb15` (`#17252`): numeric `message_type` 0 and 1 mean incoming and outgoing.
- [x] `efb09ab1ba` (`#17241`): email text and HTML written below an attached file is kept.
- [x] `74144bd67d` (`#17244`), partly: suspended accounts cannot send email replies, and a failed email reply is marked as failed with its reason. Email replies also follow `SMTP_ENABLE_STARTTLS_AUTO=false` now. The trial limit is Chatwoot Cloud only (ADR-005).
- [x] `2a3fac3b58` (`#17206`), partly: a contact token with a non-numeric `iat` is invalid. The rest is Ruby dependencies.
- **N/A**: `fed3e94419` (SAML certificate parsing; Pulsar does not consume SAML responses), `510ad0168b` (`#17192`, Stripe Tax for Chatwoot Cloud), `d9b0a52495` (`#17243`; Pulsar has no delayed automation runner).
