# Cobertura do port

Gerado por `bun ui/coverage.ts`. Conta os canais IPC do contrato do OpenBot
(`packages/contracts/src/ipc-endpoints.ts`) que o backend em Rust responde.

**257 de 1004 canais (26%).**

| Área | Em Rust | Faltam |
|---|---:|---:|
| `agent` | 95 | 109 |
| `messaging` | 4 | 60 |
| `servers` | 7 | 48 |
| `host-admin` | 7 | 47 |
| `provider-admin` | 1 | 43 |
| `app` | 37 | 37 |
| `browser` | 4 | 35 |
| `voice` | 0 | 34 |
| `auth` | 5 | 30 |
| `email` | 2 | 25 |
| `host` | 1 | 20 |
| `vault` | 0 | 17 |
| `near-wallet` | 1 | 15 |
| `github-connector` | 1 | 14 |
| `agent-dock` | 1 | 12 |
| `dynamic-island` | 4 | 11 |
| `onepassword-connector` | 1 | 11 |
| `storage` | 2 | 11 |
| `password-managers` | 1 | 10 |
| `hosted-servers` | 1 | 9 |
| `agent-import` | 0 | 9 |
| `billing` | 0 | 8 |
| `crm` | 2 | 8 |
| `instance-transfer` | 0 | 8 |
| `browser-dock` | 0 | 7 |
| `computer-use` | 0 | 7 |
| `update` | 5 | 7 |
| `remote-desktop` | 1 | 7 |
| `provider-runtimes` | 1 | 6 |
| `acp-registry` | 0 | 6 |
| `bitwarden-connector` | 1 | 6 |
| `agent-templates` | 1 | 6 |
| `terminal` | 0 | 5 |
| `skills` | 11 | 5 |
| `provider-detection` | 0 | 5 |
| `link-account` | 0 | 5 |
| `hosted-sites` | 0 | 5 |
| `license` | 0 | 5 |
| `workflows` | 27 | 5 |
| `custom-agents` | 1 | 4 |
| `notifications` | 2 | 4 |
| `custom-providers` | 1 | 3 |
| `credits` | 3 | 3 |
| `local-servers` | 0 | 3 |
| `maintenance` | 0 | 2 |
| `background-processes` | 0 | 2 |
| `marketplace-agents` | 5 | 2 |
| `shared` | 0 | 2 |
| `mac-automation` | 0 | 1 |
| `referral` | 0 | 1 |
| `plugins` | 1 | 1 |
| `marketplace` | 1 | 1 |
| `routine-feed` | 3 | 0 |
| `routine-results` | 5 | 0 |
| `events` | 11 | 0 |

## Canais que faltam

### agent

- `agent:get-analytics`
- `agent:channels:read`
- `agent:channels:command`
- `agent:channels:delete`
- `agent:channels:delete-message`
- `agent:channels:set-image`
- `agent:channels:clear-context`
- `agent:channels:delete-history`
- `agent:channels:compact-context`
- `agent:channels:compact-availability`
- `agent:notification-rules:get`
- `agent:notification-rules:set-defaults`
- `agent:notification-rules:set-exception`
- `agent:notification-rules:remove-exception`
- `agent:generate-profile`
- `agent:save-profile`
- `agent:ask-side-question`
- `agent:save-skill-suggestion`
- `agent:set-voices`
- `agent:open-message-link`
- `agent:paste-message-link`
- `agent:cancel-message-link`
- `agent:search-conversation-files`
- `agent:withdraw-feedback`
- `agent:cancel-wait`
- `agent:tasks:list-archived`
- `agent:tasks:read`
- `agent:tasks:read-page`
- `agent:tasks:read-around`
- `agent:tasks:start`
- `agent:tasks:run-queued-message`
- `agent:tasks:branch`
- `agent:tasks:stop`
- `agent:tasks:close`
- `agent:tasks:reopen`
- `agent:tasks:rename`
- `agent:tasks:delete`
- `agent:tasks:mark-read`
- `agent:compact-context`
- `agent:tasks:compact-context`
- `agent:respond-to-prompt`
- `agent:respond-to-approval`
- `agent:read-pending-approval`
- `agent:read-media-approval`
- `agent:respond-to-media-approval`
- `agent:respond-to-credits-hold`
- `agent:set-credits-ask-muted`
- `agent:read-credits-ask-muted`
- `agent:list-pending-prompts`
- `agent:respond-to-browser-secret`
- `agent:respond-to-browser-takeover`
- `agent:sync-changed`
- `agent:automation-run-command`
- `agent:channel-memories:list`
- `agent:channel-memories:create`
- `agent:channel-memories:update`
- `agent:channel-memories:delete`
- `agent:channel-memories:clear`
- `agent:channel-folders:list`
- `agent:channel-folders:choose`
- `agent:channel-folders:add`
- `agent:channel-folders:remove`
- `agent:channel-folders:browse`
- `agent:channel-routines:list`
- `agent:channel-routines:create`
- `agent:channel-routines:update`
- `agent:channel-routines:delete`
- `agent:channel-routines:test`
- `agent:channel-routines:runs`
- `agent:import-attachment-data`
- `agent:choose-attachments`
- `agent:discard-draft-attachment`
- `agent:download-attachments`
- `agent:open-attachment`
- `agent:stop-attachment-download`
- `agent:attachment-download`
- `agent:open-shared-file`
- `agent:open-workspace-file`
- `agent:preview-shared-file`
- `agent:preview-workspace-file`
- `agent:release-file-preview`
- `agent:add-preview-page`
- `agent:list-workspace-directory`
- `agent:import-attachments`
- `agent:attachment-import-progress`
- `agent:admin:preview-template`
- `agent:admin:publish-template`
- `agent:admin:unpublish-template`
- `agent:admin:list-browser-profiles`
- `agent:admin:create-browser-profile`
- `agent:admin:edit-browser-profile`
- `agent:admin:clear-browser-data`
- `agent:admin:delete-browser-profile`
- `agent:admin:get-browser-profile`
- `agent:admin:update-browser-profile`
- `agent:admin:list-browser-proxies`
- `agent:admin:save-browser-proxy`
- `agent:admin:delete-browser-proxy`
- `agent:admin:set-browser-profile-proxy`
- `agent:admin:get-browser-computer-sharing`
- `agent:admin:set-browser-computer-sharing`
- `agent:admin:list-browser-tab-profiles`
- `agent:admin:list-skills`
- `agent:admin:install-skill`
- `agent:admin:uninstall-skill`
- `agent:admin:set-skill-enabled`
- `agent:admin:read-github-skills`
- `agent:admin:add-marketplace-agent`
- `agent:admin:add-template-agent`

### messaging

- `messaging:connect-slack-workspace`
- `messaging:disconnect-slack-workspace`
- `messaging:reconnect-slack-workspace`
- `messaging:set-slack-enabled`
- `messaging:add-slack-orchestrator`
- `messaging:connect-discord-guild`
- `messaging:disconnect-discord-guild`
- `messaging:reconnect-discord-guild`
- `messaging:set-discord-enabled`
- `messaging:add-discord-orchestrator`
- `messaging:get-discord-access`
- `messaging:list-discord-roles`
- `messaging:set-discord-access`
- `messaging:connect-telegram-chat`
- `messaging:disconnect-telegram-chat`
- `messaging:reconnect-telegram-chat`
- `messaging:set-telegram-enabled`
- `messaging:add-telegram-orchestrator`
- `messaging:start-whatsapp-link`
- `messaging:get-whatsapp-link-state`
- `messaging:cancel-whatsapp-link`
- `messaging:disconnect-whatsapp-number`
- `messaging:reconnect-whatsapp-number`
- `messaging:set-whatsapp-enabled`
- `messaging:add-whatsapp-orchestrator`
- `messaging:list-whatsapp-groups`
- `messaging:add-whatsapp-sender`
- `messaging:remove-whatsapp-sender`
- `messaging:answer-whatsapp-request`
- `messaging:set-whatsapp-own-number`
- `messaging:set-whatsapp-working-message`
- `messaging:set-whatsapp-status-reactions`
- `messaging:set-whatsapp-sender-read-only`
- `messaging:set-whatsapp-group-every-message`
- `messaging:host-overview`
- `messaging:host-connect`
- `messaging:host-disconnect`
- `messaging:host-reconnect`
- `messaging:host-set-enabled`
- `messaging:host-add-orchestrator`
- `messaging:host-get-discord-access`
- `messaging:host-list-discord-roles`
- `messaging:host-set-discord-access`
- `messaging:host-get-whatsapp-overview`
- `messaging:host-start-whatsapp-link`
- `messaging:host-get-whatsapp-link-state`
- `messaging:host-cancel-whatsapp-link`
- `messaging:host-disconnect-whatsapp-number`
- `messaging:host-reconnect-whatsapp-number`
- `messaging:host-set-whatsapp-enabled`
- `messaging:host-add-whatsapp-orchestrator`
- `messaging:host-list-whatsapp-groups`
- `messaging:host-add-whatsapp-sender`
- `messaging:host-remove-whatsapp-sender`
- `messaging:host-answer-whatsapp-request`
- `messaging:host-set-whatsapp-own-number`
- `messaging:host-set-whatsapp-working-message`
- `messaging:host-set-whatsapp-status-reactions`
- `messaging:host-set-whatsapp-sender-read-only`
- `messaging:host-set-whatsapp-group-every-message`

### servers

- `servers:select`
- `servers:reorder`
- `servers:set-hidden`
- `servers:join`
- `servers:preview-invite`
- `servers:login`
- `servers:retry-connection`
- `servers:remove`
- `servers:get-presence`
- `servers:refresh-identity`
- `servers:list-members`
- `servers:update-member`
- `servers:remove-member`
- `servers:list-invites`
- `servers:revoke-invite`
- `servers:create-invite`
- `servers:get-owner-transfer`
- `servers:start-owner-transfer`
- `servers:cancel-owner-transfer`
- `servers:set-typing`
- `servers:presence`
- `servers:list-direct-threads`
- `servers:read-direct-conversation`
- `servers:read-direct-conversation-page`
- `servers:send-direct-message`
- `servers:mark-direct-read`
- `servers:set-direct-typing`
- `servers:direct-message`
- `servers:direct-typing`
- `servers:invite`
- `servers:mcp:save`
- `servers:mcp:remove`
- `servers:mcp:set-enabled`
- `servers:mcp:test`
- `servers:mcp:sign-in`
- `servers:mcp:sign-in-page`
- `servers:mcp:sign-in-relay`
- `servers:mcp:open-sign-in-relay`
- `servers:mcp:complete-sign-in-relay`
- `servers:mcp:cancel-sign-in`
- `servers:mcp:copy-sign-in-link`
- `servers:mcp:sign-out`
- `servers:mcp:list-sign-ins`
- `servers:mcp:sign-in-app`
- `servers:mcp:save-sign-in-app`
- `servers:mcp:remove-sign-in-app`
- `servers:mcp:get-access`
- `servers:mcp:set-access`

### host-admin

- `host-admin:update-identity`
- `host-admin:rotate-host-key`
- `host-admin:restart-host`
- `host-admin:get-release-status`
- `host-admin:check-release`
- `host-admin:get-update-status`
- `host-admin:check-for-update`
- `host-admin:start-update`
- `host-admin:cancel-update`
- `host-admin:set-update-settings`
- `host-admin:get-update-early-access`
- `host-admin:set-update-early-access`
- `host-admin:get-signal-home`
- `host-admin:set-signal-home`
- `host-admin:get-voice-model`
- `host-admin:change-voice-model`
- `host-admin:get-turn-limits`
- `host-admin:set-turn-limits`
- `host-admin:get-agent-limit`
- `host-admin:set-agent-limit`
- `host-admin:get-memory-review`
- `host-admin:set-memory-review`
- `host-admin:get-skill-learning`
- `host-admin:set-skill-learning`
- `host-admin:get-browsing-memory`
- `host-admin:set-browsing-memory`
- `host-admin:set-remote-chat-content`
- `host-admin:remote-chat-content`
- `host-admin:get-machine-alerts`
- `host-admin:set-machine-alerts`
- `host-admin:get-prompt-cache-ttl`
- `host-admin:set-prompt-cache-ttl`
- `host-admin:get-cache-expiry-compaction`
- `host-admin:set-cache-expiry-compaction`
- `host-admin:get-media-approval-credits`
- `host-admin:set-media-approval-credits`
- `host-admin:get-claude-user-setup`
- `host-admin:set-claude-user-setup`
- `host-admin:get-context-compaction-sizes`
- `host-admin:set-context-compaction-size`
- `host-admin:get-provider-environment`
- `host-admin:set-provider-environment`
- `host-admin:get-model-visibility`
- `host-admin:set-model-visibility`
- `host-admin:get-agent-access`
- `host-admin:set-agent-access`
- `host-admin:get-audit-log`

### provider-admin

- `provider-admin:start-code-login`
- `provider-admin:submit-code-login`
- `provider-admin:cancel-code-login`
- `provider-admin:start-host-sign-in`
- `provider-admin:host-sign-in-status`
- `provider-admin:cancel-host-sign-in`
- `provider-admin:accounts`
- `provider-admin:start-account-sign-in`
- `provider-admin:account-sign-in-status`
- `provider-admin:cancel-account-sign-in`
- `provider-admin:connect-account-key`
- `provider-admin:start-account-code-login`
- `provider-admin:submit-account-code-login`
- `provider-admin:account-code-login-status`
- `provider-admin:cancel-account-code-login`
- `provider-admin:host-default-provider`
- `provider-admin:set-host-default-provider`
- `provider-admin:rename-account`
- `provider-admin:remove-account`
- `provider-admin:set-account-pool`
- `provider-admin:set-live-voice-account`
- `provider-admin:usage-resets`
- `provider-admin:reset-usage`
- `provider-admin:sign-out`
- `provider-admin:start-relay-sign-in`
- `provider-admin:start-account-relay-sign-in`
- `provider-admin:relay-sign-in-status`
- `provider-admin:open-relay-sign-in`
- `provider-admin:paste-relay-sign-in`
- `provider-admin:cancel-relay-sign-in`
- `provider-admin:get-api-key-state`
- `provider-admin:set-api-key`
- `provider-admin:clear-api-key`
- `provider-admin:get-runtimes`
- `provider-admin:download-runtime`
- `provider-admin:cancel-runtime`
- `provider-admin:check-runtime-updates`
- `provider-admin:list-custom-providers`
- `provider-admin:save-custom-provider`
- `provider-admin:update-custom-provider`
- `provider-admin:delete-custom-provider`
- `provider-admin:provider-use`
- `provider-admin:set-provider-use`

### app

- `app:save-setup`
- `app:setup-state`
- `app:get-analytics-default`
- `app:get-remote-network-route`
- `app:set-remote-network-route`
- `app:list-installed-fonts`
- `app:open-settings`
- `app:open-update-settings`
- `app:choose-external-link-app`
- `app:external-link-fallback`
- `app:open-chat-window`
- `app:chat-windows`
- `app:open-email-window`
- `app:open-dashboard-window`
- `app:quit-shortcut-hint`
- `app:set-provider-on`
- `app:connect-provider`
- `app:connect-provider-mainland-china`
- `app:cancel-provider-sign-in`
- `app:refresh-agent-providers`
- `app:restart-provider`
- `app:cancel-provider-restart`
- `app:choose-installed-cli`
- `app:update-provider-cli`
- `app:set-provider-api-key`
- `app:clear-provider-api-key`
- `app:get-provider-api-key-state`
- `app:start-provider-code-login`
- `app:cancel-provider-code-login`
- `app:connect-provider-account`
- `app:connect-provider-account-key`
- `app:cancel-provider-account-sign-in`
- `app:rename-provider-account`
- `app:remove-provider-account`
- `app:set-provider-account-pool`
- `app:set-live-voice-account`
- `app:sign-out-provider`

### browser

- `browser:open`
- `browser:activate`
- `browser:navigate`
- `browser:reload`
- `browser:stop`
- `browser:close`
- `browser:take-control`
- `browser:release-control`
- `browser:answer-permission`
- `browser:teach-start`
- `browser:teach-stop`
- `browser:list-tabs`
- `browser:capture-preview`
- `browser:start-live-view`
- `browser:stop-live-view`
- `browser:live-view-event`
- `browser:display-state-event`
- `browser:picture-in-picture-open`
- `browser:picture-in-picture-dock`
- `browser:picture-in-picture-hide`
- `browser:picture-in-picture-event`
- `browser:window-open`
- `browser:window-close`
- `browser:window-focus`
- `browser:window-dock`
- `browser:window-model-publish`
- `browser:window-model-get`
- `browser:window-action`
- `browser:window-model-event`
- `browser:window-event`
- `browser:local-sign-in-open`
- `browser:local-sign-in-finish`
- `browser:http-sign-in-answer`
- `browser:element-notes-change`
- `browser:element-notes-take`

### voice

- `voice:get-model-status`
- `voice:get-model-statuses`
- `voice:prepare-model`
- `voice:download-model`
- `voice:cancel-model-download`
- `voice:remove-model`
- `voice:get-settings`
- `voice:set-settings`
- `voice:transcribe`
- `voice:set-api-key`
- `voice:start-stream`
- `voice:append-stream`
- `voice:finish-stream`
- `voice:cancel-stream`
- `voice:model-status`
- `voice:stream-transcript`
- `voice:get-speech-settings`
- `voice:set-speech-settings`
- `voice:get-speech-model-status`
- `voice:set-speech-api-key`
- `voice:download-speech-model`
- `voice:cancel-speech-model-download`
- `voice:remove-speech-model`
- `voice:speak`
- `voice:warm-speech`
- `voice:keep-recording`
- `voice:speech-model-status`
- `voice:get-server`
- `voice:probe-server`
- `voice:set-server`
- `voice:server-settings`
- `voice:start-live`
- `voice:stop-live`
- `voice:live-event`

### auth

- `auth:request-email-code`
- `auth:verify-email-code`
- `auth:update-name`
- `auth:update-avatar`
- `auth:update-chat-color`
- `auth:create-mobile-connect`
- `auth:cancel-mobile-connect`
- `auth:get-mobile-connect-link`
- `auth:create-mobile-connect-link`
- `auth:revoke-mobile-connect-link`
- `auth:list-mobile-connected-devices`
- `auth:list-account-sessions`
- `auth:revoke-account-session`
- `auth:revoke-mobile-connected-device`
- `auth:open-company-sign-in`
- `auth:company-sign-in:get`
- `auth:company-sign-in:test`
- `auth:company-sign-in:cancel-test`
- `auth:company-sign-in:set-enabled`
- `auth:company-sign-in:remove`
- `auth:company-sign-in:create-scim-token`
- `auth:company-sign-in:revoke-scim-token`
- `auth:accept-owner-transfer`
- `auth:decline-owner-transfer`
- `auth:answer-extension-sign-in-request`
- `auth:deny-extension-sign-in-request`
- `auth:unsnooze-extension-sign-in`
- `auth:event`
- `auth:owner-transfers-changed`
- `auth:extension-sign-in-requests-changed`

### email

- `email:overview`
- `email:detect`
- `email:add-account`
- `email:update-account`
- `email:remove-account`
- `email:list`
- `email:thread`
- `email:apply`
- `email:send`
- `email:save-attachment`
- `email:inline-picture`
- `email:save-draft`
- `email:delete-draft`
- `email:enhance`
- `email:templates`
- `email:save-template`
- `email:remove-template`
- `email:save-signature`
- `email:remove-signature`
- `email:set-default-signature`
- `email:signature-cards`
- `email:save-signature-card`
- `email:add-picture`
- `email:picture`
- `email:suggest`

### host

- `host:get-analytics`
- `host:configure`
- `host:update-identity`
- `host:rotate-identity-key`
- `host:get-presence`
- `host:start`
- `host:stop`
- `host:recheck-screen-recording`
- `host:list-members`
- `host:create-invite`
- `host:list-invites`
- `host:revoke-invite`
- `host:update-member`
- `host:remove-member`
- `host:list-sessions`
- `host:revoke-session`
- `host:get-remote-control-policy`
- `host:set-remote-control-policy`
- `host:stop-remote-control`
- `host:event`

### vault

- `vault:list`
- `vault:save`
- `vault:delete`
- `vault:reveal`
- `vault:copy`
- `vault:import-csv`
- `vault:reset`
- `vault:codes`
- `vault:changed`
- `vault:host-list`
- `vault:host-save`
- `vault:host-delete`
- `vault:host-reveal`
- `vault:host-copy`
- `vault:host-reset`
- `vault:host-codes`
- `vault:host-import-csv`

### near-wallet

- `near-wallet:create`
- `near-wallet:set-budget`
- `near-wallet:set-agents`
- `near-wallet:renew-grant`
- `near-wallet:freeze`
- `near-wallet:unfreeze`
- `near-wallet:deposit`
- `near-wallet:save-rule`
- `near-wallet:remove-rule`
- `near-wallet:allow-payment`
- `near-wallet:open-signing`
- `near-wallet:cancel-signing`
- `near-wallet:check-backup`
- `near-wallet:disconnect`
- `near-wallet:changed`

### github-connector

- `github-connector:connect`
- `github-connector:cancel`
- `github-connector:disconnect`
- `github-connector:repositories`
- `github-connector:open-verification`
- `github-connector:open-install`
- `github-connector:changed`
- `github-connector:host-status`
- `github-connector:host-connect`
- `github-connector:host-cancel`
- `github-connector:host-disconnect`
- `github-connector:host-repositories`
- `github-connector:host-open-verification`
- `github-connector:host-open-install`

### agent-dock

- `agent-dock:get-presentation`
- `agent-dock:presentation`
- `agent-dock:perform-action`
- `agent-dock:action`
- `agent-dock:set-interactive`
- `agent-dock:set-input-region`
- `agent-dock:set-extent`
- `agent-dock:set-xwayland`
- `agent-dock:close-chat`
- `agent-dock:list-displays`
- `agent-dock:drag`
- `agent-dock:moved`

### dynamic-island

- `dynamic-island:publish-presentation`
- `dynamic-island:get-presentation`
- `dynamic-island:presentation`
- `dynamic-island:geometry`
- `dynamic-island:perform-action`
- `dynamic-island:perform-haptic`
- `dynamic-island:action`
- `dynamic-island:open-browser-takeover`
- `dynamic-island:set-interactive`
- `dynamic-island:set-input-region`
- `dynamic-island:set-xwayland`

### onepassword-connector

- `onepassword-connector:check-setup`
- `onepassword-connector:install-cli`
- `onepassword-connector:open-app`
- `onepassword-connector:connect`
- `onepassword-connector:connect-with-token`
- `onepassword-connector:cancel`
- `onepassword-connector:disconnect`
- `onepassword-connector:changed`
- `onepassword-connector:host-status`
- `onepassword-connector:host-connect-with-token`
- `onepassword-connector:host-disconnect`

### storage

- `storage:get-usage`
- `storage:get-machine-metrics`
- `storage:delete-file`
- `storage:clear`
- `storage:open-file`
- `storage:open-location`
- `storage:get-library-folders`
- `storage:change-library-folders`
- `storage:change-dashboard`
- `storage:get-removable-runtimes`
- `storage:remove-removable-runtimes`

### password-managers

- `password-managers:connect`
- `password-managers:cancel`
- `password-managers:disconnect`
- `password-managers:open-sign-in`
- `password-managers:changed`
- `password-managers:host-list`
- `password-managers:host-connect`
- `password-managers:host-cancel`
- `password-managers:host-disconnect`
- `password-managers:host-open-sign-in`

### hosted-servers

- `hosted-servers:plans`
- `hosted-servers:create`
- `hosted-servers:open-checkout`
- `hosted-servers:open-custom-checkout`
- `hosted-servers:delete`
- `hosted-servers:lifecycle`
- `hosted-servers:wake`
- `hosted-servers:restart`
- `hosted-servers:create-server-claim`

### agent-import

- `agent-import:choose`
- `agent-import:apply`
- `agent-import:discard`
- `agent-import:read-skill`
- `agent-import:save-skill`
- `agent-import:read-hermes`
- `agent-import:choose-hermes`
- `agent-import:apply-hermes`
- `agent-import:discard-hermes`

### billing

- `billing:get-state`
- `billing:open-portal`
- `billing:buy-storage`
- `billing:preview-plan-change`
- `billing:change-plan`
- `billing:request-plan-move`
- `billing:get-details`
- `billing:set-details`

### crm

- `crm:overview`
- `crm:customers`
- `crm:payments`
- `crm:activity`
- `crm:apply`
- `crm:source-connect`
- `crm:source-disconnect`
- `crm:source-sync`

### instance-transfer

- `instance-transfer:summary`
- `instance-transfer:export`
- `instance-transfer:show-export`
- `instance-transfer:choose`
- `instance-transfer:apply`
- `instance-transfer:discard`
- `instance-transfer:copy`
- `instance-transfer:upload-progress`

### browser-dock

- `browser-dock:publish-presentation`
- `browser-dock:get-presentation`
- `browser-dock:presentation`
- `browser-dock:perform-action`
- `browser-dock:action`
- `browser-dock:set-frame`
- `browser-dock:shown`

### computer-use

- `computer-use:get-state`
- `computer-use:open-permission-pane`
- `computer-use:close-permission-help`
- `computer-use:get-permission-app`
- `computer-use:start-permission-app-drag`
- `computer-use:reveal-permission-app`
- `computer-use:highlight-placement`

### update

- `update:download`
- `update:install`
- `update:cancel-scheduled-restart`
- `update:restart-when-idle`
- `update:cancel-idle-restart`
- `update:restart-now`
- `update:event`

### remote-desktop

- `remote-desktop:check-setup`
- `remote-desktop:open-setup`
- `remote-desktop:test`
- `remote-desktop:connect`
- `remote-desktop:select-display`
- `remote-desktop:disconnect`
- `remote-desktop:event`

### provider-runtimes

- `provider-runtimes:download`
- `provider-runtimes:cancel`
- `provider-runtimes:measure-download`
- `provider-runtimes:remove-download`
- `provider-runtimes:check-for-updates`
- `provider-runtimes:event`

### acp-registry

- `acp-registry:search`
- `acp-registry:installed`
- `acp-registry:status`
- `acp-registry:install`
- `acp-registry:cancel`
- `acp-registry:remove`

### bitwarden-connector

- `bitwarden-connector:connect`
- `bitwarden-connector:disconnect`
- `bitwarden-connector:changed`
- `bitwarden-connector:host-status`
- `bitwarden-connector:host-connect`
- `bitwarden-connector:host-disconnect`

### agent-templates

- `agent-templates:preview`
- `agent-templates:publish`
- `agent-templates:unpublish`
- `agent-templates:get`
- `agent-templates:install`
- `agent-templates:open-link`

### terminal

- `terminal:open`
- `terminal:write`
- `terminal:resize`
- `terminal:output`
- `terminal:exit`

### skills

- `skills:local-create`
- `skills:local-revise`
- `skills:local-install`
- `skills:choose-package`
- `skills:submit`

### provider-detection

- `provider-detection:scan-model-servers`
- `provider-detection:discover-models`
- `provider-detection:get-settings`
- `provider-detection:set-settings`
- `provider-detection:scan-agents`

### link-account

- `link-account:status`
- `link-account:connect`
- `link-account:cancel`
- `link-account:disconnect`
- `link-account:changed`

### hosted-sites

- `hosted-sites:list`
- `hosted-sites:choose-directory`
- `hosted-sites:publish`
- `hosted-sites:replace`
- `hosted-sites:delete`

### license

- `license:get-state`
- `license:open-checkout`
- `license:set-users`
- `license:change-plan`
- `license:set-renewal`

### workflows

- `workflows:export-file`
- `workflows:rotate-webhook-secret`
- `workflows:github-options`
- `workflows:github-run-last-event`
- `workflows:keep-picture`

### custom-agents

- `custom-agents:save`
- `custom-agents:delete`
- `custom-agents:check`
- `custom-agents:usage`

### notifications

- `notifications:test`
- `notifications:open-settings`
- `notifications:opened-event`
- `notifications:workflow-opened-event`

### custom-providers

- `custom-providers:save`
- `custom-providers:delete`
- `custom-providers:update`

### credits

- `credits:open-checkout`
- `credits:transfer`
- `credits:redeem`

### local-servers

- `local-servers:create`
- `local-servers:restart`
- `local-servers:delete`

### maintenance

- `maintenance:export-data`
- `maintenance:export-diagnostics`

### background-processes

- `background-processes:list`
- `background-processes:stop`

### marketplace-agents

- `marketplace-agents:preview`
- `marketplace-agents:submit`

### shared

- `shared:list-tables`
- `shared:delete-table`

### mac-automation

- `mac-automation:request`

### referral

- `referral:get-state`

### plugins

- `plugins:open-listing`

### marketplace

- `marketplace:open-listing`
