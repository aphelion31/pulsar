# Chatwoot 4.21 dashboard sync (PLR-122)

Dashboard lane for `1f36012cb5..d372548ec7`. No schema change.

| Upstream | Pulsar parity |
| --- | --- |
| `f092a15c1e` #17135 | Profile audio preferences, user/account-scoped realtime alerts, favicon badge, optional unread reminders, handoff deduplication, and stale assignee event rejection (`web/app/routes/{shell,inbox-view,settings/profile}.tsx`, `web/app/lib/{assignmentAudio,useAssignmentAudio}.ts`, `src/{conversations,listeners/notifications}.rs`). |
| `4cf4584068` #17138 | Grouped menu, active checkmark, status control, profile persistence, feature-gated Last message sorts, and missing priority/age and unread orders (`ConversationSortMenu.tsx`, `conversationFilters.ts`, `inbox.tsx`, `src/conversations.rs`). |
| `99bbfb8323` #15271 | Ignore Windows AltGraph before dashboard shortcuts (`keyboard.ts`, `CommandBar.tsx`, `shell.tsx`). Pulsar has no matching public portal or Super Admin Ctrl+K listener. |
| `53305e4faa` #17150 | Same-minute message footer grouping respects private/public boundaries (`messageGrouping.ts`, `inbox.tsx`). |
| `8d2733860c` #17020 | Render sanitized email markup and recalculate text contrast from original sender colors on theme changes (`EmailMessage.tsx`, `emailContrast.ts`, `inbox.tsx`). Remote images and email stylesheets are deliberately excluded. |

## Audited exclusions

- `6c6f47b476` #17033: Vue-specific widget/survey Tailwind entrypoints do not exist in Pulsar.
- `33c7149e11`: Chatwoot Vite 6 patch; Pulsar uses Vite 8.
- `405157bc48`: Pulsar does not use `markdown-it`.
- `3b092c6078`: Pulsar does not use Chatwoot's Playwright `fast-uri` lockfile.
- `54cf5656bf`: Chatwoot pnpm `semver` override/lockfile update does not apply to Pulsar's Bun graph.
- `2fc2b74090`: Chatwoot Playwright lint workspace is not present in Pulsar.
- `bdab148b70`: Pulsar Help Center does not use Turbo.
- `d3f8bf1915`: Chatwoot Tailwind typography/PostCSS parser override does not apply to Pulsar's Tailwind v4 pipeline.
- `0a3eaf7ced`: Chatwoot Vue and pnpm tooling overrides do not apply to Pulsar.
- `01da73a49a`: cwctl and Active Storage/libvips changes; Pulsar uses Rust storage and thumbnails.
- `b5325c3405`: Ruby Docker libvips stage is not part of Pulsar's build.
- `e89f79392e`: Chatwoot release-version metadata; Pulsar versions independently.
- `825696659a`: Release merge for the same Chatwoot version metadata.

## Verification

- `web/app/lib/dashboardParity.test.ts`: six characterization tests for assignment eligibility and deduplication, sort flags and saved filters, AltGraph, reply grouping, and contrast.
- `src/listeners/notifications.rs`: two tests for current versus stale assignment events.
- Debug Rust build and suite, Bun typecheck, frontend suite and build, and smoke plus live HTTP checks on a lane-only local PostgreSQL fixture passed. Live checks covered profile round-trip, sort query acceptance, and the sound asset response. Browser playback and visual theme switching were not verified end to end. Browser autoplay policies can block audio until the user interacts with the page.
