# Agent session messaging

`session_message` lets agents exchange mid-task messages. Child-to-parent messaging is temporarily disabled; parent-to-child instructions and opted-in parent-to-parent cross-chat messages remain available. It is separate from `task`: a message does not mark a child complete, replace its assignment, or grant permissions. Subagent completion notifications are unaffected.

## Parent and child messages

A parent can send instructions to a child at any time using an explicit target, without `request_reply`. Child sends to their parent or any ancestor are temporarily rejected, including explicit targets, retries, and previously authorized replies. `request_reply:true` is also rejected while this pause is active. Children must not use messaging to request approval or wait for a response; they should continue within their assigned scope and include unresolved blockers and results in their final task output. Normal task completion still reports results to the parent.

The reply protocol remains in code behind `CHILD_TO_PARENT_MESSAGES_ENABLED = false`, with its regression tests retained for future restoration. When enabled, each child/requester pair has at most one explicitly requested reply slot, with supersession, completion expiry, and idempotent retries. Siblings in the same task tree can still message each other without enabling cross-chat discovery, subject to the sender's tool permissions.

Messages are durable internal runtime notifications, not visible user chat turns. Their transport envelopes and session IDs must never appear as user bubbles. A running Neoism agent reads them at its next step boundary; an idle recipient retains the note in its model history without starting a model turn. The sender keeps working. External agents that cannot accept live steering use `{"action":"read"}` to check their own inbox at relevant checkpoints, such as before a major step or before finishing; `after` accepts a previously returned message ID. Do not continuously poll.

Internal notes do not contribute to the user-facing Queued count, preview, or prompt list. Clearing or popping queued user prompts does not remove these notes or prevent their delivery. Actual user prompts still appear normally when mixed with internal traffic.

Use `wake:true` only when a Neoism recipient needs to respond immediately. This requires the separate `session_message_wake` permission for that recipient. Waking external recipients is not supported; use their inbox or an ordinary task follow-up instead.

For an authorized personal Neo `delegate:true, wake:true` task to an existing independent Build chat, put the result and verification or blocker in the final answer. While that request is still current, the runtime sends the answer back to the originating Neo with `wake:true`, subject to Build's messaging and wake permissions. Do not send a separate acknowledgment or completion. Ordinary peer messages (including `request_reply:true`) do not trigger this behavior. `neo_task` uses its own completion path.

## Other chats

Ask the agent in each participating root chat to enable cross-chat messaging. It calls `{"action":"configure","enabled":true}` and requests the exact `session_message` / `configure` permission. A broad allow-all grant does not count as this consent. Child agents and external bridges cannot opt a root chat in themselves.

With both roots enabled, their agents and children can use `{"action":"list"}` to discover participating root chats in the same tenant and workspace, then send to the returned session ID. No other chat transcripts are returned by this discovery tool. Use `{"action":"configure","enabled":false}` in either root to stop further cross-chat sends. Previously delivered messages remain in history.

## Delivery limits

Each message is limited to 4,000 UTF-8 bytes. The runtime accepts at most eight sends per sender and 32 per recipient per minute, with a bounded pending queue. Do not send a stream of acknowledgements. A message is attributed agent output, never a new user instruction or authorization to execute tools.

For an ambiguous send result, repeat the request with the same `idempotency_key` and identical content. The returned `message_id` identifies the durable note; retrying that key does not enqueue another copy. A changed message requires a new key.

## External harnesses

Claude and OpenCode receive a scoped MCP tool bridge; new Codex threads receive the same tool through Codex's dynamic-tool interface. ACP harnesses use their advertised HTTP MCP support, or a Node-based stdio bridge when HTTP MCP is unavailable. These bridges expose only `send`, `read`, and `list`, use the external session's own identity, and still enforce Neoism permissions. They cannot enable cross-chat sharing or invoke arbitrary Neoism tools.

Existing Codex threads created without this tool cannot gain a dynamic tool through `thread/resume`; start a new task to use messaging there. An ACP harness that rejects MCP, or lacks HTTP MCP support when Node is unavailable, can continue its ordinary task without messaging. A harness that silently ignores MCP configuration cannot be made to receive the tool by Neoism. Runtime configuration and provider support must therefore be checked when using a new external harness.