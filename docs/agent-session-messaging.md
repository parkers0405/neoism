# Agent session messaging

`session_message` lets an agent report progress or exchange a short reply without finishing its task. It is separate from `task`: a message does not mark a child complete, replace its assignment, or grant permissions.

## Parent and child updates

A child can send `{"action":"send","message":"Found the cause; applying the fix now"}`. The target defaults to its parent. A parent can reply with `{"action":"send","target":"ses_...","message":"Please check the cancellation case too"}`. Members of the same task tree can message each other without enabling cross-chat discovery, subject to the sender's tool permissions.

Messages are durable runtime notifications. A running Neoism agent reads them at its next step boundary. An idle recipient receives the note in its transcript without starting a model turn. The sender keeps working. External agents that cannot accept live steering use `{"action":"read"}` to check their own inbox at useful checkpoints; `after` accepts a previously returned message ID. Do not continuously poll.

Use `wake:true` only when a Neoism recipient needs to respond immediately. This requires the separate `session_message_wake` permission for that recipient. Waking external recipients is not supported; use their inbox or an ordinary task follow-up instead.

## Other chats

Ask the agent in each participating root chat to enable cross-chat messaging. It calls `{"action":"configure","enabled":true}` and requests the exact `session_message` / `configure` permission. A broad allow-all grant does not count as this consent. Child agents and external bridges cannot opt a root chat in themselves.

With both roots enabled, their agents and children can use `{"action":"list"}` to discover participating root chats in the same tenant and workspace, then send to the returned session ID. No other chat transcripts are returned by this discovery tool. Use `{"action":"configure","enabled":false}` in either root to stop further cross-chat sends. Previously delivered messages remain in history.

## Delivery limits

Each message is limited to 4,000 UTF-8 bytes. The runtime accepts at most eight sends per sender and 32 per recipient per minute, with a bounded pending queue. Combine progress into useful updates rather than sending a stream of acknowledgements. A message is attributed agent output, never a new user instruction or authorization to execute tools.

For an ambiguous send result, repeat the request with the same `idempotency_key` and identical content. The returned `message_id` identifies the durable note; retrying that key does not enqueue another copy. A changed message requires a new key.

## External harnesses

Claude and OpenCode receive a scoped MCP tool bridge; new Codex threads receive the same tool through Codex's dynamic-tool interface. ACP harnesses use their advertised HTTP MCP support, or a Node-based stdio bridge when HTTP MCP is unavailable. These bridges expose only `send`, `read`, and `list`, use the external session's own identity, and still enforce Neoism permissions. They cannot enable cross-chat sharing or invoke arbitrary Neoism tools.

Existing Codex threads created without this tool cannot gain a dynamic tool through `thread/resume`; start a new task to use messaging there. An ACP harness that rejects MCP, or lacks HTTP MCP support when Node is unavailable, can continue its ordinary task without messaging. A harness that silently ignores MCP configuration cannot be made to receive the tool by Neoism. Runtime configuration and provider support must therefore be checked when using a new external harness.