# Rust migration plan: backend (TypeScript/JavaScript)

1 package, 539 source files (181165 lines), 59 test files, 0 UI files, grouped into 214 units.

| Ready | Caution | Blocked | Keep in source language |
| ---: | ---: | ---: | ---: |
| 72 | 142 | 0 | 0 |

## Start here

Best first ports: safe to port (readiness) and worth porting (loops and string work, tests, size).

| # | Unit | Lines | Priority | Readiness | Tests | Bridge | Main risks |
| ---: | --- | ---: | ---: | ---: | ---: | --- | --- |
| 1 | `browser-page-requests.ts` | 80 | 74 | 93 | 0 | napi-rs | Insertion-ordered maps and object keys (4); Clock and random numbers (2) |
| 2 | `browser-control.ts` | 91 | 68 | 100 | 0 | napi-rs | - |
| 3 | `stderr-diagnostics.ts` | 144 | 67 | 79 | 1 | napi-rs | String offsets and slicing (3); Regexes built at runtime (1); Callback-shaped APIs (4) |
| 4 | `browser-shortcuts.ts` | 175 | 66 | 95 | 0 | napi-rs | Insertion-ordered maps and object keys (1); JSON round-trips (1) |
| 5 | `browser-location.ts` | 138 | 66 | 89 | 0 | napi-rs | Callback-shaped APIs (3); Insertion-ordered maps and object keys (2); URL and encoding APIs (1) |
| 6 | `image-size.ts` | 52 | 64 | 92 | 0 | napi-rs | Async and promises (4); Number semantics (5); Exceptions (1) |
| 7 | `team-chat-store.ts` | 425 | 64 | 78 | 1 | napi-rs | String offsets and slicing (1); Intl and locale-aware strings (1); Exceptions (8) |
| 8 | `automation-command.ts` | 44 | 62 | 98 | 0 | napi-rs | JSON round-trips (1) |
| 9 | `pi-messages.ts` | 97 | 61 | 79 | 0 | napi-rs | String offsets and slicing (2); Generators (4); Insertion-ordered maps and object keys (1) |
| 10 | `channel-replies.ts` | 65 | 60 | 90 | 0 | napi-rs | Insertion-ordered maps and object keys (1); Callback-shaped APIs (1) |

### `browser-page-requests.ts`

80 lines in 1 file, wave 0, priority 74, readiness 93, bridge **napi-rs**.

- Leaf: imports no other unit.
- Insertion-ordered maps and object keys x4: `browser-page-requests.ts:1`, `browser-page-requests.ts:29`, `browser-page-requests.ts:72`
- Clock and random numbers x2: `browser-page-requests.ts:34`, `browser-page-requests.ts:45`

### `browser-control.ts`

91 lines in 1 file, wave 5, priority 68, readiness 100, bridge **napi-rs**.

- Import cycle with thread-event-compaction-run.ts, provider-terminal-login.ts, provider-history-import.ts, mcp-handoff-log.ts, browser-tool-actions.ts, browser-tab-operations.ts, browser-script.ts, browser-profiles/, browser-policy.ts, browser-state.ts, browser-host-tab.ts, browser-element-notes.ts, browser-control-sessions.ts, browser-host.ts, routine-records.ts, provider-history-persistence.ts, pi-windows-shell.ts, pi-rpc.ts, pi-messages.ts, pi-key-providers.ts, routine-results/, workflows/, routine-flows/, openbot-tools.ts, pi-mcp.ts, pi-custom-endpoints.ts, pi-client.ts, opencode-usage.ts, opencode-agent-defaults.ts, muse-protocol.ts, muse-client.ts, kimi-usage.ts, kimi-sign-in-check.ts, hermes-settings.ts, grok-client.ts, acp-agent-command.ts, custom-acp-agents-client.ts, cline-free-models.ts, mcp-stdio-relay.ts, claude-workspace-sandbox.ts, conversation-snapshots.ts, claude-history.ts, browser-tools.ts, claude-client.ts, app-server-client.ts, antigravity-usage.ts, acp-flavor-antigravity.ts, provider-drivers.ts, messaging/whatsapp/, messaging/telegram/, messaging/slack/, messaging/discord/, messaging/, mcp-redaction.ts, mcp-server-store.ts, crm/, conversation-search.ts, conversation-read-store.ts, channel-routine-store.ts, channel-routine-scheduler.ts, channel-service.ts, channel-store.ts, channel-memory-store.ts, channel-management.ts, channel-history.ts, channel-request-returns.ts, agent-waits/, agent-tasks/, agent-store.ts, mailbox-store.ts, agent-threads/, agent-history-transfer.ts, agent-service.ts, agent-routine-store.ts, memory-store.ts, routine-store.ts, routine-tables.ts, openbot-database.ts, webhook-route-store.ts, openbot-database-schema.ts, database/, agent-memory-selection.ts, agent-memory-store.ts, acp-sign-in.ts, grok-media.ts, cursor-mcp-disabled.ts, acp-flavor.ts, acp-flavor-opencode.ts, agent/, process-confinement.ts, kimi-region.ts, cli.ts, mcp-provider-shapes.ts, mcp-probe.ts, agent-client.ts, acp-connection.ts, acp-configuration.ts, acp-client.ts: port them together.
- Imports `browser-tools.ts`: port it first, or port them together.

### `stderr-diagnostics.ts`

144 lines in 1 file, wave 0, priority 67, readiness 79, bridge **napi-rs**.

- Leaf: imports no other unit.
- 1 test file imports it directly.
- String offsets and slicing x3: `stderr-diagnostics.ts:12`, `stderr-diagnostics.ts:51`, `stderr-diagnostics.ts:53`
- Regexes built at runtime x1: `stderr-diagnostics.ts:4`
- Callback-shaped APIs x4: `stderr-diagnostics.ts:16`, `stderr-diagnostics.ts:17`, `stderr-diagnostics.ts:21`

### `browser-shortcuts.ts`

175 lines in 1 file, wave 0, priority 66, readiness 95, bridge **napi-rs**.

- Leaf: imports no other unit.
- Insertion-ordered maps and object keys x1: `browser-shortcuts.ts:130`
- JSON round-trips x1: `browser-shortcuts.ts:151`

### `browser-location.ts`

138 lines in 1 file, wave 0, priority 66, readiness 89, bridge **napi-rs**.

- Leaf: imports no other unit.
- Callback-shaped APIs x3: `browser-location.ts:4`, `browser-location.ts:49`, `browser-location.ts:51`
- Insertion-ordered maps and object keys x2: `browser-location.ts:47`, `browser-location.ts:48`
- URL and encoding APIs x1: `browser-location.ts:34`
- Exceptions x1: `browser-location.ts:33`

## Order by package

Packages come after the workspace packages they use. Inside a package, port by wave: a unit's imports are in earlier waves.

### 1. backend (`.`, node, 59 test files)

| Wave | Unit | Status | Lines | Readiness | Bridge | Main risks |
| ---: | --- | --- | ---: | ---: | --- | --- |
| 0 | `browser-recorder-permission.ts` | ready | 19 | 100 | napi-rs | - |
| 0 | `claude-user-config.ts` | caution | 6 | 100 | napi-rs | State outside the arguments (globals, environment) (1) |
| 0 | `pinch-zoom.ts` | caution | 18 | 100 | napi-rs | - |
| 0 | `test-deadlines.ts` | ready | 2 | 100 | napi-rs | - |
| 0 | `tls-certificate-errors.ts` | ready | 13 | 99 | napi-rs | Insertion-ordered maps and object keys (2) |
| 0 | `automation-command.ts` | ready | 44 | 98 | napi-rs | JSON round-trips (1) |
| 0 | `browser-cursor.ts` | caution | 47 | 98 | napi-rs | Insertion-ordered maps and object keys (2) |
| 0 | `path-containment.ts` | ready | 5 | 98 | napi-rs | - |
| 0 | `browser-screencast-pacing.ts` | caution | 38 | 96 | napi-rs | Callback-shaped APIs (3); Clock and random numbers (3) |
| 0 | `browser-shortcuts.ts` | ready | 175 | 95 | napi-rs | Insertion-ordered maps and object keys (1); JSON round-trips (1) |
| 0 | `claude-context-categories.ts` | caution | 43 | 95 | napi-rs | Insertion-ordered maps and object keys (1) |
| 0 | `host-memory.ts` | ready | 8 | 95 | napi-rs | Callback-shaped APIs (7) |
| 0 | `message-pins.ts` | caution | 4 | 95 | napi-rs | Class inheritance (1) |
| 0 | `restart-activity.ts` | ready | 20 | 95 | napi-rs | State outside the arguments (globals, environment) (1) |
| 0 | `browser-page-requests.ts` | ready | 80 | 93 | napi-rs | Insertion-ordered maps and object keys (4); Clock and random numbers (2) |
| 0 | `message-delete.ts` | caution | 8 | 93 | napi-rs | Class inheritance (1) |
| 0 | `pi-mcp-names.ts` | ready | 9 | 93 | napi-rs | String offsets and slicing (1) |
| 0 | `browser-session-cookies.ts` | ready | 34 | 92 | napi-rs | String offsets and slicing (2); Insertion-ordered maps and object keys (2) |
| 0 | `image-size.ts` | ready | 52 | 92 | napi-rs | Async and promises (4); Number semantics (5) |
| 0 | `opencode-windows-shell.ts` | caution | 55 | 92 | napi-rs | Insertion-ordered maps and object keys (1); State outside the arguments (globals, environment) (1) |
| 0 | `mailbox-delivery-gate.ts` | caution | 22 | 91 | napi-rs | Insertion-ordered maps and object keys (2); Callback-shaped APIs (2) |
| 0 | `channel-replies.ts` | ready | 65 | 90 | napi-rs | Insertion-ordered maps and object keys (1); Callback-shaped APIs (1) |
| 0 | `coalesced-passes.ts` | caution | 25 | 90 | napi-rs | Generators (2); Callback-shaped APIs (2) |
| 0 | `limited-body.ts` | caution | 32 | 90 | napi-rs | Generators (3); Callback-shaped APIs (1) |
| 0 | `antigravity-token-import.ts` | caution | 72 | 89 | napi-rs | Generators (2); Exceptions (3) |
| 0 | `browser-diagnostics.ts` | caution | 85 | 89 | napi-rs | String offsets and slicing (5); Clock and random numbers (2) |
| 0 | `browser-location.ts` | ready | 138 | 89 | napi-rs | Callback-shaped APIs (3); Insertion-ordered maps and object keys (2) |
| 0 | `near-wallet.ts` | caution | 31 | 89 | napi-rs | Callback-shaped APIs (4); Class inheritance (1) |
| 0 | `skill-frontmatter.ts` | ready | 26 | 89 | napi-rs | String offsets and slicing (1); Regex features the `regex` crate lacks (1) |
| 0 | `browser-consent.ts` | caution | 173 | 88 | napi-rs | Regexes built at runtime (1); JSON round-trips (4) |
| 0 | `file-errors.ts` | caution | 3 | 88 | napi-rs | Dynamic typing (1) |
| 0 | `leading-thought.ts` | ready | 71 | 88 | napi-rs | String offsets and slicing (8) |
| 0 | `message-run-ids.ts` | ready | 16 | 88 | napi-rs | String offsets and slicing (4); Number semantics (4) |
| 0 | `perf-probe-hooks.ts` | caution | 31 | 88 | napi-rs | Callback-shaped APIs (5); State outside the arguments (globals, environment) (1) |
| 0 | `disk-restore.ts` | ready | 17 | 87 | napi-rs | Generators (2); Callback-shaped APIs (2) |
| 0 | `with-timeout.ts` | caution | 14 | 87 | napi-rs | Class inheritance (1) |
| 0 | `attachment-effects.ts` | caution | 18 | 85 | napi-rs | Callback-shaped APIs (2); Async and promises (1) |
| 0 | `file-hash.ts` | ready | 74 | 84 | napi-rs | Generators (6); Async and promises (2) |
| 0 | `image-header-size.ts` | ready | 43 | 83 | napi-rs | Async and promises (4); Generators (2) |
| 0 | `provider-api-key-checks.ts` | ready | 44 | 83 | napi-rs | Generators (4); Insertion-ordered maps and object keys (2) |
| 0 | `effect-boundary.ts` | caution | 26 | 82 | napi-rs | Callback-shaped APIs (3); Async and promises (2) |
| 0 | `mcp-schema-loops.ts` | ready | 52 | 82 | napi-rs | String offsets and slicing (1); Regex features the `regex` crate lacks (1) |
| 0 | `model-text-limit.ts` | ready | 51 | 81 | napi-rs | String offsets and slicing (3); Callback-shaped APIs (1) |
| 0 | `browser-identity.ts` | ready | 80 | 80 | napi-rs | Regex features the `regex` crate lacks (4); String offsets and slicing (1) |
| 0 | `browser-effects.ts` | caution | 22 | 79 | napi-rs | Callback-shaped APIs (2); Class inheritance (1) |
| 0 | `encoded-model-id.ts` | ready | 25 | 79 | napi-rs | String offsets and slicing (10) |
| 0 | `process-launch.ts` | caution | 43 | 79 | napi-rs | Callback-shaped APIs (17) |
| 0 | `stderr-diagnostics.ts` | ready | 144 | 79 | napi-rs | String offsets and slicing (3); Regexes built at runtime (1) |
| 0 | `webhook-trigger.ts` | caution | 77 | 79 | napi-rs | String offsets and slicing (1); JSON round-trips (3) |
| 0 | `password-vault.ts` | ready | 66 | 76 | napi-rs | Callback-shaped APIs (3); Insertion-ordered maps and object keys (1) |
| 0 | `structured-output.ts` | caution | 41 | 76 | napi-rs | String offsets and slicing (2); Regex features the `regex` crate lacks (2) |
| 0 | `browser-snapshot-delivery.ts` | caution | 249 | 75 | napi-rs | String offsets and slicing (4); Insertion-ordered maps and object keys (3) |
| 0 | `routine-timer.ts` | caution | 113 | 74 | napi-rs | Date parsing (1); Callback-shaped APIs (6) |
| 0 | `browser-element-picker.ts` | ready | 616 | 71 | napi-rs | String offsets and slicing (4); JSON round-trips (7) |
| 0 | `user-files-bytes.ts` | caution | 114 | 71 | napi-rs | String offsets and slicing (1); Regex features the `regex` crate lacks (1) |
| 0 | `browser-tool-input.ts` | ready | 154 | 63 | napi-rs | String offsets and slicing (6); Regex features the `regex` crate lacks (4) |
| 0 | `opencode-config.ts` | ready | 302 | 61 | napi-rs | String offsets and slicing (3); Insertion-ordered maps and object keys (12) |
| 0 | `protocol.ts` | ready | 498 | 59 | napi-rs | String offsets and slicing (1); Dynamic typing (3) |
| 0 | `claude-stored-sign-in.ts` | ready | 225 | 56 | napi-rs | String offsets and slicing (1); Intl and locale-aware strings (1) |
| 0 | `atomic-json-file.ts` | caution | 115 | 47 | napi-rs | String offsets and slicing (1); Generators (12) |
| 0 | `agent-data/` | caution | 1319 | 0 | napi-rs | String offsets and slicing (14); Regex features the `regex` crate lacks (1) |
| 0 | `migrations/` | caution | 3002 | 0 | napi-rs | String offsets and slicing (86); Insertion-ordered maps and object keys (6) |
| 1 | `provider-processes.ts` | caution | 14 | 93 | napi-rs | Insertion-ordered maps and object keys (1) |
| 1 | `process-launch-output.ts` | caution | 124 | 89 | napi-rs | Dynamic typing (1); Class inheritance (1) |
| 1 | `routine-tool-schema.ts` | ready | 124 | 86 | napi-rs | Regex features the `regex` crate lacks (2) |
| 1 | `password-vault-router.ts` | caution | 46 | 85 | napi-rs | String offsets and slicing (1); Generators (5) |
| 1 | `stored-state-effects.ts` | caution | 6 | 83 | napi-rs | Class inheritance (1) |
| 1 | `mcp-effects.ts` | caution | 17 | 82 | napi-rs | Callback-shaped APIs (2); Async and promises (1) |
| 1 | `browser-navigation.ts` | caution | 220 | 81 | napi-rs | Callback-shaped APIs (2); Dynamic typing (1) |
| 1 | `provider-process-group.ts` | caution | 115 | 81 | napi-rs | Insertion-ordered maps and object keys (1); Async and promises (1) |
| 1 | `browser-fill-fields.ts` | caution | 83 | 80 | napi-rs | Generators (5); Callback-shaped APIs (4) |
| 1 | `vault-items.ts` | caution | 119 | 80 | napi-rs | Callback-shaped APIs (17) |
| 1 | `jsonl.ts` | ready | 87 | 72 | napi-rs | String offsets and slicing (4); Class inheritance (1) |
| 1 | `provider-temp.ts` | caution | 64 | 72 | napi-rs | Generators (6); Class inheritance (2) |
| 1 | `home-skills.ts` | ready | 69 | 68 | napi-rs | String offsets and slicing (2); Generators (10) |
| 1 | `browser-cdp-values.ts` | ready | 95 | 67 | napi-rs | Intl and locale-aware strings (2); Generators (7) |
| 1 | `versioned-json-store.ts` | ready | 115 | 67 | napi-rs | String offsets and slicing (1); Generators (15) |
| 1 | `network-address.ts` | ready | 74 | 65 | napi-rs | String offsets and slicing (9); Regex features the `regex` crate lacks (1) |
| 1 | `cursor-usage.ts` | caution | 261 | 63 | napi-rs | String offsets and slicing (1); Generators (26) |
| 1 | `provider-client-effects.ts` | ready | 39 | 62 | napi-rs | String offsets and slicing (1); Regex features the `regex` crate lacks (1) |
| 1 | `browser-recorder.ts` | caution | 494 | 38 | napi-rs | String offsets and slicing (2); Date parsing (1) |
| 1 | `workspace-paths.ts` | caution | 349 | 37 | napi-rs | String offsets and slicing (8); Regex features the `regex` crate lacks (1) |
| 2 | `channel-tools.ts` | ready | 131 | 92 | napi-rs | - |
| 2 | `acp-session-steering.ts` | caution | 19 | 90 | napi-rs | Generators (3) |
| 2 | `link-wallet.ts` | caution | 33 | 90 | napi-rs | Callback-shaped APIs (3); Class inheritance (1) |
| 2 | `channel-effects.ts` | caution | 17 | 89 | napi-rs | Class inheritance (1); Callback-shaped APIs (1) |
| 2 | `browser-press-guard.ts` | ready | 89 | 88 | napi-rs | Generators (13) |
| 2 | `browser-settle.ts` | ready | 84 | 85 | napi-rs | Generators (7); JSON round-trips (1) |
| 2 | `provider-history.ts` | ready | 28 | 85 | napi-rs | Callback-shaped APIs (2) |
| 2 | `pending-server-requests.ts` | caution | 76 | 81 | napi-rs | Callback-shaped APIs (4); Generators (2) |
| 2 | `browser-card-fill.ts` | ready | 148 | 72 | napi-rs | String offsets and slicing (5); Regex features the `regex` crate lacks (3) |
| 2 | `workflow-folders-store.ts` | caution | 116 | 72 | napi-rs | Generators (8); Callback-shaped APIs (3) |
| 2 | `browser-challenge.ts` | caution | 249 | 67 | napi-rs | String offsets and slicing (3); Generators (13) |
| 2 | `idle-thread-pool.ts` | caution | 190 | 66 | napi-rs | String offsets and slicing (1); Generators (23) |
| 2 | `dashboard-store.ts` | caution | 165 | 63 | napi-rs | Generators (18); Callback-shaped APIs (4) |
| 2 | `user-browsing-log.ts` | ready | 180 | 58 | napi-rs | String offsets and slicing (2); Regex features the `regex` crate lacks (2) |
| 2 | `windows-process-tree.ts` | caution | 133 | 56 | napi-rs | Generators (15); State outside the arguments (globals, environment) (3) |
| 2 | `browser-cdp-input.ts` | ready | 424 | 55 | napi-rs | String offsets and slicing (2); Regex features the `regex` crate lacks (1) |
| 2 | `library-folders-store.ts` | caution | 232 | 53 | napi-rs | Intl and locale-aware strings (2); Generators (17) |
| 2 | `agent-api-keys.ts` | caution | 420 | 31 | napi-rs | String offsets and slicing (1); Intl and locale-aware strings (1) |
| 2 | `sidebar-layout-store.ts` | caution | 485 | 25 | napi-rs | String offsets and slicing (5); Intl and locale-aware strings (3) |
| 2 | `attachment-files.ts` | caution | 781 | 21 | napi-rs | String offsets and slicing (5); Intl and locale-aware strings (1) |
| 2 | `local-mcp-bridge.ts` | caution | 596 | 21 | napi-rs | String offsets and slicing (4); Generators (47) |
| 2 | `browser-cdp-snapshot.ts` | caution | 1053 | 9 | napi-rs | String offsets and slicing (15); Regex features the `regex` crate lacks (4) |
| 2 | `mcp-oauth-proxy.ts` | caution | 547 | 8 | napi-rs | String offsets and slicing (7); Regex features the `regex` crate lacks (4) |
| 2 | `mcp-oauth-provider.ts` | caution | 1794 | 0 | napi-rs | Regex features the `regex` crate lacks (3); String offsets and slicing (2) |
| 3 | `browser-user-click.ts` | ready | 121 | 81 | napi-rs | Generators (8); Callback-shaped APIs (1) |
| 3 | `channel-images.ts` | caution | 88 | 78 | napi-rs | Generators (4); URL and encoding APIs (2) |
| 3 | `dashboard-refresher.ts` | caution | 271 | 63 | napi-rs | String offsets and slicing (1); Async and promises (9) |
| 4 | `browser-cdp.ts` | caution | 4334 | 0 | napi-rs | String offsets and slicing (20); Generators (671) |
| 5 | `browser-control.ts` | ready | 91 | 100 | napi-rs | - |
| 5 | `channel-routine-store.ts` | caution | 124 | 99 | napi-rs | Insertion-ordered maps and object keys (1); Class inheritance (1) |
| 5 | `cursor-mcp-disabled.ts` | caution | 35 | 99 | napi-rs | Exceptions (2); JSON round-trips (2) |
| 5 | `mcp-handoff-log.ts` | caution | 20 | 99 | napi-rs | Insertion-ordered maps and object keys (2) |
| 5 | `agent-memory-selection.ts` | caution | 34 | 97 | napi-rs | Exceptions (1) |
| 5 | `agent-routine-store.ts` | caution | 164 | 96 | napi-rs | Insertion-ordered maps and object keys (2); Class inheritance (1) |
| 5 | `muse-protocol.ts` | caution | 123 | 95 | napi-rs | - |
| 5 | `pi-custom-endpoints.ts` | caution | 150 | 93 | napi-rs | Generators (4); Insertion-ordered maps and object keys (1) |
| 5 | `pi-key-providers.ts` | ready | 105 | 91 | napi-rs | Generators (4) |
| 5 | `routine-tables.ts` | ready | 39 | 91 | napi-rs | - |
| 5 | `kimi-region.ts` | ready | 27 | 90 | napi-rs | Regex features the `regex` crate lacks (1); State outside the arguments (globals, environment) (1) |
| 5 | `provider-history-persistence.ts` | caution | 142 | 88 | napi-rs | Generators (7); Exceptions (1) |
| 5 | `thread-event-compaction-run.ts` | caution | 54 | 88 | napi-rs | Generators (5); Class inheritance (1) |
| 5 | `browser-control-sessions.ts` | caution | 87 | 85 | napi-rs | Intl and locale-aware strings (1); Insertion-ordered maps and object keys (3) |
| 5 | `browser-host-tab.ts` | caution | 171 | 84 | napi-rs | Callback-shaped APIs (4); URL and encoding APIs (1) |
| 5 | `hermes-settings.ts` | caution | 57 | 82 | napi-rs | String offsets and slicing (1); Dynamic typing (2) |
| 5 | `browser-tool-actions.ts` | ready | 149 | 81 | napi-rs | Callback-shaped APIs (9); Generators (3) |
| 5 | `kimi-sign-in-check.ts` | caution | 64 | 81 | napi-rs | Generators (8); Insertion-ordered maps and object keys (1) |
| 5 | `channel-memory-store.ts` | caution | 59 | 80 | napi-rs | Regex features the `regex` crate lacks (1); Intl and locale-aware strings (1) |
| 5 | `routine-records.ts` | caution | 130 | 80 | napi-rs | String offsets and slicing (1); Callback-shaped APIs (4) |
| 5 | `grok-media.ts` | ready | 85 | 79 | napi-rs | String offsets and slicing (2); Regex features the `regex` crate lacks (2) |
| 5 | `pi-messages.ts` | ready | 97 | 79 | napi-rs | String offsets and slicing (2); Generators (4) |
| 5 | `conversation-read-store.ts` | caution | 372 | 78 | napi-rs | String offsets and slicing (1); Insertion-ordered maps and object keys (3) |
| 5 | `provider-terminal-login.ts` | ready | 97 | 78 | napi-rs | Regex features the `regex` crate lacks (1); Generators (6) |
| 5 | `mcp-redaction.ts` | caution | 104 | 76 | napi-rs | String offsets and slicing (1); Insertion-ordered maps and object keys (7) |
| 5 | `openbot-tools.ts` | ready | 892 | 75 | napi-rs | - |
| 5 | `pi-windows-shell.ts` | ready | 103 | 74 | napi-rs | Generators (12); Insertion-ordered maps and object keys (4) |
| 5 | `acp-agent-command.ts` | caution | 81 | 72 | napi-rs | String offsets and slicing (1); Generators (10) |
| 5 | `channel-request-returns.ts` | caution | 194 | 72 | napi-rs | String offsets and slicing (2); Generators (6) |
| 5 | `agent-threads/` | caution | 552 | 71 | napi-rs | Insertion-ordered maps and object keys (3); Exceptions (7) |
| 5 | `openbot-database.ts` | ready | 666 | 70 | napi-rs | Insertion-ordered maps and object keys (3); Callback-shaped APIs (2) |
| 5 | `agent-history-transfer.ts` | caution | 210 | 69 | napi-rs | String offsets and slicing (1); Generators (8) |
| 5 | `claude-workspace-sandbox.ts` | ready | 207 | 69 | napi-rs | Generators (41); Async and promises (3) |
| 5 | `cline-free-models.ts` | caution | 87 | 69 | napi-rs | String offsets and slicing (2); Async and promises (3) |
| 5 | `pi-mcp.ts` | ready | 171 | 69 | napi-rs | String offsets and slicing (1); Regex features the `regex` crate lacks (1) |
| 5 | `channel-management.ts` | ready | 245 | 68 | napi-rs | Callback-shaped APIs (8); Insertion-ordered maps and object keys (5) |
| 5 | `mcp-server-store.ts` | caution | 295 | 68 | napi-rs | Callback-shaped APIs (2); Insertion-ordered maps and object keys (1) |
| 5 | `openbot-database-schema.ts` | caution | 175 | 68 | napi-rs | String offsets and slicing (5); Insertion-ordered maps and object keys (3) |
| 5 | `webhook-route-store.ts` | ready | 205 | 66 | napi-rs | Date parsing (2); Insertion-ordered maps and object keys (2) |
| 5 | `agent-waits/` | caution | 371 | 65 | napi-rs | Callback-shaped APIs (9); Insertion-ordered maps and object keys (2) |
| 5 | `browser-element-notes.ts` | caution | 194 | 64 | napi-rs | String offsets and slicing (3); Generators (13) |
| 5 | `browser-tools.ts` | ready | 612 | 62 | napi-rs | Regex features the `regex` crate lacks (1); URL and encoding APIs (2) |
| 5 | `browser-policy.ts` | ready | 119 | 61 | napi-rs | String offsets and slicing (3); Intl and locale-aware strings (1) |
| 5 | `conversation-search.ts` | ready | 361 | 59 | napi-rs | Generators (29); Class inheritance (4) |
| 5 | `kimi-usage.ts` | ready | 198 | 57 | napi-rs | Regex features the `regex` crate lacks (3); String offsets and slicing (1) |
| 5 | `browser-state.ts` | ready | 305 | 56 | napi-rs | String offsets and slicing (3); Intl and locale-aware strings (1) |
| 5 | `conversation-snapshots.ts` | ready | 471 | 55 | napi-rs | String offsets and slicing (2); Date parsing (2) |
| 5 | `antigravity-usage.ts` | ready | 309 | 54 | napi-rs | Date parsing (1); Async and promises (8) |
| 5 | `acp-connection.ts` | caution | 293 | 53 | napi-rs | Regex features the `regex` crate lacks (1); Generators (11) |
| 5 | `grok-client.ts` | caution | 274 | 52 | napi-rs | Date parsing (2); Regex features the `regex` crate lacks (1) |
| 5 | `opencode-agent-defaults.ts` | caution | 300 | 52 | napi-rs | String offsets and slicing (5); Regex features the `regex` crate lacks (1) |
| 5 | `opencode-usage.ts` | caution | 338 | 52 | napi-rs | String offsets and slicing (1); Date parsing (1) |
| 5 | `provider-history-import.ts` | ready | 512 | 52 | napi-rs | String offsets and slicing (1); Generators (21) |
| 5 | `agent-memory-store.ts` | caution | 392 | 49 | napi-rs | String offsets and slicing (4); Regexes built at runtime (1) |
| 5 | `memory-store.ts` | caution | 308 | 49 | napi-rs | String offsets and slicing (2); Regex features the `regex` crate lacks (2) |
| 5 | `pi-rpc.ts` | caution | 215 | 48 | napi-rs | String offsets and slicing (6); Regex features the `regex` crate lacks (1) |
| 5 | `mcp-stdio-relay.ts` | caution | 409 | 47 | napi-rs | String offsets and slicing (1); Async and promises (11) |
| 5 | `agent-client.ts` | caution | 194 | 46 | napi-rs | Regex features the `regex` crate lacks (5); String offsets and slicing (1) |
| 5 | `process-confinement.ts` | caution | 543 | 46 | napi-rs | String offsets and slicing (1); State outside the arguments (globals, environment) (26) |
| 5 | `browser-tab-operations.ts` | caution | 777 | 45 | napi-rs | Generators (104); Callback-shaped APIs (13) |
| 5 | `acp-sign-in.ts` | caution | 304 | 43 | napi-rs | String offsets and slicing (2); Regex features the `regex` crate lacks (1) |
| 5 | `browser-script.ts` | caution | 528 | 43 | napi-rs | String offsets and slicing (3); Generators (6) |
| 5 | `channel-routine-scheduler.ts` | caution | 364 | 43 | napi-rs | Date parsing (2); Generators (29) |
| 5 | `acp-flavor-opencode.ts` | caution | 368 | 37 | napi-rs | Regex features the `regex` crate lacks (22); String offsets and slicing (2) |
| 5 | `channel-store.ts` | caution | 1372 | 37 | napi-rs | String offsets and slicing (2); Insertion-ordered maps and object keys (13) |
| 5 | `channel-history.ts` | caution | 761 | 27 | napi-rs | String offsets and slicing (13); Generators (24) |
| 5 | `routine-results/` | caution | 572 | 27 | napi-rs | Date parsing (9); Generators (29) |
| 5 | `browser-profiles/` | caution | 563 | 25 | napi-rs | String offsets and slicing (8); Regex features the `regex` crate lacks (3) |
| 5 | `mcp-provider-shapes.ts` | caution | 548 | 24 | napi-rs | String offsets and slicing (1); Generators (19) |
| 5 | `custom-acp-agents-client.ts` | caution | 812 | 20 | napi-rs | String offsets and slicing (9); Regex features the `regex` crate lacks (1) |
| 5 | `acp-flavor-antigravity.ts` | caution | 472 | 18 | napi-rs | Regex features the `regex` crate lacks (44); String offsets and slicing (19) |
| 5 | `acp-flavor.ts` | caution | 707 | 15 | napi-rs | Regex features the `regex` crate lacks (15); String offsets and slicing (2) |
| 5 | `acp-configuration.ts` | caution | 850 | 14 | napi-rs | String offsets and slicing (1); Regex features the `regex` crate lacks (1) |
| 5 | `routine-store.ts` | caution | 1421 | 14 | napi-rs | Date parsing (6); String offsets and slicing (1) |
| 5 | `claude-history.ts` | caution | 1171 | 13 | napi-rs | String offsets and slicing (23); Date parsing (1) |
| 5 | `messaging/discord/` | caution | 910 | 9 | napi-rs | String offsets and slicing (7); Date parsing (1) |
| 5 | `provider-drivers.ts` | caution | 1609 | 3 | napi-rs | Regex features the `regex` crate lacks (2); Callback-shaped APIs (42) |
| 5 | `routine-flows/` | caution | 934 | 3 | napi-rs | Date parsing (3); String offsets and slicing (1) |
| 5 | `app-server-client.ts` | caution | 1194 | 1 | napi-rs | Regex features the `regex` crate lacks (4); String offsets and slicing (1) |
| 5 | `acp-client.ts` | caution | 5729 | 0 | napi-rs | String offsets and slicing (29); Regex features the `regex` crate lacks (11) |
| 5 | `agent-service.ts` | caution | 8338 | 0 | napi-rs | String offsets and slicing (10); Intl and locale-aware strings (2) |
| 5 | `agent-store.ts` | caution | 2166 | 0 | napi-rs | String offsets and slicing (8); Intl and locale-aware strings (3) |
| 5 | `agent-tasks/` | caution | 1051 | 0 | napi-rs | String offsets and slicing (12); Regex features the `regex` crate lacks (2) |
| 5 | `agent/` | caution | 54199 | 0 | napi-rs | String offsets and slicing (342); Regex features the `regex` crate lacks (175) |
| 5 | `browser-host.ts` | caution | 5209 | 0 | napi-rs | String offsets and slicing (10); Regex features the `regex` crate lacks (4) |
| 5 | `channel-service.ts` | caution | 4125 | 0 | napi-rs | String offsets and slicing (35); Regex features the `regex` crate lacks (7) |
| 5 | `claude-client.ts` | caution | 4382 | 0 | napi-rs | String offsets and slicing (21); Regex features the `regex` crate lacks (9) |
| 5 | `cli.ts` | caution | 1533 | 0 | napi-rs | Regex features the `regex` crate lacks (27); String offsets and slicing (10) |
| 5 | `crm/` | caution | 2961 | 0 | napi-rs | String offsets and slicing (25); Date parsing (8) |
| 5 | `database/` | caution | 7179 | 0 | napi-rs | String offsets and slicing (31); Date parsing (16) |
| 5 | `mailbox-store.ts` | caution | 4757 | 0 | napi-rs | String offsets and slicing (17); Intl and locale-aware strings (4) |
| 5 | `mcp-probe.ts` | caution | 764 | 0 | napi-rs | Regex features the `regex` crate lacks (8); String offsets and slicing (7) |
| 5 | `messaging/` | caution | 5261 | 0 | napi-rs | String offsets and slicing (25); Date parsing (5) |
| 5 | `messaging/slack/` | caution | 1187 | 0 | napi-rs | String offsets and slicing (9); Regex features the `regex` crate lacks (6) |
| 5 | `messaging/telegram/` | caution | 1117 | 0 | napi-rs | String offsets and slicing (17); Regex features the `regex` crate lacks (14) |
| 5 | `messaging/whatsapp/` | caution | 3119 | 0 | napi-rs | String offsets and slicing (24); Regex features the `regex` crate lacks (9) |
| 5 | `muse-client.ts` | caution | 1135 | 0 | napi-rs | String offsets and slicing (4); Regex features the `regex` crate lacks (2) |
| 5 | `pi-client.ts` | caution | 1497 | 0 | napi-rs | String offsets and slicing (12); Regex features the `regex` crate lacks (10) |
| 5 | `workflows/` | caution | 9320 | 0 | napi-rs | String offsets and slicing (57); Regex features the `regex` crate lacks (19) |
| 6 | `acp-agent-scan.ts` | ready | 73 | 81 | napi-rs | String offsets and slicing (1); Generators (5) |
| 6 | `team-chat-store.ts` | ready | 425 | 78 | napi-rs | String offsets and slicing (1); Intl and locale-aware strings (1) |
| 6 | `acp-agent-check.ts` | caution | 268 | 42 | napi-rs | String offsets and slicing (6); Generators (11) |
| 6 | `migration-harness.ts` | caution | 798 | 24 | napi-rs | String offsets and slicing (26); Regexes built at runtime (5) |
| 6 | `storage-usage.ts` | caution | 621 | 24 | napi-rs | String offsets and slicing (6); Regex features the `regex` crate lacks (1) |

## npm dependencies

| Package | Units | Rust | Fit | Note |
| --- | ---: | --- | --- | --- |
| `effect` | 130 | ? | unknown |  |
| `@openbot/contracts` | 113 | ? | unknown |  |
| `@openbot/i18n` | 79 | ? | unknown |  |
| `@openbot/logging` | 51 | ? | unknown |  |
| `@agentclientprotocol/sdk` | 9 | ? | unknown |  |
| `@openbot/team-client` | 9 | ? | unknown |  |
| `@modelcontextprotocol/sdk` | 6 | ? | unknown |  |
| `@openbot/telemetry` | 6 | ? | unknown |  |
| `electron` | 4 | ? | unknown |  |
| `tldts` | 3 | ? | unknown |  |
| `@muse-code/sdk` | 2 | ? | unknown |  |
| `@openbot/user-errors` | 2 | ? | unknown |  |
| `@anthropic-ai/claude-agent-sdk` | 1 | ? | unknown |  |
| `@jitl/quickjs-wasmfile-release-sync` | 1 | ? | unknown |  |
| `@modelcontextprotocol/client` | 1 | ? | unknown |  |
| `@openbot/whatsapp` | 1 | ? | unknown |  |
| `quickjs-emscripten-core` | 1 | ? | unknown |  |
| `zod` | 13 | serde, garde | partial | Schemas become types plus validation; error messages will differ. |
| `yaml` | 2 | saphyr, serde_yaml_ng | partial | Parsing is covered. No crate rewrites YAML while keeping comments and layout. |
| `smol-toml` | 1 | toml | good |  |

## Risk guide

- **String offsets and slicing** (High): Rust slices strings at UTF-8 byte offsets that fall on character boundaries. Convert offsets from the source's indexing units as needed and test with non-ASCII text.
- **Regex features the `regex` crate lacks** (High): Lookaround, backreferences and the `y` flag are not in the `regex` crate. Use `fancy-regex` for those patterns, or rewrite them, and test them on non-ASCII text: `\w`, `\b` and case-insensitive matching differ between engines even where a pattern compiles. JS `/i` without `u` never matches a non-ASCII letter to an ASCII one, Rust `(?i)` does (`ſ` matches `s`, the Kelvin sign `K` matches `k`): write `(?i-u)` or compare with `eq_ignore_ascii_case`.
- **Regexes built at runtime** (High): Patterns come from data or config, in the original language's regex syntax. Rust regex syntax differs, so user-visible behavior can change. Pin it with tests on real patterns.
- **Dynamic typing** (Medium): Values whose shape is checked at runtime need an explicit Rust enum or `serde_json::Value`.
- **Insertion-ordered maps and object keys** (Medium): JS Map, Set and object keys keep insertion order. `HashMap` does not: use `indexmap` wherever order reaches output. With serde_json's `preserve_order`, `Map::remove` swaps the last key into the hole: use `shift_remove` for JS `delete`. Sort with `js::sort` when a comparator can return NaN: the order then depends on V8's algorithm.
- **Exceptions** (Low): Represent source exceptions with `Result`. Preserve the original exception type and message when errors cross the bridge.
- **Async and promises** (Medium): Promises become futures. Bridge with napi-rs `async fn` or `wasm-bindgen-futures`, or keep the async shell in JS and port the sync core.
- **Generators** (Medium): Lazy generators become iterators, or return a collected Vec across the bridge.
- **Class inheritance** (Medium): Class hierarchies become traits plus composition; `instanceof` checks become enums.
- **Reflection and prototypes** (Medium): Proxy, Reflect, Symbol and prototype tricks need a redesign, not a translation.
- **Callback-shaped APIs** (Medium): Function-typed parameters and methods cross the bridge on every call. Keep boundaries coarse: pass data in, get data out.
- **Number semantics** (Low): JS numbers are f64; bitwise ops truncate to i32; parseInt is lenient. Pick Rust integer types deliberately. Printing differs: `${n}` gives `1e+21`, `1e-7` and `0` for -0 where Rust's `{}` does not, so use `js::number_to_string`. `Math.round` rounds halves up (-2.5 gives -2), Rust's `round` away from zero: use `js::math_round`. `toFixed` rounds exact halves up ((2.5).toFixed(0) is "3"), Rust's `{:.0}` to even.
- **JSON round-trips** (Low): JSON.stringify key order and number formatting must match `serde_json` output if the result is user-visible.
- **Clock and random numbers** (Low): Results that depend on the time or on random numbers differ on every run, so a plain recording cannot pin them down. Record with `record --pin-clock` (TS/JS with the napi bridge, Python): `Date.now()`, `new Date()` and `Math.random` (`time.time`, `datetime.now` and `random`) then return fixed values during record, diff and gate, and the port reads the same ones from `src/port/pinned.rs` (`now_ms()`, `random()`, a documented mulberry32). Or pass the time and the seed in as parameters.
- **Intl and locale-aware strings** (High): `Intl.Segmenter`, `Intl.Collator`, `normalize` and the `toLocale*` methods run on the engine's ICU data. ICU4X (`icu_segmenter`, `icu_collator`, `icu_normalizer`) covers them, but engines still differ at the edges: V8 splits a katakana compound such as "ドラゴンクエスト" with its CJK dictionary where ICU4X keeps it whole. Record CJK, Thai and accented inputs, and list a difference you accept in `known-diffs.jsonl`.
- **Date parsing** (High): `Date.parse` and `new Date(string)` accept implementation-defined formats: V8 takes `Wed, 25 Nov 2026 10:00:00 GMT`, `May 1, 21` and `Wed Sep 1 2021 08:43:51 (Coordinated Universal Time)`, rolls `2026-02-30` over to 2 March, and reads a date-time without a zone in local time. No crate parses the same set. Port the formats the data really holds, and test them with a generator of date strings, not only the recorded cases: dates inside other encodings rarely come out of `record` or `fuzz`.
- **URL and encoding APIs** (Medium): `new URL` and `URLSearchParams` follow the WHATWG URL standard: the `url` crate does too (`host` with a default port dropped, IDNA to Punycode, `query_pairs` for `searchParams`). `atob` validates its input before decoding, `TextDecoder` replaces bad UTF-8 and drops a leading BOM, `btoa` takes Latin-1: port each exactly, and record malformed inputs.
- **State outside the arguments (globals, environment)** (Medium): A function that reads or changes a module, package or global variable, or reads the environment, does not depend on its arguments alone: a port owns a second copy of the variable (other code of the source module no longer sees its changes) and a recording holds this machine's value. `bridge` keeps such an export in the source language; port it together with the state, or pass the state in as a parameter.
